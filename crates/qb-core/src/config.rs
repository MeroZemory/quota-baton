#[cfg(test)]
use std::fs;
use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<BoxConfig>,
    #[serde(skip_serializing_if = "SecretsConfig::is_default")]
    pub secrets: SecretsConfig,
    pub server: ServerConfig,
    pub upstream: UpstreamConfig,
    pub routing: RoutingConfig,
    pub guard: GuardConfig,
    pub tray: TrayConfig,
    pub websocket: WebsocketConfig,
    pub quota: QuotaConfig,
    pub dashboard: DashboardConfig,
    pub ui: UiConfig,
    pub routing_replay: RoutingReplayConfig,
    pub accounts: BTreeMap<String, AccountConfig>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub codex_speed: BTreeMap<String, CodexSpeed>,
    #[serde(skip_serializing_if = "CodexPace::is_default")]
    pub codex_pace: CodexPace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodexSpeedMode {
    Fast,
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CodexSpeed {
    pub mode: CodexSpeedMode,
    /// 이 Unix 시각(초)부터 CLI 선택을 그대로 따른다.
    pub until: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodexPaceMode {
    #[default]
    Off,
    Balance,
    Boost,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CodexPace {
    pub mode: CodexPaceMode,
    /// 공통 초기화 예정 시각과 별개로 이 Unix 시각(초)부터 조절을 끝낸다.
    pub until: i64,
    /// 새 계획만 소진 목표 뒤 3시간을 포함한 최종 종료 시각을 저장한다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_goal: bool,
    /// 밸런스에서 CLI가 요청한 Fast도 표준으로 낮출 수 있는지 여부.
    pub slow_fast: bool,
    /// 명시적으로 선택한 경우에만 계정별 고정을 전역 조절보다 먼저 적용한다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_first: bool,
    /// 선택 계정의 한시 계획에서만 예약분까지 사용한다. 기존 계획은 계정 정책을 따른다.
    #[serde(default)]
    pub use_reserve: bool,
    /// 새로 등록한 계정은 사용자가 직접 추가할 때까지 제외한다.
    pub accounts: Vec<String>,
}

fn valid_codex_id(id: &str) -> bool {
    id.starts_with("cx-")
        && id.len() == 9
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl CodexPace {
    pub(crate) const GRACE: i64 = 3 * 3600;
    pub(crate) fn goal_at(&self) -> i64 {
        if self.after_goal {
            self.until.saturating_sub(Self::GRACE)
        } else {
            self.until
        }
    }

    // 구판이 최상위 키를 보존하고 계획만 교체해도 새 계획에 승인이 넘어가지 않는다.
    pub(crate) fn reserve_key(&self) -> String {
        let mut accounts = self.accounts.clone();
        accounts.sort_unstable();
        serde_json::json!([
            self.mode,
            self.until,
            accounts,
            self.slow_fast,
            self.account_first
        ])
        .to_string()
    }

    fn is_default(&self) -> bool {
        self == &Self::default()
    }

    // 시한이 지났거나 계정을 지운 뒤에도 시작과 다른 설정 편집은 가능해야 한다.
    // 미래 시각과 계정의 존재는 정책을 새로 저장할 때만 검사한다.
    fn validate(&self) -> anyhow::Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        let valid = match self.mode {
            CodexPaceMode::Off => {
                self.until == 0
                    && !self.after_goal
                    && self.accounts.is_empty()
                    && !self.account_first
                    && !self.use_reserve
            }
            CodexPaceMode::Balance | CodexPaceMode::Boost => {
                self.goal_at() > 0
                    && chrono::DateTime::from_timestamp(self.until, 0).is_some()
                    && !self.accounts.is_empty()
                    && self
                        .accounts
                        .iter()
                        .all(|id| valid_codex_id(id) && seen.insert(id))
            }
        };
        anyhow::ensure!(valid, "invalid codex_pace accounts or expiration");
        Ok(())
    }
}

/// Endpoint declarations never create or contain credentials.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BoxConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<BoxListen>,
}

/// Listener binding is additional to the per-box key's identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub enum BoxListen {
    Unix,
    Tcp(u16),
}

impl TryFrom<String> for BoxListen {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value == "unix" {
            return Ok(Self::Unix);
        }
        let port = value
            .strip_prefix("tcp:127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or("invalid box listener; expected unix or tcp:127.0.0.1:<port>")?;
        if value != format!("tcp:127.0.0.1:{port}") {
            return Err("invalid box listener port");
        }
        Ok(Self::Tcp(port))
    }
}

impl From<BoxListen> for String {
    fn from(value: BoxListen) -> Self {
        match value {
            BoxListen::Unix => "unix".into(),
            BoxListen::Tcp(port) => format!("tcp:127.0.0.1:{port}"),
        }
    }
}

/// Linux secret storage is explicit; Windows retains its native DPAPI protector.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SecretsConfig {
    pub linux_backend: LinuxSecretBackend,
}
impl SecretsConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinuxSecretBackend {
    #[default]
    SystemdCredential,
    #[serde(rename = "file-0600")]
    File0600,
}

pub(crate) const DEFAULT_REPLAY_HOURLY_ENCODED_BYTES: u64 = 40_000_000;
pub(crate) const MAX_REPLAY_HOURLY_ENCODED_BYTES: u64 = 512_000_000;

/// Body-free owner metadata only; explicit operator opt-in, never enabled by a client.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct RoutingReplayConfig {
    pub enabled: bool,
    pub disk_limit_mib: u64,
    pub hourly_encoded_byte_limit: u64,
}
impl Default for RoutingReplayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            disk_limit_mib: 512,
            hourly_encoded_byte_limit: DEFAULT_REPLAY_HOURLY_ENCODED_BYTES,
        }
    }
}
impl RoutingReplayConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (16..=512).contains(&self.disk_limit_mib),
            "routing replay disk limit must be between 16 and 512 MiB"
        );
        anyhow::ensure!(
            (1..=MAX_REPLAY_HOURLY_ENCODED_BYTES).contains(&self.hourly_encoded_byte_limit),
            "routing replay hourly encoded byte limit must be between 1 and 512000000 bytes"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UiConfig {
    pub language: UiLanguage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    #[default]
    Ko,
    En,
}

impl<'de> Deserialize<'de> for UiLanguage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(if value.as_str() == Some("en") {
            Self::En
        } else {
            Self::Ko
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct DashboardConfig {
    pub resolve_claude_project: bool,
}
impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            resolve_claude_project: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct TrayConfig {
    pub theme: TrayTheme,
    pub burst_new_sessions: u32,
    /// How an account row places its 5-hour and weekly limits.
    pub limit_layout: TrayLimitLayout,
    /// Where each limit's remaining percent and reset time sit.
    pub limit_text: TrayLimitText,
    /// Hide most of every account name ("m***r***"); see `private_names`.
    pub private_names: bool,
}

impl Default for TrayConfig {
    fn default() -> Self {
        Self {
            theme: TrayTheme::Light,
            burst_new_sessions: 30,
            limit_layout: TrayLimitLayout::Stacked,
            limit_text: TrayLimitText::Inline,
            private_names: false,
        }
    }
}

/// Default since 2026-12-22: limits one above the other ("위아래").
/// `Side` puts them side by side where the row is wide enough; narrower rows
/// fall back to stacked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayLimitLayout {
    #[default]
    Stacked,
    Side,
}

/// Default since 2026-12-22: label, remaining, gauge and reset time on one
/// line ("한 줄"). `Above` keeps the text line above each gauge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayLimitText {
    #[default]
    Inline,
    Above,
}

// Unknown values fall back to the default with one warning, like `theme`.
fn lenient<'de, D: serde::Deserializer<'de>, T: Default + Copy>(
    deserializer: D,
    values: &[(&str, T)],
    warn: fn(),
) -> Result<T, D::Error> {
    let value = String::deserialize(deserializer)?;
    Ok(values
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, v)| *v)
        .unwrap_or_else(|| {
            warn();
            T::default()
        }))
}

