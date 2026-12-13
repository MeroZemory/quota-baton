//! Keep Win32's list, edit, button and keyboard semantics. The list exposes
//! complete strings to UI Automation even when a long name is ellipsized.
use super::super::reset_confirm::style::{self, Font, Style};
use super::*;
use std::{cell::Cell, rc::Rc};
use windows::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        GetDC, GetTextMetricsW, HDC, InvalidateRect, ReleaseDC, SelectObject, SetTextColor,
        TEXTMETRICW,
    },
    UI::{
        Controls::{
            DRAWITEMSTRUCT, EM_GETLINECOUNT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, ShowScrollBar,
        },
        Input::KeyboardAndMouse::GetFocus,
    },
};

const TITLE: i32 = 415;
const COUNT: i32 = 416;
const SECTION: i32 = 417;
const PANEL_RULE: i32 = 418;
const FOOT_RULE: i32 = 419;
const GUIDE: i32 = 420;

struct Row {
    name: String,
    subtitle: String,
    state: &'static str,
    on: bool,
}

impl Row {
    fn new(status: &Status, a: &Account) -> Self {
        // The core joins the user label and email with a middle dot. Keep the
        // full recipient (including any disambiguating ID) on the native item.
        let identity = account_label(status, a);
        let (name, extra) = identity.split_once(" · ").unwrap_or((&identity, ""));
        let provider = provider(&a.provider);
        let named = !name.contains('@')
            && name
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word.eq_ignore_ascii_case(provider))
            && !status
                .accounts
                .iter()
                .any(|other| other.provider != a.provider && other.label == a.label);
        let mut secondary = Vec::new();
        if !named {
            secondary.push(provider.to_owned());
        }
        if !extra.is_empty() {
            secondary.push(extra.to_owned());
        }
        if let Some(expiry) = &a.expires_at {
            secondary.push(format!("{} {}", tr("만료 예정", "Expires"), at(expiry)));
        }
        Self {
            name: name.to_owned(),
            subtitle: secondary.join("  ·  "),
            state: if a.enabled {
                tr("켜짐", "On")
            } else if !eligible(a) {
                tr("사용 불가", "Unavailable")
            } else {
                tr("꺼짐", "Off")
            },
            on: a.enabled,
        }
    }
    fn label(&self) -> String {
        if self.subtitle.is_empty() {
            format!("{}  ·  {}", self.name, self.state)
        } else {
            format!("{}  ·  {}  ·  {}", self.name, self.subtitle, self.state)
        }
    }
}

// Painting and control notifications can be synchronous during a model update.
// Drawing reads an independent snapshot and never borrows the mutable model.
struct View {
    s: Style,
    rows: RefCell<Vec<Row>>,
    warning: Cell<bool>,
    layout: Cell<Option<Layout>>,
    width: i32,
    height: i32,
}

