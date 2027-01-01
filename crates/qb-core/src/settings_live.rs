//! Owner-only edits of settings that have an explicit runtime consumer.
use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use crate::{
    accounts::StoreError,
    config::{CodexPace, CodexPaceMode, CodexSpeed, CodexSpeedMode, Config},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Light,
    Dark,
    System,
}

impl Theme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ko,
    En,
}

impl Language {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ko => "ko",
            Self::En => "en",
        }
    }
}

/// Tray limit placement. Patch values are strict; the config reader is lenient.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LimitLayout {
    #[default]
    Stacked,
    Side,
}

impl LimitLayout {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stacked => "stacked",
            Self::Side => "side",
        }
    }
    fn of(value: crate::config::TrayLimitLayout) -> Self {
        match value {
            crate::config::TrayLimitLayout::Stacked => Self::Stacked,
            crate::config::TrayLimitLayout::Side => Self::Side,
        }
    }
}

/// Tray position of each limit's remaining percent and reset time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LimitText {
    #[default]
    Inline,
    Above,
}

impl LimitText {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Above => "above",
        }
    }
    fn of(value: crate::config::TrayLimitText) -> Self {
        match value {
            crate::config::TrayLimitText::Inline => Self::Inline,
            crate::config::TrayLimitText::Above => Self::Above,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_policy: Option<crate::config::QuotaPolicy>,
    #[serde(deserialize_with = "deserialize_spread")]
    pub spread_threshold: Option<usize>,
}

// The key must be present. JSON null explicitly removes the override.
fn deserialize_spread<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<usize>, D::Error> {
    Option::<usize>::deserialize(deserializer)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsSnapshot {
    pub revision: String,
    pub theme: Theme,
    pub language: Language,
    /// Absent from an older core: read as the default.
    #[serde(default)]
    pub limit_layout: LimitLayout,
    #[serde(default)]
    pub limit_text: LimitText,
    #[serde(default)]
    pub private_names: bool,
    pub burst_new_sessions: u32,
    pub spread_threshold: usize,
    #[serde(default)]
    pub codex_reset_at: i64,
    #[serde(default)]
    pub claude_reset_at: i64,
    pub gate_weekly_pct: f64,
    pub gate_weekly_near_reset_pct: f64,
    pub gate_weekly_pct_max: f64,
    #[serde(default)]
    pub codex_speed: BTreeMap<String, CodexSpeed>,
    #[serde(default)]
    pub codex_pace: CodexPace,
    pub accounts: BTreeMap<String, AccountSettings>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub runtime: Option<RuntimeSettings>,
}

/// Values actually used by the running core, including the effective (inherited
/// or overridden) spread threshold for each account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSettings {
    #[serde(default)]
    pub pace_reserve_supported: bool,
    #[serde(default)]
    pub pace_grace_secs: i64,
    pub burst_new_sessions: u32,
    pub spread_threshold: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_reset_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_reset_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_weekly_pct: Option<f64>,
    #[serde(default)]
    pub codex_speed: BTreeMap<String, CodexSpeed>,
    #[serde(default)]
    pub codex_pace: CodexPace,
    #[serde(default)]
    pub codex_pace_status: BTreeMap<String, String>,
    /// 종료 시각을 적용하기 전 계정별 목표. 0은 선택한 리셋권을 확인할 수 없다는 뜻이다.
    #[serde(default)]
    pub codex_pace_deadlines: BTreeMap<String, i64>,
    pub account_spread_thresholds: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub revision: String,
    pub theme: Option<Theme>,
    pub language: Option<Language>,
    #[serde(default)]
    pub limit_layout: Option<LimitLayout>,
    #[serde(default)]
    pub limit_text: Option<LimitText>,
    #[serde(default)]
    pub private_names: Option<bool>,
    pub burst_new_sessions: Option<u32>,
    pub spread_threshold: Option<usize>,
    pub codex_reset_at: Option<i64>,
    pub claude_reset_at: Option<i64>,
    pub gate_weekly_pct: Option<f64>,
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountSettings>,
    /// 생략한 계정은 유지하고 null을 보낸 계정만 해제한다.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub codex_speed: BTreeMap<String, Option<CodexSpeed>>,
    /// 생략하면 유지한다. 해제는 null과 구분해 off를 명시한다.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_pace"
    )]
    pub codex_pace: Option<CodexPace>,
}

fn deserialize_pace<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<CodexPace>, D::Error> {
    CodexPace::deserialize(deserializer).map(Some)
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("Settings changed; reload and try again")]
    Conflict,
    #[error("Invalid settings")]
    Invalid,
    #[error("Settings unavailable")]
    Unavailable,
}

impl From<StoreError> for SettingsError {
    fn from(_: StoreError) -> Self {
        Self::Unavailable
    }
}

/// No textual config, including TOML parse diagnostics, leaves this module.
pub(crate) fn checked_read(home: &Path) -> Result<Option<String>, SettingsError> {
    // Refuse redirecting the settings writer through a home directory alias.
    for ancestor in home.ancestors().filter(|path| !path.as_os_str().is_empty()) {
        let metadata =
            std::fs::symlink_metadata(ancestor).map_err(|_| SettingsError::Unavailable)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || crate::platform::metadata_is_reparse(&metadata)
        {
            return Err(SettingsError::Unavailable);
        }
    }
    crate::platform::read_takeover_bytes(&home.join("config.toml"))?
        .map(|bytes| String::from_utf8(bytes).map_err(|_| SettingsError::Invalid))
        .transpose()
}

