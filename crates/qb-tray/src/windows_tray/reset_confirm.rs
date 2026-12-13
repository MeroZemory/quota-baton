//! The final reset-credit action is available only in this native, IME-aware dialog.
#[path = "reset_confirm/style.rs"]
pub(super) mod style;

use chrono::{DateTime, Utc};
use qb_proto::{reset_credit_action::ResetCreditPreview, reset_credits::ResetCreditType};
use qb_tray::{client::reset_credits::claude_label, i18n};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use style::{Font, Style};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, DrawTextW, GetDC,
            InvalidateRect, ReleaseDC, SelectObject,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::EnableWindow,
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
};

const ACCOUNT: i32 = 101;
const ACTION: i32 = 102;
const EDIT: i32 = 103;
const INSTRUCTION: i32 = 104;
const USE: i32 = 105;
const SCOPE: i32 = 106;
const CONSEQUENCE: i32 = 107;
const CANCEL: i32 = 2;
const EXPIRED: isize = 3;

#[derive(PartialEq, Debug)]
pub(super) enum Answer {
    Cancel,
    Expired,
    Use,
}

struct Deadline {
    utc: DateTime<Utc>,
    monotonic: Instant,
}

impl Deadline {
    fn new(expires: DateTime<Utc>) -> Self {
        Self::at(expires, Instant::now(), Utc::now())
    }

    // Fix the maximum lifetime once. A clock rollback or a timer rearm must
    // never extend the initial preview lifetime or the one-minute ceiling.
    fn at(expires: DateTime<Utc>, start: Instant, now: DateTime<Utc>) -> Self {
        let utc = expires.min(now + chrono::Duration::minutes(1));
        Self {
            utc,
            monotonic: start + (utc - now).to_std().unwrap_or_default(),
        }
    }

    fn remaining_at(&self, now: DateTime<Utc>, instant: Instant) -> Duration {
        (self.utc - now)
            .to_std()
            .unwrap_or_default()
            .min(self.monotonic.saturating_duration_since(instant))
    }

    fn remaining(&self) -> Duration {
        self.remaining_at(Utc::now(), Instant::now())
    }
}

struct Prompt {
    account: String,
    scope: String,
    deadline: Deadline,
    english: bool,
    style: RefCell<Option<Rc<Style>>>,
}

impl Prompt {
    fn phrase(&self) -> &'static str {
        if self.english {
            "I agree"
        } else {
            "동의합니다"
        }
    }

    fn is_exact(&self, hwnd: HWND) -> bool {
        // The buffer holds more than either phrase. A suffix must never match.
        let mut input = [0u16; 32];
        let len = unsafe { GetDlgItemTextW(hwnd, EDIT, &mut input) } as usize;
        input[..len]
            .iter()
            .copied()
            .eq(self.phrase().encode_utf16())
    }

    fn show(&self, owner: Option<HWND>) -> Answer {
        if self.deadline.remaining().as_millis() == 0 {
            return Answer::Expired;
        }
        // SAFETY: DialogBox runs synchronously on this thread. The
        // prompt outlives all callbacks and is never stored outside this dialog.
        let result = unsafe {
            DialogBoxParamW(
                GetModuleHandleW(None).ok().map(Into::into),
                PCWSTR(260usize as *const u16),
                owner,
                Some(dialog),
                LPARAM(self as *const Self as isize),
            )
        };
        match result {
            EXPIRED => Answer::Expired,
            n if n == USE as isize && !self.deadline.remaining().is_zero() => Answer::Use,
            _ => Answer::Cancel,
        }
    }
}

