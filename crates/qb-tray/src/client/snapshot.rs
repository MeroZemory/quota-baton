//! Bounded capture/import of the real admin DTOs. Offline decoding performs no IO.

use std::{io::Write, time::SystemTime};

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{AdminClient, HealthResponse, PresentationSnapshot as TraySnapshot};
use qb_tray::dashboard_model::{
    ActivityResponse, DashboardSnapshot, SessionsResponse, UsageHistory,
};

pub const MAX_COMPONENT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotBundleV1 {
    pub schema_version: u32,
    pub capture_started_at: DateTime<Utc>,
    pub capture_completed_at: DateTime<Utc>,
    pub utc_offset_seconds: i32,
    pub consistency: Consistency,
    pub session_details: DetailCoverage,
    pub query: Query,
    pub health: HealthResponse,
    pub state: TraySnapshot,
    pub sessions: SessionsResponse,
    pub activity: ActivityResponse,
    pub usage_history: UsageHistory,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Consistency {
    IndependentReads,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailCoverage {
    NotCaptured,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub sessions_range: String,
    pub activity_days: u8,
    pub activity_limit: u16,
    pub usage_hours: u8,
}

#[derive(Debug, thiserror::Error)]
enum SnapshotError {
    #[error("Snapshot exceeds its size limit")]
    TooLarge,
    #[error("Snapshot format is invalid")]
    Invalid,
    #[error("Snapshot schema version is unsupported")]
    UnsupportedVersion,
    #[error("Snapshot contains a disallowed field")]
    DisallowedField,
    #[error("Unable to capture a required core response")]
    Request,
}

/// Read the same five admin DTOs used by the live tray/dashboard. Each read is
/// bounded; these independent requests do not form a transactional core cut.
pub async fn capture(client: &AdminClient) -> anyhow::Result<SnapshotBundleV1> {
    let started = Local::now();
    let health = async {
        let value = client
            .dashboard_value("/admin/v1/health")
            .await
            .map_err(|_| SnapshotError::Request)?;
        required_health(&value)?;
        serde_json::from_value(value).map_err(|_| SnapshotError::Invalid)
    };
    let state = async {
        let value = client
            .dashboard_value("/admin/v1/state")
            .await
            .map_err(|_| SnapshotError::Request)?;
        AdminClient::decode_dashboard(value, "accounts").map_err(|_| SnapshotError::Invalid)
    };
    let sessions = async {
        client
            .dashboard_sessions(qb_tray::state::Range::All)
            .await
            .map_err(|_| SnapshotError::Request)
    };
    let activity = async {
        client
            .dashboard_activity(7)
            .await
            .map_err(|_| SnapshotError::Request)
    };
    let usage = async {
        client
            .dashboard_usage_history()
            .await
            .map_err(|_| SnapshotError::Request)
    };
    let (health, mut state, sessions, activity, usage_history) =
        tokio::try_join!(health, state, sessions, activity, usage)?;
    allowlist_state(&mut state)?;
    let bundle = SnapshotBundleV1 {
        schema_version: 1,
        capture_started_at: started.to_utc(),
        capture_completed_at: Utc::now(),
        utc_offset_seconds: started.offset().local_minus_utc(),
        consistency: Consistency::IndependentReads,
        session_details: DetailCoverage::NotCaptured,
        query: Query {
            sessions_range: "all".into(),
            activity_days: 7,
            activity_limit: 2000,
            usage_hours: 48,
        },
        health,
        state,
        sessions,
        activity,
        usage_history,
    };
    // Check total encoded size and the actual serialized privacy boundary.
    encode(&bundle)?;
    Ok(bundle)
}

/// Pure bounded bytes -> the existing AdminClient DTOs. No home or client is opened.
pub fn decode(bytes: &[u8]) -> anyhow::Result<SnapshotBundleV1> {
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(SnapshotError::TooLarge.into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| SnapshotError::Invalid)?;
    reject_credentials(&value)?;
    required_health(&value["health"])?;
    for (component, field) in [
        ("state", "accounts"),
        ("sessions", "sessions"),
        ("activity", "events"),
        ("usage_history", "accounts"),
    ] {
        if !value[component][field].is_array() {
            return Err(SnapshotError::Invalid.into());
        }
    }
    let bundle: SnapshotBundleV1 =
        serde_json::from_value(value).map_err(|_| SnapshotError::Invalid)?;
    bundle.validate()?;
    Ok(bundle)
}

/// Serialize only the decoded DTO bundle, never raw endpoint JSON or a client.
pub fn encode(bundle: &SnapshotBundleV1) -> anyhow::Result<Vec<u8>> {
    bundle.validate()?;
    let bytes = serialize_limited(bundle, MAX_BUNDLE_BYTES, true)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| SnapshotError::Invalid)?;
    reject_credentials(&value)?;
    Ok(bytes)
}

impl SnapshotBundleV1 {
    /// Project the explicitly sanitized legacy archive shape. Raw live polling
    /// retains the complete typed account and object source separately.
    pub fn project(&self, now: SystemTime) -> anyhow::Result<DashboardSnapshot> {
        self.validate()?;
        let bytes = serialize_limited(&self.state, MAX_COMPONENT_BYTES, true)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| SnapshotError::Invalid)?;
        let accounts = qb_tray::v2::project(text, now).map_err(|_| SnapshotError::Invalid)?;
        let mut data = DashboardSnapshot::new(accounts);
        data.data_at = Some(self.capture_completed_at);
        data.sessions = self.sessions.clone();
        data.activity = self.activity.events.clone();
        data.activity_truncated = self.activity.truncated;
        data.usage = self.usage_history.clone();
        data.connection.core_ok = self.health.ok;
        // The projection retains its initial presentation state; this file
        // does not claim a live SSE connection or historical stream status.
        Ok(data)
    }

    fn validate(&self) -> Result<(), SnapshotError> {
        if self.schema_version != 1 {
            return Err(SnapshotError::UnsupportedVersion);
        }
        if chrono::FixedOffset::east_opt(self.utc_offset_seconds).is_none()
            || self.query.sessions_range != "all"
            || self.query.activity_days != 7
            || self.query.activity_limit != 2000
            || self.query.usage_hours != 48
        {
            return Err(SnapshotError::Invalid);
        }
        validate_state(&self.state)?;
        for event in &self.activity.events {
            for plan in [&event.data.previous_plan, &event.data.new_plan]
                .into_iter()
                .flatten()
            {
                if serde_json::from_value::<qb_core::dashboard::history::PlanName>(Value::String(
                    plan.clone(),
                ))
                .is_err()
                {
                    return Err(SnapshotError::DisallowedField);
                }
            }
        }
        for component in [
            serialize_limited(&self.health, MAX_COMPONENT_BYTES, false),
            serialize_limited(&self.state, MAX_COMPONENT_BYTES, false),
            serialize_limited(&self.sessions, MAX_COMPONENT_BYTES, false),
            serialize_limited(&self.activity, MAX_COMPONENT_BYTES, false),
            serialize_limited(&self.usage_history, MAX_COMPONENT_BYTES, false),
        ] {
            component?;
        }
        Ok(())
    }
}

