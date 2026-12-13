//! Flyout colours and type for both native reset dialogs. Keep actual EDIT and
//! BUTTON controls so the OS still owns IME, accessibility and navigation.
use qb_tray::v2_colors::{Palette, Rgb};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Controls::{
                DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, ODT_BUTTON, WM_MOUSELEAVE,
            },
            Input::KeyboardAndMouse::{
                GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, Result, w},
};

pub fn dark() -> bool {
    #[cfg(test)]
    if let Ok(value) = std::env::var("QB_RESET_DIALOG_DARK") {
        return value == "1";
    }
    super::super::DARK.load(std::sync::atomic::Ordering::Acquire)
}

#[derive(Clone, Copy)]
pub enum Font {
    Title,
    Strong,
    Body,
    Small,
}

pub struct Style {
    hwnd: HWND,
    dpi: i32,
    pub p: Palette,
    fonts: [HFONT; 4],
    surface: HBRUSH,
    field: HBRUSH,
}

impl Drop for Style {
    fn drop(&mut self) {
        unsafe {
            for font in self.fonts {
                let _ = DeleteObject(font.into());
            }
            let _ = DeleteObject(self.surface.into());
            let _ = DeleteObject(self.field.into());
        }
    }
}

impl Style {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let dpi = super::super::dpi::effective(hwnd) as i32;
        #[cfg(test)]
        let dpi = std::env::var("QB_RESET_DIALOG_DPI")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| (96..=384).contains(v))
            .unwrap_or(dpi);
        let p = Palette::new(dark());
        unsafe {
            super::super::apply_window_theme(hwnd, p.dark);
            let fonts = [
                (21, FW_SEMIBOLD),
                (15, FW_SEMIBOLD),
                (15, FW_NORMAL),
                (13, FW_NORMAL),
            ]
            .map(|(height, weight)| {
                CreateFontW(
                    -((height * dpi + 48) / 96),
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    DEFAULT_PITCH.0 as u32,
                    w!("Segoe UI"),
                )
            });
            let s = Self {
                hwnd,
                dpi,
                p,
                fonts,
                surface: CreateSolidBrush(color(p.surface)),
                field: CreateSolidBrush(color(p.button)),
            };
            if s.fonts.iter().any(HFONT::is_invalid)
                || s.surface.is_invalid()
                || s.field.is_invalid()
            {
                return Err(Error::from_thread());
            }
            Ok(s)
        }
    }

    pub fn font(&self, font: Font) -> HFONT {
        self.fonts[font as usize]
    }

    pub fn px(&self, dip: i32) -> i32 {
        (dip as f32 * self.dpi as f32 / 96.).round() as i32
    }

    // Work in client DIPs, reserving the real non-client frame on this monitor.
    fn bounds(&self) -> (RECT, RECT, i32, i32) {
        unsafe {
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(
                MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            );
            let mut window = RECT::default();
            let mut client = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut window);
            let _ = GetClientRect(self.hwnd, &mut client);
            (
                monitor.rcWork,
                window,
                window.right - window.left - client.right,
                window.bottom - window.top - client.bottom,
            )
        }
    }

    pub fn available(&self) -> (i32, i32) {
        let (area, _, dx, dy) = self.bounds();
        (
            (area.right - area.left - dx) * 96 / self.dpi,
            (area.bottom - area.top - dy) * 96 / self.dpi,
        )
    }

    pub fn size(&self, width: i32, height: i32) -> Result<()> {
        let (area, window, dx, dy) = self.bounds();
        let w = self.px(width) + dx;
        let h = self.px(height) + dy;
        let x = ((window.left + window.right - w) / 2)
            .min(area.right - w)
            .max(area.left);
        let y = ((window.top + window.bottom - h) / 2)
            .min(area.bottom - h)
            .max(area.top);
        unsafe { SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER) }
    }

    pub fn place(&self, id: i32, x: i32, y: i32, w: i32, h: i32, font: Font) -> Result<()> {
        unsafe {
            let child = GetDlgItem(Some(self.hwnd), id)?;
            if GetWindowLongW(child, GWL_STYLE) & BS_TYPEMASK == BS_OWNERDRAW
                && SendMessageW(child, WM_GETDLGCODE, None, None).0 as u32 & DLGC_BUTTON != 0
            {
                SetWindowSubclass(child, Some(button_hover), 1, 0).ok()?;
            }
            SendMessageW(
                child,
                WM_SETFONT,
                Some(WPARAM(self.font(font).0 as usize)),
                Some(LPARAM(1)),
            );
            SetWindowPos(
                child,
                None,
                self.px(x),
                self.px(y),
                self.px(w),
                self.px(h),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
    }

    pub fn edit(&self, id: i32, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
        self.place(id, x + 10, y + 7, w - 20, h - 14, Font::Body)
    }

    fn edit_rect(&self, id: i32) -> Option<(HWND, RECT)> {
        unsafe {
            let edit = GetDlgItem(Some(self.hwnd), id).ok()?;
            if GetWindowLongW(edit, GWL_STYLE) as u32 & WS_VISIBLE.0 == 0 {
                return None;
            }
            let mut r = RECT::default();
            GetWindowRect(edit, &mut r).ok()?;
            let mut origin = POINT::default();
            MapWindowPoints(None, Some(self.hwnd), std::slice::from_mut(&mut origin));
            let _ = OffsetRect(&mut r, origin.x, origin.y);
            let _ = InflateRect(&mut r, self.px(10), self.px(7));
            Some((edit, r))
        }
    }

    pub fn background(&self, dc: HDC, edits: &[i32]) {
        unsafe {
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            FillRect(dc, &client, self.surface);
            for &id in edits {
                if let Some((edit, r)) = self.edit_rect(id) {
                    let focus = GetFocus() == edit;
                    let border = if focus {
                        self.p.accent
                    } else {
                        self.p.check_border
                    };
                    rounded(dc, r, self.px(5), border);
                    rounded(
                        dc,
                        inset(r, self.px(if focus { 2 } else { 1 })),
                        self.px(4),
                        self.p.button,
                    );
                }
            }
        }
    }

    // Called from the owning dialog procedure with its original Windows message.
    #[allow(clippy::too_many_arguments)]
    pub fn message(
        &self,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        primary: &[i32],
        muted: &[i32],
        edits: &[i32],
        danger: &[i32],
    ) -> Option<isize> {
        unsafe {
            match msg {
                WM_ERASEBKGND => {
                    self.background(HDC(wp.0 as _), edits);
                    Some(1)
                }
                WM_CTLCOLORDLG => Some(self.surface.0 as isize),
                WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
                    let id = GetDlgCtrlID(HWND(lp.0 as _));
                    let dc = HDC(wp.0 as _);
                    let fg = if muted.contains(&id) {
                        self.p.secondary
                    } else {
                        self.p.text
                    };
                    let (bg, brush) = if edits.contains(&id) {
                        (self.p.button, self.field)
                    } else {
                        (self.p.surface, self.surface)
                    };
                    SetTextColor(dc, color(fg));
                    SetBkColor(dc, color(bg));
                    Some(brush.0 as isize)
                }
                WM_DRAWITEM if lp.0 != 0 => {
                    let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                    if item.CtlType != ODT_BUTTON {
                        return None;
                    }
                    let id = item.CtlID as i32;
                    self.button(item, primary.contains(&id), danger.contains(&id));
                    Some(1)
                }
                WM_COMMAND if matches!((wp.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => {
                    let id = (wp.0 & 0xffff) as i32;
                    if edits.contains(&id)
                        && let Some((_, rect)) = self.edit_rect(id)
                    {
                        let _ = InvalidateRect(Some(self.hwnd), Some(&rect), true);
                    }
                    None
                }
                WM_LBUTTONDOWN => {
                    let point = POINT {
                        x: lp.0 as i16 as i32,
                        y: (lp.0 >> 16) as i16 as i32,
                    };
                    for &id in edits {
                        if let Some((edit, rect)) = self.edit_rect(id)
                            && PtInRect(&rect, point).as_bool()
                        {
                            let _ = SetFocus(Some(edit));
                            return Some(1);
                        }
                    }
                    None
                }
                _ => None,
            }
        }
    }

    fn button(&self, item: &DRAWITEMSTRUCT, primary: bool, danger: bool) {
        let p = self.p;
        let dc = item.hDC;
        let mut rect = item.rcItem;
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        fill(dc, rect, p.surface);
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            rounded(dc, rect, self.px(7), p.focus_outer);
            rounded(dc, inset(rect, self.px(2)), self.px(5), p.surface);
            rect = inset(rect, self.px(3));
        }
        let (mut bg, ink) = if disabled {
            (p.track, p.secondary)
        } else if primary {
            (p.accent, p.on_accent)
        } else {
            (p.button, if danger { p.bad } else { p.text })
        };
        if !disabled && (pressed || hovered(item.hwndItem)) {
            let blend = |a: u8, b: u8| {
                (a as i32 + (b as i32 - a as i32) / if pressed { 6 } else { 12 }) as u8
            };
            bg = Rgb(blend(bg.0, ink.0), blend(bg.1, ink.1), blend(bg.2, ink.2));
        }
        if !primary && !disabled {
            rounded(dc, rect, self.px(5), p.button_border);
            rect = inset(rect, self.px(1));
        }
        rounded(dc, rect, self.px(4), bg);
        unsafe {
            let mut text = [0; 256];
            let count = GetWindowTextW(item.hwndItem, &mut text) as usize;
            let font = HFONT(SendMessageW(item.hwndItem, WM_GETFONT, None, None).0 as _);
            draw_text(dc, rect, &mut text[..count], font, ink, DT_CENTER);
        }
    }
}

pub fn hovered(hwnd: HWND) -> bool {
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor).is_ok() && WindowFromPoint(cursor) == hwnd }
}