impl<'de> Deserialize<'de> for TrayLimitLayout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        lenient(
            deserializer,
            &[("stacked", Self::Stacked), ("side", Self::Side)],
            || {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| {
                    tracing::warn!(
                        code = "unknown_tray_limit_layout",
                        "Unknown tray limit layout; using stacked"
                    )
                });
            },
        )
    }
}

impl<'de> Deserialize<'de> for TrayLimitText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        lenient(
            deserializer,
            &[("inline", Self::Inline), ("above", Self::Above)],
            || {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| {
                    tracing::warn!(
                        code = "unknown_tray_limit_text",
                        "Unknown tray limit text position; using inline"
                    )
                });
            },
        )
    }
}

/// Flyout v2 defaults to light; system theme is an explicit opt-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayTheme {
    #[default]
    Light,
    Dark,
    System,
}

impl<'de> Deserialize<'de> for TrayTheme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            "system" => Self::System,
            _ => {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| {
                    tracing::warn!(
                        code = "unknown_tray_theme",
                        "Unknown tray theme; using light"
                    )
                });
                Self::Light
            }
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct UpstreamConfig {
    pub anthropic_base: String,
    pub codex_base: String,
    pub claude_usage_base: String,
    pub codex_usage_base: String,
    #[cfg(debug_assertions)]
    pub claude_token_endpoint: Option<String>,
    #[cfg(debug_assertions)]
    pub codex_token_endpoint: Option<String>,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            anthropic_base: "https://api.anthropic.com".into(),
            codex_base: "https://chatgpt.com/backend-api/codex".into(),
            claude_usage_base: "https://api.anthropic.com".into(),
            codex_usage_base: "https://chatgpt.com".into(),
            #[cfg(debug_assertions)]
            claude_token_endpoint: None,
            #[cfg(debug_assertions)]
            codex_token_endpoint: None,
        }
    }
}

impl UpstreamConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        #[cfg(debug_assertions)]
        for value in [&self.claude_token_endpoint, &self.codex_token_endpoint]
            .into_iter()
            .flatten()
        {
            let url = reqwest::Url::parse(value)?;
            anyhow::ensure!(
                url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.port().is_some()
                    && !matches!(url.port(), Some(10100 | 10101))
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "invalid synthetic token endpoint"
            );
        }
        for (value, expected) in [
            (&self.anthropic_base, "https://api.anthropic.com"),
            (&self.codex_base, "https://chatgpt.com/backend-api/codex"),
            (&self.claude_usage_base, "https://api.anthropic.com"),
            (&self.codex_usage_base, "https://chatgpt.com"),
        ] {
            if value == expected {
                continue;
            }
            #[cfg(any(test, feature = "testkit"))]
            {
                let url = reqwest::Url::parse(value)
                    .map_err(|_| anyhow::anyhow!("invalid upstream base"))?;
                if url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.port().is_some()
                    && !matches!(url.port(), Some(10100 | 10101))
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/"
                {
                    continue;
                }
            }
            anyhow::bail!("upstream base is not allowed in this build");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ServerConfig {
    pub data_port: u16,
    pub admin_port: u16,
    pub drain_timeout_secs: u64,
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            data_port: 10200,
            admin_port: 10201,
            drain_timeout_secs: 30 * 60,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct RoutingConfig {
    pub mode: crate::routing::Mode,
    pub churn: crate::routing::ChurnLimits,
    pub move_guard: crate::bindings::MoveGuardLimits,
    pub gate_5h_pct: f64,
    pub gate_weekly_pct: f64,
    /// 제공자별 공통 초기화 예정 시각(UTC 초). 0이거나 지난 시각이면 적용하지 않는다.
    pub codex_reset_at: i64,
    pub claude_reset_at: i64,
    pub gate_weekly_near_reset_pct: f64,
    pub near_reset_secs: u64,
    pub inflight_allowance_pct: f64,
    pub placement_allowance_pct: f64,
    pub weak_evidence_new_sessions: usize,
    pub placement_poll_after_secs: u64,
    pub placement_poll_min_interval_secs: u64,
    pub reset_hold_secs: u64,
    pub request_timeout_secs: u64,
    pub forecast_shadow: bool,
    pub rate_hold_secs: u64,
    pub rate_hold_max_retries: u32,
    pub ws_upgrade_hold_secs: u64,
    pub rebalance_idle_secs: u64,
    pub session_binding_max_secs: u64,
    pub spread_threshold: usize,
    pub active_window_secs: u64,
    pub overload_window_secs: u64,
}
impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            mode: crate::routing::Mode::Rebalance,
            churn: crate::routing::ChurnLimits::default(),
            move_guard: crate::bindings::MoveGuardLimits::default(),
            gate_5h_pct: 90.0,
            gate_weekly_pct: 90.0,
            codex_reset_at: 0,
            claude_reset_at: 0,
            gate_weekly_near_reset_pct: 98.0,
            near_reset_secs: 18000,
            inflight_allowance_pct: 1.0,
            placement_allowance_pct: 2.0,
            weak_evidence_new_sessions: 1,
            placement_poll_after_secs: 120,
            placement_poll_min_interval_secs: 300,
            reset_hold_secs: 60,
            request_timeout_secs: 300,
            forecast_shadow: false,
            rate_hold_secs: 60,
            rate_hold_max_retries: 3,
            ws_upgrade_hold_secs: 10,
            rebalance_idle_secs: 3600,
            session_binding_max_secs: 604800,
            spread_threshold: 5,
            active_window_secs: 300,
            overload_window_secs: 600,
        }
    }
}

impl RoutingConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.churn.validate()?;
        anyhow::ensure!(
            self.codex_reset_at >= 0
                && chrono::DateTime::from_timestamp(self.codex_reset_at, 0).is_some(),
            "routing.codex_reset_at must be zero or a valid Unix timestamp"
        );
        anyhow::ensure!(
            self.claude_reset_at >= 0
                && chrono::DateTime::from_timestamp(self.claude_reset_at, 0).is_some(),
            "routing.claude_reset_at must be zero or a valid Unix timestamp"
        );
        anyhow::ensure!(
            self.mode != crate::routing::Mode::Strict,
            "global routing mode cannot be strict; set a project or root policy"
        );
        anyhow::ensure!(
            (1..=1000).contains(&self.weak_evidence_new_sessions),
            "weak evidence allowance must be 1..1000"
        );
        anyhow::ensure!(
            self.placement_poll_after_secs > 0 && self.placement_poll_min_interval_secs > 0,
            "placement polling intervals must be positive"
        );
        anyhow::ensure!(
            (1..=600).contains(&self.request_timeout_secs),
            "routing request timeout must be 1..600 seconds"
        );
        anyhow::ensure!(
            self.move_guard.clone().bounded().trip_seconds < self.request_timeout_secs,
            "routing move guard trip must be shorter than the request timeout"
        );
        anyhow::ensure!(
            (1..=600).contains(&self.rate_hold_secs)
                && (1..=14).contains(&self.ws_upgrade_hold_secs),
            "rate hold must be 1..600 seconds; WebSocket upgrade must be below 15 seconds"
        );
        anyhow::ensure!(
            self.reset_hold_secs <= 120,
            "routing reset hold cannot exceed 120 seconds"
        );
        anyhow::ensure!(
            [
                self.gate_5h_pct,
                self.gate_weekly_pct,
                self.gate_weekly_near_reset_pct,
                self.inflight_allowance_pct,
                self.placement_allowance_pct
            ]
            .into_iter()
            .all(|value| value.is_finite() && (0.0..=100.0).contains(&value)),
            "routing percentages must be finite and between 0 and 100"
        );
        anyhow::ensure!(
            self.gate_weekly_near_reset_pct >= self.gate_weekly_pct
                && self.rebalance_idle_secs > 0
                && self.session_binding_max_secs > 0
                && self.spread_threshold > 0
                && self.active_window_secs > 0
                && self.overload_window_secs > 0
                && self.rate_hold_secs > 0
                && self.rate_hold_max_retries > 0
                && self.ws_upgrade_hold_secs > 0,
            "invalid routing thresholds or binding lifetime"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct GuardConfig {
    pub retain_max_per_request_mib: u64,
    pub inflight_budget_mib: u64,
    pub memory_hard_limit_mib: u64,
}
impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            retain_max_per_request_mib: 64,
            inflight_budget_mib: 384,
            memory_hard_limit_mib: 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct WebsocketConfig {
    pub idle_close_secs: u64,
    pub max_message_size_mib: u64,
    pub upstream_deflate: bool,
}
impl Default for WebsocketConfig {
    fn default() -> Self {
        Self {
            idle_close_secs: 1800,
            max_message_size_mib: 192,
            upstream_deflate: false,
        }
    }
}

impl WebsocketConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.upstream_deflate,
            "websocket.upstream_deflate=true requires a deflate-capable tungstenite fork; this build supports false only"
        );
        anyhow::ensure!(
            self.idle_close_secs > 0 && self.max_message_size_mib > 0,
            "websocket limits must be positive"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct QuotaConfig {
    pub poll_min_interval_secs: u64,
}
impl Default for QuotaConfig {
    fn default() -> Self {
        Self {
            poll_min_interval_secs: 300,
        }
    }
}

impl QuotaConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=3600).contains(&self.poll_min_interval_secs),
            "quota.poll_min_interval_secs must be between 1 and 3600 to permit hourly cooling polls"
        );
        Ok(())
    }
}

