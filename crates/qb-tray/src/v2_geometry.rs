//! Shared tray-v2 DIP geometry, independent of rendering, Win32, and backend calls.
//! Integration expects sibling `crate::v2` and the incumbent `crate::Rect`.
//! All public boxes are scene coordinates; list boxes may extend outside `list`.
//! Draw list content clipped to `list`; targets are already clipped identically.
use crate::{Rect, v2};
use std::collections::{BTreeMap, BTreeSet};

pub const WIDTH: f32 = 360.;
pub const FOOTER: f32 = 48.;

#[derive(Debug, Clone, Default)]
pub struct FrozenSection {
    pub rows: Vec<String>,
    pub disabled_rows: Vec<String>,
}
/// Capture/update this in the caller at open or when appending newly seen IDs.
/// Preserve relative order while current model membership determines the section.
pub fn capture_order(view: &v2::View) -> BTreeMap<String, FrozenSection> {
    view.sections
        .iter()
        .map(|s| {
            (
                s.provider.clone(),
                FrozenSection {
                    rows: s.rows.iter().map(|r| r.raw.id.clone()).collect(),
                    disabled_rows: s.disabled_rows.iter().map(|r| r.raw.id.clone()).collect(),
                },
            )
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Presentation {
    pub conversations: Option<crate::conversation::Feed>,
    /// Absent provider = model recommendation; Some(false) overrides auto-expand.
    pub expanded: BTreeMap<String, bool>,
    pub frozen: BTreeMap<String, FrozenSection>,
    pub offset: f32,
    pub overlay: Overlay,
    pub core_ok: bool,
    pub pending_ids: BTreeSet<String>,
    pub reset_busy: bool,
    pub reset_confirmation_title: Option<String>,
    pub reset_blocked: BTreeSet<String>,
    pub reset_messages: BTreeMap<String, String>,
    /// Actual text advance in DIPs, keyed by `text_key`. Missing keys use an
    /// explicit deterministic estimate; native callers should supply font metrics.
    pub text_widths: BTreeMap<String, f32>,
    /// Actual DirectWrite keep-all line count for each footer-menu subtitle.
    pub subtitle_lines: BTreeMap<String, usize>,
    /// Dialog body line count after caller's keep-all wrapping. Default is 3.
    pub credits_body_lines: usize,
    /// Optional scroll within a popup when its contents exceed the scene cap.
    pub popup_offset: f32,
    /// `[tray] limit_text = "inline"`: each limit's label, remaining, gauge and
    /// reset time share one line. Off here so fixtures keep the text-above
    /// layout; the product sets it from config (default on).
    pub limits_inline: bool,
}
impl Default for Presentation {
    fn default() -> Self {
        Self {
            conversations: None,
            expanded: BTreeMap::new(),
            frozen: BTreeMap::new(),
            offset: 0.,
            overlay: Overlay::None,
            core_ok: true,
            pending_ids: BTreeSet::new(),
            reset_busy: false,
            reset_confirmation_title: None,
            reset_blocked: BTreeSet::new(),
            reset_messages: BTreeMap::new(),
            text_widths: BTreeMap::new(),
            subtitle_lines: BTreeMap::new(),
            credits_body_lines: 3,
            popup_offset: 0.,
            limits_inline: false,
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Overlay {
    #[default]
    None,
    RowMenu(String),
    Add,
    TakeoverProviders,
    TakeoverCard {
        body: String,
        confirming: bool,
        ready: bool,
        replace: bool,
    },
    ResetCredits {
        id: String,
        body: String,
        ready: bool,
    },
    ResetCreditStatus {
        id: String,
        body: String,
        retry: bool,
    },
    ResetCreditChoices {
        id: String,
        rows: Vec<ResetCreditChoice>,
    },
    CreditsConfirm(String),
    DeleteConfirm(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetCreditChoice {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub recommended: bool,
    pub enabled: bool,
}
/// Measurement cache keys distinguish font size/weight. Values exclude padding.
pub fn text_key(text: &str, size: u8, bold: bool) -> String {
    format!("{size}:{}:{text}", if bold { "b" } else { "r" })
}
/// 열 제목에서 잔여량과 초기화를 설명한다. 메뉴와 접근성용 원문은 그대로 둔다.
pub fn remaining_text(window: &v2::WindowMetric) -> String {
    window.remaining.map_or_else(
        || crate::i18n::static_text("확인 전").into(),
        |n| format!("{}%", v2::remaining_number(window, n)),
    )
}

pub(crate) fn reset_time(row: &v2::AccountRow, window: &v2::WindowMetric) -> Option<String> {
    if window.reset_pending() {
        return window.reset_text.clone();
    }
    match window.reset {
        Some(at) if at > row.projected_at => Some(v2::calendar_time(
            at.with_timezone(&chrono::Local),
            row.projected_at.with_timezone(&chrono::Local),
            false,
        )),
        _ => window.reset_text.clone(),
    }
}

pub(crate) fn summary_status(s: &v2::Summary) -> String {
    let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
    match (s.verdict, s.eligible) {
        (v2::Verdict::Available, Some(n)) if en => format!("{n} ready"),
        (v2::Verdict::Available, Some(n)) => format!("{n}개 사용 가능"),
        (v2::Verdict::Unknown, _) if en => "Unknown".into(),
        (v2::Verdict::Credits, _) if !en => "유료 크레딧 사용".into(),
        _ => s.verdict.text().into(),
    }
}

pub(crate) fn summary_alert(s: &v2::Summary) -> Option<String> {
    (s.todo > 0).then(|| crate::i18n::format("할 일 {0}", &[s.todo.to_string()]))
}

/// Gauge columns for one-line limits, shared by every line of a row so the
/// gauges align. None keeps text above the gauge: the option is off, or the
/// gauge would be narrower than 48 px (long labels, English, large reset text).
fn inline_limits(row: &v2::AccountRow, p: &Presentation) -> Option<(f32, f32)> {
    let usage = row.usage.as_ref()?;
    if !p.limits_inline || usage.lines.is_empty() {
        return None;
    }
    let widest = |f: &dyn Fn(&v2::UsageLine) -> f32| usage.lines.iter().map(f).fold(0., f32::max);
    let label = widest(&|l| advance(p, &l.window.label, 12, false));
    let rest = widest(&|l| advance(p, &remaining_text(&l.window), 12, true));
    let reset = widest(&|l| {
        reset_time(row, &l.window)
            .as_deref()
            .map_or(0., |s| advance(p, s, 12, false))
    });
    // 숫자 자릿수나 자정이 바뀌어도 같은 위치에서 막대를 비교한다.
    let left = 16. + label.max(40.) + 4. + rest.max(34.) + 8.;
    let right = 344. - reset.max(80.) - 8.;
    (right - left >= 48.).then_some((left, right))
}

/// Vertical space of a row's limit lines: 26 px per line with text above the
/// gauge, 22 px per line when they fit on one line.
fn usage_height(row: &v2::AccountRow, p: &Presentation) -> f32 {
    row.usage.as_ref().map_or(0., |u| {
        let extra = u.lines.len().saturating_sub(1) as f32;
        if u.lines.is_empty() || inline_limits(row, p).is_some() {
            22. + extra * 22.
        } else {
            30. + extra * 26.
        }
    })
}

fn advance(p: &Presentation, text: &str, size: u8, bold: bool) -> f32 {
    p.text_widths
        .get(&text_key(text, size, bold))
        .copied()
        .filter(|x| x.is_finite() && *x >= 0.)
        .unwrap_or_else(|| {
            text.chars()
                .map(|c| {
                    if c.is_whitespace() {
                        0.33
                    } else if c.is_ascii() {
                        0.55
                    } else {
                        1.0
                    }
                })
                .sum::<f32>()
                * f32::from(size)
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FooterAction {
    Add,
    Settings,
    Quit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    RefreshResetCredits,
    UseResetCredit,
    RefreshUsage,
    ReleaseHold,
    Relogin,
    RefreshToken,
    ToggleCredits,
    ToggleDrain,
    Pause,
    Resume,
    Disable,
    Enable,
    Delete,
    PaidSettings,
    PaidDisable,
    OpenAccount,
    AddClaude,
    AddCodex,
    AddPaid,
    Takeover,
    TakeoverCodex,
    TakeoverClaude,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Header shortcut. Unlike restoring the existing window, starts a fresh overview.
    Dashboard,
    Conversation(String),
    Accounts,
    Conversations,
    Pause(String),
    Resume(String),
    Row(String),
    Inline {
        id: String,
        action: v2::ActionKind,
    },
    Disclosure(String),
    Footer(FooterAction),
    AddProvider(String),
    Menu {
        id: Option<String>,
        action: MenuAction,
    },
    TakeoverNext,
    TakeoverCommit,
    ConfirmResetCredit(String),
    SelectResetCredit {
        id: String,
        grant_id: String,
    },
    ConfirmCredits(String),
    ConfirmDelete(String),
    CancelDialog,
    /// Modal surface/scrim absorbs clicks, preventing activation underneath.
    Blocked,
    /// Caller closes the menu, without forwarding the same click underneath.
    DismissOverlay,
}
#[derive(Debug, Clone)]
pub struct HitBox {
    pub rect: Rect,
    pub target: Target,
    pub enabled: bool,
}
#[derive(Debug, Clone)]
pub struct ButtonBox {
    pub visual: Rect,
    pub hit: Rect,
    pub label: String,
    pub target: Target,
    pub enabled: bool,
}
#[derive(Debug, Clone)]
pub struct HeaderBox {
    pub rect: Rect,
    pub title: Rect,
    pub dashboard: ButtonBox,
    pub summaries: Vec<Rect>,
    pub forecasts: Vec<Rect>,
    pub banner: Option<Rect>,
    pub note: Option<Rect>,
    pub divider: Rect,
}
#[derive(Debug, Clone)]
pub struct FooterBox {
    pub rect: Rect,
    pub buttons: Vec<ButtonBox>,
    pub stale_space: Rect,
}
#[derive(Debug, Clone)]
pub struct RowBox {
    pub id: String,
    pub provider: String,
    pub disabled_slot: bool,
    pub rect: Rect,
    pub hover: Rect,
    pub line1: Rect,
    pub more: Rect,
    pub name: Rect,
    pub plan: Option<Rect>,
    /// Native key pictogram beside the plan. Its presence also identifies a
    /// locally managed row whose emergency stop is available without the core.
    pub paid_key: Option<Rect>,
    pub outside_note: Option<Rect>,
    pub subscription: Vec<Rect>,
    pub chip: Option<Rect>,
    pub usage: Option<Rect>,
    pub usage_lines: Vec<UsageLineBox>,
    pub forecast: Option<Rect>,
    pub reset: Option<Rect>,
    pub bar: Option<Rect>,
    pub bar_fill: Option<Rect>,
    pub credits: Option<Rect>,
    pub reset_credits: Option<Rect>,
    pub reset_credit_action: Option<ButtonBox>,
    pub reason: Option<Rect>,
    /// One-line compact copy. Main paint must use this instead of the full row path.
    pub compact_reason: Option<InfoLine>,
    pub button: Option<ButtonBox>,
}
#[derive(Debug, Clone)]
pub struct UsageLineBox {
    pub goal: Option<GoalMarker>,
    pub credit_markers: Vec<CreditMarker>,
    pub line: Rect,
    pub reset: Option<Rect>,
    pub bar: Rect,
    pub fill: Option<Rect>,
}
#[derive(Debug, Clone)]
pub struct SectionBox {
    pub provider: String,
    pub rect: Rect,
    pub label: Rect,
    pub rows: Vec<RowBox>,
    pub disabled_rows: Vec<RowBox>,
    pub dividers: Vec<Rect>,
    pub disclosure: Option<Rect>,
    pub hint: Option<Rect>,
    pub expanded: bool,
    pub empty_message: Option<Rect>,
    pub add_button: Option<ButtonBox>,
}
#[derive(Debug, Clone)]
pub struct EmptyBox {
    pub title: Rect,
    pub body: Rect,
    pub buttons: Vec<ButtonBox>,
    pub cli: Rect,
}
#[derive(Debug, Clone)]
pub struct InfoLine {
    pub rect: Rect,
    pub text: String,
    pub emphasized: bool,
    pub tooltip: Option<String>,
}
#[derive(Debug, Clone)]
pub struct MenuItemBox {
    pub rect: Rect,
    pub lead: Option<Rect>,
    pub label: Rect,
    pub subtitle: Option<Rect>,
    pub text: String,
    pub detail: Option<String>,
    pub checked: Option<bool>,
    pub target: Target,
    pub enabled: bool,
}
#[derive(Debug, Clone)]
pub struct PopupBox {
    pub preferred_focus: Option<Target>,
    pub rect: Rect,
    pub clip: Rect,
    pub content_height: f32,
    pub offset: f32,
    pub info: Vec<InfoLine>,
    pub items: Vec<MenuItemBox>,
    pub separators: Vec<Rect>,
}
#[derive(Debug, Clone)]
pub struct DialogBox {
    pub reset_title: bool,
    pub title_text: Option<String>,
    pub takeover_body: Option<String>,
    pub body_offset: f32,
    pub body_height: f32,
    pub scrim: Rect,
    pub card: Rect,
    /// Desired card height before the work-area cap clips the body viewport.
    pub content_height: f32,
    pub clip: Rect,
    pub title: Rect,
    pub body: Rect,
    pub divider: Rect,
    pub button_bar: Rect,
    pub buttons: Vec<ButtonBox>,
}
#[derive(Debug, Clone)]
pub struct Scene {
    pub conversations: Option<crate::conversation::Feed>,
    pub rect: Rect,
    pub header: HeaderBox,
    pub list: Rect,
    pub footer: FooterBox,
    pub content_height: f32,
    pub offset: f32,
    pub max_offset: f32,
    pub sections: Vec<SectionBox>,
    pub empty: Option<EmptyBox>,
    pub popup: Option<PopupBox>,
    pub dialog: Option<DialogBox>,
    pub targets: Vec<HitBox>,
    pub core_ok: bool,
    /// Returned order includes newly appended IDs. Caller may retain it to ensure
    /// those IDs also stay stable on subsequent updates during this opening.
    pub resolved_order: BTreeMap<String, FrozenSection>,
}

/// Header switch geometry shared by painting, hit testing and accessibility.
pub fn section_bounds(chats: bool) -> Rect {
    if chats {
        r(200., 4., 242., 37.)
    } else {
        r(142., 4., 200., 37.)
    }
}

impl Scene {
    pub fn build(view: &v2::View, p: Presentation, max_height: f32) -> Self {
        let header = header(view, &p);
        let mut sections = Vec::new();
        let mut y = 0.;
        let mut resolved_order = BTreeMap::new();
        for section in &view.sections {
            let (main, disabled) = ordered(section, p.frozen.get(&section.provider));
            resolved_order.insert(
                section.provider.clone(),
                FrozenSection {
                    rows: main.iter().map(|r| r.raw.id.clone()).collect(),
                    disabled_rows: disabled.iter().map(|r| r.raw.id.clone()).collect(),
                },
            );
            if main.is_empty() && disabled.is_empty() && section.empty_message.is_none() {
                continue;
            }
            if section.provider == v2::EXCLUDED_GROUP_KEY {
                let start = y;
                let disclosure = r(16., y, 344., y + 28.);
                y += 28.;
                let expanded = p
                    .expanded
                    .get(v2::EXCLUDED_GROUP_KEY)
                    .copied()
                    .unwrap_or(false);
                let mut boxes = Vec::new();
                if expanded {
                    for row in disabled {
                        let box_ = row_box(row, true, y, &p);
                        y = box_.rect.bottom;
                        boxes.push(box_);
                    }
                }
                sections.push(SectionBox {
                    provider: section.provider.clone(),
                    rect: r(0., start, WIDTH, y),
                    label: r(16., start, 344., start),
                    rows: Vec::new(),
                    disabled_rows: boxes,
                    dividers: Vec::new(),
                    disclosure: Some(disclosure),
                    hint: None,
                    expanded,
                    empty_message: None,
                    add_button: None,
                });
                continue;
            }
            let start = y;
            // 빈 제공자는 안내와 계정 추가만 한 줄에 두고 이름 띠를 되풀이하지 않는다.
            let label_height = if main.is_empty() && disabled.is_empty() {
                0.
            } else {
                32.
            };
            let label = r(0., y, WIDTH, y + label_height);
            y += label_height;
            let mut dividers = Vec::new();
            let mut rows = Vec::new();
            let columns = main
                .iter()
                .filter_map(|r| inline_limits(r, &p))
                .reduce(|(left, right), (l, r)| (left.max(l), right.min(r)))
                .filter(|(left, right)| right - left >= 48.);
            for (index, row) in main.iter().enumerate() {
                if index > 0 {
                    dividers.push(r(16., y, 344., y + 1.));
                    y += 1.;
                }
                let box_ = row_box_with_columns(row, false, y, &p, columns);
                y = box_.rect.bottom;
                rows.push(box_);
            }
            let empty_message = if main.is_empty() && disabled.is_empty() {
                Some(r(16., y + 14., 250., y + 30.))
            } else {
                None
            };
            let add_button = empty_message.map(|_| {
                button(
                    r(260., y + 10., 344., y + 34.),
                    crate::i18n::static_text("계정 추가"),
                    Target::AddProvider(section.provider.clone()),
                    p.core_ok,
                )
            });
            if empty_message.is_some() {
                y += 44.;
            }
            let expanded = p
                .expanded
                .get(&section.provider)
                .copied()
                .unwrap_or(section.auto_expand_recommended);
            let disclosure = if disabled.is_empty() {
                None
            } else {
                dividers.push(r(16., y, 344., y + 1.));
                y += 1.;
                let rect = r(4., y, 356., y + 32.);
                y += 32.;
                Some(rect)
            };
            let hint = if disclosure.is_some() && expanded && section.auto_expand_recommended {
                let rect = r(16., y, 344., y + 20.);
                y += 20.;
                Some(rect)
            } else {
                None
            };
            let mut disabled_rows = Vec::new();
            if expanded {
                for row in disabled {
                    let box_ = row_box(row, true, y, &p);
                    y = box_.rect.bottom;
                    disabled_rows.push(box_);
                }
            }
            sections.push(SectionBox {
                provider: section.provider.clone(),
                rect: r(0., start, WIDTH, y),
                label,
                rows,
                disabled_rows,
                dividers,
                disclosure,
                hint,
                expanded,
                empty_message,
                add_button,
            });
        }
        // 41 header + 209 empty body + 48 footer = reference 298.
        let content_height = if let Some(feed) = &p.conversations {
            74. + feed.items.len() as f32 * CONVERSATION_HEIGHT + 76.
        } else if view.empty {
            209.
        } else {
            y + 8.
        };
        let natural = header.rect.bottom + content_height + FOOTER;
        let cap = finite(max_height, natural).max(0.);
        let mut height = natural.min(cap);
        let minimum_overlay = overlay_min_height(view, &p);
        height = height.max(minimum_overlay.min(cap));
        let footer_top = (height - FOOTER).max(0.);
        let list_top = header.rect.bottom.min(footer_top);
        let list = r(0., list_top, WIDTH, footer_top);
        let max_offset = (content_height - h(list)).max(0.);
        let offset = finite(p.offset, 0.).clamp(0., max_offset);
        let dy = list.top - offset;
        for section in &mut sections {
            shift_section(section, dy);
        }
        let footer = footer(height, &p);
        let empty = (view.empty && p.conversations.is_none()).then(|| empty_box(dy, p.core_ok));
        if p.conversations.is_some() {
            sections.clear();
        }
        let rect = r(0., 0., WIDTH, height);
        let mut scene = Self {
            conversations: p.conversations.clone(),
            rect,
            header,
            list,
            footer,
            content_height,
            offset,
            max_offset,
            sections,
            empty,
            popup: None,
            dialog: None,
            targets: vec![],
            core_ok: p.core_ok,
            resolved_order,
        };
        scene.build_base_targets();
        if !view.empty {
            push_target(
                &mut scene.targets,
                section_bounds(scene.conversations.is_none()),
                scene.rect,
                if scene.conversations.is_some() {
                    Target::Accounts
                } else {
                    Target::Conversations
                },
                true,
            );
        }
        if let Some(feed) = &scene.conversations {
            for (index, item) in feed.items.iter().enumerate() {
                let rect = conversation_rect(&scene, index);
                push_target(
                    &mut scene.targets,
                    rect,
                    scene.list,
                    Target::Conversation(item.id.clone()),
                    true,
                );
            }
        } else {
            for section in &scene.sections {
                for row in &section.rows {
                    if let Some(account) =
                        find_row(view, &row.id).filter(|a| a.paid.is_none() && !row.disabled_slot)
                    {
                        let target = match account.raw.user_state.as_str() {
                            "active" => Some(Target::Pause(row.id.clone())),
                            "paused" => Some(Target::Resume(row.id.clone())),
                            _ => None,
                        };
                        if let Some(target) = target {
                            let hit = pause_bounds(row);
                            push_target(
                                &mut scene.targets,
                                hit,
                                scene.list,
                                target,
                                p.core_ok && !p.pending_ids.contains(&row.id),
                            );
                        }
                    }
                }
            }
        }
        match &p.overlay {
            Overlay::ResetCreditStatus { id, body, retry } => {
                let mut d = dialog_box(rect, id, false, &p);
                d.takeover_body = Some(body.clone());
                d.body_height = p.credits_body_lines as f32 * 20.;
                d.body_offset = p
                    .popup_offset
                    .clamp(0., (d.body_height - h(d.body)).max(0.));
                d.buttons.remove(0);
                d.buttons[0].label = crate::i18n::static_text("닫기").into();
                if *retry {
                    let mut check = d.buttons[0].clone();
                    check.visual.left = 36.;
                    check.visual.right = 176.;
                    check.hit.left = 36.;
                    check.hit.right = 176.;
                    check.label = crate::i18n::static_text("다시 확인").into();
                    check.target = Target::Menu {
                        id: Some(id.clone()),
                        action: MenuAction::UseResetCredit,
                    };
                    check.enabled = p.core_ok && !p.reset_busy && !p.pending_ids.contains(id);
                    d.buttons.insert(0, check);
                }
                scene.targets = vec![HitBox {
                    rect,
                    target: Target::Blocked,
                    enabled: true,
                }];
                for b in &d.buttons {
                    push_target(
                        &mut scene.targets,
                        b.hit,
                        d.clip,
                        b.target.clone(),
                        b.enabled,
                    );
                }
                scene.dialog = Some(d);
            }
            Overlay::ResetCredits { id, body, ready } => {
                let mut d = dialog_box(rect, id, false, &p);
                d.title_text = p.reset_confirmation_title.clone();
                d.takeover_body = Some(body.clone());
                d.body_height = p.credits_body_lines as f32 * 20.;
                d.body_offset = p
                    .popup_offset
                    .clamp(0., (d.body_height - h(d.body)).max(0.));
                d.buttons[0].label = crate::i18n::static_text("사용 확인…").into();
                d.buttons[0].target = Target::ConfirmResetCredit(id.clone());
                d.buttons[0].enabled = *ready && p.core_ok && !p.pending_ids.contains(id);
                scene.targets = vec![HitBox {
                    rect,
                    target: Target::Blocked,
                    enabled: true,
                }];
                for button in &d.buttons {
                    push_target(
                        &mut scene.targets,
                        button.hit,
                        d.clip,
                        button.target.clone(),
                        button.enabled,
                    );
                }
                scene.dialog = Some(d);
            }
            Overlay::TakeoverCard {
                body,
                confirming,
                ready,
                replace,
            } => {
                let mut d = dialog_box(rect, "r6-takeover", false, &p);
                d.takeover_body = Some(body.clone());
                d.body_height = p.credits_body_lines as f32 * 20.;
                d.body_offset = p
                    .popup_offset
                    .clamp(0., (d.body_height - h(d.body)).max(0.));
                d.buttons[0].label = if *confirming {
                    if *replace {
                        crate::i18n::static_text("교체하고 가져오기")
                    } else {
                        crate::i18n::static_text("가져오기")
                    }
                } else {
                    crate::i18n::static_text("경고 확인")
                }
                .into();
                d.buttons[0].target = if *confirming {
                    Target::TakeoverCommit
                } else {
                    Target::TakeoverNext
                };
                d.buttons[0].enabled = p.core_ok && *ready;
                scene.targets = vec![HitBox {
                    rect,
                    target: Target::Blocked,
                    enabled: true,
                }];
                for b in &d.buttons {
                    push_target(
                        &mut scene.targets,
                        b.hit,
                        d.clip,
                        b.target.clone(),
                        b.enabled,
                    );
                }
                scene.dialog = Some(d);
            }
            Overlay::None => {}
            Overlay::CreditsConfirm(id) | Overlay::DeleteConfirm(id)
                if find_row(view, id).is_some() =>
            {
                let delete = matches!(p.overlay, Overlay::DeleteConfirm(_));
                let dialog = dialog_box(rect, id, delete, &p);
                scene.targets = vec![HitBox {
                    rect,
                    target: Target::Blocked,
                    enabled: true,
                }];
                for b in &dialog.buttons {
                    push_target(
                        &mut scene.targets,
                        b.hit,
                        dialog.clip,
                        b.target.clone(),
                        b.enabled,
                    );
                }
                scene.dialog = Some(dialog);
            }
            Overlay::CreditsConfirm(_) | Overlay::DeleteConfirm(_) => {}
            _ => {
                if let Some(popup) = build_popup(view, &scene, &p) {
                    // Topmost-first is encoded as reverse traversal of this shared list.
                    scene.targets = vec![HitBox {
                        rect,
                        target: Target::DismissOverlay,
                        enabled: true,
                    }];
                    scene.targets.push(HitBox {
                        rect: popup.rect,
                        target: Target::Blocked,
                        enabled: true,
                    });
                    for item in &popup.items {
                        push_target(
                            &mut scene.targets,
                            item.rect,
                            popup.clip,
                            item.target.clone(),
                            item.enabled,
                        );
                    }
                    scene.popup = Some(popup);
                }
            }
        }
        scene
    }
    /// Reverse order gives buttons precedence over row backgrounds. Disabled
    /// topmost targets absorb the hit instead of falling through to another action.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&Target> {
        self.targets
            .iter()
            .rev()
            .find(|t| contains(t.rect, x, y))
            .and_then(|t| t.enabled.then_some(&t.target))
    }
    pub fn row(&self, id: &str) -> Option<&RowBox> {
        self.sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
            .find(|r| r.id == id)
    }
    fn build_base_targets(&mut self) {
        let b = &self.header.dashboard;
        push_target(
            &mut self.targets,
            b.hit,
            self.rect,
            b.target.clone(),
            b.enabled,
        );
        for s in &self.sections {
            for row in s.rows.iter().chain(&s.disabled_rows) {
                push_target(
                    &mut self.targets,
                    row.hover,
                    self.list,
                    Target::Row(row.id.clone()),
                    self.core_ok || row.paid_key.is_some(),
                );
                for b in row.button.iter().chain(row.reset_credit_action.iter()) {
                    push_target(
                        &mut self.targets,
                        b.hit,
                        self.list,
                        b.target.clone(),
                        b.enabled,
                    );
                }
            }
            if let Some(rect) = s.disclosure {
                push_target(
                    &mut self.targets,
                    rect,
                    self.list,
                    Target::Disclosure(s.provider.clone()),
                    true,
                );
            }
            if let Some(b) = &s.add_button {
                push_target(
                    &mut self.targets,
                    b.hit,
                    self.list,
                    b.target.clone(),
                    b.enabled,
                );
            }
        }
        if let Some(empty) = &self.empty {
            for b in &empty.buttons {
                push_target(
                    &mut self.targets,
                    b.hit,
                    self.list,
                    b.target.clone(),
                    b.enabled,
                );
            }
        }
        for b in &self.footer.buttons {
            push_target(
                &mut self.targets,
                b.hit,
                self.rect,
                b.target.clone(),
                b.enabled,
            );
        }
    }
}

/// Shared by painting, pointer input, keyboard focus, and the UIA provider.
pub fn pause_bounds(row: &RowBox) -> Rect {
    r(288., row.line1.top - 4., 322., row.line1.bottom + 4.)
}
pub const CONVERSATION_HEIGHT: f32 = 144.;
pub fn conversation_rect(scene: &Scene, index: usize) -> Rect {
    let y = scene.list.top - scene.offset + 74. + index as f32 * CONVERSATION_HEIGHT;
    r(12., y, 348., y + CONVERSATION_HEIGHT - 2.)
}
fn paragraph_height(p: &Presentation, text: &str, width: f32) -> f32 {
    p.subtitle_lines
        .get(text)
        .copied()
        .unwrap_or_else(|| (advance(p, text, 12, false) / width).ceil().max(1.) as usize)
        .max(1) as f32
        * 16.
}

pub(crate) const GOAL_TEXT_WIDTH: f32 = 270.;

fn summary_width(p: &Presentation, summary: &v2::Summary) -> f32 {
    14. + advance(p, &summary.provider_label, 13, true)
        + 6.
        + advance(p, &summary_status(summary), 12, true)
        + summary_alert(summary).map_or(0., |s| 6. + advance(p, &s, 12, true))
}

fn header(view: &v2::View, p: &Presentation) -> HeaderBox {
    let mut y = 40.;
    let mut summaries = vec![];
    let mut forecasts = vec![];
    let mut banner = None;
    let mut note = None;
    if !p.core_ok {
        banner = Some(r(16., y, 344., y + 28.));
        y += 28.;
        note = Some(r(16., y, 344., y + 20.));
        y += 20.;
        y += 8.;
    } else if !view.empty && p.conversations.is_none() {
        // 두 공급자를 한눈에 비교한다. 조치 건수까지 한 줄에 안 들어갈 때만 나눈다.
        let split = match view.summaries.as_slice() {
            [first, second] => {
                let min = summary_width(p, first);
                let max = 312. - summary_width(p, second);
                (min <= max).then(|| 156_f32.clamp(min, max))
            }
            _ => None,
        };
        if let Some(split) = split {
            summaries.push(r(16., y, 16. + split, y + 28.));
            summaries.push(r(32. + split, y, 344., y + 28.));
            y += 28.;
        } else {
            for _ in &view.summaries {
                summaries.push(r(16., y, 344., y + 28.));
                y += 28.;
            }
        }
        for summary in view
            .summaries
            .iter()
            .filter(|s| !s.flyout_forecast.is_empty())
        {
            let height = paragraph_height(p, &summary.flyout_forecast, GOAL_TEXT_WIDTH);
            forecasts.push(r(16., y + 3., 344., y + 3. + height));
            y += height + 7.;
        }
        // 사용 불가 경고는 범례와 같은 곳에 둔다. 마지막 계정을 멈춰도 행이 밀리지 않는다.
        if view.note.is_some()
            || view
                .sections
                .iter()
                .flat_map(|s| &s.rows)
                .any(|row| row.usage.as_ref().is_some_and(|u| !u.lines.is_empty()))
        {
            note = Some(r(16., y + 2., 344., y + 20.));
            y += 22.;
        }
        y += 6.;
    }
    HeaderBox {
        rect: r(0., 0., WIDTH, y + 1.),
        title: r(42., 9., 142., 33.),
        dashboard: ButtonBox {
            visual: r(245., 6., 348., 36.),
            hit: r(243., 3., 352., 39.),
            label: crate::i18n::static_text("앱 열기").into(),
            target: Target::Dashboard,
            enabled: true,
        },
        summaries,
        forecasts,
        banner,
        note,
        divider: r(0., y, WIDTH, y + 1.),
    }
}
fn footer(height: f32, p: &Presentation) -> FooterBox {
    let top = (height - FOOTER).max(0.);
    let by = top + 8.;
    let add_width = 36. + advance(p, crate::i18n::static_text("계정 추가"), 13, false);
    let settings_width = 36. + advance(p, crate::i18n::static_text("설정"), 13, false);
    let quit_width = 36. + advance(p, crate::i18n::static_text("종료"), 13, false);
    let quit = r(352. - quit_width, by, 352., by + 32.);
    let settings = r(
        quit.left - 2. - settings_width,
        by,
        quit.left - 2.,
        by + 32.,
    );
    let add = r(8., by, 8. + add_width, by + 32.);
    FooterBox {
        rect: r(0., top, WIDTH, height),
        buttons: vec![
            button(
                add,
                crate::i18n::static_text("계정 추가"),
                Target::Footer(FooterAction::Add),
                p.core_ok,
            ),
            button(
                settings,
                crate::i18n::static_text("설정"),
                Target::Footer(FooterAction::Settings),
                true,
            ),
            button(
                quit,
                crate::i18n::static_text("종료"),
                Target::Footer(FooterAction::Quit),
                true,
            ),
        ],
        stale_space: r(add.right + 4., by, settings.left - 4., by + 32.),
    }
}
fn empty_box(y: f32, enabled: bool) -> EmptyBox {
    EmptyBox {
        title: r(16., y + 20., 344., y + 40.),
        body: r(16., y + 48., 344., y + 88.),
        buttons: vec![
            button(
                r(16., y + 104., 176., y + 136.),
                crate::i18n::static_text("Claude 계정 추가"),
                Target::AddProvider("claude".into()),
                enabled,
            ),
            button(
                r(184., y + 104., 344., y + 136.),
                crate::i18n::static_text("Codex 계정 추가"),
                Target::AddProvider("codex".into()),
                enabled,
            ),
        ],
        cli: r(16., y + 152., 344., y + 184.),
    }
}
fn ordered<'a>(
    section: &'a v2::Section,
    frozen: Option<&FrozenSection>,
) -> (Vec<&'a v2::AccountRow>, Vec<&'a v2::AccountRow>) {
    let all: Vec<_> = section.rows.iter().chain(&section.disabled_rows).collect();
    let Some(frozen) = frozen else {
        return (
            section.rows.iter().collect(),
            section.disabled_rows.iter().collect(),
        );
    };
    let mut seen = BTreeSet::new();
    let mut main = Vec::new();
    let mut disabled = Vec::new();
    for (ids, out) in [
        (&frozen.rows, &mut main),
        (&frozen.disabled_rows, &mut disabled),
    ] {
        for id in ids {
            if seen.insert(id.clone())
                && let Some(row) = all.iter().find(|r| r.raw.id == *id)
            {
                out.push(*row);
            }
        }
    }
    for row in all {
        if seen.insert(row.raw.id.clone()) {
            if row.paid.is_none()
                && (section.provider == v2::EXCLUDED_GROUP_KEY || row.raw.user_state == "disabled")
            {
                disabled.push(row)
            } else {
                main.push(row)
            }
        }
    }
    (main, disabled)
}

pub fn row_height(row: &v2::AccountRow, disabled_slot: bool) -> f32 {
    if let Some(paid) = &row.paid {
        return if paid.remaining_fraction.is_some() {
            74.
        } else {
            66.
        };
    }
    if row.excluded_reason.is_some() {
        return 44.;
    }
    if disabled_slot {
        return 44.
            + subscription_height(row, &Presentation::default())
            + outside_note_height(row, &Presentation::default())
            + reset_credit_height(row, &Presentation::default())
            + if row.reason.is_some() { 24. } else { 0. };
    }
    let action = row.action.as_ref().map(|a| a.kind);
    44. + subscription_height(row, &Presentation::default())
        + outside_note_height(row, &Presentation::default())
        + reset_credit_height(row, &Presentation::default())
        + forecast_height(row, &Presentation::default())
        + usage_height(row, &Presentation::default())
        + if row.credits.is_some() {
            6. + if matches!(
                action,
                Some(v2::ActionKind::AllowCredits | v2::ActionKind::DisableCredits)
            ) {
                24.
            } else {
                16.
            }
        } else {
            0.
        }
        + if row.reason.is_some() {
            8. + if matches!(
                action,
                Some(v2::ActionKind::Relogin | v2::ActionKind::OpenLogs)
            ) {
                24.
            } else {
                16.
            }
        } else {
            0.
        }
}
fn subscription_height(row: &v2::AccountRow, p: &Presentation) -> f32 {
    row_notes(row)
        .map(|text| 6. + paragraph_height(p, text, 328.))
        .sum()
}
pub(crate) fn row_notes(row: &v2::AccountRow) -> impl Iterator<Item = &String> {
    row.intake_note.iter().chain(visible_notes(row))
}

/// 구독 기간만 알려 주는 날짜는 계정 메뉴에 둔다. 주의 문구가 함께 있으면
/// 원래 날짜도 표시한다. 남겨 둘 양은 구독 정보 뒤에 붙는 별개 항목이다.
pub(crate) fn visible_notes(row: &v2::AccountRow) -> &[String] {
    let a = &row.raw;
    let reserve = usize::from(a.reserve_5h > 0 || a.reserve_7d > 0);
    let ordinary_date = match &a.subscription {
        Some(qb_proto::AdminSubscription::Claude { .. }) => true,
        Some(qb_proto::AdminSubscription::Codex {
            active_until: Some(until),
            ..
        }) => v2::timestamp(until).is_some_and(|at| at > row.projected_at),
        _ => false,
    };
    let start = usize::from(ordinary_date && row.subscription_lines.len() == reserve + 1);
    let end = row.subscription_lines.len() - usize::from(folded_reserve(row).is_some());
    &row.subscription_lines[start..end]
}

/// 평소에는 주황 눈금으로 충분한 경우만 설명을 접는다. 도달·경고 상태이거나
/// 설정한 한도 중 하나라도 눈금이 없으면 계정 행에서 직접 읽을 수 있어야 한다.
pub fn folded_reserve(row: &v2::AccountRow) -> Option<&str> {
    let a = &row.raw;
    if (a.reserve_5h == 0 && a.reserve_7d == 0)
        || a.reserve_blocked
        || v2::reserve_status::relevant(a)
        || a.health.kind != "ready"
        || a.refresh_attention
        || row
            .chip
            .as_ref()
            .is_some_and(|c| matches!(c.tone, v2::Tone::Bad | v2::Tone::Warn | v2::Tone::Limit))
        || !matches!(
            row.state,
            v2::DisplayState::InUse | v2::DisplayState::Ready | v2::DisplayState::Paused
        )
        || row.forecast_warning
        || row
            .credits
            .as_ref()
            .is_some_and(|c| matches!(c.tone, v2::Tone::Warn | v2::Tone::Bad))
    {
        return None;
    }
    let lines = &row.usage.as_ref()?.lines;
    for (slot, floor) in [("5h", a.reserve_5h), ("7d", a.reserve_7d)] {
        if floor > 0
            && !lines.iter().any(|line| {
                v2::reserve_field(&line.window) == Some(slot)
                    && line.reserve_floor == Some(floor)
                    && line.window.remaining.is_some_and(|n| n > floor)
            })
        {
            return None;
        }
    }
    row.subscription_lines.last().map(String::as_str)
}
fn outside_note_height(row: &v2::AccountRow, p: &Presentation) -> f32 {
    row.outside_note
        .as_ref()
        .map_or(0., |text| 6. + paragraph_height(p, text, 328.))
}
fn reset_credit_cta(row: &v2::AccountRow) -> bool {
    if row.raw.provider == "claude" {
        return v2::reset_credit_account_refusal(&row.raw).is_none()
            && row.reset_credits.as_ref().is_some_and(|i| i.can_use)
            && (row
                .raw
                .reset_credits
                .as_ref()
                .and_then(|i| i.claude.as_ref())
                .is_some_and(|i| i.at_limit == Some(true))
                || row
                    .windows
                    .iter()
                    .any(|w| w.raw.used_pct.is_some_and(|u| u >= 100.)));
    }
    row.raw.provider == "codex"
        && v2::reset_credit_account_refusal(&row.raw).is_none()
        && row
            .raw
            .reset_credits
            .as_ref()
            .is_none_or(|i| i.available_count != Some(0))
        && row
            .windows
            .iter()
            .any(|w| w.account_scoped && w.raw.used_pct.is_some_and(|u| u >= 100.))
}
fn reset_credit_height(row: &v2::AccountRow, p: &Presentation) -> f32 {
    visible_inventory(row).map_or(0., |text| 6. + paragraph_height(p, text, 328.))
        + if reset_credit_cta(row) { 38. } else { 0. }
}
pub(crate) fn visible_inventory(row: &v2::AccountRow) -> Option<&str> {
    let line = row.reset_credits.as_ref()?;
    let known = row
        .raw
        .reset_credits
        .as_ref()
        .and_then(|i| i.available_count);
    (!line.text.is_empty() && (row.raw.provider != "codex" || known.is_some_and(|n| n > 0)))
        .then_some(line.text.as_str())
}

pub(crate) fn visible_forecast(row: &v2::AccountRow) -> Option<&str> {
    row.forecast_lines
        .first()
        .filter(|_| row.forecast_warning)
        .map(String::as_str)
}
fn forecast_height(row: &v2::AccountRow, p: &Presentation) -> f32 {
    visible_forecast(row).map_or(0., |text| 6. + paragraph_height(p, text, 328.))
}
/// Name width that still shows an account ID and a short label.
const NAME_KEEP: f32 = 150.;
/// The plan gives way when it would cut the name below NAME_KEEP; the row menu
/// always lists it. Up to 2 px of shortfall is measuring slack.
fn plan_beside_name(name: f32, plan: Option<f32>, room: f32) -> Option<f32> {
    plan.filter(|plan| room - plan - 6. >= name.min(NAME_KEEP) - 2.)
}
fn row_box(row: &v2::AccountRow, disabled_slot: bool, y: f32, p: &Presentation) -> RowBox {
    row_box_with_columns(row, disabled_slot, y, p, None)
}

fn row_box_with_columns(
    row: &v2::AccountRow,
    disabled_slot: bool,
    y: f32,
    p: &Presentation,
    columns: Option<(f32, f32)>,
) -> RowBox {
    let disabled_slot = disabled_slot && row.paid.is_none();
    if let Some(reason) = row.excluded_reason
        && row.paid.is_none()
    {
        // Allocate reason space first; long identities trim instead of displacing the menu.
        let visible_reason = v2::compact_reason(row);
        let reason_full = advance(p, visible_reason, 12, false);
        let plan_width = plan_beside_name(
            advance(p, &row.name, 13, false),
            row.plan
                .as_deref()
                .map(|plan| advance(p, plan, 12, false).min(60.)),
            304. - 8. - reason_full,
        );
        let reason_width = reason_full.min(304. - 48. - 14. - plan_width.unwrap_or(0.));
        let reason_left = 320. - reason_width;
        let name_right = (reason_left - 8. - plan_width.map_or(0., |w| w + 6.)).max(16.);
        let plan = plan_width.map(|w| r(name_right + 6., y + 14., name_right + 6. + w, y + 30.));
        return RowBox {
            id: row.raw.id.clone(),
            provider: row.raw.provider.clone(),
            disabled_slot: true,
            rect: r(0., y, WIDTH, y + 44.),
            hover: r(4., y, 356., y + 44.),
            line1: r(16., y + 10., 352., y + 34.),
            more: r(324., y + 10., 352., y + 34.),
            name: r(16., y + 13., name_right, y + 31.),
            plan,
            paid_key: None,
            compact_reason: Some(InfoLine {
                rect: r(reason_left, y + 14., 320., y + 30.),
                text: visible_reason.into(),
                emphasized: false,
                tooltip: Some(row.action_notice.as_deref().unwrap_or(reason).into()),
            }),
            outside_note: None,
            subscription: Vec::new(),
            chip: None,
            usage: None,
            usage_lines: Vec::new(),
            forecast: None,
            reset: None,
            bar: None,
            bar_fill: None,
            credits: None,
            reset_credits: None,
            reset_credit_action: None,
            reason: None,
            button: None,
        };
    }
    let enabled = p.core_ok && !p.pending_ids.contains(&row.raw.id);
    let height = row_height(row, disabled_slot) + outside_note_height(row, p)
        - outside_note_height(row, &Presentation::default())
        + subscription_height(row, p)
        - subscription_height(row, &Presentation::default())
        + if disabled_slot {
            0.
        } else {
            forecast_height(row, p) - forecast_height(row, &Presentation::default())
                + reset_credit_height(row, p)
                - reset_credit_height(row, &Presentation::default())
                + usage_height(row, p)
                - usage_height(row, &Presentation::default())
        };
    let rect = r(0., y, WIDTH, y + height);
    let line1 = r(16., y + 10., 352., y + 34.);
    let more = r(324., line1.top, 352., line1.bottom);
    let mut right = if !disabled_slot
        && row.paid.is_none()
        && matches!(row.raw.user_state.as_str(), "active" | "paused")
    {
        280.
    } else {
        320.
    };
    let mut inline = None;
    if disabled_slot && row.raw.user_state == "disabled" {
        let width = 20.
            + advance(
                p,
                crate::i18n::static_text("계정 켜기"),
                12,
                row.action.as_ref().is_some_and(|a| a.accent),
            );
        inline = Some(button(
            r(right - width, line1.top, right, line1.bottom),
            crate::i18n::static_text("계정 켜기"),
            Target::Inline {
                id: row.raw.id.clone(),
                action: v2::ActionKind::Enable,
            },
            enabled,
        ));
        right -= width + 8.;
    }
    let chip = if disabled_slot {
        None
    } else {
        row.chip.as_ref().map(|c| {
            let width = 16. + advance(p, &c.text, 12, true);
            let rect = r(
                (right - width).max(16.),
                line1.top + 2.,
                right,
                line1.bottom - 2.,
            );
            right = rect.left - 8.;
            rect
        })
    };
    let key_space = if row.paid.is_some() { 17. } else { 0. };
    let plan_width = row.plan.as_deref().map(|s| advance(p, s, 12, false));
    let plan_width = if row.paid.is_some() {
        plan_width
    } else {
        plan_beside_name(
            advance(p, &row.name, 15, !disabled_slot),
            plan_width,
            right - 16.,
        )
    };
    let name_width = advance(p, &row.name, 15, !disabled_slot)
        .min((right - 16. - key_space - plan_width.map(|w| w + 6.).unwrap_or(0.)).max(0.));
    let name = r(16., line1.top + 2., 16. + name_width, line1.top + 22.);
    let paid_key = row.paid.as_ref().map(|_| {
        r(
            name.right + 6.,
            line1.top + 5.,
            name.right + 20.,
            line1.top + 19.,
        )
    });
    let plan = plan_width.map(|width| {
        r(
            name.right + 6. + key_space,
            line1.top + 4.,
            name.right + 6. + key_space + width,
            line1.top + 20.,
        )
    });
    let mut next = line1.bottom;
    let subscription = row_notes(row)
        .map(|text| {
            next += 6.;
            let height = paragraph_height(p, text, 328.);
            let bounds = r(16., next, 344., next + height);
            next += height;
            bounds
        })
        .collect();
    let outside_note = row.outside_note.as_ref().map(|text| {
        next += 6.;
        let height = paragraph_height(p, text, 328.);
        let bounds = r(16., next, 344., next + height);
        next += height;
        bounds
    });
    let mut usage = None;
    let mut usage_lines = Vec::new();
    let mut reset = None;
    let mut bar = None;
    let mut bar_fill = None;
    let mut credits = None;
    let mut reset_credits = None;
    let mut reset_credit_action = None;
    let mut reason = None;
    let mut forecast = None;
    if !disabled_slot {
        if let Some(paid) = &row.paid {
            // The line is spending to date, while the bar tracks what is left,
            // just like adjacent subscription rows. Unknown is not zero.
            usage = Some(r(16., next + 6., 344., next + 22.));
            if let Some(fraction) = paid.remaining_fraction.filter(|f| f.is_finite()) {
                let track = r(16., next + 26., 344., next + 30.);
                bar = Some(track);
                if fraction > 0. {
                    let width = (328. * fraction.min(1.) as f32).round().max(1.);
                    bar_fill = Some(Rect {
                        right: track.left + width,
                        ..track
                    });
                }
            }
        } else if let Some(u) = &row.usage {
            next += 6.;
            let inline = inline_limits(row, p).map(|own| columns.unwrap_or(own));
            let pitch = if inline.is_some() { 22. } else { 26. };
            for (index, item) in u.lines.iter().enumerate() {
                let top = next + index as f32 * pitch;
                let reset_width = reset_time(row, &item.window)
                    .as_deref()
                    .map(|s| advance(p, s, 12, false))
                    .unwrap_or(0.);
                let text = r(
                    16.,
                    top,
                    if reset_width > 0. {
                        344. - reset_width - 8.
                    } else {
                        344.
                    },
                    top + 16.,
                );
                let reset_box =
                    (reset_width > 0.).then(|| r(344. - reset_width, top, 344., top + 16.));
                // One line: label and remaining on the left, the gauge centred on
                // the text line between them and the reset time at the right.
                let (text, track) = match inline {
                    Some((left, right)) => (
                        r(16., top, left - 8., top + 16.),
                        r(left, top + 6., right, top + 10.),
                    ),
                    None => (text, r(16., top + 20., 344., top + 24.)),
                };
                let fill = item.window.remaining.filter(|n| *n > 0).map(|n| Rect {
                    right: track.left
                        + ((track.right - track.left) * f32::from(n) / 100.)
                            .round()
                            .max(4.),
                    ..track
                });
                if index == 0 {
                    usage = Some(text);
                    reset = reset_box;
                    bar = Some(track);
                    bar_fill = fill;
                }
                let credit_markers = credit_markers(
                    track,
                    item.window.pace_remaining(row.projected_at),
                    &row.credit_paces(&item.window, row.projected_at),
                );
                usage_lines.push(UsageLineBox {
                    goal: goal_marker(track, item.window.goal.as_ref(), &credit_markers),
                    credit_markers,
                    line: text,
                    reset: reset_box,
                    bar: track,
                    fill,
                });
            }
            if u.lines.is_empty() {
                let top = next;
                usage = Some(r(16., top, 344., top + 16.));
            }
            // Later lines follow the height these limits really use, 6 px of it above.
            next += usage_height(row, p) - 6.;
        }
        if let Some(text) = visible_forecast(row) {
            next += 6.;
            let height = paragraph_height(p, text, 328.);
            forecast = Some(r(16., next, 344., next + height));
            next += height;
        }
        let action = row.action.as_ref();
        if row.credits.is_some() {
            next += 6.;
            let has_button = action.is_some_and(|a| {
                matches!(
                    a.kind,
                    v2::ActionKind::AllowCredits | v2::ActionKind::DisableCredits
                )
            });
            let height = if has_button { 24. } else { 16. };
            let mut right = 344.;
            if has_button {
                let a = action.unwrap();
                let width = 20. + advance(p, a.label, 12, a.accent);
                inline = Some(button(
                    r(344. - width, next, 344., next + 24.),
                    a.label,
                    Target::Inline {
                        id: row.raw.id.clone(),
                        action: a.kind,
                    },
                    enabled,
                ));
                right -= width + 12.;
            }
            credits = Some(r(
                16.,
                next + (height - 16.) / 2.,
                right,
                next + (height + 16.) / 2.,
            ));
            next += height;
        }
        if let Some(text) = visible_inventory(row) {
            next += 6.;
            let height = paragraph_height(p, text, 328.);
            reset_credits = Some(r(16., next, 344., next + height));
            next += height;
        }
        if reset_credit_cta(row) {
            let label = row
                .raw
                .reset_credits
                .as_ref()
                .and_then(|i| i.available_count)
                .map_or_else(
                    || crate::i18n::static_text("리셋권 확인").into(),
                    |n| crate::i18n::format("리셋권 확인 ({0}개)", &[n.to_string()]),
                );
            next += 6.;
            let width = (advance(p, &label, 12, false) + 32.).clamp(156., 328.);
            reset_credit_action = Some(button(
                r(16., next, 16. + width, next + 32.),
                &label,
                Target::Menu {
                    id: Some(row.raw.id.clone()),
                    action: MenuAction::UseResetCredit,
                },
                enabled && !p.reset_busy,
            ));
            next += 32.;
        }
        if row.reason.is_some() {
            next += 8.;
            let has_button = action.is_some_and(|a| {
                matches!(a.kind, v2::ActionKind::Relogin | v2::ActionKind::OpenLogs)
            });
            let height = if has_button { 24. } else { 16. };
            let mut right = 344.;
            if has_button {
                let a = action.unwrap();
                let width = 20. + advance(p, a.label, 12, a.accent);
                inline = Some(button(
                    r(344. - width, next, 344., next + 24.),
                    a.label,
                    Target::Inline {
                        id: row.raw.id.clone(),
                        action: a.kind,
                    },
                    enabled,
                ));
                right -= width + 12.;
            }
            reason = Some(r(
                16.,
                next + (height - 16.) / 2.,
                right,
                next + (height + 16.) / 2.,
            ));
        }
    }
    if disabled_slot && row.reason.is_some() {
        reason = Some(r(16., next + 8., 344., next + 24.));
    }
    RowBox {
        id: row.raw.id.clone(),
        provider: row.raw.provider.clone(),
        disabled_slot,
        rect,
        hover: r(4., y, 356., y + height),
        line1,
        more,
        name,
        plan,
        paid_key,
        outside_note,
        subscription,
        chip,
        usage,
        usage_lines,
        forecast,
        reset,
        bar,
        bar_fill,
        credits,
        reset_credits,
        reset_credit_action,
        reason,
        button: inline,
        compact_reason: None,
    }
}

#[derive(Clone)]
enum Part {
    Info(String, bool, f32),
    HintInfo(String, Option<String>, f32),
    Gap(f32),
    Separator,
    Item(String, Option<String>, Option<bool>, bool, Target, bool),
}
fn find_row<'a>(view: &'a v2::View, id: &str) -> Option<&'a v2::AccountRow> {
    view.sections
        .iter()
        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        .find(|r| r.raw.id == id)
}
fn paid_text(ko: &'static str, en: &'static str) -> &'static str {
    if crate::i18n::language() == crate::i18n::UiLanguage::En {
        en
    } else {
        ko
    }
}

fn paid_parts(row: &v2::AccountRow, paid: &v2::PaidRow, p: &Presentation) -> Vec<Part> {
    let item = |action, label: &str, available| {
        Part::Item(
            label.into(),
            None,
            None,
            true,
            Target::Menu {
                id: Some(row.raw.id.clone()),
                action,
            },
            available && !p.pending_ids.contains(&row.raw.id),
        )
    };
    let mut parts = vec![
        Part::Gap(8.),
        Part::Info(row.name.clone(), true, 18.),
        Part::Info(
            paid_text("Claude · 유료 API 키", "Claude · Paid API key").into(),
            false,
            16.,
        ),
        Part::Gap(6.),
        Part::HintInfo(paid.detail.clone(), Some(paid.tooltip.clone()), 16.),
        Part::Gap(8.),
        Part::Separator,
    ];
    // Stopping locally is independent of the running core. Turning a key on
    // always goes through settings and its separate paid-usage confirmation.
    if paid.enabled {
        parts.push(item(
            MenuAction::PaidDisable,
            paid_text("지금 끄기", "Turn off now"),
            true,
        ));
    }
    parts.push(item(
        MenuAction::PaidSettings,
        paid_text("API 키 설정…", "API key settings…"),
        p.core_ok,
    ));
    parts
}

fn row_parts(row: &v2::AccountRow, core_ok: bool) -> Vec<Part> {
    let mut parts = vec![
        Part::Gap(8.),
        Part::Info(row.menu.full_name.clone(), true, 18.),
        Part::Info(row.menu.identity_line.clone(), false, 16.),
    ];
    if let Some(s) = &row.menu.refresh_warning {
        parts.push(Part::Info(s.clone(), false, 16.));
    }
    let visible = visible_notes(row);
    for line in row
        .subscription_lines
        .iter()
        .filter(|line| !visible.contains(line))
    {
        parts.push(Part::HintInfo(line.clone(), Some(line.clone()), 16.));
    }
    parts.push(Part::Gap(6.));
    for s in &row.menu.window_lines {
        parts.push(Part::Info(s.clone(), false, 16.));
    }
    if let Some(s) = &row.menu.model_cooling_line {
        parts.push(Part::Info(s.clone(), false, 16.));
    }
    if let Some(s) = &row.menu.credits_line {
        parts.push(Part::Info(s.clone(), false, 16.));
    }
    let show_reset_menu = row.raw.provider == "codex"
        || (row.raw.provider == "claude"
            && row
                .raw
                .reset_credits
                .as_ref()
                .and_then(|i| i.claude.as_ref())
                .is_some_and(|c| c.eligible && !c.grants.is_empty()));
    if show_reset_menu {
        if let Some(reset) = &row.reset_credits {
            parts.push(Part::HintInfo(
                reset.text.clone(),
                Some(reset.tooltip.clone()),
                16.,
            ));
        }
        let reason = if !core_ok {
            Some(crate::i18n::static_text("코어에 연결할 수 없습니다"))
        } else {
            v2::reset_credit_account_refusal(&row.raw)
        };
        // Claude details are explicit-read only; a cached zero must not prevent
        // checking for newly offered grants. This entry never authorizes a POST.
        let zero = row.raw.provider == "codex"
            && row
                .raw
                .reset_credits
                .as_ref()
                .is_some_and(|i| i.available_count == Some(0));
        let label = row
            .raw
            .reset_credits
            .as_ref()
            .and_then(|i| i.available_count)
            .map_or_else(
                || crate::i18n::static_text("리셋권 확인").into(),
                |n| crate::i18n::format("리셋권 확인 ({0}개)", &[n.to_string()]),
            );
        let reason = reason
            .or_else(|| zero.then(|| crate::i18n::static_text("사용 가능한 리셋권이 없습니다.")));
        if let Some(reason) = reason {
            parts.push(Part::HintInfo(reason.into(), Some(reason.into()), 16.));
        }
        parts.push(Part::Item(
            label,
            None,
            None,
            true,
            Target::Menu {
                id: Some(row.raw.id.clone()),
                action: MenuAction::UseResetCredit,
            },
            reason.is_none(),
        ));
    }
    parts.push(Part::Gap(6.));
    parts.push(Part::HintInfo(
        row.menu.sessions_line.clone(),
        row.menu.sessions_tooltip.clone(),
        16.,
    ));
    parts.push(Part::Gap(8.));
    parts.push(Part::Separator);
    let mut groups: Vec<Vec<(MenuAction, &str, Option<bool>)>> = vec![vec![], vec![], vec![]];
    groups[0].push((
        MenuAction::OpenAccount,
        crate::i18n::static_text("계정 설정"),
        None,
    ));
    if row.raw.user_state == "active" {
        groups[0].push((
            MenuAction::Pause,
            // The shared Korean word also names a state; keep that state's
            // English "Paused" while this unchecked menu item is an action.
            if crate::i18n::language() == crate::i18n::UiLanguage::En {
                "Pause"
            } else {
                crate::i18n::static_text("일시정지")
            },
            None,
        ));
    }
    if row.raw.user_state == "paused" {
        groups[0].push((
            MenuAction::Resume,
            crate::i18n::static_text("다시 시작"),
            None,
        ));
    }
    if row.menu.show_refresh_usage {
        groups[0].push((
            MenuAction::RefreshUsage,
            crate::i18n::static_text("사용량 새로고침"),
            None,
        ));
    }
    if row.menu.show_release_hold {
        groups[0].push((
            MenuAction::ReleaseHold,
            crate::i18n::static_text("한도 해제로 보고 다시 시도"),
            None,
        ));
    }
    if row.menu.show_relogin {
        groups[0].push((
            MenuAction::Relogin,
            crate::i18n::static_text("다시 로그인"),
            None,
        ));
    }
    if row.menu.show_refresh_token {
        groups[0].push((
            MenuAction::RefreshToken,
            crate::i18n::static_text("로그인 갱신"),
            None,
        ));
    }
    if row.raw.provider == "codex" {
        groups[1].push((
            MenuAction::ToggleCredits,
            crate::i18n::static_text("한도를 다 쓰면 크레딧 사용"),
            Some(row.raw.allow_credits),
        ));
    }
    if matches!(row.raw.user_state.as_str(), "active" | "paused") {
        groups[1].push((
            MenuAction::ToggleDrain,
            crate::i18n::static_text("새 대화 받기"),
            Some(!row.raw.drain),
        ));
    }
    groups[2].push(if row.raw.user_state == "disabled" {
        (
            MenuAction::Enable,
            crate::i18n::static_text("계정 켜기"),
            None,
        )
    } else {
        (
            MenuAction::Disable,
            crate::i18n::static_text("계정 끄기"),
            None,
        )
    });
    groups[2].push((
        MenuAction::Delete,
        crate::i18n::static_text("계정 삭제…"),
        None,
    ));
    let mut first = true;
    for group in groups.into_iter().filter(|g| !g.is_empty()) {
        if !first {
            parts.push(Part::Separator);
        }
        first = false;
        for (action, label, checked) in group {
            parts.push(Part::Item(
                label.into(),
                match action {
                    MenuAction::Pause => {
                        Some(crate::i18n::static_text("기존 대화의 다음 요청도 제외").into())
                    }
                    MenuAction::ToggleDrain => {
                        Some(crate::i18n::static_text("끄면 기존 대화만 유지").into())
                    }
                    MenuAction::Disable => {
                        Some(crate::i18n::static_text("사용량 확인도 중지").into())
                    }
                    _ => None,
                },
                checked,
                true,
                Target::Menu {
                    id: Some(row.raw.id.clone()),
                    action,
                },
                core_ok,
            ));
        }
    }
    parts
}
fn menu_parts(view: &v2::View, p: &Presentation) -> Option<(f32, Vec<Part>)> {
    let item = |label: &str, action: MenuAction, enabled: bool| {
        Part::Item(
            label.into(),
            None,
            None,
            true,
            Target::Menu { id: None, action },
            enabled,
        )
    };
    Some(match &p.overlay {
        Overlay::ResetCreditChoices { id, rows } => {
            let mut parts = vec![
                Part::Info(
                    crate::i18n::static_text("사용할 리셋권을 선택하세요.").into(),
                    true,
                    24.,
                ),
                Part::Gap(4.),
            ];
            for row in rows {
                parts.push(Part::Item(
                    if row.recommended {
                        crate::i18n::format("{0} · 추천", std::slice::from_ref(&row.label))
                    } else {
                        row.label.clone()
                    },
                    Some(row.detail.clone()),
                    None,
                    false,
                    Target::SelectResetCredit {
                        id: id.clone(),
                        grant_id: row.id.clone(),
                    },
                    row.enabled && p.core_ok && !p.reset_busy && !p.pending_ids.contains(id),
                ));
            }
            parts.push(Part::Separator);
            parts.push(Part::Item(
                crate::i18n::static_text("취소").into(),
                None,
                None,
                false,
                Target::CancelDialog,
                true,
            ));
            (328., parts)
        }
        Overlay::RowMenu(id) => {
            let row = find_row(view, id)?;
            if let Some(paid) = &row.paid {
                return Some((264., paid_parts(row, paid, p)));
            }
            let mut parts = row_parts(row, p.core_ok && !p.pending_ids.contains(id));
            for part in &mut parts {
                if let Part::Item(_, _, _, _, Target::Menu { action, .. }, enabled) = part
                    && (p.reset_busy
                        && matches!(
                            action,
                            MenuAction::UseResetCredit | MenuAction::RefreshResetCredits
                        ))
                {
                    *enabled = false;
                }
            }
            if p.reset_busy {
                let reason =
                    crate::i18n::static_text("리셋권 확인 또는 사용 작업이 진행 중입니다.");
                parts.insert(1, Part::HintInfo(reason.into(), Some(reason.into()), 16.));
            }
            if let Some(message) = p.reset_messages.get(id) {
                parts.insert(
                    1,
                    Part::HintInfo(message.clone(), Some(message.clone()), 16.),
                );
            }
            (264., parts)
        }
        Overlay::Add => (
            300.,
            vec![
                item(
                    crate::i18n::static_text("Claude 계정 로그인"),
                    MenuAction::AddClaude,
                    p.core_ok,
                ),
                item(
                    crate::i18n::static_text("Codex 계정 로그인"),
                    MenuAction::AddCodex,
                    p.core_ok,
                ),
                item(
                    crate::i18n::static_text("다른 앱에서 계정 가져오기"),
                    MenuAction::Takeover,
                    p.core_ok,
                ),
                item(
                    paid_text("Claude API 키 추가", "Add Claude API key"),
                    MenuAction::AddPaid,
                    p.core_ok,
                ),
            ],
        ),
        Overlay::TakeoverProviders => (
            300.,
            vec![
                item(
                    crate::i18n::static_text("Codex 폴더에서 가져오기"),
                    MenuAction::TakeoverCodex,
                    p.core_ok,
                ),
                item(
                    crate::i18n::static_text("Claude 폴더에서 가져오기"),
                    MenuAction::TakeoverClaude,
                    p.core_ok,
                ),
            ],
        ),
        _ => return None,
    })
}
fn subtitle_height(detail: &str, p: &Presentation) -> f32 {
    16. * p
        .subtitle_lines
        .get(detail)
        .copied()
        .unwrap_or(1)
        .clamp(1, 8) as f32
}
fn item_subtitle_height(detail: &str, target: &Target, p: &Presentation) -> f32 {
    if matches!(target, Target::SelectResetCredit { .. }) {
        let lines = p.subtitle_lines.get(detail).copied().unwrap_or_else(|| {
            detail
                .lines()
                .map(|s| s.chars().count().div_ceil(42).max(1))
                .sum()
        });
        16. * lines.max(1) as f32
    } else {
        subtitle_height(detail, p)
    }
}
fn parts_height(parts: &[Part], p: &Presentation) -> f32 {
    8. + parts
        .iter()
        .map(|part| match part {
            Part::Info(_, _, height) | Part::HintInfo(_, _, height) | Part::Gap(height) => *height,
            Part::Separator => 9.,
            Part::Item(_, subtitle, _, _, target, _) => {
                if let Some(detail) = subtitle {
                    36. + item_subtitle_height(detail, target, p)
                } else {
                    32.
                }
            }
        })
        .sum::<f32>()
}
fn overlay_min_height(view: &v2::View, p: &Presentation) -> f32 {
    match &p.overlay {
        Overlay::TakeoverCard { .. }
        | Overlay::ResetCredits { .. }
        | Overlay::ResetCreditStatus { .. } => 149. + p.credits_body_lines as f32 * 20.,
        Overlay::DeleteConfirm(id) if find_row(view, id).is_some() => 193. + 16.,
        Overlay::CreditsConfirm(id) if find_row(view, id).is_some() => {
            credits_dialog_height(p) + 16.
        }
        _ => menu_parts(view, p)
            .map(|(_, parts)| parts_height(&parts, p) + 8. + FOOTER + 12.)
            .unwrap_or(0.),
    }
}
fn build_popup(view: &v2::View, scene: &Scene, p: &Presentation) -> Option<PopupBox> {
    let (width, parts) = menu_parts(view, p)?;
    let content_height = parts_height(&parts, p);
    let available = (scene.footer.rect.top - 8.).max(0.);
    if available <= 0. {
        return None;
    }
    let height = content_height.min(available);
    let (right, top) = match &p.overlay {
        Overlay::ResetCreditChoices { .. } => (344., 8.),
        Overlay::RowMenu(id) => {
            let row = scene.row(id)?;
            let below = row.more.bottom + 4.;
            let above = row.more.top - 4. - height;
            let top = if below + height <= scene.footer.rect.top {
                below
            } else {
                above
            };
            (
                row.more.right,
                top.max(8.).min((scene.footer.rect.top - height).max(8.)),
            )
        }
        Overlay::Add | Overlay::TakeoverProviders => {
            let anchor = scene
                .footer
                .buttons
                .iter()
                .find(|b| b.target == Target::Footer(FooterAction::Add))?;
            (
                (anchor.visual.left + width).min(352.),
                (anchor.visual.top - 4. - height).max(8.),
            )
        }
        _ => return None,
    };
    let rect = r(
        (right - width).max(8.),
        top,
        right.max(width + 8.),
        top + height,
    );
    let clip = r(
        rect.left + 1.,
        rect.top + 4.,
        rect.right - 1.,
        rect.bottom - 4.,
    );
    let offset = finite(p.popup_offset, 0.).clamp(0., (content_height - height).max(0.));
    let mut y = rect.top + 4. - offset;
    let mut info = vec![];
    let mut items = vec![];
    let mut separators = vec![];
    for part in parts {
        match part {
            Part::Info(text, emphasized, height) => {
                info.push(InfoLine {
                    rect: r(rect.left + 17., y, rect.right - 17., y + height),
                    text,
                    emphasized,
                    tooltip: None,
                });
                y += height;
            }
            Part::HintInfo(text, tooltip, height) => {
                info.push(InfoLine {
                    rect: r(rect.left + 17., y, rect.right - 17., y + height),
                    text,
                    emphasized: false,
                    tooltip,
                });
                y += height;
            }
            Part::Gap(height) => y += height,
            Part::Separator => {
                separators.push(r(rect.left + 1., y + 4., rect.right - 1., y + 5.));
                y += 9.;
            }
            Part::Item(text, detail, checked, lead, target, enabled) => {
                let height = detail
                    .as_deref()
                    .map_or(32., |detail| 36. + item_subtitle_height(detail, &target, p));
                let item = r(rect.left + 5., y, rect.right - 5., y + height);
                let lead_rect = lead.then(|| {
                    r(
                        item.left + 12.,
                        y + (height - 16.) / 2.,
                        item.left + 28.,
                        y + (height + 16.) / 2.,
                    )
                });
                let text_left = item.left + if lead { 40. } else { 12. };
                let ty = y + if detail.is_some() { 8. } else { 7. };
                items.push(MenuItemBox {
                    rect: item,
                    lead: lead_rect,
                    label: r(text_left, ty, item.right - 12., ty + 18.),
                    subtitle: detail.as_ref().map(|detail| {
                        r(
                            text_left,
                            ty + 20.,
                            item.right - 12.,
                            ty + 20. + item_subtitle_height(detail, &target, p),
                        )
                    }),
                    text,
                    detail,
                    checked,
                    target,
                    enabled,
                });
                y += height;
            }
        }
    }
    let preferred_focus = if let Overlay::ResetCreditChoices { rows, .. } = &p.overlay {
        rows.iter()
            .filter(|row| row.recommended)
            .find_map(|row| {
                items
                    .iter()
                    .find(|item| {
                        item.enabled
                            && matches!(&item.target,
                Target::SelectResetCredit { grant_id, .. } if grant_id == &row.id)
                    })
                    .map(|item| item.target.clone())
            })
            .or_else(|| {
                items
                    .iter()
                    .find(|item| item.enabled && item.target == Target::CancelDialog)
                    .map(|item| item.target.clone())
            })
    } else {
        None
    };
    Some(PopupBox {
        preferred_focus,
        rect,
        clip,
        content_height,
        offset,
        info,
        items,
        separators,
    })
}
fn credits_dialog_height(p: &Presentation) -> f32 {
    20. + 20. + 8. + 20. * p.credits_body_lines.clamp(1, 12) as f32 + 20. + 1. + 64.
}
fn dialog_box(scene: Rect, id: &str, delete: bool, p: &Presentation) -> DialogBox {
    let content_height = if matches!(
        p.overlay,
        Overlay::TakeoverCard { .. }
            | Overlay::ResetCredits { .. }
            | Overlay::ResetCreditStatus { .. }
    ) {
        // Body starts at +48, ends 20 above the 65-DIP button bar.
        133. + p.credits_body_lines as f32 * 20.
    } else if delete {
        193.
    } else {
        credits_dialog_height(p)
    };
    let height = content_height.min((h(scene) - 16.).max(0.));
    let top = ((h(scene) - height) / 2.).round().max(8.);
    let card = r(16., top, 344., top + height);
    let bar = r(16., card.bottom - 65., 344., card.bottom - 1.);
    let by = bar.top + 16.;
    let confirm = if delete {
        Target::ConfirmDelete(id.into())
    } else {
        Target::ConfirmCredits(id.into())
    };
    DialogBox {
        title_text: None,
        reset_title: matches!(
            p.overlay,
            Overlay::ResetCredits { .. } | Overlay::ResetCreditStatus { .. }
        ),
        takeover_body: None,
        body_offset: 0.,
        body_height: 0.,
        scrim: scene,
        card,
        content_height,
        clip: intersection(card, scene).unwrap_or(r(0., 0., 0., 0.)),
        title: r(36., top + 20., 324., top + 40.),
        body: r(36., top + 48., 324., (bar.top - 20.).max(top + 48.)),
        divider: r(16., bar.top, 344., bar.top + 1.),
        button_bar: bar,
        buttons: vec![
            button(
                r(36., by, 176., by + 32.),
                if delete {
                    crate::i18n::static_text("삭제")
                } else {
                    crate::i18n::static_text("크레딧 사용")
                },
                confirm,
                p.core_ok && !p.pending_ids.contains(id),
            ),
            button(
                r(184., by, 324., by + 32.),
                crate::i18n::static_text("취소"),
                Target::CancelDialog,
                true,
            ),
        ],
    }
}

fn button(visual: Rect, label: &str, target: Target, enabled: bool) -> ButtonBox {
    let center = (visual.top + visual.bottom) / 2.;
    ButtonBox {
        visual,
        hit: r(visual.left, center - 16., visual.right, center + 16.),
        label: label.into(),
        target,
        enabled,
    }
}
fn r(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}
/// White 2-DIP tick with a narrow contrast edge, kept inside the track ends.
pub(crate) fn pace_marker(bar: Rect, fraction: f32) -> (Rect, Rect) {
    let x = bar.left
        + ((bar.right - bar.left) * fraction)
            .round()
            .clamp(2., bar.right - bar.left - 2.);
    (
        r(x - 2., bar.top - 3., x + 2., bar.bottom + 3.),
        r(x - 1., bar.top - 2., x + 1., bar.bottom + 2.),
    )
}

/// The triangle sits above the track. Even a coincident white tick or
/// reset-credit marker remains visible through the body of the bar.
#[derive(Clone, Debug)]
pub struct GoalMarker {
    pub hit: Rect,
    pub tooltip: String,
}

impl GoalMarker {
    /// Opaque border first, then the four teal rows, in DIPs.
    pub(crate) fn bands(&self) -> impl Iterator<Item = (Rect, bool)> {
        let x = (self.hit.left + self.hit.right) / 2.;
        let y = self.hit.top;
        [
            (0., 5.),
            (1., 5.),
            (2., 4.),
            (3., 3.),
            (4., 2.),
            (5., 1.),
            (1., 4.),
            (2., 3.),
            (3., 2.),
            (4., 1.),
        ]
        .into_iter()
        .enumerate()
        .map(move |(i, (dy, half))| (r(x - half, y + dy, x + half, y + dy + 1.), i >= 6))
    }
}

pub(crate) fn goal_marker(
    bar: Rect,
    goal: Option<&crate::weekly_goal::Pace>,
    credits: &[CreditMarker],
) -> Option<GoalMarker> {
    let goal = goal?;
    let x = (bar.left + ((bar.right - bar.left) * goal.fraction).round())
        .clamp(bar.left + 2., bar.right - 2.);
    let hit = r(x - 5., bar.top - 5., x + 5., bar.bottom);
    let mut tooltip = goal.tooltip.clone();
    for c in credits {
        if c.hit.left < hit.right && hit.left < c.hit.right {
            tooltip.push('\n');
            tooltip.push_str(&c.tooltip);
        }
    }
    Some(GoalMarker { hit, tooltip })
}

#[derive(Clone, Debug)]
pub struct CreditMarker {
    pub edge: Rect,
    pub tick: Rect,
    pub hit: Rect,
    pub tooltip: String,
}

pub(crate) fn credit_markers(
    bar: Rect,
    white: Option<f32>,
    paces: &[v2::CreditPace],
) -> Vec<CreditMarker> {
    let white_x = white.map(|f| pace_marker(bar, f).1.left + 1.);
    let mut markers: Vec<CreditMarker> = Vec::new();
    for pace in paces {
        let mut x = pace_marker(bar, pace.fraction).1.left + 1.;
        if let Some(w) = white_x
            && (w - x).abs() < 4.
        {
            x = if w - 4. >= bar.left + 2. {
                w - 4.
            } else {
                w + 4.
            };
        }
        if let Some(previous) = markers
            .iter_mut()
            .find(|m| (m.tick.left + 1. - x).abs() < 8.)
        {
            previous.tooltip.push('\n');
            previous.tooltip.push_str(&pace.tooltip);
            continue;
        }
        markers.push(CreditMarker {
            edge: r(x - 2., bar.top - 3., x + 2., bar.bottom + 3.),
            tick: r(x - 1., bar.top - 2., x + 1., bar.bottom + 2.),
            hit: r(
                (x - 4.).max(bar.left),
                bar.top - 4.,
                (x + 4.).min(bar.right),
                bar.bottom + 4.,
            ),
            tooltip: pace.tooltip.clone(),
        });
    }
    markers
}

pub fn h(rect: Rect) -> f32 {
    (rect.bottom - rect.top).max(0.)
}

#[cfg(test)]
mod r6_layout_tests {
    use super::*;
    #[test]
    fn r6_body_fits_exactly_or_scrolls_to_its_last_line() {
        for lines in [1, 12, 60] {
            for cap in [240., 480., 800.] {
                let scene = Scene::build(
                    &view(),
                    Presentation {
                        overlay: Overlay::TakeoverCard {
                            body: "synthetic".into(),
                            confirming: true,
                            ready: true,
                            replace: false,
                        },
                        credits_body_lines: lines,
                        popup_offset: 100_000.,
                        ..Default::default()
                    },
                    cap,
                );
                let d = scene.dialog.unwrap();
                assert_eq!(h(d.card), (133. + lines as f32 * 20.).min(cap - 16.));
                assert!(h(d.body) <= d.body_height);
                assert!((d.body_offset + h(d.body) - d.body_height).abs() < 0.1);
                if 133. + lines as f32 * 20. <= cap - 16. {
                    assert_eq!(d.body_offset, 0.);
                    assert_eq!(h(d.body), d.body_height);
                } else {
                    assert!(d.body_offset > 0.);
                }
            }
        }
    }
    fn view() -> v2::View {
        v2::project("{\"accounts\":[]}", std::time::SystemTime::UNIX_EPOCH).unwrap()
    }
    #[test]
    fn takeover_is_third_and_whole_item_clickable() {
        let scene = Scene::build(
            &view(),
            Presentation {
                overlay: Overlay::Add,
                ..Default::default()
            },
            600.,
        );
        let popup = scene.popup.as_ref().unwrap();
        assert_eq!(popup.items.len(), 4);
        assert_eq!(popup.items[3].text, "Claude API 키 추가");
        assert_eq!(
            popup.items[3].target,
            Target::Menu {
                id: None,
                action: MenuAction::AddPaid
            }
        );
        let item = &popup.items[2];
        assert_eq!(item.text, "다른 앱에서 계정 가져오기");
        for x in [item.rect.left + 1., item.rect.right - 1.] {
            for y in [item.rect.top + 1., item.rect.bottom - 1.] {
                assert_eq!(scene.hit_test(x, y), Some(&item.target));
            }
        }
        let providers = Scene::build(
            &view(),
            Presentation {
                overlay: Overlay::TakeoverProviders,
                ..Default::default()
            },
            600.,
        );
        let popup = providers.popup.as_ref().unwrap();
        assert_eq!(
            popup
                .items
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            ["Codex 폴더에서 가져오기", "Claude 폴더에서 가져오기"]
        );
        for item in &popup.items {
            for scale in [1., 1.5, 2.] {
                for x in [item.rect.left + 1., item.rect.right - 1.] {
                    for y in [item.rect.top + 1., item.rect.bottom - 1.] {
                        // Native mouse coordinates are physical; geometry is DIP.
                        let px = (x * scale).round();
                        let py = (y * scale).round();
                        assert_eq!(
                            providers.hit_test(px / scale, py / scale),
                            Some(&item.target)
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn long_inspect_and_replace_confirmation_keep_buttons_contained_and_underlay_blocked() {
        for cap in [240., 480., 800.] {
            for confirming in [false, true] {
                for ready in [false, true] {
                    let scene = Scene::build(
                        &view(),
                        Presentation {
                            overlay: Overlay::TakeoverCard {
                                body: "합성 긴 경로\n".repeat(60),
                                confirming,
                                ready,
                                replace: true,
                            },
                            credits_body_lines: 60,
                            popup_offset: 100_000.,
                            ..Default::default()
                        },
                        cap,
                    );
                    let d = scene.dialog.as_ref().unwrap();
                    assert!(contains(scene.rect, d.card.left, d.card.top));
                    assert!(d.card.bottom <= scene.rect.bottom);
                    assert!(d.body.bottom <= d.button_bar.top);
                    assert!(d.body_offset > 0.);
                    assert!(d.body_offset + h(d.body) <= d.body_height + 0.1);
                    assert_eq!(
                        d.buttons[0].label,
                        if confirming {
                            "교체하고 가져오기"
                        } else {
                            "경고 확인"
                        }
                    );
                    assert_eq!(d.buttons[0].enabled, ready);
                    for b in &d.buttons {
                        assert!(b.hit.left >= d.card.left && b.hit.right <= d.card.right);
                        assert!(b.hit.top >= d.card.top && b.hit.bottom <= d.card.bottom);
                        let hit = scene.hit_test(
                            (b.hit.left + b.hit.right) / 2.,
                            (b.hit.top + b.hit.bottom) / 2.,
                        );
                        assert_eq!(hit, if b.enabled { Some(&b.target) } else { None });
                    }
                    assert_eq!(
                        scene.hit_test(1., scene.rect.bottom - 1.),
                        Some(&Target::Blocked)
                    );
                }
            }
        }
    }
}
pub fn contains(rect: Rect, x: f32, y: f32) -> bool {
    x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
}
pub fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let rect = r(
        a.left.max(b.left),
        a.top.max(b.top),
        a.right.min(b.right),
        a.bottom.min(b.bottom),
    );
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}
fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}
fn push_target(out: &mut Vec<HitBox>, rect: Rect, clip: Rect, target: Target, enabled: bool) {
    if let Some(rect) = intersection(rect, clip) {
        out.push(HitBox {
            rect,
            target,
            enabled,
        });
    }
}
fn shift(rect: &mut Rect, dy: f32) {
    rect.top += dy;
    rect.bottom += dy;
}
fn shift_button(b: &mut ButtonBox, dy: f32) {
    shift(&mut b.visual, dy);
    shift(&mut b.hit, dy);
}
fn shift_row(row: &mut RowBox, dy: f32) {
    for rect in [
        &mut row.rect,
        &mut row.hover,
        &mut row.line1,
        &mut row.more,
        &mut row.name,
    ] {
        shift(rect, dy);
    }
    for rect in [
        &mut row.plan,
        &mut row.paid_key,
        &mut row.outside_note,
        &mut row.chip,
        &mut row.usage,
        &mut row.reset,
        &mut row.bar,
        &mut row.bar_fill,
        &mut row.credits,
        &mut row.reset_credits,
        &mut row.reason,
        &mut row.forecast,
    ]
    .into_iter()
    .flatten()
    {
        shift(rect, dy);
    }
    if let Some(reason) = &mut row.compact_reason {
        shift(&mut reason.rect, dy);
    }
    for rect in &mut row.subscription {
        shift(rect, dy);
    }
    for line in &mut row.usage_lines {
        shift(&mut line.line, dy);
        if let Some(reset) = &mut line.reset {
            shift(reset, dy);
        }
        shift(&mut line.bar, dy);
        if let Some(goal) = &mut line.goal {
            shift(&mut goal.hit, dy);
        }
        for m in &mut line.credit_markers {
            shift(&mut m.edge, dy);
            shift(&mut m.tick, dy);
            shift(&mut m.hit, dy);
        }
        if let Some(fill) = &mut line.fill {
            shift(fill, dy);
        }
    }
    for b in row
        .button
        .iter_mut()
        .chain(row.reset_credit_action.iter_mut())
    {
        shift_button(b, dy);
    }
}
fn shift_section(section: &mut SectionBox, dy: f32) {
    shift(&mut section.rect, dy);
    shift(&mut section.label, dy);
    for rect in &mut section.dividers {
        shift(rect, dy);
    }
    for rect in [
        &mut section.disclosure,
        &mut section.hint,
        &mut section.empty_message,
    ]
    .into_iter()
    .flatten()
    {
        shift(rect, dy);
    }
    for row in section.rows.iter_mut().chain(&mut section.disabled_rows) {
        shift_row(row, dy);
    }
    if let Some(b) = &mut section.add_button {
        shift_button(b, dy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::{Duration, UNIX_EPOCH};

    fn account(id: &str) -> Value {
        json!({"id":id,"provider":"codex","email":format!("{id}@example.invalid"),"user_state":"active","health":{"kind":"ready"},"pool_eligible":true,"source":{"kind":"oauth"}})
    }
    fn view(accounts: Vec<Value>, eligible: u64) -> v2::View {
        v2::project(
            &json!({"version":"0.1.0","accounts":accounts,"pools":{"codex":{"eligible":eligible}}})
                .to_string(),
            UNIX_EPOCH + Duration::from_secs(1_792_324_500),
        )
        .unwrap()
    }
    fn ready_view() -> v2::View {
        view(vec![account("a")], 1)
    }

    #[test]
    fn paid_key_stays_visible_beside_claude_and_has_only_paid_actions() {
        use crate::i18n::{UiLanguage, with_language};
        use qb_core::paid::{PaidCaps, PaidKeyView};
        for language in [UiLanguage::Ko, UiLanguage::En] {
            with_language(language, || {
                for enabled in [false, true] {
                    let key = PaidKeyView {
                        id: "ck-123abc".into(),
                        label: "common".repeat(12),
                        enabled,
                        organization: Some("synthetic".into()),
                        quarantined: false,
                        caps: Some(PaidCaps {
                            daily: 20_000_000,
                            total: None,
                            rolling_5h: None,
                            rolling_7d: None,
                            per_request: None,
                            per_session: None,
                            expires_at: None,
                        }),
                        total_spent: 5_000_000,
                        daily_spent: 5_000_000,
                        rolling_5h_spent: 0,
                        rolling_7d_spent: 0,
                        in_flight: false,
                    };
                    let mut subscription = account("sub");
                    subscription["provider"] = json!("claude");
                    let wire = json!({"accounts":[subscription]}).to_string();
                    let v = v2::project_with_paid(&wire, UNIX_EPOCH, &[key]).unwrap();
                    let section = v.sections.iter().find(|s| s.provider == "claude").unwrap();
                    assert!(section.rows.iter().any(|row| row.raw.id == "sub"));
                    let model = section.rows.iter().find(|row| row.paid.is_some()).unwrap();
                    let id = &model.raw.id;
                    // A key can arrive while the flyout is already open and order is frozen.
                    let mut presentation = Presentation {
                        frozen: capture_order(&v2::project(&wire, UNIX_EPOCH).unwrap()),
                        ..Presentation::default()
                    };
                    let scene = Scene::build(&v, presentation.clone(), 1000.);
                    let row = scene.row(id).unwrap();
                    assert!(
                        !row.disabled_slot
                            && row.button.is_none()
                            && row.reset_credit_action.is_none()
                    );
                    assert!(row.usage_lines.is_empty() && row.reset_credits.is_none());
                    assert_eq!(h(row.rect), 74.);
                    let key_mark = row.paid_key.unwrap();
                    assert!(
                        row.name.right < key_mark.left && key_mark.right < row.plan.unwrap().left
                    );
                    assert!(row.plan.unwrap().right <= row.chip.unwrap().left);
                    assert!(row.usage.unwrap().bottom < row.bar.unwrap().top);
                    assert_eq!(row.bar_fill.unwrap().right - row.bar.unwrap().left, 246.);
                    assert!(inside(row.bar.unwrap(), row.rect));
                    presentation.overlay = Overlay::RowMenu(id.clone());
                    presentation.reset_busy = true;
                    let scene = Scene::build(&v, presentation.clone(), 1000.);
                    let menu = scene.popup.as_ref().unwrap();
                    assert_eq!(menu.items.len(), if enabled { 2 } else { 1 });
                    let settings = menu.items.last().unwrap();
                    assert_eq!(
                        settings.target,
                        Target::Menu {
                            id: Some(id.clone()),
                            action: MenuAction::PaidSettings
                        }
                    );
                    assert_eq!(
                        settings.text,
                        if language == UiLanguage::En {
                            "API key settings…"
                        } else {
                            "API 키 설정…"
                        }
                    );
                    assert!(
                        menu.info.iter().any(|line| line.tooltip.as_ref()
                            == Some(&model.paid.as_ref().unwrap().tooltip))
                    );
                    assert!(
                        menu.items
                            .iter()
                            .all(|item| item.enabled && inside(item.rect, menu.clip))
                    );
                    if enabled {
                        presentation.core_ok = false;
                        presentation.overlay = Overlay::None;
                        let offline = Scene::build(&v, presentation.clone(), 1000.);
                        let (x, y) = center(offline.row(id).unwrap().hover);
                        assert_eq!(offline.hit_test(x, y), Some(&Target::Row(id.clone())));
                        presentation.overlay = Overlay::RowMenu(id.clone());
                        let offline = Scene::build(&v, presentation, 1000.);
                        let stop = &offline.popup.as_ref().unwrap().items[0];
                        let (x, y) = center(stop.rect);
                        assert_eq!(
                            offline.hit_test(x, y),
                            Some(&Target::Menu {
                                id: Some(id.clone()),
                                action: MenuAction::PaidDisable
                            })
                        );
                    }
                }
            });
        }
    }
    #[test]
    fn credit_ticks_keep_white_visible_and_merge_close_deadlines() {
        for width in [64., 328.] {
            for f in [0., 0.5, 1.] {
                let bar = r(16., 20., 16. + width, 24.);
                let (white, _) = pace_marker(bar, f);
                let paces = ["A", "B"].map(|s| v2::CreditPace {
                    fraction: f,
                    tooltip: s.into(),
                });
                let markers = credit_markers(bar, Some(f), &paces);
                assert_eq!(markers.len(), 1);
                let m = &markers[0];
                assert!(m.edge.right <= white.left || m.edge.left >= white.right);
                assert!(m.edge.left >= bar.left && m.edge.right <= bar.right);
                assert_eq!(m.tooltip, "A\nB");
            }
        }
    }

    #[test]
    fn weekly_goal_preserves_credit_tooltip_and_tick_at_both_widths() {
        for width in [64., 328.] {
            let track = r(16., 24., 16. + width, 28.);
            let credits = credit_markers(
                track,
                Some(0.5),
                &[v2::CreditPace {
                    fraction: 0.5,
                    tooltip: "credit".into(),
                }],
            );
            let goal = crate::weekly_goal::Pace {
                fraction: 0.5,
                tooltip: "weekly".into(),
            };
            let m = goal_marker(track, Some(&goal), &credits).unwrap();
            assert_eq!(m.tooltip, "weekly\ncredit");
            assert_eq!((m.hit.left + m.hit.right) / 2., track.left + width / 2.);
            assert!(m.bands().all(|(r, _)| r.bottom <= track.top + 1.));
            assert!(m.bands().any(|(_, inner)| inner));
            assert!(goal_marker(track, None, &credits).is_none());
        }
    }

    #[test]
    fn pace_marker_is_centered_and_stays_in_both_track_widths() {
        for width in [64., 328.] {
            let track = r(16., 24., 16. + width, 28.);
            let (_, tick) = pace_marker(track, 0.5);
            assert_eq!(tick.left, 16. + width / 2. - 1.);
            assert_eq!(tick.right - tick.left, 2.);
            assert_eq!(h(tick), 8.);
            assert_eq!(pace_marker(track, 0.).0.left, track.left);
            assert_eq!(pace_marker(track, 1.).0.right, track.right);
        }
    }

    #[test]
    fn r18_subscription_lines_expand_native_cards_with_measured_wrapping() {
        for state in ["active", "disabled", "relogin"] {
            let excluded = state != "active";
            let mut wire = account("date-card");
            if state == "disabled" {
                wire["user_state"] = json!("disabled");
            } else if state == "relogin" {
                wire["health"] = json!({"kind":"needs_relogin"});
            }
            wire["pool_eligible"] = json!(!excluded);
            wire["windows"] =
                json!([{"name":"5h","used_pct":25,"reset_at":"2099-01-01T00:00:00Z"}]);
            wire["outside_used"] = json!(true);
            let baseline = view(vec![wire.clone()], u64::from(!excluded));
            wire["subscription"] = json!({"provider":"codex","active_until":"2026-10-20T12:00:00Z",
                "last_checked":"2026-10-01T00:00:00Z"});
            let projected = view(vec![wire], u64::from(!excluded));
            let row = find_row(&projected, "date-card").unwrap();
            let before = find_row(&baseline, "date-card").unwrap();
            let now: chrono::DateTime<chrono::Utc> =
                (UNIX_EPOCH + Duration::from_secs(1_792_324_500)).into();
            let detail = v2::detailed_row(row, now);
            let Some(qb_proto::AdminSubscription::Codex {
                active_until,
                last_checked,
                ..
            }) = &row.raw.subscription
            else {
                panic!("native Codex subscription facts must remain in compact raw metadata");
            };
            assert_eq!(active_until.as_deref(), Some("2026-10-20T12:00:00Z"));
            assert_eq!(last_checked.as_deref(), Some("2026-10-01T00:00:00Z"));
            assert!(!detail.subscription_lines.is_empty());
            assert_eq!(
                detail.subscription_lines,
                v2::subscription_lines(&row.raw, now.with_timezone(&chrono::Local).fixed_offset())
            );
            // Actual Usage projection rebuilds relogin details; disabled accounts
            // remain omitted from that tab under its existing contract.
            let clock = crate::dashboard_model::Clock {
                now: now.with_timezone(&chrono::Local).fixed_offset(),
                day_start: now - chrono::Duration::days(1),
                day_end: now + chrono::Duration::days(1),
            };
            let dashboard = crate::dashboard_model::project(
                &crate::dashboard_model::DashboardSnapshot::new(projected.clone()),
                &mut crate::state::DashboardState::default(),
                &clock,
            );
            let usage = dashboard.usage.iter().find(|tile| tile.id == "date-card");
            if state == "disabled" {
                assert!(usage.is_none());
            } else {
                assert_eq!(usage.unwrap().subscription_lines, detail.subscription_lines);
            }
            if excluded {
                assert!(row.subscription_lines.is_empty());
                assert!(
                    Scene::build(&projected, Presentation::default(), 1000.)
                        .row("date-card")
                        .is_none()
                );
                let mut p = Presentation::default();
                p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
                let open = Scene::build(&projected, p.clone(), 1000.);
                let old = Scene::build(&baseline, p, 1000.);
                let boxes = open.row("date-card").unwrap();
                assert_eq!(h(boxes.rect), 44.);
                assert_eq!(h(boxes.rect), h(old.row("date-card").unwrap().rect));
                assert!(
                    boxes.subscription.is_empty() && boxes.usage.is_none() && boxes.bar.is_none()
                );
                assert!(boxes.button.is_none() && boxes.outside_note.is_none());
                assert!(inside(
                    boxes.compact_reason.as_ref().unwrap().rect,
                    boxes.rect
                ));
                let mut shifted = boxes.clone();
                shift_row(&mut shifted, 17.);
                assert_eq!(
                    shifted.compact_reason.as_ref().unwrap().rect.top,
                    boxes.compact_reason.as_ref().unwrap().rect.top + 17.
                );
                assert_eq!(shifted.more.top, boxes.more.top + 17.);
                continue;
            }
            assert!(!row.subscription_lines.is_empty());
            let mut presentation = Presentation::default();
            // Real native text measurements can wrap the English notice.
            for line in &row.subscription_lines {
                presentation.subtitle_lines.insert(line.clone(), 2);
            }
            let boxes = row_box(row, false, 100., &presentation);
            let old = row_box(before, false, 100., &presentation);
            assert_eq!(
                boxes.rect.bottom - old.rect.bottom,
                row.subscription_lines.len() as f32 * 38.
            );
            assert_eq!(boxes.subscription.len(), row.subscription_lines.len());
            for rect in &boxes.subscription {
                assert!(inside(*rect, boxes.rect));
                assert!(rect.top >= boxes.line1.bottom);
            }
            for pair in boxes.subscription.windows(2) {
                assert!(pair[0].bottom < pair[1].top);
            }
            assert!(boxes.subscription.last().unwrap().bottom < boxes.outside_note.unwrap().top);
            if let Some(usage) = boxes.usage {
                assert!(boxes.outside_note.unwrap().bottom < usage.top);
            }
            assert_eq!(boxes.more, old.more);
            let mut shifted = boxes.clone();
            shift_row(&mut shifted, 17.);
            assert_eq!(shifted.subscription[0].top, boxes.subscription[0].top + 17.);
        }
    }
    fn inside(inner: Rect, outer: Rect) -> bool {
        inner.left >= outer.left
            && inner.top >= outer.top
            && inner.right <= outer.right
            && inner.bottom <= outer.bottom
    }
    fn center(rect: Rect) -> (f32, f32) {
        ((rect.left + rect.right) / 2., (rect.top + rect.bottom) / 2.)
    }
    fn relogin() -> Value {
        let mut a = account("a");
        a["health"] = json!({"kind":"needs_relogin"});
        a["pool_eligible"] = json!(false);
        a
    }
    fn disabled(id: &str) -> Value {
        let mut a = account(id);
        a["user_state"] = json!("disabled");
        a["pool_eligible"] = json!(false);
        a
    }
    fn credits() -> Value {
        let mut a = account("a");
        a["quota_credit_releasable"] = json!(true);
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account","until":"2099-01-01T00:00:00Z"});
        a["credits"] = json!({"has_credits":true,"balance":19395.23});
        a["pool_eligible"] = json!(false);
        a
    }

    #[test]
    fn credit_guard_menu_explains_the_stop_without_a_release_action() {
        for (used, balance, message) in [
            (99., 12., "유료 크레딧 보호 · 잔여 1% 이하에서 중단"),
            (99.8, 12., "유료 크레딧 보호 · 잔여 1% 이하에서 중단"),
            (100., 12., "구독 한도 소진 · 재설정 대기 중"),
            (100., 0., "구독 한도 소진 · 재설정 대기 중"),
        ] {
            let mut a = credits();
            a["credits"] = json!({"balance":balance});
            a["windows"] = json!([{"name":"7d","used_pct":used}]);
            let v = view(vec![a], 0);
            let scene = Scene::build(
                &v,
                Presentation {
                    core_ok: true,
                    overlay: Overlay::RowMenu("a".into()),
                    ..Presentation::default()
                },
                1000.,
            );
            let popup = scene.popup.as_ref().unwrap();
            assert!(
                popup
                    .info
                    .iter()
                    .any(|i| i.text == message && inside(i.rect, popup.clip))
            );
            assert!(!popup.items.iter().any(|i| matches!(
                i.target,
                Target::Menu {
                    action: MenuAction::ReleaseHold,
                    ..
                }
            )));
        }
    }

    #[test]
    fn release_hold_menu_is_explicit_and_disabled_when_core_is_unavailable() {
        let mut a = credits();
        a["quota_credit_releasable"] = json!(false);
        a["allow_credits"] = json!(true);
        let v = view(vec![a], 0);
        for core_ok in [false, true] {
            let scene = Scene::build(
                &v,
                Presentation {
                    core_ok,
                    overlay: Overlay::RowMenu("a".into()),
                    ..Presentation::default()
                },
                1000.,
            );
            let popup = scene.popup.as_ref().unwrap();
            let target = Target::Menu {
                id: Some("a".into()),
                action: MenuAction::ReleaseHold,
            };
            let item = popup
                .items
                .iter()
                .find(|item| item.target == target)
                .unwrap();
            assert_eq!(item.text, "한도 해제로 보고 다시 시도");
            assert_eq!(item.enabled, core_ok);
            assert!(inside(item.label, item.rect));
        }
        let v = ready_view();
        assert!(
            !row_parts(&v.sections[1].rows[0], true)
                .iter()
                .any(|part| matches!(
                    part,
                    Part::Item(
                        _,
                        _,
                        _,
                        _,
                        Target::Menu {
                            action: MenuAction::ReleaseHold,
                            ..
                        },
                        _
                    )
                ))
        );
    }

    #[test]
    fn header_and_empty_reference_dimensions() {
        let empty = view(vec![], 0);
        let scene = Scene::build(&empty, Presentation::default(), 1000.);
        assert_eq!(scene.rect, r(0., 0., 360., 298.));
        assert_eq!(h(scene.header.rect), 41.);
        assert_eq!(h(scene.footer.rect), 48.);
        let empty = scene.empty.as_ref().unwrap();
        assert_eq!(
            empty.buttons[0].visual.right - empty.buttons[0].visual.left,
            160.
        );
        assert_eq!(
            empty.buttons[1].visual.left - empty.buttons[0].visual.right,
            8.
        );
        for b in &empty.buttons {
            assert!(inside(b.visual, scene.list));
            let (x, y) = center(b.visual);
            assert_eq!(scene.hit_test(x, y), Some(&b.target));
        }
        let scene = Scene::build(&ready_view(), Presentation::default(), 1000.);
        assert!(scene.header.forecasts.is_empty());
        assert_eq!(h(scene.header.rect), 75.);
        assert_eq!(scene.header.summaries.len(), 2);
        let [first, second] = [scene.header.summaries[0], scene.header.summaries[1]];
        assert!(first.right < second.left && first.top == second.top);
        let empty_provider = &scene.sections[0];
        assert_eq!(h(empty_provider.label), 0.);
        let add = empty_provider.add_button.as_ref().unwrap();
        let (x, y) = center(add.visual);
        assert_eq!(
            scene.hit_test(x, y),
            Some(&Target::AddProvider("claude".into()))
        );
        let scene = Scene::build(&view(vec![relogin()], 0), Presentation::default(), 1000.);
        assert!(scene.header.forecasts.is_empty());
        assert!(scene.header.note.is_some());
        assert_eq!(h(scene.header.rect), 97.);
        let scene = Scene::build(
            &ready_view(),
            Presentation {
                core_ok: false,
                ..Presentation::default()
            },
            1000.,
        );
        assert_eq!(h(scene.header.rect), 97.);
        assert!(scene.header.banner.is_some());
        assert!(scene.header.summaries.is_empty());
    }

    #[test]
    fn only_scheduled_providers_add_a_measured_goal_line() {
        let mut v = ready_view();
        let mut p = Presentation::default();
        v.summaries[1].flyout_forecast = "09:00까지 · 1개 계정 속도 부족".into();
        let single = Scene::build(&v, p.clone(), 1000.);
        assert_eq!(single.header.forecasts.len(), 1);
        assert_eq!(h(single.header.forecasts[0]), 16.);
        assert_eq!(h(single.header.rect), 75. + 23.);
        v.summaries[0].flyout_forecast = "By tomorrow 09:00 · Measuring pace".into();
        p.subtitle_lines
            .insert(v.summaries[0].flyout_forecast.clone(), 2);
        let both = Scene::build(&v, p.clone(), 1000.);
        assert_eq!(both.header.forecasts.len(), 2);
        assert_eq!(h(both.header.forecasts[0]), 32.);
        assert!(both.header.forecasts[0].bottom < both.header.forecasts[1].top);
        assert!(
            both.header
                .forecasts
                .iter()
                .all(|r| inside(*r, both.header.rect))
        );
        assert_eq!(h(both.header.rect), 75. + 23. + 39.);
        for s in &v.summaries {
            p.text_widths
                .insert(text_key(&summary_status(s), 12, true), 126.);
        }
        let wide = Scene::build(&v, p, 1000.);
        assert_eq!(
            wide.header.summaries[0].bottom,
            wide.header.summaries[1].top
        );
        assert!(wide.header.summaries[1].bottom <= wide.header.forecasts[0].top);
    }
    #[test]
    fn r27_codex_reset_line_and_cta_fit_actual_row_list_and_footer() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                for used in [50, 100] {
                    let mut wire = account("reset-card");
                    wire["plan"] = json!("plus");
                    wire["windows"] = json!([{
                        "name":"5h", "used_pct":used, "reset_at":"2099-01-01T00:00:00Z"
                    }]);
                    wire["reset_credits"] = json!({
                        "state":"fresh", "available_count":2, "grants":[]
                    });
                    let projected = view(vec![wire], 1);
                    let model = find_row(&projected, "reset-card").unwrap();
                    assert!(model.excluded_reason.is_none());
                    assert!(model.reset_credits.as_ref().unwrap().text.contains('2'));
                    let scene = Scene::build(&projected, Presentation::default(), 1000.);
                    assert_eq!(
                        scene.max_offset, 0.,
                        "the entire single card must fit naturally"
                    );
                    let row = scene.row("reset-card").unwrap();
                    assert!(!row.disabled_slot);
                    assert!(inside(row.rect, scene.list));
                    let line = row
                        .reset_credits
                        .expect("actual projected Codex reset line");
                    assert!(
                        inside(line, row.rect),
                        "reset line exceeds its allocated row"
                    );
                    assert!(
                        inside(line, scene.list),
                        "reset line is clipped by the list"
                    );
                    assert!(line.bottom <= scene.footer.rect.top);
                    assert_eq!(row.reset_credit_action.is_some(), used == 100);
                    if let Some(button) = &row.reset_credit_action {
                        assert!(line.bottom <= button.visual.top);
                        for bounds in [button.visual, button.hit] {
                            assert!(inside(bounds, row.rect), "CTA exceeds its allocated row");
                            assert!(inside(bounds, scene.list), "CTA is clipped by the list");
                            assert!(bounds.bottom <= scene.footer.rect.top);
                        }
                        let target = scene
                            .targets
                            .iter()
                            .find(|hit| hit.target == button.target)
                            .unwrap();
                        assert_eq!(target.rect, button.hit, "CTA hit area must not be clipped");
                        let (x, y) = center(button.visual);
                        assert_eq!(scene.hit_test(x, y), Some(&button.target));
                    }
                }
            });
        }
    }
    #[test]
    fn r27_claude_reset_inventory_adds_no_geometry_or_height() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                let mut wire = account("claude-card");
                wire["provider"] = json!("claude");
                wire["plan"] = json!("pro");
                wire["windows"] = json!([{
                    "name":"5h", "used_pct":100, "reset_at":"2099-01-01T00:00:00Z"
                }]);
                let baseline =
                    Scene::build(&view(vec![wire.clone()], 1), Presentation::default(), 1000.);
                wire["reset_credits"] = json!({
                    "state":"fresh", "available_count":2, "grants":[]
                });
                let projected = view(vec![wire], 1);
                let model = find_row(&projected, "claude-card").unwrap();
                assert!(model.excluded_reason.is_none());
                assert!(model.reset_credits.is_none());
                let scene = Scene::build(&projected, Presentation::default(), 1000.);
                let row = scene.row("claude-card").unwrap();
                assert!(row.reset_credits.is_none() && row.reset_credit_action.is_none());
                assert_eq!(row.rect, baseline.row("claude-card").unwrap().rect);
                assert_eq!(scene.content_height, baseline.content_height);
                assert_eq!(scene.rect, baseline.rect);
                assert!(inside(row.rect, scene.list));
            });
        }
    }
    #[test]
    fn row_formula_and_visual_coordinates() {
        let v = ready_view();
        let scene = Scene::build(&v, Presentation::default(), 1000.);
        let row = scene.row("a").unwrap();
        assert_eq!(h(row.rect), 66.);
        assert!(row.forecast.is_none() && row.reset_credits.is_none());
        assert!(find_row(&v, "a").unwrap().reset_credits.is_some());
        assert_eq!(row.hover.left, 4.);
        assert_eq!(row.hover.right, 356.);
        assert_eq!(row.more.left, 324.);
        assert_eq!(row.more.right, 352.);
        assert_eq!(h(row.line1), 24.);
        assert_eq!(row.line1.top - row.rect.top, 10.);
        assert_eq!(h(row.usage.unwrap()), 16.);
        assert!(row.usage_lines.is_empty() && row.bar.is_none());
        let v = view(vec![relogin()], 0);
        assert!(
            Scene::build(&v, Presentation::default(), 1000.)
                .row("a")
                .is_none()
        );
        let mut p = Presentation::default();
        p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
        let scene = Scene::build(&v, p, 1000.);
        let row = scene.row("a").unwrap();
        assert_eq!(h(row.rect), 44.);
        assert!(row.usage.is_none());
        assert!(row.button.is_none() && row.reason.is_none() && row.subscription.is_empty());
        let reason = row.compact_reason.as_ref().unwrap();
        assert_eq!(h(reason.rect), 16.);
        assert_eq!(reason.text, "다시 로그인 필요");
        assert!(inside(reason.rect, row.rect));
        assert!(inside(row.more, row.rect));
        assert!(
            row_parts(find_row(&v, "a").unwrap(), true)
                .iter()
                .any(|part| matches!(
                    part,
                    Part::Item(
                        _,
                        _,
                        _,
                        _,
                        Target::Menu {
                            action: MenuAction::Relogin,
                            ..
                        },
                        true
                    )
                ))
        );
        let v = view(vec![credits()], 0);
        assert_eq!(
            find_row(&v, "a").unwrap().action.as_ref().unwrap().kind,
            v2::ActionKind::AllowCredits
        );
        let scene = Scene::build(&v, Presentation::default(), 1000.);
        let row = scene.row("a").unwrap();
        assert_eq!(h(row.rect), 96.);
        assert_eq!(h(row.button.as_ref().unwrap().visual), 24.);
        assert!(row.credits.is_some());
    }
    #[test]
    fn two_usage_windows_add_one_ordered_line_and_bar() {
        let mut a = account("a");
        a["windows"] = json!([
            {"name":"7d","used_pct":99,"reset_at":"2026-10-26T00:00:00Z"},
            {"name":"5h","used_pct":25,"reset_at":"2026-10-21T20:00:00Z"}
        ]);
        let scene = Scene::build(&view(vec![a], 1), Presentation::default(), 1000.);
        let row = scene.row("a").unwrap();
        assert_eq!(h(row.rect), 100.);
        assert_eq!(h(row.bar.unwrap()), 4.);
        assert_eq!(row.bar.unwrap().top - row.usage.unwrap().bottom, 4.);
        assert_eq!(row.usage_lines.len(), 2);
        assert_eq!(row.usage_lines[0].line.top, row.usage.unwrap().top);
        assert_eq!(
            row.usage_lines[1].line.top - row.usage_lines[0].line.top,
            26.
        );
        assert_eq!(row.usage_lines[1].bar.top - row.usage_lines[0].bar.top, 26.);
        assert_eq!(
            row.usage_lines[0].fill.unwrap().right - 16.,
            (328_f32 * 75. / 100.).round().max(4.)
        );
    }
    #[test]
    fn one_line_limits_share_aligned_gauges_and_fall_back_when_narrow() {
        let mut a = account("a");
        a["windows"] = json!([
            {"name":"7d","used_pct":99,"reset_at":"2026-10-26T00:00:00Z"},
            {"name":"5h","used_pct":25,"reset_at":"2026-10-21T20:00:00Z"}
        ]);
        let v = view(vec![a], 1);
        let above = Scene::build(&v, Presentation::default(), 1000.);
        let inline = Scene::build(
            &v,
            Presentation {
                limits_inline: true,
                ..Presentation::default()
            },
            1000.,
        );
        let (above, row) = (above.row("a").unwrap(), inline.row("a").unwrap());
        // Two lines: 30 + 26 above the gauge become 22 + 22 on one line.
        assert_eq!(h(above.rect) - h(row.rect), 12.);
        let [first, second] = [&row.usage_lines[0], &row.usage_lines[1]];
        assert_eq!(second.line.top - first.line.top, 22.);
        for line in [first, second] {
            // The gauge sits on the text line, after the text and before the reset time.
            assert_eq!(line.bar.top, line.line.top + 6.);
            assert_eq!(h(line.bar), 4.);
            assert!(line.bar.left >= line.line.right + 8.);
            let reset = line.reset.unwrap();
            assert!(line.bar.right + 8. <= reset.left + 0.5);
            assert_eq!(reset.right, 344.);
            assert!(line.bar.right - line.bar.left >= 48.);
        }
        assert_eq!(
            (first.bar.left, first.bar.right),
            (second.bar.left, second.bar.right)
        );
        // Fill keeps the remaining share of the shorter gauge (75% left on 5h).
        let width = second.bar.right - second.bar.left;
        assert_eq!(
            first.fill.unwrap().right - first.bar.left,
            (width * 75. / 100.).round().max(4.)
        );
        // Text too wide for a 48 px gauge keeps the text-above layout for the row.
        let mut wide = Presentation {
            limits_inline: true,
            ..Presentation::default()
        };
        for line in &find_row(&v, "a").unwrap().usage.as_ref().unwrap().lines {
            wide.text_widths
                .insert(text_key(&line.window.label, 12, false), 200.);
        }
        let fallback = Scene::build(&v, wide, 1000.);
        let fallback = fallback.row("a").unwrap();
        assert_eq!(h(fallback.rect), h(above.rect));
        assert_eq!(
            fallback.usage_lines[0].bar.top,
            fallback.usage_lines[0].line.top + 20.
        );
    }
    #[test]
    fn aligned_rows_keep_pause_and_resume_beside_the_same_quota_when_the_last_account_stops() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                let mut a = account("a");
                a["reserve_5h"] = json!(15);
                a["windows"] = json!([
                    {"name":"5h","used_pct":0,"reset_at":"2099-01-01T00:00:00Z"},
                    {"name":"7d","used_pct":99,"reset_at":"2099-01-07T00:00:00Z"}
                ]);
                let mut b = account("b");
                b["windows"] = json!([{"name":"7d","used_pct":80}]);
                b["user_state"] = json!("paused");
                b["pool_eligible"] = json!(false);
                let active = view(vec![a.clone(), b.clone()], 1);
                let p = Presentation {
                    limits_inline: true,
                    frozen: capture_order(&active),
                    ..Default::default()
                };
                let before = Scene::build(&active, p.clone(), 540.);
                assert!(active.note.is_none());
                let row = before.row("a").unwrap();
                assert_eq!(h(row.rect), 88.);
                assert!(row.subscription.is_empty());
                assert!(
                    folded_reserve(find_row(&active, "a").unwrap())
                        .unwrap()
                        .contains("15%")
                );
                let bar = row.usage_lines[0].bar;
                for id in ["a", "b"] {
                    for line in &before.row(id).unwrap().usage_lines {
                        assert_eq!((line.bar.left, line.bar.right), (bar.left, bar.right));
                    }
                }
                let pause = pause_bounds(row);
                let (x, y) = center(pause);
                assert_eq!(before.hit_test(x, y), Some(&Target::Pause("a".into())));
                a["user_state"] = json!("paused");
                a["pool_eligible"] = json!(false);
                let mut paused = view(vec![a, b], 0);
                paused.note = Some("사용 불가".into());
                let after = Scene::build(&paused, p, 540.);
                assert_eq!(before.list, after.list);
                assert_eq!(pause, pause_bounds(after.row("a").unwrap()));
                assert_eq!(after.hit_test(x, y), Some(&Target::Resume("a".into())));
            });
        }
    }

    #[test]
    fn ordinary_dates_and_zero_inventory_stay_in_the_menu_with_reserve_visible() {
        let mut a = account("quiet");
        a["subscription"] = json!({"provider":"codex","active_until":"2099-01-01T00:00:00Z"});
        a["reset_credits"] = json!({"state":"fresh","available_count":0,"grants":[]});
        a["reserve_7d"] = json!(15);
        let v = view(vec![a], 1);
        let row = find_row(&v, "quiet").unwrap();
        assert_eq!(row.subscription_lines.len(), 2);
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::RowMenu("quiet".into()),
                ..Default::default()
            },
            900.,
        );
        let boxes = scene.row("quiet").unwrap();
        assert_eq!(boxes.subscription.len(), 1);
        assert!(visible_notes(row)[0].contains("15%"));
        assert!(boxes.reset_credits.is_none() && boxes.reset_credit_action.is_none());
        let menu = scene.popup.as_ref().unwrap();
        assert!(
            menu.info
                .iter()
                .any(|info| info.text == row.subscription_lines[0])
        );
        assert!(
            menu.info
                .iter()
                .any(|info| info.text == row.reset_credits.as_ref().unwrap().text)
        );
    }

    #[test]
    fn reserve_is_folded_only_when_all_floors_have_matching_usable_gauges() {
        for (blocked, weekly, used, fold) in [
            (false, true, 20, true),
            (false, false, 20, false),
            (true, true, 20, false),
            (false, true, 85, false),
        ] {
            let mut a = account("reserved");
            a["reserve_5h"] = json!(15);
            a["reserve_7d"] = json!(10);
            a["reserve_blocked"] = json!(blocked);
            a["windows"] = json!([{"name":"5h","used_pct":used}]);
            if weekly {
                a["windows"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"name":"7d","used_pct":50}));
            }
            let v = view(vec![a], 1);
            let row = find_row(&v, "reserved").unwrap();
            assert_eq!(folded_reserve(row).is_some(), fold);
            let note = &row.subscription_lines[0];
            assert!(note.contains("15%") && note.contains("10%"));
            let scene = Scene::build(
                &v,
                Presentation {
                    overlay: Overlay::RowMenu("reserved".into()),
                    ..Default::default()
                },
                900.,
            );
            assert_eq!(scene.row("reserved").unwrap().subscription.is_empty(), fold);
            if fold {
                let menu = scene.popup.as_ref().unwrap();
                assert!(menu.info.iter().any(|i| i.tooltip.as_ref() == Some(note)));
                assert!(menu.items.iter().any(|i| matches!(
                    i.target,
                    Target::Menu {
                        action: MenuAction::OpenAccount,
                        ..
                    }
                )));
            }
        }
    }

    #[test]
    fn lines_below_one_line_limits_move_up_with_them() {
        let mut spent = account("a");
        spent["windows"] = json!([
            {"name":"7d","used_pct":100,"reset_at":"2099-01-01T00:00:00Z"},
            {"name":"5h","used_pct":100,"reset_at":"2099-01-01T00:00:00Z"}
        ]);
        let mut alert = view(vec![spent], 0);
        let row = &mut alert.sections[1].rows[0];
        row.forecast_warning = true;
        row.forecast_lines = vec!["5시간 한도 소진 임박".into()];
        row.reason = Some("요청 속도 조절 중".into());
        let mut seen = [false; 4];
        for v in [ready_view(), view(vec![credits()], 0), alert] {
            let one_line = Presentation {
                limits_inline: true,
                ..Presentation::default()
            };
            let above = Scene::build(&v, Presentation::default(), 1000.);
            let inline = Scene::build(&v, one_line, 1000.);
            let (above, inline) = (above.row("a").unwrap(), inline.row("a").unwrap());
            let saved = h(above.rect) - h(inline.rect);
            let parts = |row: &RowBox| {
                [
                    row.forecast,
                    row.credits,
                    row.reset_credit_action.as_ref().map(|b| b.visual),
                    row.reason,
                ]
            };
            for (index, (a, b)) in parts(above).into_iter().zip(parts(inline)).enumerate() {
                assert_eq!(a.is_some(), b.is_some());
                if let (Some(a), Some(b)) = (a, b) {
                    seen[index] = true;
                    // The row shrinks by `saved`, so every later line rises by it.
                    assert_eq!(a.top - b.top, saved);
                    assert_eq!(h(a), h(b));
                    assert!(inside(b, inline.rect));
                    let limits = inline.usage_lines.last().map_or(0., |l| l.line.bottom);
                    assert!(b.top >= limits + 6.);
                }
            }
        }
        assert_eq!(seen, [true; 4]);
    }
    #[test]
    fn bar_fill_is_remaining_minimum_and_no_zero_fill() {
        for (used, width) in [(62., 125.), (99., 4.), (100., 0.)] {
            let mut a = account("a");
            a["windows"] = json!([{"name":"7d","used_pct":used,"reset_at":"2099-01-01T00:00:00Z"}]);
            let v = view(vec![a], 1);
            let scene = Scene::build(&v, Presentation::default(), 1000.);
            let row = scene.row("a").unwrap();
            assert_eq!(row.bar_fill.map(|r| r.right - r.left).unwrap_or(0.), width);
            if let Some(fill) = row.bar_fill {
                assert!(inside(fill, row.bar.unwrap()));
            }
        }
    }
    #[test]
    fn whole_row_and_button_share_exact_targets_with_button_precedence() {
        let v = view(vec![credits()], 0);
        assert_eq!(
            find_row(&v, "a").unwrap().action.as_ref().unwrap().kind,
            v2::ActionKind::AllowCredits
        );
        let scene = Scene::build(&v, Presentation::default(), 1000.);
        let row = scene.row("a").unwrap();
        let b = row.button.as_ref().unwrap();
        assert_eq!(
            b.target,
            Target::Inline {
                id: "a".into(),
                action: v2::ActionKind::AllowCredits
            }
        );
        let (x, y) = center(b.visual);
        assert_eq!(scene.hit_test(x, y), Some(&b.target));
        assert_eq!(h(b.hit), 32.);
        assert_eq!(b.hit.left, b.visual.left);
        assert_eq!(b.hit.right, b.visual.right);
        assert!(
            scene
                .targets
                .iter()
                .any(|t| t.rect == b.hit && t.target == b.target)
        );
        let (x, y) = center(row.more);
        assert_eq!(scene.hit_test(x, y), Some(&Target::Row("a".into())));
        assert_eq!(
            scene.hit_test(5., row.rect.top + 2.),
            Some(&Target::Row("a".into()))
        );
        assert_eq!(scene.hit_test(3., row.rect.top + 2.), None);
    }
    #[test]
    fn cap_scroll_only_list_and_clip_hitboxes() {
        let v = view(
            (0..9)
                .map(|i| {
                    let mut a = account(&format!("a{i:02}"));
                    a["windows"] = json!([
                        {"name":"5h","used_pct":25,"reset_at":"2099-01-01T00:00:00Z"},
                        {"name":"7d","used_pct":75,"reset_at":"2099-01-02T00:00:00Z"}
                    ]);
                    a
                })
                .collect(),
            9,
        );
        let a = Scene::build(&v, Presentation::default(), 400.);
        let b = Scene::build(
            &v,
            Presentation {
                offset: 87.,
                ..Presentation::default()
            },
            400.,
        );
        assert_eq!(a.rect, b.rect);
        assert_eq!(a.header.rect, b.header.rect);
        assert_eq!(a.footer.rect, b.footer.rect);
        assert_eq!(a.list, b.list);
        assert_eq!(a.rect.bottom, 400.);
        assert_eq!(
            a.row("a00").unwrap().rect.top - b.row("a00").unwrap().rect.top,
            87.
        );
        for target in &b.targets {
            if matches!(
                target.target,
                Target::Row(_)
                    | Target::Inline { .. }
                    | Target::Disclosure(_)
                    | Target::AddProvider(_)
            ) {
                assert!(inside(target.rect, b.list));
            }
        }
        assert_eq!(b.hit_test(8., b.list.top - 1.), None);
        let last = Scene::build(
            &v,
            Presentation {
                offset: f32::MAX,
                ..Presentation::default()
            },
            400.,
        );
        assert_eq!(last.offset, last.max_offset);
        let row = last.row("a08").unwrap();
        assert!(row.rect.bottom <= last.list.bottom);
        assert_eq!(row.usage_lines.len(), 2);
        assert!(inside(row.usage_lines[1].bar, last.list));
        assert_eq!(
            last.hit_test(20., row.rect.top + 10.),
            Some(&Target::Row("a08".into()))
        );
    }
    #[test]
    fn global_disclosure_is_collapsed_without_hint_and_compact_when_open() {
        let v = view(vec![disabled("off")], 0);
        let scene = Scene::build(&v, Presentation::default(), 1000.);
        let s = scene.sections.last().unwrap();
        assert_eq!(s.provider, v2::EXCLUDED_GROUP_KEY);
        assert_eq!(h(s.label), 0.);
        assert_eq!(h(s.disclosure.unwrap()), 28.);
        assert!(s.hint.is_none() && s.disabled_rows.is_empty());
        let (x, y) = center(s.disclosure.unwrap());
        assert_eq!(
            scene.hit_test(x, y),
            Some(&Target::Disclosure(v2::EXCLUDED_GROUP_KEY.into()))
        );
        let mut p = Presentation::default();
        p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
        let open = Scene::build(&v, p, 1000.);
        let row = open.row("off").unwrap();
        assert_eq!(h(row.rect), 44.);
        assert!(row.compact_reason.is_some() && row.button.is_none());
    }
    #[test]
    fn frozen_relative_order_appends_new_ids_and_recovers_group_membership() {
        let opened = view(vec![account("b"), account("a"), disabled("off")], 2);
        let mut p = Presentation {
            frozen: capture_order(&opened),
            ..Default::default()
        };
        p.expanded.insert("codex".into(), true);
        let mut a = account("a");
        a["label"] = json!("z");
        let changed = view(vec![a, account("b"), account("off"), account("00-new")], 4);
        let scene = Scene::build(&changed, p.clone(), 1000.);
        let section = &scene.sections[1];
        assert_eq!(
            section
                .rows
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "00-new", "off"]
        );
        let off = scene.row("off").unwrap();
        assert!(!off.disabled_slot);
        assert!(off.button.is_none());
        assert!(off.usage.is_some());
        p.frozen = scene.resolved_order.clone();
        let mut new = account("00-new");
        new["label"] = json!("zz");
        let changed = view(
            vec![
                account("b"),
                account("a"),
                account("off"),
                new,
                account("01-next"),
            ],
            5,
        );
        let scene = Scene::build(&changed, p, 1000.);
        assert_eq!(
            scene.sections[1]
                .rows
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "00-new", "off", "01-next"]
        );
    }
    #[test]
    fn popup_contains_all_items_and_grows_scene_within_cap() {
        let v = ready_view();
        let base = Scene::build(&v, Presentation::default(), 1000.);
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::RowMenu("a".into()),
                ..Presentation::default()
            },
            1000.,
        );
        let popup = scene.popup.as_ref().unwrap();
        assert_eq!(popup.rect.right - popup.rect.left, 264.);
        // The provider summary may already make the list tall enough.
        assert!(scene.rect.bottom >= base.rect.bottom);
        let mut compact = v.clone();
        compact.summaries.clear();
        for section in &mut compact.sections {
            for row in &mut section.rows {
                row.forecast_lines.clear();
            }
        }
        let compact_base = Scene::build(&compact, Presentation::default(), 1000.);
        let compact_menu = Scene::build(
            &compact,
            Presentation {
                overlay: Overlay::RowMenu("a".into()),
                ..Presentation::default()
            },
            1000.,
        );
        assert!(compact_menu.rect.bottom > compact_base.rect.bottom);
        assert!(inside(popup.rect, scene.rect));
        assert!(popup.rect.top >= 8.);
        assert!(popup.rect.bottom <= scene.footer.rect.top);
        for item in &popup.items {
            assert!(inside(item.rect, popup.clip));
            assert!(inside(item.label, item.rect));
            if let Some(lead) = item.lead {
                assert!(inside(lead, item.rect));
                let (x, y) = center(lead);
                assert_eq!(scene.hit_test(x, y), item.enabled.then_some(&item.target));
            }
            let (x, y) = center(item.label);
            assert_eq!(scene.hit_test(x, y), item.enabled.then_some(&item.target));
            assert_eq!(item.rect.left, popup.rect.left + 5.);
            assert_eq!(item.rect.right, popup.rect.right - 5.);
        }
        assert!(popup.info.iter().all(|line| inside(line.rect, popup.clip)));
    }
    #[test]
    fn popup_cap_scroll_clip_and_no_clickthrough() {
        let v = ready_view();
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::RowMenu("a".into()),
                ..Presentation::default()
            },
            300.,
        );
        let popup = scene.popup.as_ref().unwrap();
        assert_eq!(scene.rect.bottom, 300.);
        assert!(inside(popup.rect, scene.rect));
        assert!(popup.content_height > h(popup.rect));
        for t in &scene.targets {
            if matches!(t.target, Target::Menu { .. }) {
                assert!(inside(t.rect, popup.clip));
            }
        }
        assert_eq!(scene.hit_test(1., 1.), Some(&Target::DismissOverlay));
        assert_eq!(
            scene.hit_test(popup.rect.left + 2., popup.rect.top + 2.),
            Some(&Target::Blocked)
        );
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::RowMenu("a".into()),
                popup_offset: f32::MAX,
                ..Presentation::default()
            },
            300.,
        );
        let popup = scene.popup.as_ref().unwrap();
        let last = popup.items.last().unwrap();
        assert!(inside(last.rect, popup.clip));
        let (x, y) = center(last.rect);
        assert_eq!(scene.hit_test(x, y), Some(&last.target));
    }
    #[test]
    fn failed_enable_has_a_contained_reason_line_without_losing_the_button() {
        let mut v = view(vec![disabled("off")], 0);
        let row = v
            .sections
            .iter_mut()
            .flat_map(|section| &mut section.disabled_rows)
            .next()
            .unwrap();
        // Match windows_tray::apply_row_error: the global compact row keeps
        // the error as its one-line reason, with Enable retained in its menu.
        let error = "실패했습니다. 다시 시도하세요.";
        row.reason = Some(error.into());
        row.excluded_reason = Some(error);
        assert!(
            Scene::build(&v, Presentation::default(), 1000.)
                .row("off")
                .is_none()
        );
        let mut p = Presentation::default();
        p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
        let scene = Scene::build(&v, p.clone(), 1000.);
        let row = scene.row("off").unwrap();
        assert_eq!(h(row.rect), 44.);
        assert!(row.button.is_none() && row.reason.is_none() && row.usage.is_none());
        let reason = row.compact_reason.as_ref().unwrap();
        assert!(inside(reason.rect, row.rect));
        assert_eq!(reason.text, error);
        assert_eq!(reason.tooltip.as_deref(), Some(error));
        assert!(reason.rect.top >= row.line1.top && reason.rect.bottom <= row.line1.bottom);
        assert!(reason.rect.right < row.more.left);
        p.overlay = Overlay::RowMenu("off".into());
        let menu = Scene::build(&v, p, 1000.);
        let enable = menu
            .popup
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|item| {
                item.target
                    == Target::Menu {
                        id: Some("off".into()),
                        action: MenuAction::Enable,
                    }
            })
            .unwrap();
        assert!(enable.enabled && inside(enable.label, enable.rect));
        let (x, y) = center(enable.rect);
        assert_eq!(menu.hit_test(x, y), Some(&enable.target));
    }
    #[test]
    fn footer_quit_is_a_target_without_a_menu() {
        let v = ready_view();
        let scene = Scene::build(&v, Presentation::default(), 1000.);
        assert!(
            scene
                .targets
                .iter()
                .any(|t| t.target == Target::Footer(FooterAction::Quit) && t.enabled)
        );
        // The quit confirmation is a native window, never a flyout popup.
        for overlay in [Overlay::None, Overlay::Add] {
            let scene = Scene::build(
                &v,
                Presentation {
                    overlay,
                    ..Default::default()
                },
                1000.,
            );
            assert!(
                scene
                    .popup
                    .iter()
                    .flat_map(|p| &p.items)
                    .all(|item| { !matches!(item.target, Target::Footer(FooterAction::Quit)) })
            );
        }
    }
    #[test]
    fn footer_popups_widths_item_sizes_and_anchors() {
        let v = ready_view();
        for (overlay, width, count, height) in [(Overlay::Add, 300., 4, 32.)] {
            let scene = Scene::build(
                &v,
                Presentation {
                    overlay,
                    ..Presentation::default()
                },
                1000.,
            );
            let popup = scene.popup.as_ref().unwrap();
            assert_eq!(popup.rect.right - popup.rect.left, width);
            assert_eq!(popup.items.len(), count);
            for item in &popup.items {
                assert_eq!(h(item.rect), height);
                assert!(inside(item.rect, popup.clip));
                let (x, y) = center(item.rect);
                assert_eq!(scene.hit_test(x, y), Some(&item.target));
            }
            assert!(popup.rect.bottom <= scene.footer.buttons[0].visual.top - 4.);
            assert!(popup.rect.left >= 8.);
            assert!(popup.rect.right <= 352.);
        }
    }
    #[test]
    fn dialogs_cover_footer_and_only_buttons_activate() {
        let v = ready_view();
        for (overlay, target) in [
            (
                Overlay::DeleteConfirm("a".into()),
                Target::ConfirmDelete("a".into()),
            ),
            (
                Overlay::CreditsConfirm("a".into()),
                Target::ConfirmCredits("a".into()),
            ),
        ] {
            let scene = Scene::build(
                &v,
                Presentation {
                    overlay,
                    ..Presentation::default()
                },
                1000.,
            );
            let dialog = scene.dialog.as_ref().unwrap();
            assert_eq!(h(dialog.card), 193.);
            assert_eq!(dialog.card.left, 16.);
            assert_eq!(dialog.card.right, 344.);
            assert!(inside(dialog.card, scene.rect));
            assert_eq!(
                scene.hit_test(20., scene.footer.rect.top + 12.),
                Some(&Target::Blocked)
            );
            let (x, y) = center(dialog.buttons[0].visual);
            assert_eq!(scene.hit_test(x, y), Some(&target));
            let (x, y) = center(dialog.buttons[1].visual);
            assert_eq!(scene.hit_test(x, y), Some(&Target::CancelDialog));
            for b in &dialog.buttons {
                assert_eq!(h(b.visual), 32.);
                assert_eq!(b.visual.right - b.visual.left, 140.);
                assert!(inside(b.visual, dialog.card));
            }
        }
    }
    #[test]
    fn disconnected_and_pending_actions_absorb_hits() {
        let v = view(vec![credits()], 0);
        assert_eq!(
            find_row(&v, "a").unwrap().action.as_ref().unwrap().kind,
            v2::ActionKind::AllowCredits
        );
        let scene = Scene::build(
            &v,
            Presentation {
                core_ok: false,
                ..Presentation::default()
            },
            1000.,
        );
        let row = scene.row("a").unwrap();
        let b = row.button.as_ref().unwrap();
        let (x, y) = center(b.visual);
        assert_eq!(scene.hit_test(x, y), None);
        let settings = &scene.footer.buttons[1];
        let (x, y) = center(settings.visual);
        assert_eq!(
            scene.hit_test(x, y),
            Some(&Target::Footer(FooterAction::Settings))
        );
        let mut p = Presentation::default();
        p.pending_ids.insert("a".into());
        let scene = Scene::build(&v, p, 1000.);
        let row = scene.row("a").unwrap();
        let b = row.button.as_ref().unwrap();
        let (x, y) = center(b.visual);
        assert_eq!(scene.hit_test(x, y), None);
        assert_eq!(
            scene.hit_test(8., row.rect.top + 1.),
            Some(&Target::Row("a".into()))
        );
    }
    #[test]
    fn measured_width_is_shared_by_visual_and_hit() {
        let v = view(vec![credits()], 0);
        let action = find_row(&v, "a").unwrap().action.as_ref().unwrap();
        assert_eq!(action.kind, v2::ActionKind::AllowCredits);
        let mut p = Presentation::default();
        p.text_widths
            .insert(text_key(action.label, 12, action.accent), 101.);
        let scene = Scene::build(&v, p, 1000.);
        let b = scene.row("a").unwrap().button.as_ref().unwrap();
        assert_eq!(b.visual.right - b.visual.left, 121.);
        assert_eq!(b.hit.left, b.visual.left);
        assert_eq!(b.hit.right, b.visual.right);
    }
    #[test]
    fn stale_overlay_id_has_no_targets_and_list_has_no_extra_more_target() {
        let v = ready_view();
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::RowMenu("missing".into()),
                ..Presentation::default()
            },
            1000.,
        );
        assert!(scene.popup.is_none());
        assert!(
            scene
                .targets
                .iter()
                .all(|t| !matches!(t.target, Target::Menu { .. } | Target::DismissOverlay))
        );
        assert_eq!(
            scene
                .targets
                .iter()
                .filter(|t| t.target == Target::Row("a".into()))
                .count(),
            1
        );
    }

    #[test]
    fn capped_dialog_keeps_card_and_buttons_inside_scene() {
        let v = ready_view();
        let scene = Scene::build(
            &v,
            Presentation {
                overlay: Overlay::CreditsConfirm("a".into()),
                credits_body_lines: 12,
                ..Presentation::default()
            },
            280.,
        );
        let dialog = scene.dialog.as_ref().unwrap();
        assert!(inside(dialog.card, scene.rect));
        assert!(dialog.content_height > h(dialog.card));
        for b in &dialog.buttons {
            assert!(inside(b.visual, dialog.card));
            let (x, y) = center(b.visual);
            assert_eq!(scene.hit_test(x, y), Some(&b.target));
        }
    }
}

