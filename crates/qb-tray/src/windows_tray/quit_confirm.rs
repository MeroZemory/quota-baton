//! Quitting quota-baton needs the configured language's phrase, typed into a
//! native, IME-aware dialog. Paste and Enter alone never quit.
use super::reset_confirm::style::{self, Font, Style};
use qb_tray::{
    i18n::{self, UiLanguage},
    quit_phrase::{self, Hint, QUIT_DRAIN_SECS},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, DrawTextW, GetDC,
            InvalidateRect, ReleaseDC, SelectObject,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{
                NotificationKind_ActionAborted, NotificationProcessing_ImportantMostRecent,
                UiaHostProviderFromHwnd, UiaRaiseNotificationEvent,
            },
            Input::{
                Ime::{GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext},
                KeyboardAndMouse::{EnableWindow, GetFocus, GetKeyState, IsWindowEnabled},
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{BSTR, PCWSTR},
};

const HEADING: i32 = 201;
const EFFECT: i32 = 202;
const DETAIL: i32 = 203;
const INSTRUCTION: i32 = 204;
const EDIT: i32 = 205;
const HINT: i32 = 206;
const CANCEL: i32 = 2;
const QUIT: i32 = 207;
/// Private default id: every Enter arrives as this command and is handled by
/// the current focus, never as an implicit button press.
const ENTER: i32 = 208;
const TEMPLATE: usize = 264;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_GETSEL: u32 = 0x00B0;
const VK_INSERT: usize = 0x2D;
const VK_SHIFT: i32 = 0x10;
const CTRL_V: usize = 0x16;
const VK_RETURN: usize = 0x0D;
/// lParam bit 30 of a key message: the key was already down (auto-repeat).
const KEY_WAS_DOWN: isize = 1 << 30;

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub(super) enum Answer {
    Cancel,
    Quit,
}

thread_local! {
    // The open confirmation, so a second request focuses it instead of
    // opening another window.
    static OPEN: Cell<isize> = const { Cell::new(0) };
}

fn open() -> Option<HWND> {
    let handle = OPEN.with(Cell::get);
    let hwnd = HWND(handle as _);
    (handle != 0 && unsafe { IsWindow(Some(hwnd)) }.as_bool()).then_some(hwnd)
}

/// Bring the open confirmation forward. False when none is open.
pub(super) fn bring_to_front() -> bool {
    let Some(hwnd) = open() else {
        return false;
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

struct Prompt {
    language: UiLanguage,
    style: RefCell<Option<Rc<Style>>>,
    paste_refused: Cell<bool>,
    enter_on_mismatch: Cell<bool>,
    hint: Cell<Hint>,
}

struct Text {
    caption: &'static str,
    heading: &'static str,
    effect: &'static str,
    detail: String,
    instruction: &'static str,
    paste: &'static str,
    wrong_mode: &'static str,
    unfinished: &'static str,
    mismatch: &'static str,
    cancel: &'static str,
    quit: &'static str,
}

fn text(language: UiLanguage) -> Text {
    if language == UiLanguage::En {
        Text {
            caption: "Quit quota-baton",
            heading: "Quit quota-baton?",
            effect: "The tray and the proxy both stop.",
            detail: format!(
                "New requests are refused right away. Requests in progress get up to {QUIT_DRAIN_SECS} seconds to finish; anything longer is cut off. Until you start quota-baton again, Claude Code and Codex requests routed through it fail."
            ),
            instruction: "To continue, type “quit” below.",
            paste: "Pasting is turned off. Type the phrase.",
            wrong_mode: "You are typing in Korean. Press the 한/영 key, then type again.",
            unfinished: "Not finished yet. Type “quit” in full.",
            mismatch: "That does not match. Type “quit” exactly.",
            cancel: "Cancel",
            quit: "Quit",
        }
    } else {
        Text {
            caption: "quota-baton 종료",
            heading: "quota-baton을 종료할까요?",
            effect: "트레이와 프록시가 함께 꺼집니다.",
            detail: format!(
                "새 요청은 바로 받지 않습니다. 처리 중인 요청은 {QUIT_DRAIN_SECS}초까지 기다리고, 그보다 오래 걸리는 요청은 중간에 끊깁니다. 다시 켤 때까지 quota-baton을 거치는 Claude Code와 Codex 요청은 실패합니다."
            ),
            instruction: "계속하려면 아래에 ‘종료합니다’를 직접 입력하세요.",
            paste: "붙여넣기는 쓸 수 없습니다. 직접 입력하세요.",
            wrong_mode: "영문으로 입력되고 있습니다. 한/영 키를 누른 뒤 다시 입력하세요.",
            unfinished: "아직 다 입력하지 않았습니다. ‘종료합니다’를 끝까지 입력하세요.",
            mismatch: "문구가 다릅니다. ‘종료합니다’를 그대로 입력하세요.",
            cancel: "취소",
            quit: "종료",
        }
    }
}

impl Text {
    fn hint(&self, hint: Hint) -> &'static str {
        match hint {
            Hint::None => "",
            Hint::PasteRefused => self.paste,
            Hint::WrongKeyboardMode => self.wrong_mode,
            Hint::Unfinished => self.unfinished,
            Hint::Mismatch => self.mismatch,
        }
    }
}

impl Prompt {
    fn new(language: UiLanguage) -> Self {
        Self {
            language,
            style: RefCell::default(),
            paste_refused: Cell::new(false),
            enter_on_mismatch: Cell::new(false),
            hint: Cell::new(Hint::None),
        }
    }

    fn input(&self, hwnd: HWND) -> String {
        // Twice the edit limit, so truncation cannot turn a longer text into
        // a match.
        let mut input = [0u16; 64];
        let len = unsafe { GetDlgItemTextW(hwnd, EDIT, &mut input) } as usize;
        let text = &input[..len.min(input.len())];
        let Ok(edit) = (unsafe { GetDlgItem(Some(hwnd), EDIT) }) else {
            return String::from_utf16_lossy(text);
        };
        // Review M1: the syllable a Korean IME is still composing is not in
        // the EDIT text; count it where the caret is (`with_composition`).
        let (mut start, mut end) = (0u32, 0u32);
        let mut composing = [0u16; 16];
        let mut composed = 0;
        unsafe {
            SendMessageW(
                edit,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );
            let context = ImmGetContext(edit);
            if !context.is_invalid() {
                let bytes = ImmGetCompositionStringW(
                    context,
                    GCS_COMPSTR,
                    Some(composing.as_mut_ptr().cast()),
                    std::mem::size_of_val(&composing) as u32,
                );
                composed = (bytes.max(0) as usize / 2).min(composing.len());
                let _ = ImmReleaseContext(edit, context);
            }
        }
        quit_phrase::with_composition(text, (start as usize, end as usize), &composing[..composed])
    }

    fn matches(&self, hwnd: HWND) -> bool {
        quit_phrase::matches(&self.input(hwnd), self.language)
    }

    /// Enable [종료] exactly while the phrase matches, and show the hint.
    fn refresh(&self, hwnd: HWND) {
        let input = self.input(hwnd);
        unsafe {
            if let Ok(button) = GetDlgItem(Some(hwnd), QUIT) {
                let _ = EnableWindow(button, quit_phrase::matches(&input, self.language));
            }
        }
        let hint = quit_phrase::hint(
            &input,
            self.language,
            self.paste_refused.get(),
            self.enter_on_mismatch.get(),
        );
        if hint != self.hint.replace(hint) {
            let value = text(self.language).hint(hint);
            unsafe {
                let _ = SetDlgItemTextW(hwnd, HINT, PCWSTR(wide(value).as_ptr()));
            }
            if hint != Hint::None {
                announce(hwnd, value);
            }
        }
    }

    fn show(&self, owner: Option<HWND>) -> Answer {
        // SAFETY: DialogBox runs synchronously on this thread. The prompt
        // outlives all callbacks and is never stored outside this dialog.
        let result = unsafe {
            DialogBoxParamW(
                GetModuleHandleW(None).ok().map(Into::into),
                PCWSTR(TEMPLATE as *const u16),
                owner,
                Some(dialog),
                LPARAM(self as *const Self as isize),
            )
        };
        if result == QUIT as isize {
            Answer::Quit
        } else {
            Answer::Cancel
        }
    }
}

/// Ask for the typed confirmation. The owner (the flyout) is disabled while
/// the dialog is open; destroying it ends the dialog as a cancel.
pub(super) fn ask(owner: HWND) -> Answer {
    if bring_to_front() {
        return Answer::Cancel;
    }
    Prompt::new(i18n::language()).show(Some(owner))
}

fn announce(hwnd: HWND, value: &str) {
    // Screen readers hear the hint; a failure only loses the announcement.
    unsafe {
        if let Ok(provider) = UiaHostProviderFromHwnd(hwnd) {
            let _ = UiaRaiseNotificationEvent(
                &provider,
                NotificationKind_ActionAborted,
                NotificationProcessing_ImportantMostRecent,
                &BSTR::from(value),
                &BSTR::from("quota-baton-quit-hint"),
            );
        }
    }
}

fn prompt_of<'a>(dialog: HWND) -> Option<&'a Prompt> {
    // SAFETY: set at WM_INITDIALOG to the Prompt that outlives the dialog.
    unsafe { (GetWindowLongPtrW(dialog, GWLP_USERDATA) as *const Prompt).as_ref() }
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        // Every paste channel and the context menu (Paste, Undo, reconversion,
        // Unicode control characters) are refused. Text stays unchanged.
        let shift = GetKeyState(VK_SHIFT) < 0;
        let paste = msg == WM_PASTE
            || (msg == WM_CHAR && wp.0 == CTRL_V)
            || (msg == WM_KEYDOWN && wp.0 == VK_INSERT && shift);
        if paste {
            if let Ok(dialog) = GetParent(hwnd)
                && let Some(p) = prompt_of(dialog)
            {
                p.paste_refused.set(true);
                p.refresh(dialog);
            }
            return LRESULT(0);
        }
        if msg == WM_CONTEXTMENU {
            return LRESULT(0);
        }
        // Composing changes what the user sees but sends no EN_CHANGE: refresh
        // so [종료] enables on the last jamo without another key.
        if matches!(msg, WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION) {
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            if let Ok(dialog) = GetParent(hwnd)
                && let Some(p) = prompt_of(dialog)
            {
                p.refresh(dialog);
            }
            return result;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

/// Review S1: holding Enter must not quit. The dialog manager turns every Enter
/// key-down, auto-repeats included, into the default command, so a held Enter
/// would first move focus to [종료] and then press it. [종료] claims a repeated
/// Enter instead; a button ignores Enter, so only a fresh key-down quits.
unsafe extern "system" fn quit_button_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_GETDLGCODE
            && let Some(key) = (lp.0 as *const MSG).as_ref()
            && key.message == WM_KEYDOWN
            && key.wParam.0 == VK_RETURN
            && key.lParam.0 & KEY_WAS_DOWN != 0
        {
            return LRESULT(DefSubclassProc(hwnd, msg, wp, lp).0 | DLGC_WANTMESSAGE as isize);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn measure(
    hwnd: HWND,
    s: &Style,
    value: &str,
    font: Font,
    inner: i32,
) -> windows::core::Result<i32> {
    // Match the SS_EDITCONTROL labels.
    unsafe {
        let dc = GetDC(Some(hwnd));
        let old = SelectObject(dc, s.font(font).into());
        let mut rect = RECT {
            right: s.px(inner),
            ..Default::default()
        };
        let pixels = DrawTextW(
            dc,
            &mut value.encode_utf16().collect::<Vec<_>>(),
            &mut rect,
            DT_CALCRECT | DT_EDITCONTROL | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        ReleaseDC(Some(hwnd), dc);
        if pixels <= 0 {
            return Err(windows::core::Error::from_thread());
        }
        Ok((pixels * 96 + s.px(96) - 1) / s.px(96) + 2)
    }
}

fn layout(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    let t = text(p.language);
    let s = Rc::new(Style::new(hwnd)?);
    // Keep the previous fonts alive until all native controls have switched.
    let _previous = p.style.replace(Some(s.clone()));
    let (max_width, max_height) = s.available();
    let compact = max_height < 400;
    let pad = if compact { 16 } else { 24 };
    let width = max_width.clamp(320, if compact { 544 } else { 476 });
    let inner = width - 2 * pad;
    let mut y = pad;
    unsafe {
        SetWindowTextW(hwnd, PCWSTR(wide(t.caption).as_ptr()))?;
        for (id, value, font, gap) in [
            (HEADING, t.heading, Font::Title, 8),
            (EFFECT, t.effect, Font::Strong, 4),
            (DETAIL, t.detail.as_str(), Font::Body, pad - 2),
            (INSTRUCTION, t.instruction, Font::Body, 8),
        ] {
            SetDlgItemTextW(hwnd, id, PCWSTR(wide(value).as_ptr()))?;
            let h = measure(hwnd, &s, value, font, inner)?;
            s.place(id, pad, y, inner, h, font)?;
            y += h + gap;
        }
        s.edit(EDIT, pad, y, inner, 38)?;
        y += 38 + 6;
        // Reserve the tallest hint so the window never resizes when one shows.
        let mut hint_height = 0;
        for value in [t.paste, t.wrong_mode, t.unfinished, t.mismatch] {
            hint_height = hint_height.max(measure(hwnd, &s, value, Font::Small, inner)?);
        }
        SetDlgItemTextW(hwnd, HINT, PCWSTR(wide(t.hint(p.hint.get())).as_ptr()))?;
        s.place(HINT, pad, y, inner, hint_height, Font::Small)?;
        y += hint_height + pad - 6;
        for (id, value, x) in [
            (CANCEL, t.cancel, width - pad - 96 - 10 - 96),
            (QUIT, t.quit, width - pad - 96),
        ] {
            SetDlgItemTextW(hwnd, id, PCWSTR(wide(value).as_ptr()))?;
            s.place(id, x, y, 96, 38, Font::Body)?;
        }
        // Content that does not fit the work area fails closed (a cancel).
        if y + 38 + pad > max_height {
            return Err(windows::core::Error::from_thread());
        }
        s.size(width, y + 38 + pad)?;
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    Ok(())
}

fn initialize(hwnd: HWND, p: &Prompt) -> windows::core::Result<()> {
    layout(hwnd, p)?;
    unsafe {
        SendMessageW(hwnd, DM_SETDEFID, Some(WPARAM(ENTER as usize)), None);
        let edit = GetDlgItem(Some(hwnd), EDIT)?;
        SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(32)), None);
        SetWindowSubclass(edit, Some(edit_proc), 1, 0).ok()?;
        let quit = GetDlgItem(Some(hwnd), QUIT)?;
        SetWindowSubclass(quit, Some(quit_button_proc), 7, 0).ok()?;
        // The tray resolves its theme asynchronously; check the palette while open.
        if SetTimer(Some(hwnd), 1, 500, None) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

/// The final check for both a click and an Enter on [종료].
fn quit_allowed(hwnd: HWND, p: &Prompt) -> bool {
    unsafe {
        GetDlgItem(Some(hwnd), QUIT).is_ok_and(|b| IsWindowEnabled(b).as_bool()) && p.matches(hwnd)
    }
}

fn enter(hwnd: HWND, p: &Prompt) {
    unsafe {
        let focus = GetFocus();
        let on = |id| GetDlgItem(Some(hwnd), id).is_ok_and(|c| c == focus);
        if on(CANCEL) {
            let _ = EndDialog(hwnd, CANCEL as isize);
        } else if on(QUIT) {
            if quit_allowed(hwnd, p) {
                let _ = EndDialog(hwnd, QUIT as isize);
            }
        } else if on(EDIT) {
            if p.matches(hwnd) {
                // Enter in the field never quits: it moves to [종료].
                if let Ok(button) = GetDlgItem(Some(hwnd), QUIT) {
                    SendMessageW(
                        hwnd,
                        WM_NEXTDLGCTL,
                        Some(WPARAM(button.0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
            } else if !p.input(hwnd).trim().is_empty() {
                p.enter_on_mismatch.set(true);
                p.refresh(hwnd);
            }
        }
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    // SAFETY: WM_INITDIALOG receives the live Prompt from Prompt::show.
    // Messages before initialization have no context and cannot quit.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
            OPEN.with(|open| open.set(hwnd.0 as isize));
            if initialize(hwnd, &*(lp.0 as *const Prompt)).is_err() {
                let _ = EndDialog(hwnd, 0);
            }
            // Initial focus on the edit, the first tab stop.
            return 1;
        }
        if msg == WM_NCDESTROY || msg == WM_DESTROY {
            OPEN.with(|open| {
                if open.get() == hwnd.0 as isize {
                    open.set(0);
                }
            });
            return 0;
        }
        let Some(p) = prompt_of(hwnd) else {
            return 0;
        };
        let tick = msg == WM_TIMER && wp.0 == 1;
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
            if let Some(result) = s.message(msg, wp, lp, &[], &[DETAIL, HINT], &[EDIT], &[QUIT]) {
                return result;
            }
        }
        if tick {
            return 1;
        }
        let id = (wp.0 & 0xffff) as i32;
        let event = (wp.0 >> 16) as u32;
        if msg == WM_CLOSE || (msg == WM_COMMAND && id == CANCEL) {
            let _ = EndDialog(hwnd, CANCEL as isize);
        } else if msg == WM_COMMAND && id == ENTER {
            enter(hwnd, p);
        } else if msg == WM_COMMAND && id == EDIT && event == EN_CHANGE {
            p.paste_refused.set(false);
            p.enter_on_mismatch.set(false);
            p.refresh(hwnd);
        } else if msg == WM_COMMAND
            && id == QUIT
            && event == BN_CLICKED
            && GetDlgItem(Some(hwnd), QUIT).is_ok_and(|b| b.0 as isize == lp.0)
            && quit_allowed(hwnd, p)
        {
            let _ = EndDialog(hwnd, QUIT as isize);
        } else {
            return 0;
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Isolated native UI probe: no tray, no core, no shutdown request. Driven
    // by the synthetic dialog check with QB_QUIT_DIALOG_CASE=<lang>-<case>.
    #[test]
    #[ignore = "driven by the synthetic Windows dialog check"]
    fn synthetic_quit_confirmation() {
        let mode = std::env::var("QB_QUIT_DIALOG_CASE").unwrap();
        let language = if mode.starts_with("en") {
            UiLanguage::En
        } else {
            UiLanguage::Ko
        };
        let expected = if mode.ends_with("-quit") || mode.ends_with("-enter-enter") {
            Answer::Quit
        } else {
            Answer::Cancel
        };
        if mode.ends_with("-ime") {
            // SAFETY: a thread timer on this thread fires inside the modal loop.
            unsafe { SetTimer(None, 0, 300, Some(ime_tick)) };
        }
        assert_eq!(Prompt::new(language).show(None), expected);
        if mode.ends_with("-ime") {
            let (text, enabled) = IME.with(|r| r.take()).expect("the IME probe did not run");
            println!("edit text while composing: {text:?}; [quit] enabled: {enabled}");
            assert!(
                enabled,
                "[quit] stayed disabled while the IME composed the last syllable"
            );
        }
    }

    thread_local! {
        static IME: std::cell::RefCell<Option<(String, bool)>> = const { std::cell::RefCell::new(None) };
        static STAGE: Cell<u8> = const { Cell::new(0) };
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn LoadKeyboardLayoutW(id: PCWSTR, flags: u32) -> isize;
    }

    /// Review M1 probe: type "종료합니", then let the Korean IME compose "다"
    /// without committing it, and record whether [종료] is enabled.
    unsafe extern "system" fn ime_tick(_: HWND, _: u32, id: usize, _: u32) {
        use windows::Win32::UI::Input::{
            Ime::{ImmSetCompositionStringW, ImmSetOpenStatus, SCS_SETSTR},
            KeyboardAndMouse::SetFocus,
        };
        unsafe {
            let dialog = HWND(OPEN.with(|o| o.get()) as *mut _);
            let (Ok(edit), Ok(quit)) = (
                GetDlgItem(Some(dialog), EDIT),
                GetDlgItem(Some(dialog), QUIT),
            ) else {
                return;
            };
            if STAGE.replace(STAGE.get() + 1) == 0 {
                for unit in "종료합니".encode_utf16() {
                    SendMessageW(edit, WM_CHAR, Some(WPARAM(unit as usize)), Some(LPARAM(1)));
                }
                let korean = wide("00000412");
                assert_ne!(
                    LoadKeyboardLayoutW(PCWSTR(korean.as_ptr()), 1),
                    0,
                    "Korean layout"
                );
                let _ = SetFocus(Some(edit));
                let context = ImmGetContext(edit);
                assert!(!context.is_invalid(), "no input context");
                let _ = ImmSetOpenStatus(context, true);
                let syllable = wide("다");
                assert!(
                    ImmSetCompositionStringW(
                        context,
                        SCS_SETSTR,
                        Some(syllable.as_ptr().cast()),
                        2,
                        None,
                        0
                    )
                    .as_bool(),
                    "the IME refused the composition"
                );
                let _ = ImmReleaseContext(edit, context);
                return;
            }
            let mut text = [0u16; 64];
            let len = GetWindowTextW(edit, &mut text) as usize;
            IME.with(|r| {
                *r.borrow_mut() = Some((
                    String::from_utf16_lossy(&text[..len]),
                    IsWindowEnabled(quit).as_bool(),
                ))
            });
            let _ = KillTimer(None, id);
            let _ = EndDialog(dialog, CANCEL as isize);
        }
    }
}
