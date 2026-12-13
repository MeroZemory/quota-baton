//! Native settings. IO stays off the UI thread; the monitor
//! continues when the dialog is closed. Enabling never invokes manual redemption.
#[path = "reset_automation/view.rs"]
mod view;
use chrono::{DateTime, Local, Utc};
use qb_proto::reset_automation::{Account, Action, Change, Kind, Status};
use qb_tray::{
    client::{AdminClient, reset_automation::Alerts},
    i18n,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{EnableWindow, SetFocus},
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
};

const SUMMARY: i32 = 401;
const ACCOUNTS: i32 = 402;
const DETAIL: i32 = 403;
const PROMPT: i32 = 404;
const CONSENT: i32 = 405;
const ENABLE: i32 = 406;
const DISABLE: i32 = 407;
const STOP: i32 = 408;
const REFRESH: i32 = 409;
const SETUP: i32 = 410;
const CANCEL_SETUP: i32 = 411;
const HISTORY: i32 = 412;
const CONFIG: i32 = 413;
const LOGS: i32 = 414;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Panel {
    #[default]
    Account,
    Consent,
    History,
}

thread_local! { static MODEL: RefCell<Model> = RefCell::new(Model::default()); }
struct Model {
    window: HWND,
    status: Option<Status>,
    receiver: Option<mpsc::Receiver<Result<Status, ()>>>,
    last_request: Option<Instant>,
    received: Option<Instant>,
    selected: Option<String>,
    panel: Panel,
    alerts: Alerts,
    client: Option<AdminClient>,
    stop_pending: bool,
    notices: VecDeque<(qb_proto::reset_automation::Event, String)>,
    last_notice: Option<Instant>,
}
impl Default for Model {
    fn default() -> Self {
        Self {
            window: HWND(std::ptr::null_mut()),
            status: None,
            receiver: None,
            last_request: None,
            received: None,
            selected: None,
            panel: Panel::Account,
            alerts: Alerts::default(),
            client: None,
            stop_pending: false,
            notices: VecDeque::new(),
            last_notice: None,
        }
    }
}
fn tr(ko: &'static str, en: &'static str) -> &'static str {
    if i18n::language() == i18n::UiLanguage::En {
        en
    } else {
        ko
    }
}
fn provider(value: &str) -> &str {
    match value {
        "codex" => "Codex",
        "claude" => "Claude",
        other => other,
    }
}
fn eligible(a: &Account) -> bool {
    a.allowed
        && !a.binding.is_empty()
        && !a.label.trim().is_empty()
        && matches!(a.provider.as_str(), "codex" | "claude")
}
fn phrase() -> &'static str {
    tr("동의합니다", "I agree")
}
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}
fn text(hwnd: HWND, id: i32, value: &str) {
    unsafe {
        // Preserve the user's scroll position when a background poll returns
        // the same recent history or account details.
        let mut current = vec![0u16; value.encode_utf16().count() + 2];
        let len = GetDlgItemTextW(hwnd, id, &mut current) as usize;
        if current[..len].iter().copied().eq(value.encode_utf16()) {
            return;
        }
        let _ = SetDlgItemTextW(hwnd, id, PCWSTR(wide(value).as_ptr()));
    }
}
fn enabled(hwnd: HWND, id: i32, on: bool) {
    unsafe {
        if let Ok(item) = GetDlgItem(Some(hwnd), id) {
            let _ = EnableWindow(item, on);
        }
    }
}
fn read_consent(hwnd: HWND) -> String {
    let mut value = [0u16; 64];
    let len = unsafe { GetDlgItemTextW(hwnd, CONSENT, &mut value) } as usize;
    String::from_utf16_lossy(&value[..len])
}
fn at(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|at| {
            at.with_timezone(&Local)
                .format("%Y/%m/%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| tr("시각 확인 필요", "Time unavailable").into())
}
fn account_label(status: &Status, account: &Account) -> String {
    if status.accounts.iter().any(|other| {
        other.id != account.id && other.provider == account.provider && other.label == account.label
    }) {
        format!("{} · {}", account.label, account.id)
    } else {
        account.label.clone()
    }
}
fn event_label(status: &Status, id: &str) -> String {
    status
        .accounts
        .iter()
        .find(|a| a.id == id)
        .map(|a| account_label(status, a))
        .unwrap_or_else(|| {
            if id.is_empty() {
                tr("전체 계정", "All accounts")
            } else {
                tr("이전 계정", "Previous account")
            }
            .to_owned()
        })
}
fn notice_text(event: &qb_proto::reset_automation::Event, label: &str) -> String {
    let label: String = label.chars().take(64).collect();
    if event.kind == Kind::Scheduled
        && let Some(expiry) = event
            .expires_at
            .as_deref()
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
    {
        let expiry = expiry.with_timezone(&Local);
        let when = expiry - chrono::Duration::minutes(5);
        return format!(
            "{label}\n{} {} · {} {}\n{}",
            when.format("%H:%M"),
            tr("자동 사용 예정", "planned use"),
            expiry.format("%H:%M"),
            tr("만료", "expiry"),
            tr(
                "사용 직전에 조건을 다시 확인합니다. 트레이 설정에서 중지할 수 있습니다.",
                "Conditions will be checked again. Stop automatic use in tray settings."
            )
        );
    }
    format!("{label}\n{}", kind(event.kind))
}
fn kind(value: Kind) -> &'static str {
    match value {
        Kind::Scheduled => tr(
            "만료 10분 전 알림 · 조건이 유지되면 만료 5분 전에 사용",
            "10-minute warning · conditional use 5 minutes before expiry",
        ),
        Kind::Used => tr("리셋권 1개 사용 완료", "Used one reset credit"),
        Kind::LowBenefit => tr(
            "사용하지 않음 · 초기화할 한도의 사용률 5% 미만",
            "Skipped · relevant limit usage below 5%",
        ),
        Kind::Changed => tr(
            "취소됨 · 계정·리셋권·한도 변경 또는 예정 시각 지남",
            "Cancelled · account, credit or limit changed, or lead time missed",
        ),
        Kind::Unavailable => tr(
            "사용하지 않음 · 최신 상태 확인 실패",
            "Skipped · fresh verification failed",
        ),
        Kind::NotApplied => tr(
            "초기화가 적용되지 않음 · 확인 필요",
            "Reset was not applied · check required",
        ),
        Kind::RapidStop => tr(
            "자동 사용 모두 중지 · 1시간 내 두 번째 시도 차단",
            "All automation stopped · second attempt within one hour blocked",
        ),
        Kind::UncertainStop => tr(
            "자동 사용 모두 중지 · 사용 결과 확인 불가",
            "All automation stopped · outcome uncertain",
        ),
        Kind::StorageStop => tr(
            "자동 사용 모두 중지 · 안전 기록을 읽거나 저장할 수 없음",
            "All automation stopped · safety record could not be saved",
        ),
        Kind::ClockStop => tr(
            "자동 사용 모두 중지 · 시계 변경 감지",
            "All automation stopped · clock change detected",
        ),
        Kind::Stopped => tr(
            "사용자가 자동 사용을 모두 중지함",
            "User stopped all automatic use",
        ),
    }
}
impl Model {
    fn fresh(&self) -> bool {
        self.receiver.is_none()
            && self
                .received
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
    }
    fn account(&self) -> Option<&Account> {
        let id = self.selected.as_ref()?;
        self.status.as_ref()?.accounts.iter().find(|a| &a.id == id)
    }
    fn blocked_until(&self) -> Option<&str> {
        self.status
            .as_ref()?
            .blocked_until
            .as_deref()
            .filter(|v| DateTime::parse_from_rfc3339(v).map_or(true, |at| at > Utc::now()))
    }
    fn can_enable(&self) -> bool {
        self.fresh()
            && self.blocked_until().is_none()
            && self.account().is_some_and(|a| eligible(a) && !a.enabled)
    }
    fn consent_open(&self) -> bool {
        self.panel == Panel::Consent && self.can_enable()
    }
    fn clear(&self) {
        if !self.window.0.is_null() {
            // A deleted phrase can still be restored by Undo even when the
            // edit is empty. Never carry its undo buffer to another setup.
            unsafe {
                use windows::Win32::UI::Controls::EM_EMPTYUNDOBUFFER;
                let _ = SetDlgItemTextW(self.window, CONSENT, windows::core::w!(""));
                if let Ok(edit) = GetDlgItem(Some(self.window), CONSENT) {
                    SendMessageW(edit, EM_EMPTYUNDOBUFFER, None, None);
                }
            }
            enabled(self.window, ENABLE, false);
        }
    }
    fn cancel_setup(&mut self) {
        self.clear();
        if self.panel == Panel::Consent {
            self.panel = Panel::Account;
        }
    }
    fn request(&mut self, action: Option<Action>) {
        // Stop is queued behind an in-flight mutation/read, never lost or gated by freshness.
        if self.receiver.is_some() {
            if matches!(action, Some(Action::StopAll)) {
                self.stop_pending = true;
                self.cancel_setup();
                self.present();
            }
            return;
        }
        if action.is_some() && !matches!(action, Some(Action::StopAll)) && !self.fresh() {
            self.status = None;
            self.cancel_setup();
            self.rebuild_accounts();
            self.present();
            self.request(None);
            return;
        }
        let change = action.map(|action| Change {
            revision: self.status.as_ref().map_or(0, |s| s.revision),
            action,
        });
        if change.is_some() {
            self.cancel_setup();
        }
        self.last_request = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        if !self.window.0.is_null() {
            if change.is_some() {
                self.present();
            }
            for id in [ENABLE, DISABLE, SETUP, REFRESH] {
                enabled(self.window, id, false);
            }
        }
        let client = self.client.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let client = match client {
                    Some(client) => client,
                    None => AdminClient::from_home().map_err(|_| ())?,
                };
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| ())?;
                runtime.block_on(async {
                    match change {
                        Some(change) => client.change_reset_automation(&change).await,
                        None => client.reset_automation().await,
                    }
                    .map_err(|_| ())
                })
            })();
            let _ = tx.send(result);
        });
    }
    fn present(&self) {
        let hwnd = self.window;
        if hwnd.0.is_null() {
            return;
        }
        view::present(self);
        enabled(hwnd, CONSENT, self.consent_open());
        enabled(
            hwnd,
            ENABLE,
            self.consent_open() && read_consent(hwnd) == phrase(),
        );
        enabled(
            hwnd,
            SETUP,
            self.panel == Panel::Account && self.can_enable(),
        );
        enabled(
            hwnd,
            DISABLE,
            self.panel == Panel::Account
                && self.fresh()
                && self.account().is_some_and(|a| a.enabled),
        );
        enabled(hwnd, REFRESH, self.receiver.is_none());
    }
    fn rebuild_accounts(&self) {
        if !self.window.0.is_null() {
            view::rebuild(self);
        }
    }
}