/// 기존 설정에는 이 항목이 없으므로 명시적으로 바꾸기 전까지 하한을 유지한다.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuotaPolicy {
    pub soft_5h: bool,
    pub soft_7d: bool,
    pub boost_expiry: bool,
    #[serde(default)]
    pub boost_existing: bool,
    /// 직접 지정한 UTC 마감 시각(초). 0이면 지정하지 않음.
    pub boost_until: i64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AccountConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_policy: Option<QuotaPolicy>,
    /// Optional dedicated Codex launcher suffix; two ASCII lowercase letters.
    pub short: Option<String>,
    pub drain: bool,
    pub allow_credits: bool,
    #[serde(default)]
    pub reserve_5h: u8,
    #[serde(default)]
    pub reserve_7d: u8,
    pub spread_threshold: Option<usize>,
    /// Unset conservatively treats every Pro account as an image last resort.
    /// Explicit false opts out; true puts any paid account in the last tier.
    /// Priority tiers override affinity; binding preference applies within a tier.
    pub images_last_resort: Option<bool>,
}

#[cfg(test)]
mod image_account_tests {
    use super::*;

    #[test]
    fn reserve_percentages_default_off_and_validate_bounds() {
        let mut config: Config = toml::from_str(
            "[accounts.normal]\n[accounts.reserved]\nreserve_5h=1\nreserve_7d=100\n",
        )
        .unwrap();
        assert_eq!(config.accounts["normal"].reserve_5h, 0);
        assert_eq!(config.accounts["normal"].reserve_7d, 0);
        assert!(config.validate_account_aliases().is_ok());
        config.accounts.get_mut("reserved").unwrap().reserve_5h = 101;
        assert!(config.validate_account_aliases().is_err());
        assert!(toml::from_str::<Config>("[accounts.invalid]\nreserve_7d=-1\n").is_err());
    }

    #[test]
    fn images_last_resort_defaults_none_and_roundtrips_explicit_bools() {
        assert_eq!(AccountConfig::default().images_last_resort, None);
        let config: Config = toml::from_str(
            "[accounts.normal]\n[accounts.protected]\nimages_last_resort=true\n[accounts.optout]\nimages_last_resort=false\n",
        ).unwrap();
        assert_eq!(config.accounts["normal"].images_last_resort, None);
        assert_eq!(config.accounts["protected"].images_last_resort, Some(true));
        assert_eq!(config.accounts["optout"].images_last_resort, Some(false));
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.accounts["normal"].images_last_resort, None);
        assert_eq!(again.accounts["protected"].images_last_resort, Some(true));
        assert_eq!(again.accounts["optout"].images_last_resort, Some(false));
        assert!(
            toml::from_str::<Config>("[accounts.invalid]\nimages_last_resort='yes'\n").is_err()
        );
    }
}