unsafe extern "system" fn button_hover(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    hot: usize,
) -> LRESULT {
    unsafe {
        if (msg == WM_MOUSEMOVE && hot == 0) || msg == WM_MOUSELEAVE {
            if msg == WM_MOUSEMOVE {
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
            }
            let _ = SetWindowSubclass(
                hwnd,
                Some(button_hover),
                id,
                usize::from(msg == WM_MOUSEMOVE),
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

pub fn color(rgb: Rgb) -> COLORREF {
    COLORREF(u32::from_le_bytes([rgb.0, rgb.1, rgb.2, 0]))
}

pub fn fill(dc: HDC, r: RECT, rgb: Rgb) {
    unsafe {
        let old = SetDCBrushColor(dc, color(rgb));
        FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
        SetDCBrushColor(dc, old);
    }
}

fn inset(mut r: RECT, distance: i32) -> RECT {
    unsafe {
        let _ = InflateRect(&mut r, -distance, -distance);
    }
    r
}

pub fn rounded(dc: HDC, r: RECT, radius: i32, rgb: Rgb) {
    unsafe {
        let saved = SaveDC(dc);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, color(rgb));
        let _ = RoundRect(
            dc,
            r.left,
            r.top,
            r.right + 1,
            r.bottom + 1,
            radius * 2,
            radius * 2,
        );
        let _ = RestoreDC(dc, saved);
    }
}

pub fn label(dc: HDC, r: RECT, value: &str, font: HFONT, rgb: Rgb) {
    draw_text(
        dc,
        r,
        &mut value.encode_utf16().collect::<Vec<_>>(),
        font,
        rgb,
        DT_LEFT,
    );
}

fn draw_text(
    dc: HDC,
    mut r: RECT,
    text: &mut [u16],
    font: HFONT,
    rgb: Rgb,
    align: DRAW_TEXT_FORMAT,
) {
    unsafe {
        let previous = SaveDC(dc);
        SelectObject(dc, font.into());
        SetTextColor(dc, color(rgb));
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            text,
            &mut r,
            align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        let _ = RestoreDC(dc, previous);
    }
}
