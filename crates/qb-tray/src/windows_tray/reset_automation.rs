//! Native future automation controls. IO stays off the UI thread; the monitor
//! continues when the dialog is closed. Enabling never invokes manual redemption.
use chrono::{DateTime, Local, Utc};
use qb_proto::reset_automation::{Action, Change, Kind, Status};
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
            Input::KeyboardAndMouse::EnableWindow,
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
thread_local! { static MODEL: RefCell<Model> = RefCell::new(Model::default()); }
struct Model {
    window: HWND,
    status: Option<Status>,
    receiver: Option<mpsc::Receiver<Result<Status, ()>>>,
    last_request: Option<Instant>,
    received: Option<Instant>,
    selected: Option<String>,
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
fn account_label(status: &Status, account: &qb_proto::reset_automation::Account) -> String {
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
    fn can_enable(&self) -> bool {
        self.fresh()
            && self.status.as_ref().is_some_and(|s| {
                let blocked = s.blocked_until.as_deref().is_some_and(|v| {
                    DateTime::parse_from_rfc3339(v).map_or(true, |at| at > Utc::now())
                });
                !blocked
                    && s.accounts.iter().any(|a| {
                        Some(&a.id) == self.selected.as_ref()
                            && a.allowed
                            && !a.enabled
                            && !a.binding.is_empty()
                            && !a.label.trim().is_empty()
                            && matches!(a.provider.as_str(), "codex" | "claude")
                    })
            })
    }
    fn clear(&self) {
        if !self.window.0.is_null() {
            text(self.window, CONSENT, "");
            enabled(self.window, ENABLE, false);
        }
    }
    fn request(&mut self, action: Option<Action>) {
        // Stop is queued behind an in-flight mutation/read, never lost or gated by freshness.
        if self.receiver.is_some() {
            if matches!(action, Some(Action::StopAll)) {
                self.stop_pending = true;
                self.clear();
            }
            return;
        }
        if action.is_some() && !matches!(action, Some(Action::StopAll)) && !self.fresh() {
            self.status = None;
            self.clear();
            self.request(None);
            return;
        }
        let change = action.map(|action| Change {
            revision: self.status.as_ref().map_or(0, |s| s.revision),
            action,
        });
        if change.is_some() {
            self.clear();
        }
        self.last_request = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        if !self.window.0.is_null() {
            for id in [ENABLE, DISABLE, REFRESH] {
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
        let Some(status) = &self.status else {
            text(
                hwnd,
                SUMMARY,
                tr(
                    "상태 확인 불가 · 새로고침이 필요합니다",
                    "Status unavailable · refresh required",
                ),
            );
            text(
                hwnd,
                DETAIL,
                tr(
                    "변경 결과를 확인하기 전에는 켤 수 없습니다. 모두 중지는 계속 사용할 수 있습니다.",
                    "Enabling is unavailable until the current state is confirmed. Stop all remains available.",
                ),
            );
            for id in [CONSENT, ENABLE, DISABLE] {
                enabled(hwnd, id, false);
            }
            return;
        };
        let warning = status.warning.map(kind).unwrap_or(tr(
            "기본은 꺼짐 · PC가 깨어 있고 코어가 실행 중이어야 합니다.",
            "Off by default. The PC must be awake and the core must be running.",
        ));
        text(
            hwnd,
            SUMMARY,
            &format!(
                "{warning}\r\n{}",
                tr(
                    "만료 10분 전에 알리고 5분 전에 재확인합니다. 사용한 리셋권은 복구할 수 없습니다.\r\n수동·자동 사용 요청 후 1시간 안에 자동 사용을 시도하면 차단하고 모든 계정에서 끕니다.",
                    "Notice 10 minutes before expiry. Recheck at 5 minutes. Credit use is irreversible.\r\nAn automatic attempt within an hour of any use request stops all automatic use."
                )
            ),
        );
        let mut detail = String::new();
        if let Some(account) = status
            .accounts
            .iter()
            .find(|a| Some(&a.id) == self.selected.as_ref())
        {
            detail.push_str(&format!(
                "{} · {}\r\n{}  {}\r\n",
                provider(&account.provider),
                account_label(status, account),
                tr("자동 사용", "Automatic use"),
                if account.enabled {
                    tr("켜짐", "On")
                } else {
                    tr("꺼짐", "Off")
                }
            ));
            if !account.allowed {
                detail.push_str(tr(
                    "이 계정은 현재 지원 또는 사용 조건을 충족하지 않습니다.\r\n",
                    "This account does not currently meet support or eligibility conditions.\r\n",
                ));
            }
            if let Some(expiry) = &account.expires_at {
                detail.push_str(&format!(
                    "{}: {}\r\n",
                    tr("리셋권 만료 예정", "Observed expiry"),
                    at(expiry)
                ));
            }
        }
        detail.push_str(tr(
            "\r\n만료 후 정기 초기화되는 한도 중 하나라도 5% 이상 썼을 때만 1개를 사용합니다.\r\n트레이 알림을 꺼도 자동 사용은 계속됩니다. 강제 중지되면 다시 동의해야 합니다.\r\n",
            "\r\nOne credit is used only if a limit that resets after expiry is at least 5% used.\r\nWorks even with notifications off. A safety stop requires fresh consent.\r\n",
        ));
        if let Some(until) = &status.blocked_until {
            detail.push_str(&format!(
                "{}: {}\r\n",
                tr("자동 사용 재설정 가능 시각", "Can enable again after"),
                at(until)
            ));
        }
        detail.push_str(tr(
            "\r\n최근 기록 (최신순)\r\n",
            "\r\nRecent events (newest first)\r\n",
        ));
        for event in status.events.iter().take(32) {
            let label = event_label(status, &event.account);
            detail.push_str(&format!(
                "{} · {}\r\n{}\r\n",
                at(&event.at),
                label,
                kind(event.kind)
            ));
        }
        if status.events.is_empty() {
            detail.push_str(tr("기록 없음", "No events"));
        }
        text(hwnd, DETAIL, &detail);
        enabled(hwnd, CONSENT, self.can_enable());
        enabled(
            hwnd,
            ENABLE,
            self.can_enable() && read_consent(hwnd) == phrase(),
        );
        enabled(
            hwnd,
            DISABLE,
            self.fresh()
                && status
                    .accounts
                    .iter()
                    .any(|a| Some(&a.id) == self.selected.as_ref() && a.enabled),
        );
    }
    fn rebuild_accounts(&mut self) {
        let hwnd = self.window;
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            if let Ok(list) = GetDlgItem(Some(hwnd), ACCOUNTS) {
                SendMessageW(list, LB_RESETCONTENT, None, None);
                if let Some(status) = &self.status {
                    for (index, a) in status.accounts.iter().enumerate() {
                        let label = format!(
                            "{} · {} · {}",
                            if a.enabled {
                                tr("켜짐", "On")
                            } else {
                                tr("꺼짐", "Off")
                            },
                            provider(&a.provider),
                            account_label(status, a)
                        );
                        SendMessageW(
                            list,
                            LB_ADDSTRING,
                            None,
                            Some(LPARAM(wide(&label).as_ptr() as isize)),
                        );
                        if Some(&a.id) == self.selected.as_ref() {
                            SendMessageW(list, LB_SETCURSEL, Some(WPARAM(index)), None);
                        }
                    }
                }
                // Full identities remain horizontally scrollable, and selected identity is wrapped below.
                SendMessageW(list, LB_SETHORIZONTALEXTENT, Some(WPARAM(1600)), None);
            }
        }
    }
}

fn tick_model() -> Option<(String, bool)> {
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
                        m.clear();
                    }
                    for event in m.alerts.fresh(&status, Utc::now()) {
                        let label = event_label(&status, &event.account);
                        notices.push((event, label));
                    }
                    m.status = Some(status);
                    m.received = Some(Instant::now());
                    if changed {
                        m.rebuild_accounts();
                    }
                }
                Err(()) => {
                    m.clear();
                    m.status = None;
                    m.received = None;
                    m.rebuild_accounts();
                }
            }
            m.present();
            if !m.window.0.is_null() {
                enabled(m.window, REFRESH, true);
            }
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
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
        {
            m.clear();
        }
        m.notices.extend(notices);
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
                if !valid {
                    continue;
                }
            }
            m.last_notice = Some(Instant::now());
            return Some((
                notice_text(&event, &label),
                matches!(
                    event.kind,
                    Kind::RapidStop | Kind::UncertainStop | Kind::StorageStop | Kind::ClockStop
                ),
            ));
        }
        None
    })
}
pub(super) fn tick(owner: HWND) {
    if let Some((notice, forced)) = tick_model() {
        unsafe {
            super::notify_balloon(
                owner,
                tr("리셋권 자동 사용", "Automatic reset credit use"),
                &notice,
                if forced {
                    crate::tray_icon::signals::Kind::StoreError
                } else {
                    crate::tray_icon::signals::Kind::QuotaCredits
                },
            );
        }
    }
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
            let _ = SetWindowTextW(
                hwnd,
                PCWSTR(wide(tr("리셋권 자동 사용", "Automatic reset credit use")).as_ptr()),
            );
            for (id, label) in [
                (
                    PROMPT,
                    tr(
                        "앞으로 받는 리셋권에도 적용됩니다. 켜려면 ‘동의합니다’를 직접 입력하세요.",
                        "Applies to future credits. Type ‘I agree’ to enable automatic use.",
                    ),
                ),
                (
                    ENABLE,
                    tr("이 계정에서 자동 사용 켜기", "Enable automatic use"),
                ),
                (DISABLE, tr("자동 사용 끄기", "Disable automatic use")),
                (STOP, tr("자동 사용 모두 중지", "Stop all automatic use")),
                (REFRESH, tr("새로고침", "Refresh")),
                (2, tr("닫기", "Close")),
            ] {
                text(hwnd, id, label);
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
                m.clear();
                m.rebuild_accounts();
                m.present();
                m.request(None);
            });
            return 1;
        }
        if msg == WM_NCDESTROY {
            MODEL.with(|slot| {
                let mut m = slot.borrow_mut();
                m.window = HWND(std::ptr::null_mut());
                m.selected = None;
            });
            return 0;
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
                        m.can_enable() && read_consent(hwnd) == phrase(),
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
                REFRESH => {
                    m.clear();
                    m.request(None);
                }
                STOP => {
                    m.clear();
                    m.request(Some(Action::StopAll));
                }
                DISABLE => {
                    if let Some(account) = m.selected.clone() {
                        m.request(Some(Action::Disable { account }));
                    }
                }
                ENABLE => {
                    if m.can_enable()
                        && read_consent(hwnd) == phrase()
                        && let Some(account) = m
                            .status
                            .as_ref()
                            .and_then(|s| {
                                s.accounts
                                    .iter()
                                    .find(|a| Some(&a.id) == m.selected.as_ref())
                            })
                            .cloned()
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
            let edit = GetDlgItem(Some(hwnd), CONSENT).unwrap();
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
            for c in phrase().encode_utf16() {
                SendMessageW(edit, WM_CHAR, Some(WPARAM(c as usize)), None);
            }
            let mut changed = status();
            changed.revision += 1;
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(changed)).unwrap();
            MODEL.with(|slot| slot.borrow_mut().receiver = Some(rx));
            tick_model();
            assert!(read_consent(hwnd).is_empty());
            assert!(!IsWindowEnabled(GetDlgItem(Some(hwnd), ENABLE).unwrap()).as_bool());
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