impl Config {
    pub(crate) fn validate_boxes(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.boxes.len() <= 256,
            "box configuration capacity reached"
        );
        let mut seen = std::collections::BTreeSet::new();
        let mut ports = std::collections::BTreeSet::new();
        for endpoint in &self.boxes {
            let name = crate::boxes::BoxName::parse(&endpoint.name)?;
            anyhow::ensure!(seen.insert(name), "duplicate box name");
            if let Some(BoxListen::Tcp(port)) = endpoint.listen {
                anyhow::ensure!(port != 0, "invalid box listener port");
                anyhow::ensure!(ports.insert(port), "duplicate box listener port");
                anyhow::ensure!(
                    port != self.server.data_port && port != self.server.admin_port,
                    "box listener conflicts with a core port"
                );
            }
        }
        Ok(())
    }

    pub fn validate_account_aliases(&self) -> anyhow::Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        for account in self.accounts.values() {
            anyhow::ensure!(
                account.reserve_5h <= 100 && account.reserve_7d <= 100,
                "account reserve percentages must be between 0 and 100"
            );
            if let Some(short) = account.short.as_deref() {
                anyhow::ensure!(
                    short.len() == 2 && short.bytes().all(|b| b.is_ascii_lowercase()),
                    "accounts.<id>.short must contain exactly two ASCII lowercase letters"
                );
                anyhow::ensure!(short != "qb", "accounts.<id>.short reserves qb");
                anyhow::ensure!(seen.insert(short), "duplicate accounts.<id>.short");
            }
        }
        Ok(())
    }

    pub fn load(home: &Path) -> anyhow::Result<Self> {
        let text = match crate::platform::read_config(home) {
            Ok(Some(text)) => text,
            Ok(None) => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        Self::parse_text(&text)
    }

    pub(crate) fn parse_text(text: &str) -> anyhow::Result<Self> {
        Self::parse_with_weekly_gate_limit(text).map(|(config, _)| config)
    }

    // Settings must validate against the configured near-reset percentage,
    // before startup raises it to tolerate an out-of-order pair.
    pub(crate) fn parse_with_weekly_gate_limit(text: &str) -> anyhow::Result<(Self, f64)> {
        // 파싱 오류에 설정 원문이 포함되지 않도록 외부 오류는 고정 문구로 제한한다.
        let mut value: toml::Value =
            toml::from_str(text).map_err(|_| anyhow::anyhow!("invalid config.toml"))?;
        // 구판은 codex_pace 내부의 추가 필드를 거절한다. 파일에는 독립 키로 보관하고
        // API에서는 같은 계획에 묶어 한 번에 읽고 쓴다. 서로 다른 두 출처는 허용하지 않는다.
        let grace = value
            .as_table_mut()
            .and_then(|v| v.remove("codex_pace_after_goal"));
        if let Some(key) = &grace {
            anyhow::ensure!(
                key.is_str()
                    && value
                        .get("codex_pace")
                        .and_then(|p| p.get("after_goal"))
                        .is_none(),
                "invalid codex_pace_after_goal"
            );
        }
        let reserve = value
            .as_table_mut()
            .and_then(|v| v.remove("codex_pace_use_reserve"));
        if let Some(key) = &reserve {
            anyhow::ensure!(
                key.is_str() || key.is_bool(),
                "invalid codex_pace_use_reserve"
            );
            anyhow::ensure!(
                value
                    .get("codex_pace")
                    .and_then(|plan| plan.get("use_reserve"))
                    .is_none(),
                "duplicate codex_pace use_reserve"
            );
        }
        if let Some(priority) = value
            .as_table_mut()
            .and_then(|v| v.remove("codex_pace_account_first"))
            && let Some(plan) = value
                .get_mut("codex_pace")
                .and_then(toml::Value::as_table_mut)
            && plan.get("mode").and_then(toml::Value::as_str) != Some("off")
        {
            anyhow::ensure!(
                plan.insert("account_first".into(), priority).is_none(),
                "duplicate codex_pace priority"
            );
        }
        for key in clamp_numeric_bounds(&mut value) {
            config_warning("config_value_clamped", &key);
        }
        let mut config: Self = value
            .clone()
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid config.toml types"))?;
        if let Some(key) = grace {
            config.codex_pace.after_goal = config.codex_pace.mode != CodexPaceMode::Off
                && key
                    .as_str()
                    .is_some_and(|saved| saved == config.codex_pace.reserve_key());
        }
        if let Some(key) = reserve {
            config.codex_pace.use_reserve = config.codex_pace.mode != CodexPaceMode::Off
                && key
                    .as_str()
                    .is_some_and(|saved| saved == config.codex_pace.reserve_key());
        }
        let weekly_gate_limit = config.routing.gate_weekly_near_reset_pct;
        if weekly_gate_limit < config.routing.gate_weekly_pct {
            config.routing.gate_weekly_near_reset_pct = config.routing.gate_weekly_pct;
            config_warning("config_value_clamped", "routing.gate_weekly_near_reset_pct");
        }
        if config.websocket.idle_close_secs >= config.routing.rebalance_idle_secs {
            config.routing.rebalance_idle_secs = config.routing.rebalance_idle_secs.max(2);
            config.websocket.idle_close_secs = config.routing.rebalance_idle_secs - 1;
            config_warning("config_value_clamped", "websocket.idle_close_secs");
        }
        config.upstream.validate()?;
        config.websocket.validate()?;
        config.routing.validate()?;
        config.quota.validate()?;
        config.routing_replay.validate()?;
        config.validate_account_aliases()?;
        config.validate_boxes()?;
        config.codex_pace.validate()?;
        for (id, speed) in &config.codex_speed {
            anyhow::ensure!(
                valid_codex_id(id)
                    && speed.until > 0
                    && chrono::DateTime::from_timestamp(speed.until, 0).is_some(),
                "invalid codex_speed account or expiration"
            );
        }
        anyhow::ensure!(
            config.websocket.idle_close_secs < config.routing.rebalance_idle_secs,
            "websocket.idle_close_secs must be less than routing.rebalance_idle_secs"
        );
        let mut known = toml::Value::try_from(Self::default())?;
        known.as_table_mut().expect("config table").insert(
            "secrets".into(),
            toml::Value::try_from(SecretsConfig::default())?,
        );
        known.as_table_mut().expect("config table").insert(
            "boxes".into(),
            toml::Value::try_from(vec![BoxConfig {
                name: "sample-box".into(),
                listen: Some(BoxListen::Unix),
            }])?,
        );
        warn_unknown(&value, &known, "");
        if let Some(accounts) = value.get("accounts").and_then(toml::Value::as_table) {
            let known = toml::Value::try_from(AccountConfig {
                quota_policy: Some(QuotaPolicy::default()),
                short: Some("rh".into()),
                spread_threshold: Some(1),
                images_last_resort: Some(false),
                ..AccountConfig::default()
            })?;
            for account in accounts.values() {
                warn_unknown(account, &known, "accounts.<id>.");
            }
        }
        Ok((config, weekly_gate_limit))
    }
}

fn config_warning(code: &'static str, path: &str) {
    let message = if code == "unknown_config_key" {
        "Unknown configuration key"
    } else {
        "Configuration adjusted"
    };
    if tracing::dispatcher::has_been_set() {
        tracing::warn!(event = "core_warning", code, config_key = path, "{message}");
    } else {
        eprintln!("WARN core_warning {code}: {message}: {path}");
    }
}

#[cfg(test)]
#[test]
fn codex_pace_config_allows_expired_history_but_rejects_invalid_scope() {
    let legacy = Config::parse_text("").unwrap();
    assert_eq!(legacy.codex_pace, CodexPace::default());
    assert!(!toml::to_string(&legacy).unwrap().contains("codex_pace"));
    let policy = |mode: &str, until: i64, accounts: &str| {
        format!(
            "[codex_pace]\nmode = '{mode}'\nuntil = {until}\nslow_fast = true\naccounts = [{accounts}]\n"
        )
    };
    let expired = policy("balance", 1, "'cx-012abc'");
    let saved = Config::parse_text(&expired).unwrap().codex_pace;
    assert_eq!(saved.mode, CodexPaceMode::Balance);
    assert_eq!(saved.until, 1);
    assert!(saved.slow_fast);
    assert_eq!(saved.accounts, ["cx-012abc"]);
    for invalid in [
        policy("off", 1, ""),
        policy("off", 0, "'cx-012abc'"),
        policy("balance", 0, "'cx-012abc'"),
        policy("boost", i64::MAX, "'cx-012abc'"),
        policy("boost", 1, ""),
        policy("boost", 1, "'cx-012abc', 'cx-012abc'"),
        policy("boost", 1, "'cx-012ABC'"),
        policy("boost", 1, "'cx-012ab'"),
        policy("boost", 1, "'cx-012abz'"),
        policy("balance", 1, "'cl-012abc'"),
        policy("other", 1, "'cx-012abc'"),
        format!("{expired}extra = true\n"),
    ] {
        assert!(Config::parse_text(&invalid).is_err(), "{invalid}");
    }
}

#[cfg(test)]
mod r8_bounds_tests {
    use super::*;