thread_local! {
    static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn current() -> Option<Rc<View>> {
    VIEW.with(|v| v.borrow().clone())
}

pub(super) fn remove() {
    VIEW.with(|v| v.take());
}

pub(super) fn theme_changed() -> bool {
    current().is_some_and(|v| v.s.p.dark != style::dark())
}

fn init_style(hwnd: HWND) -> windows::core::Result<()> {
    let s = Style::new(hwnd)?;
    let (available_w, available_h) = s.available();
    let width = available_w.clamp(464, 720);
    let height = available_h.clamp(332, 624);
    s.size(width, height)?;
    VIEW.with(|v| {
        v.replace(Some(Rc::new(View {
            s,
            width,
            height,
            rows: RefCell::new(Vec::new()),
            warning: Cell::default(),
            layout: Cell::default(),
        })))
    });
    Ok(())
}

pub(super) fn restyle(m: &Model) {
    // Keep old GDI handles alive until every child has its replacement font.
    let _previous = current();
    if !m.window.0.is_null() && init_style(m.window).is_ok() {
        rebuild(m);
        m.present();
    }
}

pub(super) fn install(hwnd: HWND) -> windows::core::Result<()> {
    init_style(hwnd)?;
    unsafe {
        SetWindowTextW(
            hwnd,
            PCWSTR(wide(tr("quota-baton 설정", "quota-baton settings")).as_ptr()),
        )?;
    }
    for (id, label) in [
        (TITLE, tr("리셋권 자동 사용", "Automatic reset credit use")),
        (
            PROMPT,
            tr(
                "앞으로 받는 리셋권에도 적용됩니다. ‘동의합니다’를 직접 입력하세요.",
                "This applies to future credits too. Type ‘I agree’ to confirm.",
            ),
        ),
        (SETUP, tr("자동 사용 설정", "Set up automatic use")),
        (CANCEL_SETUP, tr("취소", "Cancel")),
        (ENABLE, tr("이 계정에서 켜기", "Enable for this account")),
        (DISABLE, tr("이 계정에서 끄기", "Disable for this account")),
        (STOP, tr("모두 중지", "Stop all")),
        (REFRESH, tr("새로고침", "Refresh")),
        (CONFIG, tr("설정 파일 열기", "Open config file")),
        (LOGS, tr("로그 폴더 열기", "Open logs folder")),
        (2, tr("닫기", "Close")),
    ] {
        text(hwnd, id, label);
    }
    for (i, (when, what)) in guide().into_iter().enumerate() {
        text(hwnd, GUIDE + 2 * i as i32, when);
        text(hwnd, GUIDE + 2 * i as i32 + 1, what);
    }
    Ok(())
}

fn guide() -> [(&'static str, &'static str); 3] {
    [
        (
            tr("만료 10분 전", "10 min before"),
            tr(
                "조건이 맞으면 트레이로 알립니다. 알림을 꺼도 자동 사용은 계속됩니다.",
                "If eligible, you’ll get a tray alert. Muting alerts won’t stop automatic use.",
            ),
        ),
        (
            tr("만료 5분 전", "5 min before"),
            tr(
                "만료 후 초기화될 한도를 다시 확인합니다. 하나라도 5% 이상 썼으면 리셋권 1개를 씁니다.",
                "We recheck limits that reset after expiry. If you’ve used at least 5% of any of them, we use one credit.",
            ),
        ),
        (
            tr("중복 사용 방지", "Safety stop"),
            tr(
                "수동·자동 요청 후 1시간 안에 자동 사용을 시도하면 요청을 차단하고 모든 계정에서 자동 사용을 끕니다.",
                "An automatic attempt within an hour of any reset request is blocked and turns off automatic use for all accounts.",
            ),
        ),
    ]
}

pub(super) fn rebuild(m: &Model) {
    let Some(view) = current() else { return };
    let rows: Vec<_> = m
        .status
        .as_ref()
        .map(|s| s.accounts.iter().map(|a| Row::new(s, a)).collect())
        .unwrap_or_default();
    view.rows.replace(rows);
    unsafe {
        let Ok(list) = GetDlgItem(Some(m.window), ACCOUNTS) else {
            return;
        };
        SendMessageW(list, LB_RESETCONTENT, None, None);
        for row in view.rows.borrow().iter() {
            let label = row.label();
            SendMessageW(
                list,
                LB_ADDSTRING,
                None,
                Some(LPARAM(wide(&label).as_ptr() as isize)),
            );
        }
        if let Some(i) = m.status.as_ref().and_then(|s| {
            s.accounts
                .iter()
                .position(|a| Some(&a.id) == m.selected.as_ref())
        }) {
            SendMessageW(list, LB_SETCURSEL, Some(WPARAM(i)), None);
        }
    }
}

fn summary(m: &Model) -> (String, bool) {
    let Some(status) = m.status.as_ref().filter(|_| m.received.is_some()) else {
        return if m.status.is_none() && m.receiver.is_some() {
            (
                tr("계정 상태를 확인하고 있습니다.", "Checking account status…").into(),
                false,
            )
        } else {
            (tr("상태를 확인할 수 없습니다. 새로고침하세요. 모두 중지는 계속 사용할 수 있습니다.",
                "Status unavailable. Refresh to check again. Stop all remains available.").into(), true)
        };
    };
    let mut summary = status
        .warning
        .map(kind)
        .unwrap_or(tr(
            "기본값은 꺼짐입니다. PC가 깨어 있고 코어가 실행 중일 때만 작동합니다.",
            "Off by default. Your PC must be awake and the core must be running.",
        ))
        .to_owned();
    if let Some(until) = m.blocked_until() {
        summary.push_str(&format!(
            "\r\n{}  {}",
            tr("다시 켤 수 있는 시각", "Can enable again after"),
            at(until)
        ));
    }
    (
        summary,
        status.warning.is_some_and(|w| w != Kind::Stopped) || m.blocked_until().is_some(),
    )
}

fn detail(m: &Model) -> String {
    let Some(s) = &m.status else {
        return tr(
            "계정 상태를 확인한 뒤에만 자동 사용을 켤 수 있습니다.",
            "You can enable automatic use once account status is confirmed.",
        )
        .into();
    };
    if m.panel == Panel::History {
        if s.events.is_empty() {
            return tr(
                "아직 자동 사용 기록이 없습니다.",
                "No automatic use events yet.",
            )
            .into();
        }
        return s
            .events
            .iter()
            .take(32)
            .map(|event| {
                format!(
                    "{}   ·   {}\r\n{}",
                    at(&event.at),
                    event_label(s, &event.account),
                    kind(event.kind)
                )
            })
            .collect::<Vec<_>>()
            .join("\r\n\r\n");
    }
    let Some(a) = m.account() else {
        return guide()
            .iter()
            .map(|(when, what)| format!("{when}   {what}"))
            .collect::<Vec<_>>()
            .join("\r\n");
    };
    let mut lines = vec![Row::new(s, a).label(), String::new()];
    if !eligible(a) {
        lines.push(
            tr(
                "이 계정은 현재 자동 사용 조건을 충족하지 않습니다.",
                "This account is currently ineligible for automatic use.",
            )
            .into(),
        );
    }
    if a.enabled {
        lines.push(tr(
            "알림을 꺼도 자동 사용은 계속됩니다. 자동 사용을 꺼도 이미 보낸 요청은 취소되지 않습니다.",
            "Muting alerts won’t stop automatic use. Turning it off won’t cancel a request already sent.",
        ).into());
    }
    if eligible(a) {
        if !a.enabled && m.panel != Panel::Consent {
            lines.push(if m.blocked_until().is_some() {
                tr("중지 기간이 끝나면 이 계정에서 다시 동의해야 합니다.",
                    "Once the safety pause ends, you’ll need to opt in again for this account.")
            } else {
                tr("설정을 켜도 지금 리셋권을 쓰지는 않습니다. 앞으로 받는 리셋권에도 적용됩니다.",
                    "Enabling won’t spend a credit now. This permission also covers future credits.")
            }.into());
        }
        lines.push(tr(
            "만료 10분 전에 알리고 5분 전에 다시 확인합니다. 만료 후 초기화될 한도 중 하나라도 5% 이상 썼다면 리셋권 1개를 씁니다. 사용한 리셋권은 복구할 수 없습니다.",
            "We alert you 10 minutes before expiry and recheck at 5 minutes. If you’ve used at least 5% of any limit that resets after expiry, we use one credit. This cannot be undone.",
        ).into());
        if m.panel == Panel::Consent {
            lines.push(tr(
                "알림을 꺼도 자동 사용은 계속됩니다. 수동·자동 요청 후 1시간 안에 자동 사용을 시도하면 차단하고 모든 계정에서 끕니다. 다시 켜려면 새로 동의해야 합니다.",
                "Muting alerts won’t stop automatic use. An automatic attempt within an hour of any reset request is blocked and turns off automatic use for all accounts. You must opt in again.",
            ).into());
        }
    }
    lines.join("\r\n")
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    panel: Panel,
    rows: usize,
    selected: bool,
    action: Option<i32>,
}

impl Layout {
    fn new(m: &Model) -> Self {
        let action = if m.panel == Panel::Account {
            match m.account() {
                Some(a) if a.enabled => Some(DISABLE),
                Some(a) if eligible(a) && m.blocked_until().is_none() => Some(SETUP),
                _ => None,
            }
        } else {
            None
        };
        Self {
            panel: m.panel,
            rows: m.status.as_ref().map_or(0, |s| s.accounts.len()),
            selected: m.account().is_some(),
            action,
        }
    }

    fn apply(self, hwnd: HWND, view: &View) -> windows::core::Result<()> {
        use Font::*;
        let s = &view.s;
        let w = view.width;
        let h = view.height;
        let compact = h < 550;
        let x = if compact || w < 600 { 16 } else { 28 };
        let right = w - x;
        let area = right - x;
        let head = if compact { 8 } else { 20 };
        // The cooldown adds a second line. Keep both lines clear of Refresh
        // at fractional DPI, where a 13-DIP font can need 19 DIPs per line.
        let summary_y = head + 39;
        let summary_h = if compact { 40 } else { 44 };
        let list_y = summary_y + summary_h + 4 + 33;
        let foot = h - if compact { 52 } else { 68 };
        let row = if compact { 48 } else { 56 };
        let setup = self.panel == Panel::Consent;
        let reserve = if setup { 218 } else { 174 };
        let max_rows = ((foot - list_y - reserve) / row).max(1);
        let list_h = row * max_rows.min(self.rows as i32);
        let panel = list_y + list_h;
        let gap = if h < 380 {
            4
        } else if compact {
            8
        } else {
            16
        };
        let show = |id, visible: bool| -> windows::core::Result<()> {
            unsafe {
                let child = GetDlgItem(Some(hwnd), id)?;
                if !visible && GetFocus() == child {
                    let _ = SetFocus(GetDlgItem(Some(hwnd), ACCOUNTS).ok());
                }
                let _ = ShowWindow(child, if visible { SW_SHOWNA } else { SW_HIDE });
            }
            Ok(())
        };
        s.place(TITLE, x, head + 3, area - 122, 32, Title)?;
        s.place(STOP, right - 108, head, 108, 36, Strong)?;
        s.place(
            SUMMARY,
            x,
            summary_y,
            area,
            summary_h,
            if compact { Small } else { Body },
        )?;
        s.place(COUNT, x, list_y - 27, area - 90, 24, Strong)?;
        s.place(REFRESH, right - 82, list_y - 33, 82, 32, Body)?;
        s.place(ACCOUNTS, x, list_y, area, list_h.max(1), Body)?;
        unsafe {
            let list = GetDlgItem(Some(hwnd), ACCOUNTS)?;
            SendMessageW(
                list,
                LB_SETITEMHEIGHT,
                None,
                Some(LPARAM(s.px(row) as isize)),
            );
            // Opening setup can reduce the visible list by a row.
            let index = SendMessageW(list, LB_GETCURSEL, None, None).0;
            if index >= 0 {
                SendMessageW(list, LB_SETCURSEL, Some(WPARAM(index as usize)), None);
            }
        }
        show(ACCOUNTS, self.rows > 0)?;
        s.place(PANEL_RULE, x, panel, area, 1, Body)?;
        s.place(
            SECTION,
            x,
            panel + gap + 5,
            area - if self.action.is_some() { 204 } else { 0 },
            26,
            Strong,
        )?;
        show(SECTION, !setup)?;
        for id in [SETUP, DISABLE] {
            s.place(id, right - 196, panel + gap, 196, 36, Body)?;
            show(id, self.action == Some(id))?;
        }
        let start = panel
            + gap
            + if setup {
                0
            } else if self.action.is_some() {
                46
            } else {
                36
            };
        let step = ((foot - start) / 3).clamp(1, 56);
        // Allow two wrapped lines per rule, including on a 200% desktop.
        let show_guide = self.panel == Panel::Account
            && !self.selected
            && self.rows > 0
            && step >= 40
            && area >= 610;
        for i in 0..3 {
            let label = GUIDE + 2 * i;
            let y = start + step * i;
            s.place(label, x, y, 118, step, Strong)?;
            s.place(
                label + 1,
                x + 124,
                y,
                area - 124,
                step,
                if step < 47 { Small } else { Body },
            )?;
            show(label, show_guide)?;
            show(label + 1, show_guide)?;
        }

        let buttons = foot - gap - 36;
        let prompt = buttons - if w < 580 { 40 } else { 28 };
        let end = if setup { prompt - 5 } else { foot - gap };
        s.place(DETAIL, x, start, area, (end - start).max(20), Body)?;
        show(DETAIL, !show_guide)?;
        s.place(
            PROMPT,
            x,
            prompt,
            area,
            buttons - prompt - 1,
            if w < 580 { Small } else { Strong },
        )?;
        s.edit(CONSENT, x, buttons, area - 288, 36)?;
        s.place(CANCEL_SETUP, right - 278, buttons, 74, 36, Body)?;
        s.place(ENABLE, right - 194, buttons, 194, 36, Strong)?;
        for id in [PROMPT, CONSENT, CANCEL_SETUP, ENABLE] {
            show(id, setup)?;
        }
        s.place(FOOT_RULE, 0, foot, w, 1, Body)?;
        let y = foot + (h - foot - 36) / 2;
        let link = ((area - 216) / 2).min(132);
        s.place(CONFIG, x - 6, y, link, 36, Small)?;
        s.place(LOGS, x + link - 6, y, link, 36, Small)?;
        s.place(HISTORY, right - 212, y, 122, 36, Body)?;
        s.place(2, right - 80, y, 80, 36, Body)?;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        Ok(())
    }
}

pub(super) fn present(m: &Model) {
    let Some(view) = current() else { return };
    let hwnd = m.window;
    let layout = Layout::new(m);
    let (summary, warning) = summary(m);
    view.warning.set(warning);
    text(hwnd, SUMMARY, &summary);
    let count = match &m.status {
        Some(s) if s.accounts.is_empty() => {
            tr("등록된 계정이 없습니다.", "No accounts added.").into()
        }
        Some(s) => {
            let on = s.accounts.iter().filter(|a| a.enabled).count();
            let total = s.accounts.len();
            if i18n::language() == i18n::UiLanguage::En {
                format!("Accounts   ·   {on} of {total} on")
            } else {
                format!("계정 {total}개   ·   켜짐 {on}개")
            }
        }
        None => tr("계정", "Accounts").into(),
    };
    text(hwnd, COUNT, &count);
    text(
        hwnd,
        SECTION,
        match m.panel {
            Panel::History => tr("최근 기록  ·  최신순", "Recent events  ·  Newest first"),
            _ if layout.selected => tr("선택한 계정", "Selected account"),
            _ => tr("자동 사용 조건", "When a credit is used"),
        },
    );
    text(
        hwnd,
        HISTORY,
        if m.panel == Panel::History {
            tr("기록 닫기", "Hide history")
        } else {
            tr("최근 기록", "History")
        },
    );
    if view.layout.get() != Some(layout) && layout.apply(hwnd, &view).is_ok() {
        view.layout.set(Some(layout));
    }
    text(hwnd, DETAIL, &detail(m));
    fit_scrollbar(hwnd, &view.s);
}

// Hiding the native scrollbar clears its reported scroll range. Measure the
// wrapped edit lines themselves so a subsequent long record can bring it back.
fn fit_scrollbar(hwnd: HWND, s: &Style) {
    unsafe {
        let Ok(edit) = GetDlgItem(Some(hwnd), DETAIL) else {
            return;
        };
        let mut client = RECT::default();
        if GetClientRect(edit, &mut client).is_err() {
            return;
        }
        let lines = SendMessageW(edit, EM_GETLINECOUNT, None, None).0;
        let dc = GetDC(Some(edit));
        let old = SelectObject(dc, s.font(Font::Body).into());
        let mut metrics = TEXTMETRICW::default();
        let measured = GetTextMetricsW(dc, &mut metrics).as_bool();
        SelectObject(dc, old);
        ReleaseDC(Some(edit), dc);
        let overflow = !measured || lines * metrics.tmHeight as isize > client.bottom as isize;
        let _ = ShowScrollBar(edit, SB_VERT, overflow);
    }
}

fn paint_row(view: &View, item: &DRAWITEMSTRUCT) {
    let s = &view.s;
    let p = s.p;
    let dc = item.hDC;
    let rect = item.rcItem;
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focus = item.itemState.0 & ODS_FOCUS.0 != 0;
    let bg = if selected { p.chips[0].0 } else { p.surface };
    let rows = view.rows.borrow();
    let Some(row) = rows.get(item.itemID as usize) else {
        style::fill(dc, rect, p.surface);
        return;
    };
    let mid = (rect.top + rect.bottom) / 2;
    let mut inner = rect;
    if focus {
        style::rounded(dc, rect, s.px(5), p.accent);
        let edge = s.px(2);
        inner.left += edge;
        inner.right -= edge;
        inner.top += edge;
        inner.bottom -= edge;
    }
    if selected || focus {
        style::rounded(dc, inner, s.px(4), bg);
    } else {
        style::fill(dc, rect, bg);
        if item.itemID > 0 {
            style::fill(
                dc,
                RECT {
                    bottom: rect.top + s.px(1),
                    ..rect
                },
                p.divider,
            );
        }
    }
    let left = rect.left + s.px(14);
    let state_x = rect.right - s.px(108);
    let right = state_x - s.px(26);
    let name = RECT {
        left,
        right,
        top: mid - s.px(22),
        bottom: mid + s.px(1),
    };
    style::label(
        dc,
        if row.subtitle.is_empty() {
            RECT {
                left,
                right,
                ..rect
            }
        } else {
            name
        },
        &row.name,
        s.font(Font::Strong),
        p.text,
    );
    style::label(
        dc,
        RECT {
            top: mid + s.px(1),
            bottom: mid + s.px(22),
            ..name
        },
        &row.subtitle,
        s.font(Font::Small),
        p.secondary,
    );
    let ink = if row.on { p.dots[0] } else { p.secondary };
    let radius = s.px(4);
    let dot = RECT {
        left: state_x - s.px(14),
        right: state_x - s.px(14) + radius * 2,
        top: mid - radius,
        bottom: mid + radius,
    };
    style::rounded(dc, dot, radius, ink);
    if !row.on {
        let edge = s.px(1);
        style::rounded(
            dc,
            RECT {
                left: dot.left + edge,
                right: dot.right - edge,
                top: dot.top + edge,
                bottom: dot.bottom - edge,
            },
            radius - edge,
            bg,
        );
    }
    style::label(
        dc,
        RECT {
            left: state_x,
            right: rect.right - s.px(22),
            ..rect
        },
        row.state,
        s.font(Font::Small),
        ink,
    );
    style::label(
        dc,
        RECT {
            left: rect.right - s.px(21),
            ..rect
        },
        if selected { "⌄" } else { "›" },
        s.font(Font::Strong),
        if selected { p.accent } else { p.secondary },
    );
}

fn paint_link(s: &Style, item: &DRAWITEMSTRUCT) {
    let r = item.rcItem;
    let dc = item.hDC;
    let p = s.p;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let focus = item.itemState.0 & ODS_FOCUS.0 != 0;
    let hot = style::hovered(item.hwndItem) || item.itemState.0 & ODS_SELECTED.0 != 0;
    style::fill(dc, r, p.surface);
    if focus || (hot && !disabled) {
        style::rounded(dc, r, s.px(5), if focus { p.accent } else { p.chips[0].0 });
        if focus {
            let edge = s.px(2);
            style::rounded(
                dc,
                RECT {
                    left: r.left + edge,
                    right: r.right - edge,
                    top: r.top + edge,
                    bottom: r.bottom - edge,
                },
                s.px(3),
                p.surface,
            );
        }
    }
    let mut label = [0; 64];
    let n = unsafe { GetWindowTextW(item.hwndItem, &mut label) } as usize;
    let refresh = item.CtlID == REFRESH as u32;
    style::label(
        dc,
        RECT {
            left: r.left + s.px(if refresh { 12 } else { 6 }),
            ..r
        },
        &String::from_utf16_lossy(&label[..n]),
        s.font(if refresh { Font::Body } else { Font::Small }),
        if disabled { p.secondary } else { p.accent },
    );
}

pub(super) fn message(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    let view = current()?;
    let s = &view.s;
    if msg == WM_DRAWITEM && lp.0 != 0 {
        // WM_DRAWITEM supplies this structure for the duration of the call.
        let item = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
        match item.CtlID as i32 {
            ACCOUNTS => paint_row(&view, item),
            CONFIG | LOGS | REFRESH => paint_link(s, item),
            PANEL_RULE | FOOT_RULE => style::fill(item.hDC, item.rcItem, s.p.divider),
            _ => return s.message(msg, wp, lp, &[ENABLE, SETUP], &[], &[CONSENT], &[STOP]),
        }
        return Some(1);
    }
    let result = s.message(
        msg,
        wp,
        lp,
        &[ENABLE, SETUP],
        &[SUMMARY, 421, 423, 425],
        &[CONSENT],
        &[STOP],
    );
    if msg == WM_CTLCOLORSTATIC && view.warning.get() {
        unsafe {
            if GetDlgCtrlID(HWND(lp.0 as _)) == SUMMARY {
                SetTextColor(HDC(wp.0 as _), style::color(s.p.bad));
            }
        }
    }
    result
}