fn required_health(value: &Value) -> Result<(), SnapshotError> {
    if !value["ok"].is_boolean()
        || !value["version"].is_string()
        || value["pid"].as_u64().is_none()
        || !value["started_at"].is_string()
    {
        return Err(SnapshotError::Invalid);
    }
    Ok(())
}

const HEALTH: &[&str] = &["kind", "reason", "scope", "until", "since"];
const CREDITS: &[&str] = &["has_credits", "unlimited", "balance", "serving"];
const QUOTA_COOLING: &[&str] = &["window", "reset_at", "started_at"];
const REASONS: &[&str] = &[
    "plan_without_claude_code",
    "quota",
    "rate",
    "auth",
    "permission",
    "payment",
    "store_error",
    "link_stale",
    "unknown",
];

fn retain_fields(value: &mut Value, fields: &[&str]) -> Result<(), SnapshotError> {
    if value.is_null() {
        return Ok(());
    }
    let object = value.as_object_mut().ok_or(SnapshotError::Invalid)?;
    object.retain(|key, _| fields.contains(&key.as_str()));
    Ok(())
}

fn allowlist_state(state: &mut TraySnapshot) -> Result<(), SnapshotError> {
    if let Some(pools) = &mut state.pools {
        for pool in pools.claude.iter_mut().chain(pools.codex.iter_mut()) {
            if let Some(cooling) = &mut pool.cooling {
                cooling.retain(|reason| REASONS.contains(&reason));
            }
        }
    }
    for account in &mut state.accounts {
        retain_fields(&mut account.health, HEALTH)?;
        if let Some(credits) = &mut account.credits {
            retain_fields(credits, CREDITS)?;
        }
        if let Some(cooling) = &mut account.quota_cooling {
            retain_fields(cooling, QUOTA_COOLING)?;
        }
    }
    validate_state(state)
}