pub(crate) fn revision(text: Option<&str>) -> String {
    match text {
        Some(text) => format!("{:x}", Sha256::digest(text.as_bytes())),
        None => "missing".into(),
    }
}

pub(crate) fn read_snapshot(
    home: &Path,
    account_ids: &[String],
) -> Result<(Option<String>, SettingsSnapshot), SettingsError> {
    let original = checked_read(home)?;
    let (config, gate_weekly_pct_max) = match original.as_deref() {
        Some(text) => {
            Config::parse_with_weekly_gate_limit(text).map_err(|_| SettingsError::Invalid)?
        }
        None => {
            let config = Config::default();
            let limit = config.routing.gate_weekly_near_reset_pct;
            (config, limit)
        }
    };
    let settings = SettingsSnapshot {
        revision: revision(original.as_deref()),
        theme: match config.tray.theme {
            crate::config::TrayTheme::Light => Theme::Light,
            crate::config::TrayTheme::Dark => Theme::Dark,
            crate::config::TrayTheme::System => Theme::System,
        },
        language: match config.ui.language {
            crate::config::UiLanguage::Ko => Language::Ko,
            crate::config::UiLanguage::En => Language::En,
        },
        limit_layout: LimitLayout::of(config.tray.limit_layout),
        limit_text: LimitText::of(config.tray.limit_text),
        private_names: config.tray.private_names,
        burst_new_sessions: config.tray.burst_new_sessions,
        spread_threshold: config.routing.spread_threshold,
        codex_reset_at: config.routing.codex_reset_at,
        claude_reset_at: config.routing.claude_reset_at,
        gate_weekly_pct: config.routing.gate_weekly_pct,
        gate_weekly_near_reset_pct: config.routing.gate_weekly_near_reset_pct,
        gate_weekly_pct_max,
        codex_speed: config.codex_speed,
        codex_pace: config.codex_pace,
        accounts: account_ids
            .iter()
            .map(|id| {
                let spread_threshold = config
                    .accounts
                    .get(id)
                    .and_then(|account| account.spread_threshold);
                (
                    id.clone(),
                    AccountSettings {
                        spread_threshold,
                        quota_policy: config.accounts.get(id).and_then(|a| a.quota_policy),
                    },
                )
            })
            .collect(),
        runtime: None,
    };
    Ok((original, settings))
}

fn table<'a>(
    parent: &'a mut dyn TableLike,
    name: &str,
) -> Result<&'a mut dyn TableLike, SettingsError> {
    parent
        .entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or(SettingsError::Invalid)
}

fn put(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(previous) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = previous.decor().clone();
    }
    table.insert(key, Item::Value(value));
}