#[cfg(test)]
mod r26_geometry_tests {
    use super::*;
    #[test]
    fn reset_confirmation_long_identity_is_modal_cancel_available_and_sending_disabled() {
        let view = v2::project("{\"accounts\":[]}", std::time::SystemTime::UNIX_EPOCH).unwrap();
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                for cap in [240., 480., 800.] {
                    for ready in [true, false] {
                        let mut p = Presentation {
                            overlay: Overlay::ResetCredits {
                                id: "a".into(),
                                body: "long-account-identity@example.invalid ".repeat(100),
                                ready,
                            },
                            credits_body_lines: 100,
                            ..Default::default()
                        };
                        let scene = Scene::build(&view, p.clone(), cap);
                        let d = scene.dialog.as_ref().unwrap();
                        assert!(d.card.left >= scene.rect.left && d.card.right <= scene.rect.right);
                        assert!(
                            d.buttons
                                .iter()
                                .all(|button| button.visual.top >= d.button_bar.top
                                    && button.visual.bottom <= d.button_bar.bottom)
                        );
                        assert!(
                            scene
                                .targets
                                .iter()
                                .any(|h| h.target == Target::CancelDialog && h.enabled)
                        );
                        assert!(scene.targets.iter().all(|h| matches!(
                            h.target,
                            Target::Blocked | Target::ConfirmResetCredit(_) | Target::CancelDialog
                        )));
                        assert_eq!(d.buttons[0].enabled, ready);
                        p.pending_ids.insert("a".into());
                        assert!(!Scene::build(&view, p, cap).dialog.unwrap().buttons[0].enabled);
                    }
                }
            });
        }
    }
    #[test]
    fn unknown_latch_disables_use_but_keeps_read_only_refresh_and_explanation() {
        let wire = serde_json::json!({"accounts":[{"id":"a","provider":"codex","user_state":"active","health":{"kind":"ready"},"reset_credits":{"state":"fresh","observed_at":"1970-01-01T00:00:00Z","available_count":1,"grants":[{"id":"credit","expires_at":{"type":"never"},"status":"available","reset_type":"codex_rate_limits"}],"refusal":null}}]});
        let view = v2::project(&wire.to_string(), std::time::SystemTime::UNIX_EPOCH).unwrap();
        let mut p = Presentation {
            overlay: Overlay::RowMenu("a".into()),
            ..Default::default()
        };
        p.reset_blocked.insert("a".into());
        p.reset_messages
            .insert("a".into(), crate::client::reset_credits::UNKNOWN.into());
        let scene = Scene::build(&view, p.clone(), 800.);
        let popup = scene.popup.unwrap();
        let action = |kind: MenuAction| {
            popup
                .items
                .iter()
                .find(|i| {
                    i.target
                        == Target::Menu {
                            id: Some("a".into()),
                            action: kind.clone(),
                        }
                })
                .unwrap()
                .enabled
        };
        assert!(
            action(MenuAction::UseResetCredit),
            "Unknown opens read-only reconciliation, not a new commit"
        );
        assert!(!popup.items.iter().any(|i| matches!(
            i.target,
            Target::Menu {
                action: MenuAction::RefreshResetCredits,
                ..
            }
        )));
        assert!(
            popup
                .info
                .iter()
                .any(|i| i.text == crate::client::reset_credits::UNKNOWN)
        );
        p.reset_busy = true;
        let scene = Scene::build(&view, p, 800.);
        assert!(
            scene
                .popup
                .unwrap()
                .items
                .iter()
                .filter(|i| matches!(
                    i.target,
                    Target::Menu {
                        action: MenuAction::UseResetCredit | MenuAction::RefreshResetCredits,
                        ..
                    }
                ))
                .all(|i| !i.enabled)
        );
    }
    #[test]
    fn r26_reset_account_gates_preserve_pause_and_drain_with_localized_refusals() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                for (provider, state, drain, health, reason) in [
                    ("codex", "active", false, "ready", None),
                    ("codex", "active", true, "ready", None),
                    ("codex", "paused", false, "ready", None),
                    ("codex", "paused", true, "ready", None),
                    (
                        "codex",
                        "disabled",
                        false,
                        "ready",
                        Some("계정을 먼저 켜 주세요."),
                    ),
                    (
                        "codex",
                        "disabled",
                        true,
                        "ready",
                        Some("계정을 먼저 켜 주세요."),
                    ),
                    (
                        "codex",
                        "active",
                        false,
                        "needs_relogin",
                        Some("먼저 다시 로그인해 주세요."),
                    ),
                    (
                        "codex",
                        "paused",
                        true,
                        "needs_relogin",
                        Some("먼저 다시 로그인해 주세요."),
                    ),
                    (
                        "codex",
                        "unknown",
                        false,
                        "ready",
                        Some("계정 상태를 먼저 확인해 주세요."),
                    ),
                    ("claude", "active", false, "ready", None),
                ] {
                    let wire = serde_json::json!({"accounts":[{"id":"a","provider":provider,"user_state":state,"drain":drain,"health":{"kind":health},"reset_credits":{"state":"fresh","observed_at":"1970-01-01T00:00:00Z","available_count":1,"grants":[{"id":"credit","expires_at":{"type":"never"},"status":"available","reset_type":"codex_rate_limits"}],"refusal":null}}]});
                    let view =
                        v2::project(&wire.to_string(), std::time::SystemTime::UNIX_EPOCH).unwrap();
                    let row = find_row(&view, "a").unwrap();
                    assert_eq!(
                        row.reset_credits.as_ref().is_some_and(|i| i.can_use),
                        provider == "codex",
                        "Claude has no reset display; Codex grant facts survive account gating"
                    );
                    assert_eq!(
                        v2::reset_credit_account_refusal(&row.raw),
                        reason.map(crate::i18n::static_text)
                    );
                    let before = format!("{:?}", view.raw);
                    let scene = Scene::build(
                        &view,
                        Presentation {
                            overlay: Overlay::RowMenu("a".into()),
                            // Users reveal the excluded row before opening its menu.
                            expanded: [(v2::EXCLUDED_GROUP_KEY.into(), true)].into(),
                            ..Default::default()
                        },
                        800.,
                    );
                    let popup = scene.popup.unwrap();
                    assert!(!popup.items.iter().any(|i| matches!(
                        i.target,
                        Target::Menu {
                            action: MenuAction::RefreshResetCredits,
                            ..
                        }
                    )));
                    {
                        let kind = MenuAction::UseResetCredit;
                        let item = popup.items.iter().find(|i| {
                            i.target
                                == Target::Menu {
                                    id: Some("a".into()),
                                    action: kind.clone(),
                                }
                        });
                        if provider == "claude" {
                            // Claude omits the menu item when no eligible grant was offered.
                            assert!(item.is_none());
                        } else {
                            assert_eq!(item.unwrap().enabled, reason.is_none());
                        }
                    }
                    if reason.is_none() && provider == "codex" {
                        let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
                        let facts = row.raw.reset_credits.as_ref().unwrap();
                        let mut consent = crate::client::reset_credits::Consent::default();
                        let generation = consent.begin("a", false).unwrap();
                        consent.finish_read("a", generation, None);
                        assert!(consent.ready(
                            generation,
                            qb_proto::reset_credit_action::ResetCreditPreview {
                                account: "a".into(),
                                label: "synthetic".into(),
                                email: "sample@example.invalid".into(),
                                preview_token: "synthetic-preview".into(),
                                expires_at: (now + chrono::Duration::seconds(60)).to_rfc3339(),
                                grant: facts.grants[0].clone(),
                                inventory: facts.clone(),
                                effect: "eligible_codex_limits".into(),
                            },
                            now
                        ));
                        assert!(consent.confirm("a", now).unwrap().confirm);
                        assert!(consent.confirm("a", now).is_none());
                    }
                    if let Some(reason) = reason.filter(|_| provider == "codex") {
                        let localized = crate::i18n::static_text(reason);
                        if language == crate::i18n::UiLanguage::En {
                            assert_ne!(localized, reason);
                        }
                        assert!(popup.info.iter().any(
                            |i| i.text == localized && i.tooltip.as_deref() == Some(localized)
                        ));
                    }
                    if let Some(inventory) = &row.reset_credits {
                        assert!(
                            popup
                                .info
                                .iter()
                                .any(|i| i.tooltip.as_deref() == Some(inventory.tooltip.as_str()))
                        );
                    } else {
                        assert!(
                            !popup
                                .info
                                .iter()
                                .any(|i| i.text.contains("리셋권")
                                    || i.text.contains("Reset credit"))
                        );
                    }
                    assert_eq!(format!("{:?}", view.raw), before);
                }
            });
        }
    }
}

