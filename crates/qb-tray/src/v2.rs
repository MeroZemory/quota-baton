//! Pure tray-v2 projection. No IO, placement policy, geometry, or persistent UI state.
//! `project` sorts for a fresh open; the caller owns order freeze and disclosure memory.
//! Unknown JSON fields are retained in raw structs, never interpolated into UI text.
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, time::SystemTime};

mod provider_forecast;
pub mod reserve_status;
pub mod shared_pace;

/// Reserved display group; never a provider or an account identifier.
pub const EXCLUDED_GROUP_KEY: &str = "__excluded";

/// Explicit native facts only. Missing plan/usage and temporary cooling are not exclusions.
pub fn exclusion_reason(account: &Account) -> Option<&'static str> {
    use qb_proto::admin_account::{PlacementExclusion, placement_exclusion};
    let reason = match placement_exclusion(
        &account.provider,
        &account.user_state,
        account.plan.as_deref(),
        &account.health.kind,
    )? {
        PlacementExclusion::Disabled => "사용 안 함",
        PlacementExclusion::Paused => "일시 중지",
        PlacementExclusion::ClaudeFree => "Free 요금제 · Claude Code 사용 불가",
        PlacementExclusion::NeedsRelogin => "다시 로그인 필요",
    };
    Some(crate::i18n::static_text(reason))
}