pub(super) fn tick() {
    // This runs on its own timer independently of flyout/dialog visibility.
    MODEL.with(|slot| {
        let mut m = slot.borrow_mut();
        let result = m.receiver.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        let mut notices = Vec::new();
        if let Some(result) = result {
            m.receiver = None;
            match result {
                Ok(status) => {
                    let changed = m.status.as_ref().is_none_or(|old| {
                        old.revision != status.revision || old.accounts != status.accounts
                    });
                    if changed {
                        m.cancel_setup();
                    }
                    for event in m.alerts.fresh(&status, Utc::now()) {
                        let label = event_label(&status, &event.account);
                        notices.push((event, label));
                    }
                    m.status = Some(status);
                    m.received = Some(Instant::now());
                    if changed {
                        if m.account().is_none() {
                            m.selected = None;
                        }
                        m.rebuild_accounts();
                    }
                }
                Err(()) => {
                    m.cancel_setup();
                    m.status = None;
                    m.received = None;
                    m.rebuild_accounts();
                }
            }
            m.present();
        }
        if m.stop_pending && m.receiver.is_none() {
            m.stop_pending = false;
            m.request(Some(Action::StopAll));
        } else if m.receiver.is_none()
            && m.last_request
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            m.request(None);
        }
        if m.received
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(30))
        {
            m.cancel_setup();
            m.received = None;
            m.present();
        }
        if !m.window.0.is_null() && view::theme_changed() {
            view::restyle(&m);
        }
        m.notices.extend(notices);
    });
}