pub(crate) fn prepare_edit(
    original: Option<&str>,
    mut snapshot: SettingsSnapshot,
    patch: &SettingsPatch,
    account_defaults: &BTreeMap<String, crate::config::AccountConfig>,
) -> Result<(String, SettingsSnapshot), SettingsError> {
    if snapshot.revision != patch.revision {
        return Err(SettingsError::Conflict);
    }
    if patch
        .spread_threshold
        .is_some_and(|v| v == 0 || i64::try_from(v).is_err())
    {
        return Err(SettingsError::Invalid);
    }
    if patch
        .gate_weekly_pct
        .is_some_and(|pct| !(0.0..=snapshot.gate_weekly_pct_max).contains(&pct))
    {
        return Err(SettingsError::Invalid);
    }
    for (id, account) in &patch.accounts {
        if account.quota_policy.is_some()
            || !snapshot.accounts.contains_key(id)
            || account
                .spread_threshold
                .is_some_and(|v| v == 0 || i64::try_from(v).is_err())
        {
            return Err(SettingsError::Invalid);
        }
    }
    let mut doc: DocumentMut = original
        .unwrap_or_default()
        .parse()
        .map_err(|_| SettingsError::Invalid)?;
    // 같은 정책을 재적용할 때 TOML 줄바꿈이나 따옴표만 바뀌는 쓰기를 피한다.
    let unchanged =
        (patch.codex_pace.as_ref() == Some(&snapshot.codex_pace)).then(|| doc.to_string());
    if let Some(pace) = &patch.codex_pace {
        if (pace.mode != CodexPaceMode::Off && pace.until <= chrono::Utc::now().timestamp())
            || pace
                .accounts
                .iter()
                .any(|id| !snapshot.accounts.contains_key(id))
        {
            return Err(SettingsError::Invalid);
        }
        if !pace.use_reserve {
            doc.as_table_mut().remove("codex_pace_use_reserve");
        }
        if *pace != snapshot.codex_pace {
            if pace.after_goal {
                put(
                    doc.as_table_mut(),
                    "codex_pace_after_goal",
                    pace.reserve_key().into(),
                );
            } else {
                doc.as_table_mut().remove("codex_pace_after_goal");
            }
            if pace.account_first {
                put(doc.as_table_mut(), "codex_pace_account_first", true.into());
            } else {
                doc.as_table_mut().remove("codex_pace_account_first");
            }
            if pace.use_reserve {
                put(
                    doc.as_table_mut(),
                    "codex_pace_use_reserve",
                    pace.reserve_key().into(),
                );
            }
            let entry = table(doc.as_table_mut(), "codex_pace")?;
            entry.remove("use_reserve");
            entry.remove("account_first");
            entry.remove("after_goal");
            let mode = match pace.mode {
                CodexPaceMode::Off => "off",
                CodexPaceMode::Balance => "balance",
                CodexPaceMode::Boost => "boost",
            };
            put(entry, "mode", mode.into());
            put(entry, "until", pace.until.into());
            put(entry, "slow_fast", pace.slow_fast.into());
            let ids: toml_edit::Array = pace.accounts.iter().map(String::as_str).collect();
            put(entry, "accounts", ids.into());
            snapshot.codex_pace.clone_from(pace);
        }
    }
    for (id, speed) in &patch.codex_speed {
        if !id.starts_with("cx-") || !snapshot.accounts.contains_key(id) {
            return Err(SettingsError::Invalid);
        }
        if let Some(speed) = speed {
            if speed.until <= chrono::Utc::now().timestamp() {
                return Err(SettingsError::Invalid);
            }
            let mut entry = toml_edit::InlineTable::new();
            let mode = match speed.mode {
                CodexSpeedMode::Fast => "fast",
                CodexSpeedMode::Standard => "standard",
            };
            entry.insert("mode", mode.into());
            entry.insert("until", speed.until.into());
            put(table(doc.as_table_mut(), "codex_speed")?, id, entry.into());
            snapshot.codex_speed.insert(id.clone(), *speed);
        } else if snapshot.codex_speed.remove(id).is_some() {
            table(doc.as_table_mut(), "codex_speed")?.remove(id);
        }
    }
    if let Some(theme) = patch.theme {
        put(
            table(doc.as_table_mut(), "tray")?,
            "theme",
            Value::from(theme.as_str()),
        );
        snapshot.theme = theme;
    }
    if let Some(language) = patch.language {
        put(
            table(doc.as_table_mut(), "ui")?,
            "language",
            Value::from(language.as_str()),
        );
        snapshot.language = language;
    }
    if let Some(layout) = patch.limit_layout {
        put(
            table(doc.as_table_mut(), "tray")?,
            "limit_layout",
            Value::from(layout.as_str()),
        );
        snapshot.limit_layout = layout;
    }
    if let Some(text) = patch.limit_text {
        put(
            table(doc.as_table_mut(), "tray")?,
            "limit_text",
            Value::from(text.as_str()),
        );
        snapshot.limit_text = text;
    }
    if let Some(on) = patch.private_names {
        put(
            table(doc.as_table_mut(), "tray")?,
            "private_names",
            Value::from(on),
        );
        snapshot.private_names = on;
    }
    if let Some(threshold) = patch.burst_new_sessions {
        put(
            table(doc.as_table_mut(), "tray")?,
            "burst_new_sessions",
            Value::from(i64::from(threshold)),
        );
        snapshot.burst_new_sessions = threshold;
    }
    if let Some(threshold) = patch.spread_threshold {
        put(
            table(doc.as_table_mut(), "routing")?,
            "spread_threshold",
            Value::from(threshold as i64),
        );
        snapshot.spread_threshold = threshold;
    }
    for (key, at, saved) in [
        (
            "codex_reset_at",
            patch.codex_reset_at,
            &mut snapshot.codex_reset_at,
        ),
        (
            "claude_reset_at",
            patch.claude_reset_at,
            &mut snapshot.claude_reset_at,
        ),
    ] {
        let Some(at) = at else { continue };
        let now = chrono::Utc::now().timestamp();
        if at != 0 && (at <= now || at > now + 366 * 86400) {
            return Err(SettingsError::Invalid);
        }
        put(table(doc.as_table_mut(), "routing")?, key, Value::from(at));
        *saved = at;
    }
    if let Some(pct) = patch.gate_weekly_pct {
        put(
            table(doc.as_table_mut(), "routing")?,
            "gate_weekly_pct",
            Value::from(pct),
        );
    }
    for (id, account) in &patch.accounts {
        let exists = doc
            .get("accounts")
            .and_then(Item::as_table_like)
            .and_then(|accounts| accounts.get(id))
            .is_some();
        if exists || account.spread_threshold.is_some() {
            let account_table = table(table(doc.as_table_mut(), "accounts")?, id)?;
            if !exists {
                // Creating an account config section also activates its other
                // defaults at startup. Preserve the existing durable metadata.
                let defaults = account_defaults.get(id).ok_or(SettingsError::Invalid)?;
                if defaults.drain {
                    put(account_table, "drain", Value::from(true));
                }
                if defaults.allow_credits {
                    put(account_table, "allow_credits", Value::from(true));
                }
                if defaults.reserve_5h != 0 {
                    put(
                        account_table,
                        "reserve_5h",
                        Value::from(i64::from(defaults.reserve_5h)),
                    );
                }
                if defaults.reserve_7d != 0 {
                    put(
                        account_table,
                        "reserve_7d",
                        Value::from(i64::from(defaults.reserve_7d)),
                    );
                }
            }
            match account.spread_threshold {
                Some(threshold) => put(
                    account_table,
                    "spread_threshold",
                    Value::from(threshold as i64),
                ),
                None => {
                    account_table.remove("spread_threshold");
                }
            }
        }
        snapshot
            .accounts
            .get_mut(id)
            .ok_or(SettingsError::Invalid)?
            .spread_threshold = account.spread_threshold;
    }
    let mut updated = doc.to_string();
    if unchanged.as_ref() == Some(&updated) {
        updated = original.unwrap_or_default().to_owned();
    }
    // Validate the candidate with the same parser startup uses. An inline or
    // dotted TOML representation must round-trip before it can be persisted.
    let candidate = Config::parse_text(&updated).map_err(|_| SettingsError::Invalid)?;
    if patch.theme.is_some_and(|theme| {
        !matches!(
            (theme, candidate.tray.theme),
            (Theme::Light, crate::config::TrayTheme::Light)
                | (Theme::Dark, crate::config::TrayTheme::Dark)
                | (Theme::System, crate::config::TrayTheme::System)
        )
    }) || patch.language.is_some_and(|language| {
        !matches!(
            (language, candidate.ui.language),
            (Language::Ko, crate::config::UiLanguage::Ko)
                | (Language::En, crate::config::UiLanguage::En)
        )
    }) || patch
        .limit_layout
        .is_some_and(|layout| layout != LimitLayout::of(candidate.tray.limit_layout))
        || patch
            .limit_text
            .is_some_and(|text| text != LimitText::of(candidate.tray.limit_text))
        || patch
            .private_names
            .is_some_and(|on| on != candidate.tray.private_names)
        || patch
            .burst_new_sessions
            .is_some_and(|threshold| threshold != candidate.tray.burst_new_sessions)
        || patch
            .spread_threshold
            .is_some_and(|threshold| threshold != candidate.routing.spread_threshold)
        || patch
            .codex_reset_at
            .is_some_and(|at| at != candidate.routing.codex_reset_at)
        || patch
            .claude_reset_at
            .is_some_and(|at| at != candidate.routing.claude_reset_at)
        || patch.gate_weekly_pct.is_some_and(|pct| {
            pct != candidate.routing.gate_weekly_pct
                || candidate.routing.gate_weekly_near_reset_pct != snapshot.gate_weekly_pct_max
        })
        || candidate.codex_speed != snapshot.codex_speed
        || candidate.codex_pace != snapshot.codex_pace
        || patch.accounts.iter().any(|(id, account)| {
            candidate
                .accounts
                .get(id)
                .and_then(|entry| entry.spread_threshold)
                != account.spread_threshold
        })
    {
        return Err(SettingsError::Invalid);
    }
    snapshot.gate_weekly_pct = candidate.routing.gate_weekly_pct;
    snapshot.gate_weekly_near_reset_pct = candidate.routing.gate_weekly_near_reset_pct;
    snapshot.revision = revision(Some(&updated));
    Ok((updated, snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(original: &str) -> SettingsSnapshot {
        let (config, gate_weekly_pct_max) = Config::parse_with_weekly_gate_limit(original).unwrap();
        SettingsSnapshot {
            revision: revision(Some(original)),
            theme: Theme::Light,
            language: Language::Ko,
            limit_layout: LimitLayout::Stacked,
            limit_text: LimitText::Inline,
            private_names: false,
            burst_new_sessions: 30,
            spread_threshold: config.routing.spread_threshold,
            codex_reset_at: config.routing.codex_reset_at,
            claude_reset_at: config.routing.claude_reset_at,
            gate_weekly_pct: config.routing.gate_weekly_pct,
            gate_weekly_near_reset_pct: config.routing.gate_weekly_near_reset_pct,
            gate_weekly_pct_max,
            codex_speed: config.codex_speed,
            codex_pace: config.codex_pace,
            accounts: BTreeMap::from([(
                "synthetic".into(),
                AccountSettings {
                    quota_policy: None,
                    spread_threshold: Some(4),
                },
            )]),
            runtime: None,
        }
    }

    #[test]
    fn codex_pace_patch_requires_an_explicit_policy_and_accepts_legacy_snapshots() {
        use serde_json::json;

        let mut wire = serde_json::to_value(snapshot("")).unwrap();
        assert_eq!(
            wire.as_object_mut().unwrap().remove("codex_pace"),
            Some(
                json!({"mode":"off","until":0,"slow_fast":false,"use_reserve":false,"accounts":[]})
            )
        );
        wire["runtime"] = json!({
            "burst_new_sessions":30,"spread_threshold":2,"account_spread_thresholds":{}
        });
        let legacy: SettingsSnapshot = serde_json::from_value(wire).unwrap();
        assert_eq!(legacy.codex_pace, CodexPace::default());
        let runtime = legacy.runtime.unwrap();
        assert_eq!(runtime.codex_pace, CodexPace::default());
        assert!(runtime.codex_pace_status.is_empty());

        for invalid in [
            json!(null),
            json!({"mode":"boost","until":42,"accounts":["cx-123abc"]}),
            json!({"mode":"balance","slow_fast":true,"accounts":["cx-123abc"]}),
            json!({"mode":"balance","until":42,"slow_fast":true}),
            json!({"mode":"auto","until":42,"slow_fast":false,"accounts":["cx-123abc"]}),
            json!({"mode":"off","until":0,"slow_fast":false,"accounts":[],"extra":1}),
        ] {
            assert!(
                serde_json::from_value::<SettingsPatch>(json!({
                    "revision":"unused","codex_pace":invalid
                }))
                .is_err()
            );
        }
        assert!(
            serde_json::from_value::<SettingsPatch>(json!({
                "revision":"unused","codex_pace_status":{}
            }))
            .is_err()
        );
    }

    #[test]
    fn codex_pace_reserve_requires_explicit_activation_and_clears_on_stop() {
        use serde_json::json;
        let until = chrono::Utc::now().timestamp() + 600;
        let text = format!(
            "[codex_pace]\nmode='balance'\nuntil={until}\nslow_fast=false\naccounts=['cx-123abc']"
        );
        let mut state = snapshot(&text);
        assert_eq!(json!(state.codex_pace)["use_reserve"], false);
        assert_eq!(json!(CodexPace::default())["use_reserve"], false);
        assert!(Config::parse_text(&format!("codex_pace_use_reserve=1\n{text}")).is_err());
        assert!(
            Config::parse_text(&format!(
                "codex_pace_use_reserve=true\n{text}\nuse_reserve=false"
            ))
            .is_err()
        );
        state
            .accounts
            .insert("cx-123abc".into(), state.accounts["synthetic"].clone());
        let mut plan = state.codex_pace.clone();
        plan.use_reserve = true;
        let patch =
            serde_json::from_value(json!({"revision":state.revision,"codex_pace":plan})).unwrap();
        let (saved, state) = prepare_edit(Some(&text), state, &patch, &BTreeMap::new()).unwrap();
        assert_eq!(Config::parse_text(&saved).unwrap().codex_pace, plan);
        for (field, value) in [
            ("mode", toml_edit::value("boost")),
            ("until", toml_edit::value(until + 1)),
            ("slow_fast", toml_edit::value(true)),
            (
                "accounts",
                toml_edit::value(["cx-456def"].into_iter().collect::<toml_edit::Array>()),
            ),
        ] {
            let mut edited: DocumentMut = saved.parse().unwrap();
            edited["codex_pace"][field] = value;
            assert!(
                !Config::parse_text(&edited.to_string())
                    .unwrap()
                    .codex_pace
                    .use_reserve
            );
        }
        for stale in [
            format!("codex_pace_account_first=true\n{saved}"),
            format!("codex_pace_use_reserve=true\n{text}"),
        ] {
            assert!(!Config::parse_text(&stale).unwrap().codex_pace.use_reserve);
        }
        let off = format!(
            "codex_pace_use_reserve='{}'\n[codex_pace]\nmode='off'\nuntil=0\nslow_fast=false\naccounts=[]",
            plan.reserve_key()
        );
        let stopped = snapshot(&off);
        assert_eq!(stopped.codex_pace, CodexPace::default());
        let stop = serde_json::from_value(
            json!({"revision":stopped.revision,"codex_pace":CodexPace::default()}),
        )
        .unwrap();
        let (clean, _) = prepare_edit(Some(&off), stopped, &stop, &BTreeMap::new()).unwrap();
        assert!(!clean.contains("use_reserve"));
        let clear = serde_json::from_value(
            json!({"revision":state.revision,"codex_pace":CodexPace::default()}),
        )
        .unwrap();
        let (cleared, _) = prepare_edit(Some(&saved), state, &clear, &BTreeMap::new()).unwrap();
        assert!(!cleared.contains("use_reserve"));
    }

    #[test]
    fn codex_pace_grace_roundtrips_without_changing_legacy_expiry() {
        let mut state = snapshot("");
        state
            .accounts
            .insert("cx-123abc".into(), state.accounts["synthetic"].clone());
        let goal = chrono::Utc::now().timestamp() + 600;
        let mut plan = CodexPace {
            mode: CodexPaceMode::Balance,
            after_goal: true,
            until: goal + CodexPace::GRACE,
            accounts: vec!["cx-123abc".into()],
            use_reserve: true,
            ..Default::default()
        };
        for enabled in [true, false] {
            plan.after_goal = enabled;
            let patch = serde_json::from_value(
                serde_json::json!({"revision":state.revision,"codex_pace":plan}),
            )
            .unwrap();
            let (saved, _) =
                prepare_edit(Some(""), state.clone(), &patch, &BTreeMap::new()).unwrap();
            let parsed = Config::parse_text(&saved).unwrap().codex_pace;
            assert_eq!(parsed, plan);
            assert_eq!(parsed.goal_at(), if enabled { goal } else { plan.until });
            let mut old: DocumentMut = saved.parse().unwrap();
            assert!(old["codex_pace"].get("after_goal").is_none());
            old["codex_pace"]["until"] = toml_edit::value(goal);
            let changed = Config::parse_text(&old.to_string()).unwrap().codex_pace;
            assert!(!changed.after_goal && !changed.use_reserve);
        }
    }
    #[test]
    fn codex_pace_priority_keeps_the_legacy_plan_readable() {
        use serde_json::json;
        // 6680af93의 계획은 알 수 없는 필드를 거절하고, 최상위 설정은 보존한다.
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyPace {
            mode: CodexPaceMode,
            until: i64,
            slow_fast: bool,
            accounts: Vec<String>,
        }
        let until = chrono::Utc::now().timestamp() + 600;
        for text in ["", "[tray]\ntheme='dark'"] {
            let mut state = snapshot(text);
            state
                .accounts
                .insert("cx-123abc".into(), state.accounts["synthetic"].clone());
            let mut plan = CodexPace {
                mode: CodexPaceMode::Boost,
                until,
                slow_fast: false,
                account_first: true,
                after_goal: false,
                use_reserve: true,
                accounts: vec!["cx-123abc".into()],
            };
            let patch =
                serde_json::from_value(json!({"revision":state.revision,"codex_pace":plan}))
                    .unwrap();
            let (saved, mut state) =
                prepare_edit(Some(text), state, &patch, &BTreeMap::new()).unwrap();
            assert_eq!(Config::parse_text(&saved).unwrap().codex_pace, plan);
            let legacy = toml::from_str::<toml::Value>(&saved).unwrap();
            assert!(legacy["codex_pace"].get("account_first").is_none());
            let old: LegacyPace = legacy["codex_pace"].clone().try_into().unwrap();
            assert_eq!(old.mode, plan.mode);
            assert_eq!(old.until, plan.until);
            assert_eq!(old.slow_fast, plan.slow_fast);
            assert_eq!(old.accounts, plan.accounts);
            let mut edited: DocumentMut = saved.parse().unwrap();
            edited["codex_pace"]["until"] = toml_edit::value(until + 30);
            let restored = Config::parse_text(&edited.to_string()).unwrap();
            assert!(restored.codex_pace.account_first);
            assert!(!restored.codex_pace.use_reserve);
            assert_eq!(restored.codex_pace.until, until + 30);
            // 구판은 최상위 키를 보존한 채 계획만 비우거나 꺼진 형태로 쓴다.
            let old_off = "codex_pace_use_reserve=true\ncodex_pace_account_first=true\n[codex_pace]\nmode='off'\nuntil=0\nslow_fast=false\naccounts=[]";
            assert_eq!(
                Config::parse_text(old_off).unwrap().codex_pace,
                CodexPace::default()
            );
            assert_eq!(
                Config::parse_text("codex_pace_account_first=true")
                    .unwrap()
                    .codex_pace,
                CodexPace::default()
            );
            plan.account_first = false;
            plan.use_reserve = false;
            let patch =
                serde_json::from_value(json!({"revision":state.revision,"codex_pace":plan}))
                    .unwrap();
            state
                .accounts
                .insert("cx-123abc".into(), state.accounts["synthetic"].clone());
            let (cleared, _) = prepare_edit(Some(&saved), state, &patch, &BTreeMap::new()).unwrap();
            assert!(!cleared.contains("account_first"));
            assert!(!cleared.contains("use_reserve"));
            assert_eq!(Config::parse_text(&cleared).unwrap().codex_pace, plan);
        }
    }

    #[test]
    fn codex_pace_equal_edits_keep_original_bytes_and_unrelated_edits_preserve_history() {
        use serde_json::json;

        let until = chrono::Utc::now().timestamp() + 600;
        let active = format!(
            "codex_pace = {{ mode = 'boost', until = {until}, slow_fast = false, accounts = ['cx-123abc'] }} # keep\r\n[tray]\r\ntheme = 'dark'"
        );
        for original in ["", "[tray]\r\ntheme = 'dark'", active.as_str()] {
            let mut state = snapshot(original);
            state
                .accounts
                .insert("cx-123abc".into(), state.accounts["synthetic"].clone());
            let patch = serde_json::from_value(json!({
                "revision":state.revision, "codex_pace":state.codex_pace
            }))
            .unwrap();
            let (edited, saved) =
                prepare_edit(Some(original), state, &patch, &BTreeMap::new()).unwrap();
            assert_eq!(edited, original);
            assert_eq!(saved.revision, patch.revision);
        }

        let expired = active.replace(&until.to_string(), "1");
        let state = snapshot(&expired);
        let patch =
            serde_json::from_value(json!({"revision":state.revision,"theme":"light"})).unwrap();
        let (edited, saved) =
            prepare_edit(Some(&expired), state.clone(), &patch, &BTreeMap::new()).unwrap();
        assert_eq!(saved.codex_pace, state.codex_pace);
        let clear = serde_json::from_value(json!({
            "revision":saved.revision, "codex_pace":CodexPace::default()
        }))
        .unwrap();
        let (cleared, saved) =
            prepare_edit(Some(&edited), saved, &clear, &BTreeMap::new()).unwrap();
        assert!(cleared.contains("# keep"));
        assert_eq!(saved.codex_pace, CodexPace::default());
    }

    #[test]
    fn codex_speed_patch_requires_a_known_mode_and_expiration() {
        for invalid in [
            serde_json::json!({"mode":"fast"}),
            serde_json::json!({"mode":"auto","until":42}),
            serde_json::json!({"mode":"standard","until":42,"extra":true}),
        ] {
            assert!(
                serde_json::from_value::<SettingsPatch>(serde_json::json!({
                    "revision":"unused", "codex_speed":{"cx-123abc":invalid}
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn live_store_rejects_stale_edits_and_never_opens_a_redirected_config() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/live-settings-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = crate::accounts::AccountStore::acquire(home.path()).unwrap();
        let initial = store.live_settings(None, |_| {}).unwrap();
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": initial.revision, "burst_new_sessions":42, "gate_weekly_pct":96.5
        }))
        .unwrap();
        let mut applied = false;
        let saved = store
            .live_settings(Some(&patch), |snapshot| {
                assert_eq!(
                    Config::load(home.path()).unwrap().tray.burst_new_sessions,
                    42
                );
                assert_eq!(snapshot.burst_new_sessions, 42);
                assert_eq!(snapshot.gate_weekly_pct, 96.5);
                assert_eq!(
                    Config::load(home.path()).unwrap().routing.gate_weekly_pct,
                    96.5
                );
                applied = true;
            })
            .unwrap();
        assert!(applied);
        assert!(matches!(
            store.live_settings(Some(&patch), |_| panic!("stale edit applied")),
            Err(SettingsError::Conflict)
        ));
        assert_ne!(saved.revision, patch.revision);
        let stale_external: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": saved.revision, "theme":"dark"
        }))
        .unwrap();
        let path = home.path().join("config.toml");
        let original = std::fs::read_to_string(&path).unwrap();
        let external = format!("{original}\n# an external user edit\n");
        qb_testkit::fixture::write_private(&path, external.as_bytes()).unwrap();
        assert!(matches!(
            store.live_settings(Some(&stale_external), |_| panic!(
                "external edit overwritten"
            )),
            Err(SettingsError::Conflict)
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
        std::fs::remove_file(&path).unwrap();
        // A directory at the config path is refused on either platform.
        std::fs::create_dir(&path).unwrap();
        assert!(
            store
                .live_settings(None, |_| panic!("unsafe path accepted"))
                .is_err()
        );
        assert!(path.is_dir());
        #[cfg(unix)]
        {
            std::fs::remove_dir(&path).unwrap();
            let outside = home.path().join("synthetic-target");
            qb_testkit::fixture::write_private(&outside, external.as_bytes()).unwrap();
            std::os::unix::fs::symlink(&outside, &path).unwrap();
            assert!(
                store
                    .live_settings(None, |_| panic!("symlink accepted"))
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(outside).unwrap(), external);
        }
        drop(store);
    }

    #[test]
    fn codex_reset_validates_only_explicit_changes() {
        let original = "[routing]\ncodex_reset_at = 1\n";
        let state = snapshot(original);
        let mut patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": state.revision, "spread_threshold": 8
        }))
        .unwrap();
        let now = chrono::Utc::now().timestamp();
        for at in [
            None,
            Some(0),
            Some(now + 3600),
            Some(now),
            Some(now + 367 * 86400),
        ] {
            patch.codex_reset_at = at;
            let result = prepare_edit(Some(original), state.clone(), &patch, &BTreeMap::new());
            if matches!(at, Some(t) if t == now || t > now+366*86400) {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().1.codex_reset_at, at.unwrap_or(1));
            }
        }
    }

    #[test]
    fn claude_reset_validates_only_explicit_changes() {
        let original = "[routing]\nclaude_reset_at = 1\n";
        let state = snapshot(original);
        let mut patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": state.revision, "spread_threshold": 8
        }))
        .unwrap();
        let now = chrono::Utc::now().timestamp();
        for at in [
            None,
            Some(0),
            Some(now + 3600),
            Some(now),
            Some(now + 367 * 86400),
        ] {
            patch.claude_reset_at = at;
            let result = prepare_edit(Some(original), state.clone(), &patch, &BTreeMap::new());
            if matches!(at, Some(t) if t == now || t > now+366*86400) {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().1.claude_reset_at, at.unwrap_or(1));
            }
        }
    }

    #[test]
    fn weekly_gate_edits_preserve_near_reset_and_other_settings() {
        let original = "[routing]\ngate_weekly_pct = 96.0 # regular\ngate_weekly_near_reset_pct = 95.0 # keep\nspread_threshold = 7\n[accounts.synthetic]\nreserve_7d = 25\n";
        let state = snapshot(original);
        assert_eq!(state.gate_weekly_pct_max, 95.0);
        assert_eq!(state.gate_weekly_near_reset_pct, 96.0);
        let mut patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": state.revision, "gate_weekly_pct": 95.0
        }))
        .unwrap();
        let (edited, result) =
            prepare_edit(Some(original), state.clone(), &patch, &BTreeMap::new()).unwrap();
        assert!(edited.contains("gate_weekly_pct = 95.0 # regular"));
        assert!(edited.contains("gate_weekly_near_reset_pct = 95.0 # keep"));
        assert!(edited.contains("spread_threshold = 7"));
        assert!(edited.contains("reserve_7d = 25"));
        assert_eq!(result.gate_weekly_pct, 95.0);
        assert_eq!(result.gate_weekly_near_reset_pct, 95.0);
        assert_eq!(result.spread_threshold, 7);
        for invalid in [-0.5, 95.5, 101.0, f64::NAN, f64::INFINITY] {
            patch.gate_weekly_pct = Some(invalid);
            assert!(matches!(
                prepare_edit(Some(original), state.clone(), &patch, &BTreeMap::new()),
                Err(SettingsError::Invalid)
            ));
        }
    }

    #[test]
    fn global_spread_edit_preserves_account_override_and_routing_comments() {
        let original = "[routing]\nspread_threshold = 5 # default spread\ngate_5h_pct = 91.0 # keep\n[accounts.synthetic]\nspread_threshold = 4 # per account\n";
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "spread_threshold": 8
        }))
        .unwrap();
        let (edited, state) =
            prepare_edit(Some(original), snapshot(original), &patch, &BTreeMap::new()).unwrap();
        assert!(edited.contains("spread_threshold = 8 # default spread"));
        assert!(edited.contains("gate_5h_pct = 91.0 # keep"));
        assert!(edited.contains("spread_threshold = 4 # per account"));
        let config = Config::parse_text(&edited).unwrap();
        assert_eq!(config.routing.spread_threshold, 8);
        assert_eq!(config.accounts["synthetic"].spread_threshold, Some(4));
        assert_eq!(state.spread_threshold, 8);
        assert_eq!(state.accounts["synthetic"].spread_threshold, Some(4));
        let invalid: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "spread_threshold": 0
        }))
        .unwrap();
        assert!(matches!(
            prepare_edit(
                Some(original),
                snapshot(original),
                &invalid,
                &BTreeMap::new()
            ),
            Err(SettingsError::Invalid)
        ));
    }

    #[test]
    fn valid_edits_preserve_comments_and_unedited_fields() {
        let original = "# header\n[tray]\ntheme = 'light' # current\n[accounts.synthetic]\nreserve_5h = 27 # keep\nspread_threshold = 4\n[other]\nfuture = true\n";
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "theme":"dark", "language":"en",
            "burst_new_sessions":32, "accounts":{"synthetic":{"spread_threshold":null}}
        }))
        .unwrap();
        let (edited, state) =
            prepare_edit(Some(original), snapshot(original), &patch, &BTreeMap::new()).unwrap();
        assert!(edited.contains("# header"));
        assert!(edited.contains("# current"));
        assert!(edited.contains("reserve_5h = 27 # keep"));
        assert!(edited.contains("future = true"));
        let config: Config = toml::from_str(&edited).unwrap();
        assert_eq!(config.tray.theme, crate::config::TrayTheme::Dark);
        assert_eq!(config.ui.language, crate::config::UiLanguage::En);
        assert_eq!(config.tray.burst_new_sessions, 32);
        assert_eq!(config.accounts["synthetic"].spread_threshold, None);
        assert_eq!(state.revision, revision(Some(&edited)));
    }

    #[test]
    fn private_names_turn_on_and_off_and_are_off_for_older_files() {
        let original = "[tray]\ntheme = 'dark' # keep\n";
        assert!(!Config::parse_text(original).unwrap().tray.private_names);
        let mut text = original.to_owned();
        for on in [true, false] {
            let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
                "revision": revision(Some(&text)), "private_names": on
            }))
            .unwrap();
            let (edited, result) =
                prepare_edit(Some(&text), snapshot(&text), &patch, &BTreeMap::new()).unwrap();
            assert!(edited.contains("theme = 'dark' # keep"));
            assert!(result.private_names == on);
            assert!(Config::parse_text(&edited).unwrap().tray.private_names == on);
            text = edited;
        }
    }

    #[test]
    fn tray_limit_edits_write_tray_keys_and_reject_unknown_values() {
        let original = "[tray]\ntheme = 'dark' # keep\n";
        let state = snapshot(original);
        assert_eq!(
            (state.limit_layout, state.limit_text),
            (LimitLayout::Stacked, LimitText::Inline)
        );
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "limit_layout":"side", "limit_text":"above"
        }))
        .unwrap();
        let (edited, result) =
            prepare_edit(Some(original), state, &patch, &BTreeMap::new()).unwrap();
        assert!(edited.contains("theme = 'dark' # keep"));
        let config = Config::parse_text(&edited).unwrap();
        assert_eq!(
            config.tray.limit_layout,
            crate::config::TrayLimitLayout::Side
        );
        assert_eq!(config.tray.limit_text, crate::config::TrayLimitText::Above);
        assert_eq!(
            (result.limit_layout, result.limit_text),
            (LimitLayout::Side, LimitText::Above)
        );
        // The page may only send known values; the lenient config reader is not a fallback.
        for (key, value) in [("limit_layout", "diagonal"), ("limit_text", "under")] {
            assert!(
                serde_json::from_value::<SettingsPatch>(serde_json::json!({
                    "revision": revision(Some(original)), key: value
                }))
                .is_err()
            );
        }
        // An older core omits both fields; the tray reads its defaults.
        let mut wire = serde_json::to_value(snapshot(original)).unwrap();
        let object = wire.as_object_mut().unwrap();
        object.remove("limit_layout");
        object.remove("limit_text");
        let old: SettingsSnapshot = serde_json::from_value(wire).unwrap();
        assert_eq!(
            (old.limit_layout, old.limit_text),
            (LimitLayout::Stacked, LimitText::Inline)
        );
    }

    #[test]
    fn new_override_preserves_legacy_metadata_and_null_does_not_create_section() {
        let original = "# new account section absent\n";
        let defaults = BTreeMap::from([(
            "synthetic".into(),
            crate::config::AccountConfig {
                drain: true,
                allow_credits: true,
                reserve_5h: 20,
                reserve_7d: 30,
                ..Default::default()
            },
        )]);
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "accounts":{"synthetic":{"spread_threshold":2}}
        }))
        .unwrap();
        let (edited, _) =
            prepare_edit(Some(original), snapshot(original), &patch, &defaults).unwrap();
        let config: Config = toml::from_str(&edited).unwrap();
        let account = &config.accounts["synthetic"];
        assert_eq!(account.spread_threshold, Some(2));
        assert_eq!((account.reserve_5h, account.reserve_7d), (20, 30));
        assert!(account.drain && account.allow_credits);
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision": revision(Some(original)), "accounts":{"synthetic":{"spread_threshold":null}}
        }))
        .unwrap();
        let (edited, _) =
            prepare_edit(Some(original), snapshot(original), &patch, &defaults).unwrap();
        assert!(!edited.contains("accounts"));
        assert_eq!(edited, original);
    }

    #[test]
    fn rejects_stale_revision_unknown_account_invalid_spread_and_unsupported_fields() {
        let original = "";
        for (rev, id, spread) in [
            ("stale".into(), "synthetic", 2),
            (revision(Some(original)), "unknown", 2),
            (revision(Some(original)), "synthetic", 0),
        ] {
            let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
                "revision":rev, "accounts":{(id):{"spread_threshold":spread}}
            }))
            .unwrap();
            assert!(
                prepare_edit(Some(original), snapshot(original), &patch, &BTreeMap::new()).is_err()
            );
        }
        for patch in [
            serde_json::json!({"revision":"missing","theme":"invalid"}),
            serde_json::json!({"revision":"missing","admin_port":5}),
            serde_json::json!({"revision":"missing","accounts":{"synthetic":{}}}),
        ] {
            assert!(serde_json::from_value::<SettingsPatch>(patch).is_err());
        }
    }
}