fn object_fields<'a>(
    value: &'a Value,
    allowed: &[&str],
) -> Result<Option<&'a serde_json::Map<String, Value>>, SnapshotError> {
    if value.is_null() {
        return Ok(None);
    }
    let object = value.as_object().ok_or(SnapshotError::Invalid)?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(SnapshotError::DisallowedField);
    }
    Ok(Some(object))
}

fn text_fields(value: &Value, allowed: &[&str]) -> Result<(), SnapshotError> {
    if let Some(object) = object_fields(value, allowed)?
        && object.values().any(|v| !v.is_null() && !v.is_string())
    {
        return Err(SnapshotError::Invalid);
    }
    Ok(())
}

fn validate_state(state: &TraySnapshot) -> Result<(), SnapshotError> {
    // Typed counters validate unsigned/null shapes during raw deserialization.
    // Unknown reason names still require the capture allowlist, even though the
    // transport preserves them for forward compatibility.
    if let Some(pools) = &state.pools {
        for pool in pools.claude.iter().chain(pools.codex.iter()) {
            if let Some(cooling) = &pool.cooling
                && cooling.iter().any(|(reason, _)| !REASONS.contains(&reason))
            {
                return Err(SnapshotError::DisallowedField);
            }
        }
    }
    for account in &state.accounts {
        if let Some(subscription) = &account.subscription {
            use qb_proto::AdminSubscription;
            let dates: Vec<&str> = match (subscription, account.provider.as_str()) {
                (AdminSubscription::Claude { created_at }, "claude") => vec![created_at],
                (
                    AdminSubscription::Codex {
                        active_start,
                        active_until,
                        last_checked,
                    },
                    "codex",
                ) => [active_start, active_until, last_checked]
                    .into_iter()
                    .filter_map(|s| s.as_deref())
                    .collect(),
                _ => return Err(SnapshotError::Invalid),
            };
            if dates
                .iter()
                .any(|date| DateTime::parse_from_rfc3339(date).is_err())
            {
                return Err(SnapshotError::Invalid);
            }
        }
        text_fields(&account.health, HEALTH)?;
        if let Some(credits) = &account.credits
            && let Some(fields) = object_fields(credits, CREDITS)?
        {
            for (name, value) in fields {
                if !value.is_null()
                    && !(if name == "balance" {
                        value.is_number()
                    } else {
                        value.is_boolean()
                    })
                {
                    return Err(SnapshotError::Invalid);
                }
            }
        }
        if let Some(cooling) = &account.quota_cooling {
            text_fields(cooling, QUOTA_COOLING)?;
        }
    }
    Ok(())
}