    #[test]
    fn startup_clamps_numeric_bounds_and_ignores_unknown_nested_keys_without_rewriting() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/config-clamp-tests");
        fs::create_dir_all(&root).unwrap();
        let home = qb_testkit::fixture::tempdir_in(root).unwrap();
        let text = r#"
future_root = "synthetic"
[routing]
rate_hold_secs = 0
ws_upgrade_hold_secs = 15
request_timeout_secs = 9999
reset_hold_secs = -10
weak_evidence_new_sessions = 0
placement_poll_after_secs = -1
placement_poll_min_interval_secs = 0
rate_hold_max_retries = 0
gate_5h_pct = -5
gate_weekly_pct = 120
gate_weekly_near_reset_pct = 0
inflight_allowance_pct = inf
placement_allowance_pct = nan
future_option = 42
[routing.churn]
target_success_secs = 0
target_quiet_secs = 0
future_nested = "synthetic"
dwell_secs = -1
revisit_secs = 90000
window_secs = 0
max_group_moves = 0
max_pool_moves = 99
max_move_bytes = 0
[quota]
poll_min_interval_secs = 0
future = true
[websocket]
idle_close_secs = 99999
max_message_size_mib = 0
future = true
"#;
        qb_testkit::fixture::write_private(home.path().join("config.toml"), text.as_bytes())
            .unwrap();
        let config = Config::load(home.path()).unwrap();
        assert_eq!(config.routing.rate_hold_secs, 1);
        assert_eq!(config.routing.ws_upgrade_hold_secs, 14);
        assert_eq!(config.routing.request_timeout_secs, 600);
        assert_eq!(config.routing.reset_hold_secs, 0);
        assert_eq!(config.routing.weak_evidence_new_sessions, 1);
        assert_eq!(config.routing.placement_poll_after_secs, 1);
        assert_eq!(config.routing.placement_poll_min_interval_secs, 1);
        assert_eq!(config.routing.rate_hold_max_retries, 1);
        assert_eq!(config.routing.gate_5h_pct, 0.0);
        assert_eq!(config.routing.gate_weekly_pct, 100.0);
        assert_eq!(config.routing.gate_weekly_near_reset_pct, 100.0);
        assert_eq!(config.routing.inflight_allowance_pct, 100.0);
        assert_eq!(config.routing.placement_allowance_pct, 2.0);
        assert_eq!(config.routing.churn.dwell_secs, 0);
        assert_eq!(config.routing.churn.revisit_secs, 86400);
        assert_eq!(config.routing.churn.window_secs, 1);
        assert_eq!(config.routing.churn.max_group_moves, 1);
        assert_eq!(config.routing.churn.max_pool_moves, 32);
        assert_eq!(config.routing.churn.max_move_bytes, 1);
        assert_eq!(config.quota.poll_min_interval_secs, 1);
        assert_eq!(
            config.websocket.idle_close_secs,
            config.routing.rebalance_idle_secs - 1
        );
        assert_eq!(config.websocket.max_message_size_mib, 1);
        config.routing.validate().unwrap();
        assert_eq!(
            fs::read_to_string(home.path().join("config.toml")).unwrap(),
            text
        );
        let mut parsed: toml::Value = toml::from_str(text).unwrap();
        let warnings = clamp_numeric_bounds(&mut parsed);
        assert!(warnings.iter().any(|k| k == "routing.rate_hold_secs"));
        assert!(warnings.iter().any(|k| k == "routing.churn.max_pool_moves"));
        assert!(warnings.iter().all(|k| !k.contains("synthetic")));
    }
    #[test]
    fn valid_numeric_bounds_are_unchanged() {
        let mut values = toml::Value::try_from(Config::default()).unwrap();
        let original = values.clone();
        assert!(clamp_numeric_bounds(&mut values).is_empty());
        assert_eq!(values, original);
    }
    #[test]
    fn account_thresholds_and_extreme_intervals_clamp_before_unsigned_deserialization() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/config-clamp-tests");
        fs::create_dir_all(&root).unwrap();
        let home = qb_testkit::fixture::tempdir_in(root).unwrap();
        let text = "[routing]\nactive_window_secs = 9223372036854775807\noverload_window_secs = 9223372036854775807\n[accounts.\"cl-a\"]\nspread_threshold = -1\n[accounts.\"cl-b\"]\nspread_threshold = 0\n[accounts.\"cl-c\"]\nspread_threshold = 7\n";
        qb_testkit::fixture::write_private(home.path().join("config.toml"), text.as_bytes())
            .unwrap();
        let config = Config::load(home.path()).unwrap();
        assert_eq!(config.accounts["cl-a"].spread_threshold, Some(1));
        assert_eq!(config.accounts["cl-b"].spread_threshold, Some(1));
        assert_eq!(config.accounts["cl-c"].spread_threshold, Some(7));
        assert_eq!(config.routing.active_window_secs, u64::from(u32::MAX));
        assert_eq!(config.routing.overload_window_secs, u64::from(u32::MAX));
        let delta = chrono::Duration::seconds(config.routing.active_window_secs as i64);
        assert!(chrono::Utc::now().checked_sub_signed(delta).is_some());
        assert!(
            std::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(
                    config.routing.overload_window_secs
                ))
                .is_some()
        );
        let mut parsed = toml::from_str(text).unwrap();
        let warnings = clamp_numeric_bounds(&mut parsed);
        assert_eq!(
            warnings
                .iter()
                .filter(|k| *k == "accounts.<id>.spread_threshold")
                .count(),
            2
        );
        assert_eq!(
            fs::read_to_string(home.path().join("config.toml")).unwrap(),
            text
        );
    }
    #[test]
    fn unsigned_schema_bounds_clamp_ports_guards_and_tray_without_rewriting() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/config-clamp-tests");
        fs::create_dir_all(&root).unwrap();
        let home = qb_testkit::fixture::tempdir_in(root).unwrap();
        let text = "[server]\ndata_port=-1\nadmin_port=99999\ndrain_timeout_secs=-1\n[guard]\nretain_max_per_request_mib=-1\ninflight_budget_mib=-1\nmemory_hard_limit_mib=-1\n[tray]\nburst_new_sessions=-1\n";
        qb_testkit::fixture::write_private(home.path().join("config.toml"), text.as_bytes())
            .unwrap();
        let config = Config::load(home.path()).unwrap();
        assert_eq!(config.server.data_port, 0);
        assert_eq!(config.server.admin_port, u16::MAX);
        assert_eq!(config.server.drain_timeout_secs, 0);
        assert_eq!(config.guard.retain_max_per_request_mib, 0);
        assert_eq!(config.guard.inflight_budget_mib, 0);
        assert_eq!(config.guard.memory_hard_limit_mib, 0);
        assert_eq!(config.tray.burst_new_sessions, 0);
        assert_eq!(
            fs::read_to_string(home.path().join("config.toml")).unwrap(),
            text
        );
    }
}

// Normalize numbers before deserializing unsigned fields: negative TOML integers
// are out of bounds too. Never include a value or the config text in a warning.
fn clamp_numeric_bounds(value: &mut toml::Value) -> Vec<String> {
    // Keep configured timer arithmetic representable on Windows Instant and
    // Chrono alike (u32 seconds is over 136 years, far beyond operational use).
    const MAX_INTERVAL: i64 = u32::MAX as i64;
    fn field<'a>(value: &'a mut toml::Value, path: &str) -> Option<&'a mut toml::Value> {
        let mut field = value;
        for part in path.split('.') {
            field = field.get_mut(part)?;
        }
        Some(field)
    }
    let mut changed = Vec::new();
    for (path, min, max) in [
        ("server.data_port", 0, u16::MAX as i64),
        ("server.admin_port", 0, u16::MAX as i64),
        ("server.drain_timeout_secs", 0, MAX_INTERVAL),
        ("guard.retain_max_per_request_mib", 0, i64::MAX),
        ("guard.inflight_budget_mib", 0, i64::MAX),
        ("guard.memory_hard_limit_mib", 0, i64::MAX),
        ("tray.burst_new_sessions", 0, u32::MAX as i64),
        ("routing.weak_evidence_new_sessions", 1, 1000),
        ("routing.placement_poll_after_secs", 1, MAX_INTERVAL),
        ("routing.placement_poll_min_interval_secs", 1, MAX_INTERVAL),
        ("routing.request_timeout_secs", 1, 600),
        ("routing.rate_hold_secs", 1, 600),
        ("routing.ws_upgrade_hold_secs", 1, 14),
        ("routing.reset_hold_secs", 0, 120),
        ("routing.rate_hold_max_retries", 1, u32::MAX as i64),
        ("routing.rebalance_idle_secs", 1, MAX_INTERVAL),
        ("routing.session_binding_max_secs", 1, MAX_INTERVAL),
        ("routing.spread_threshold", 1, i64::MAX),
        ("routing.active_window_secs", 1, MAX_INTERVAL),
        ("routing.overload_window_secs", 1, MAX_INTERVAL),
        ("routing.near_reset_secs", 0, MAX_INTERVAL),
        ("routing.churn.dwell_secs", 0, 86400),
        ("routing.churn.revisit_secs", 0, 86400),
        ("routing.churn.window_secs", 1, 86400),
        ("routing.churn.max_group_moves", 1, 16),
        ("routing.churn.max_pool_moves", 1, 32),
        ("routing.churn.max_move_bytes", 1, 64 * 1024 * 1024),
        ("quota.poll_min_interval_secs", 1, 3600),
        ("websocket.idle_close_secs", 1, MAX_INTERVAL),
        ("websocket.max_message_size_mib", 1, i64::MAX),
    ] {
        if let Some(v) = field(value, path)
            && let Some(n) = v.as_integer()
        {
            let clamped = n.clamp(min, max);
            if clamped != n {
                *v = toml::Value::Integer(clamped);
                changed.push(path.to_owned());
            }
        }
    }
    if let Some(accounts) = value
        .get_mut("accounts")
        .and_then(toml::Value::as_table_mut)
    {
        for (_, account) in accounts.iter_mut() {
            if let Some(v) = account.get_mut("spread_threshold")
                && v.as_integer().is_some_and(|n| n < 1)
            {
                *v = toml::Value::Integer(1);
                changed.push("accounts.<id>.spread_threshold".into());
            }
        }
    }
    for path in [
        "routing.gate_5h_pct",
        "routing.gate_weekly_pct",
        "routing.gate_weekly_near_reset_pct",
        "routing.inflight_allowance_pct",
        "routing.placement_allowance_pct",
    ] {
        if let Some(v) = field(value, path)
            && let Some(n) = v.as_float().or_else(|| v.as_integer().map(|n| n as f64))
        {
            let fallback = match path {
                "routing.inflight_allowance_pct" => 1.0,
                "routing.placement_allowance_pct" => 2.0,
                "routing.gate_weekly_near_reset_pct" => 98.0,
                _ => 90.0,
            };
            let clamped = if n.is_nan() {
                fallback
            } else {
                n.clamp(0.0, 100.0)
            };
            if clamped != n {
                *v = toml::Value::Float(clamped);
                changed.push(path.to_owned());
            }
        }
    }
    changed
}

