//! The final reset-credit action is available only in this native, IME-aware dialog.
use chrono::{DateTime, Utc};
use qb_proto::{reset_credit_action::ResetCreditPreview, reset_credits::ResetCreditType};
use qb_tray::{client::reset_credits::claude_label, i18n};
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

const EDIT: i32 = 103;
const USE: i32 = 105;
const CANCEL: i32 = 2;
const EXPIRED: isize = 3;

#[derive(PartialEq, Debug)]
pub(super) enum Answer {
    Cancel,
    Expired,
    Use,
}

struct Prompt {
    account: String,
    expires: DateTime<Utc>,
    english: bool,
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
        let left = self.expires - Utc::now();
        if left.num_milliseconds() <= 0 {
            return Answer::Expired;
        }
        // SAFETY: DialogBox runs synchronously on this thread. The immutable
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
            n if n == USE as isize && self.expires > Utc::now() => Answer::Use,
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
        account: format!("{scope} · {expires_label}\r\n{account}"),
        expires: expires.to_utc(),
        english: i18n::language() == i18n::UiLanguage::En,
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

fn initialize(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    let (title, warning, label, cancel, use_one) = if p.english {
        (
            "Confirm reset credit use",
            "This will use one reset credit and reset the selected limits. This cannot be undone.",
            "Type “I agree” to enable the button.",
            "Cancel",
            "Use one reset credit",
        )
    } else {
        (
            "리셋권 사용 확인",
            "리셋권 1개를 사용해 선택한 한도를 초기화합니다.\r\n사용한 리셋권은 되돌릴 수 없습니다.",
            "‘동의합니다’를 직접 입력하세요.",
            "취소",
            "리셋권 1개 사용",
        )
    };
    unsafe {
        SetWindowTextW(hwnd, PCWSTR(wide(title).as_ptr()))?;
        for (id, text) in [
            (101, p.account.as_str()),
            (102, warning),
            (104, label),
            (CANCEL, cancel),
            (USE, use_one),
        ] {
            SetDlgItemTextW(hwnd, id, PCWSTR(wide(text).as_ptr()))?;
        }
        let edit = GetDlgItem(Some(hwnd), EDIT)?;
        SetWindowSubclass(edit, Some(edit_proc), 1, 0).ok()?;
        let wait = (p.expires - Utc::now()).num_milliseconds().clamp(1, 60_000) as u32;
        if SetTimer(Some(hwnd), 1, wait, None) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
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
        let id = (wp.0 & 0xffff) as i32;
        let event = (wp.0 >> 16) as u32;
        if (msg == WM_TIMER && wp.0 == 1) || (msg == WM_COMMAND && Utc::now() >= p.expires) {
            let _ = EndDialog(hwnd, EXPIRED);
        } else if msg == WM_CLOSE || (msg == WM_COMMAND && id == CANCEL) {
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

    // Isolated native UI probe: no account client, preview token or commit path.
    #[test]
    #[ignore = "driven by the synthetic Windows dialog check"]
    fn synthetic_reset_confirmation() {
        let mode = std::env::var("QB_RESET_DIALOG_CASE").unwrap();
        let prompt = Prompt {
            english: mode.starts_with("en"),
            account: if mode.starts_with("en") {
                "Codex · Expires: 12/13 07:20 (in 7 hours)\r\nsample@example.invalid".into()
            } else {
                "Codex · 만료: 12/13 07:20 (7시간 후)\r\nsample@example.invalid".into()
            },
            expires: Utc::now() + chrono::Duration::seconds(if mode == "expiry" { 2 } else { 30 }),
        };
        let expected = match mode.as_str() {
            "ko-use" | "en-use" => Answer::Use,
            "expiry" => Answer::Expired,
            _ => Answer::Cancel,
        };
        assert_eq!(prompt.show(None), expected);
    }
}