fn reject_credentials(value: &Value) -> Result<(), SnapshotError> {
    match value {
        Value::Object(object) => {
            for (name, value) in object {
                let key: String = name
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|ch| ch.to_ascii_lowercase())
                    .collect();
                if matches!(
                    key.as_str(),
                    "accesstoken"
                        | "refreshtoken"
                        | "idtoken"
                        | "admintoken"
                        | "authtoken"
                        | "token"
                        | "apikey"
                        | "clientkey"
                        | "privatekey"
                        | "clientsecret"
                        | "authorization"
                        | "cookie"
                        | "setcookie"
                        | "password"
                        | "credentials"
                ) {
                    return Err(SnapshotError::DisallowedField);
                }
                reject_credentials(value)?;
            }
        }
        Value::Array(array) => {
            for value in array {
                reject_credentials(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct LimitedWriter {
    bytes: Vec<u8>,
    remaining: usize,
    exceeded: bool,
    retain: bool,
}

impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            self.exceeded = true;
            return Err(std::io::Error::other("snapshot size limit"));
        }
        self.remaining -= bytes.len();
        if self.retain {
            self.bytes.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialize_limited(
    value: &impl Serialize,
    limit: usize,
    retain: bool,
) -> Result<Vec<u8>, SnapshotError> {
    let mut writer = LimitedWriter {
        bytes: Vec::new(),
        remaining: limit,
        exceeded: false,
        retain,
    };
    if serde_json::to_writer(&mut writer, value).is_err() || writer.write_all(b"\n").is_err() {
        return Err(if writer.exceeded {
            SnapshotError::TooLarge
        } else {
            SnapshotError::Invalid
        });
    }
    Ok(writer.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read;

    fn wire_bundle() -> Value {
        let at = "2026-10-23T12:00:00Z";
        let usage_forecast = json!({"as_of":at,"observed_at":at,"earliest_window":"5h",
        "credit":null,"truncated":false,"windows":[{
            "name":"5h","window_seconds":18000,"observed_at":at,
            "used_pct":70.0,"reset_at":"2026-10-23T16:00:00Z",
            "awaiting_usage":false,"recent_pct_per_hour":12.0,"basis":"recent",
            "exhaustion_at":"2026-10-23T14:30:00Z","seconds_to_exhaustion":9000,
            "outcome":"exhaustion","changing":true,"truncated":false
        }]});
        let state = json!({
            "version":"synthetic","refresh_token":"private-canary-root",
            "pools":{"codex":{"eligible":1,"unavailable":0,
                "cooling":{"auth":1,"private-canary-pool":1}}},
            "accounts":[{"id":"cx-000001","provider":"codex","user_state":"active",
                "label":"Synthetic account","plan":"plus",
                "health":{"kind":"ready","access_token":"private-canary-health"},
                "source":{"kind":"oauth","dir":"private-canary-source"},
                "credits":{"has_credits":true,"unlimited":false,"balance":80.0,
                    "api_key":"private-canary-credit"},
                "credits_in_use":true,"allow_credits":true,
                "token_expires_at":"2026-10-24T12:00:00Z",
                "pacing":{"backoff_until":"2026-10-23T12:00:20Z","waiting":2},
                "quota_cooling":{"window":"5h","reset_at":"2026-10-23T16:00:00Z",
                    "started_at":at,"authorization":"private-canary-cooling"},
                "windows":[{"name":"5h","used_pct":70.0,"reset_at":"2026-10-23T16:00:00Z"}],
                "usage_forecast":usage_forecast
            }]
        });
        let sessions: Value = serde_json::from_str(r#"{"move_cost":{"hour":{"tokens":90,"known_count":1,"unknown_count":1,"observed_since":"2026-10-24T00:00:00Z","recording_complete":false,"tokens_saturated":false},"rolling24h":{"tokens":90,"known_count":1,"unknown_count":1,"observed_since":"2026-10-24T00:00:00Z","recording_complete":false,"tokens_saturated":false},"clock_adjusted":true},"now":"2026-10-24T00:00:00Z","active_window_secs":60,"sessions":[{"id":"123456abcdef","provider":"codex","client":{"kind":"codex_cli","product":"synthetic","version":"1"},"label":{"text":"synthetic-folder","source":"claude_project","best_effort":true},"account":"cx-000001","first_seen_at":"2026-10-24T00:00:00Z","bound_since":"2026-10-24T00:00:00Z","last_used_at":"2026-10-24T00:00:00Z","active":true,"inflight":{"requests":2,"oldest_started_at":"2026-10-24T00:00:00Z","ws_open":1,"ws_response_in_flight":true},"inflight_known":false,"pacing_wait":{"waiting":2,"since":"2026-10-24T00:00:00Z"},"routing":{"action_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","on_5h_limit":"move","mode":"recover"},"quota_wait":{"waiting":1,"reset_at":"2026-10-24T00:00:00Z"},"quota_wait_known":true,"model":"synthetic","subagents_today":1,"requests_today":5,"failures_today":2,"rate_wait_today":{"count":1,"total_ms":9},"moves_today":[{"at":"2026-10-24T00:00:00Z","from":"cl-000002","to":"cx-000001","reason":"reset_hold_timeout","next_turn_cache":"miss"}],"first_account_today":"cl-000002","marked_for_move":true,"counters_complete":false,"truncated":true,"subagents_known":false,"moves_known":false,"metadata_truncated":true}],"truncated":true}"#).unwrap();
        let activity = json!({"events":[{"seq":4,"ts":at,"kind":"burst",
                "provider":"codex","account":"cx-000001","account_to":null,"notable":true,
                "data":{"count":0,"max_wait_ms":0,"relayed":0,"moved_groups":0,
                    "sessions_truncated":false,"active":2,"recovered":true}}],
                "next_seq":4,"truncated":true});
        let usage_history = json!({"accounts":[{"id":"cx-000001","windows":[{"name":"5h",
                "points":[[at,70.0]],"resets":["2026-10-23T16:00:00Z"],"truncated":true}],
                "credits_spans":[[at,null]],"truncated":true}],"truncated":true});
        json!({
            "schema_version":1, "capture_started_at":at, "capture_completed_at":at,
            "utc_offset_seconds":32400, "consistency":"independent_reads",
            "session_details":"not_captured",
            "query":{"sessions_range":"all","activity_days":7,"activity_limit":2000,"usage_hours":48},
            "health":{"ok":true,"version":"synthetic","pid":7,"started_at":at},
            "state":state,
            "sessions":sessions,
            "activity":activity,
            "usage_history":usage_history
        })
    }

    fn bundle() -> SnapshotBundleV1 {
        let mut bundle: SnapshotBundleV1 = serde_json::from_value(wire_bundle()).unwrap();
        allowlist_state(&mut bundle.state).unwrap();
        bundle
    }

    #[tokio::test]
    async fn r18_subscription_facts_survive_capture_archive_and_projection() {
        for (provider, subscription) in [
            (
                "claude",
                json!({"provider":"claude","created_at":"2026-10-07T00:00:00Z"}),
            ),
            (
                "codex",
                json!({"provider":"codex","active_start":"2026-10-11T00:00:00Z",
                "active_until":"2026-11-11T00:00:00Z","last_checked":"2026-10-01T00:00:00Z"}),
            ),
        ] {
            let mut wire = wire_bundle();
            wire["state"]["accounts"][0]["provider"] = json!(provider);
            wire["state"]["accounts"][0]["subscription"] = subscription.clone();
            let (client, worker) = server(&wire);
            let captured = capture(&client).await.unwrap();
            worker.join().unwrap();
            let restored = decode(&encode(&captured).unwrap()).unwrap();
            assert_eq!(
                serde_json::to_value(&restored.state.accounts[0].subscription).unwrap(),
                subscription
            );
            let now = DateTime::parse_from_rfc3339("2026-11-09T12:00:00Z").unwrap();
            let projected = restored.project(now.to_utc().into()).unwrap();
            let row = projected
                .accounts
                .sections
                .iter()
                .flat_map(|s| &s.rows)
                .next()
                .unwrap();
            assert!(!row.subscription_lines.is_empty());
        }
    }

    /// tray-reserve-display: the C7.5 reserve facts survive capture (the
    /// `debug snapshot` export), the archive and `--render-snapshot`, so the
    /// reserve chip and the floor ticks render from a snapshot.
    #[tokio::test]
    async fn d41_reserve_facts_survive_capture_archive_and_projection() {
        let mut wire = wire_bundle();
        let account = &mut wire["state"]["accounts"][0];
        account["credits_in_use"] = json!(false);
        account["allow_credits"] = json!(false);
        account["quota_cooling"] = Value::Null;
        account["windows"] = json!([
            {"name":"5h","used_pct":75.0,"reset_at":"2026-10-23T16:00:00Z"},
            {"name":"7d","used_pct":45.0,"reset_at":"2026-10-27T16:00:00Z"}
        ]);
        account["reserve_5h"] = json!(30);
        account["reserve_7d"] = json!(15);
        account["reserve_blocked"] = json!(true);
        let (client, worker) = server(&wire);
        let captured = capture(&client).await.unwrap();
        worker.join().unwrap();
        let bytes = encode(&captured).unwrap();
        let archived: Value = serde_json::from_slice(&bytes).unwrap();
        let account = &archived["state"]["accounts"][0];
        assert_eq!(
            (
                &account["reserve_5h"],
                &account["reserve_7d"],
                &account["reserve_blocked"]
            ),
            (&json!(30), &json!(15), &json!(true)),
            "the archive drops the reserve facts"
        );
        let restored = decode(&bytes).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-10-23T12:00:00Z").unwrap();
        let projected = restored.project(now.to_utc().into()).unwrap();
        let row = projected
            .accounts
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .next()
            .unwrap();
        assert_eq!(
            row.chip.as_ref().map(|c| c.text.as_str()),
            Some("예약분 도달 · 새 요청 안 받음")
        );
        let floors: Vec<_> = row
            .usage
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(|l| (l.window.raw.name.as_str(), l.reserve_floor))
            .collect();
        assert_eq!(floors, [("5h", Some(30)), ("7d", Some(15))]);
    }

    #[test]
    fn r18_snapshot_subscription_validation_rejects_invalid_dates_and_foreign_provider() {
        let original: Value = serde_json::from_slice(&encode(&bundle()).unwrap()).unwrap();
        for subscription in [
            json!({"provider":"claude","created_at":"2026-10-07T00:00:00Z"}),
            json!({"provider":"codex","active_until":"private-unreviewed-value"}),
            json!({"provider":"codex","active_start":"2026-02-30T00:00:00Z"}),
            json!({"provider":"codex","last_checked":"2026-10-28"}),
            json!({"provider":"codex","native_checked":true}),
        ] {
            let mut wire = original.clone();
            wire["state"]["accounts"][0]["subscription"] = subscription;
            assert!(decode(&serde_json::to_vec(&wire).unwrap()).is_err());
        }
        let mut wire = original;
        wire["state"]["accounts"][0]["subscription"] = json!({"provider":"codex"});
        let mut valid = decode(&serde_json::to_vec(&wire).unwrap()).unwrap();
        assert!(valid.state.accounts[0].subscription.is_some());
        valid.state.accounts[0].subscription = Some(qb_proto::AdminSubscription::Codex {
            active_start: None,
            active_until: Some("invalid".into()),
            last_checked: None,
        });
        assert!(encode(&valid).is_err());
    }

    #[test]
    fn r18_snapshot_roundtrip_preserves_free_plan_health_and_plan_change() {
        let mut wire = wire_bundle();
        wire["state"]["accounts"][0]["provider"] = json!("claude");
        wire["state"]["accounts"][0]["plan"] = json!("free");
        wire["state"]["accounts"][0]["health"] = json!({"kind":"plan_without_claude_code"});
        wire["state"]["pools"] =
            json!({"claude":{"eligible":0,"cooling":{"plan_without_claude_code":1}}});
        wire["activity"]["events"][0]["kind"] = json!("plan_changed");
        wire["activity"]["events"][0]["provider"] = json!("claude");
        wire["activity"]["events"][0]["data"] =
            json!({"previous_plan":"max_20x","new_plan":"free"});
        let mut original: SnapshotBundleV1 = serde_json::from_value(wire).unwrap();
        allowlist_state(&mut original.state).unwrap();
        let restored = decode(&encode(&original).unwrap()).unwrap();
        assert_eq!(
            restored.state.accounts[0].health,
            json!({"kind":"plan_without_claude_code"})
        );
        assert_eq!(restored.state.accounts[0].plan.as_deref(), Some("free"));
        assert_eq!(restored.activity.events[0].kind, "plan_changed");
        assert_eq!(
            restored.activity.events[0].data.previous_plan.as_deref(),
            Some("max_20x")
        );
        assert_eq!(
            restored.activity.events[0].data.new_plan.as_deref(),
            Some("free")
        );
        assert_eq!(
            restored
                .state
                .pools
                .as_ref()
                .unwrap()
                .claude
                .as_ref()
                .unwrap()
                .cooling
                .as_ref()
                .unwrap()
                .get("plan_without_claude_code"),
            Some(1)
        );
        let mut unsafe_plan = restored;
        unsafe_plan.activity.events[0].data.new_plan = Some("private-unreviewed-plan".into());
        assert!(encode(&unsafe_plan).is_err());
    }

    fn server(wire: &Value) -> (AdminClient, std::thread::JoinHandle<()>) {
        let routes: std::collections::BTreeMap<_, _> = [
            ("/admin/v1/health", "health"),
            ("/admin/v1/state", "state"),
            ("/admin/v1/sessions?range=all", "sessions"),
            ("/admin/v1/activity?days=7&limit=2000", "activity"),
            ("/admin/v1/usage-history?hours=48", "usage_history"),
        ]
        .into_iter()
        .map(|(route, field)| (route.to_owned(), serde_json::to_vec(&wire[field]).unwrap()))
        .collect();
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(![10100, 10101].contains(&port));
        let worker = std::thread::spawn(move || {
            let mut routes = routes;
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                    assert!(headers.len() < 16 * 1024);
                }
                let headers = String::from_utf8(headers).unwrap();
                let mut request = headers.lines().next().unwrap().split_whitespace();
                assert_eq!(request.next(), Some("GET"));
                let body = routes
                    .remove(request.next().unwrap())
                    .expect("unexpected route");
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("authorization: bearer synthetic-r16")
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
            assert!(routes.is_empty());
        });
        (AdminClient::new(port, "synthetic-r16").unwrap(), worker)
    }

    #[tokio::test]
    async fn r16_snapshot_preserves_observed_credit_pace_without_paid_signal() {
        let mut raw = wire_bundle();
        let account = &mut raw["state"]["accounts"][0];
        account["credits_in_use"] = json!(false);
        account["recent_credits_per_hour"] = json!(4000.);
        account["windows"][0]["used_pct"] = json!(100.);
        account["usage_forecast"]["windows"][0]["used_pct"] = json!(100.);
        account["usage_forecast"]["windows"][0]["outcome"] = json!("exhausted");
        let (client, server) = server(&raw);
        let captured = capture(&client).await.unwrap();
        server.join().unwrap();
        let decoded = decode(&encode(&captured).unwrap()).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-10-23T12:00:00Z").unwrap();
        let projected = decoded.project(now.to_utc().into()).unwrap();
        let row = projected
            .accounts
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|a| a.raw.id == "cx-000001")
            .unwrap();
        assert_eq!(row.raw.credits_in_use, Some(false));
        assert_eq!(row.raw.recent_credits_per_hour, Some(4000.));
        assert!(row.credits.as_ref().unwrap().text.contains("4,000"));
    }

    #[tokio::test]
    async fn r16_snapshot_actual_admin_dto_roundtrip_preserves_rendered_facts() {
        let (client, server) = server(&wire_bundle());
        let captured = capture(&client).await.unwrap();
        server.join().unwrap();
        drop(client);
        let bytes = encode(&captured).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.state.accounts[0].source, "oauth");
        assert_eq!(decoded.state.accounts[0].pacing.waiting, 2);
        assert_eq!(
            decoded.state.accounts[0].credits.as_ref().unwrap()["balance"],
            80.0
        );
        assert!(decoded.sessions.truncated);
        assert!(!decoded.sessions.sessions[0].inflight_known);
        assert!(!decoded.sessions.sessions[0].counters_complete);
        let cost = &decoded.sessions.move_cost.as_ref().unwrap().rolling24h;
        assert_eq!(
            (cost.tokens, cost.known_count, cost.unknown_count),
            (90, 1, 1)
        );
        assert!(!cost.recording_complete);
        assert!(decoded.activity.truncated);
        assert_eq!(decoded.activity.next_seq, 4);
        assert_eq!(decoded.activity.events[0].data.active_sessions, Some(2));
        assert!(decoded.activity.events[0].data.after_failure);
        assert!(decoded.activity.events[0].data.label.is_none());
        assert_eq!(
            decoded.usage_history.accounts[0].windows[0].points[0].1,
            Some(70.0)
        );
        assert!(decoded.usage_history.accounts[0].windows[0].truncated);
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("private-canary"));
        assert!(!text.contains("presentation-injection"));
        assert!(text.contains("token_expires_at"));
        assert!(text.contains("\"tokens\":90"));
        assert!(text.contains("\"active\":2"));
        assert!(text.contains("\"recovered\":true"));
        let now = DateTime::parse_from_rfc3339("2026-10-23T12:00:00Z").unwrap();
        let projected = decoded.project(now.to_utc().into()).unwrap();
        let account = projected
            .accounts
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|a| a.raw.id == "cx-000001")
            .unwrap();
        assert!(
            !account.forecast_lines.is_empty(),
            "shared DTO forecast must survive real capture"
        );
        assert_eq!(projected.data_at, Some(decoded.capture_completed_at));
        assert_eq!(projected.activity.len(), 1);
        assert!(projected.activity_truncated);
    }

    // Historical snapshot input is intentionally separate from live HTTP.
    #[test]
    fn r16_archive_only_activity_presentation_injection_is_discarded() {
        let mut archived: Value = serde_json::from_slice(&encode(&bundle()).unwrap()).unwrap();
        archived["activity"]["events"][0]["kind"] = json!("request_failed");
        archived["activity"]["events"][0]["data"]["label"] = json!("presentation-injection");
        let decoded = decode(&serde_json::to_vec(&archived).unwrap()).unwrap();
        assert!(decoded.activity.events[0].data.label.is_none());
        assert_eq!(decoded.activity.events[0].kind, "request_failed");
        let encoded = String::from_utf8(encode(&decoded).unwrap()).unwrap();
        assert!(!encoded.contains("presentation-injection"));
    }

    #[test]
    fn r16_snapshot_wire_schema_empty_and_missing_are_distinct() {
        let bytes = encode(&bundle()).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        for (component, field) in [
            ("state", "accounts"),
            ("sessions", "sessions"),
            ("activity", "events"),
            ("usage_history", "accounts"),
        ] {
            let mut empty = value.clone();
            empty[component][field] = json!([]);
            assert!(decode(&serde_json::to_vec(&empty).unwrap()).is_ok());
            empty[component].as_object_mut().unwrap().remove(field);
            assert!(decode(&serde_json::to_vec(&empty).unwrap()).is_err());
        }
        let mut newer = value;
        newer["schema_version"] = json!(2);
        assert!(decode(&serde_json::to_vec(&newer).unwrap()).is_err());
    }

    #[test]
    fn r16_snapshot_recursive_credentials_and_open_value_shapes_fail_closed() {
        let bytes = encode(&bundle()).unwrap();
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["activity"]["events"][0]["ignored"] = json!([{"Set-Cookie":"private-canary"}]);
        let error = decode(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        assert!(!error.to_string().contains("private-canary"));
        let mut unsafe_bundle = bundle();
        unsafe_bundle.state.accounts[0].health["reason"] = json!({"access_token":"private-canary"});
        assert!(encode(&unsafe_bundle).is_err());
        unsafe_bundle.state.accounts[0].health =
            json!({"kind":"ready","future":{"api_key":"private-canary"}});
        assert!(encode(&unsafe_bundle).is_err());
    }

    #[test]
    fn r16_snapshot_serialization_limit_stops_before_overflow() {
        let bundle = bundle();
        let bytes = encode(&bundle).unwrap();
        assert!(serialize_limited(&bundle, bytes.len(), true).is_ok());
        assert!(matches!(
            serialize_limited(&bundle, bytes.len() - 1, true),
            Err(SnapshotError::TooLarge)
        ));
        assert!(matches!(
            serialize_limited(&json!({"value":"x".repeat(100)}), 32, false),
            Err(SnapshotError::TooLarge)
        ));
    }
}

#[cfg(test)]
mod typed_pool_capture_tests {
    use super::*;

    #[test]
    fn open_cooling_reasons_are_allowlisted_without_fabricating_counts() {
        let mut state: TraySnapshot = serde_json::from_str(
            r#"{"accounts":[],"pools":{"codex":{"cooling":{"rate":1,"future_private":2}}}}"#,
        )
        .unwrap();
        assert!(matches!(
            validate_state(&state),
            Err(SnapshotError::DisallowedField)
        ));
        allowlist_state(&mut state).unwrap();
        let pools = state.pools.as_ref().unwrap();
        assert!(pools.claude.is_none());
        let codex = pools.codex.as_ref().unwrap();
        assert_eq!(codex.eligible, None);
        assert_eq!(codex.unavailable, None);
        let cooling = codex.cooling.as_ref().unwrap();
        assert_eq!(cooling.get("rate"), Some(1));
        assert_eq!(cooling.get("future_private"), None);
        let wire = serde_json::to_string(&state).unwrap();
        assert!(!wire.contains("future_private"));
    }
}