fn warn_unknown(value: &toml::Value, known: &toml::Value, prefix: &str) {
    if let (Some(value), Some(known)) = (value.as_table(), known.as_table()) {
        for (key, value) in value {
            if prefix.is_empty()
                && matches!(key.as_str(), "accounts" | "codex_speed" | "codex_pace")
            {
                continue;
            }
            let path = format!("{prefix}{key}");
            match known.get(key) {
                Some(known) => warn_unknown(value, known, &format!("{path}.")),
                None => {
                    config_warning("unknown_config_key", &path);
                }
            }
        }
    }
}

#[cfg(test)]
mod upstream_tests {
    use super::*;
    #[test]
    fn websocket_deflate_requires_explicit_dependency_support() {
        let mut config = WebsocketConfig::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.max_message_size_mib, 192);
        assert_eq!(config.idle_close_secs, 1800);
        config.upstream_deflate = true;
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("deflate-capable tungstenite fork")
        );
    }
    #[test]
    fn bases_are_exact_and_test_http_is_loopback_only() {
        assert!(UpstreamConfig::default().validate().is_ok());
        let mut config = UpstreamConfig {
            anthropic_base: "http://127.0.0.1:32123".into(),
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        for value in [
            "https://api.anthropic.com/other",
            "https://evil.invalid",
            "http://localhost:32123",
            "http://0.0.0.0:32123",
            "http://127.0.0.1:32123/path",
            "http://user:pass@127.0.0.1:32123",
            "http://127.0.0.1:32123?q=x",
            "http://127.0.0.1:32123#fragment",
        ] {
            config.anthropic_base = value.into();
            assert!(config.validate().is_err());
        }
    }
    #[test]
    fn usage_bases_and_interval_preserve_polling_safety() {
        let mut config = UpstreamConfig::default();
        for value in [
            "https://evil.invalid",
            "http://127.0.0.1:10100",
            "http://127.0.0.1:10101",
            "http://localhost:32123",
            "http://127.0.0.1:32123/path",
        ] {
            config.codex_usage_base = value.into();
            assert!(config.validate().is_err());
        }
        config.codex_usage_base = "http://127.0.0.1:32123".into();
        config.claude_usage_base = "http://127.0.0.1:32124".into();
        assert!(config.validate().is_ok());
        assert!(QuotaConfig::default().validate().is_ok());
        for secs in [0, 3601, u64::MAX] {
            assert!(
                QuotaConfig {
                    poll_min_interval_secs: secs
                }
                .validate()
                .is_err()
            );
        }
    }
}

#[cfg(test)]
mod ui_language_tests {
    use super::*;

    #[test]
    fn r16_language_roundtrip_and_unknown_values_keep_korean_default() {
        assert_eq!(Config::default().ui.language, UiLanguage::Ko);
        for (value, expected) in [
            ("\"ko\"", UiLanguage::Ko),
            ("\"en\"", UiLanguage::En),
            ("\"future\"", UiLanguage::Ko),
            ("true", UiLanguage::Ko),
            ("42", UiLanguage::Ko),
        ] {
            let config: Config = toml::from_str(&format!("[ui]\nlanguage = {value}\n")).unwrap();
            assert_eq!(config.ui.language, expected);
            let roundtrip: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(roundtrip.ui.language, expected);
        }
        assert_eq!(
            toml::from_str::<Config>("").unwrap().ui.language,
            UiLanguage::Ko
        );
    }
}

#[cfg(test)]
mod tray_v2_theme_tests {
    use super::*;
    #[test]
    fn r5_light_default_and_explicit_dark_system_with_unknown_fallback() {
        assert_eq!(Config::default().tray.theme, TrayTheme::Light);
        for (value, expected) in [
            ("light", TrayTheme::Light),
            ("dark", TrayTheme::Dark),
            ("system", TrayTheme::System),
            ("unknown", TrayTheme::Light),
        ] {
            let config: Config = toml::from_str(&format!("[tray]\ntheme = {value:?}\n")).unwrap();
            assert_eq!(config.tray.theme, expected);
            let roundtrip: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(roundtrip.tray.theme, expected);
        }
        assert_eq!(
            toml::from_str::<Config>("[tray]\nburst_new_sessions=12")
                .unwrap()
                .tray
                .theme,
            TrayTheme::Light
        );
    }

    #[test]
    fn tray_limits_default_to_stacked_inline_and_round_trip() {
        let tray = Config::default().tray;
        assert_eq!(tray.limit_layout, TrayLimitLayout::Stacked);
        assert_eq!(tray.limit_text, TrayLimitText::Inline);
        for (layout, text, want) in [
            (
                "side",
                "above",
                (TrayLimitLayout::Side, TrayLimitText::Above),
            ),
            (
                "stacked",
                "inline",
                (TrayLimitLayout::Stacked, TrayLimitText::Inline),
            ),
            (
                "diagonal",
                "under",
                (TrayLimitLayout::Stacked, TrayLimitText::Inline),
            ),
        ] {
            let config: Config = toml::from_str(&format!(
                "[tray]\nlimit_layout = {layout:?}\nlimit_text = {text:?}\n"
            ))
            .unwrap();
            assert_eq!((config.tray.limit_layout, config.tray.limit_text), want);
            let roundtrip: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(
                (roundtrip.tray.limit_layout, roundtrip.tray.limit_text),
                want
            );
        }
    }
}

#[cfg(test)]
mod r8_routing_config_tests {
    use super::*;
    #[test]
    fn routing_unknown_future_key_is_compatible_but_global_strict_is_rejected() {
        let config: Config = toml::from_str("[routing]\nfuture_option = 42\n").unwrap();
        assert_eq!(config.routing.mode, crate::routing::Mode::Rebalance);
        config.routing.validate().unwrap();
        let mut strict = config.routing;
        strict.mode = crate::routing::Mode::Strict;
        assert!(strict.validate().is_err());
    }
    #[test]
    fn anti_herding_defaults_and_bounds() {
        let mut config = RoutingConfig::default();
        assert_eq!(config.placement_allowance_pct, 2.0);
        assert_eq!(config.weak_evidence_new_sessions, 1);
        config.validate().unwrap();
        config.placement_allowance_pct = f64::NAN;
        assert!(config.validate().is_err());
        config.placement_allowance_pct = 2.0;
        config.weak_evidence_new_sessions = 0;
        assert!(config.validate().is_err());
    }
}