pub(super) fn take_notice() -> Option<crate::notices::AutomationNotice> {
    MODEL.with(|slot| {
        let mut m = slot.try_borrow_mut().ok()?;
        if m.last_notice
            .is_some_and(|at| at.elapsed() < Duration::from_secs(8))
        {
            return None;
        }
        while let Some((event, label)) = m.notices.pop_front() {
            if event.kind == Kind::Scheduled {
                let valid = m.status.as_ref().is_some_and(|status| {
                    !status.events.iter().any(|newer| {
                        newer.account == event.account && newer.sequence > event.sequence
                    }) && status.accounts.iter().any(|a| {
                        a.id == event.account
                            && a.enabled
                            && a.allowed
                            && a.expires_at == event.expires_at
                    })
                }) && event
                    .expires_at
                    .as_deref()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| {
                        let left = at.signed_duration_since(Utc::now()).num_seconds();
                        left > 300 && left <= 600
                    });
                if !valid
                    || m.received
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
                {
                    continue;
                }
            } else if !DateTime::parse_from_rfc3339(&event.at).is_ok_and(|at| {
                (0..600).contains(&Utc::now().signed_duration_since(at).num_seconds())
            }) {
                continue;
            }
            m.last_notice = Some(Instant::now());
            return Some(crate::notices::AutomationNotice {
                title: tr("리셋권 자동 사용", "Automatic reset credit use"),
                text: notice_text(&event, &label),
                forced: matches!(
                    event.kind,
                    Kind::RapidStop | Kind::UncertainStop | Kind::StorageStop | Kind::ClockStop
                ),
            });
        }
        None
    })
}