#[cfg(test)]
mod r27_reset_flow_tests {
    use super::*;
    fn view(inventory: serde_json::Value, state: &str) -> v2::View {
        let wire = serde_json::json!({"accounts":[{"id":"cx-synthetic","provider":"codex","label":"User alias","user_state":state,"health":{"kind":"ready"},"reset_credits":inventory}]});
        v2::project(&wire.to_string(), std::time::SystemTime::UNIX_EPOCH).unwrap()
    }
    #[test]
    fn direct_control_keeps_its_hit_box_and_cannot_fall_through_while_pending() {
        let id = "cx-synthetic";
        let mut previous = None;
        for state in ["active", "paused"] {
            let view = view(serde_json::Value::Null, state);
            let scene = Scene::build(&view, Presentation::default(), 900.);
            let row = scene.row(id).unwrap();
            let hit = pause_bounds(row);
            if let Some(prev) = previous {
                assert_eq!(prev, hit);
            }
            previous = Some(hit);
            assert!(
                hit.right <= row.more.left
                    && hit.right - hit.left >= 32.
                    && hit.bottom - hit.top >= 32.
            );
            let center = (hit.top + hit.bottom) / 2.;
            let target = if state == "active" {
                Target::Pause(id.into())
            } else {
                Target::Resume(id.into())
            };
            assert_eq!(scene.hit_test(305., center), Some(&target));
            assert_eq!(scene.hit_test(338., center), Some(&Target::Row(id.into())));
            let mut pending = Presentation::default();
            pending.pending_ids.insert(id.into());
            assert_eq!(
                Scene::build(&view, pending, 900.).hit_test(305., center),
                None
            );
        }
    }
    #[test]
    fn r27_menu_pause_and_resume_are_actions_without_changing_paused_state_copy() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                for state in ["active", "paused"] {
                    let view = view(serde_json::Value::Null, state);
                    let mut presentation = Presentation {
                        overlay: Overlay::RowMenu("cx-synthetic".into()),
                        ..Default::default()
                    };
                    presentation
                        .expanded
                        .insert(v2::EXCLUDED_GROUP_KEY.into(), true);
                    let scene = Scene::build(&view, presentation, 800.);
                    let menu = scene.popup.unwrap();
                    let actions: Vec<_> = menu
                        .items
                        .iter()
                        .filter(|item| {
                            matches!(
                                item.target,
                                Target::Menu {
                                    action: MenuAction::Pause | MenuAction::Resume,
                                    ..
                                }
                            )
                        })
                        .collect();
                    assert_eq!(actions.len(), 1);
                    assert!(actions[0].enabled && actions[0].checked.is_none());
                    assert_eq!(
                        actions[0].text,
                        match (language, state) {
                            (crate::i18n::UiLanguage::En, "active") => "Pause",
                            (crate::i18n::UiLanguage::En, _) => "Resume",
                            (_, "active") => "일시정지",
                            _ => "다시 시작",
                        }
                    );
                    assert_eq!(
                        crate::i18n::static_text("일시정지"),
                        if language == crate::i18n::UiLanguage::En {
                            "Paused"
                        } else {
                            "일시정지"
                        }
                    );
                }
            });
        }
    }
    #[test]
    fn r27_menu_single_entry_works_with_unknown_count_only_and_stale_details() {
        for (inventory, enabled) in [
            (serde_json::Value::Null, true),
            (
                serde_json::json!({"state":"fresh","available_count":2,"grants":[]}),
                true,
            ),
            (
                serde_json::json!({"state":"stale","available_count":2,"grants":[]}),
                true,
            ),
            (
                serde_json::json!({"state":"fresh","available_count":0,"grants":[]}),
                false,
            ),
        ] {
            for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
                crate::i18n::with_language(language, || {
                    let v = view(inventory.clone(), "active");
                    let scene = Scene::build(
                        &v,
                        Presentation {
                            overlay: Overlay::RowMenu("cx-synthetic".into()),
                            ..Default::default()
                        },
                        800.,
                    );
                    let popup = scene.popup.unwrap();
                    let entries: Vec<_> = popup
                        .items
                        .iter()
                        .filter(|i| {
                            matches!(
                                i.target,
                                Target::Menu {
                                    action: MenuAction::UseResetCredit
                                        | MenuAction::RefreshResetCredits,
                                    ..
                                }
                            )
                        })
                        .collect();
                    assert_eq!(entries.len(), 1);
                    assert_eq!(entries[0].enabled, enabled);
                    if !enabled {
                        assert!(popup.info.iter().any(|i| i.tooltip.is_some()));
                    }
                });
            }
        }
    }
    #[test]
    fn r27_results_have_close_and_optional_read_only_check_never_disabled_use() {
        let v = view(serde_json::Value::Null, "active");
        for retry in [false, true] {
            let scene = Scene::build(
                &v,
                Presentation {
                    overlay: Overlay::ResetCreditStatus {
                        id: "cx-synthetic".into(),
                        body: "Result".into(),
                        retry,
                    },
                    ..Default::default()
                },
                800.,
            );
            let d = scene.dialog.unwrap();
            assert!(d.reset_title);
            assert_eq!(d.buttons.len(), if retry { 2 } else { 1 });
            assert!(
                d.buttons
                    .iter()
                    .all(|b| !matches!(b.target, Target::ConfirmResetCredit(_)))
            );
            assert!(
                d.buttons
                    .iter()
                    .any(|b| b.target == Target::CancelDialog && b.enabled)
            );
        }
    }
}