#[cfg(test)]
mod account_alias_tests {
    use super::*;

    #[test]
    fn defaults_and_serde_roundtrip() {
        assert!(AccountConfig::default().short.is_none());
        let config: Config =
            toml::from_str("[accounts.one]\nshort='rh'\n[accounts.two]\n").unwrap();
        config.validate_account_aliases().unwrap();
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.accounts["one"].short.as_deref(), Some("rh"));
        assert!(again.accounts["two"].short.is_none());
        assert!(toml::from_str::<Config>("[accounts.one]\nshort=1\n").is_err());
    }

    #[test]
    fn invalid_reserved_and_duplicate_aliases() {
        for short in [
            "", "r", "rhh", "RH", "rH", "é", "한글", "r1", "qb", "..", "r/", "r\\", "r\n", "%x",
            "&x", "!x", "r\"",
        ] {
            let mut config = Config::default();
            config.accounts.insert(
                "one".into(),
                AccountConfig {
                    short: Some(short.into()),
                    ..Default::default()
                },
            );
            assert!(config.validate_account_aliases().is_err());
        }
        let mut config = Config::default();
        for id in ["one", "two"] {
            config.accounts.insert(
                id.into(),
                AccountConfig {
                    short: Some("rh".into()),
                    ..Default::default()
                },
            );
        }
        assert!(config.validate_account_aliases().is_err());
    }
}

#[cfg(test)]
mod r141_trip_validation_tests {
    use super::RoutingConfig;

    #[test]
    fn r141_default_trip_has_a_margin_before_the_request_deadline() {
        let config = RoutingConfig::default();
        assert_eq!(config.move_guard.trip_seconds, 240);
        assert_eq!(config.request_timeout_secs, 300);
        config.validate().unwrap();
    }

    #[test]
    fn r141_trip_equal_or_longer_than_request_deadline_is_rejected() {
        let mut config = RoutingConfig::default();
        for trip in [240, 241, u64::MAX] {
            config.request_timeout_secs = 240;
            config.move_guard.trip_seconds = trip;
            assert!(
                config
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains("move guard trip")
            );
        }
        config.move_guard.trip_seconds = 239;
        config.validate().unwrap();
        config.request_timeout_secs = 1;
        config.move_guard.trip_seconds = 0;
        assert!(
            config.validate().is_err(),
            "bounded minimum trip is one second"
        );
        config.request_timeout_secs = 2;
        config.move_guard.trip_seconds = 1;
        config.validate().unwrap();
    }
}

#[cfg(test)]
mod n6_replay_config_tests {
    use super::*;

    fn synthetic_home() -> (tempfile::TempDir, std::path::PathBuf) {
        let executable = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let root = executable
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r142/minimum-config-test-homes");
        fs::create_dir_all(&root).unwrap();
        let directory = qb_testkit::fixture::tempdir_in(root).unwrap();
        let home = directory.path().join("home");
        crate::platform::create_private_directory_new(&home).unwrap();
        (directory, home)
    }