pub(super) fn ask(owner: HWND, p: &ResetCreditPreview) -> Answer {
    let Ok(expires) = DateTime::parse_from_rfc3339(&p.expires_at) else {
        return Answer::Expired;
    };
    let scope = match p.grant.reset_type {
        ResetCreditType::Unknown => return Answer::Cancel,
        ResetCreditType::CodexRateLimits => "Codex".to_owned(),
        ResetCreditType::ClaudeRateLimits => {
            let Some(grant) = p
                .inventory
                .claude
                .as_ref()
                .and_then(|i| i.grants.iter().find(|g| g.id == p.grant.id))
            else {
                return Answer::Cancel;
            };
            format!("Claude · {}", claude_label(grant))
        }
    };
    let Some(account) = [&p.email, &p.label]
        .into_iter()
        .find(|v| !v.trim().is_empty() && *v != &p.account)
    else {
        return Answer::Cancel;
    };
    let expiry = qb_tray::client::reset_credits::expiry(&p.grant.expires_at);
    let expires_label = i18n::format("만료: {0}", &[expiry]);
    Prompt {
        account: account.clone(),
        scope: format!("{scope} · {expires_label}"),
        deadline: Deadline::new(expires.to_utc()),
        english: i18n::language() == i18n::UiLanguage::En,
        style: RefCell::default(),
    }
    .show(Some(owner))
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

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn layout(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    let (title, action, warning, label, cancel, use_one) = if p.english {
        (
            "Confirm reset credit use",
            "Use one reset credit to reset the selected limits.",
            "This cannot be undone.",
            "Type “I agree” to continue.",
            "Cancel",
            "Use one reset credit",
        )
    } else {
        (
            "리셋권 사용 확인",
            "리셋권 1개로 선택한 한도를 초기화합니다.",
            "사용한 리셋권은 되돌릴 수 없습니다.",
            "‘동의합니다’를 직접 입력하세요.",
            "취소",
            "리셋권 1개 사용",
        )
    };
    let s = Rc::new(Style::new(hwnd)?);
    // Keep the previous fonts alive until all native controls have switched.
    let _previous = p.style.replace(Some(s.clone()));
    let (max_width, max_height) = s.available();
    // A short work area at high DPI can trade some width for fewer wrapped
    // lines. Keep the text size and both action targets at their normal scale.
    let compact = max_height < 400;
    let pad = if compact { 16 } else { 24 };
    let width = max_width.clamp(320, if compact { 544 } else { 476 });
    let inner = width - 2 * pad;
    let mut y = pad;
    unsafe {
        SetWindowTextW(hwnd, PCWSTR(wide(title).as_ptr()))?;
        for (id, text, font, gap) in [
            (ACCOUNT, p.account.as_str(), Font::Title, 4),
            (SCOPE, p.scope.as_str(), Font::Body, pad - 2),
            (ACTION, action, Font::Strong, 4),
            (CONSEQUENCE, warning, Font::Body, pad - 2),
            (INSTRUCTION, label, Font::Body, 8),
        ] {
            SetDlgItemTextW(hwnd, id, PCWSTR(wide(text).as_ptr()))?;
            // Match the SS_EDITCONTROL labels, including long unbroken identities.
            let dc = GetDC(Some(hwnd));
            let old = SelectObject(dc, s.font(font).into());
            let mut rect = RECT {
                right: s.px(inner),
                ..Default::default()
            };
            let pixels = DrawTextW(
                dc,
                &mut text.encode_utf16().collect::<Vec<_>>(),
                &mut rect,
                DT_CALCRECT | DT_EDITCONTROL | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(hwnd), dc);
            if pixels <= 0 {
                return Err(windows::core::Error::from_thread());
            }
            let h = (pixels * 96 + s.px(96) - 1) / s.px(96) + 2;
            s.place(id, pad, y, inner, h, font)?;
            y += h + gap;
        }
        s.edit(EDIT, pad, y, inner, 38)?;
        y += 38 + pad;
        let use_width = if p.english { 184 } else { 158 };
        let cancel_width = 96.min(inner - use_width - 10);
        for (id, text, x, w, font) in [
            (
                CANCEL,
                cancel,
                width - pad - use_width - 10 - cancel_width,
                cancel_width,
                Font::Body,
            ),
            (
                USE,
                use_one,
                width - pad - use_width,
                use_width,
                Font::Strong,
            ),
        ] {
            SetDlgItemTextW(hwnd, id, PCWSTR(wide(text).as_ptr()))?;
            s.place(id, x, y, w, 38, font)?;
        }
        // Never let a long provider-supplied label push the decision off screen.
        if y + 38 > max_height {
            return Err(windows::core::Error::from_thread());
        }
        s.size(width, (y + 38 + pad).min(max_height))?;
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    Ok(())
}

fn arm_timer(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    // The tray resolves its theme asynchronously after WM_SETTINGCHANGE. Check
    // the cached palette while open, shortening the last tick to the deadline.
    let wait = p.deadline.remaining().as_millis().clamp(1, 500) as u32;
    if unsafe { SetTimer(Some(hwnd), 1, wait, None) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

fn initialize(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    layout(hwnd, p)?;
    unsafe {
        // Owner-drawn buttons cannot carry BS_DEFPUSHBUTTON. Retain Cancel
        // as the dialog default for Enter, even after a complete phrase.
        SendMessageW(hwnd, DM_SETDEFID, Some(WPARAM(CANCEL as usize)), None);
        let edit = GetDlgItem(Some(hwnd), EDIT)?;
        SetWindowSubclass(edit, Some(edit_proc), 1, 0).ok()?;
    }
    arm_timer(hwnd, p)
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    // SAFETY: WM_INITDIALOG receives the live Prompt from Prompt::show.
    // Messages before initialization have no context and cannot accept.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
            if initialize(hwnd, &*(lp.0 as *const Prompt)).is_err() {
                let _ = EndDialog(hwnd, 0);
            }
            return 1;
        }
        let Some(p) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Prompt).as_ref() else {
            return 0;
        };
        let tick = msg == WM_TIMER && wp.0 == 1;
        if (tick || msg == WM_COMMAND) && p.deadline.remaining().is_zero() {
            let _ = EndDialog(hwnd, EXPIRED);
            return 1;
        }
        if tick && arm_timer(hwnd, p).is_err() {
            let _ = EndDialog(hwnd, 0);
            return 1;
        }
        let current = p.style.borrow().clone();
        if let Some(s) = current {
            if msg == WM_DPICHANGED
                || ((tick || matches!(msg, WM_THEMECHANGED | WM_SETTINGCHANGE))
                    && s.p.dark != style::dark())
            {
                if layout(hwnd, p).is_err() {
                    let _ = EndDialog(hwnd, 0);
                }
                return 1;
            }
            if let Some(result) =
                s.message(msg, wp, lp, &[USE], &[SCOPE, CONSEQUENCE], &[EDIT], &[])
            {
                return result;
            }
        }
        let id = (wp.0 & 0xffff) as i32;
        let event = (wp.0 >> 16) as u32;
        if msg == WM_CLOSE || (msg == WM_COMMAND && id == CANCEL) {
            let _ = EndDialog(hwnd, 0);
        } else if msg == WM_COMMAND && id == EDIT && event == EN_CHANGE {
            if let Ok(button) = GetDlgItem(Some(hwnd), USE) {
                let _ = EnableWindow(button, p.is_exact(hwnd));
            }
        } else if msg == WM_COMMAND
            && id == USE
            && event == BN_CLICKED
            && GetDlgItem(Some(hwnd), USE).is_ok_and(|b| b.0 as isize == lp.0)
            && p.is_exact(hwnd)
        {
            let _ = EndDialog(hwnd, USE as isize);
        } else {
            return 0;
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_rollback_cannot_extend_confirmation() {
        let start = Instant::now();
        let now = DateTime::<Utc>::UNIX_EPOCH;
        let earlier = now - chrono::Duration::hours(1);
        for (preview, limit) in [(7, 7), (120, 60)] {
            let expires = now + chrono::Duration::seconds(preview);
            let deadline = Deadline::at(expires, start, now);
            let end = start + Duration::from_secs(limit);
            let last = Duration::from_millis(1);
            assert_eq!(deadline.remaining_at(earlier, end - last), last);
            assert!(deadline.remaining_at(earlier, end).is_zero());
            assert!(deadline.remaining_at(expires, start).is_zero());
        }
    }

    // Isolated native UI probe: no account client, preview token or commit path.
    #[test]
    #[ignore = "driven by the synthetic Windows dialog check"]
    fn synthetic_reset_confirmation() {
        let mode = std::env::var("QB_RESET_DIALOG_CASE").unwrap();
        let prompt = Prompt {
            english: mode.starts_with("en"),
            account: if std::env::var("QB_RESET_DIALOG_LONG").as_deref() == Ok("1") {
                "a-long-account-name-with-no-spaces-or-shortcuts-for-unambiguous-identification@example.invalid".into()
            } else {
                "sample@example.invalid".into()
            },
            scope: if mode.starts_with("en") {
                "Codex · Expires: 12/13 07:20 (in 7 hours)".into()
            } else {
                "Codex · 만료: 12/13 07:20 (7시간 후)".into()
            },
            deadline: Deadline::new(
                Utc::now() + chrono::Duration::seconds(if mode == "expiry" { 2 } else { 30 }),
            ),
            style: RefCell::default(),
        };
        let expected = match mode.as_str() {
            "ko-use" | "en-use" => Answer::Use,
            "expiry" => Answer::Expired,
            _ => Answer::Cancel,
        };
        assert_eq!(prompt.show(None), expected);
    }
}