/// Single-line copy; the plan and accessible name retain the full Free explanation.
pub fn compact_reason(row: &AccountRow) -> &str {
    if let Some(message) = &row.action_notice {
        return message;
    }
    if row.raw.health.kind == "needs_relogin" {
        match row.raw.user_state.as_str() {
            "disabled" => return crate::i18n::static_text("사용 안 함 · 다시 로그인 필요"),
            "paused" => return crate::i18n::static_text("일시 중지 · 다시 로그인 필요"),
            _ => {}
        }
    }
    let reason = row.excluded_reason.unwrap_or_default();
    if reason == crate::i18n::static_text("Free 요금제 · Claude Code 사용 불가") {
        crate::i18n::static_text("Claude Code 사용 불가")
    } else {
        reason
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: String,
    pub accounts: Vec<Account>,
    #[serde(deserialize_with = "nullable_pools")]
    pub pools: BTreeMap<String, Pool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Pool {
    pub eligible: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
fn nullable_pools<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Pool>, D::Error> {
    let pools = Option::<BTreeMap<String, Option<Pool>>>::deserialize(deserializer)?;
    Ok(pools
        .unwrap_or_default()
        .into_iter()
        .map(|(provider, pool)| (provider, pool.unwrap_or_default()))
        .collect())
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub provider: String,
    pub label: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub subscription: Option<qb_proto::AdminSubscription>,
    pub user_state: String,
    pub health: Health,
    pub windows: Vec<Window>,
    pub credits: Option<Credits>,
    pub reset_credits: Option<qb_proto::reset_credits::ResetCreditInventory>,
    /// Authoritative actual paid-serving signal, including explicit false.
    pub credits_in_use: Option<bool>,
    pub usage_forecast: Option<qb_core::usage_forecast::AccountUsageForecast>,
    pub placement_capacity_tokens: Option<u64>,
    pub pool_eligible: Option<bool>,
    pub eligible_for_new_session: Option<bool>,
    pub quota_cooling: Option<QuotaCooling>,
    pub quota_credit_releasable: bool,
    pub credit_protected: bool,
    pub recent_credits_per_hour: Option<f64>,
    pub observed_at: Option<String>,
    pub source: Source,
    pub pacing: Pacing,
    pub active_sessions: u64,
    pub bound_sessions: u64,
    pub allow_credits: bool,
    /// Read-only core status, independent of health and credential ownership.
    #[serde(default)]
    pub outside_used: bool,
    pub drain: bool,
    /// C7.5 reserves (D41): percent of each window kept back, and whether
    /// the core refuses new requests on this account because of them.
    pub reserve_5h: u8,
    pub reserve_7d: u8,
    pub reserve_blocked: bool,
    pub reserve_status: Option<qb_proto::AdminReserveStatus>,
    pub probe_pending: bool,
    pub refresh_attention: bool,
    pub token_expires_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Account {
    pub(crate) fn pace_uses_reserve(&self) -> bool {
        self.provider == "codex"
            && self
                .reserve_status
                .as_ref()
                .is_some_and(|s| s.pace_uses_reserve && s.pace_reserve_until.is_some())
    }

    /// 코어가 확인한 해당 계정의 예약분 사용 시한이다. 공통 일정이나 실제 초기화와 다르다.
    pub(crate) fn pace_reserve_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.pace_uses_reserve() {
            return None;
        }
        DateTime::from_timestamp(self.reserve_status.as_ref()?.pace_reserve_until?, 0)
            .filter(|at| *at > now)
    }

    fn effective_floor(&self, saved: u8) -> u8 {
        if saved < 100 && self.pace_uses_reserve() {
            0
        } else {
            saved
        }
    }

    pub fn alerts_enabled(&self) -> bool {
        crate::tray_icon::signals::account_alerts_allowed(
            &self.provider,
            &self.user_state,
            self.plan.as_deref(),
            &self.health.kind,
        )
    }
}

/// Explicit reset actions preserve pause/drain placement controls; grants supply plan eligibility.
pub fn reset_credit_account_refusal(account: &Account) -> Option<&'static str> {
    let reason = if !matches!(account.provider.as_str(), "codex" | "claude") {
        "리셋권 · 지원 안 함"
    } else if account.health.kind == "needs_relogin" {
        "먼저 다시 로그인해 주세요."
    } else if account.user_state == "disabled" {
        "계정을 먼저 켜 주세요."
    } else if !matches!(account.user_state.as_str(), "active" | "paused") {
        "계정 상태를 먼저 확인해 주세요."
    } else if account.provider == "claude"
        && (account.plan.as_deref() == Some("free")
            || account.health.kind == "plan_without_claude_code")
    {
        "Claude Code 사용 자격이 필요합니다."
    } else {
        return None;
    };
    Some(crate::i18n::static_text(reason))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Health {
    pub kind: String,
    pub reason: Option<String>,
    pub scope: Option<String>,
    pub until: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Window {
    pub name: String,
    pub scope: Option<String>,
    pub used_pct: Option<f64>,
    pub reset_at: Option<String>,
    pub observed_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Credits {
    pub has_credits: Option<bool>,
    pub unlimited: Option<bool>,
    pub balance: Option<serde_json::Number>,
    /// Kept for raw compatibility; actual spending uses Account.credits_in_use only.
    pub serving: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct QuotaCooling {
    pub window: String,
    pub reset_at: Option<String>,
    pub started_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Pacing {
    pub backoff_until: Option<String>,
    pub waiting: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
/// Accept the current tagged core object and incumbent legacy string.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Source {
    Object(SourceObject),
    Legacy(String),
    Other(Value),
}
impl Default for Source {
    fn default() -> Self {
        Self::Other(Value::Null)
    }
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SourceObject {
    pub kind: String,
    pub mode: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Source {
    fn refresh_owner(&self) -> qb_core::accounts::refresh_owner::RefreshOwner {
        use qb_core::accounts::refresh_owner::{RefreshOwner, RefreshSource};
        match self {
            Self::Object(source)
                if matches!(source.kind.as_str(), "oauth" | "takeover" | "cpa") =>
            {
                RefreshSource::from_parts(&source.kind, source.mode.as_deref()).refresh_owner()
            }
            Self::Object(_) => RefreshOwner::Unknown,
            Self::Legacy(source) => RefreshSource::from_parts(source, None).refresh_owner(),
            Self::Other(_) => RefreshOwner::Unknown,
        }
    }
    pub fn linked(&self) -> bool {
        self.refresh_owner() == qb_core::accounts::refresh_owner::RefreshOwner::Cpa
    }
    pub fn owned_or_adopted(&self) -> bool {
        self.refresh_owner() == qb_core::accounts::refresh_owner::RefreshOwner::QuotaBaton
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Use,
    Warn,
    Bad,
    Off,
    Ok,
    Secondary,
    Limit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    InUse,
    NeedsAction,
    Ready,
    Waiting,
    Paused,
    Disabled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayState {
    Relogin,
    LinkStale,
    StoreError,
    Payment,
    Permission,
    PlanWithoutClaudeCode,
    Credits,
    Paused,
    Quota,
    Auth,
    InUse,
    Drain,
    Ready,
    Disabled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    NoAccounts,
    Off,
    Available,
    Credits,
    Unavailable,
    Unknown,
}
impl Verdict {
    pub fn text(self) -> &'static str {
        match self {
            Self::NoAccounts => crate::i18n::static_text("계정 없음"),
            Self::Off => crate::i18n::static_text("꺼짐"),
            Self::Available => crate::i18n::static_text("사용 가능"),
            Self::Credits => crate::i18n::static_text("크레딧으로 사용 중"),
            Self::Unavailable => crate::i18n::static_text("사용 불가"),
            Self::Unknown => crate::i18n::static_text("상태 확인 전"),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServingMode {
    Subscription,
    CreditsOnly,
    Unclassified,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    Normal,
    Attention,
}
#[derive(Debug, Clone)]
pub struct View {
    pub raw: State,
    /// Empty when there are no accounts. Otherwise always Claude, Codex.
    pub summaries: Vec<Summary>,
    pub sections: Vec<Section>,
    pub empty: bool,
    pub note: Option<String>,
    pub tray_tooltip: String,
    pub badge: Badge,
}
#[derive(Debug, Clone)]
pub struct Summary {
    pub provider: String,
    pub provider_label: String,
    pub verdict: Verdict,
    pub serving_mode: ServingMode,
    pub tone: Tone,
    pub detail: String,
    /// D28 measured-account summary; never pooled runway or placement advice.
    pub forecast_line: String,
    pub flyout_forecast: String,
    /// The coverage and recovery detail behind the provider tooltip.
    pub outlook: Option<qb_core::provider_forecast::ProviderSummary>,
    pub todo: usize,
    pub eligible: Option<u64>,
    pub earliest_until: Option<DateTime<Utc>>,
    pub tooltip: String,
    pub accessible_name: String,
}
#[derive(Debug, Clone)]
pub struct Section {
    pub provider: String,
    pub label: String,
    pub rows: Vec<AccountRow>,
    pub disabled_rows: Vec<AccountRow>,
    pub auto_expand_recommended: bool,
    pub disclosure: Option<String>,
    pub expansion_hint: Option<String>,
    pub empty_message: Option<String>,
}
#[path = "v2/paid.rs"]
mod paid;
pub use paid::PaidRow;

#[derive(Debug, Clone)]
pub struct AccountRow {
    pub paid: Option<PaidRow>,
    pub(crate) projected_at: DateTime<Utc>,
    /// Compact bottom-group copy; raw facts and menu capabilities are retained.
    pub excluded_reason: Option<&'static str>,
    pub action_notice: Option<String>,
    pub raw: Account,
    /// `name_parts.full()`.
    pub name: String,
    pub name_parts: AccountName,
    pub plan: Option<String>,
    pub subscription_lines: Vec<String>,
    pub outside_note: Option<String>,
    /// 한도나 결제 등 우선 표시가 상태 칸을 차지할 때만 별도로 표시한다.
    pub intake_note: Option<String>,
    pub plan_tooltip: Option<String>,
    pub name_tooltip: Option<String>,
    pub state: DisplayState,
    pub group: Group,
    pub chip: Option<Chip>,
    /// None for disabled/relogin; Some with no binding means unknown usage.
    pub usage: Option<Usage>,
    pub windows: Vec<WindowMetric>,
    pub credits: Option<CreditsLine>,
    pub reset_credits: Option<crate::client::reset_credits::InventoryLine>,
    /// Exactly one compact shared core summary; detail is hover-only.
    pub forecast_lines: Vec<String>,
    pub forecast_tooltip: String,
    pub forecast_warning: bool,
    pub reason: Option<String>,
    /// The only inline action; menu controls are not row buttons.
    pub action: Option<RowAction>,
    pub menu: MenuInfo,
    pub chip_tooltip: Option<String>,
    pub accessible_name: String,
}
#[derive(Debug, Clone)]
pub struct Chip {
    pub text: String,
    pub tone: Tone,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarTone {
    Ok,
    Low,
    Critical,
    Paused,
    Limit,
}
#[derive(Debug, Clone)]
pub struct WindowMetric {
    pub goal: Option<crate::weekly_goal::Pace>,
    pub raw: Window,
    pub label: String,
    pub ambiguous_duration: bool,
    pub account_scoped: bool,
    pub used: Option<u8>,
    pub remaining: Option<u8>,
    pub reset: Option<DateTime<Utc>>,
    pub reset_text: Option<String>,
    pub model_limited: bool,
}
#[derive(Debug, Clone)]
pub struct Usage {
    pub binding: Option<WindowMetric>,
    pub lines: Vec<UsageLine>,
    pub text: String,
    pub tooltip: String,
}
#[derive(Debug, Clone)]
pub struct UsageLine {
    pub window: WindowMetric,
    pub bar_tone: BarTone,
    /// Remaining percent kept back by an enabled reserve on this window.
    pub reserve_floor: Option<u8>,
}
#[derive(Debug, Clone)]
pub struct CreditsLine {
    pub text: String,
    pub amount: String,
    pub exact_amount: String,
    pub tone: Tone,
    pub actually_serving: bool,
    pub tooltip: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Relogin,
    OpenLogs,
    Enable,
    AllowCredits,
    DisableCredits,
}
#[derive(Debug, Clone)]
pub struct RowAction {
    pub kind: ActionKind,
    pub label: &'static str,
    pub accent: bool,
    pub confirmation: Option<Confirmation>,
}
#[derive(Debug, Clone)]
pub struct Confirmation {
    pub title: &'static str,
    pub body: String,
    pub confirm: &'static str,
    pub cancel: &'static str,
}
#[derive(Debug, Clone)]
pub struct MenuInfo {
    pub full_name: String,
    pub identity_line: String,
    pub refresh_warning: Option<String>,
    pub window_lines: Vec<String>,
    pub model_cooling_line: Option<String>,
    pub credits_line: Option<String>,
    pub sessions_line: String,
    pub sessions_tooltip: Option<String>,
    pub show_refresh_usage: bool,
    pub show_relogin: bool,
    pub show_refresh_token: bool,
    pub show_release_hold: bool,
    /// Always use this guard for a menu off->on transition too.
    pub credits_enable_confirmation: Option<Confirmation>,
}

pub fn project(json: &str, now: SystemTime) -> serde_json::Result<View> {
    project_with_paid(json, now, &[])
}

pub fn project_with_paid(
    json: &str,
    now: SystemTime,
    keys: &[qb_core::paid::PaidKeyView],
) -> serde_json::Result<View> {
    project_with_connection(json, now, keys, true)
}

pub fn project_with_connection(
    json: &str,
    now: SystemTime,
    keys: &[qb_core::paid::PaidKeyView],
    online: bool,
) -> serde_json::Result<View> {
    let mut raw: State = serde_json::from_str(json)?;
    let now = DateTime::<Utc>::from(now);
    for a in &mut raw.accounts {
        if !online {
            a.reserve_status = None;
        } else if a.pace_reserve_until(now).is_none()
            && let Some(status) = &mut a.reserve_status
        {
            // 새 관측이 없어도 만료된 허용을 막대나 계정 안내에 남기지 않는다.
            status.pace_uses_reserve = false;
            status.pace_reserve_until = None;
        }
    }
    let mut sections = Vec::new();
    let mut summaries = Vec::new();
    let mut excluded_rows = Vec::new();
    for provider in ["claude", "codex"] {
        let accounts: Vec<_> = raw
            .accounts
            .iter()
            .filter(|a| a.provider == provider)
            .collect();
        let display_names = account_names(&accounts);
        let mut rows: Vec<_> = accounts
            .iter()
            .map(|a| project_row(a, display_names[&a.id].clone(), now))
            .collect();
        let summary = summarize(
            provider,
            &rows,
            raw.pools.get(provider).and_then(|p| p.eligible),
            now,
        );
        let expand = matches!(summary.verdict, Verdict::Unavailable | Verdict::Off);
        let serving_name = rows
            .iter()
            .filter(|r| serving_activity(r))
            .max_by_key(|r| r.raw.active_sessions)
            .map(|r| r.name.clone());
        for row in &mut rows {
            finish_row(row, &summary, serving_name.as_deref(), now);
        }
        rows.sort_by(|a, b| {
            a.group
                .cmp(&b.group)
                .then_with(|| {
                    if a.group == Group::Waiting {
                        a.raw
                            .health
                            .until
                            .as_deref()
                            .and_then(timestamp)
                            .map_or((true, None), |t| (false, Some(t)))
                            .cmp(
                                &b.raw
                                    .health
                                    .until
                                    .as_deref()
                                    .and_then(timestamp)
                                    .map_or((true, None), |t| (false, Some(t))),
                            )
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.raw.id.cmp(&b.raw.id))
        });
        // Summaries and actions above see every native account before display partitioning.
        // Paid fallback is visible alongside subscriptions but never inflates
        // the OAuth quota, eligibility or active-session counts.
        if provider == "claude" {
            rows.extend(keys.iter().map(|key| paid::row(key, keys, now)));
        }
        let (excluded, rows): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row.excluded_reason.is_some());
        excluded_rows.extend(excluded.into_iter().map(compact_row));
        let disabled_rows = Vec::new();
        let disabled_count = 0;
        sections.push(Section {
            provider: provider.into(),
            label: provider_label(provider).into(),
            empty_message: (accounts.is_empty() && rows.is_empty()).then(|| {
                crate::i18n::format(
                    "{0} 계정이 없습니다",
                    &[(provider_label(provider)).to_string()],
                )
            }),
            rows,
            disabled_rows,
            auto_expand_recommended: expand && disabled_count > 0,
            disclosure: (disabled_count > 0)
                .then(|| crate::i18n::format("꺼진 계정 {0}개", &[disabled_count.to_string()])),
            expansion_hint: (expand && disabled_count > 0).then(|| {
                crate::i18n::static_text("켜면 사용량을 확인한 뒤 바로 이어서 처리합니다.").into()
            }),
        });
        summaries.push(summary);
    }
    if !excluded_rows.is_empty() {
        excluded_rows.sort_by(|a, b| {
            a.raw
                .provider
                .cmp(&b.raw.provider)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.raw.id.cmp(&b.raw.id))
        });
        let label = crate::i18n::format("배정 안 함 ({0})", &[excluded_rows.len().to_string()]);
        sections.push(Section {
            provider: EXCLUDED_GROUP_KEY.into(),
            label: label.clone(),
            rows: Vec::new(),
            disabled_rows: excluded_rows,
            auto_expand_recommended: false,
            disclosure: Some(label),
            expansion_hint: None,
            empty_message: None,
        });
    }
    let empty = raw.accounts.is_empty() && keys.is_empty();
    let blocked = summaries.iter().any(|s| {
        s.verdict == Verdict::Unavailable
            && raw
                .accounts
                .iter()
                .any(|a| a.provider == s.provider && a.alerts_enabled())
    });
    let badge = if blocked || summaries.iter().any(|s| s.todo > 0) {
        Badge::Attention
    } else {
        Badge::Normal
    };
    let tooltip = format!(
        "quota-baton{}",
        summaries
            .iter()
            .map(|s| {
                let reset = if s.verdict == Verdict::Unavailable {
                    s.earliest_until
                        .map(|t| format!("({})", local_time(t, now, false)))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let plan_note = raw
                    .accounts
                    .iter()
                    .any(|a| {
                        a.provider == s.provider
                            && crate::tray_icon::signals::account_alerts_enabled(&a.user_state)
                            && a.health.kind == "plan_without_claude_code"
                    })
                    .then(|| crate::i18n::static_text("Free 요금제 · Claude Code 사용 불가"));
                format!(
                    " · {} {}{reset}{}",
                    s.provider_label,
                    s.verdict.text(),
                    plan_note
                        .map(|note| format!(" · {note}"))
                        .unwrap_or_default()
                )
            })
            .collect::<String>()
    );
    Ok(View {
        raw,
        summaries: if empty { vec![] } else { summaries },
        sections: if empty { vec![] } else { sections },
        empty,
        note: (blocked && !keys.iter().any(|k| k.enabled && !k.quarantined)).then(|| {
            crate::i18n::static_text("사용 불가인 동안 새 요청은 오류로 끝납니다.").into()
        }),
        tray_tooltip: truncate_utf16(&tooltip, 127),
        badge,
    })
}

pub fn provider_label(provider: &str) -> &str {
    match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        _ => provider,
    }
}
/// Display multipliers compare Pro weekly usage; legacy wire keys remain unchanged.
/// A label does not establish actual windows, eligibility, or routing capacity.
pub fn plan_label(provider: &str, plan: Option<&str>) -> Option<&'static str> {
    match (provider, plan?) {
        ("claude", "pro") | ("codex", "prolite") => Some("Pro"),
        ("codex", "pro") => Some("Pro (More)"),
        ("codex", "promax") => Some("Pro (Max)"),
        ("claude", "max") => Some("Max"),
        ("claude", "max_5x") => Some("Max (5×)"),
        ("claude", "max_20x") => Some("Ultra (10×)"),
        ("claude" | "codex", "free") => Some("Free"),
        ("codex", "plus") => Some("Plus"),
        ("codex", "team") => Some("Team"),
        ("codex", "business") => Some("Business"),
        ("codex", "enterprise") => Some("Enterprise"),
        _ => None,
    }
}
fn nonempty(s: Option<&str>) -> Option<&str> {
    s.filter(|s| !s.trim().is_empty())
}
fn base_account_name(a: &Account, accounts: &[&Account]) -> String {
    if let Some(label) = nonempty(a.label.as_deref()).filter(|label| {
        // Older imports stored these exact generated defaults as labels.
        // Any other value, including a real organisation name, is user-visible.
        !a.email
            .as_deref()
            .is_some_and(|email| *label == email || *label == format!("{email}'s Organization"))
    }) {
        return clean(label);
    }
    let Some(email) = nonempty(a.email.as_deref()) else {
        return crate::i18n::static_text("이름 없는 계정").into();
    };
    let local = email.split('@').next().unwrap_or(email);
    let collisions = accounts
        .iter()
        .filter(|b| {
            // Case does not tell two names apart, neither here nor when shortened.
            nonempty(b.email.as_deref())
                .and_then(|s| s.split('@').next())
                .is_some_and(|other| other.to_lowercase() == local.to_lowercase())
        })
        .count();
    clean(if collisions > 1 { email } else { local })
}
/// The single account name rule of the tray, the app window and its lists.
/// `tag` is the part that tells look-alike accounts apart: a surface may shorten
/// `main` (never below [`NAME_PREFIX`] characters) but always shows the whole tag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountName {
    pub main: String,
    pub tag: Option<String>,
}
impl AccountName {
    /// One line with the tag first, so an ellipsis at the end cannot hide it.
    pub fn full(&self) -> String {
        match &self.tag {
            Some(tag) => format!("{tag} · {}", self.main),
            None => self.main.clone(),
        }
    }
}
/// Names sharing this many leading characters can look equal once shortened.
pub const NAME_PREFIX: usize = 6;

/// What a reader can tell apart: case, outer spaces and invisible characters do
/// not make two names different.
fn confusable(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .collect::<String>()
        .trim_start()
        .to_lowercase()
        .chars()
        .take(NAME_PREFIX)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// `accounts` are all accounts of one provider, whatever their state.
pub fn account_names(accounts: &[&Account]) -> BTreeMap<String, AccountName> {
    // Only IDs accepted by the account store are suitable for display; imported
    // arbitrary IDs receive an opaque ordinal within their look-alike group.
    distinct_names(accounts.iter().map(|account| {
        let id = account.id.as_str();
        let public_id = id.len() == 9
            && ((account.provider == "claude" && id.starts_with("cl-"))
                || (account.provider == "codex" && id.starts_with("cx-")))
            && id.as_bytes()[3..]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b));
        (id, base_account_name(account, accounts), public_id)
    }))
}

/// API keys follow the same rule; their IDs are always made by this app.
pub fn key_names(keys: &[qb_core::paid::PaidKeyView]) -> BTreeMap<String, AccountName> {
    distinct_names(keys.iter().map(|k| (k.id.as_str(), clean(&k.label), true)))
}

fn distinct_names<'a>(
    entries: impl Iterator<Item = (&'a str, String, bool)>,
) -> BTreeMap<String, AccountName> {
    let mut groups: BTreeMap<String, Vec<(&str, String, bool)>> = BTreeMap::new();
    for entry in entries {
        groups.entry(confusable(&entry.1)).or_default().push(entry);
    }
    let mut result = BTreeMap::new();
    for mut group in groups.into_values() {
        group.sort_by(|a, b| a.0.cmp(b.0));
        let duplicate = group.len() > 1;
        let mut opaque = 0usize;
        for (id, main, public_id) in group {
            let tag = duplicate.then(|| {
                if public_id {
                    id.to_owned()
                } else {
                    opaque += 1;
                    format!("#{opaque}")
                }
            });
            result.insert(id.to_owned(), AccountName { main, tag });
        }
    }
    result
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}
pub(crate) fn account_cooling(a: &Account) -> bool {
    a.health.kind == "cooling" && a.health.scope.as_deref() == Some("account")
}
pub(crate) fn quota(a: &Account) -> bool {
    account_cooling(a) && a.health.reason.as_deref() == Some("quota")
}
pub(crate) fn has_available_credits(a: &Account) -> bool {
    a.credits.as_ref().is_some_and(|c| {
        qb_core::credits::available(
            c.has_credits,
            c.unlimited,
            c.balance.as_ref().and_then(|n| n.as_f64()),
        )
    })
}
pub(crate) fn credit_protected(a: &Account) -> bool {
    quota(a)
        && a.provider == "codex"
        && !a.allow_credits
        && (a.credit_protected || actual_credits(a) || has_available_credits(a))
}
pub fn credits_eligible_for_resume(a: &Account) -> bool {
    a.provider == "codex"
        && a.user_state == "active"
        && !a.allow_credits
        && !a.drain
        && !a.probe_pending
        && !a.refresh_attention
        && a.extra.get("takeover_pending") != Some(&Value::Bool(true))
        && quota(a)
        && a.quota_credit_releasable
        && has_available_credits(a)
}

pub(crate) fn actual_credits(a: &Account) -> bool {
    a.provider == "codex" && a.credits_in_use == Some(true)
}
fn display_state(a: &Account) -> DisplayState {
    if a.user_state == "disabled" {
        return DisplayState::Disabled;
    }
    if a.user_state == "paused" {
        return DisplayState::Paused;
    }
    if a.health.kind == "needs_relogin" {
        return DisplayState::Relogin;
    }
    if a.health.kind == "plan_without_claude_code" {
        return DisplayState::PlanWithoutClaudeCode;
    }
    if account_cooling(a) {
        match a.health.reason.as_deref() {
            Some("link_stale") => return DisplayState::LinkStale,
            Some("store_error") => return DisplayState::StoreError,
            Some("payment") => return DisplayState::Payment,
            Some("permission") => return DisplayState::Permission,
            _ => {}
        }
    }
    if actual_credits(a) {
        DisplayState::Credits
    } else if quota(a) {
        DisplayState::Quota
    } else if account_cooling(a) && a.health.reason.as_deref() == Some("auth") {
        DisplayState::Auth
    } else if a.active_sessions > 0 {
        DisplayState::InUse
    } else if a.drain {
        DisplayState::Drain
    } else {
        DisplayState::Ready
    }
}
fn state_style(s: DisplayState) -> (Group, Option<Chip>) {
    use DisplayState::*;
    let (group, text, tone) = match s {
        PlanWithoutClaudeCode => (
            Group::NeedsAction,
            crate::i18n::static_text("Free 요금제 · Claude Code 사용 불가"),
            Tone::Bad,
        ),
        Relogin => (
            Group::NeedsAction,
            crate::i18n::static_text("다시 로그인 필요"),
            Tone::Bad,
        ),
        LinkStale => (
            Group::NeedsAction,
            crate::i18n::static_text("CPA 갱신 멈춤"),
            Tone::Bad,
        ),
        StoreError => (
            Group::NeedsAction,
            crate::i18n::static_text("저장 오류"),
            Tone::Bad,
        ),
        Payment => (
            Group::NeedsAction,
            crate::i18n::static_text("결제 거절"),
            Tone::Bad,
        ),
        Permission => (
            Group::NeedsAction,
            crate::i18n::static_text("접근 거부"),
            Tone::Bad,
        ),
        Credits => (
            Group::InUse,
            crate::i18n::static_text("크레딧 사용 중"),
            Tone::Warn,
        ),
        Paused => (
            Group::Paused,
            crate::i18n::static_text("일시정지"),
            Tone::Off,
        ),
        Quota => (
            Group::Waiting,
            crate::i18n::static_text("계정 한도 도달"),
            Tone::Limit,
        ),
        Auth => (
            Group::Waiting,
            crate::i18n::static_text("인증 확인 대기"),
            Tone::Off,
        ),
        InUse => (Group::InUse, crate::i18n::static_text("사용 중"), Tone::Use),
        Drain => (
            Group::Ready,
            crate::i18n::static_text("새 대화 안 받음"),
            Tone::Off,
        ),
        Ready => return (Group::Ready, None),
        Disabled => return (Group::Disabled, None),
    };
    (
        group,
        Some(Chip {
            text: text.into(),
            tone,
        }),
    )
}

/// Unknown names are not assumed account-wide. Explicit model scope always excludes.
pub fn account_window(w: &Window) -> bool {
    if w.scope.as_deref().is_some_and(|s| s != "account") {
        return false;
    }
    if w.name.starts_with("7d_") || w.name.starts_with("seven_day_") {
        return false;
    }
    w.scope.as_deref() == Some("account")
        || matches!(w.name.as_str(), "5h" | "7d" | "primary" | "secondary")
        || w.name
            .strip_suffix('m')
            .is_some_and(|n| n.parse::<u64>().is_ok_and(|n| n > 0))
}
pub fn window_label(name: &str) -> String {
    match name {
        "5h" | "primary" => crate::i18n::static_text("5시간").into(),
        "7d" | "secondary" => crate::i18n::static_text("주간").into(),
        "7d_oi" => crate::i18n::static_text("모델 주간").into(),
        "7d_sonnet" => crate::i18n::static_text("Sonnet 주간").into(),
        "seven_day_opus" => crate::i18n::static_text("Opus 주간").into(),
        "seven_day_sonnet" => crate::i18n::static_text("Sonnet 주간").into(),
        _ => {
            if let Some(n) = name.strip_suffix('m').and_then(|n| n.parse::<u64>().ok()) {
                if n > 0 && n % 1440 == 0 {
                    crate::i18n::format("{0}일", &[(n / 1440).to_string()])
                } else {
                    crate::i18n::format("{0}분", &[n.to_string()])
                }
            } else {
                clean(name)
            }
        }
    }
}

pub(crate) fn quota_model_name(scope: Option<&str>) -> Option<String> {
    let model = scope?.strip_prefix("model:")?.trim();
    if model.is_empty() {
        return None;
    }
    for (family, label) in [
        ("fable", "Fable"),
        ("opus", "Opus"),
        ("sonnet", "Sonnet"),
        ("haiku", "Haiku"),
    ] {
        if model == family || model.starts_with(&format!("claude-{family}-")) {
            return Some(label.into());
        }
    }
    Some(clean(model))
}

fn model_window(name: &str) -> bool {
    matches!(
        name,
        "7d_oi" | "7d_sonnet" | "seven_day_opus" | "seven_day_sonnet"
    )
}

fn cached_model_limit(a: &Account, now: DateTime<Utc>) -> bool {
    a.provider == "claude"
        && a.windows.iter().any(|w| {
            model_window(&w.name)
                && (w.extra.get("status").and_then(Value::as_str) == Some("rejected")
                    || w.used_pct
                        .is_some_and(|used| used.is_finite() && used >= 100.))
                && w.reset_at
                    .as_deref()
                    .and_then(timestamp)
                    .is_some_and(|reset| reset > now)
        })
}

pub(crate) fn ambiguous_slot_label(
    provider: &str,
    name: &str,
    has: impl FnOnce(&str) -> bool,
) -> Option<String> {
    if provider != "codex" {
        return None;
    }
    let (explicit, slot) = match name {
        "primary" => ("5h", 1),
        "secondary" => ("7d", 2),
        _ => return None,
    };
    has(explicit).then(|| {
        if crate::i18n::language() == crate::i18n::UiLanguage::En {
            format!("Unknown {slot}")
        } else {
            format!("기간 미상 {slot}")
        }
    })
}

fn metric(w: &Window, a: &Account, now: DateTime<Utc>) -> WindowMetric {
    let used = w
        .used_pct
        .filter(|n| n.is_finite())
        .map(|n| n.round().clamp(0., 100.) as u8);
    let reset = if quota(a) {
        a.quota_cooling
            .as_ref()
            .filter(|q| q.window == w.name)
            .and_then(|q| q.reset_at.as_deref())
            .and_then(timestamp)
            .or_else(|| w.reset_at.as_deref().and_then(timestamp))
    } else {
        w.reset_at.as_deref().and_then(timestamp)
    };
    let scoped = account_window(w);
    let scope = a.health.scope.as_deref().unwrap_or("");
    // Partial headers without a duration can coexist with a duration from
    // another report. Keep both readings, but don't present both as verified
    // weekly (or five-hour) windows or infer a pace for the unnamed duration.
    let slot_label = ambiguous_slot_label(&a.provider, &w.name, |name| {
        a.windows.iter().any(|other| other.name == name)
    });
    let mut window = WindowMetric {
        goal: None,
        raw: w.clone(),
        ambiguous_duration: slot_label.is_some(),
        label: if let Some(label) = slot_label {
            label
        } else if w.name == "7d_oi"
            && let Some(model) = quota_model_name(a.health.scope.as_deref())
            && matches!(model.as_str(), "Fable" | "Opus")
        {
            crate::i18n::format("{0} 주간", &[model])
        } else {
            window_label(&w.name)
        },
        account_scoped: scoped,
        used,
        remaining: used.map(|n| 100 - n),
        reset,
        reset_text: reset.map(|t| reset_label(t, now)),
        model_limited: !scoped
            && a.health.kind == "cooling"
            && scope != "account"
            && (scope == w.name || scope.strip_prefix("model:") == Some(w.name.as_str())),
    };
    if window.reset_pending() {
        window.reset_text = Some(
            if crate::i18n::language() == crate::i18n::UiLanguage::En {
                "Checking reset"
            } else {
                "초기화 확인 중"
            }
            .into(),
        );
    } else {
        window.goal = crate::weekly_goal::pace(a, &window, now);
    }
    window
}
impl WindowMetric {
    pub(crate) fn reset_pending(&self) -> bool {
        self.raw.extra.get("reset_pending").and_then(Value::as_bool) == Some(true)
    }

    // The bar shows remaining quota, so equal consumption over the whole
    // window leaves the same fraction as the time remaining until reset.
    pub(crate) fn pace_remaining(&self, now: DateTime<Utc>) -> Option<f32> {
        if self.reset_pending() {
            return None;
        }
        let span = self.span_ms()?;
        let left = (self.reset? - now).num_milliseconds();
        (left > 0 && left as u64 <= span).then(|| left as f32 / span as f32)
    }

    fn span_ms(&self) -> Option<u64> {
        if self.ambiguous_duration {
            return None;
        }
        self.remaining?;
        let minutes = if model_window(&self.raw.name) {
            10_080
        } else {
            window_minutes(&self.raw.name)?
        };
        minutes.checked_mul(60_000)
    }
}

#[derive(Clone, Debug)]
pub struct CreditPace {
    pub fraction: f32,
    pub tooltip: String,
}

impl AccountRow {
    /// 새 대화 설정이 상태 칸에 있을 때의 설명을 마우스·키보드·화면 읽기에 공유한다.
    pub fn drain_hint(&self) -> Option<&str> {
        if self.raw.drain
            && matches!(self.state, DisplayState::InUse | DisplayState::Drain)
            && self.intake_note.is_none()
        {
            self.chip_tooltip.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn credit_paces(
        &self,
        window: &WindowMetric,
        now: DateTime<Utc>,
    ) -> Vec<CreditPace> {
        use qb_proto::reset_credits::{
            ResetCreditExpiry, ResetCreditState, ResetCreditStatus, ResetCreditType,
        };
        let (Some(inv), Some(reset), Some(span)) =
            (&self.raw.reset_credits, window.reset, window.span_ms())
        else {
            return vec![];
        };
        if inv.state != ResetCreditState::Fresh
            || window.pace_remaining(now).is_none()
            || inv
                .observed_at
                .as_deref()
                .and_then(timestamp)
                .is_none_or(|at| at > now || now - at >= chrono::Duration::minutes(5))
        {
            return vec![];
        }
        let codex = self.raw.provider == "codex"
            && inv.claude.is_none()
            && window.account_scoped
            && self.reset_credits.as_ref().is_some_and(|line| line.can_use);
        let scope = match window.raw.name.as_str() {
            "5h" | "primary" => "five_hour",
            "7d" | "secondary" => "seven_day",
            "7d_oi" => "seven_day_opus",
            "7d_sonnet" => "seven_day_sonnet",
            other => other,
        };
        let mut deadlines = BTreeMap::<DateTime<Utc>, u64>::new();
        for grant in &inv.grants {
            if grant.status != ResetCreditStatus::Available {
                continue;
            }
            let ResetCreditExpiry::At { at } = &grant.expires_at else {
                continue;
            };
            let Some(expiry) = timestamp(at).filter(|at| now < *at && *at < reset) else {
                continue;
            };
            let count = match grant.reset_type {
                ResetCreditType::CodexRateLimits if codex => 1,
                ResetCreditType::ClaudeRateLimits if self.raw.provider == "claude" => {
                    let Some(g) = inv
                        .claude
                        .as_ref()
                        .filter(|c| c.eligible)
                        .and_then(|c| c.grants.iter().find(|g| g.id == grant.id))
                    else {
                        continue;
                    };
                    if g.paused
                        || g.resets_left == 0
                        || !g.clears.iter().any(|s| s == scope)
                        || g.starts_at
                            .as_deref()
                            .is_some_and(|s| timestamp(s).is_none_or(|t| t > now))
                    {
                        continue;
                    }
                    g.resets_left
                }
                _ => continue,
            };
            let n = deadlines.entry(expiry).or_default();
            *n = n.saturating_add(count);
        }
        // Remaining quota at an even pace from this window's start to each deadline.
        let elapsed = span - (reset - now).num_milliseconds() as u64;
        deadlines
            .into_iter()
            .map(|(expiry, count)| {
                let left = (expiry - now).num_milliseconds().max(1) as u64;
                let fraction = left as f32 / (elapsed as f32 + left as f32);
                let minutes = left.div_ceil(60_000);
                let tooltip = crate::i18n::format(
                    "리셋권 {0}개 만료 · {1}\n{2}시간 {3}분 남음\n{4} 목표 사용률 {5}% · 현재 {6}%",
                    &[
                        count.to_string(),
                        expiry
                            .with_timezone(&Local)
                            .format("%m/%d %H:%M")
                            .to_string(),
                        (minutes / 60).to_string(),
                        (minutes % 60).to_string(),
                        window.label.clone(),
                        format!("{:.1}", 100. * (1. - fraction)),
                        window.used.unwrap_or_default().to_string(),
                    ],
                );
                CreditPace { fraction, tooltip }
            })
            .collect()
    }
}

// 정수 게이지의 0과 실제 소진을 구별한다.
pub fn below_one_percent(w: &WindowMetric) -> bool {
    w.remaining == Some(0) && w.raw.used_pct.is_some_and(|used| used < 100.)
}
pub fn remaining_number(w: &WindowMetric, value: u8) -> String {
    if below_one_percent(w) {
        "<1".into()
    } else {
        value.to_string()
    }
}

fn window_minutes(name: &str) -> Option<u64> {
    match name {
        "5h" | "primary" => Some(300),
        "7d" | "secondary" => Some(10_080),
        _ => name
            .strip_suffix('m')?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0),
    }
}
fn bar_tone(a: &Account, remaining: Option<u8>, reserve: Option<u8>) -> BarTone {
    if a.user_state == "paused" {
        BarTone::Paused
    } else {
        match remaining {
            Some(0) => BarTone::Limit,
            // D41: at or below its reserve the window is low for QB.
            Some(left) if reserve.is_some_and(|floor| left <= floor) && left >= 10 => BarTone::Low,
            Some(30..=100) | None => BarTone::Ok,
            Some(10..=29) => BarTone::Low,
            Some(_) => BarTone::Critical,
        }
    }
}

/// The enabled C7.5 reserve that protects this account window, if any.
pub(crate) fn reserve_floor(a: &Account, window: &WindowMetric) -> Option<u8> {
    let floor = a.effective_floor(saved_reserve(a, window));
    (floor > 0).then_some(floor)
}
pub(crate) fn saved_reserve(a: &Account, window: &WindowMetric) -> u8 {
    match reserve_field(window) {
        Some("5h") => a.reserve_5h,
        Some("7d") => a.reserve_7d,
        _ => 0,
    }
}
/// Which of the two saved reserves holds for this window.
pub(crate) fn reserve_field(window: &WindowMetric) -> Option<&'static str> {
    if !window.account_scoped {
        return None;
    }
    Some(match window_minutes(&window.raw.name)? {
        1..=1440 => "5h",
        _ => "7d",
    })
}
fn binding(a: &Account, windows: &[WindowMetric], now: DateTime<Utc>) -> Option<WindowMetric> {
    // C5 metadata is authoritative even when the corresponding snapshot meter is absent.
    if quota(a)
        && let Some(q) = &a.quota_cooling
    {
        let w = windows
            .iter()
            .find(|w| w.raw.name == q.window)
            .map(|w| w.raw.clone())
            .unwrap_or_else(|| Window {
                name: q.window.clone(),
                ..Window::default()
            });
        if account_window(&w) {
            let mut result = metric(&w, a, now);
            if let Some(reset) = q.reset_at.as_deref().and_then(timestamp) {
                result.reset = Some(reset);
                result.reset_text = Some(reset_label(reset, now));
            }
            return Some(result);
        }
        return None; // Never replace an authoritative model-scoped limit with an account window.
    }
    windows
        .iter()
        .filter(|w| w.account_scoped && w.used.is_some())
        .max_by(|a, b| {
            a.raw
                .used_pct
                .partial_cmp(&b.raw.used_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.reset.cmp(&b.reset))
                .then_with(|| b.raw.name.cmp(&a.raw.name))
        })
        .cloned()
}
/// The caller supplies its established display timezone (local tray or dashboard clock).
/// Observations remain informational even after the recorded period has ended.
pub fn subscription_lines(a: &Account, now: DateTime<chrono::FixedOffset>) -> Vec<String> {
    use qb_proto::AdminSubscription;
    let english = crate::i18n::language() == crate::i18n::UiLanguage::En;
    let date = |at: DateTime<Utc>| at.with_timezone(now.offset()).format("%m/%d").to_string();
    let mut lines = Vec::new();
    match (&a.subscription, a.provider.as_str()) {
        (Some(AdminSubscription::Claude { created_at }), "claude") => {
            if let Some(at) = timestamp(created_at) {
                lines.push(if english {
                    format!("subscribed since {}", date(at))
                } else {
                    format!("구독 시작 {}", date(at))
                });
            }
        }
        (
            Some(AdminSubscription::Codex {
                active_until,
                last_checked,
                ..
            }),
            "codex",
        ) => {
            if let Some(until) = active_until.as_deref().and_then(timestamp) {
                lines.push(if english {
                    format!("access until {}", date(until))
                } else {
                    format!("이용 기간 ~{}", date(until))
                });
                let remaining = until.signed_duration_since(now);
                if remaining > chrono::Duration::zero() && remaining <= chrono::Duration::days(3) {
                    lines.push(if english {
                        "Recorded access period ends within 3 days".into()
                    } else {
                        "기록된 이용 기간이 3일 이내에 끝나요".into()
                    });
                }
            }
            if let Some(checked) = last_checked.as_deref().and_then(timestamp) {
                let age = now.signed_duration_since(checked);
                if age > chrono::Duration::days(7) {
                    lines.push(if english {
                        format!("last checked {} days ago", age.num_days())
                    } else {
                        format!("마지막 확인 {}일 전", age.num_days())
                    });
                }
            }
        }
        _ => {}
    }
    lines
}

/// Account-level policy is kept separate from measured window values.
pub fn account_notes(a: &Account, now: DateTime<chrono::FixedOffset>) -> Vec<String> {
    let mut lines = subscription_lines(a, now);
    let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
    if let Some(mut summary) = reserve_status::summary(a, en) {
        if let Some(until) = a.pace_reserve_until(now.to_utc()) {
            let clock = local_time(until, now.to_utc(), false);
            summary.push_str(&if en {
                format!(" until {clock}")
            } else {
                format!(" · {clock}까지")
            });
        }
        lines.push(summary);
        return lines;
    }
    let mut floors = Vec::new();
    for (label, n) in [
        (if en { "5h" } else { "5시간" }, a.reserve_5h),
        (if en { "weekly" } else { "주간" }, a.reserve_7d),
    ] {
        if n > 0 {
            floors.push(format!("{label} {n}%"));
        }
    }
    if !floors.is_empty() {
        // The reserve chip stays short so the account name fits beside it;
        // this line says what reaching the reserve means.
        let prefix = match (a.reserve_blocked, en) {
            (true, true) => "No new requests · Keep unused",
            (true, false) => "새 요청 안 받음 · 남겨 둘 양",
            (false, true) => "New request cutoff · Keep unused",
            (false, false) => "새 요청 중단 기준 · 남겨 둘 양",
        };
        lines.push(format!("{prefix}  {}", floors.join(" · ")));
    }
    lines
}

fn project_row(a: &Account, name_parts: AccountName, now: DateTime<Utc>) -> AccountRow {
    let name = name_parts.full();
    let state = display_state(a);
    let (group, mut chip) = state_style(state);
    if a.reserve_blocked
        && matches!(
            state,
            DisplayState::InUse | DisplayState::Drain | DisplayState::Ready
        )
    {
        // D41 (tray-v2 §6.2 rows 10-12): the row looks usable, yet QB refuses
        // new requests here (account_notes says so below). Error, credit, pause, limit and auth chips
        // (rows 1-9) say more and stay.
        chip = Some(Chip {
            text: if a.reserve_status.as_ref().is_some_and(|s| {
                s.short.iter().chain(&s.weekly).any(|w| {
                    !w.assigned_allowed && !matches!(w.cause.as_deref(), Some("crossed" | "full"))
                })
            }) {
                if crate::i18n::language() == crate::i18n::UiLanguage::En {
                    "On hold"
                } else {
                    "배정 보류"
                }
            } else {
                crate::i18n::static_text("남겨 둘 양에 도달")
            }
            .into(),
            tone: Tone::Warn,
        });
    }
    let mut windows: Vec<_> = a.windows.iter().map(|w| metric(w, a, now)).collect();
    windows.sort_by_key(|w| {
        (
            !w.account_scoped,
            window_minutes(&w.raw.name).unwrap_or(u64::MAX),
            w.raw.name.clone(),
        )
    });
    let usage = if matches!(state, DisplayState::Disabled | DisplayState::Relogin) {
        None
    } else {
        let chosen = binding(a, &windows, now);
        let text = crate::i18n::static_text("사용량 확인 전").into();
        let lines = windows
            .iter()
            .filter(|w| {
                (w.account_scoped || (a.provider == "claude" && model_window(&w.raw.name)))
                    && w.used.is_some()
            })
            .cloned()
            .map(|window| {
                let reserve_floor = reserve_floor(a, &window);
                UsageLine {
                    bar_tone: bar_tone(a, window.remaining, reserve_floor),
                    reserve_floor,
                    window,
                }
            })
            .collect();
        let mut tooltip = usage_tooltip(chosen.as_ref(), &windows, a.observed_at.as_deref(), now);
        if windows.iter().any(|w| w.pace_remaining(now).is_some()) {
            tooltip.push_str(if crate::i18n::language() == crate::i18n::UiLanguage::En {
                "\nWhite tick · fraction of time until reset"
            } else {
                "\n흰 눈금은 초기화까지 남은 시간의 비율입니다."
            });
        }
        Some(Usage {
            binding: chosen,
            lines,
            text,
            tooltip,
        })
    };
    let credits = if state != DisplayState::Disabled {
        credits_line(a, now)
    } else {
        None
    };
    let plan = plan_label(&a.provider, a.plan.as_deref()).map(str::to_owned);
    let menu = menu_info(a, &name, plan.as_deref(), &windows, credits.as_ref(), now);
    let english = crate::i18n::language() == crate::i18n::UiLanguage::En;
    let forecast_summary =
        qb_core::usage_forecast_display::summary(&summary_forecast(a, now), english);
    let mut forecast_tooltip = a.usage_forecast.as_ref().map_or_else(
        || forecast_summary.text.clone(),
        |forecast| {
            let mut display;
            let forecast = if let Some(until) = a.pace_reserve_until(now) {
                display = forecast.clone();
                limit_reserve_forecast(a, &mut display, until);
                &display
            } else {
                forecast
            };
            if english {
                crate::i18n::forecast::lines(forecast, actual_credits(a))
            } else {
                qb_core::usage_forecast_display::lines(forecast, actual_credits(a))
            }
            .join("\n")
        },
    );
    if let Some(tokens) = a.placement_capacity_tokens {
        forecast_tooltip.push_str(" · ");
        forecast_tooltip.push_str(&placement_capacity_label(tokens, english));
    }
    AccountRow {
        paid: None,
        projected_at: now,
        excluded_reason: if a.user_state == "paused" {
            let mut display_account = a.clone();
            display_account.user_state = "active".into();
            exclusion_reason(&display_account)
        } else {
            exclusion_reason(a)
        },
        action_notice: None,
        raw: a.clone(),
        plan_tooltip: plan
            .as_ref()
            .map(|p| crate::i18n::format("요금제: {0}", &[p.to_string()])),
        name_tooltip: nonempty(a.email.as_deref()).map(clean),
        name,
        name_parts,
        plan,
        subscription_lines: account_notes(a, now.with_timezone(&Local).fixed_offset()),
        intake_note: None,
        outside_note: a
            .outside_used
            .then(|| crate::i18n::static_text("qb 밖에서도 사용 중").to_owned()),
        state,
        group,
        chip,
        usage,
        windows,
        credits,
        reset_credits: matches!(a.provider.as_str(), "codex" | "claude")
            .then(|| {
                crate::client::reset_credits::inventory_line(
                    &a.provider,
                    a.reset_credits.as_ref(),
                    now,
                )
            })
            .filter(|line| a.provider == "codex" || !line.text.is_empty()),
        forecast_lines: vec![forecast_summary.text],
        forecast_tooltip,
        forecast_warning: forecast_summary.warning,
        reason: None,
        action: None,
        menu,
        chip_tooltip: None,
        accessible_name: String::new(),
    }
}

/// Read-only measured room, rounded to two significant digits for both surfaces.
pub use qb_proto::placement_capacity_label;

/// Re-evaluate the typed display at the projection clock, honoring explicit
/// model scope. Hidden/blocked rows retain their original detail in the tooltip.
/// Account-scoped, health-filtered estimates shared by provider summaries in
/// the tray and CLI. Hidden or missing estimates remain cold, never inferred.
/// Remove card-only content, keeping the full native facts exclusively for menus.
fn compact_row(mut row: AccountRow) -> AccountRow {
    if !row.raw.alerts_enabled() {
        row.action = None;
        let text = if row.raw.health.kind == "needs_relogin" {
            compact_reason(&row).into()
        } else {
            row.chip
                .as_ref()
                .map(|chip| chip.text.clone())
                .unwrap_or_else(|| compact_reason(&row).into())
        };
        row.chip = Some(Chip {
            text,
            tone: Tone::Off,
        });
    }
    row.usage = None;
    row.windows.clear();
    row.subscription_lines.clear();
    row.outside_note = None;
    row.forecast_lines.clear();
    row.forecast_tooltip.clear();
    row.forecast_warning = false;
    row.credits = None;
    let reason = if !row.raw.alerts_enabled() && row.raw.health.kind == "needs_relogin" {
        compact_reason(&row)
    } else {
        row.excluded_reason.unwrap_or_default()
    };
    row.accessible_name = [
        row.name.as_str(),
        row.plan.as_deref().unwrap_or_default(),
        reason,
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    row
}

pub(crate) fn detailed_row(row: &AccountRow, now: DateTime<Utc>) -> AccountRow {
    if row.paid.is_some() {
        return row.clone();
    }
    project_row(&row.raw, row.name_parts.clone(), now)
}

pub fn summary_forecast(
    a: &Account,
    now: DateTime<Utc>,
) -> qb_core::usage_forecast::AccountUsageForecast {
    let mut forecast = account_forecast(a, now);
    // 먼저 닿는 한도가 이미 확인됐으면 다른 창의 늦은 예측 때문에 그 경고를 없애지 않는다.
    if let Some(until) = a.pace_reserve_until(now)
        && qb_core::usage_forecast_display::limiting_window(&forecast)
            .and_then(|w| w.exhaustion_at)
            .is_some_and(|at| at > until)
    {
        limit_reserve_forecast(a, &mut forecast, until);
    }
    forecast
}

// 원본 측정값과 초기화 시각은 유지한다. 허용 기간 이후에도 예약분을 계속 쓸 때만
// 성립하는 소진 시각을 트레이 요약·툴팁과 앱의 계정·공급자 요약에서 제외한다.
fn limit_reserve_forecast(
    a: &Account,
    forecast: &mut qb_core::usage_forecast::AccountUsageForecast,
    until: DateTime<Utc>,
) {
    use qb_core::usage_forecast::ForecastOutcome;
    for w in &mut forecast.windows {
        let saved = match window_minutes(&w.name) {
            Some(1..=1440) => a.reserve_5h,
            Some(_) => a.reserve_7d,
            None => continue,
        };
        if !(1..100).contains(&saved)
            || a.windows
                .iter()
                .any(|raw| raw.name == w.name && !account_window(raw))
        {
            continue;
        }
        if w.outcome == ForecastOutcome::Exhaustion && w.exhaustion_at.is_some_and(|at| at > until)
        {
            w.exhaustion_at = None;
            w.seconds_to_exhaustion = None;
            w.outcome = ForecastOutcome::NoFiniteForecast;
            if forecast.earliest_window.as_ref() == Some(&w.name) {
                forecast.earliest_window = None;
            }
        }
        if let Some(recent) = &mut w.secondary_recent
            && recent.outcome == ForecastOutcome::Exhaustion
            && recent.exhaustion_at.is_some_and(|at| at > until)
        {
            recent.exhaustion_at = None;
            recent.seconds_to_exhaustion = None;
            recent.outcome = ForecastOutcome::NoFiniteForecast;
        }
    }
}

// 앱은 창별 0% 예상에서 크레딧 보호선에 닿는 시각을 먼저 구한 뒤 허용 종료와 대조한다.
pub(crate) fn account_forecast(
    a: &Account,
    now: DateTime<Utc>,
) -> qb_core::usage_forecast::AccountUsageForecast {
    let mut forecast =
        a.usage_forecast
            .clone()
            .unwrap_or_else(|| qb_core::usage_forecast::AccountUsageForecast {
                as_of: now,
                observed_at: None,
                windows: Vec::new(),
                earliest_window: None,
                credit: None,
                truncated: false,
            });
    if a.user_state != "active"
        || a.health.kind == "needs_relogin"
        || forecast.as_of > now
        || matches!(
            display_state(a),
            DisplayState::LinkStale
                | DisplayState::StoreError
                | DisplayState::Payment
                | DisplayState::Permission
                | DisplayState::PlanWithoutClaudeCode
                | DisplayState::Auth
        )
    {
        forecast.windows.clear();
        forecast.credit = None;
        forecast.observed_at = None;
    } else {
        forecast.windows.retain(|window| {
            a.windows
                .iter()
                .find(|w| w.name == window.name)
                .map_or_else(
                    || {
                        account_window(&Window {
                            name: window.name.clone(),
                            ..Window::default()
                        })
                    },
                    account_window,
                )
        });
    }
    forecast.as_of = now;
    forecast
}

/// 코어의 풀 합계 `eligible`은 정상(ready) 계정을 모두 센다. 남겨 둘 양(C7.5)에
/// 닿은 계정도 들어가지만 요청은 받지 않으므로 "쓸 수 있는 계정"에서 뺀다.
/// 계정별 `pool_eligible`에는 이미 빠져 있다.
fn held_in_pool(a: &Account) -> bool {
    a.user_state == "active" && a.health.kind == "ready" && !a.probe_pending && a.reserve_blocked
}
fn takes_requests(a: &Account) -> bool {
    a.pool_eligible == Some(true) && !a.reserve_blocked
}
/// 이 계정이 남겨 둘 양 때문에 쉬고 있으면 다시 받는 시각. 닿은 한도가 모두
/// 초기화되어야 풀리므로, 하나라도 시각을 모르면 모른다고 답한다.
pub(crate) fn reserve_until(r: &AccountRow) -> Option<DateTime<Utc>> {
    if !r.raw.reserve_blocked {
        return None;
    }
    if r.raw.reserve_status.as_ref().is_some_and(|s| {
        s.short
            .iter()
            .chain(&s.weekly)
            .any(|w| !w.assigned_allowed && w.cause.as_deref() != Some("crossed"))
    }) {
        return None;
    }
    r.windows
        .iter()
        .filter(|w| at_reserve(&r.raw, w))
        .map(|w| w.reset)
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .max()
}
/// 이 한도가 남겨 둘 양에 닿아 요청을 막고 있는지.
pub(crate) fn at_reserve(a: &Account, w: &WindowMetric) -> bool {
    if !a.reserve_blocked {
        return false;
    }
    if let Some(status) = &a.reserve_status {
        let window = match reserve_field(w) {
            Some("5h") => &status.short,
            Some("7d") => &status.weekly,
            _ => return false,
        };
        return window.as_ref().is_some_and(|s| {
            !s.assigned_allowed && matches!(s.cause.as_deref(), Some("crossed" | "full"))
        });
    }
    matches!((w.remaining, reserve_floor(a, w)), (Some(left), Some(floor)) if left <= floor)
}
/// 켜진 계정이 다시 요청을 받을 수 있게 되는, 알려진 시각.
pub(crate) fn back_at(r: &AccountRow) -> Option<DateTime<Utc>> {
    let a = &r.raw;
    if account_cooling(a) {
        return a.health.until.as_deref().and_then(timestamp);
    }
    // 100%를 남기는 계정은 초기화되어도 요청을 받지 않는다.
    let never = r
        .windows
        .iter()
        .any(|w| at_reserve(a, w) && reserve_floor(a, w) == Some(100));
    reserve_until(r).filter(|_| !never)
}

fn serving_activity(r: &AccountRow) -> bool {
    r.raw.active_sessions > 0
        && matches!(r.state, DisplayState::InUse | DisplayState::Credits)
        && !r.raw.reserve_blocked
        && r.excluded_reason.is_none()
}

fn summarize(
    provider: &str,
    rows: &[AccountRow],
    eligible: Option<u64>,
    now: DateTime<Utc>,
) -> Summary {
    let active: Vec<_> = rows
        .iter()
        .filter(|r| r.raw.user_state == "active")
        .collect();
    let held = rows.iter().filter(|r| held_in_pool(&r.raw)).count() as u64;
    let eligible = eligible.map(|n| n.saturating_sub(held));
    let members: Vec<_> = rows.iter().filter(|r| takes_requests(&r.raw)).collect();
    let complete = eligible.is_some_and(|n| n > 0 && members.len() as u64 == n)
        && rows.iter().all(|r| r.raw.pool_eligible.is_some());
    let would_use = |r: &&AccountRow| {
        actual_credits(&r.raw)
            || (r.raw.provider == "codex"
                && r.raw.allow_credits
                && (quota(&r.raw)
                    || r.windows
                        .iter()
                        .any(|w| w.account_scoped && w.raw.used_pct.is_some_and(|u| u >= 100.))))
    };
    let serving_mode = if complete && members.iter().all(would_use) {
        ServingMode::CreditsOnly
    } else if complete {
        ServingMode::Subscription
    } else {
        ServingMode::Unclassified
    };
    let verdict = if rows.is_empty() {
        Verdict::NoAccounts
    } else if active.is_empty() {
        Verdict::Off
    } else {
        match eligible {
            Some(0) => Verdict::Unavailable,
            Some(_) if serving_mode == ServingMode::CreditsOnly => Verdict::Credits,
            Some(_) => Verdict::Available,
            None => Verdict::Unknown,
        }
    };
    let earliest_until = active.iter().filter_map(|r| back_at(r)).min();
    let earliest_quota = members
        .iter()
        .flat_map(|r| {
            r.windows
                .iter()
                .filter(|w| {
                    w.account_scoped
                        && w.raw
                            .used_pct
                            .is_some_and(|u| u >= 100. || (u >= 99. && actual_credits(&r.raw)))
                })
                .filter_map(|w| w.reset)
                .chain(
                    r.raw
                        .quota_cooling
                        .as_ref()
                        .and_then(|q| q.reset_at.as_deref())
                        .and_then(timestamp),
                )
        })
        .min();
    let mut in_use: Vec<_> = rows.iter().filter(|r| serving_activity(r)).collect();
    in_use.sort_by(|a, b| {
        b.raw
            .active_sessions
            .cmp(&a.raw.active_sessions)
            .then(a.name.cmp(&b.name))
    });
    let detail = match verdict {
        Verdict::NoAccounts => String::new(),
        Verdict::Off => crate::i18n::static_text("켜진 계정 없음").into(),
        Verdict::Unknown => crate::i18n::static_text("계정 풀 정보 확인 전").into(),
        Verdict::Available => match in_use.first() {
            Some(r) if in_use.len() == 1 => {
                crate::i18n::format("{0} 사용 중", &[(r.name).to_string()])
            }
            Some(r) => crate::i18n::format(
                "{0} 외 {1}개 사용 중",
                &[(r.name).to_string(), (in_use.len() - 1).to_string()],
            ),
            None => {
                let count = eligible.unwrap_or(0);
                if crate::i18n::language() == crate::i18n::UiLanguage::En && count == 1 {
                    "1 account ready".into()
                } else {
                    crate::i18n::format("계정 {0}개 준비됨", &[count.to_string()])
                }
            }
        },
        Verdict::Credits => earliest_quota
            .map(|t| {
                crate::i18n::format(
                    "{0} 한도 초기화",
                    &[(local_time(t, now, false)).to_string()],
                )
            })
            .unwrap_or_else(|| crate::i18n::static_text("한도 초기화 시간 확인 전").into()),
        Verdict::Unavailable => earliest_until
            .map(|t| {
                crate::i18n::format(
                    "{0}부터 사용 가능",
                    &[(local_time(t, now, false)).to_string()],
                )
            })
            .unwrap_or_else(|| {
                if active
                    .iter()
                    .any(|r| r.raw.alerts_enabled() && r.state == DisplayState::Relogin)
                {
                    crate::i18n::static_text("다시 로그인 필요")
                } else {
                    crate::i18n::static_text("사용할 수 있는 계정 없음")
                }
                .into()
            }),
    };
    let todo = rows
        .iter()
        .filter(|r| r.raw.alerts_enabled() && r.group == Group::NeedsAction)
        .count();
    let provider_name = provider_label(provider);
    let mut tooltip = crate::i18n::format(
        "{0} 계정 {1}개 · 켜짐 {2}개 · 지금 사용 가능 {3}.",
        &[
            provider_name.to_string(),
            (rows.len()).to_string(),
            (active.len()).to_string(),
            (eligible
                .map(|n| crate::i18n::format("{0}개", &[n.to_string()]))
                .unwrap_or_else(|| crate::i18n::static_text("확인 전").into()))
            .to_string(),
        ],
    );
    if verdict == Verdict::Unavailable {
        if let Some(t) = earliest_until {
            let name = active
                .iter()
                .find(|r| back_at(r) == Some(t))
                .map(|r| r.name.as_str())
                .unwrap_or("");
            tooltip.push_str(&crate::i18n::format(
                " 가장 빠른 초기화: {0} {1}.",
                &[name.to_string(), (local_time(t, now, true)).to_string()],
            ));
        }
        tooltip.push_str(crate::i18n::static_text(
            " 그때까지 새 요청은 오류로 끝납니다.",
        ));
    } else if let Some(r) = in_use.first() {
        tooltip.push_str(&crate::i18n::format(
            " {0}가 대화 {1}개를 처리 중입니다.",
            &[(r.name).to_string(), (r.raw.active_sessions).to_string()],
        ));
    }
    let accessible_name = format!(
        "{provider_name} {}{}{}",
        verdict.text(),
        if detail.is_empty() {
            String::new()
        } else {
            format!(" · {detail}")
        },
        if todo > 0 {
            crate::i18n::format(" · 할 일 {0}", &[todo.to_string()])
        } else {
            String::new()
        }
    );
    let outlook = provider_forecast::outlook(provider, rows, eligible, now);
    let forecast_line = provider_forecast::detail(
        provider,
        outlook.as_ref(),
        now,
        crate::i18n::language() == crate::i18n::UiLanguage::En,
    );
    Summary {
        provider: provider.into(),
        outlook,
        provider_label: provider_name.into(),
        verdict,
        serving_mode,
        tone: match verdict {
            Verdict::Available => Tone::Ok,
            Verdict::Credits => Tone::Warn,
            Verdict::Unavailable => Tone::Bad,
            _ => Tone::Off,
        },
        detail,
        forecast_line,
        flyout_forecast: String::new(),
        todo,
        eligible,
        earliest_until,
        tooltip,
        accessible_name,
    }
}

fn finish_row(row: &mut AccountRow, summary: &Summary, serving: Option<&str>, now: DateTime<Utc>) {
    let a = &row.raw;
    let until = a
        .health
        .until
        .as_deref()
        .and_then(timestamp)
        .map(|t| local_time(t, now, false));
    use DisplayState::*;
    row.reason = match row.state {
        PlanWithoutClaudeCode => Some(
            crate::i18n::static_text(
                "Claude Code를 지원하는 요금제로 변경한 뒤 사용량을 새로고침하세요.",
            )
            .into(),
        ),
        Relogin => Some(
            if matches!(summary.verdict, Verdict::Available | Verdict::Credits) {
                serving
                    .map(|n| crate::i18n::format("그동안 {0}가 처리합니다.", &[n.to_string()]))
                    .unwrap_or_else(|| {
                        crate::i18n::static_text("그동안 다른 계정이 처리합니다.").into()
                    })
            } else {
                crate::i18n::static_text("토큰이 만료되어 이 계정을 쓸 수 없습니다.").into()
            },
        ),
        LinkStale => Some(
            crate::i18n::static_text("CPA가 토큰을 갱신하지 않습니다. CPA 실행을 확인하세요.")
                .into(),
        ),
        StoreError => {
            Some(crate::i18n::static_text("토큰을 저장하지 못해 다시 시도하는 중입니다.").into())
        }
        Payment => Some(
            until
                .as_ref()
                .map(|t| crate::i18n::format("결제가 거절되어 {0}까지 쉽니다.", &[t.to_string()]))
                .unwrap_or_else(|| {
                    crate::i18n::static_text("결제가 거절되어 이 계정을 쉽니다.").into()
                }),
        ),
        Permission => Some(
            until
                .as_ref()
                .map(|t| {
                    crate::i18n::format("조직 접근이 거부되어 {0}까지 쉽니다.", &[t.to_string()])
                })
                .unwrap_or_else(|| {
                    crate::i18n::static_text("조직 접근이 거부되어 이 계정을 쉽니다.").into()
                }),
        ),
        Auth => Some(
            until
                .as_ref()
                .map(|t| crate::i18n::format("인증을 {0}에 다시 확인합니다.", &[t.to_string()]))
                .unwrap_or_else(|| crate::i18n::static_text("인증을 다시 확인합니다.").into()),
        ),
        _ => None,
    };
    let limited_model = (a.health.kind == "cooling" && a.health.reason.as_deref() == Some("quota"))
        .then(|| quota_model_name(a.health.scope.as_deref()))
        .flatten();
    if matches!(row.state, Ready | InUse) && (limited_model.is_some() || cached_model_limit(a, now))
    {
        row.chip = Some(Chip {
            text: limited_model.as_ref().map_or_else(
                || crate::i18n::static_text("일부 모델 한도").into(),
                |model| crate::i18n::format("{0} 한도 도달", &[model.to_owned()]),
            ),
            tone: Tone::Limit,
        });
        let message = if a.pool_eligible == Some(true) {
            "{0} 한도 도달 · 다른 모델 사용 가능"
        } else {
            "{0} 한도 도달 · 해당 모델만 제한"
        };
        row.reason = Some(crate::i18n::format(
            message,
            &[limited_model.unwrap_or_else(|| crate::i18n::static_text("모델 주간").into())],
        ));
    }
    if row.reason.is_none()
        && !matches!(row.state, Disabled | Paused)
        && row.group != Group::NeedsAction
    {
        let seconds = a
            .pacing
            .backoff_until
            .as_deref()
            .and_then(timestamp)
            .map(|t| (t - now).num_seconds().max(0) as u64)
            .unwrap_or(0);
        if seconds > 0 || a.pacing.waiting > 0 {
            row.reason = Some(if seconds > 0 {
                crate::i18n::format("요청 속도 조절 중 · {0}초", &[seconds.to_string()])
            } else {
                crate::i18n::static_text("요청 속도 조절 중").into()
            });
        }
    }
    row.action = match row.state {
        Relogin if !a.source.linked() => Some(action(
            ActionKind::Relogin,
            crate::i18n::static_text("다시 로그인"),
            true,
        )),
        StoreError => Some(action(
            ActionKind::OpenLogs,
            crate::i18n::static_text("로그 열기"),
            false,
        )),
        Disabled => Some(action(
            ActionKind::Enable,
            crate::i18n::static_text("계정 켜기"),
            matches!(summary.verdict, Verdict::Unavailable | Verdict::Off),
        )),
        _ if row.group != Group::NeedsAction
            && row.credits.as_ref().is_some_and(|c| c.actually_serving) =>
        {
            Some(action(
                ActionKind::DisableCredits,
                crate::i18n::static_text("크레딧 사용 끄기"),
                false,
            ))
        }
        _ if row.group != Group::NeedsAction
            && credits_eligible_for_resume(a)
            && summary.verdict == Verdict::Unavailable =>
        {
            let mut result = action(
                ActionKind::AllowCredits,
                crate::i18n::static_text("크레딧으로 계속"),
                false,
            );
            result.confirmation = row.menu.credits_enable_confirmation.clone();
            Some(result)
        }
        _ => None,
    };
    if !a.alerts_enabled() {
        row.action = None;
    }
    row.chip_tooltip = match row.state {
        InUse => Some(crate::i18n::format(
            "이 계정에서 최근 5분 안에 요청한 대화 {0}개 · 연결된 대화 {1}개",
            &[
                (a.active_sessions).to_string(),
                (a.bound_sessions).to_string(),
            ],
        )),
        Quota => Some(
            row.usage
                .as_ref()
                .and_then(|u| u.binding.as_ref())
                .map(|w| {
                    crate::i18n::format(
                        "{0} 한도에 도달했습니다. {1}에 초기화되면 다시 사용합니다.",
                        &[
                            (w.label).to_string(),
                            (w.reset
                                .map(|t| local_time(t, now, true))
                                .unwrap_or_else(|| crate::i18n::static_text("확인된 시간").into()))
                            .to_string(),
                        ],
                    )
                })
                .unwrap_or_else(|| {
                    crate::i18n::static_text(
                        "한도에 도달했습니다. 초기화 시간을 확인하고 있습니다.",
                    )
                    .into()
                }),
        ),
        Credits => Some(
            crate::i18n::static_text("구독 한도에 도달해 유료 크레딧으로 처리하고 있습니다.")
                .into(),
        ),
        Paused => Some(
            crate::i18n::static_text(
                "새 대화와 기존 대화의 다음 요청을 이 계정으로 보내지 않습니다. 사용량은 계속 확인합니다.",
            )
            .into(),
        ),
        _ => None,
    };
    // 새 대화 수신 설정은 최근 활동과 독립적이다. 정렬과 실제 배정 상태는 유지한다.
    if a.drain && a.user_state == "active" && row.excluded_reason.is_none() {
        let label = crate::i18n::static_text("새 대화 안 받음");
        if let Some(chip) = &mut row.chip
            && matches!(
                (row.state, chip.tone),
                (InUse, Tone::Use) | (Drain, Tone::Off)
            )
        {
            chip.text = label.into();
            let hint = crate::i18n::static_text("이미 연결된 대화만 계속 처리합니다.");
            row.chip_tooltip = Some(match row.chip_tooltip.take() {
                Some(activity) => format!("{hint}\n{activity}"),
                None => hint.into(),
            });
        } else {
            row.intake_note = Some(label.into());
        }
    }
    let usage_accessibility = row.usage.as_ref().map(|usage| {
        if usage.lines.is_empty() {
            usage.text.clone()
        } else {
            usage
                .lines
                .iter()
                .map(|line| {
                    crate::i18n::format(
                        "{0} {1}% 남음{2}",
                        &[
                            (line.window.label).to_string(),
                            remaining_number(
                                &line.window,
                                line.window.remaining.unwrap_or_default(),
                            ),
                            (line
                                .window
                                .reset_text
                                .as_ref()
                                .map(|reset| format!(", {reset}"))
                                .unwrap_or_default())
                            .to_string(),
                        ],
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    });
    row.accessible_name = [
        Some(row.name.clone()),
        row.plan.clone(),
        Some(row.subscription_lines.join(", ")).filter(|s| !s.is_empty()),
        reserve_status::detail(&row.raw),
        row.outside_note.clone(),
        row.intake_note.clone(),
        row.chip.as_ref().map(|c| c.text.clone()),
        row.drain_hint().map(|hint| hint.replace('\n', ", ")),
        usage_accessibility,
        row.windows
            .iter()
            .find_map(|w| w.goal.as_ref().map(|p| p.tooltip.replace('\n', ", "))),
        row.forecast_lines.first().cloned(),
        row.reset_credits.as_ref().map(|line| line.text.clone()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
}
fn action(kind: ActionKind, label: &'static str, accent: bool) -> RowAction {
    RowAction {
        kind,
        label,
        accent,
        confirmation: None,
    }
}

fn credits_line(a: &Account, now: DateTime<Utc>) -> Option<CreditsLine> {
    if a.provider != "codex" {
        return None;
    }
    let c = a.credits.as_ref()?;
    if !qb_core::credits::available(
        c.has_credits,
        c.unlimited,
        c.balance.as_ref().and_then(|n| n.as_f64()),
    ) {
        return None;
    }
    let amount = credit_amount(c, false);
    let exact_amount = credit_amount(c, true);
    let actually_serving = actual_credits(a);
    // The account can be in credit mode even when an individual response
    // carries no paid-serving signal. Never promote that inference to billing proof.
    let credit_mode = actually_serving
        || (a.allow_credits
            && a.user_state == "active"
            && a.health.kind == "ready"
            && a.pool_eligible != Some(false)
            && a.windows.iter().any(|w| {
                account_window(w)
                    && w.used_pct.is_some_and(|n| n >= 100.)
                    && w.reset_at
                        .as_deref()
                        .is_none_or(|s| timestamp(s).is_some_and(|t| t > now))
            }));
    let text = if credit_mode {
        let rate = a
            .recent_credits_per_hour
            .or_else(|| {
                a.usage_forecast
                    .as_ref()?
                    .credit
                    .as_ref()?
                    .recent_credits_per_hour
            })
            .filter(|n| n.is_finite() && *n > 0.);
        let pace = if c.unlimited == Some(true) || c.balance.is_none() {
            crate::i18n::static_text("속도 확인 불가").into()
        } else if let Some(n) = rate {
            let speed = if n < 0.1 {
                "<0.1".to_owned()
            } else if n < 10. {
                format!("{n:.1}")
            } else {
                group_number(&format!("{n:.0}"))
            };
            crate::i18n::format("시간당 {0} 차감", &[speed])
        } else {
            crate::i18n::static_text("속도 측정 중").into()
        };
        // Confirmed serving already has a status chip and a stop button.
        let template = if actually_serving {
            "잔액 {0} · {1}"
        } else {
            "크레딧 사용 중 · 잔액 {0} · {1}"
        };
        crate::i18n::format(template, &[amount.clone(), pace])
    } else {
        crate::i18n::format(
            "크레딧 {0} · {1}",
            &[
                amount.clone(),
                crate::i18n::static_text(if a.allow_credits {
                    "한도 도달 시 사용"
                } else {
                    "한도 도달 시 사용 안 함"
                })
                .into(),
            ],
        )
    };
    Some(CreditsLine {
        text,
        amount,
        exact_amount: exact_amount.clone(),
        tone: if credit_mode {
            Tone::Warn
        } else {
            Tone::Secondary
        },
        actually_serving,
        tooltip: if credit_mode {
            crate::i18n::format(
                "크레딧 잔액 {0} · 최근 30분 내 잔액 감소를 시간당으로 환산합니다. 최소 10분 동안 두 번 이상 차감되면 속도가 표시됩니다.",
                &[exact_amount.to_string()],
            )
        } else {
            crate::i18n::format(
                "크레딧 잔액 {0} · 한도를 다 쓰면 크레딧 사용: {1}. 켜면 구독 한도에 도달해도 크레딧으로 계속 처리합니다.",
                &[
                    exact_amount.to_string(),
                    (if a.allow_credits {
                        crate::i18n::static_text("켜짐")
                    } else {
                        crate::i18n::static_text("꺼짐")
                    })
                    .to_string(),
                ],
            )
        },
    })
}
/// Group the JSON number's decimal representation, without rounding it to cents.
fn credit_amount(c: &Credits, exact: bool) -> String {
    if c.unlimited == Some(true) {
        return crate::i18n::static_text("무제한").into();
    }
    if c.has_credits == Some(false) {
        return crate::i18n::static_text("없음").into();
    }
    let Some(balance) = &c.balance else {
        return match c.has_credits {
            Some(true) => crate::i18n::static_text("있음"),
            Some(false) => crate::i18n::static_text("없음"),
            None => crate::i18n::static_text("확인 전"),
        }
        .into();
    };
    let text = balance.to_string();
    if exact {
        group_number(&text)
    } else {
        // Avoid float conversion for the normal decimal form (large integer balances).
        if !text.contains(['e', 'E']) && !text.starts_with('-') {
            group_number(text.split('.').next().unwrap_or(&text))
        } else {
            balance
                .as_f64()
                .filter(|n| n.is_finite())
                .map(|n| group_number(&format!("{:.0}", n.floor())))
                .unwrap_or_else(|| crate::i18n::static_text("있음").into())
        }
    }
}
pub fn group_number(text: &str) -> String {
    let (integer, fraction) = text
        .split_once('.')
        .map_or((text, None), |(a, b)| (a, Some(b)));
    if integer.contains(['e', 'E']) || fraction.is_some_and(|s| s.contains(['e', 'E'])) {
        return text.into();
    }
    let (sign, digits) = integer
        .strip_prefix('-')
        .map_or(("", integer), |s| ("-", s));
    let mut result = sign.to_owned();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    if let Some(fraction) = fraction {
        result.push('.');
        result.push_str(fraction);
    }
    result
}
fn menu_info(
    a: &Account,
    name: &str,
    plan: Option<&str>,
    windows: &[WindowMetric],
    credits: Option<&CreditsLine>,
    now: DateTime<Utc>,
) -> MenuInfo {
    let source = if a.source.linked() {
        crate::i18n::static_text("CPA가 토큰 갱신")
    } else if a.source.owned_or_adopted() {
        crate::i18n::static_text("토큰 직접 갱신")
    } else {
        crate::i18n::static_text("토큰 갱신 방식 확인 전")
    };
    let identity_line = [Some(provider_label(&a.provider)), plan, Some(source)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let refresh_warning = a.refresh_attention.then(|| {
        a.token_expires_at
            .as_deref()
            .and_then(timestamp)
            .map(|t| {
                crate::i18n::format(
                    "토큰 갱신 확인 필요 · {0} 만료",
                    &[(local_time(t, now, false)).to_string()],
                )
            })
            .unwrap_or_else(|| crate::i18n::static_text("토큰 갱신 확인 필요").into())
    });
    let mut window_lines: Vec<String> = windows
        .iter()
        .filter(|w| w.account_scoped || w.remaining.is_some())
        .map(|w| {
            let value = w
                .remaining
                .map(|n| crate::i18n::format("{0}% 남음", &[remaining_number(w, n)]))
                .unwrap_or_else(|| crate::i18n::static_text("사용량 확인 전").into());
            format!(
                "{} {value}{}{}",
                w.label,
                w.reset_text
                    .as_ref()
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default(),
                if w.model_limited {
                    crate::i18n::static_text(" · 사용 제한")
                } else {
                    ""
                }
            )
        })
        .collect();
    let observed = a
        .observed_at
        .as_deref()
        .and_then(timestamp)
        .map(|t| crate::i18n::date_time(&t.with_timezone(&Local), "%H:%M"));
    let crowded_threshold = a
        .extra
        .get("spread_threshold")
        .and_then(Value::as_u64)
        .filter(|&t| t > 0 && a.active_sessions >= t);
    let sessions_line = crate::i18n::format(
        "활성 {0}{1} · 연결된 대화 {2}개 · {3}",
        &[
            (a.active_sessions).to_string(),
            (if crowded_threshold.is_some() {
                crate::i18n::static_text(" · 몰림")
            } else {
                ""
            })
            .to_string(),
            (a.bound_sessions).to_string(),
            (observed
                .map(|s| crate::i18n::format("{0} 기준", &[s.to_string()]))
                .unwrap_or_else(|| crate::i18n::static_text("기준 시각 확인 전").into()))
            .to_string(),
        ],
    );
    let credits_enable_confirmation = (a.provider == "codex").then(|| Confirmation {
        title: crate::i18n::static_text("유료 크레딧 사용"),
        body: crate::i18n::format(
            "{0}가 한도에 도달한 뒤, 잔액이 있을 때 유료 크레딧 사용을 허용할까요? (현재 잔액 {1})",
            &[
                name.to_string(),
                (a.credits
                    .as_ref()
                    .map(|c| credit_amount(c, false))
                    .unwrap_or_else(|| crate::i18n::static_text("확인 전").into()))
                .to_string(),
            ],
        ),
        confirm: crate::i18n::static_text("크레딧 사용"),
        cancel: crate::i18n::static_text("취소"),
    });
    let model_cooling_line = (a.health.kind == "cooling"
        && a.health.scope.as_deref().is_some_and(|s| s != "account"))
    .then(|| {
        crate::i18n::format(
            "{0} · 사용 제한{1}",
            &[
                (clean(a.health.scope.as_deref().unwrap_or(""))).to_string(),
                (a.health
                    .until
                    .as_deref()
                    .and_then(timestamp)
                    .map(|t| {
                        crate::i18n::format(
                            " · {0}까지",
                            &[(local_time(t, now, false)).to_string()],
                        )
                    })
                    .unwrap_or_default())
                .to_string(),
            ],
        )
    });
    let protected = credit_protected(a);
    let exhausted = quota(a)
        && windows.iter().any(|w| {
            w.account_scoped
                && w.raw.used_pct.is_some_and(|n| n >= 100.)
                && w.reset.is_none_or(|t| t > now)
        });
    if exhausted {
        window_lines.push(crate::i18n::static_text("구독 한도 소진 · 재설정 대기 중").into());
    } else if protected {
        let near_limit = a.quota_credit_releasable
            && windows.iter().any(|w| {
                w.account_scoped
                    && w.raw.used_pct.is_some_and(|n| (99.0..100.0).contains(&n))
                    && w.reset.is_none_or(|t| t > now)
                    && a.quota_cooling
                        .as_ref()
                        .is_none_or(|q| q.window == w.raw.name)
            });
        window_lines.push(
            if near_limit {
                crate::i18n::static_text("유료 크레딧 보호 · 잔여 1% 이하에서 중단")
            } else {
                crate::i18n::static_text("유료 크레딧 보호 중")
            }
            .into(),
        );
    }
    let menu_credits = credits.cloned().or_else(|| credits_line(a, now));
    MenuInfo {
        full_name: clean(nonempty(a.email.as_deref()).unwrap_or(name)),
        identity_line,
        refresh_warning,
        window_lines,
        model_cooling_line,
        credits_line: menu_credits.map(|c| crate::i18n::format("크레딧 {0}", &[(c.exact_amount).to_string()])),
        sessions_line,
        sessions_tooltip: crowded_threshold.map(|t| crate::i18n::format("동시에 맡길 대화 수 {0}개에 도달해 새 세션은 다른 계정을 우선합니다. 제한이 아니며 세션은 계속 받습니다.", &[t.to_string()])),
        show_refresh_usage: a.user_state != "disabled" && a.health.kind != "needs_relogin",
        show_relogin: a.source.owned_or_adopted() && a.health.kind != "plan_without_claude_code",
        show_release_hold: quota(a) && !protected && !exhausted,
        show_refresh_token: a.source.owned_or_adopted()
            && !a.drain
            && a.health.kind != "needs_relogin"
            && (a.refresh_attention
                || a.token_expires_at
                    .as_deref()
                    .and_then(timestamp)
                    .is_some_and(|t| t <= now + chrono::Duration::hours(1))),
        credits_enable_confirmation,
    }
}
pub fn bar_key(view: &View) -> &'static str {
    let reserve = view
        .raw
        .accounts
        .iter()
        .any(|a| a.effective_floor(a.reserve_5h) > 0 || a.effective_floor(a.reserve_7d) > 0);
    match (crate::i18n::language(), reserve) {
        (crate::i18n::UiLanguage::En, true) => {
            "White tick · time left      Amber tick · keep unused"
        }
        (crate::i18n::UiLanguage::En, false) => "White tick · fraction of time until reset",
        (_, true) => "흰 눈금  초기화까지 남은 시간 비율     주황 눈금  남겨 둘 양",
        (_, false) => "흰 눈금은 초기화까지 남은 시간의 비율입니다.",
    }
}
fn usage_tooltip(
    binding: Option<&WindowMetric>,
    windows: &[WindowMetric],
    observed: Option<&str>,
    now: DateTime<Utc>,
) -> String {
    let mut lines = Vec::new();
    if let Some(w) = binding {
        if let (Some(used), Some(remaining)) = (w.used, w.remaining) {
            lines.push(crate::i18n::format(
                "{0} 사용량: {1}% 사용, {2}% 남음",
                &[
                    (w.label).to_string(),
                    used.to_string(),
                    remaining.to_string(),
                ],
            ));
        } else {
            lines.push(crate::i18n::static_text("사용량 확인 전").into());
        }
        if let Some(t) = w.reset {
            lines.push(if t <= now {
                crate::i18n::static_text("초기화됨").into()
            } else {
                crate::i18n::format(
                    "{0}에 초기화됩니다.",
                    &[(local_time(t, now, true)).to_string()],
                )
            });
        }
    } else {
        lines.push(crate::i18n::static_text("사용량 확인 전").into());
    }
    for w in windows
        .iter()
        .filter(|w| binding.is_none_or(|b| b.raw.name != w.raw.name))
    {
        if let (Some(used), Some(remaining)) = (w.used, w.remaining) {
            lines.push(crate::i18n::format(
                "{0}: {1}% 사용, {2}% 남음{3}",
                &[
                    (w.label).to_string(),
                    used.to_string(),
                    remaining.to_string(),
                    (w.reset
                        .map(|t| {
                            format!(
                                " · {}",
                                if t <= now {
                                    crate::i18n::static_text("초기화됨").into()
                                } else {
                                    crate::i18n::format(
                                        "{0} 초기화",
                                        &[(local_time(t, now, true)).to_string()],
                                    )
                                }
                            )
                        })
                        .unwrap_or_default())
                    .to_string(),
                ],
            ));
        }
    }
    let observed = observed
        .and_then(timestamp)
        .map(|t| {
            crate::i18n::format(
                " {0} 기준.",
                &[crate::i18n::date_time(&t.with_timezone(&Local), "%H:%M")],
            )
        })
        .unwrap_or_else(|| crate::i18n::static_text(" 기준 시각 확인 전.").into());
    lines.push(crate::i18n::format(
        "각 막대는 해당 사용량 창의 남은 양입니다.{0}",
        &[observed.to_string()],
    ));
    lines.join("\n")
}
pub fn timestamp(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}
/// Calendar comparisons, not a rolling 24-hour interval. Weekdays are tooltip-only.
pub fn calendar_time<T: TimeZone>(at: DateTime<T>, now: DateTime<T>, tooltip: bool) -> String
where
    T::Offset: std::fmt::Display,
{
    if crate::i18n::language() == crate::i18n::UiLanguage::En {
        return at
            .format(if tooltip {
                "%b %-d (%a) %H:%M"
            } else {
                "%b %-d %H:%M"
            })
            .to_string();
    }
    let clock = at.format("%H:%M");
    if at.date_naive() == now.date_naive() {
        return clock.to_string();
    }
    if now.date_naive().succ_opt() == Some(at.date_naive()) {
        return crate::i18n::format("내일 {0}", &[clock.to_string()]);
    }
    if tooltip {
        let day = [
            crate::i18n::static_text("월"),
            crate::i18n::static_text("화"),
            crate::i18n::static_text("수"),
            crate::i18n::static_text("목"),
            crate::i18n::static_text("금"),
            crate::i18n::static_text("토"),
            crate::i18n::static_text("일"),
        ][at.weekday().num_days_from_monday() as usize];
        format!("{}/{}({day}) {clock}", at.month(), at.day())
    } else {
        format!("{}/{} {clock}", at.month(), at.day())
    }
}
fn local_time(at: DateTime<Utc>, now: DateTime<Utc>, tooltip: bool) -> String {
    calendar_time(at.with_timezone(&Local), now.with_timezone(&Local), tooltip)
}
fn reset_label(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if at <= now {
        crate::i18n::static_text("초기화됨").into()
    } else {
        crate::i18n::format("{0} 초기화", &[(local_time(at, now, false)).to_string()])
    }
}
/// Footer uses receipt time of last successful state, never provider observed_at.
pub fn stale_notice(last_success: SystemTime, now: SystemTime) -> Option<String> {
    let age = now.duration_since(last_success).ok()?.as_secs();
    (age > 60).then(|| crate::i18n::format("{0}분 전 정보", &[((age / 60).max(1)).to_string()]))
}
fn truncate_utf16(s: &str, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s.into();
    }
    let mut result = String::new();
    let mut units = 0;
    for c in s.chars() {
        if units + c.len_utf16() > max.saturating_sub(1) {
            break;
        }
        units += c.len_utf16();
        result.push(c);
    }
    if max > 0 {
        result.push('…');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        timestamp("2026-10-18T12:05:00Z").unwrap()
    }
    fn base(id: &str) -> Value {
        json!({"id":id,"provider":"codex","email":format!("{id}@example.test"),"user_state":"active","health":{"kind":"ready"},"source":{"kind":"oauth"},"pool_eligible":true})
    }

    #[test]
    fn r18_subscription_dates_use_display_offset_and_exact_fact_labels() {
        use crate::i18n::{UiLanguage, with_language};
        let now = DateTime::parse_from_rfc3339("2026-11-09T12:00:00+09:00").unwrap();
        for (language, claude, codex) in [
            (UiLanguage::Ko, "구독 시작 10/07", "이용 기간 ~11/11"),
            (
                UiLanguage::En,
                "subscribed since 10/07",
                "access until 11/11",
            ),
        ] {
            with_language(language, || {
                let mut a: Account = serde_json::from_value(base("dates")).unwrap();
                a.provider = "claude".into();
                a.subscription = Some(qb_proto::AdminSubscription::Claude {
                    created_at: "2026-10-06T23:30:00Z".into(),
                });
                assert_eq!(subscription_lines(&a, now), vec![claude]);
                // A different established display offset yields the previous calendar date.
                assert!(subscription_lines(&a, now.to_utc().fixed_offset())[0].ends_with("10/06"));
                a.provider = "codex".into();
                a.subscription = Some(qb_proto::AdminSubscription::Codex {
                    active_start: None,
                    active_until: Some("2026-11-10T23:30:00Z".into()),
                    last_checked: None,
                });
                let lines = subscription_lines(&a, now);
                assert_eq!(lines[0], codex);
                assert_eq!(lines.len(), 2);
                a.provider = "claude".into();
                assert!(
                    subscription_lines(&a, now).is_empty(),
                    "foreign provider facts are never displayed"
                );
            });
        }
    }

    #[test]
    fn r18_codex_freshness_and_period_note_boundaries_are_informational() {
        let now = DateTime::parse_from_rfc3339("2026-11-08T12:00:00Z").unwrap();
        let original = base("dates");
        let baseline = view(vec![original.clone()], 1);
        let before = &codex(&baseline).rows[0];
        for seconds_until in [-1, 0, 1, 3 * 86400, 3 * 86400 + 1] {
            for seconds_since_check in [-1, 0, 7 * 86400, 7 * 86400 + 1, 8 * 86400] {
                let mut input = original.clone();
                input["subscription"] = json!({"provider":"codex","active_start":null,
                    "active_until":(now + chrono::Duration::seconds(seconds_until)).to_rfc3339(),
                    "last_checked":(now - chrono::Duration::seconds(seconds_since_check)).to_rfc3339()});
                let a: Account = serde_json::from_value(input.clone()).unwrap();
                let lines = subscription_lines(&a, now);
                assert_eq!(
                    lines.len(),
                    1 + usize::from(seconds_until > 0 && seconds_until <= 3 * 86400)
                        + usize::from(seconds_since_check > 7 * 86400)
                );
                let projected = view(vec![input], 1);
                let after = &codex(&projected).rows[0];
                assert_eq!(after.state, before.state);
                assert_eq!(after.group, before.group);
                assert_eq!(after.raw.pool_eligible, before.raw.pool_eligible);
                assert_eq!(
                    after.action.as_ref().map(|a| a.kind),
                    before.action.as_ref().map(|a| a.kind)
                );
                assert_eq!(
                    projected.summaries[1].verdict,
                    baseline.summaries[1].verdict
                );
            }
        }
        for subscription in [
            json!({"provider":"codex","active_start":null,"active_until":null,"last_checked":null}),
            json!({"provider":"codex","active_until":"bad-date","last_checked":"bad-date"}),
        ] {
            let mut input = original.clone();
            input["subscription"] = subscription;
            let a: Account = serde_json::from_value(input).unwrap();
            assert!(subscription_lines(&a, now).is_empty());
        }
    }
    fn view(accounts: Vec<Value>, eligible: u64) -> View {
        project(
            &json!({"accounts":accounts,"pools":{"codex":{"eligible":eligible}}}).to_string(),
            now().into(),
        )
        .unwrap()
    }
    fn codex(v: &View) -> &Section {
        &v.sections[1]
    }
    fn actual_row<'a>(view: &'a View, id: &str) -> &'a AccountRow {
        view.sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
            .find(|row| row.raw.id == id)
            .unwrap()
    }

    #[test]
    fn r18_free_claude_plan_is_blocked_with_upgrade_and_usage_recovery() {
        for (language, label, recovery) in [
            (
                crate::i18n::UiLanguage::Ko,
                "Free 요금제 · Claude Code 사용 불가",
                "Claude Code를 지원하는 요금제로 변경한 뒤 사용량을 새로고침하세요.",
            ),
            (
                crate::i18n::UiLanguage::En,
                "Free plan · no Claude Code access",
                "Upgrade to a plan with Claude Code access, then refresh usage.",
            ),
        ] {
            crate::i18n::with_language(language, || {
                let mut account = base("claude-free");
                account["provider"] = json!("claude");
                account["plan"] = json!("free");
                account["pool_eligible"] = json!(false);
                account["health"] = json!({"kind":"plan_without_claude_code"});
                let input =
                    json!({"accounts":[account],"pools":{"claude":{"eligible":0}}}).to_string();
                let view = project(&input, now().into()).unwrap();
                let row = actual_row(&view, "claude-free");
                assert_eq!(row.state, DisplayState::PlanWithoutClaudeCode);
                assert_eq!(row.group, Group::NeedsAction);
                assert_eq!(row.plan.as_deref(), Some("Free"));
                assert_eq!(row.chip.as_ref().unwrap().text, label);
                assert_eq!(row.chip.as_ref().unwrap().tone, Tone::Off);
                assert_eq!(row.reason.as_deref(), Some(recovery));
                assert!(row.menu.show_refresh_usage);
                assert!(!row.menu.show_relogin);
                assert!(row.action.is_none());
                assert_eq!(view.badge, Badge::Normal);
                assert!(view.tray_tooltip.contains(label));
                let legacy = crate::parse_state_at(&input, now().into()).unwrap();
                assert_eq!(legacy[0].health_chip, label);
                assert_eq!(legacy[0].health_tone, crate::Tone::Critical);
                assert!(legacy[0].attention);
            });
        }
    }

    #[test]
    fn credit_guard_signal_without_a_balance_hides_release_but_does_not_claim_one_percent() {
        let mut a = base("a");
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"});
        a["credit_protected"] = json!(true);
        let v = view(vec![a], 0);
        let menu = &actual_row(&v, "a").menu;
        assert!(!menu.show_release_hold);
        assert_eq!(menu.window_lines.last().unwrap(), "유료 크레딧 보호 중");
    }

    #[test]
    fn release_hold_projection_excludes_credit_protected_accounts() {
        for (provider, credits) in [
            ("codex", json!({"has_credits":true})),
            ("codex", json!({"has_credits":false,"balance":0})),
            ("codex", json!(null)),
            ("claude", json!(null)),
        ] {
            for allow_credits in [false, true] {
                let mut a = base("a");
                a["provider"] = json!(provider);
                a["plan"] = json!(if provider == "claude" {
                    "max_5x"
                } else {
                    "plus"
                });
                a["pool_eligible"] = json!(false);
                a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"});
                a["credits"] = credits.clone();
                a["allow_credits"] = json!(allow_credits);
                a["quota_credit_releasable"] = json!(false);
                assert_eq!(
                    actual_row(&view(vec![a.clone()], 0), "a")
                        .menu
                        .show_release_hold,
                    allow_credits || credits["has_credits"] != true,
                    "{provider}/{credits}"
                );
                for health in [
                    json!({"kind":"ready"}),
                    json!({"kind":"needs_relogin"}),
                    json!({"kind":"cooling","reason":"rate_limit","scope":"account"}),
                    json!({"kind":"cooling","reason":"quota","scope":"model"}),
                ] {
                    a["health"] = health;
                    let projected = view(vec![a.clone()], 0);
                    let row = actual_row(&projected, "a");
                    assert_eq!(row.raw.provider, provider);
                    assert_eq!(row.raw.health.kind, a["health"]["kind"].as_str().unwrap());
                    assert!(!row.menu.show_release_hold);
                    assert_eq!(
                        row.excluded_reason.is_some(),
                        row.raw.health.kind == "needs_relogin"
                    );
                }
            }
        }
    }
    fn summary(v: &View) -> &Summary {
        &v.summaries[1]
    }
    fn window(name: &str, used: f64, reset: &str) -> Value {
        json!({"name":name,"used_pct":used,"reset_at":reset})
    }

    #[test]
    fn pending_reset_keeps_only_the_last_confirmed_amount() {
        let mut a = base("a");
        a["windows"] = json!([{"name":"7d","used_pct":80.,"reset_pending":true,
            "reset_at":now() + chrono::Duration::hours(4)}]);
        let v = view(vec![a], 1);
        let row = &codex(&v).rows[0];
        let w = &row.windows[0];
        assert!(w.reset_pending());
        assert_eq!(w.remaining, Some(20));
        assert!(w.pace_remaining(now()).is_none());
        assert!(matches!(
            w.reset_text.as_deref(),
            Some("Checking reset" | "초기화 확인 중")
        ));
    }

    #[test]
    fn empty_unknown_and_invalid_input() {
        let v = project(r#"{"future":{"anything":true}}"#, now().into()).unwrap();
        assert!(v.empty && v.sections.is_empty() && v.summaries.is_empty());
        assert!(v.raw.extra.contains_key("future"));
        assert!(project("{", now().into()).is_err());
        let mut a = base("a");
        a["future"] = json!({"kind":"not-ui-text"});
        a["plan"] = json!("future-plan");
        a["windows"] =
            json!([{"name":"future-model","scope":"model:new","used_pct":99,"surprise":1}]);
        let v = view(vec![a], 1);
        let r = &codex(&v).rows[0];
        assert!(r.raw.extra.contains_key("future"));
        assert!(r.plan.is_none());
        assert!(r.usage.as_ref().unwrap().binding.is_none());
        assert!(!r.accessible_name.contains("not-ui-text"));
        assert_eq!(r.windows[0].raw.extra["surprise"], 1);
        assert_eq!(v.summaries[0].verdict, Verdict::NoAccounts);
    }
    #[test]
    fn nullable_pool_metadata_keeps_accounts_with_an_unknown_verdict() {
        for pools in [Value::Null, json!({"codex":null})] {
            let v = project(
                &json!({"accounts":[base("kept")],"pools":pools}).to_string(),
                now().into(),
            )
            .unwrap();
            assert_eq!(codex(&v).rows.len(), 1);
            assert_eq!(v.summaries[1].verdict, Verdict::Unknown);
            assert_eq!(v.badge, Badge::Normal);
        }
    }
    #[test]
    fn plans_are_provider_specific() {
        for (provider, raw, label) in [
            ("claude", "pro", "Pro"),
            ("claude", "max", "Max"),
            ("claude", "max_5x", "Max (5×)"),
            ("claude", "max_20x", "Ultra (10×)"),
            ("codex", "free", "Free"),
            ("codex", "plus", "Plus"),
            ("codex", "pro", "Pro (More)"),
            ("codex", "prolite", "Pro"),
            ("codex", "promax", "Pro (Max)"),
            ("codex", "team", "Team"),
            ("codex", "business", "Business"),
            ("codex", "enterprise", "Enterprise"),
        ] {
            assert_eq!(plan_label(provider, Some(raw)), Some(label));
        }
        assert_eq!(plan_label("claude", Some("plus")), None);
        assert_eq!(plan_label("claude", Some("ultra")), None);
        assert_eq!(plan_label("codex", Some("max")), None);
        assert_eq!(plan_label("codex", None), None);
    }
    #[test]
    fn names_collide_only_within_provider_and_labels_win() {
        let mut a = base("one");
        a["email"] = json!("same@one.test");
        let mut b = base("two");
        b["email"] = json!("same@two.test");
        let mut c = base("three");
        c["email"] = json!("same@three.test");
        c["provider"] = json!("claude");
        let v = view(vec![a.clone(), b, c], 1);
        assert_eq!(codex(&v).rows[0].name, "same@one.test");
        assert_eq!(v.sections[0].rows[0].name, "same");
        a["label"] = json!("Chosen\nname");
        let v = view(vec![a], 1);
        assert_eq!(codex(&v).rows[0].name, "Chosenname");
        let mut a = base("a");
        a["email"] = Value::Null;
        let v = view(vec![a], 1);
        assert_eq!(codex(&v).rows[0].name, "이름 없는 계정");
    }
    #[test]
    fn generated_email_labels_are_unset_but_real_organisation_and_custom_names_stay() {
        for label in ["same@one.test", "same@one.test's Organization"] {
            let mut a = base("one");
            a["email"] = json!("same@one.test");
            a["label"] = json!(label);
            let projected = view(vec![a.clone()], 1);
            assert_eq!(codex(&projected).rows[0].name, "same");
            let mut b = base("two");
            b["email"] = json!("same@two.test");
            let projected = view(vec![a, b], 1);
            assert_eq!(codex(&projected).rows[0].name, "same@one.test");
        }
        for label in ["My team", "same@one.test's Organization Custom"] {
            let mut a = base("one");
            a["email"] = json!("same@one.test");
            a["label"] = json!(label);
            assert_eq!(codex(&view(vec![a], 1)).rows[0].name, label);
        }
    }
    #[test]
    fn conflicting_codex_duration_does_not_duplicate_verified_labels_or_pace() {
        let reset = "2026-10-22T00:00:00Z";
        for (explicit, slot) in [("7d", "secondary"), ("5h", "primary")] {
            let entries = [window(explicit, 100., reset), window(slot, 10., reset)];
            for order in [[0, 1], [1, 0]] {
                let mut a = base("a");
                a["windows"] = json!([entries[order[0]], entries[order[1]]]);
                let v = view(vec![a], 1);
                let lines = &codex(&v).rows[0].usage.as_ref().unwrap().lines;
                assert_eq!(lines.len(), 2);
                let known = &lines
                    .iter()
                    .find(|l| l.window.raw.name == explicit)
                    .unwrap()
                    .window;
                let partial = &lines
                    .iter()
                    .find(|l| l.window.raw.name == slot)
                    .unwrap()
                    .window;
                assert_eq!(known.remaining, Some(0));
                assert_eq!(known.label, window_label(explicit));
                assert!(known.span_ms().is_some());
                assert_eq!(partial.remaining, Some(90));
                assert_ne!(partial.label, known.label);
                assert!(partial.span_ms().is_none());
            }
        }
    }
    #[test]
    fn every_known_account_window_is_displayed_but_binding_still_uses_limit() {
        let mut a = base("a");
        a["windows"] = json!([
            window("5h", 62.0, "2026-10-19T00:00:00Z"),
            window("7d", 62.0, "2026-10-22T00:00:00Z"),
            window("7d_oi", 100.0, "2026-10-23T00:00:00Z"),
            window("seven_day_opus", 100.0, "2026-10-24T00:00:00Z")
        ]);
        let v = view(vec![a.clone()], 1);
        let u = codex(&v).rows[0].usage.as_ref().unwrap();
        assert_eq!(u.binding.as_ref().unwrap().raw.name, "7d");
        assert_eq!(
            u.lines
                .iter()
                .map(|l| l.window.raw.name.as_str())
                .collect::<Vec<_>>(),
            ["5h", "7d"]
        );
        assert!(u.tooltip.contains("62% 사용, 38% 남음"));
        assert!(u.tooltip.contains("Opus 주간"));
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"});
        a["quota_cooling"] = json!({"window":"5h","reset_at":"2026-10-20T01:00:00Z","started_at":"2026-10-18T12:00:00Z"});
        let v = view(vec![a.clone()], 0);
        let w = codex(&v).rows[0]
            .usage
            .as_ref()
            .unwrap()
            .binding
            .as_ref()
            .unwrap();
        assert_eq!(w.raw.name, "5h");
        assert_eq!(w.reset, timestamp("2026-10-20T01:00:00Z"));
        let row = &codex(&v).rows[0];
        let usage = row.usage.as_ref().unwrap();
        let first = &usage.lines[0].window;
        assert_eq!(first.reset, w.reset);
        assert_eq!(first.reset_text, w.reset_text);
        assert!(
            row.accessible_name
                .contains(first.reset_text.as_deref().unwrap())
        );
        assert!(
            usage
                .tooltip
                .contains(&local_time(w.reset.unwrap(), now(), true))
        );
        assert_eq!(usage.lines[1].window.raw.name, "7d");
        assert_eq!(
            usage.lines[1].window.reset,
            timestamp("2026-10-22T00:00:00Z")
        );
        a["quota_cooling"]["window"] = json!("7d_oi");
        let v = view(vec![a], 0);
        assert!(codex(&v).rows[0].usage.as_ref().unwrap().binding.is_none());
    }
    #[test]
    fn account_windows_render_in_duration_order_and_free_has_one_thirty_day_line() {
        let mut claude = base("claude");
        claude["provider"] = json!("claude");
        claude["windows"] = json!([
            window("7d", 25., "2026-10-26T00:00:00Z"),
            window("5h", 75., "2026-10-21T20:00:00Z")
        ]);
        let mut plus = base("plus");
        plus["windows"] = claude["windows"].clone();
        let mut free = base("free");
        free["plan"] = json!("free");
        free["windows"] = json!([window("43200m", 40., "2026-11-20T00:00:00Z")]);
        let v = view(vec![claude, plus, free], 3);
        for row in [&v.sections[0].rows[0], &codex(&v).rows[1]] {
            let usage = row.usage.as_ref().unwrap();
            assert_eq!(
                usage
                    .lines
                    .iter()
                    .map(|l| l.window.label.as_str())
                    .collect::<Vec<_>>(),
                ["5시간", "주간"]
            );
            assert_eq!(usage.binding.as_ref().unwrap().raw.name, "5h");
        }
        let free = codex(&v).rows.iter().find(|r| r.raw.id == "free").unwrap();
        let usage = free.usage.as_ref().unwrap();
        assert_eq!(usage.lines.len(), 1);
        assert_eq!(usage.lines[0].window.label, "30일");
        assert_eq!(usage.binding.as_ref().unwrap().raw.name, "43200m");
    }
    #[test]
    fn pace_uses_each_reset_and_duration_independently_of_consumption() {
        for provider in ["codex", "claude"] {
            let mut a = base("pace");
            a["provider"] = json!(provider);
            a["windows"] = json!([
                window("5h", 65., "2026-10-18T14:05:00Z"),
                window("7d", 20., "2026-10-21T12:05:00Z"),
                window("43200m", 0., "2026-11-02T12:05:00Z"),
                window("7d_sonnet", 100., "2026-10-20T12:05:00Z"),
            ]);
            let v = view(vec![a], 1);
            let windows = &actual_row(&v, "pace").windows;
            let at = |name: &str, time| {
                windows
                    .iter()
                    .find(|w| w.raw.name == name)
                    .unwrap()
                    .pace_remaining(time)
            };
            assert_eq!(at("5h", now()), Some(0.4));
            assert_eq!(at("5h", now() + chrono::Duration::hours(1)), Some(0.2));
            assert_eq!(at("7d", now()), Some(3. / 7.));
            assert_eq!(at("43200m", now()), Some(0.5));
            assert_eq!(at("7d_sonnet", now()), Some(2. / 7.));
            assert_eq!(at("5h", now() + chrono::Duration::hours(2)), None);
            assert_eq!(at("5h", now() - chrono::Duration::hours(4)), None);
        }
    }

    #[test]
    fn claude_credit_deadline_tracks_only_the_granted_window_even_before_limit() {
        let mut a = base("claude-tip");
        a["provider"] = json!("claude");
        a["windows"] = json!([
            window("5h", 30., "2026-10-18T14:05:00Z"),
            window("7d", 50., "2026-10-21T12:05:00Z")
        ]);
        let at = "2026-10-18T13:05:00Z";
        a["reset_credits"] = json!({"state":"fresh","observed_at":now().to_rfc3339(),"available_count":2,
            "grants":[{"id":"test","status":"available","reset_type":"claude_rate_limits","expires_at":{"type":"at","at":at}}],
            "claude":{"eligible":true,"exhausted":[],"grants":[{"id":"test","label":"Weekly","resets_left":2,
                "ends_at":at,"clears":["seven_day"],"blocking":[],"paused":false,"usable_now":false,
                "use_requires_limit":true,"gives_back_weekly":true,"percent_used":{}}]}});
        let v = view(vec![a], 1);
        let row = actual_row(&v, "claude-tip");
        assert!(row.credit_paces(&row.windows[0], now()).is_empty());
        let weekly = row.credit_paces(&row.windows[1], now());
        assert_eq!(weekly.len(), 1);
        assert_eq!(weekly[0].fraction, 1. / 97.);
        assert!(
            row.credit_paces(&row.windows[1], now() + chrono::Duration::hours(1))
                .is_empty()
        );
    }

    #[test]
    fn unknown_meter_and_authoritative_missing_meter() {
        let mut a = base("a");
        a["windows"] = json!([{"name":"5h","used_pct":null,"reset_at":"bad-time"}]);
        let v = view(vec![a.clone()], 1);
        assert_eq!(
            codex(&v).rows[0].usage.as_ref().unwrap().text,
            "사용량 확인 전"
        );
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"});
        a["quota_cooling"] = json!({"window":"7d","reset_at":"2026-10-22T00:00:00Z"});
        let v = view(vec![a], 0);
        let w = codex(&v).rows[0]
            .usage
            .as_ref()
            .unwrap()
            .binding
            .as_ref()
            .unwrap();
        assert_eq!(w.raw.name, "7d");
        assert_eq!(w.remaining, None);
        assert!(w.reset.is_some());
    }
    #[test]
    fn percent_clamping_rounding_and_bar_thresholds() {
        for (used, remaining, tone) in [
            (-1., 100, BarTone::Ok),
            (0., 100, BarTone::Ok),
            (69.5, 30, BarTone::Ok),
            (70.6, 29, BarTone::Low),
            (90., 10, BarTone::Low),
            (90.5, 9, BarTone::Critical),
            (140., 0, BarTone::Limit),
        ] {
            let mut a = base("a");
            a["windows"] = json!([window("5h", used, "2026-10-22T00:00:00Z")]);
            let v = view(vec![a], 1);
            let u = codex(&v).rows[0].usage.as_ref().unwrap();
            assert_eq!(u.binding.as_ref().unwrap().remaining, Some(remaining));
            assert_eq!(u.lines[0].bar_tone, tone);
        }
        assert_eq!(window_label("10080m"), "7일");
        assert_eq!(window_label("300m"), "300분");
    }
    #[test]
    fn drain_is_visible_with_recent_activity_and_preserves_the_primary_warning() {
        use crate::i18n::{UiLanguage, with_language};
        for (lang, label, explanation) in [
            (UiLanguage::Ko, "새 대화 안 받음", "이미 연결된 대화"),
            (UiLanguage::En, "New chats off", "Only existing"),
        ] {
            with_language(lang, || {
                for provider in ["codex", "claude"] {
                    let mut a = base("work");
                    a["provider"] = json!(provider);
                    a["plan"] = json!("pro");
                    a["bound_sessions"] = json!(13);
                    for n in [0, 7] {
                        a["active_sessions"] = json!(n);
                        a["drain"] = json!(false);
                        let on = view(vec![a.clone()], 1);
                        let normal = actual_row(&on, "work");
                        assert!(!normal.accessible_name.contains(label));
                        a["drain"] = json!(true);
                        let off = view(vec![a.clone()], 0);
                        let r = actual_row(&off, "work");
                        assert_eq!(r.group, normal.group);
                        assert_eq!(r.chip.as_ref().unwrap().text, label);
                        assert!(r.intake_note.is_none());
                        assert_eq!(r.accessible_name.matches(label).count(), 1);
                        let tip = r.chip_tooltip.as_deref().unwrap();
                        assert!(tip.contains(explanation));
                        assert!(r.accessible_name.contains(&tip.replace('\n', ", ")));
                        if n > 0 {
                            assert!(tip.contains('7') && tip.contains("13"));
                        }
                    }
                    a["reserve_blocked"] = json!(true);
                    a["reserve_5h"] = json!(20);
                    let blocked = view(vec![a.clone()], 0);
                    let r = actual_row(&blocked, "work");
                    assert_eq!(r.chip.as_ref().unwrap().tone, Tone::Warn);
                    assert_eq!(r.intake_note.as_deref(), Some(label));
                    assert!(r.drain_hint().is_none());
                    assert_eq!(r.accessible_name.matches(label).count(), 1);
                    assert!(
                        !r.chip_tooltip
                            .as_deref()
                            .unwrap_or("")
                            .contains(explanation)
                    );
                    a["user_state"] = json!("paused");
                    let paused = view(vec![a], 0);
                    let r = actual_row(&paused, "work");
                    assert_eq!(r.state, DisplayState::Paused);
                    assert!(r.intake_note.is_none() && !r.accessible_name.contains(label));
                }
            });
        }
    }

    /// tray-reserve-display: the reserve chip covers every usable-looking row
    /// (tray-v2 §6.2 rows 10-12, including a draining account) and never
    /// hides an error, credit, pause or limit chip (rows 1-9).
    #[test]
    fn d41_reserve_chip_follows_the_chip_priority() {
        const RESERVE: &str = "남겨 둘 양에 도달";
        let chip_of = |edit: &dyn Fn(&mut Value)| {
            let mut a = base("a");
            a["windows"] = json!([window("5h", 75., "2026-10-22T00:00:00Z")]);
            a["reserve_5h"] = json!(30);
            a["reserve_blocked"] = json!(true);
            edit(&mut a);
            let v = view(vec![a], 0);
            actual_row(&v, "a").chip.as_ref().map(|c| c.text.clone())
        };
        // Rows 10, 11 and 12: the reserve chip.
        for (name, edit) in [
            (
                "in use",
                &(|a: &mut Value| a["active_sessions"] = json!(2)) as &dyn Fn(&mut Value),
            ),
            ("draining", &|a: &mut Value| a["drain"] = json!(true)),
            ("ready", &|_: &mut Value| {}),
        ] {
            assert_eq!(chip_of(edit).as_deref(), Some(RESERVE), "{name}");
        }
        // Rows 1-9 keep their own chip.
        for (name, edit) in [
            (
                "relogin",
                &(|a: &mut Value| a["health"] = json!({"kind":"needs_relogin"}))
                    as &dyn Fn(&mut Value),
            ),
            (
                "limit",
                &|a: &mut Value| {
                    a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"})
                },
            ),
            ("credits", &|a: &mut Value| {
                a["credits_in_use"] = json!(true)
            }),
            ("paused", &|a: &mut Value| a["user_state"] = json!("paused")),
        ] {
            let chip = chip_of(edit);
            assert!(
                chip.is_some() && chip.as_deref() != Some(RESERVE),
                "{name}: {chip:?}"
            );
        }
    }
    #[test]
    fn d41_reserve_held_accounts_are_not_counted_as_usable() {
        // 12-23 실제 상태: 한 계정은 35%가 남았지만 50%를 남기도록 되어 있고
        // 다른 계정은 다 썼다. 코어는 앞 계정의 `pool_eligible`을 false로 주면서
        // 풀 합계에는 센다.
        let mut held = base("held");
        held["pool_eligible"] = json!(false);
        held["windows"] = json!([window("7d", 65., "2026-10-25T00:00:00Z")]);
        held["reserve_7d"] = json!(50);
        held["reserve_blocked"] = json!(true);
        let mut spent = base("spent");
        spent["pool_eligible"] = json!(false);
        spent["health"] = json!({"kind":"cooling","scope":"account","reason":"quota",
            "until":"2026-10-26T00:00:00Z"});
        let v = view(vec![held.clone(), spent.clone()], 1);
        let s = summary(&v);
        assert_eq!((s.verdict, s.eligible), (Verdict::Unavailable, Some(0)));
        let first = timestamp("2026-10-25T00:00:00Z");
        assert_eq!(s.earliest_until, first);
        let outlook = s.outlook.as_ref().unwrap();
        assert_eq!(
            (outlook.usable, outlook.earliest_recovery),
            (Some(0), first)
        );

        // 쓸 수 있는 계정이 하나 더 있으면 그 계정만 센다.
        let v = view(vec![held.clone(), spent.clone(), base("free")], 2);
        let s = summary(&v);
        assert_eq!((s.verdict, s.eligible), (Verdict::Available, Some(1)));

        // 100%를 남기면 초기화되어도 돌아오지 않는다.
        held["reserve_7d"] = json!(100);
        let v = view(vec![held, spent], 1);
        assert_eq!(
            summary(&v).earliest_until,
            timestamp("2026-10-26T00:00:00Z")
        );
    }
    /// D41/F: a reserve-blocked account shows why QB refuses it, marks the
    /// reserve floor on the protected bar and colours the bar low at the floor.
    #[test]
    fn d41_reserve_blocked_row_shows_chip_floor_and_low_bar() {
        let mut a = base("a");
        a["windows"] = json!([
            window("5h", 65., "2026-10-22T00:00:00Z"),
            window("7d", 40., "2026-10-25T00:00:00Z")
        ]);
        // 35% left is Ok without a reserve; a 40% reserve makes it Low.
        a["reserve_5h"] = json!(40);
        a["reserve_blocked"] = json!(true);
        let v = view(vec![a.clone()], 0);
        let row = &codex(&v).rows[0];
        assert!(row.accessible_name.contains("5시간 40%"));
        assert!(row.accessible_name.contains("35% 남음"));
        let chip = row.chip.as_ref().expect("reserve chip");
        assert_eq!(chip.text, "남겨 둘 양에 도달");
        assert_eq!(chip.tone, Tone::Warn);
        assert_eq!(
            row.subscription_lines,
            ["새 요청 안 받음 · 남겨 둘 양  5시간 40%"]
        );
        assert!(row.accessible_name.contains("새 요청 안 받음"));
        let lines = &row.usage.as_ref().unwrap().lines;
        let five = lines.iter().find(|l| l.window.raw.name == "5h").unwrap();
        let week = lines.iter().find(|l| l.window.raw.name == "7d").unwrap();
        assert_eq!(
            (five.reserve_floor, five.bar_tone),
            (Some(40), BarTone::Low)
        );
        assert_eq!((week.reserve_floor, week.bar_tone), (None, BarTone::Ok));
        // Without the block or the reserve the row is unchanged.
        a["reserve_blocked"] = json!(false);
        a["reserve_5h"] = json!(0);
        a["windows"] = json!([window("5h", 69., "2026-10-22T00:00:00Z")]);
        let v = view(vec![a], 1);
        let row = &codex(&v).rows[0];
        assert!(
            row.chip
                .as_ref()
                .is_none_or(|c| c.text != "남겨 둘 양에 도달")
        );
        let line = &row.usage.as_ref().unwrap().lines[0];
        assert_eq!((line.reserve_floor, line.bar_tone), (None, BarTone::Ok));
    }
    #[test]
    fn row_priority_and_color_semantics() {
        for (reason, state, tone, button) in [
            ("link_stale", DisplayState::LinkStale, Tone::Bad, None),
            (
                "store_error",
                DisplayState::StoreError,
                Tone::Bad,
                Some(ActionKind::OpenLogs),
            ),
            ("payment", DisplayState::Payment, Tone::Bad, None),
            ("permission", DisplayState::Permission, Tone::Bad, None),
        ] {
            let mut a = base("a");
            a["credits_in_use"] = json!(true);
            a["health"] = json!({"kind":"cooling","reason":reason,"scope":"account"});
            let v = view(vec![a], 0);
            let r = actual_row(&v, "a");
            assert_eq!(r.state, state);
            assert_eq!(r.chip.as_ref().unwrap().tone, tone);
            assert_eq!(r.action.as_ref().map(|a| a.kind), button);
            assert_eq!(summary(&v).todo, 1);
        }
        let mut a = base("a");
        a["health"] = json!({"kind":"needs_relogin"});
        a["credits_in_use"] = json!(true);
        a["user_state"] = json!("paused");
        let v = view(vec![a.clone()], 0);
        let r = actual_row(&v, "a");
        assert_eq!(r.state, DisplayState::Paused);
        assert!(r.usage.is_none());
        assert!(r.action.is_none());
        assert_eq!(r.chip.as_ref().unwrap().tone, Tone::Off);
        assert_eq!(summary(&v).todo, 0);
        a["user_state"] = json!("active");
        a["source"] = json!({"kind":"cpa","mode":"linked"});
        let v = view(vec![a], 0);
        assert!(actual_row(&v, "a").action.is_none());
        for (user, credits, reason, sessions, drain, state, tone) in [
            (
                "paused",
                true,
                "quota",
                4,
                true,
                DisplayState::Paused,
                Some(Tone::Off),
            ),
            (
                "paused",
                false,
                "quota",
                4,
                true,
                DisplayState::Paused,
                Some(Tone::Off),
            ),
            (
                "active",
                false,
                "quota",
                4,
                true,
                DisplayState::Quota,
                Some(Tone::Limit),
            ),
            (
                "active",
                false,
                "auth",
                4,
                true,
                DisplayState::Auth,
                Some(Tone::Off),
            ),
            (
                "active",
                false,
                "rate",
                4,
                true,
                DisplayState::InUse,
                Some(Tone::Use),
            ),
            (
                "active",
                false,
                "rate",
                0,
                true,
                DisplayState::Drain,
                Some(Tone::Off),
            ),
            ("active", false, "rate", 0, false, DisplayState::Ready, None),
        ] {
            let mut a = base("a");
            a["user_state"] = json!(user);
            a["credits_in_use"] = json!(credits);
            a["active_sessions"] = json!(sessions);
            a["drain"] = json!(drain);
            a["health"] = json!({"kind":"cooling","reason":reason,"scope":"account"});
            let v = view(vec![a], 1);
            let r = actual_row(&v, "a");
            assert_eq!(r.state, state);
            assert_eq!(r.chip.as_ref().map(|c| c.tone), tone);
        }
    }
    #[test]
    fn model_cooling_does_not_create_chip_or_bind() {
        let mut a = base("a");
        a["health"] = json!({"kind":"cooling","reason":"permission","scope":"model:opus"});
        let v = view(vec![a], 1);
        let r = &codex(&v).rows[0];
        assert!(r.chip.is_none());
        assert!(
            r.menu
                .model_cooling_line
                .as_ref()
                .unwrap()
                .contains("사용 제한")
        );
        assert_eq!(summary(&v).todo, 0);
    }
    #[test]
    fn model_quota_is_distinct_from_account_quota_and_remains_available() {
        let mut account = base("model-quota");
        account["pool_eligible"] = json!(true);
        account["health"] =
            json!({"kind":"cooling","reason":"quota","scope":"model:claude-fable-5-2"});
        let projected = view(vec![account.clone()], 1);
        let row = actual_row(&projected, "model-quota");
        assert_eq!(row.group, Group::Ready);
        assert_eq!(row.chip.as_ref().unwrap().text, "Fable 한도 도달");
        assert!(row.reason.as_ref().unwrap().contains("Fable"));
        assert!(row.reason.as_ref().unwrap().contains("다른 모델 사용 가능"));
        assert_eq!(summary(&projected).verdict, Verdict::Available);
        assert_eq!(summary(&projected).todo, 0);
        account["pool_eligible"] = json!(false);
        let unavailable = view(vec![account.clone()], 0);
        assert!(
            actual_row(&unavailable, "model-quota")
                .reason
                .as_ref()
                .unwrap()
                .contains("해당 모델만 제한")
        );
        account["health"]["scope"] = json!("account");
        let projected = view(vec![account.clone()], 0);
        let row = actual_row(&projected, "model-quota");
        assert_eq!(row.group, Group::Waiting);
        assert_eq!(row.chip.as_ref().unwrap().text, "계정 한도 도달");
        account["health"]["scope"] = json!("model:claude-fable-5-2");
        account["user_state"] = json!("paused");
        let projected = view(vec![account], 0);
        assert_eq!(
            actual_row(&projected, "model-quota").state,
            DisplayState::Paused
        );
        assert_eq!(
            actual_row(&projected, "model-quota")
                .chip
                .as_ref()
                .unwrap()
                .text,
            "일시정지"
        );
    }
    #[test]
    fn cached_model_quota_has_a_separate_meter_and_never_labels_account_exhausted() {
        let mut account = base("3030");
        account["provider"] = json!("claude");
        account["windows"] = json!([
            {"name":"7d","used_pct":65.,"status":"allowed","reset_at":"2099-01-01T00:00:00Z"},
            {"name":"7d_oi","used_pct":100.,"status":"rejected","reset_at":"2099-01-01T00:00:00Z"}
        ]);
        let projected = view(vec![account.clone()], 0);
        let row = actual_row(&projected, "3030");
        assert_eq!(row.group, Group::Ready);
        assert_eq!(row.chip.as_ref().unwrap().text, "일부 모델 한도");
        let usage = row.usage.as_ref().unwrap();
        assert_eq!(usage.binding.as_ref().unwrap().raw.name, "7d");
        assert_eq!(usage.lines.len(), 2);
        assert_eq!(usage.lines[0].window.remaining, Some(35));
        assert_eq!(usage.lines[1].window.remaining, Some(0));
        assert_eq!(usage.lines[1].window.label, "모델 주간");
        let legacy: crate::Account = serde_json::from_value(account.clone()).unwrap();
        assert_eq!(crate::health_chip(&legacy, now().into()), "일부 모델 한도");
        account["health"] =
            json!({"kind":"cooling","reason":"quota","scope":"model:claude-fable-5-2"});
        let projected = view(vec![account.clone()], 0);
        let row = actual_row(&projected, "3030");
        assert_eq!(row.chip.as_ref().unwrap().text, "Fable 한도 도달");
        assert_eq!(
            row.usage.as_ref().unwrap().lines[1].window.label,
            "Fable 주간"
        );
        let legacy: crate::Account = serde_json::from_value(account.clone()).unwrap();
        assert_eq!(crate::health_chip(&legacy, now().into()), "Fable 한도 도달");
        account["health"]["scope"] = json!("account");
        let projected = view(vec![account.clone()], 0);
        assert_eq!(
            actual_row(&projected, "3030").chip.as_ref().unwrap().text,
            "계정 한도 도달"
        );
        account["health"] = json!({"kind":"ready"});
        account["windows"][1]["reset_at"] = json!("2000-01-01T00:00:00Z");
        let projected = view(vec![account], 0);
        assert!(actual_row(&projected, "3030").chip.is_none());
    }
    #[test]
    fn authoritative_pools_and_nonvacuous_credits() {
        let mut a = base("a");
        a["windows"] = json!([window("5h", 100., "2026-10-19T00:00:00Z")]);
        a["allow_credits"] = json!(true);
        a["credits_in_use"] = json!(false);
        let v = view(vec![a.clone()], 1);
        assert_eq!(summary(&v).verdict, Verdict::Credits);
        assert_eq!(codex(&v).rows[0].state, DisplayState::Ready);
        let mut b = base("b");
        b["drain"] = json!(true);
        b["eligible_for_new_session"] = json!(false);
        let v = view(vec![a.clone(), b], 2);
        assert_eq!(summary(&v).verdict, Verdict::Available);
        assert_eq!(summary(&v).serving_mode, ServingMode::Subscription);
        a.as_object_mut().unwrap().remove("pool_eligible");
        a["eligible_for_new_session"] = json!(true);
        let v = view(vec![a.clone()], 1);
        assert_eq!(summary(&v).verdict, Verdict::Available);
        assert_eq!(summary(&v).serving_mode, ServingMode::Unclassified);
        let v = view(vec![a.clone()], 0);
        assert_eq!(summary(&v).verdict, Verdict::Unavailable);
        assert!(v.note.is_some());
        assert_eq!(v.badge, Badge::Attention);
        let v = project(&json!({"accounts":[a]}).to_string(), now().into()).unwrap();
        assert_eq!(summary(&v).verdict, Verdict::Unknown);
    }
    #[test]
    fn paid_99_percent_summary_uses_observed_reset_without_inventing_credit_use() {
        let mut a = base("a");
        a["allow_credits"] = json!(true);
        a["windows"] = json!([window("5h", 99., "2026-10-22T00:00:00Z")]);
        let v = view(vec![a.clone()], 1);
        assert_eq!(summary(&v).verdict, Verdict::Available);
        a["credits_in_use"] = json!(true);
        let v = view(vec![a], 1);
        assert_eq!(summary(&v).verdict, Verdict::Credits);
        assert_eq!(
            summary(&v).detail,
            format!(
                "{} 한도 초기화",
                local_time(timestamp("2026-10-22T00:00:00Z").unwrap(), now(), false)
            )
        );
    }
    #[test]
    fn credit_pace_uses_real_account_limit_and_keeps_paid_proof_separate() {
        let mut a = base("a");
        a["credits"] = json!({"balance":54888.03});
        a["allow_credits"] = json!(true);
        a["credits_in_use"] = json!(false);
        a["recent_credits_per_hour"] = json!(2450.3);
        for (name, used, reset, active) in [
            ("7d", 100., "2026-10-19T00:00:00Z", true),
            ("5h", 100., "2026-10-19T00:00:00Z", true),
            ("7d", 99.8, "2026-10-19T00:00:00Z", false),
            ("7d_oi", 100., "2026-10-19T00:00:00Z", false),
            ("7d", 100., "2026-10-18T12:05:00Z", false),
        ] {
            a["windows"] = json!([window(name, used, reset)]);
            let v = view(vec![a.clone()], 1);
            let line = codex(&v).rows[0].credits.as_ref().unwrap();
            assert_eq!(
                line.text
                    .contains("크레딧 사용 중 · 잔액 54,888 · 시간당 2,450 차감"),
                active
            );
            assert!(!line.actually_serving);
        }
        a["windows"] = json!([window("7d", 100., "2026-10-19T00:00:00Z")]);
        a["recent_credits_per_hour"] = json!(null);
        let text = |a: &Value| {
            credits_line(&serde_json::from_value(a.clone()).unwrap(), now())
                .unwrap()
                .text
        };
        assert!(text(&a).ends_with("속도 측정 중"));
        a["allow_credits"] = json!(false);
        assert!(text(&a).ends_with("사용 안 함"));
        a["allow_credits"] = json!(true);
        a["user_state"] = json!("paused");
        assert!(!text(&a).contains("사용 중"));
    }

    #[test]
    fn actual_spending_requires_core_flag() {
        let mut a = base("a");
        a["allow_credits"] = json!(true);
        a["credits"] = json!({"has_credits":true,"balance":19395.23,"serving":true});
        let v = view(vec![a.clone()], 1);
        assert_eq!(codex(&v).rows[0].state, DisplayState::Ready);
        assert!(!codex(&v).rows[0].credits.as_ref().unwrap().actually_serving);
        a["credits_in_use"] = json!(false);
        let v = view(vec![a.clone()], 1);
        assert!(!codex(&v).rows[0].credits.as_ref().unwrap().actually_serving);
        a["credits_in_use"] = json!(true);
        let v = view(vec![a], 1);
        let r = &codex(&v).rows[0];
        assert_eq!(r.state, DisplayState::Credits);
        assert_eq!(r.action.as_ref().unwrap().kind, ActionKind::DisableCredits);
        assert!(r.action.as_ref().unwrap().confirmation.is_none());
    }
    #[test]
    fn credits_confirmation_distinguishes_absent_unknown_and_available_balance() {
        for (credits, expected) in [
            (json!({"has_credits":false,"balance":null}), "없음"),
            (json!({"has_credits":null,"balance":null}), "확인 전"),
            (json!({"has_credits":true,"balance":null}), "있음"),
            (json!({"has_credits":false,"balance":0}), "없음"),
            (json!({"has_credits":false,"balance":12}), "없음"),
        ] {
            let mut a = base("a");
            a["credits"] = credits;
            let v = view(vec![a], 1);
            let confirmation = codex(&v).rows[0]
                .menu
                .credits_enable_confirmation
                .as_ref()
                .unwrap();
            assert!(confirmation.body.contains(&format!("현재 잔액 {expected}")));
            assert!(confirmation.body.contains("잔액이 있을 때"));
            assert!(confirmation.body.contains("사용을 허용"));
        }
    }
    #[test]
    fn credit_lines_exact_floor_unlimited_and_every_enable_confirmation() {
        let mut a = base("a");
        a["credits"] = json!({"has_credits":true,"balance":19395.23});
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account"});
        a["quota_credit_releasable"] = json!(true);
        let v = view(vec![a.clone()], 0);
        let r = &codex(&v).rows[0];
        let c = r.credits.as_ref().unwrap();
        assert_eq!(c.amount, "19,395");
        assert_eq!(c.exact_amount, "19,395.23");
        assert!(c.text.contains("사용 안 함"));
        assert!(c.tooltip.contains("19,395.23"));
        assert_eq!(r.menu.credits_line.as_deref(), Some("크레딧 19,395.23"));
        let confirmation = r.action.as_ref().unwrap().confirmation.as_ref().unwrap();
        assert_eq!(confirmation.title, "유료 크레딧 사용");
        assert_eq!(confirmation.confirm, "크레딧 사용");
        assert!(confirmation.body.contains("잔액 19,395"));
        assert!(r.menu.credits_enable_confirmation.is_some());
        let mut hard = a.clone();
        hard["quota_credit_releasable"] = json!(false);
        let hard_view = view(vec![hard], 0);
        assert!(codex(&hard_view).rows[0].action.is_none());
        assert!(
            codex(&hard_view).rows[0]
                .menu
                .credits_enable_confirmation
                .is_some()
        );
        let again = view(vec![a.clone()], 0);
        assert!(
            codex(&again).rows[0]
                .action
                .as_ref()
                .unwrap()
                .confirmation
                .is_some()
        );
        let v = view(vec![a.clone()], 1);
        assert!(codex(&v).rows[0].action.is_none());
        assert!(codex(&v).rows[0].menu.credits_enable_confirmation.is_some());
        a["allow_credits"] = json!(true);
        let v = view(vec![a.clone()], 0);
        assert!(codex(&v).rows[0].action.is_none());
        assert!(
            codex(&v).rows[0]
                .credits
                .as_ref()
                .unwrap()
                .text
                .ends_with("한도 도달 시 사용")
        );
        a["credits"] = json!({"unlimited":true});
        let v = view(vec![a.clone()], 1);
        assert_eq!(codex(&v).rows[0].credits.as_ref().unwrap().amount, "무제한");
        a["credits"] = json!({"has_credits":true});
        let v = view(vec![a.clone()], 1);
        assert_eq!(codex(&v).rows[0].credits.as_ref().unwrap().amount, "있음");
        a["credits"] = json!({"has_credits":false,"balance":0});
        let v = view(vec![a], 0);
        assert!(codex(&v).rows[0].credits.is_none());
        assert_eq!(group_number("1234567.2301"), "1,234,567.2301");
        assert_eq!(group_number("-1234.5"), "-1,234.5");
    }
    #[test]
    fn disabled_and_paused_are_compact_and_default_collapsed_with_raw_usage_retained() {
        let mut a = base("a");
        a["user_state"] = json!("disabled");
        a["health"] = json!({"kind":"needs_relogin"});
        a["windows"] = json!([window("5h", 40., "2026-10-21T20:00:00Z")]);
        for user in ["disabled", "paused"] {
            a["user_state"] = json!(user);
            let v = view(vec![a.clone()], 0);
            assert_eq!(summary(&v).verdict, Verdict::Off);
            assert!(codex(&v).rows.is_empty() && codex(&v).disabled_rows.is_empty());
            let section = v.sections.last().unwrap();
            assert_eq!(section.provider, EXCLUDED_GROUP_KEY);
            assert!(!section.auto_expand_recommended && section.expansion_hint.is_none());
            let row = &section.disabled_rows[0];
            assert!(row.usage.is_none() && row.windows.is_empty());
            assert!(row.forecast_lines.is_empty() && row.subscription_lines.is_empty());
            assert_eq!(row.raw.windows.len(), 1);
            assert!(row.excluded_reason.is_some());
            assert_eq!(summary(&v).todo, 0);
            assert_eq!(v.badge, Badge::Normal);
        }
    }
    #[test]
    fn group_order_waiting_deadline_and_names() {
        let mut accounts = vec![];
        for (id, state, health, sessions) in [
            ("z-ready", "active", "ready", 0),
            ("p-paused", "paused", "ready", 0),
            ("b-action", "active", "needs_relogin", 0),
            ("z-inuse", "active", "ready", 2),
            ("a-ready", "active", "ready", 0),
        ] {
            let mut a = base(id);
            a["user_state"] = json!(state);
            a["health"] = json!({"kind":health});
            a["active_sessions"] = json!(sessions);
            accounts.push(a);
        }
        for (id, until) in [
            ("a-later", "2026-10-22T00:00:00Z"),
            ("z-sooner", "2026-10-19T00:00:00Z"),
            ("no-time", "invalid"),
        ] {
            let mut a = base(id);
            a["health"] =
                json!({"kind":"cooling","reason":"quota","scope":"account","until":until});
            accounts.push(a);
        }
        let v = view(accounts, 1);
        assert_eq!(
            codex(&v)
                .rows
                .iter()
                .map(|r| r.raw.id.as_str())
                .collect::<Vec<_>>(),
            [
                "z-inuse", "a-ready", "z-ready", "z-sooner", "a-later", "no-time", "p-paused"
            ]
        );
    }
    #[test]
    fn summary_names_counts_relogin_and_cooling_deadline() {
        let mut a = base("a");
        a["active_sessions"] = json!(2);
        let mut b = base("b");
        b["active_sessions"] = json!(3);
        let mut c = base("c");
        c["health"] = json!({"kind":"needs_relogin"});
        c["pool_eligible"] = json!(false);
        let v = view(vec![a.clone(), b, c.clone()], 2);
        assert_eq!(summary(&v).detail, "b 외 1개 사용 중");
        assert_eq!(summary(&v).todo, 1);
        assert!(
            actual_row(&v, "c")
                .reason
                .as_ref()
                .unwrap()
                .contains("b가 처리")
        );
        let excluded = v
            .sections
            .iter()
            .find(|s| s.provider == EXCLUDED_GROUP_KEY)
            .unwrap();
        assert_eq!(excluded.disabled_rows.len(), 1);
        assert_eq!(excluded.disabled_rows[0].raw.id, "c");
        assert_eq!(excluded.disabled_rows[0].state, DisplayState::Relogin);
        assert!(codex(&v).rows.iter().all(|r| r.raw.id != "c"));
        let v = view(vec![base("a")], 1);
        assert_eq!(summary(&v).detail, "계정 1개 준비됨");
        let v = view(vec![c.clone()], 0);
        assert_eq!(summary(&v).detail, "다시 로그인 필요");
        a["health"] = json!({"kind":"cooling","reason":"quota","scope":"account","until":"2026-10-19T00:00:00Z"});
        c["health"] = json!({"kind":"cooling","reason":"quota","scope":"model:x","until":"2026-10-18T13:00:00Z"});
        let v = view(vec![a, c], 0);
        assert_eq!(
            summary(&v).earliest_until,
            timestamp("2026-10-19T00:00:00Z")
        );
        assert!(summary(&v).tooltip.contains("새 요청은 오류로 끝납니다"));
    }
    #[test]
    fn r13_menu_shows_plain_active_count_and_explains_crowding() {
        for threshold in [5, 21, u64::MAX] {
            for count in [0, 1, threshold - 1, threshold] {
                let mut a = base("active-count");
                a["active_sessions"] = json!(count);
                a["spread_threshold"] = json!(threshold);
                let v = view(vec![a], 1);
                let m = &codex(&v).rows[0].menu;
                assert!(m.sessions_line.starts_with(&format!("활성 {count}")));
                assert!(!m.sessions_line.contains('/'));
                assert_eq!(m.sessions_line.contains("몰림"), count >= threshold);
                assert_eq!(m.sessions_tooltip, (count >= threshold).then(|| format!("동시에 맡길 대화 수 {threshold}개에 도달해 새 세션은 다른 계정을 우선합니다. 제한이 아니며 세션은 계속 받습니다.")));
            }
        }
    }
    #[test]
    fn menu_sources_attention_expiry_and_observed_timestamp() {
        let mut a = base("a");
        a["observed_at"] = json!("2026-10-18T11:00:00Z");
        a["bound_sessions"] = json!(4);
        a["token_expires_at"] = json!("2026-10-18T13:04:00Z");
        let v = view(vec![a.clone()], 1);
        let m = &codex(&v).rows[0].menu;
        assert!(m.show_relogin && m.show_refresh_token && m.show_refresh_usage);
        assert!(m.sessions_line.contains("연결된 대화 4개"));
        assert!(
            m.sessions_line.contains(
                &timestamp("2026-10-18T11:00:00Z")
                    .unwrap()
                    .with_timezone(&Local)
                    .format("%H:%M")
                    .to_string()
            )
        );
        a["drain"] = json!(true);
        a["refresh_attention"] = json!(true);
        let v = view(vec![a.clone()], 1);
        assert!(!codex(&v).rows[0].menu.show_refresh_token);
        assert!(codex(&v).rows[0].menu.refresh_warning.is_some());
        a["source"] = json!({"kind":"cpa","mode":"linked"});
        let v = view(vec![a], 1);
        let m = &codex(&v).rows[0].menu;
        assert!(!m.show_relogin && !m.show_refresh_token);
        assert!(m.identity_line.contains("CPA가 토큰 갱신"));
    }
    #[test]
    fn pacing_is_informational_and_missing_countdown_is_not_invented() {
        let mut a = base("a");
        a["pacing"] = json!({"backoff_until":"2026-10-18T12:05:30Z","waiting":1});
        let v = view(vec![a.clone()], 1);
        let r = &codex(&v).rows[0];
        assert!(r.chip.is_none());
        assert_eq!(r.reason.as_deref(), Some("요청 속도 조절 중 · 30초"));
        assert!(r.action.is_none());
        a["pacing"] = json!({"waiting":1});
        let v = view(vec![a], 1);
        assert_eq!(
            codex(&v).rows[0].reason.as_deref(),
            Some("요청 속도 조절 중")
        );
    }
    #[test]
    fn calendar_boundaries_weekdays_and_past_reset() {
        let n = DateTime::parse_from_rfc3339("2026-10-18T23:55:00+09:00").unwrap();
        for (at, text, tooltip) in [
            ("2026-10-18T14:00:00+09:00", "14:00", "14:00"),
            ("2026-10-19T14:00:00+09:00", "내일 14:00", "내일 14:00"),
            (
                "2026-10-22T15:22:00+09:00",
                "10/22 15:22",
                "10/22(목) 15:22",
            ),
        ] {
            let t = DateTime::parse_from_rfc3339(at).unwrap();
            assert_eq!(calendar_time(t, n, false), text);
            assert_eq!(calendar_time(t, n, true), tooltip);
        }
        let n = DateTime::parse_from_rfc3339("2026-12-31T23:55:00+09:00").unwrap();
        let t = DateTime::parse_from_rfc3339("2027-01-01T00:01:00+09:00").unwrap();
        assert_eq!(calendar_time(t, n, false), "내일 00:01");
        assert_eq!(reset_label(now(), now()), "초기화됨");
    }
    #[test]
    fn stale_footer_and_utf16_tooltip_limit() {
        let n: SystemTime = now().into();
        assert!(stale_notice(n, n).is_none());
        assert!(stale_notice(n, n + std::time::Duration::from_secs(60)).is_none());
        assert_eq!(
            stale_notice(n, n + std::time::Duration::from_secs(61)).as_deref(),
            Some("1분 전 정보")
        );
        assert_eq!(
            stale_notice(n, n + std::time::Duration::from_secs(180)).as_deref(),
            Some("3분 전 정보")
        );
        assert!(
            truncate_utf16(&"😀".repeat(100), 127)
                .encode_utf16()
                .count()
                <= 127
        );
    }
}

#[cfg(test)]
mod n10_outside_usage_tests {
    use super::*;

    #[test]
    fn n10_outside_note_is_localized_and_preserves_health_credits_source_and_actions() {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || {
                let note = crate::i18n::static_text("qb 밖에서도 사용 중");
                assert_eq!(
                    note,
                    if language == crate::i18n::UiLanguage::En {
                        "also used outside qb"
                    } else {
                        "qb 밖에서도 사용 중"
                    }
                );
                for (user_state, health, credits) in [
                    ("active", "ready", false),
                    ("active", "ready", true),
                    ("active", "needs_relogin", false),
                    ("paused", "ready", false),
                    ("disabled", "ready", false),
                ] {
                    let mut wire = serde_json::json!({"accounts":[{
                        "id":"synthetic-outside", "provider":"codex", "label":"Synthetic account with a deliberately very long identity name",
                        "plan":"plus", "user_state":user_state, "health":{"kind":health},
                        "credits_in_use":credits, "allow_credits":credits,
                        "source":{"kind":"cpa","mode":"adopted"}
                    }]});
                    let now = timestamp("2026-10-23T00:00:00Z").unwrap().into();
                    let original = project(&wire.to_string(), now).unwrap();
                    wire["accounts"][0]["outside_used"] = true.into();
                    let marked = project(&wire.to_string(), now).unwrap();
                    let find = |view: &View| {
                        view.sections
                            .iter()
                            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                            .find(|r| r.raw.id == "synthetic-outside")
                            .unwrap()
                            .clone()
                    };
                    let before = find(&original);
                    let after = find(&marked);
                    assert!(!before.raw.outside_used && after.raw.outside_used);
                    assert_eq!(before.name, after.name);
                    assert_eq!(before.state, after.state);
                    assert_eq!(before.reason, after.reason);
                    assert_eq!(
                        before.chip.as_ref().map(|c| &c.text),
                        after.chip.as_ref().map(|c| &c.text)
                    );
                    assert_eq!(
                        before.action.as_ref().map(|a| a.kind),
                        after.action.as_ref().map(|a| a.kind)
                    );
                    assert_eq!(before.menu.identity_line, after.menu.identity_line);
                    assert_eq!(before.plan_tooltip, after.plan_tooltip);
                    assert_eq!(
                        before.credits.as_ref().map(|c| &c.text),
                        after.credits.as_ref().map(|c| &c.text)
                    );
                    assert_eq!(before.plan, after.plan);
                    assert!(before.outside_note.is_none());
                    let compact = user_state == "disabled" || health == "needs_relogin";
                    assert_eq!(after.excluded_reason.is_some(), compact);
                    assert_eq!(after.outside_note.as_deref(), (!compact).then_some(note));
                    assert_eq!(after.accessible_name.contains(note), !compact);
                    assert_eq!(after.raw.health.kind, health);
                    assert_eq!(after.raw.user_state, user_state);
                    assert_eq!(after.raw.credits_in_use, Some(credits));
                    assert!(
                        matches!(&after.raw.source, Source::Object(source) if source.kind == "cpa" && source.mode.as_deref() == Some("adopted"))
                    );
                    // This is the actual detail restoration used by dashboard Usage.
                    let detail = detailed_row(
                        &after,
                        timestamp("2026-10-23T00:00:00Z")
                            .unwrap()
                            .with_timezone(&Utc),
                    );
                    assert_eq!(detail.outside_note.as_deref(), Some(note));
                    assert!(detail.raw.outside_used);
                    assert_eq!(detail.raw.health.kind, after.raw.health.kind);
                    assert_eq!(detail.raw.credits_in_use, after.raw.credits_in_use);
                    let before_detail = detailed_row(
                        &before,
                        timestamp("2026-10-23T00:00:00Z")
                            .unwrap()
                            .with_timezone(&Utc),
                    );
                    assert_eq!(
                        before_detail.credits.as_ref().map(|c| &c.text),
                        detail.credits.as_ref().map(|c| &c.text)
                    );
                    assert_eq!(before_detail.menu.identity_line, detail.menu.identity_line);
                    assert_eq!(
                        before_detail.menu.show_release_hold,
                        detail.menu.show_release_hold
                    );
                    assert_eq!(
                        before_detail.menu.show_refresh_usage,
                        detail.menu.show_refresh_usage
                    );
                    assert_eq!(before_detail.menu.show_relogin, detail.menu.show_relogin);
                    let mut presentation = crate::v2_geometry::Presentation::default();
                    presentation.expanded.insert("codex".into(), true);
                    presentation
                        .expanded
                        .insert(EXCLUDED_GROUP_KEY.into(), true);
                    let scene = crate::v2_geometry::Scene::build(&marked, presentation, 800.);
                    let row_box = scene
                        .sections
                        .iter()
                        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                        .find(|r| r.id == "synthetic-outside")
                        .unwrap();
                    assert!(
                        row_box.name.right > row_box.name.left,
                        "identity must retain nonzero width"
                    );
                    assert_eq!(row_box.rect.right - row_box.rect.left, 360.);
                    assert!(row_box.more.left >= row_box.name.right);
                    if let Some(chip) = row_box.chip {
                        assert!(row_box.plan.unwrap_or(row_box.name).right <= chip.left);
                    }
                    if compact {
                        assert_eq!(row_box.rect.bottom - row_box.rect.top, 44.);
                        assert!(row_box.compact_reason.is_some());
                        assert!(row_box.outside_note.is_none());
                        assert!(row_box.usage.is_none() && row_box.credits.is_none());
                        assert!(row_box.button.is_none());
                        assert!(
                            marked
                                .sections
                                .iter()
                                .find(|s| s.provider == EXCLUDED_GROUP_KEY)
                                .unwrap()
                                .disabled_rows
                                .iter()
                                .any(|r| r.raw.id == after.raw.id)
                        );
                    } else {
                        let secondary = row_box.outside_note.unwrap();
                        assert!(secondary.top >= row_box.line1.bottom);
                        assert!(secondary.bottom <= row_box.rect.bottom);
                        assert!(row_box.usage.is_none_or(|r| r.top >= secondary.bottom));
                        assert!(row_box.reason.is_none_or(|r| r.top >= secondary.bottom));
                        assert!(
                            secondary.left >= row_box.rect.left
                                && secondary.right <= row_box.rect.right
                        );
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod r16_localization_tests {
    use super::*;
    use crate::i18n::{UiLanguage, with_language};
    #[test]
    fn english_projection_translates_chrome_without_translating_account_names() {
        let input = serde_json::json!({"accounts":[{"id":"a","provider":"codex","label":"사용 중 {0}","user_state":"active","health":{"kind":"ready"},"source":{"kind":"oauth"},"pool_eligible":true}],"pools":{"codex":{"eligible":1}}});
        let now = timestamp("2026-10-23T03:00:00Z").unwrap();
        with_language(UiLanguage::En, || {
            let view = project(&input.to_string(), now.into()).unwrap();
            assert_eq!(view.sections[1].rows[0].name, "사용 중 {0}");
            assert_eq!(view.summaries[1].verdict.text(), "Available");
            assert_eq!(view.summaries[1].detail, "1 account ready");
            assert_eq!(window_label("5h"), "5 hours");
            assert_eq!(window_label("300m"), "300 minutes");
            assert_eq!(reset_label(now, now), "Reset");
            let tomorrow = now + chrono::Duration::days(1);
            assert_eq!(calendar_time(tomorrow, now, false), "Oct 24 03:00");
        });
        assert_eq!(window_label("5h"), "5시간");
    }
}

#[cfg(test)]
#[path = "v2/r19_excluded_tests.rs"]
mod r19_excluded_tests;