    fn write_config(path: &Path, text: &str) -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        crate::platform::configure_secret_open(&mut options);
        std::io::Write::write_all(&mut options.open(path)?, text.as_bytes())
    }

    #[test]
    fn n6_replay_config_defaults_off_and_roundtrips_with_current_ui() {
        for config in [Config::default(), toml::from_str::<Config>("").unwrap()] {
            assert!(!config.routing_replay.enabled);
            assert_eq!(config.routing_replay.disk_limit_mib, 512);
            assert_eq!(config.routing_replay.hourly_encoded_byte_limit, 40_000_000);
            config.routing_replay.validate().unwrap();
        }
        let partial: Config = toml::from_str("[routing_replay]\nenabled=true\n").unwrap();
        assert!(partial.routing_replay.enabled);
        assert_eq!(partial.routing_replay.disk_limit_mib, 512);
        assert_eq!(partial.routing_replay.hourly_encoded_byte_limit, 40_000_000);
        let budget_only: Config = toml::from_str("[routing_replay]\ndisk_limit_mib=16\n").unwrap();
        assert!(!budget_only.routing_replay.enabled);
        assert_eq!(budget_only.routing_replay.disk_limit_mib, 16);
        assert_eq!(
            budget_only.routing_replay.hourly_encoded_byte_limit,
            40_000_000
        );
        for enabled in [false, true] {
            let config: Config = toml::from_str(&format!(
                "[ui]\nlanguage='en'\n[routing_replay]\nenabled={enabled}\ndisk_limit_mib=512\n"
            ))
            .unwrap();
            let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(again.ui.language, UiLanguage::En);
            assert_eq!(again.routing_replay.enabled, enabled);
            assert_eq!(again.routing_replay.disk_limit_mib, 512);
            assert_eq!(again.routing_replay.hourly_encoded_byte_limit, 40_000_000);
            again.routing_replay.validate().unwrap();
        }
    }

    #[test]
    fn n6_replay_config_budget_bounds_apply_off_and_on() {
        for enabled in [false, true] {
            for limit in [16, 256, 512] {
                RoutingReplayConfig {
                    enabled,
                    disk_limit_mib: limit,
                    ..RoutingReplayConfig::default()
                }
                .validate()
                .unwrap();
            }
            for limit in [0, 15, 513, u64::MAX] {
                let error = RoutingReplayConfig {
                    enabled,
                    disk_limit_mib: limit,
                    ..RoutingReplayConfig::default()
                }
                .validate()
                .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    "routing replay disk limit must be between 16 and 512 MiB"
                );
            }
        }
    }

    #[test]
    fn n6_replay_config_load_validates_without_clamping_or_rewriting() {
        let (_directory, home) = synthetic_home();
        let path = home.join("config.toml");
        let missing = Config::load(&home).unwrap();
        assert!(!missing.routing_replay.enabled);
        assert_eq!(missing.routing_replay.disk_limit_mib, 512);
        assert_eq!(missing.routing_replay.hourly_encoded_byte_limit, 40_000_000);
        assert!(!path.exists(), "missing config must not be created");
        for enabled in [false, true] {
            for limit in [16i64, 256, 512] {
                let text = format!(
                    "# synthetic fixture\n[ui]\nlanguage='en'\n[routing_replay]\nenabled={enabled}\ndisk_limit_mib={limit}\n"
                );
                write_config(&path, &text).unwrap();
                let config = Config::load(&home).unwrap();
                assert_eq!(config.routing_replay.enabled, enabled);
                assert_eq!(config.routing_replay.disk_limit_mib, limit as u64);
                assert_eq!(config.ui.language, UiLanguage::En);
                assert_eq!(fs::read_to_string(&path).unwrap(), text);
            }
            for limit in [0i64, 15, 513, i64::MAX] {
                let text = format!("[routing_replay]\nenabled={enabled}\ndisk_limit_mib={limit}\n");
                write_config(&path, &text).unwrap();
                assert_eq!(
                    Config::load(&home).unwrap_err().to_string(),
                    "routing replay disk limit must be between 16 and 512 MiB"
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), text);
            }
        }
    }

    #[test]
    fn n6r_replay_hourly_budget_override_roundtrips_with_other_defaults() {
        let config: Config =
            toml::from_str("[routing_replay]\nhourly_encoded_byte_limit=12345678\n").unwrap();
        assert!(!config.routing_replay.enabled);
        assert_eq!(config.routing_replay.disk_limit_mib, 512);
        assert_eq!(config.routing_replay.hourly_encoded_byte_limit, 12_345_678);
        config.routing_replay.validate().unwrap();
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.routing_replay.hourly_encoded_byte_limit, 12_345_678);
        again.routing_replay.validate().unwrap();
    }

    #[test]
    fn n6r_replay_hourly_budget_bounds_apply_off_and_on_without_rewriting() {
        let (_directory, home) = synthetic_home();
        let path = home.join("config.toml");
        for enabled in [false, true] {
            for limit in [1, 40_000_000, 512_000_000] {
                let text = format!(
                    "[routing_replay]\nenabled={enabled}\nhourly_encoded_byte_limit={limit}\n"
                );
                write_config(&path, &text).unwrap();
                let config = Config::load(&home).unwrap();
                assert_eq!(config.routing_replay.enabled, enabled);
                assert_eq!(config.routing_replay.disk_limit_mib, 512);
                assert_eq!(config.routing_replay.hourly_encoded_byte_limit, limit);
                assert_eq!(fs::read_to_string(&path).unwrap(), text);
            }
            for limit in [0, 512_000_001, i64::MAX as u64, u64::MAX] {
                let error = RoutingReplayConfig {
                    enabled,
                    hourly_encoded_byte_limit: limit,
                    ..RoutingReplayConfig::default()
                }
                .validate()
                .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    "routing replay hourly encoded byte limit must be between 1 and 512000000 bytes"
                );
                // TOML integers are signed; the full u64 range is checked above.
                if limit <= i64::MAX as u64 {
                    let text = format!(
                        "[routing_replay]\nenabled={enabled}\nhourly_encoded_byte_limit={limit}\n"
                    );
                    write_config(&path, &text).unwrap();
                    assert_eq!(
                        Config::load(&home).unwrap_err().to_string(),
                        "routing replay hourly encoded byte limit must be between 1 and 512000000 bytes"
                    );
                    assert_eq!(fs::read_to_string(&path).unwrap(), text);
                }
            }
        }
    }

    #[test]
    fn n6_replay_config_load_rejects_types_without_echoing_values() {
        let (_directory, home) = synthetic_home();
        let path = home.join("config.toml");
        for text in [
            "[routing_replay]\nenabled='synthetic-private-value'\n",
            "[routing_replay]\nenabled=1\n",
            "[routing_replay]\ndisk_limit_mib=-1\n",
            "[routing_replay]\ndisk_limit_mib=16.5\n",
            "[routing_replay]\ndisk_limit_mib='synthetic-private-value'\n",
            "[routing_replay]\nhourly_encoded_byte_limit=-1\n",
            "[routing_replay]\nhourly_encoded_byte_limit=1.5\n",
            "[routing_replay]\nhourly_encoded_byte_limit='synthetic-private-value'\n",
            "[routing_replay]\nhourly_encoded_byte_limit=true\n",
            "[routing_replay]\nhourly_encoded_byte_limit=[]\n",
            "routing_replay='synthetic-private-value'\n",
        ] {
            write_config(&path, text).unwrap();
            assert_eq!(
                Config::load(&home).unwrap_err().to_string(),
                "invalid config.toml types"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        write_config(&path, "[routing_replay]\nenabled=synthetic-private-value\n").unwrap();
        assert_eq!(
            Config::load(&home).unwrap_err().to_string(),
            "invalid config.toml"
        );
    }
}

#[cfg(test)]
mod linux_secret_config_tests {
    use super::*;
    #[test]
    fn linux_secret_backend_is_explicit_and_default_serialization_is_unchanged() {
        let config = Config::default();
        assert_eq!(
            config.secrets.linux_backend,
            LinuxSecretBackend::SystemdCredential
        );
        let value = toml::Value::try_from(&config).unwrap();
        assert!(value.get("secrets").is_none());
        let config: Config = toml::from_str(
            r#"[secrets]
linux_backend = "file-0600"
"#,
        )
        .unwrap();
        assert_eq!(config.secrets.linux_backend, LinuxSecretBackend::File0600);
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("file-0600"));
        assert!(
            toml::from_str::<Config>(
                r#"[secrets]
linux_backend = "unknown"
"#
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod box_config_tests {
    use super::*;

    #[test]
    fn absent_boxes_preserve_default_serialized_shape() {
        let config: Config = toml::from_str("").unwrap();
        assert!(config.boxes.is_empty());
        assert!(config.validate_boxes().is_ok());
        assert!(
            toml::Value::try_from(config)
                .unwrap()
                .get("boxes")
                .is_none()
        );
    }

    #[test]
    fn declared_names_roundtrip_and_credentials_are_not_config_fields() {
        let config: Config =
            toml::from_str("[[boxes]]\nname='sample-box'\n[[boxes]]\nname='sample_2'\n").unwrap();
        config.validate_boxes().unwrap();
        assert!(config.boxes.iter().all(|item| item.listen.is_none()));
        let encoded = toml::to_string(&config).unwrap();
        assert!(!encoded.contains("listen"));
        let decoded: Config = toml::from_str(&encoded).unwrap();
        assert!(decoded.boxes.iter().all(|item| item.listen.is_none()));
        assert_eq!(
            decoded
                .boxes
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["sample-box", "sample_2"]
        );
        decoded.validate_boxes().unwrap();
        assert!(
            toml::from_str::<Config>("[[boxes]]\nname='sample-box'\nkey='sample-key'\n").is_err()
        );
    }

    #[test]
    fn unsafe_duplicate_and_oversized_declarations_are_refused() {
        for name in [
            "",
            "../sample",
            "Sample",
            "/sample",
            "sample.sock",
            "-sample",
        ] {
            let mut config = Config::default();
            config.boxes.push(BoxConfig {
                name: name.into(),
                listen: Some(BoxListen::Unix),
            });
            assert!(config.validate_boxes().is_err(), "{name:?}");
        }
        let mut config = Config {
            boxes: vec![
                BoxConfig {
                    name: "sample-box".into(),
                    listen: Some(BoxListen::Unix),
                };
                2
            ],
            ..Config::default()
        };
        assert!(config.validate_boxes().is_err());
        config.boxes = (0..257)
            .map(|index| BoxConfig {
                name: format!("sample-{index}"),
                listen: Some(BoxListen::Unix),
            })
            .collect();
        assert!(config.validate_boxes().is_err());
    }

    #[test]
    fn box_listener_kind_roundtrips_and_refuses_non_loopback_or_ambiguous_ports() {
        for (value, expected) in [
            ("unix", BoxListen::Unix),
            ("tcp:127.0.0.1:10301", BoxListen::Tcp(10301)),
        ] {
            let config: Config =
                toml::from_str(&format!("[[boxes]]\nname='sample-box'\nlisten='{value}'\n"))
                    .unwrap();
            config.validate_boxes().unwrap();
            assert_eq!(config.boxes[0].listen, Some(expected.clone()));
            let decoded: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(decoded.boxes[0].listen, Some(expected));
        }
        for value in [
            "tcp:0.0.0.0:10301",
            "tcp:localhost:10301",
            "tcp:127.0.0.1:0",
            "tcp:127.0.0.1:010301",
            "tcp:127.0.0.1:65536",
            "tcp:[::1]:10301",
            "unix:/tmp/sample.sock",
        ] {
            assert!(BoxListen::try_from(value.to_owned()).is_err());
        }
        for ports in [(10301, 10301), (10200, 10301), (10301, 10201)] {
            let config: Config = toml::from_str(&format!(
                "[[boxes]]\nname='sample-a'\nlisten='tcp:127.0.0.1:{}'\n\
                 [[boxes]]\nname='sample-b'\nlisten='tcp:127.0.0.1:{}'\n",
                ports.0, ports.1
            ))
            .unwrap();
            assert!(config.validate_boxes().is_err());
        }
    }
}