#[cfg(test)]
fn tick_model() -> Option<(String, bool)> {
    tick();
    take_notice().map(|n| (n.text, n.forced))
}

pub(super) fn open(owner: HWND) {
    open_with_client(Some(owner), None);
}
fn open_with_client(owner: Option<HWND>, client: Option<AdminClient>) {
    let existing = MODEL.with(|slot| slot.borrow().window);
    unsafe {
        if !existing.0.is_null() {
            let _ = ShowWindow(existing, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(existing);
            return;
        }
        if let Some(client) = client {
            MODEL.with(|slot| slot.borrow_mut().client = Some(client));
        }
        if let Ok(hwnd) = CreateDialogParamW(
            GetModuleHandleW(None).ok().map(Into::into),
            PCWSTR(262usize as *const u16),
            owner,
            Some(dialog),
            LPARAM(0),
        ) {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
pub(super) fn preprocess(message: &MSG) -> bool {
    let hwnd = MODEL.with(|slot| slot.borrow().window);
    !hwnd.0.is_null() && unsafe { IsDialogMessageW(hwnd, message).as_bool() }
}
pub(super) fn close() {
    let hwnd = MODEL.with(|slot| slot.borrow().window);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_PASTE {
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}
unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        if msg == WM_INITDIALOG {
            if view::install(hwnd).is_err() {
                let _ = DestroyWindow(hwnd);
                return 1;
            }
            if GetDlgItem(Some(hwnd), CONSENT).is_err()
                || GetDlgItem(Some(hwnd), CONSENT)
                    .is_ok_and(|edit| !SetWindowSubclass(edit, Some(edit_proc), 1, 0).as_bool())
            {
                let _ = DestroyWindow(hwnd);
                return 1;
            }
            MODEL.with(|slot| {
                let mut m = slot.borrow_mut();
                m.window = hwnd;
                m.selected = None;
                m.panel = Panel::Account;
                m.clear();
                m.rebuild_accounts();
                m.request(None);
                m.present();
            });
            // The destructive global stop must never receive initial focus.
            let _ = SetFocus(GetDlgItem(Some(hwnd), ACCOUNTS).ok());
            return 0;
        }
        if msg == WM_NCDESTROY {
            view::remove();
            MODEL.with(|slot| {
                let mut m = slot.borrow_mut();
                m.window = HWND(std::ptr::null_mut());
                m.selected = None;
            });
            return 0;
        }
        if msg == WM_DPICHANGED {
            MODEL.with(|slot| {
                if let Ok(m) = slot.try_borrow() {
                    view::restyle(&m);
                }
            });
            return 1;
        }
        if let Some(result) = view::message(msg, wp, lp) {
            return result;
        }
        let id = (wp.0 & 0xffff) as i32;
        let event = (wp.0 >> 16) as u32;
        if msg == WM_CLOSE || (msg == WM_COMMAND && id == 2) {
            let _ = DestroyWindow(hwnd);
            return 1;
        }
        if msg != WM_COMMAND {
            return 0;
        }
        // EN_CHANGE is synchronous during SetDlgItemText. Avoid re-entering a
        // mutable model borrow when a revision/selection clears consent.
        if id == CONSENT && event == EN_CHANGE {
            MODEL.with(|slot| {
                if let Ok(m) = slot.try_borrow() {
                    enabled(
                        hwnd,
                        ENABLE,
                        m.consent_open() && read_consent(hwnd) == phrase(),
                    );
                }
            });
            return 1;
        }
        if id == ACCOUNTS && event == LBN_SELCHANGE {
            MODEL.with(|slot| {
                let mut m = slot.borrow_mut();
                let index = GetDlgItem(Some(hwnd), ACCOUNTS)
                    .map(|list| SendMessageW(list, LB_GETCURSEL, None, None).0)
                    .unwrap_or(-1);
                m.selected = m
                    .status
                    .as_ref()
                    .and_then(|s| s.accounts.get(index as usize))
                    .map(|a| a.id.clone());
                m.panel = Panel::Account;
                m.clear();
                m.present();
            });
            return 1;
        }
        if event != BN_CLICKED
            || !GetDlgItem(Some(hwnd), id).is_ok_and(|control| control.0 as isize == lp.0)
        {
            return 0;
        }
        MODEL.with(|slot| {
            let mut m = slot.borrow_mut();
            match id {
                CONFIG => super::open_config(),
                LOGS => super::open_folder("logs"),
                HISTORY => {
                    m.clear();
                    m.panel = if m.panel == Panel::History {
                        Panel::Account
                    } else {
                        Panel::History
                    };
                    m.present();
                }
                SETUP if m.panel == Panel::Account && m.can_enable() => {
                    m.clear();
                    m.panel = Panel::Consent;
                    m.present();
                    let _ = SetFocus(GetDlgItem(Some(hwnd), CONSENT).ok());
                }
                CANCEL_SETUP if m.panel == Panel::Consent => {
                    m.cancel_setup();
                    m.present();
                    let _ = SetFocus(GetDlgItem(Some(hwnd), SETUP).ok());
                }
                REFRESH => {
                    m.cancel_setup();
                    m.present();
                    m.request(None);
                }
                STOP => {
                    m.request(Some(Action::StopAll));
                }
                DISABLE if m.panel == Panel::Account => {
                    if let Some(a) = m.account().filter(|a| a.enabled) {
                        let account = a.id.clone();
                        m.request(Some(Action::Disable { account }));
                    }
                }
                ENABLE => {
                    if m.consent_open()
                        && read_consent(hwnd) == phrase()
                        && let Some(account) = m.account().cloned()
                    {
                        m.request(Some(Action::Enable {
                            account: account.id,
                            binding: account.binding,
                            consent: phrase().into(),
                        }));
                    }
                }
                _ => {}
            }
        });
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qb_proto::reset_automation::Account;
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    fn status() -> Status {
        Status {
            revision: 3,
            accounts: vec![Account {
                id: "cx-fake".into(),
                binding: "fake-binding".into(),
                label: "Synthetic long account label · fake@example.invalid".into(),
                provider: "codex".into(),
                enabled: false,
                allowed: true,
                expires_at: None,
            }],
            events: vec![],
            warning: None,
            blocked_until: None,
        }
    }
    #[test]
    fn d38_enable_needs_current_unambiguous_supported_account() {
        let mut m = Model {
            status: Some(status()),
            selected: Some("cx-fake".into()),
            received: Some(Instant::now()),
            ..Model::default()
        };
        assert!(m.can_enable());
        m.status.as_mut().unwrap().accounts[0].allowed = false;
        assert!(!m.can_enable());
        m.status.as_mut().unwrap().accounts[0].allowed = true;
        m.received = Some(Instant::now() - Duration::from_secs(31));
        assert!(!m.can_enable());
        m.received = Some(Instant::now());
        m.status.as_mut().unwrap().blocked_until =
            Some((Utc::now() + chrono::Duration::minutes(30)).to_rfc3339());
        assert!(!m.can_enable());
        m.status.as_mut().unwrap().blocked_until = None;
        m.status.as_mut().unwrap().accounts[0].provider = "unknown".into();
        assert!(!m.can_enable());
    }
    // Native resource test: no real provider, profiles, preview or redemption.
    #[test]
    fn d38_native_consent_paste_enter_selection_revision_and_close() {
        open_with_client(None, Some(AdminClient::new(1, "fake-only").unwrap()));
        let hwnd = MODEL.with(|slot| {
            let mut m = slot.borrow_mut();
            m.receiver = None; // isolate the native state from the deliberately unreachable client
            m.status = Some(status());
            m.received = Some(Instant::now());
            m.selected = Some("cx-fake".into());
            m.rebuild_accounts();
            m.present();
            m.window
        });
        assert!(!hwnd.0.is_null());
        unsafe {
            let click = |id| {
                SendMessageW(GetDlgItem(Some(hwnd), id).unwrap(), BM_CLICK, None, None);
            };
            let edit = GetDlgItem(Some(hwnd), CONSENT).unwrap();
            let stop = GetDlgItem(Some(hwnd), STOP).unwrap();
            assert!(!IsWindowVisible(edit).as_bool());
            assert!(!IsWindowEnabled(edit).as_bool());
            assert!(IsWindowVisible(stop).as_bool());
            assert!(IsWindowEnabled(stop).as_bool());
            click(SETUP);
            assert!(IsWindowVisible(edit).as_bool());
            assert!(IsWindowEnabled(edit).as_bool());
            SendMessageW(edit, WM_CHAR, Some(WPARAM('a' as usize)), None);
            click(CANCEL_SETUP);
            assert!(read_consent(hwnd).is_empty());
            assert!(!IsWindowVisible(edit).as_bool());
            click(SETUP);
            for c in phrase().encode_utf16() {
                SendMessageW(edit, WM_CHAR, Some(WPARAM(c as usize)), None);
            }
            assert_eq!(read_consent(hwnd), phrase());
            assert!(IsWindowEnabled(GetDlgItem(Some(hwnd), ENABLE).unwrap()).as_bool());
            SendMessageW(edit, WM_PASTE, None, None);
            assert_eq!(read_consent(hwnd), phrase());
            // Dialog-manager/Enter commands have no matching button HWND.
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(ENABLE as usize)), None);
            MODEL.with(|slot| assert!(slot.borrow().receiver.is_none()));
            SendMessageW(
                hwnd,
                WM_COMMAND,
                Some(WPARAM(ACCOUNTS as usize | ((LBN_SELCHANGE as usize) << 16))),
                Some(LPARAM(GetDlgItem(Some(hwnd), ACCOUNTS).unwrap().0 as isize)),
            );
            assert!(read_consent(hwnd).is_empty());
            assert!(!IsWindowVisible(edit).as_bool());
            click(SETUP);
            for c in phrase().encode_utf16() {
                SendMessageW(edit, WM_CHAR, Some(WPARAM(c as usize)), None);
            }
            assert!(IsWindowEnabled(GetDlgItem(Some(hwnd), ENABLE).unwrap()).as_bool());
            let mut changed = status();
            changed.revision += 1;
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(changed)).unwrap();
            MODEL.with(|slot| slot.borrow_mut().receiver = Some(rx));
            tick_model();
            assert!(read_consent(hwnd).is_empty());
            assert!(!IsWindowVisible(edit).as_bool());
            assert!(!IsWindowEnabled(GetDlgItem(Some(hwnd), ENABLE).unwrap()).as_bool());
            click(SETUP);
            SendMessageW(edit, WM_CHAR, Some(WPARAM('a' as usize)), None);
            MODEL.with(|slot| {
                let mut m = slot.borrow_mut();
                m.status.as_mut().unwrap().events = (1..=32)
                    .rev()
                    .map(|sequence| qb_proto::reset_automation::Event {
                        sequence,
                        at: Utc::now().to_rfc3339(),
                        account: "cx-fake".into(),
                        expires_at: None,
                        kind: Kind::Changed,
                    })
                    .collect();
            });
            click(HISTORY);
            assert!(read_consent(hwnd).is_empty());
            assert!(IsWindowVisible(stop).as_bool());
            assert!(!IsWindowVisible(edit).as_bool());
            let details = GetDlgItem(Some(hwnd), DETAIL).unwrap();
            assert_ne!(GetWindowLongW(details, GWL_STYLE) as u32 & WS_VSCROLL.0, 0);
            MODEL.with(|slot| assert!(slot.borrow().panel == Panel::History));
            click(HISTORY);
            assert!(IsWindowVisible(GetDlgItem(Some(hwnd), SETUP).unwrap()).as_bool());
            let mut stopped = status();
            stopped.warning = Some(Kind::StorageStop);
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(stopped)).unwrap();
            MODEL.with(|slot| slot.borrow_mut().receiver = Some(rx));
            tick_model();
            let mut summary = [0u16; 512];
            let len = GetDlgItemTextW(hwnd, SUMMARY, &mut summary) as usize;
            assert!(String::from_utf16_lossy(&summary[..len]).contains(kind(Kind::StorageStop)));
        }
        close();
        MODEL.with(|slot| {
            assert!(slot.borrow().window.0.is_null());
            *slot.borrow_mut() = Model::default();
        });
    }

    #[test]
    fn d38_native_deleted_consent_cannot_be_undone_across_accounts_or_history() {
        use windows::Win32::UI::Controls::{EM_CANUNDO, EM_SETSEL};
        open_with_client(None, Some(AdminClient::new(1, "fake-only").unwrap()));
        let hwnd = MODEL.with(|slot| {
            let mut m = slot.borrow_mut();
            let mut s = status();
            s.accounts.push(Account {
                id: "cx-other".into(),
                binding: "other-binding".into(),
                label: "other@example.invalid".into(),
                ..s.accounts[0].clone()
            });
            m.receiver = None;
            m.status = Some(s);
            m.received = Some(Instant::now());
            m.selected = Some("cx-fake".into());
            m.rebuild_accounts();
            m.present();
            m.window
        });
        unsafe {
            let item = |id| GetDlgItem(Some(hwnd), id).unwrap();
            let click = |id| {
                SendMessageW(item(id), BM_CLICK, None, None);
            };
            let edit = item(CONSENT);
            click(SETUP);
            for history in [false, true] {
                for c in phrase().encode_utf16() {
                    SendMessageW(edit, WM_CHAR, Some(WPARAM(c as usize)), None);
                }
                assert!(IsWindowEnabled(item(ENABLE)).as_bool());
                SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                SendMessageW(edit, WM_CLEAR, None, None);
                assert!(read_consent(hwnd).is_empty());
                assert_ne!(SendMessageW(edit, EM_CANUNDO, None, None).0, 0);
                if history {
                    click(HISTORY);
                    click(HISTORY);
                } else {
                    let list = item(ACCOUNTS);
                    SendMessageW(list, LB_SETCURSEL, Some(WPARAM(1)), None);
                    SendMessageW(
                        hwnd,
                        WM_COMMAND,
                        Some(WPARAM(ACCOUNTS as usize | ((LBN_SELCHANGE as usize) << 16))),
                        Some(LPARAM(list.0 as isize)),
                    );
                }
                assert_eq!(SendMessageW(edit, EM_CANUNDO, None, None).0, 0);
                click(SETUP);
                MODEL.with(|slot| assert_eq!(slot.borrow().selected.as_deref(), Some("cx-other")));
                assert!(IsWindowVisible(edit).as_bool() && IsWindowEnabled(edit).as_bool());
                SendMessageW(edit, WM_UNDO, None, None);
                assert!(read_consent(hwnd).is_empty());
                assert!(!IsWindowEnabled(item(ENABLE)).as_bool());
            }
        }
        close();
        MODEL.with(|slot| *slot.borrow_mut() = Model::default());
    }

    #[test]
    fn d38_monitor_alerts_with_dialog_closed_and_queued_stop() {
        let now = Utc::now();
        let mut s = status();
        s.accounts[0].enabled = true;
        s.accounts[0].expires_at = Some((now + chrono::Duration::minutes(10)).to_rfc3339());
        s.events.push(qb_proto::reset_automation::Event {
            sequence: 1,
            at: now.to_rfc3339(),
            account: "cx-fake".into(),
            expires_at: s.accounts[0].expires_at.clone(),
            kind: Kind::Scheduled,
        });
        let (tx, rx) = mpsc::channel();
        MODEL.with(|slot| {
            *slot.borrow_mut() = Model {
                receiver: Some(rx),
                last_request: Some(Instant::now()),
                ..Default::default()
            };
        });
        tx.send(Ok(s)).unwrap();
        let (notice, forced) = tick_model().expect("closed window still delivers warning");
        assert!(notice.contains("fake@example.invalid"));
        assert!(!forced);
        assert!(tick_model().is_none());
        MODEL.with(|slot| {
            let mut m = slot.borrow_mut();
            let (_tx, rx) = mpsc::channel();
            m.receiver = Some(rx);
            m.request(Some(Action::StopAll));
            assert!(m.stop_pending);
            *m = Model::default();
        });
    }

    #[test]
    #[ignore = "manual isolated native smoke; QB_D38_SMOKE_PORT must identify a synthetic server"]
    fn d38_synthetic_dialog_smoke() {
        let port: u16 = std::env::var("QB_D38_SMOKE_PORT").unwrap().parse().unwrap();
        if std::env::var_os("QB_D38_SMOKE_EN").is_some() {
            i18n::set_language(i18n::UiLanguage::En);
        }
        open_with_client(None, Some(AdminClient::new(port, "d38-fake").unwrap()));
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until && MODEL.with(|slot| !slot.borrow().window.0.is_null()) {
            tick_model();
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if !preprocess(&message) {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        close();
    }
}
