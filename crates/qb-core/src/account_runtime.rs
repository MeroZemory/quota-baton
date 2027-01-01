pub(crate) mod deferred_reset;
pub(crate) use deferred_reset::{DeferredResetId, DeferredResetStatus};
mod admin_view;
pub(crate) use admin_view::pools as account_pools;
mod outside_owner;
mod outside_usage;
mod reset_recovery;
pub(crate) use reset_recovery::ResetQuotaObservation;
mod selection;
pub(crate) use selection::RuntimeUnavailableEvidence;
mod model_catalog;
mod unavailable_message;
#[cfg(test)]
pub(crate) use unavailable_message::codex_render;
pub(crate) use unavailable_message::{ClaudeRefusal, RefusalLog};
mod wait_admission;
mod wait_owner;
mod wait_proof;

pub(crate) use wait_owner::{ObservedUsagePoll, PendingHttp429, WaitPolicySnapshot};
pub(crate) use wait_proof::ReportOrigin;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration as StdDuration, Instant},
};

use axum::{
    Json,
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, broadcast};

use crate::{
    accounts::{Account, AccountStore, Health, HealthReason, Provider, UserState},
    observability::Observability,
};

// Complete usage polls may retire a window. Retain its bounded samples in memory,
// but never expose a forecast for a window absent from the current snapshot.
fn visible_usage_forecast(
    forecast: crate::usage_forecast::AccountUsageForecast,
    snapshot: &Value,
    credits_in_use: bool,
) -> crate::usage_forecast::AccountUsageForecast {
    visible_usage_forecast_for_names(forecast, credits_in_use, |name| {
        snapshot["pending_resets"].get(name).is_none()
            && snapshot["windows"].as_array().is_some_and(|windows| {
                windows
                    .iter()
                    .any(|current| current["name"].as_str() == Some(name))
            })
    })
}

fn visible_windows(snapshot: &Value) -> Result<Vec<qb_proto::admin_account::AdminWindow>, ()> {
    let mut windows: Vec<qb_proto::admin_account::AdminWindow> = serde_json::from_value(
        Value::Array(snapshot["windows"].as_array().cloned().unwrap_or_default()),
    )
    .map_err(|_| ())?;
    for window in &mut windows {
        window.reset_pending = snapshot["pending_resets"].get(&window.name).is_some();
    }
    Ok(windows)
}

fn visible_usage_forecast_for_names(
    mut forecast: crate::usage_forecast::AccountUsageForecast,
    credits_in_use: bool,
    mut visible: impl FnMut(&str) -> bool,
) -> crate::usage_forecast::AccountUsageForecast {
    forecast.windows.retain(|window| visible(&window.name));
    forecast.earliest_window = forecast.windows.iter().filter(|window| {
        matches!(window.outcome, crate::usage_forecast::ForecastOutcome::Exhausted | crate::usage_forecast::ForecastOutcome::Exhaustion)
            && matches!((window.exhaustion_at, window.reset_at), (Some(at), Some(reset)) if at < reset)
    }).min_by_key(|window| window.exhaustion_at).map(|window| window.name.clone());
    if !credits_in_use {
        forecast.credit = None;
    }
    forecast
}

#[cfg(test)]
mod r13_forecast_view_tests {
    use super::*;
    #[test]
    fn r13_forecast_view_hides_retired_windows_and_unpermitted_credit() {
        let now = Utc::now();
        let mut samples = crate::usage_forecast::Forecasts::default();
        for name in ["5h", "7d"] {
            samples.observe("cx-123abc", name, 100., Some(now + Duration::hours(2)), now);
        }
        samples.observe_credit("cx-123abc", 10., now);
        let raw = samples.view("cx-123abc", now, None);
        let pending = json!({"pending_resets":{"7d":now},"windows":[
            {"name":"7d","status":null,"observed_at":null,"used_pct":80.,"reset_at":now},
            {"name":"5h","status":null,"observed_at":now,"used_pct":100.,"reset_at":now}
        ]});
        let windows = visible_windows(&pending).unwrap();
        assert!(windows[0].reset_pending && !windows[1].reset_pending);
        assert_eq!(windows[0].used_pct, Some(80.));
        let visible = visible_usage_forecast(raw.clone(), &pending, false);
        assert_eq!(visible.windows.len(), 1);
        assert_eq!(visible.earliest_window.as_deref(), Some("5h"));
        let snapshot = json!({"windows":[{"name":"7d"}]});
        let hidden = visible_usage_forecast(raw.clone(), &snapshot, false);
        assert_eq!(hidden.windows.len(), 1);
        assert_eq!(hidden.windows[0].name, "7d");
        assert_eq!(hidden.earliest_window.as_deref(), Some("7d"));
        assert!(hidden.credit.is_none());
        assert!(
            visible_usage_forecast(raw, &snapshot, true)
                .credit
                .is_some()
        );
    }
}

#[derive(Clone, Debug)]
pub enum HealthSignal {
    Cooling {
        reason: HealthReason,
        until: DateTime<Utc>,
        scope: String,
    },
    Revoked(String),
    AuthFailure,
    Ready,
}

#[derive(Clone)]
struct LimitResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

struct QuotaNoticeEntry {
    provider: Provider,
    notice: Value,
    state: Value,
    // Retained only in memory, never included in notices/events.
    model: Option<String>,
}
type QuotaNotices = BTreeMap<String, QuotaNoticeEntry>;

#[derive(Clone, PartialEq)]
pub(crate) struct PendingQuotaTicket {
    pub id: String,
    version: u64,
    state: Value,
    session_hash: Option<String>,
    pub model: Option<String>,
}
type PendingQuota = BTreeMap<String, PendingQuotaTicket>;

struct ReleasedQuota {
    at: DateTime<Utc>,
    pending: bool,
    signals: serde_json::Map<String, Value>,
    signal_times: BTreeMap<String, DateTime<Utc>>,
    window_statuses: BTreeMap<String, (Value, DateTime<Utc>)>,
}

impl ReleasedQuota {
    fn observe(&mut self, reported: &Value, snapshot: &Value) {
        let time = |value: &Value| value.as_str()?.parse::<DateTime<Utc>>().ok();
        if let Some(at) = time(&reported["observed_at"]).filter(|at| *at > self.at) {
            if let Some(signals) = reported["signals"].as_object() {
                for (key, value) in signals {
                    if !value.is_null()
                        && self.signal_times.get(key).is_none_or(|prior| at >= *prior)
                    {
                        self.signals.insert(key.clone(), value.clone());
                        self.signal_times.insert(key.clone(), at);
                    }
                }
            }
            if let Some(windows) = reported["windows"].as_array() {
                for window in windows {
                    if let Some(name) = window["name"].as_str()
                        && !window["status"].is_null()
                        && self
                            .window_statuses
                            .get(name)
                            .is_none_or(|(_, prior)| at >= *prior)
                    {
                        self.window_statuses
                            .insert(name.to_owned(), (window.clone(), at));
                    }
                }
            }
        }
        // Canonical nulls include reset invalidations. Retain their timestamps
        // so a delayed explicit report cannot resurrect a superseded claim.
        if let Some(at) = time(&snapshot["observed_at"]).filter(|at| *at > self.at) {
            if let Some(signals) = snapshot["signals"].as_object() {
                for (key, value) in signals {
                    if value.is_null()
                        && self.signal_times.get(key).is_none_or(|prior| at >= *prior)
                    {
                        self.signals.remove(key);
                        self.signal_times.insert(key.clone(), at);
                    }
                }
            }
            if let Some(windows) = snapshot["windows"].as_array() {
                for window in windows {
                    if let Some(name) = window["name"].as_str()
                        && window["status"].is_null()
                        && self
                            .window_statuses
                            .get(name)
                            .is_none_or(|(_, prior)| at >= *prior)
                    {
                        self.window_statuses
                            .insert(name.to_owned(), (window.clone(), at));
                    }
                }
            }
        }
    }
}

fn filter_released_quota(account: &Account, snapshot: &mut Value, release: &ReleasedQuota) {
    // Clearing quota is never permission to spend disallowed credits.
    if account.provider == Provider::Codex
        && !account.allow_credits
        && (crate::credits::entitled(snapshot)
            || snapshot["signals"]["serving_from_credits"] == true
            || snapshot["signals"]["active_limit"] == "credits")
    {
        return;
    }
    let newer = |value: &Value| {
        value
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|observed| observed.with_timezone(&Utc) > release.at)
    };
    if let Some(windows) = snapshot["windows"].as_array_mut() {
        windows.retain_mut(|window| {
            let numeric_fresh = newer(&window["observed_at"]);
            let status = window["name"]
                .as_str()
                .and_then(|name| release.window_statuses.get(name));
            window["status"] =
                status.map_or(Value::Null, |(reported, _)| reported["status"].clone());
            if !numeric_fresh {
                window["used_pct"] = Value::Null;
                window["observed_at"] = Value::Null;
                window["reset_at"] =
                    status.map_or(Value::Null, |(reported, _)| reported["reset_at"].clone());
            }
            numeric_fresh || !window["status"].is_null()
        });
    }
    // A credit-only partial update must not make an inherited old limit flag
    // fresh. Only flags actually reported after release regain authority.
    snapshot["signals"] = Value::Object(release.signals.clone());
}

#[cfg(test)]
mod release_probe_tests {
    use super::*;

    struct PollFixture {
        runtime: Arc<AccountRuntime>,
        id: String,
        _home: tempfile::TempDir,
    }

    impl PollFixture {
        fn new() -> Self {
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".sandbox/r12.9/runtime-fixtures");
            std::fs::create_dir_all(&base).unwrap();
            let home = qb_testkit::fixture::home_in(base).unwrap();
            let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            let runtime = AccountRuntime::new(store.clone(), obs, 0.0);
            let mut account = crate::accounts::health::tests::fixture();
            account.allow_credits = true;
            store
                .save(
                    &account,
                    &crate::accounts::Tokens {
                        access_token: "synthetic-access".into(),
                        refresh_token: "synthetic-refresh".into(),
                        id_token: None,
                    },
                    None,
                )
                .unwrap();
            Self {
                runtime,
                id: account.id,
                _home: home,
            }
        }

        fn merge(&self, body: Value, at: DateTime<Utc>) -> (Value, Value) {
            let reported = crate::quota::parse_snapshot_for_test(
                Provider::Codex,
                &serde_json::to_vec(&body).unwrap(),
                at,
            )
            .unwrap();
            // These fixtures contain only the primary slot, so production also
            // treats them as partial polls and preserves missing windows.
            let merged = self
                .runtime
                .obs
                .observe_poll(&self.id, reported.clone(), false)
                .unwrap();
            (merged, reported)
        }

        async fn apply(&self, merged: Value, reported: &Value) -> Account {
            self.runtime
                .apply_quota_snapshot_reported(&self.id, merged, reported, None)
                .await
                .unwrap()
        }

        async fn release(&self, initial: Value) -> DateTime<Utc> {
            let (merged, reported) = self.merge(initial, Utc::now() - Duration::seconds(10));
            let held = self.apply(merged, &reported).await;
            assert!(matches!(
                held.health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
            ));
            self.runtime.release_quota_hold(&self.id).await.unwrap();
            self.runtime.released_quota.lock().unwrap()[&self.id].at
        }

        fn selection(&self, account: &Account, merged: Value) -> Value {
            self.runtime.selection_quota(account, Some(merged)).unwrap()
        }
    }

    #[tokio::test]
    async fn r13_g_strict_anchor_limit_never_uses_unrelated_or_nonquota_state() {
        let f = PollFixture::new();
        let reset = Utc::now() + Duration::hours(4);
        for (reason, scope, paused, expected) in [
            (HealthReason::Quota, "account", false, true),
            (HealthReason::Quota, "model:m", false, true),
            (HealthReason::Quota, "model:other", false, false),
            (HealthReason::Quota, "account", true, false),
            (HealthReason::Auth, "account", false, false),
            (HealthReason::Payment, "account", false, false),
        ] {
            f.runtime
                .store
                .update_metadata(&f.id, |account| {
                    account.user_state = if paused {
                        UserState::Paused
                    } else {
                        UserState::Active
                    };
                    account.health = Health::Cooling {
                        reason,
                        until: reset,
                        scope: scope.into(),
                    };
                })
                .unwrap();
            let response = f
                .runtime
                .strict_quota_response(&f.id, Provider::Codex, true, Some("m"), &BTreeMap::new())
                .await;
            assert_eq!(response.is_some(), expected);
            if let Some(response) = response {
                assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["error"]["resets_at"], reset.timestamp());
            }
        }
        assert!(
            f.runtime
                .strict_quota_response(
                    "missing-synthetic-anchor",
                    Provider::Codex,
                    true,
                    Some("m"),
                    &BTreeMap::new()
                )
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn credit_pace_survives_missing_paid_signal_without_claiming_a_paid_request() {
        let f = PollFixture::new();
        let now = Utc::now();
        for (minutes, balance) in [(12, 120), (6, 114), (0, 108)] {
            let (merged, reported) = f.merge(
                json!({"credits":{"balance":balance},"rate_limit":{"primary_window":{
                    "limit_window_seconds":18000,"used_percent":100,
                    "reset_at":now+Duration::hours(1)
                }}}),
                now - Duration::minutes(minutes),
            );
            f.apply(merged, &reported).await;
        }
        let view = &f.runtime.views().await.unwrap()[0];
        assert_eq!(view["credits_in_use"], false);
        assert!(view["usage_forecast"]["credit"].is_null());
        assert!((view["recent_credits_per_hour"].as_f64().unwrap() - 60.).abs() < 1.);
        let bindings = crate::bindings::BindingTable::new(
            f._home.path(),
            crate::config::RoutingConfig::default(),
        )
        .unwrap();
        let bound = &f.runtime.views_with_bindings(&bindings).await.unwrap()[0];
        assert_eq!(bound["credits_in_use"], false);
        assert!(bound["usage_forecast"]["credit"].is_null());
        // Each read has its own time cutoff for the rolling rate.
        assert!((bound["recent_credits_per_hour"].as_f64().unwrap() - 60.).abs() < 1.);
        f.runtime
            .store
            .update_metadata(&f.id, |a| a.allow_credits = false)
            .unwrap();
        assert!(f.runtime.views().await.unwrap()[0]["recent_credits_per_hour"].is_null());
    }

    #[tokio::test]
    async fn credit_pace_mismatched_balance_hides_both_rates_but_keeps_paid_signal() {
        let f = PollFixture::new();
        let now = Utc::now();
        let dashboard = f.runtime.obs.dashboard();
        dashboard.observe_credit_forecast(&f.id, 120., now - Duration::minutes(12));
        dashboard.observe_credit_forecast(&f.id, 114., now - Duration::minutes(6));
        let mut paid = HeaderMap::new();
        paid.insert("x-codex-active-limit", "credits".parse().unwrap());
        paid.insert("x-codex-credits-has-credits", "true".parse().unwrap());
        paid.insert("x-codex-credits-balance", "108".parse().unwrap());
        f.runtime.obs.observe_headers(&f.id, Provider::Codex, &paid);
        let revision = QuotaObservation {
            observed_at: f.runtime.obs.quota_snapshot(&f.id).unwrap()["observed_at"].clone(),
            ..Default::default()
        };
        f.runtime.credit_headers(&f.id, &paid, &revision).await;
        let bindings = crate::bindings::BindingTable::new(
            f._home.path(),
            crate::config::RoutingConfig::default(),
        )
        .unwrap();
        let bound = &f.runtime.views_with_bindings(&bindings).await.unwrap()[0];
        assert_eq!(bound["credits_in_use"], true);
        assert!(bound["recent_credits_per_hour"].is_number());
        assert!(bound["usage_forecast"]["credit"]["recent_credits_per_hour"].is_number());
        dashboard.observe_credit_forecast(&f.id, 106., Utc::now());
        let bound = &f.runtime.views_with_bindings(&bindings).await.unwrap()[0];
        assert_eq!(bound["credits_in_use"], true);
        assert_eq!(bound["credits"]["balance"], 108.);
        assert!(bound["recent_credits_per_hour"].is_null());
        assert!(bound["usage_forecast"]["credit"].is_null());
    }

    #[tokio::test]
    async fn credit_guard_blocks_manual_probe_before_any_paid_signal() {
        for used in [99, 100] {
            let f = PollFixture::new();
            f.runtime
                .store
                .update_metadata(&f.id, |account| account.allow_credits = false)
                .unwrap();
            let (merged, reported) = f.merge(
                json!({"credits":{"balance":12,"has_credits":true},"rate_limit":{"primary_window":{
                    "limit_window_seconds":18000,"used_percent":used,
                    "reset_at":Utc::now()+Duration::hours(1)
                }}}),
                Utc::now(),
            );
            let held = f.apply(merged, &reported).await;
            assert!(held.quota_credit_releasable);
            assert!(credit_protected(
                &held,
                &json!({"signals":{"active_limit":"credits"}})
            ));
            assert!(!credit_protected(&held, &json!({})));
            assert!(f.runtime.release_quota_hold(&f.id).await.is_err());
            assert_eq!(f.runtime.store.load(&f.id).unwrap().health, held.health);
            assert!(!f.runtime.released_quota.lock().unwrap().contains_key(&f.id));
        }
    }

    #[tokio::test]
    async fn reserve_status_uses_selection_after_release_and_keeps_original_meter() {
        let f = PollFixture::new();
        let reset = Utc::now() + Duration::hours(1);
        let at = f
            .release(json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":100,"status":"rejected","reset_at":reset
            }}}))
            .await;
        let mut a = f.runtime.store.load(&f.id).unwrap();
        a.reserve_5h = 10;
        let raw = f.runtime.obs.quota_snapshot(&f.id).unwrap();
        assert!(a.reserve_block(Some(&raw), at).unwrap().crossed());
        let (_, before) = f.runtime.admin_reserve_status(&a, &raw, at);
        assert!(before.short.unwrap().new_allowed);
        assert_eq!(raw["windows"][0]["used_pct"].as_f64(), Some(100.));
        let now = at + Duration::seconds(1);
        let (fresh, _) = f.merge(
            json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":94,"reset_at":reset
            }}}),
            now,
        );
        let (_, after) = f.runtime.admin_reserve_status(&a, &fresh, now);
        assert!(!after.short.unwrap().assigned_allowed);
    }

    #[tokio::test]
    async fn outage_release_poll_status_only_keeps_fresh_status_without_old_numbers() {
        for (status, rejected) in [("rejected", true), ("allowed", false)] {
            let f = PollFixture::new();
            let reset = Utc::now() + Duration::hours(1);
            let released = f.release(json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":100,"status":"rejected","reset_at":reset
            }}})).await;
            let at = released + Duration::seconds(1);
            let (merged, reported) = f.merge(
                json!({"rate_limit":{"primary_window":{
                    "limit_window_seconds":18000,"status":status
                }}}),
                at,
            );
            assert!(reported["windows"][0]["observed_at"].is_null());
            assert_eq!(merged["windows"][0]["used_pct"], 100.0);
            let raw = f.runtime.obs.quota_snapshot(&f.id).unwrap();
            let account = f.apply(merged.clone(), &reported).await;
            assert_eq!(
                matches!(
                    account.health,
                    Health::Cooling {
                        reason: HealthReason::Quota,
                        ..
                    }
                ),
                rejected
            );
            if rejected {
                assert!(!account.quota_credit_releasable);
            } else {
                assert_eq!(account.health, Health::Ready);
            }
            let selected = f.selection(&account, merged);
            assert_eq!(selected["windows"][0]["status"], status);
            assert!(selected["windows"][0]["used_pct"].is_null());
            assert!(selected["windows"][0]["reset_at"].is_null());
            assert_eq!(f.runtime.obs.quota_snapshot(&f.id).unwrap(), raw);
            if rejected {
                let (merged, delayed) = f.merge(
                    json!({"rate_limit":{"primary_window":{
                        "limit_window_seconds":18000,"status":"allowed"
                    }}}),
                    at - Duration::milliseconds(500),
                );
                let account = f.apply(merged.clone(), &delayed).await;
                assert_eq!(
                    f.selection(&account, merged)["windows"][0]["status"],
                    "rejected"
                );
            }
        }
    }

    #[tokio::test]
    async fn outage_release_poll_numeric_update_does_not_refresh_inherited_status() {
        let f = PollFixture::new();
        let reset = Utc::now() + Duration::hours(1);
        let released = f
            .release(json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":100,"status":"rejected","reset_at":reset
            }}}))
            .await;
        let (merged, reported) = f.merge(
            json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":10,"reset_at":reset
            }}}),
            released + Duration::seconds(1),
        );
        assert!(reported["windows"][0]["status"].is_null());
        assert_eq!(merged["windows"][0]["status"], "rejected");
        let raw = f.runtime.obs.quota_snapshot(&f.id).unwrap();
        let account = f.apply(merged.clone(), &reported).await;
        assert_eq!(account.health, Health::Ready);
        let selected = f.selection(&account, merged);
        assert_eq!(selected["windows"][0]["used_pct"], 10.0);
        assert!(selected["windows"][0]["status"].is_null());
        assert_eq!(f.runtime.obs.quota_snapshot(&f.id).unwrap(), raw);
    }

    #[tokio::test]
    async fn outage_release_poll_reset_invalidates_cached_limit_and_delayed_report() {
        let f = PollFixture::new();
        let reset = Utc::now() + Duration::hours(1);
        let full = json!({"rate_limit":{"limit_reached":true,"primary_window":{
            "limit_window_seconds":18000,"used_percent":100,"reset_at":reset
        }}});
        let released = f.release(full.clone()).await;
        let (merged, delayed) = f.merge(full, released + Duration::seconds(1));
        let account = f.apply(merged, &delayed).await;
        assert!(matches!(
            account.health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ));
        let (merged, reported) = f.merge(
            json!({"rate_limit":{"primary_window":{
                "limit_window_seconds":18000,"used_percent":10,"reset_at":reset+Duration::hours(5)
            }}}),
            released + Duration::seconds(2),
        );
        assert!(merged["signals"]["limit_reached"].is_null());
        let account = f.apply(merged.clone(), &reported).await;
        assert_eq!(account.health, Health::Ready);
        assert!(f.selection(&account, merged.clone())["signals"]["limit_reached"].is_null());
        let account = f.apply(merged, &delayed).await;
        assert_eq!(account.health, Health::Ready);
        let (merged, partial) = f.merge(
            json!({"credits":{"balance":0}}),
            released + Duration::seconds(3),
        );
        let account = f.apply(merged.clone(), &partial).await;
        assert_eq!(account.health, Health::Ready);
        assert!(f.selection(&account, merged)["signals"]["limit_reached"].is_null());
    }

    #[tokio::test]
    async fn outage_release_preserves_nonquota_volatile_blockers() {
        for reason in [
            HealthReason::StoreError,
            HealthReason::Auth,
            HealthReason::LinkStale,
        ] {
            let f = PollFixture::new();
            let mut blocked = f.runtime.store.load(&f.id).unwrap();
            blocked.health = Health::Cooling {
                reason,
                until: Utc::now() + Duration::hours(1),
                scope: "account".into(),
            };
            f.runtime.emit_account(&blocked);
            f.release(json!({"rate_limit":{"limit_reached":true,"primary_window":{
                "limit_window_seconds":18000,"used_percent":100,"reset_at":Utc::now()+Duration::hours(1)
            }}})).await;
            assert_eq!(f.runtime.store.load(&f.id).unwrap().health, Health::Ready);
            assert!(f.runtime.blocked_in_memory(&f.id));
            assert_eq!(f.runtime.volatile.lock().unwrap()[&f.id], blocked.health);
        }
    }

    #[test]
    fn outage_release_supersedes_only_old_evidence_and_preserves_credit_permission() {
        let now = Utc::now();
        for allow in [false, true] {
            for credits in [json!({"has_credits":false}), json!({"has_credits":true})] {
                let mut account = crate::accounts::health::tests::fixture();
                account.allow_credits = allow;
                let mut snapshot = json!({"observed_at":now-Duration::seconds(1),
                    "windows":[
                        {"name":"5h","used_pct":100,"observed_at":now-Duration::seconds(1)},
                        {"name":"7d","used_pct":100,"observed_at":now+Duration::seconds(1)}
                    ],"credits":credits,"signals":{"limit_reached":true}});
                let original = snapshot.clone();
                let mut release = ReleasedQuota {
                    at: now,
                    pending: true,
                    signals: Default::default(),
                    signal_times: Default::default(),
                    window_statuses: Default::default(),
                };
                filter_released_quota(&account, &mut snapshot, &release);
                if !allow && credits["has_credits"] == true {
                    assert_eq!(snapshot, original);
                } else {
                    assert_eq!(snapshot["windows"].as_array().unwrap().len(), 1);
                    assert_eq!(snapshot["windows"][0]["name"], "7d");
                    assert!(snapshot["signals"].as_object().unwrap().is_empty());
                    assert_eq!(snapshot["credits"], credits);
                }
                let mut fresh = original;
                fresh["observed_at"] = json!(now + Duration::seconds(1));
                release.signals.insert("limit_reached".into(), true.into());
                filter_released_quota(&account, &mut fresh, &release);
                assert_eq!(fresh["signals"]["limit_reached"], true);
            }
        }
    }

    #[test]
    fn outage_release_probe_is_single_flight_and_cancellation_allows_retry() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r12.9/runtime-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
        let obs = Arc::new(Observability::new(home.path(), None).unwrap());
        let runtime = AccountRuntime::new(store, obs, 0.0);
        let account = crate::accounts::health::tests::fixture();
        runtime.released_quota.lock().unwrap().insert(
            account.id.clone(),
            ReleasedQuota {
                at: Utc::now(),
                pending: true,
                signals: Default::default(),
                signal_times: Default::default(),
                window_statuses: Default::default(),
            },
        );
        let first = runtime
            .begin_probe(&account)
            .unwrap()
            .expect("quota probe guard");
        assert!(runtime.begin_probe(&account).is_err());
        drop(first);
        assert!(runtime.begin_probe(&account).unwrap().is_some());
    }

    #[tokio::test]
    async fn outage_release_partial_credit_update_does_not_refresh_inherited_limit() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r12.9/runtime-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
        let obs = Arc::new(Observability::new(home.path(), None).unwrap());
        let runtime = AccountRuntime::new(store.clone(), obs, 0.0);
        let account = crate::accounts::health::tests::fixture();
        let id = &account.id;
        store
            .save(
                &account,
                &crate::accounts::Tokens {
                    access_token: "synthetic-access".into(),
                    refresh_token: "synthetic-refresh".into(),
                    id_token: None,
                },
                None,
            )
            .unwrap();
        let old = Utc::now() - Duration::seconds(10);
        let mut merged = json!({"observed_at":old,"windows":[{
            "name":"5h","used_pct":100,"reset_at":Utc::now()+Duration::hours(1),"observed_at":old
        }],"signals":{"limit_reached":true},"credits":{"has_credits":false,"balance":0}});
        runtime
            .apply_quota_snapshot(id, merged.clone(), None)
            .await
            .unwrap();
        runtime.release_quota_hold(id).await.unwrap();
        let at = runtime.released_quota.lock().unwrap()[id].at + Duration::seconds(1);
        merged["observed_at"] = json!(at);
        let partial = json!({"observed_at":at,"signals":{},"credits":{"balance":0}});
        assert_eq!(
            runtime
                .apply_quota_snapshot_reported(id, merged.clone(), &partial, None)
                .await
                .unwrap()
                .health,
            Health::Ready
        );
        assert!(
            runtime
                .selection_quota(&account, Some(merged.clone()))
                .unwrap()["signals"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        let fresh = json!({"observed_at":at+Duration::seconds(1),"signals":{"limit_reached":true}});
        assert!(matches!(
            runtime
                .apply_quota_snapshot_reported(id, merged.clone(), &fresh, None)
                .await
                .unwrap()
                .health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ));
        // A delayed flag report cannot overwrite a newer report merely
        // because a different partial update made the merged snapshot newer.
        let delayed = json!({"observed_at":at,"signals":{"limit_reached":false}});
        runtime
            .apply_quota_snapshot_reported(id, merged.clone(), &delayed, None)
            .await
            .unwrap();
        assert_eq!(
            runtime.selection_quota(&account, Some(merged)).unwrap()["signals"]["limit_reached"],
            true
        );
    }
}

#[cfg(test)]
mod selection_admission_tests {
    use super::*;
    use crate::{
        accounts::{
            Tokens,
            takeover::{Receipt, ReceiptState},
        },
        bindings::{BindingTable, Candidate, Decision},
        config::RoutingConfig,
    };

    struct Fixture {
        runtime: Arc<AccountRuntime>,
        table: Arc<BindingTable>,
        account: Account,
        _home: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".sandbox/r11-prep/selection-admission-fixtures");
            std::fs::create_dir_all(&base).unwrap();
            let home = qb_testkit::fixture::home_in(base).unwrap();
            let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            let runtime = AccountRuntime::new(store.clone(), obs, 0.0);
            let table = BindingTable::new(home.path(), RoutingConfig::default()).unwrap();
            let account = store
                .save(
                    &crate::accounts::health::tests::fixture(),
                    &Self::tokens("synthetic-access"),
                    None,
                )
                .unwrap();
            Self {
                runtime,
                table,
                account,
                _home: home,
            }
        }

        fn tokens(access: &str) -> Tokens {
            Tokens {
                access_token: access.into(),
                refresh_token: "synthetic-refresh".into(),
                id_token: None,
            }
        }

        fn eligible(&self, existing: bool) -> bool {
            self.runtime
                .with_selection_admission(&self.table, Provider::Codex, None, |eligible| {
                    eligible(&self.account.id, existing)
                })
                .unwrap()
        }
    }

    #[test]
    fn r11_selection_admission_rejects_stale_paused_destination_without_publication() {
        let f = Fixture::new();
        let stale = Candidate {
            account: f.account.clone(),
            quota: None,
            inflight: 0,
        };
        let key = "codex:r11-stale-destination";
        let before = f.table.routing_view();
        f.runtime
            .store
            .update_metadata(&f.account.id, |a| a.user_state = UserState::Paused)
            .unwrap();
        let decision = f
            .runtime
            .with_selection_admission(&f.table, Provider::Codex, None, |eligible| {
                f.table.choose_with_hold_at_admitted_coverage(
                    Provider::Codex,
                    Some(key),
                    None,
                    None,
                    &[stale],
                    None,
                    0,
                    true,
                    false,
                    Utc::now(),
                    None,
                    |id| eligible(id, f.table.existing_placement(Some(key), id)),
                )
            })
            .unwrap();
        assert!(matches!(decision, Decision::None));
        assert_eq!(f.table.current(Some(key)), None);
        assert_eq!(f.table.pending_count(&f.account.id), 0);
        assert_eq!(f.table.routing_view(), before);
    }

    #[test]
    fn r11_selection_admission_preserves_existing_drain_rules_and_runtime_blockers() {
        let f = Fixture::new();
        assert!(f.eligible(false));
        f.runtime
            .store
            .update_metadata(&f.account.id, |a| a.drain = true)
            .unwrap();
        assert!(!f.eligible(false));
        assert!(f.eligible(true));
        let account = f
            .runtime
            .store
            .update_metadata(&f.account.id, |a| {
                a.drain = false;
                a.auth_failures = 1;
            })
            .unwrap();
        let probe = f.runtime.begin_probe(&account).unwrap().unwrap();
        f.runtime
            .with_selection_admission(&f.table, Provider::Codex, None, |eligible| {
                assert!(f.runtime.released_quota.try_lock().is_err());
                assert!(f.runtime.probes.try_lock().is_err());
                assert!(f.runtime.volatile.try_lock().is_err());
                assert!(!eligible(&f.account.id, true));
            })
            .unwrap();
        drop(probe);
        assert!(f.eligible(false));
        let mut blocked = account;
        blocked.health = Health::Cooling {
            reason: HealthReason::StoreError,
            until: Utc::now() + Duration::minutes(1),
            scope: "account".into(),
        };
        f.runtime.emit_account(&blocked);
        assert!(!f.eligible(true));
        f.runtime.clear_memory_health(&blocked);
        assert!(f.eligible(false));
        f.runtime
            .store
            .update_metadata(&f.account.id, |a| {
                a.health = Health::NeedsRelogin {
                    reason: "synthetic".into(),
                    since: Utc::now(),
                };
            })
            .unwrap();
        assert!(!f.eligible(true));
    }

    #[test]
    fn r11_selection_admission_checks_current_credentials_takeover_and_stop() {
        for fenced in [false, true] {
            let f = Fixture::new();
            assert!(f.eligible(false));
            if fenced {
                f.runtime
                    .store
                    .save_takeover_receipt(
                        &f.account,
                        &Fixture::tokens("synthetic-access"),
                        Some(f.account.generation),
                        None,
                        &Receipt {
                            operation: "1".repeat(64),
                            state: ReceiptState::Installed,
                        },
                    )
                    .unwrap();
            } else {
                f.runtime
                    .store
                    .save(&f.account, &Fixture::tokens(""), Some(f.account.generation))
                    .unwrap();
            }
            assert!(!f.eligible(true));
        }
        let f = Fixture::new();
        f.runtime.store.stop_writes();
        assert!(!f.eligible(true));
    }

    #[tokio::test]
    async fn reserve_dispatch_and_websocket_eligibility_recover_after_poll() {
        let f = Fixture::new();
        f.runtime
            .store
            .update_metadata(&f.account.id, |a| {
                a.reserve_5h = 20;
                a.allow_credits = true;
            })
            .unwrap();
        assert!(!f.eligible(false));
        assert!(!f.eligible(true));
        assert!(!f.runtime.eligible(&f.account.id, None).await);
        let now = Utc::now();
        let snapshot = |used, at| {
            json!({"observed_at":at,"source":"poll","windows":[
                {"name":"5h","used_pct":used,"observed_at":at,"reset_at":now+Duration::hours(1)}
            ]})
        };
        f.runtime
            .obs
            .observe_poll(
                &f.account.id,
                snapshot(80, now - Duration::seconds(1)),
                true,
            )
            .unwrap();
        assert!(!f.eligible(true));
        assert!(!f.runtime.eligible(&f.account.id, None).await);
        f.runtime
            .obs
            .observe_poll(&f.account.id, snapshot(79, now), true)
            .unwrap();
        assert!(f.eligible(false));
        assert!(f.eligible(true));
        assert!(f.runtime.eligible(&f.account.id, None).await);
        assert_eq!(
            f.runtime.store.load(&f.account.id).unwrap().health,
            Health::Ready
        );
    }

    #[test]
    fn r11_selection_admission_uses_actual_quota_and_preserves_c7_hold() {
        let f = Fixture::new();
        let key = "codex:r11-admission-hold";
        let now = Utc::now();
        let until = now + Duration::seconds(30);
        let snapshot = |used, at| {
            json!({
                "observed_at": at, "source":"poll", "windows":[
                    {"name":"5h", "used_pct":used, "reset_at":until, "observed_at":at}
                ]
            })
        };
        f.runtime
            .obs
            .observe_poll(&f.account.id, snapshot(98.0, now), true)
            .unwrap();
        let pending = f.table.begin_request(None, &f.account.id);
        // D20 projection reaches 99%, but actual usage still permits dispatch.
        assert!(f.eligible(false));
        drop(pending);
        let candidate = Candidate {
            account: f.account.clone(),
            quota: f.runtime.obs.quota_snapshot(&f.account.id),
            inflight: 0,
        };
        match f.table.choose(
            Provider::Codex,
            Some(key),
            None,
            None,
            &[candidate],
            None,
            0,
        ) {
            Decision::Selected { lease, .. } => {
                lease.dispatched();
                drop(lease);
            }
            other => panic!("{other:?}"),
        }
        f.runtime
            .obs
            .observe_poll(
                &f.account.id,
                snapshot(100.0, now + Duration::seconds(1)),
                true,
            )
            .unwrap();
        assert!(!f.eligible(true));
        let account = f
            .runtime
            .store
            .update_metadata(&f.account.id, |a| {
                a.health = Health::Cooling {
                    reason: HealthReason::Quota,
                    until,
                    scope: "account".into(),
                };
                a.quota_cooling = Some(crate::accounts::QuotaCooling {
                    window: "5h".into(),
                    reset_at: until,
                    started_at: now,
                });
            })
            .unwrap();
        let candidate = Candidate {
            account,
            quota: None,
            inflight: 0,
        };
        let called = std::cell::Cell::new(false);
        let decision = f
            .runtime
            .with_selection_admission(&f.table, Provider::Codex, None, |eligible| {
                f.table.choose_with_hold_at_admitted_coverage(
                    Provider::Codex,
                    Some(key),
                    None,
                    None,
                    &[candidate],
                    None,
                    0,
                    true,
                    false,
                    now,
                    None,
                    |id| {
                        called.set(true);
                        eligible(id, true)
                    },
                )
            })
            .unwrap();
        assert!(matches!(decision, Decision::Hold { until: reset } if reset == until));
        assert!(!called.get(), "C7 must hold before dispatch admission");
        assert_eq!(f.table.current(Some(key)), Some(f.account.id));
    }
}

/// The exact upstream observation that a later successful commit may confirm.
#[derive(Clone, Default)]
pub struct QuotaObservation {
    observed_at: Value,
    pub(crate) quota_until: Option<DateTime<Utc>>,
}

/// Captured before sending the usage request; never serialized or persisted.
pub(crate) struct PollUsageReport {
    /// Codex가 방금 사용 성공을 확인한 창 수. 일반 조회·지급·이미 사용은 0이다.
    pub reset_windows: u64,
    pub week: crate::quota::WeekEvidence,
    pub account: Account,
    pub access_token: zeroize::Zeroizing<String>,
    pub started_at: DateTime<Utc>,
    pub snapshot: Value,
    pub complete: bool,
}

// 요청 거절에 한도 이름이 없더라도 5시간보다 긴 계정 차단과 이후의
// 주간 회차를 대조할 수 있다. 세대와 요청 순서를 확인한 직접 조회에서만 사용한다.
fn confirms_new_codex_week(
    report: &PollUsageReport,
    merged: &Value,
    now: DateTime<Utc>,
    history: &mut UsageWindowHistory,
) -> bool {
    use crate::quota::WeekEvidence;
    let prior = history.week.take();
    let a = &report.account;
    let Health::Cooling {
        reason: HealthReason::Quota,
        until,
        scope,
    } = &a.health
    else {
        return false;
    };
    let at = report.started_at;
    if a.provider != Provider::Codex
        || scope != "account"
        || a.quota_cooling.is_some()
        || report.reset_windows != 0
        || at > now
        || now - at >= Duration::minutes(5)
        || *until - at <= Duration::hours(5) + Duration::minutes(5)
        || *until - at > Duration::days(7) + Duration::minutes(5)
    {
        return false;
    }
    let measured = |v: &Value| {
        let signals = &v["signals"];
        if v["source"] != "poll"
            || v["observed_at"] != json!(at)
            || signals["limit_reached"] != false
            || signals["serving_from_credits"] == true
            || !signals["active_limit"].is_null()
            || signals["unified_status"] == "rejected"
            || v["pending_resets"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
        {
            return None;
        }
        let mut weekly = None;
        let mut short = false;
        for w in v["windows"].as_array()? {
            let reset = w["reset_at"].as_str()?.parse::<DateTime<Utc>>().ok()?;
            let used = w["used_pct"].as_f64()?;
            if w["observed_at"] != json!(at)
                || reset <= now
                || !(0.0..=95.0).contains(&used)
                || w["status"] == "rejected"
            {
                return None;
            }
            match w["name"].as_str()? {
                "5h" if !short => short = true,
                "7d" if weekly.is_none()
                    && reset - *until > Duration::minutes(5)
                    && reset - at <= Duration::days(7) + Duration::minutes(5) =>
                {
                    weekly = Some((reset, used))
                }
                _ => return None,
            }
        }
        Some((weekly?, short))
    };
    let direct = measured(&report.snapshot);
    let cached = measured(merged);
    // 병합기는 같은 회차 안의 시각 오차를 보정한다. 둘 다 이전 차단보다
    // 5분 넘게 늦은 새 주간 기한이고 사용량과 창 구성이 같아야 한다.
    let Some(((reset, _), short)) = direct.filter(|((reset, used), short)| {
        cached.is_some_and(|((other, pct), has_short)| {
            (other - *reset).abs() <= Duration::minutes(5) && pct == *used && has_short == *short
        })
    }) else {
        tracing::info!(complete=report.complete, week=?report.week, direct=direct.is_some(), merged=cached.is_some(), "Codex weekly quota hold retained");
        return false;
    };
    if report.complete && report.week == WeekEvidence::Inventory {
        tracing::info!(
            normalized = direct != cached,
            "Codex weekly quota confirmed from inventory"
        );
        return true;
    }
    if short
        || !matches!(
            report.week,
            WeekEvidence::Omitted | WeekEvidence::Placeholder
        )
    {
        tracing::info!(complete=report.complete, week=?report.week, "Codex weekly quota evidence incomplete");
        return false;
    }
    // 조회 사이 다른 메타데이터 쓰기가 있으면 세대 검사에서 이력이 사라진다.
    // 두 번 모두 같은 실제 주간 한도만 확인해야 한다. 누락 창을 삭제하지 않는다.
    let confirms = prior.is_some_and(|(seen, deadline, kind)| {
        seen < at
            && at - seen <= Duration::minutes(65)
            && (deadline - reset).abs() <= Duration::minutes(5)
            && kind == report.week
    });
    if !confirms {
        history.week = Some((at, reset, report.week));
    }
    tracing::info!(week=?report.week, confirms, "Codex weekly quota confirmation");
    confirms
}

#[derive(Clone, Default)]
struct UsageWindowHistory {
    week: Option<(DateTime<Utc>, DateTime<Utc>, crate::quota::WeekEvidence)>,
    generation: u64,
    missing: BTreeMap<String, u8>,
    pending_plan_change: bool,
}

#[cfg(test)]
#[path = "account_runtime/r18_usage_tests.rs"]
mod r18_usage_tests;
#[cfg(test)]
#[path = "account_runtime/reserve_answer_tests.rs"]
mod reserve_answer_tests;

#[cfg(test)]
#[path = "account_runtime/orphan_reconciliation_tests.rs"]
mod orphan_reconciliation_tests;

pub(crate) mod quota_policy;

pub struct AccountRuntime {
    pub store: Arc<AccountStore>,
    pub(crate) catalogs: Arc<crate::catalog::CatalogCache>,
    outside_owner: Arc<outside_owner::OutsideOwner>,
    wait_owner: Arc<wait_owner::WaitOwner>,
    obs: Arc<Observability>,
    events: broadcast::Sender<Value>,
    limits: Mutex<BTreeMap<String, LimitResponse>>,
    probes: Arc<Mutex<BTreeSet<String>>>,
    released_quota: Arc<Mutex<BTreeMap<String, ReleasedQuota>>>,
    usage_window_history: Arc<Mutex<BTreeMap<String, UsageWindowHistory>>>,
    volatile: Arc<Mutex<BTreeMap<String, Health>>>,
    selection_owner: selection::SelectionOwner,
    inflight: Arc<Mutex<BTreeMap<String, usize>>>,
    poller: Mutex<Option<Weak<crate::quota::UsagePoller>>>,
    refresh_attention: Mutex<BTreeSet<String>>,
    pacing: Mutex<BTreeMap<String, PacingState>>,
    rate_hold_secs: AtomicU64,
    quota_notices: Arc<Mutex<QuotaNotices>>,
    pending_quota: Arc<Mutex<PendingQuota>>,
    quota_resets: Mutex<BTreeMap<String, DateTime<Utc>>>,
    pending_nonce: AtomicU64,
}

const MIN_RELEASE: StdDuration = StdDuration::from_millis(250);
const MAX_RELEASE: StdDuration = StdDuration::from_secs(5);
const DEFAULT_RATE_HOLD_SECS: u64 = 60;

struct PacingWaiter {
    deadline: Instant,
    forced: std::sync::atomic::AtomicBool,
    notify: Notify,
    cancelled: std::sync::atomic::AtomicBool,
}

struct PacingState {
    backoff_until: Option<Instant>,
    window_set_at: Option<Instant>,
    window_had_429: bool,
    step_raised: bool,
    step: u8,
    release_interval: StdDuration,
    last_release: Option<Instant>,
    last_429: Option<Instant>,
    step_decay_at: Option<Instant>,
    step_decay_interval: StdDuration,
    release_decay_at: Option<Instant>,
    waiting: VecDeque<Arc<PacingWaiter>>,
    release_task: bool,
    wake: Arc<Notify>,
}

impl Default for PacingState {
    fn default() -> Self {
        Self {
            backoff_until: None,
            window_set_at: None,
            window_had_429: false,
            step_raised: false,
            step: 0,
            release_interval: MIN_RELEASE,
            last_release: None,
            last_429: None,
            step_decay_at: None,
            step_decay_interval: StdDuration::from_secs(1),
            release_decay_at: None,
            waiting: VecDeque::new(),
            release_task: false,
            wake: Arc::new(Notify::new()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacingSnapshot {
    pub rate_backoff_until: Option<Instant>,
    pub rate_step: u8,
    pub rate_release_interval: StdDuration,
    pub waiting: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Released,
    Forced,
}

pub struct AdmissionGuard {
    admission: Admission,
    waited: bool,
    runtime: Weak<AccountRuntime>,
    id: String,
}

struct AdmissionCancellation {
    runtime: Weak<AccountRuntime>,
    id: String,
    waiter: Arc<PacingWaiter>,
}

impl Drop for AdmissionCancellation {
    fn drop(&mut self) {
        self.waiter.cancelled.store(true, Ordering::Release);
        if let Some(runtime) = self.runtime.upgrade()
            && let Ok(states) = runtime.pacing.lock()
            && let Some(state) = states.get(&self.id)
        {
            state.wake.notify_one();
        }
    }
}

impl AdmissionGuard {
    pub fn waited(&self) -> bool {
        self.waited
    }
    pub fn forced(&self) -> bool {
        self.admission == Admission::Forced
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let _ = self.runtime.upgrade();
        let _ = &self.id;
    }
}

pub struct InflightGuard {
    runtime: Weak<AccountRuntime>,
    id: String,
}
impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade()
            && let Ok(mut counts) = runtime.inflight.lock()
            && let Some(count) = counts.get_mut(&self.id)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.id);
            }
        }
    }
}

pub struct Probe {
    runtime: Weak<AccountRuntime>,
    id: String,
}
#[derive(Debug, thiserror::Error)]
#[error("account authentication probe is already running")]
pub struct ProbeBusy;
impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade()
            && let Ok(mut probes) = runtime.probes.lock()
            && probes.contains(&self.id)
        {
            runtime.selection_owner.invalidate();
            probes.remove(&self.id);
        }
    }
}

impl AccountRuntime {
    pub fn new(store: Arc<AccountStore>, obs: Arc<Observability>, _allowance: f64) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        obs.set_events(events.clone());
        let plan_writer = obs.clone();
        store.set_plan_observer(Arc::new(move |account, previous| {
            plan_writer.record_plan_change(account, previous);
        }));
        let writer = obs.clone();
        let changes = events.clone();
        let quota_notices = Arc::new(Mutex::new(QuotaNotices::new()));
        let notices = quota_notices.clone();
        let pending_quota = Arc::new(Mutex::new(PendingQuota::new()));
        let pending = pending_quota.clone();
        let wait_owner = Arc::new(wait_owner::WaitOwner::new());
        {
            // Account callbacks run under this same gate. Seed the pre-mutation
            // settings before installing the callback; no await/network is involved.
            let transaction = store.transaction();
            match transaction.as_ref() {
                Ok(_) => {
                    wait_owner.attach_unlocked(&store);
                    match store.list_unlocked() {
                        Ok(existing) => {
                            if obs.reconcile_accounts(&existing).is_err() {
                                tracing::warn!(
                                    code = "observation_reconcile_failed",
                                    "Account observation cache persistence failed; next load will retry"
                                );
                            }
                            obs.dashboard().baseline_accounts(&existing);
                        }
                        Err(_) => tracing::warn!("Account observer baseline unavailable"),
                    }
                }
                Err(_) => {
                    wait_owner.close();
                    tracing::warn!("Account observer transaction unavailable");
                }
            }
            store.set_observer(Arc::new(move |account,previous| {
            if let Ok(mut notices) = notices.lock()
                && notices.get(&account.id).is_some_and(|entry| entry.state != notice_state(account)) {
                notices.remove(&account.id);
            }
            if let Ok(mut pending) = pending.lock()
                && pending.get(&account.id).is_some_and(|entry| entry.state != notice_state(account)) {
                pending.remove(&account.id);
            }
            if previous != &account.health {writer.record_account_health(account,previous);}
            writer.record_account(account);
            let _=changes.send(json!({"event":"account_changed","data":{"id":account.id,"health":account.health,"user_state":account.user_state,"plan":account.plan,"generation":account.generation}}));
        }));
        }
        Arc::new(Self {
            outside_owner: Arc::new(outside_owner::OutsideOwner::new(store.home())),
            catalogs: Arc::new(crate::catalog::CatalogCache::default()),
            store,
            wait_owner,
            obs,
            events,
            limits: Mutex::new(BTreeMap::new()),
            probes: Arc::new(Mutex::new(BTreeSet::new())),
            released_quota: Arc::new(Mutex::new(BTreeMap::new())),
            usage_window_history: Arc::new(Mutex::new(BTreeMap::new())),
            volatile: Arc::new(Mutex::new(BTreeMap::new())),
            selection_owner: selection::SelectionOwner::default(),
            inflight: Arc::new(Mutex::new(BTreeMap::new())),
            poller: Mutex::new(None),
            refresh_attention: Mutex::new(BTreeSet::new()),
            pacing: Mutex::new(BTreeMap::new()),
            rate_hold_secs: AtomicU64::new(DEFAULT_RATE_HOLD_SECS),
            quota_notices,
            pending_quota,
            quota_resets: Mutex::new(BTreeMap::new()),
            pending_nonce: AtomicU64::new(0),
        })
    }

    /// Only typed notification fields enter this bounded, process-local map.
    pub(crate) fn set_quota_notice(&self, account: &Account, notice: Value, model: Option<&str>) {
        publish_quota_notice(&self.quota_notices, &self.events, account, notice, model);
    }

    pub(crate) fn observe_quota_reset(&self, id: &str, reset: Option<DateTime<Utc>>) {
        if let Ok(mut resets) = self.quota_resets.lock() {
            resets.retain(|_, reset| *reset > Utc::now());
            resets.remove(id);
            if let Some(reset) = reset.filter(|r| *r > Utc::now())
                && resets.len() < 4096
            {
                resets.insert(id.to_owned(), reset);
            }
        }
    }

    pub(crate) fn observed_quota_reset(&self, account: &Account) -> Option<DateTime<Utc>> {
        let reset = self.quota_resets.lock().ok()?.get(&account.id).copied()?;
        matches!(&account.health, Health::Cooling { reason: HealthReason::Quota, until, .. }
            if *until == reset && reset > Utc::now())
        .then_some(reset)
    }

    /// Observation-only entries serialize as quota_notice:null until traffic
    /// resolves an actual forced placement. They share the existing bounded map.
    pub(crate) fn quota_observations(
        &self,
        provider: Provider,
        prior: Option<&str>,
    ) -> Vec<(String, Value, Option<String>)> {
        self.quota_notices
            .lock()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(id, entry)| {
                        entry.provider == provider && prior.is_none_or(|prior| prior == id.as_str())
                    })
                    .map(|(id, entry)| (id.clone(), entry.state.clone(), entry.model.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn quota_observation_current(&self, id: &str, state: &Value) -> bool {
        self.quota_notices
            .lock()
            .map(|entries| entries.get(id).is_some_and(|entry| &entry.state == state))
            .unwrap_or(false)
    }

    #[cfg(feature = "testkit")]
    pub fn pending_quota_count_for_test(&self, key: &str) -> usize {
        self.pending_quota_tickets(quota_session(Some(key)).as_deref())
            .len()
    }

    pub(crate) fn pending_quota_tickets(
        &self,
        session_hash: Option<&str>,
    ) -> Vec<PendingQuotaTicket> {
        self.pending_quota
            .lock()
            .map(|pending| {
                pending
                    .values()
                    .filter(|entry| entry.session_hash.as_deref() == session_hash)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn pending_quota(
        &self,
        id: &str,
        session_hash: Option<String>,
        model: Option<&str>,
    ) -> Option<PendingQuotaTicket> {
        let store = self.store.clone();
        let key = id.to_owned();
        let account = crate::boxes::spawn_blocking(move || store.load(&key))
            .await
            .ok()?
            .ok()?;
        let mut pending = self.pending_quota.lock().ok()?;
        if pending.len() >= 4096 && !pending.contains_key(id) {
            return None;
        }
        let version = self
            .pending_nonce
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |version| {
                version.checked_add(1)
            })
            .ok()?;
        let ticket = PendingQuotaTicket {
            id: id.to_owned(),
            version,
            state: notice_state(&account),
            session_hash,
            model: model.map(str::to_owned),
        };
        pending.insert(id.to_owned(), ticket.clone());
        Some(ticket)
    }

    /// The captured nonce, session, model and state must ALL still match.
    /// Enumeration followed by any await cannot consume a replacement record.
    pub(crate) fn take_pending_quota(&self, ticket: &PendingQuotaTicket) -> bool {
        let Ok(mut pending) = self.pending_quota.lock() else {
            return false;
        };
        if pending.get(&ticket.id) != Some(ticket) {
            return false;
        }
        pending.remove(&ticket.id);
        true
    }

    pub(crate) async fn credit_headers(
        &self,
        id: &str,
        headers: &HeaderMap,
        observation: &QuotaObservation,
    ) {
        // Require evidence on THIS successful response, never a merged old signal.
        let serving = headers
            .get("x-codex-credits-serving")
            .and_then(|v| v.to_str().ok());
        let active = headers
            .get("x-codex-active-limit")
            .and_then(|v| v.to_str().ok());
        if serving == Some("true") || (serving.is_none() && active == Some("credits")) {
            self.credit_notice(id, observation.observed_at.clone())
                .await;
        }
    }

    async fn credit_notice(&self, id: &str, observed_at: Value) {
        if observed_at.is_null() {
            return;
        }
        let store = self.store.clone();
        let obs = self.obs.clone();
        let notices = self.quota_notices.clone();
        let events = self.events.clone();
        let id = id.to_owned();
        // Serialize the final guard, latest observation, health reclassification,
        // and display with settings changes. No stale success may reopen a paid
        // span after off or override newer exhaustion evidence.
        let _ = crate::boxes::spawn_blocking(move || -> Result<(), ()> {
            let _guard = store.transaction().map_err(|_| ())?;
            let account = store.read_account_unlocked(&id).map_err(|_| ())?;
            if !paid_observation_allowed(&account) { return Ok(()); }
            let Some(snapshot) = obs.paid_serving_proof(&id, &observed_at) else { return Ok(()); };
            if crate::credits::serving_ended(&snapshot) { return Ok(()); }
            let account = store.update_metadata_unlocked(&id, |a| {
                a.apply_health_signal(crate::accounts::HealthSignal::UsageSnapshot {
                    snapshot:snapshot.clone(), model:None, projected_allowance:0.0
                }, Utc::now());
            }).map_err(|_| ())?;
            if !paid_observation_allowed(&account) { return Ok(()); }
            dashboard_credit_observation(&obs, &id, true, &snapshot);
            let (window,reset_at) = crate::relay::notices::limiting_window(&account,&snapshot);
            publish_quota_notice(&notices,&events,&account,json!({"action":"credits","window":window,
                "reset_at":reset_at,"next_account":null,"earliest_account":null,"observed_at":Utc::now(),"model_limited":false}),None);
            Ok(())
        }).await;
    }

    pub fn set_rate_hold_secs(&self, secs: u64) {
        self.rate_hold_secs.store(secs.max(1), Ordering::Relaxed);
    }

    fn pacing_state<'a>(
        states: &'a mut BTreeMap<String, PacingState>,
        id: &str,
    ) -> &'a mut PacingState {
        states.entry(id.to_owned()).or_default()
    }

    pub fn pacing_snapshot(&self, id: &str) -> PacingSnapshot {
        self.pacing_snapshot_at(id, Instant::now())
    }

    pub fn snapshot(&self, id: &str) -> PacingSnapshot {
        self.pacing_snapshot(id)
    }

    /// Test-clock-friendly single-step admission check. The async `admit`
    /// method uses the same gate and additionally queues blocked callers.
    pub fn admit_at(&self, id: &str, now: Instant) -> bool {
        let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
        let state = Self::pacing_state(&mut states, id);
        Self::decay_pacing(state, now);
        let pacing = state.step > 0 || state.backoff_until.is_some();
        let open = state.waiting.is_empty()
            && (!pacing
                || (state.backoff_until.is_none_or(|until| now >= until)
                    && state.last_release.is_none_or(|last| {
                        now.saturating_duration_since(last) >= state.release_interval
                    })));
        if open && pacing {
            state.last_release = Some(now);
        }
        open
    }

    pub fn pacing_snapshot_at(&self, id: &str, now: Instant) -> PacingSnapshot {
        let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
        let state = Self::pacing_state(&mut states, id);
        Self::decay_pacing(state, now);
        PacingSnapshot {
            rate_backoff_until: state.backoff_until,
            rate_step: state.step,
            rate_release_interval: state.release_interval,
            waiting: state.waiting.len(),
        }
    }

    fn decay_pacing(state: &mut PacingState, now: Instant) {
        if state.backoff_until.is_some_and(|until| until <= now) {
            state.backoff_until = None;
        }
        if state.last_429.is_none() {
            return;
        }
        // A window containing a 429 is not quiet. Each following full quiet
        // window decays one step; successful responses do not reset this clock.
        while state.step > 0 && state.step_decay_at.is_some_and(|at| at <= now) {
            if state.step == 1 && !state.waiting.is_empty() {
                // A draining FIFO is still absorbing the storm. Do not erase
                // its final pacing step and release the entire tail at once.
                state.step_decay_at = Some(now + state.step_decay_interval);
                break;
            }
            state.step -= 1;
            state.step_decay_at = state.step_decay_at.map(|at| at + state.step_decay_interval);
        }
        if state.step == 0 {
            state.step_decay_at = None;
        }
        // Release spacing has its own sixty-second quiet clock. Never advance
        // last_429 while lazily applying either kind of decay.
        while state.release_interval > MIN_RELEASE
            && state.release_decay_at.is_some_and(|at| at <= now)
        {
            state.release_interval = state.release_interval.mul_f64(0.75).max(MIN_RELEASE);
            state.release_decay_at = state
                .release_decay_at
                .map(|at| at + StdDuration::from_secs(60));
        }
        if state.release_interval == MIN_RELEASE {
            state.release_decay_at = None;
        }
    }

    fn finish_queue_transition(state: &mut PacingState, had_waiters: bool, now: Instant) {
        if had_waiters && state.waiting.is_empty() && state.step == 1 {
            let after_drain = now + state.step_decay_interval;
            state.step_decay_at = Some(
                state
                    .step_decay_at
                    .map_or(after_drain, |old| old.max(after_drain)),
            );
        }
    }

    pub fn observe_429(&self, id: &str, retry_after: Option<StdDuration>) -> PacingSnapshot {
        self.observe_429_at(id, Instant::now(), Instant::now(), retry_after, 1.0)
    }

    pub fn observe_429_at(
        &self,
        id: &str,
        sent_at: Instant,
        now: Instant,
        retry_after: Option<StdDuration>,
        jitter: f64,
    ) -> PacingSnapshot {
        let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
        let state = Self::pacing_state(&mut states, id);
        Self::decay_pacing(state, now);
        let new_window = state.backoff_until.is_none_or(|until| now >= until);
        if new_window && state.window_had_429 {
            state.release_interval = (state.release_interval * 2).min(MAX_RELEASE);
        }
        if new_window {
            state.step_raised = false;
        }
        let raises_step =
            !state.step_raised && state.window_set_at.is_none_or(|set| sent_at >= set);
        if raises_step {
            state.step = state.step.saturating_add(1).min(5);
            state.step_raised = true;
        }
        let exponential = StdDuration::from_secs(1u64 << state.step);
        let base = retry_after.unwrap_or_default().max(exponential);
        let factor = jitter.clamp(0.8, 1.2);
        // Jitter may shorten our exponential guess, never server advice.
        let delay = base.mul_f64(factor).max(retry_after.unwrap_or_default());
        let candidate = now + delay;
        state.backoff_until = Some(
            state
                .backoff_until
                .map_or(candidate, |old| old.max(candidate)),
        );
        if new_window {
            state.window_set_at = Some(now);
            state.window_had_429 = true;
        }
        state.last_429 = Some(now);
        state.step_decay_interval = delay;
        state.step_decay_at = state.backoff_until.map(|until| until + delay);
        state.release_decay_at = Some(now + StdDuration::from_secs(60));
        state.wake.notify_one();
        PacingSnapshot {
            rate_backoff_until: state.backoff_until,
            rate_step: state.step,
            rate_release_interval: state.release_interval,
            waiting: state.waiting.len(),
        }
    }

    pub async fn admit(self: &Arc<Self>, id: &str) -> AdmissionGuard {
        let deadline =
            Instant::now() + StdDuration::from_secs(self.rate_hold_secs.load(Ordering::Relaxed));
        self.admit_until(id, deadline).await
    }

    /// Record the one allowed final send after initial pacing admission expires.
    /// An expired retry or cancelled wait must not call this method.
    pub fn record_forced_send(&self, id: &str) {
        let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
        let state = Self::pacing_state(&mut states, id);
        let now = Instant::now();
        Self::decay_pacing(state, now);
        if state.step > 0 || state.backoff_until.is_some() {
            state.last_release = Some(now);
            state.wake.notify_one();
        }
    }

    /// The request budget also bounds later retries. Normal releases stay FIFO;
    /// budget expiry returns Forced. Only initial admission may send once;
    /// that actual dispatch must call record_forced_send. Retries stop on expiry.
    pub async fn admit_until(self: &Arc<Self>, id: &str, deadline: Instant) -> AdmissionGuard {
        let local_deadline =
            Instant::now() + StdDuration::from_secs(self.rate_hold_secs.load(Ordering::Relaxed));
        let waiter = Arc::new(PacingWaiter {
            deadline: deadline.min(local_deadline),
            forced: std::sync::atomic::AtomicBool::new(false),
            notify: Notify::new(),
            cancelled: std::sync::atomic::AtomicBool::new(false),
        });
        let immediate = {
            let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
            let state = Self::pacing_state(&mut states, id);
            let now = Instant::now();
            Self::decay_pacing(state, now);
            let pacing = state.step > 0 || state.backoff_until.is_some();
            let open = state.waiting.is_empty()
                && (!pacing
                    || (state.backoff_until.is_none_or(|until| now >= until)
                        && state.last_release.is_none_or(|last| {
                            now.saturating_duration_since(last) >= state.release_interval
                        })));
            if open || now >= waiter.deadline {
                waiter
                    .forced
                    .store(!open && now >= waiter.deadline, Ordering::Release);
                if pacing && open {
                    state.last_release = Some(now);
                }
                true
            } else {
                state.waiting.push_back(waiter.clone());
                state.wake.notify_one(); // a later arrival can have less request budget
                if !state.release_task {
                    state.release_task = true;
                    let runtime = Arc::clone(self);
                    let account = id.to_owned();
                    crate::boxes::spawn(async move {
                        runtime.release_loop(account).await;
                    });
                }
                false
            }
        };
        if !immediate {
            let cancellation = AdmissionCancellation {
                runtime: Arc::downgrade(self),
                id: id.to_owned(),
                waiter: waiter.clone(),
            };
            waiter.notify.notified().await;
            drop(cancellation);
        }
        AdmissionGuard {
            waited: !immediate,
            admission: if waiter.forced.load(Ordering::Acquire) {
                Admission::Forced
            } else {
                Admission::Released
            },
            runtime: Arc::downgrade(self),
            id: id.to_owned(),
        }
    }

    async fn release_loop(self: Arc<Self>, id: String) {
        loop {
            let (wait, wake, done) = {
                let mut states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
                let state = Self::pacing_state(&mut states, &id);
                let now = Instant::now();
                Self::decay_pacing(state, now);
                let had_waiters = !state.waiting.is_empty();
                while state
                    .waiting
                    .front()
                    .is_some_and(|waiter| waiter.cancelled.load(Ordering::Acquire))
                {
                    state.waiting.pop_front();
                }
                Self::finish_queue_transition(state, had_waiters, now);
                let selected = state
                    .waiting
                    .iter()
                    .position(|w| !w.cancelled.load(Ordering::Acquire) && now >= w.deadline)
                    .unwrap_or(0);
                let Some(waiter) = state.waiting.get(selected).cloned() else {
                    state.release_task = false;
                    break;
                };
                let deadline = waiter.deadline;
                let pacing = state.step > 0 || state.backoff_until.is_some();
                let gate = if pacing {
                    state.backoff_until.unwrap_or(now).max(
                        state
                            .last_release
                            .map_or(now, |last| last + state.release_interval),
                    )
                } else {
                    now
                };
                if now >= gate || now >= deadline {
                    let forced = now >= deadline;
                    state.waiting.remove(selected);
                    Self::finish_queue_transition(state, true, now);
                    if pacing && !forced {
                        state.last_release = Some(now);
                    }
                    (Some(waiter), state.wake.clone(), forced)
                } else {
                    (None, state.wake.clone(), false)
                }
            };
            if let Some(waiter) = wait {
                waiter.forced.store(done, Ordering::Release);
                waiter.notify.notify_one();
                continue;
            }
            let sleep_for = {
                let states = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
                let state = states.get(&id).expect("pacing state exists");
                let now = Instant::now();
                let pacing = state.step > 0 || state.backoff_until.is_some_and(|until| until > now);
                let next = if pacing {
                    state
                        .backoff_until
                        .unwrap_or(now)
                        .max(
                            state
                                .last_release
                                .map_or(now, |last| last + state.release_interval),
                        )
                        .min(
                            state
                                .waiting
                                .iter()
                                .filter(|w| !w.cancelled.load(Ordering::Acquire))
                                .map(|w| w.deadline)
                                .min()
                                .unwrap_or(now),
                        )
                } else {
                    now
                };
                next.saturating_duration_since(now)
            };
            tokio::select! {
                _ = tokio::time::sleep(sleep_for) => {},
                _ = wake.notified() => {},
            }
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    pub fn set_refresh_attention(&self, id: &str, attention: bool) {
        let mut flags = self
            .refresh_attention
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let changed = if attention {
            flags.insert(id.into())
        } else {
            flags.remove(id)
        };
        if changed {
            let _ = self.events.send(
                json!({"event":"account_changed","data":{"id":id,"refresh_attention":attention}}),
            );
        }
    }

    pub(crate) fn set_poller(&self, poller: &Arc<crate::quota::UsagePoller>) {
        *self.poller.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(poller));
    }

    pub fn track_inflight(self: &Arc<Self>, id: &str) -> InflightGuard {
        if let Ok(mut counts) = self.inflight.lock() {
            let count = counts.entry(id.to_owned()).or_default();
            *count = count.saturating_add(1);
        }
        InflightGuard {
            runtime: Arc::downgrade(self),
            id: id.to_owned(),
        }
    }

    pub fn inflight_count(&self, id: &str) -> usize {
        self.inflight
            .lock()
            .ok()
            .and_then(|counts| counts.get(id).copied())
            .unwrap_or(0)
    }

    pub fn probing(&self, id: &str) -> bool {
        self.probes.lock().map(|p| p.contains(id)).unwrap_or(true)
    }
    pub fn blocked_in_memory(&self, id: &str) -> bool {
        self.volatile
            .lock()
            .map(|v| v.contains_key(id))
            .unwrap_or(true)
    }
    pub fn clear_memory_health(&self, account: &Account) {
        self.clear_memory_health_if(account, false);
    }

    fn clear_memory_health_if(&self, account: &Account, quota_only: bool) {
        if let Ok(mut pending) = self.pending_quota.lock() {
            pending.remove(&account.id);
        }
        if let Ok(mut notices) = self.quota_notices.lock() {
            notices.remove(&account.id);
        }
        if let Ok(mut health) = self.volatile.lock()
            && (!quota_only
                || health.get(&account.id).is_some_and(|health| {
                    matches!(
                        health,
                        Health::Cooling {
                            reason: HealthReason::Quota,
                            ..
                        }
                    )
                }))
            && health.contains_key(&account.id)
        {
            self.selection_owner.invalidate();
            health.remove(&account.id);
        }
        let _=self.events.send(json!({"event":"account_changed","data":{"id":account.id,"health":account.health,"user_state":account.user_state}}));
    }
    pub fn begin_probe(self: &Arc<Self>, account: &Account) -> Result<Option<Probe>, ProbeBusy> {
        let released = self.released_quota.lock().map_err(|_| ProbeBusy)?;
        let quota_pending = released.get(&account.id).is_some_and(|r| r.pending);
        if (!account.auth_probe_pending && account.auth_failures == 0 && !quota_pending)
            || !matches!(
                account.health,
                Health::Ready
                    | Health::Cooling {
                        reason: HealthReason::Quota,
                        ..
                    }
            )
        {
            return Ok(None);
        }
        let mut probes = self.probes.lock().map_err(|_| ProbeBusy)?;
        if probes.contains(&account.id) {
            return Err(ProbeBusy);
        }
        self.selection_owner.invalidate();
        probes.insert(account.id.clone());
        Ok(Some(Probe {
            runtime: Arc::downgrade(self),
            id: account.id.clone(),
        }))
    }
    pub async fn probe_success(&self, id: &str) -> Result<(), ()> {
        self.finish_probe(id, true).await
    }

    pub(crate) async fn poll_probe_success(&self, id: &str) -> Result<(), ()> {
        self.finish_probe(id, false).await
    }

    async fn finish_probe(&self, id: &str, serving: bool) -> Result<(), ()> {
        let store = self.store.clone();
        let id = id.to_owned();
        let released_id = id.clone();
        crate::boxes::spawn_blocking(move || {
            store
                .update_metadata(&id, |a| {
                    if a.health == Health::Ready {
                        a.auth_failures = 0;
                        a.auth_probe_pending = false;
                    }
                })
                .map_err(|_| ())
        })
        .await
        .map_err(|_| ())??;
        if serving
            && let Ok(mut released) = self.released_quota.lock()
            && let Some(release) = released.get_mut(&released_id)
        {
            release.pending = false;
        }
        Ok(())
    }

    pub fn emit_account(&self, account: &Account) {
        if let Ok(mut pending) = self.pending_quota.lock() {
            pending.remove(&account.id);
        }
        if let Ok(mut notices) = self.quota_notices.lock() {
            notices.remove(&account.id);
        }
        if let Ok(mut health) = self.volatile.lock() {
            self.selection_owner.invalidate();
            health.insert(account.id.clone(), account.health.clone());
        }
        let _=self.events.send(json!({"event":"account_changed","data":{"id":account.id,"health":account.health,"user_state":account.user_state}}));
    }

    /// Explicit operator probe. Only quota cooling is cleared; credentials,
    /// payment/auth restrictions and user choices remain unchanged.
    pub async fn release_quota_hold(self: &Arc<Self>, id: &str) -> Result<Account, ()> {
        let store = self.store.clone();
        let runtime = self.clone();
        let id = id.to_owned();
        let account = crate::boxes::spawn_blocking(move || {
            let _guard = store.transaction().map_err(|_| ())?;
            let account = store.read_account_unlocked(&id).map_err(|_| ())?;
            if store.writes_stopped() {
                return Err(());
            }
            // A manual probe must not bypass the preventive credit hold, even
            // before the first paid-serving signal arrives.
            if runtime
                .obs
                .quota_snapshot(&id)
                .is_some_and(|snapshot| credit_protected(&account, &snapshot))
            {
                return Err(());
            }
            if !matches!(
                account.health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
            ) {
                return Err(());
            }
            // Publish the cutoff with the durable state under the same writer
            // lock. Cancellation cannot leave Ready without its probe marker.
            let released_at = Utc::now();
            let account = store
                .update_metadata_with_cause_unlocked(
                    &id,
                    crate::accounts::MetadataCause::Mutation(
                        crate::accounts::MetadataMutation::Release,
                    ),
                    |account| {
                        account.health = Health::Ready;
                        account.quota_cooling = None;
                        account.quota_credit_releasable = false;
                    },
                )
                .map_err(|_| ())?;
            runtime.released_quota.lock().map_err(|_| ())?.insert(
                account.id.clone(),
                ReleasedQuota {
                    at: released_at,
                    pending: true,
                    signals: Default::default(),
                    signal_times: Default::default(),
                    window_statuses: Default::default(),
                },
            );
            runtime.clear_memory_health_if(&account, true);
            Ok::<_, ()>(account)
        })
        .await
        .map_err(|_| ())??;
        Ok(account)
    }

    /// Explicit release supersedes only older selection evidence. Display and
    /// persisted usage stay intact; fresh observations and health gates win.
    /// Process-local: restart conservatively requires another operator release.
    pub(crate) fn selection_quota(
        &self,
        account: &Account,
        mut quota: Option<Value>,
    ) -> Option<Value> {
        let Ok(released) = self.released_quota.lock() else {
            return quota;
        };
        let Some(release) = released.get(&account.id) else {
            return quota;
        };
        let Some(snapshot) = quota.as_mut() else {
            return quota;
        };
        filter_released_quota(account, snapshot, release);
        quota
    }

    /// Wrap the blocking chooser, then call `eligible(id, existing_placement)`
    /// from its admission callback while the binding mutation gate is held.
    /// Keep candidates intact so C7 can still hold a cooling original account.
    ///
    /// Lock order: store transaction -> released quota -> probes -> volatile
    /// health -> binding mutation. The callback must not reacquire store/runtime
    /// locks. All guards remain held through policy and binding publication.
    pub(crate) fn with_selection_admission<T>(
        &self,
        bindings: &crate::bindings::BindingTable,
        provider: Provider,
        model: Option<&str>,
        choose: impl FnOnce(&dyn Fn(&str, bool) -> bool) -> T,
    ) -> Result<T, ()> {
        self.with_selection_admission_models(bindings, provider, |eligible| {
            choose(&|id, existing| eligible(id, existing, model))
        })
    }

    /// Placement may retain a proved model or clear an unproved implicit default.
    /// Check its actual effective model without reacquiring any admission locks.
    pub(crate) fn with_selection_admission_models<T>(
        &self,
        bindings: &crate::bindings::BindingTable,
        provider: Provider,
        choose: impl FnOnce(&dyn Fn(&str, bool, Option<&str>) -> bool) -> T,
    ) -> Result<T, ()> {
        let _transaction = self.store.transaction().map_err(|_| ())?;
        // begin_probe also locks released quota before probes.
        let released = self.released_quota.lock().map_err(|_| ())?;
        let probes = self.probes.lock().map_err(|_| ())?;
        let volatile = self.volatile.lock().map_err(|_| ())?;
        // 배정 콜백은 이미 바인딩 잠금을 보유하므로 그 전에 대화 수 변경 시각을 읽는다.
        let changes: BTreeMap<_, _> = self
            .store
            .flexible_accounts()
            .into_iter()
            .filter_map(|id| bindings.try_count_change(&id).ok().map(|at| (id, at)))
            .collect();
        let eligible = |id: &str, existing_placement: bool, model: Option<&str>| {
            if self.store.writes_stopped() || probes.contains(id) || volatile.contains_key(id) {
                return false;
            }
            let Ok(mut account) = self.store.read_account_unlocked(id) else {
                return false;
            };
            // Expire only this local copy: no observer or durable mutation is
            // needed to assess the current row under the transaction.
            account.expire_health(Utc::now());
            if account.provider != provider
                || !account.eligible(model)
                || (account.drain && !existing_placement)
                || !self
                    .store
                    .tokens_unlocked(&account)
                    .is_ok_and(|tokens| !tokens.access_token.is_empty())
            {
                return false;
            }
            let mut quota = self.obs.quota_snapshot(id);
            if let (Some(snapshot), Some(release)) = (quota.as_mut(), released.get(id)) {
                filter_released_quota(&account, snapshot, release);
            }
            quota_policy::project_at(
                &self.store,
                &self.obs,
                &mut account,
                quota.as_ref(),
                Utc::now(),
                existing_placement,
                |id| changes.get(id).copied().ok_or(()),
            );
            bindings.account_dispatch_eligible(
                &crate::bindings::Candidate {
                    account,
                    quota,
                    inflight: 0,
                },
                model,
            )
        };
        Ok(choose(&eligible))
    }

    pub async fn transition(&self, id: &str, signal: HealthSignal) -> Result<Account, ()> {
        self.transition_attributed(id, signal, None).await
    }

    /// `transition`, plus the cause of a Claude quota hold: the rejected
    /// window of the observed `snapshot` whose reset is the hold deadline. The
    /// cause only fills a missing one and never changes health or deadlines.
    pub(crate) async fn transition_attributed(
        &self,
        id: &str,
        signal: HealthSignal,
        observed: Option<serde_json::Value>,
    ) -> Result<Account, ()> {
        let store = self.store.clone();
        let id = id.to_owned();
        let account = crate::boxes::spawn_blocking(move || {
            let _guard = store.transaction().map_err(|_| ())?;
            let cause = if matches!(
                &signal,
                HealthSignal::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
            ) {
                crate::accounts::MetadataMutation::QuotaRejected
            } else {
                crate::accounts::MetadataMutation::Ordinary
            };
            let updated = store
                .update_metadata_with_cause_unlocked(
                    &id,
                    crate::accounts::MetadataCause::Mutation(cause),
                    |account| {
                        use crate::accounts::HealthSignal as Signal;
                        let signal = match signal {
                            HealthSignal::Cooling {
                                reason,
                                until,
                                scope,
                            } => Signal::Cooling {
                                reason,
                                until,
                                scope,
                            },
                            HealthSignal::Revoked(reason) => Signal::Revoked { reason },
                            HealthSignal::AuthFailure => Signal::AuthAfterRefresh,
                            HealthSignal::Ready => Signal::Ready,
                        };
                        let now = Utc::now();
                        account.apply_health_signal(signal, now);
                        if let Some(snapshot) = &observed {
                            account.attribute_quota_cause(snapshot, now);
                        }
                    },
                )
                .map_err(|_| ())?;
            Ok::<_, ()>(updated)
        })
        .await
        .map_err(|_| ())??;
        Ok(account)
    }

    pub async fn eligible(&self, id: &str, model: Option<&str>) -> bool {
        if self.blocked_in_memory(id) || self.probing(id) {
            return false;
        }
        let store = self.store.clone();
        let id = id.to_owned();
        let model = model.map(str::to_owned);
        let obs = self.obs.clone();
        crate::boxes::spawn_blocking(move || {
            store.takeover_fenced(&id).is_ok_and(|fenced| !fenced)
                && store.load(&id).is_ok_and(|a| {
                    let now = Utc::now();
                    a.eligible_at(model.as_deref(), now)
                        && ((a.reserve_5h == 0 && a.reserve_7d == 0)
                            || quota_policy::eligible(&store, &obs, &a, now))
                })
        })
        .await
        .unwrap_or(false)
    }

    pub async fn change(
        &self,
        id: &str,
        user_state: Option<UserState>,
        label: Option<String>,
        drain: Option<bool>,
        allow_credits: Option<bool>,
    ) -> Result<Account, ()> {
        self.change_with_reserves(id, user_state, label, drain, allow_credits, None, None)
            .await
    }

    #[allow(clippy::too_many_arguments)] // Mirrors the independent optional fields of the account PATCH.
    pub async fn change_with_reserves(
        &self,
        id: &str,
        user_state: Option<UserState>,
        label: Option<String>,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        reserve_5h: Option<u8>,
        reserve_7d: Option<u8>,
    ) -> Result<Account, ()> {
        self.change_with_reserves_revision(
            id,
            user_state,
            label,
            drain,
            allow_credits,
            reserve_5h,
            reserve_7d,
            None,
            None,
        )
        .await
        .map_err(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn change_with_reserves_revision(
        &self,
        id: &str,
        user_state: Option<UserState>,
        label: Option<String>,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        reserve_5h: Option<u8>,
        reserve_7d: Option<u8>,
        policy: Option<crate::config::QuotaPolicy>,
        revision: Option<String>,
    ) -> Result<Account, crate::accounts::StoreError> {
        use crate::accounts::StoreError;
        if reserve_5h.is_some_and(|v| v > 100) || reserve_7d.is_some_and(|v| v > 100) {
            return Err(StoreError::InvalidData);
        }
        if label
            .as_ref()
            .is_some_and(|l| l.len() > 256 || l.chars().any(char::is_control))
        {
            return Err(StoreError::InvalidData);
        }
        let store = self.store.clone();
        let id = id.to_owned();
        let obs = self.obs.clone();
        let notices = self.quota_notices.clone();
        let account = crate::boxes::spawn_blocking(move || {
            store.update_reserve_settings_revision(
                &id,
                drain,
                allow_credits,
                reserve_5h,
                reserve_7d,
                policy,
                revision.as_deref(),
                |a| {
                    if let Some(state) = user_state {
                        a.user_state = state;
                    }
                    if let Some(label) = label {
                        a.label = label;
                    }
                    if let Some(drain) = drain {
                        a.drain = drain;
                    }
                    if let Some(reserve) = reserve_5h {
                        a.reserve_5h = reserve;
                    }
                    if let Some(reserve) = reserve_7d {
                        a.reserve_7d = reserve;
                    }
                    if let Some(allow) = allow_credits {
                        a.allow_credits = allow;
                    }
                    if allow_credits == Some(false) {
                        let snapshot = obs.quota_snapshot(&a.id).unwrap_or_default();
                        dashboard_credit_observation(&obs, &a.id, false, &snapshot);
                        if let Ok(mut notices) = notices.lock()
                            && notices
                                .get(&a.id)
                                .is_some_and(|entry| entry.notice["action"] == "credits")
                        {
                            notices.remove(&a.id);
                        }
                    }
                    if allow_credits.is_some()
                        && let Some(snapshot) = obs.quota_snapshot(&id)
                    {
                        let now = Utc::now();
                        let signal = || crate::accounts::HealthSignal::UsageSnapshot {
                            snapshot: snapshot.clone(),
                            model: None,
                            projected_allowance: 0.0,
                        };
                        if allow_credits == Some(true)
                            && a.quota_credit_releasable
                            && matches!(&a.health, Health::Cooling {
                                reason: HealthReason::Quota, scope, ..
                            } if scope == "account")
                        {
                            // Release only a hold that C5 attributes to disabled credits.
                            // Classify from Ready so existing cooling cannot mask hard limits.
                            let mut classified = a.clone();
                            classified.health = Health::Ready;
                            classified.quota_cooling = None;
                            classified.allow_credits = false;
                            classified.apply_health_signal(signal(), now);
                            let credit_hold = matches!(&classified.health, Health::Cooling {
                                reason: HealthReason::Quota, scope, ..
                            } if scope == "account");
                            classified.health = Health::Ready;
                            classified.quota_cooling = None;
                            classified.allow_credits = true;
                            classified.apply_health_signal(signal(), now);
                            if credit_hold && classified.health == Health::Ready {
                                a.apply_health_signal(crate::accounts::HealthSignal::Ready, now);
                            }
                        }
                        // Settings and observed health commit under the same store lock.
                        a.apply_health_signal(signal(), now);
                    }
                },
            )
        })
        .await
        .map_err(|_| StoreError::Synchronization)??;
        Ok(account)
    }

    /// Removes the account file and every per-account cache, then tells the tray and
    /// dashboard through the ordinary `account_changed` event (`removed: true`).
    /// Bindings are not rewritten and the upstream account is not revoked.
    pub async fn delete_account(&self, id: &str) -> Result<(), crate::accounts::DeleteError> {
        let store = self.store.clone();
        let obs = self.obs.clone();
        let owned = id.to_owned();
        crate::boxes::spawn_blocking(move || {
            let _gate = store.transaction()?;
            store.delete_account_unlocked(&owned)?;
            // The authoritative list is taken under the same transaction as the
            // removal, so reconciliation cannot prune an account created meanwhile.
            match store.list_unlocked() {
                Ok(existing) => {
                    if obs.reconcile_accounts(&existing).is_err() {
                        tracing::warn!(
                            code = "observation_reconcile_failed",
                            "Account observation cache persistence failed; next load will retry"
                        );
                    }
                }
                Err(_) => tracing::warn!("Account observation reconcile skipped after delete"),
            }
            Ok::<_, crate::accounts::DeleteError>(())
        })
        .await
        .map_err(|_| {
            crate::accounts::DeleteError::Store(crate::accounts::StoreError::Synchronization)
        })??;
        self.forget_account(id);
        let _ = self
            .events
            .send(json!({"event":"account_changed","data":{"id":id,"removed":true}}));
        Ok(())
    }

    /// Drops the in-memory state kept for `id`. Requests already running finish; the
    /// account is simply absent from the next selection.
    fn forget_account(&self, id: &str) {
        self.selection_owner.invalidate();
        let _ = self.catalogs.remove(id);
        if let Some(poller) = self
            .poller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
        {
            poller.forget_account(id);
        }
        if let Ok(mut limits) = self.limits.lock() {
            limits.remove(id);
        }
        if let Ok(mut probes) = self.probes.lock() {
            probes.remove(id);
        }
        if let Ok(mut released) = self.released_quota.lock() {
            released.remove(id);
        }
        if let Ok(mut history) = self.usage_window_history.lock() {
            history.remove(id);
        }
        if let Ok(mut health) = self.volatile.lock() {
            health.remove(id);
        }
        if let Ok(mut attention) = self.refresh_attention.lock() {
            attention.remove(id);
        }
        if let Ok(mut pacing) = self.pacing.lock() {
            pacing.remove(id);
        }
        if let Ok(mut resets) = self.quota_resets.lock() {
            resets.remove(id);
        }
        if let Ok(mut notices) = self.quota_notices.lock() {
            notices.remove(id);
        }
        if let Ok(mut pending) = self.pending_quota.lock() {
            pending.remove(id);
        }
    }

    pub async fn initialize_settings(
        &self,
        settings: std::collections::BTreeMap<String, crate::config::AccountConfig>,
    ) -> Result<(), ()> {
        let store = self.store.clone();
        crate::boxes::spawn_blocking(move || {
            for account in store.list().map_err(|_| ())? {
                if let Some(policy) = settings.get(&account.id).and_then(|s| s.quota_policy) {
                    store.set_quota_policy(&account.id, policy);
                }
                if let Some(settings) = settings.get(&account.id)
                    && (account.drain != settings.drain
                        || account.allow_credits != settings.allow_credits
                        || account.reserve_5h != settings.reserve_5h
                        || account.reserve_7d != settings.reserve_7d)
                {
                    store
                        .update_metadata(&account.id, |a| {
                            a.drain = settings.drain;
                            a.allow_credits = settings.allow_credits;
                            a.reserve_5h = settings.reserve_5h;
                            a.reserve_7d = settings.reserve_7d;
                        })
                        .map_err(|_| ())?;
                }
            }
            Ok::<_, ()>(())
        })
        .await
        .map_err(|_| ())?
    }

    pub async fn views(&self) -> Result<Vec<Value>, ()> {
        self.typed_views()
            .await?
            .into_iter()
            .map(admin_view::base_value)
            .collect()
    }

    pub async fn typed_views(&self) -> Result<Vec<qb_proto::AdminAccount>, ()> {
        self.account_views(None).await
    }

    async fn account_views(
        &self,
        bindings: Option<&crate::bindings::BindingTable>,
    ) -> Result<Vec<qb_proto::AdminAccount>, ()> {
        use qb_proto::admin_account::*;

        let store = self.store.clone();
        let (accounts, credential_ids, takeover_fenced, private_names) =
            crate::boxes::spawn_blocking(move || {
                let accounts = store.list().map_err(|_| ())?;
                let takeover_fenced = store.takeover_fenced_ids().map_err(|_| ())?;
                let credential_ids: BTreeSet<_> = accounts
                    .iter()
                    .filter(|a| store.tokens(a).is_ok_and(|t| !t.access_token.is_empty()))
                    .map(|a| a.id.clone())
                    .collect();
                let private_names: BTreeMap<String, String> =
                    if crate::private_names::on(store.home()) {
                        let (ids, names): (Vec<_>, Vec<_>) = accounts
                            .iter()
                            .filter_map(|a| {
                                crate::private_names::name_of(&a.email, &a.label)
                                    .map(|name| (a.id.clone(), name))
                            })
                            .unzip();
                        let labels = crate::private_names::assign(store.home(), &names);
                        ids.into_iter().zip(labels).collect()
                    } else {
                        BTreeMap::new()
                    };
                Ok::<_, ()>((accounts, credential_ids, takeover_fenced, private_names))
            })
            .await
            .map_err(|_| ())??;
        let now = Utc::now();
        // 계정 목록, 대체 가능 여부, 창별 설명에 같은 시점의 판정을 쓴다.
        let projections: BTreeMap<_, _> = accounts
            .iter()
            .map(|a| {
                let quota = self.obs.quota_snapshot(&a.id).unwrap_or_default();
                let (effective, status) = self.admin_reserve_status(a, &quota, now);
                (a.id.as_str(), (quota, effective, status))
            })
            .collect();
        let reserve_eligible = |a: &Account| {
            let status = &projections[a.id.as_str()].2;
            status
                .short
                .iter()
                .chain(&status.weekly)
                .all(|w| w.assigned_allowed)
        };
        let eligible: Vec<_> = accounts
            .iter()
            .filter(|a| {
                credential_ids.contains(&a.id)
                    && !a.drain
                    && a.eligible_at(None, now)
                    && reserve_eligible(a)
                    && !self.probing(&a.id)
                    && !self.blocked_in_memory(&a.id)
                    && !a.auth_probe_pending
                    && a.auth_failures == 0
            })
            .collect();
        if let Ok(mut released) = self.released_quota.lock() {
            released.retain(|id, _| accounts.iter().any(|a| &a.id == id));
        }
        if let Ok(mut resets) = self.quota_resets.lock() {
            resets.retain(|id, reset| *reset > now && accounts.iter().any(|a| &a.id == id));
        }
        let available = |a: &Account, model: Option<&str>| {
            credential_ids.contains(&a.id)
                && !a.drain
                && a.eligible_at(model, now)
                && reserve_eligible(a)
                && self.model_quota_status(a, model, now).is_none()
                && !self.probing(&a.id)
                && !self.blocked_in_memory(&a.id)
                && !a.auth_probe_pending
                && a.auth_failures == 0
        };
        let mut notices = self.quota_notices.lock().map_err(|_| ())?;
        notices.retain(|id, entry| {
            let Some(a) = accounts.iter().find(|a| &a.id == id) else {
                return false;
            };
            let model = entry.model.as_deref();
            let entitled = self.model_entitled_accounts(&accounts, a.provider, model);
            let notice = &mut entry.notice;
            if notice_state(a) != entry.state || a.user_state != UserState::Active {
                return false;
            }
            if notice["action"] == "credits" {
                if !a.allow_credits
                    || a.payment_until.is_some_and(|until| until > now)
                    || !matches!(
                        a.health,
                        Health::Ready
                            | Health::Cooling {
                                reason: HealthReason::Quota,
                                ..
                            }
                    )
                {
                    return false;
                }
            } else if self.model_quota_status(a, model, now).is_none() {
                return false;
            }
            if notice["action"] == "failover"
                && !accounts.iter().any(|other| {
                    notice["next_account"] == other.id
                        && other.provider == a.provider
                        && entitled.contains(&other.id)
                        && available(other, model)
                })
            {
                return false;
            }
            if notice["action"] == "exhausted" {
                if accounts
                    .iter()
                    .any(|other| entitled.contains(&other.id) && available(other, model))
                {
                    return false;
                }
                // Re-evaluate the whole participating pool, not only the previous winner.
                let earliest = accounts
                    .iter()
                    .filter(|other| {
                        other.provider == a.provider
                            && entitled.contains(&other.id)
                            && other.user_state == UserState::Active
                            && !other.drain
                    })
                    .filter_map(|other| {
                        self.model_quota_status(other, model, now)
                            .and_then(|status| {
                                status
                                    .observed_reset_at
                                    .map(|reset| (other.id.clone(), reset))
                            })
                    })
                    .min_by_key(|(_, reset)| *reset);
                let reset_at = json!(earliest.as_ref().map(|(_, reset)| *reset));
                let earliest_account = json!(earliest.map(|(id, _)| id));
                let model_limited = json!(accounts.iter().any(|other| {
                    other.provider == a.provider
                        && entitled.contains(&other.id)
                        && other.user_state == UserState::Active
                        && !other.drain
                        && self
                            .model_quota_status(other, model, now)
                            .is_some_and(|status| status.model_limited)
                }));
                if notice["reset_at"] != reset_at
                    || notice["earliest_account"] != earliest_account
                    || notice["model_limited"] != model_limited
                {
                    notice["reset_at"] = reset_at;
                    notice["earliest_account"] = earliest_account;
                    notice["model_limited"] = model_limited;
                    notice["observed_at"] = json!(now);
                }
            }
            notice["reset_at"]
                .as_str()
                .and_then(|v| v.parse::<DateTime<Utc>>().ok())
                .is_none_or(|r| r > now)
        });
        if let Ok(mut pending) = self.pending_quota.lock() {
            pending.retain(|id, entry| {
                accounts.iter().any(|a| {
                    &a.id == id
                        && a.user_state == UserState::Active
                        && notice_state(a) == entry.state
                })
            });
        }
        accounts
            .iter()
            .map(|a| {
                let quota_notice = notices.get(&a.id).map(|entry| entry.notice.clone());
                let has_alternative = eligible
                    .iter()
                    .any(|other| other.id != a.id && other.provider == a.provider);
                // Reuse actual successful C9 paid-serving context, not capability,
                // allowance, or a projected meter. C5 accepts the upstream credit
                // claim even when its displayed percent is rounded below 100.
                let credits_in_use = a.provider == Provider::Codex
                    && a.allow_credits
                    && quota_notice
                        .as_ref()
                        .is_some_and(|notice| notice["action"] == "credits");
                let (quota, effective, reserve_status) = &projections[a.id.as_str()];
                let reserve_blocked = !reserve_eligible(a);
                let pacing = self.pacing_snapshot(&a.id);
                let backoff_until = pacing.rate_backoff_until.and_then(|until| {
                    let remaining = until.saturating_duration_since(Instant::now());
                    chrono::Duration::from_std(remaining)
                        .ok()
                        .map(|d| Utc::now() + d)
                });
                let health = self
                    .volatile
                    .lock()
                    .ok()
                    .and_then(|v| v.get(&a.id).cloned())
                    .unwrap_or(a.health.clone());
                let pending = self.probing(&a.id)
                    || ((a.auth_probe_pending || a.auth_failures > 0) && health == Health::Ready);
                let quota_credit_releasable = a.quota_credit_releasable
                    && a.payment_until.is_none_or(|until| until <= now)
                    && !pending
                    && !a.auth_probe_pending
                    && a.auth_failures == 0
                    && !takeover_fenced.contains(&a.id)
                    && !self.blocked_in_memory(&a.id);
                let health = if pending {
                    AdminHealth::Cooling {
                        reason: AdminHealthReason::Auth,
                        until: admin_view::time(Utc::now()),
                        scope: "account".to_owned(),
                        probe_pending: Some(true),
                    }
                } else {
                    admin_view::health(&health)
                };
                // Derive the observed rate and the visible forecast from one
                // read, even when a balance update races the account list.
                let mut forecast = self.obs.dashboard().current_usage_forecast(
                    &a.id,
                    bindings.and_then(|table| table.account_count_changed_at(&a.id)),
                );
                // A balance can fall without a paid-serving header. Expose its
                // observed rate separately from confirmed paid usage and ETA.
                // Suppress both rate paths on a concurrent balance change.
                // The paid-serving fact above is independent of either rate.
                forecast.credit = forecast.credit.filter(|c| {
                    a.provider == Provider::Codex
                        && a.allow_credits
                        && quota["credits"]["balance"].as_f64() == Some(c.balance)
                });
                let recent_credits_per_hour = forecast
                    .credit
                    .as_ref()
                    .and_then(|c| c.recent_credits_per_hour);
                let usage_forecast = visible_usage_forecast(forecast, quota, credits_in_use);
                Ok(AdminAccount {
                    placement_capacity_tokens: self
                        .obs
                        .placement_capacity_tokens(effective, quota, now, bindings),
                    outside_used: self.outside_used(&a.id),
                    pool_eligible: a.user_state == UserState::Active
                        && reserve_eligible(a)
                        && !pending
                        && !takeover_fenced.contains(&a.id)
                        && matches!(health, AdminHealth::Ready {}),
                    takeover_pending: takeover_fenced.contains(&a.id),
                    quota_cooling: a.quota_cooling.as_ref().map(|value| AdminQuotaCooling {
                        window: value.window.clone(),
                        reset_at: admin_view::time(value.reset_at),
                        started_at: admin_view::time(value.started_at),
                    }),
                    quota_credit_releasable,
                    credit_protected: credit_protected(a, quota),
                    recent_credits_per_hour,
                    observed_at: serde_json::from_value(quota["observed_at"].clone())
                        .map_err(|_| ())?,
                    quota_notice: quota_notice
                        .filter(|notice| !notice.is_null())
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|_| ())?,
                    credits_in_use,
                    usage_forecast: admin_view::wire(&usage_forecast)?,
                    has_alternative,
                    id: a.id.clone(),
                    generation: a.generation,
                    last_refresh_at: a.token_meta.last_refresh_at.map(admin_view::time),
                    provider: match a.provider {
                        Provider::Claude => AdminProvider::Claude,
                        Provider::Codex => AdminProvider::Codex,
                    },
                    label: a.label.clone(),
                    email: a.email.clone(),
                    private_name: private_names.get(&a.id).cloned(),
                    plan: if a.provider == Provider::Codex {
                        a.plan
                            .clone()
                            .or_else(|| quota["plan"].as_str().map(str::to_owned))
                    } else {
                        quota["plan"].as_str().map(str::to_owned).or(a.plan.clone())
                    },
                    subscription: admin_view::subscription(a.subscription.as_ref()),
                    reset_credits: None,
                    user_state: match a.user_state {
                        UserState::Active => AdminUserState::Active,
                        UserState::Paused => AdminUserState::Paused,
                        UserState::Disabled => AdminUserState::Disabled,
                    },
                    source: admin_view::source(&a.source)?,
                    health,
                    probe_pending: pending,
                    pacing: AdminPacing {
                        backoff_until: backoff_until.map(admin_view::time),
                        step: pacing.rate_step,
                        release_interval_ms: pacing.rate_release_interval.as_millis() as u64,
                        waiting: pacing.waiting as u64,
                    },
                    windows: visible_windows(quota)?,
                    credits: serde_json::from_value(quota["credits"].clone()).map_err(|_| ())?,
                    last_used_at: None,
                    bound_sessions: 0,
                    token_expires_at: a.token_meta.expires_at.map(admin_view::time),
                    drain: a.drain,
                    allow_credits: a.allow_credits,
                    reserve_5h: a.reserve_5h,
                    reserve_7d: a.reserve_7d,
                    reserve_blocked,
                    reserve_status: Some(reserve_status.clone()),
                    refresh_attention: takeover_fenced.contains(&a.id)
                        || self
                            .refresh_attention
                            .lock()
                            .map(|f| f.contains(&a.id))
                            .unwrap_or(false),
                    active_sessions: 0,
                    spread_threshold: 0,
                })
            })
            .collect()
    }

    /// Compatibility serialization for callers that still consume account JSON.
    pub async fn views_with_bindings(
        &self,
        bindings: &crate::bindings::BindingTable,
    ) -> Result<Vec<Value>, ()> {
        self.typed_views_with_bindings(bindings)
            .await?
            .into_iter()
            .map(admin_view::bound_value)
            .collect()
    }

    /// Construct and update the shared contract directly; no account JSON builder.
    pub async fn typed_views_with_bindings(
        &self,
        bindings: &crate::bindings::BindingTable,
    ) -> Result<Vec<qb_proto::AdminAccount>, ()> {
        let mut views = self.account_views(Some(bindings)).await?;
        let spread = bindings.spread_threshold_snapshot();
        for view in &mut views {
            let (count, last_used) = bindings.account_stats(&view.id);
            view.bound_sessions = count as u64;
            view.last_used_at = last_used.map(admin_view::time);
            let active = bindings.active_sessions(&view.id, Utc::now());
            view.active_sessions = active as u64;
            view.spread_threshold = spread.for_account(&view.id) as u64;
        }
        Ok(views)
    }

    pub(crate) async fn eligible_unknown_model(&self, id: &str) -> bool {
        if !self.eligible(id, None).await {
            return false;
        }
        let volatile = self
            .volatile
            .lock()
            .ok()
            .and_then(|map| map.get(id).cloned());
        if matches!(volatile, Some(Health::Cooling { until, scope, .. }) if until > Utc::now() && scope.starts_with("model:"))
        {
            return false;
        }
        let store = self.store.clone();
        let id = id.to_owned();
        crate::boxes::spawn_blocking(move || store.load(&id).is_ok_and(|a| !matches!(a.health, Health::Cooling { until, scope, .. } if until > Utc::now() && scope.starts_with("model:")))).await.unwrap_or(false)
    }

    pub async fn observe_headers(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
    ) -> QuotaObservation {
        self.observe_headers_for_model(id, provider, headers, None)
            .await
    }

    pub async fn observe_headers_for_model(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
    ) -> QuotaObservation {
        self.observe_headers_inner(id, provider, headers, model, None, None)
            .await
    }

    pub(crate) async fn observe_headers_asof(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
        evidence: (
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        ),
    ) -> QuotaObservation {
        self.observe_headers_inner(id, provider, headers, model, Some(evidence), None)
            .await
    }

    pub(crate) async fn observe_headers_asof_origin(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
        evidence: (
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        ),
        origin: Option<ReportOrigin>,
    ) -> QuotaObservation {
        self.observe_headers_inner(id, provider, headers, model, Some(evidence), origin)
            .await
    }

    /// Native header application remains immediate; only optional wait proof is
    /// deferred until the caller finishes the actual bounded HTTP 429 outcome.
    pub(crate) async fn observe_http_429_headers_pending(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
        evidence: (
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        ),
        origin: Option<ReportOrigin>,
    ) -> (QuotaObservation, Option<PendingHttp429>) {
        self.observe_headers_reported_inner(
            id,
            provider,
            headers,
            model,
            Some(evidence),
            (origin, wait_owner::ReportPublication::DeferredHttp429),
        )
        .await
    }

    async fn observe_headers_inner(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
        evidence: Option<(
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        )>,
        origin: Option<ReportOrigin>,
    ) -> QuotaObservation {
        self.observe_headers_reported_inner(
            id,
            provider,
            headers,
            model,
            evidence,
            (origin, wait_owner::ReportPublication::Immediate),
        )
        .await
        .0
    }

    async fn observe_headers_reported_inner(
        &self,
        id: &str,
        provider: Provider,
        headers: &HeaderMap,
        model: Option<&str>,
        evidence: Option<(
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        )>,
        publication: (Option<ReportOrigin>, wait_owner::ReportPublication),
    ) -> (QuotaObservation, Option<PendingHttp429>) {
        let (origin, publication) = publication;
        let Some((snapshot, reported)) = self.obs.observe_headers_reported(id, provider, headers)
        else {
            self.discard_report_origin(id, origin).await;
            return (QuotaObservation::default(), None);
        };
        if let Some((bindings, asof)) = evidence {
            bindings.note_usage_observation_asof_token(id, &reported, asof);
        }
        let observed_at = snapshot["observed_at"].clone();
        let applied = self
            .apply_quota_snapshot_reported_inner(
                id,
                snapshot,
                &reported,
                model,
                (origin, publication),
                None,
                None,
                None,
            )
            .await
            .ok();
        let (account, pending) = match applied {
            Some((account, pending, _, _)) => (
                Some(account),
                pending.and_then(|receipt| match receipt {
                    wait_owner::ReportReceipt::Http(pending) => Some(pending),
                    wait_owner::ReportReceipt::Poll(_) => None,
                }),
            ),
            None => (None, None),
        };
        let quota_until = account.and_then(|account| match account.health {
            Health::Cooling {
                reason: HealthReason::Quota,
                until,
                scope,
            } if until > Utc::now()
                && (scope == "account" || model.is_some_and(|m| scope == format!("model:{m}"))) =>
            {
                Some(until)
            }
            _ => None,
        });
        (
            QuotaObservation {
                observed_at,
                quota_until,
            },
            pending,
        )
    }

    pub async fn observe_codex_event(&self, id: &str, event: &Value) {
        self.observe_codex_event_for_model(id, event, None).await;
    }

    pub async fn observe_codex_event_for_model(
        &self,
        id: &str,
        event: &Value,
        model: Option<&str>,
    ) {
        self.observe_codex_event_inner(id, event, model, None).await;
    }
    pub(crate) async fn observe_codex_event_asof(
        &self,
        id: &str,
        event: &Value,
        model: Option<&str>,
        evidence: (
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        ),
    ) {
        self.observe_codex_event_inner(id, event, model, Some(evidence))
            .await;
    }
    async fn observe_codex_event_inner(
        &self,
        id: &str,
        event: &Value,
        model: Option<&str>,
        evidence: Option<(
            &crate::bindings::BindingTable,
            crate::bindings::UsageObservationAsOf,
        )>,
    ) {
        if event["type"] != "codex.rate_limits" {
            return;
        }
        let Some((snapshot, reported)) = self.obs.observe_codex_event_reported(id, event) else {
            return;
        };
        if let Some((bindings, asof)) = evidence {
            bindings.note_usage_observation_asof_token(id, &reported, asof);
        }
        let observed_at = snapshot["observed_at"].clone();
        let _ = self
            .apply_quota_snapshot_reported(id, snapshot, &reported, model)
            .await;
        let serving = reported["signals"]["serving_from_credits"].as_bool();
        let active = reported["signals"]["active_limit"].as_str();
        if serving == Some(true) || (serving.is_none() && active == Some("credits")) {
            self.credit_notice(id, observed_at).await;
        }
    }

    /// Apply an observed snapshot through the same persisted reducer as outcomes
    /// and credential failures. Per-window timestamps identify fresh evidence.
    pub async fn apply_quota_snapshot(
        &self,
        id: &str,
        snapshot: Value,
        model: Option<&str>,
    ) -> Result<Account, ()> {
        let reported = snapshot.clone();
        self.apply_quota_snapshot_reported(id, snapshot, &reported, model)
            .await
    }

    pub(crate) async fn apply_quota_snapshot_reported(
        &self,
        id: &str,
        snapshot: Value,
        reported: &Value,
        model: Option<&str>,
    ) -> Result<Account, ()> {
        self.apply_quota_snapshot_reported_origin(id, snapshot, reported, model, None)
            .await
    }

    pub(crate) async fn apply_quota_snapshot_reported_origin(
        &self,
        id: &str,
        snapshot: Value,
        reported: &Value,
        model: Option<&str>,
        origin: Option<ReportOrigin>,
    ) -> Result<Account, ()> {
        self.apply_quota_snapshot_reported_inner(
            id,
            snapshot,
            reported,
            model,
            (origin, wait_owner::ReportPublication::Immediate),
            None,
            None,
            None,
        )
        .await
        .map(|(account, _, _, _)| account)
    }

    // 형식 오류나 조회 실패를 건너뛰어 두 정상 응답을 연속 관측으로 세지 않는다.
    pub(crate) fn break_week_confirmation(&self, id: &str) {
        if let Ok(mut history) = self.usage_window_history.lock()
            && let Some(row) = history.get_mut(id)
        {
            row.week = None;
        }
    }

    /// Apply the raw poll, plan and end-date acknowledgement in one token-fenced
    /// native transaction. Callers must not merge this report into the cache first.
    pub(crate) async fn apply_polled_usage_report(
        &self,
        report: PollUsageReport,
        wait_origin: Option<ReportOrigin>,
        outside_origin: Option<outside_owner::PollOrigin>,
        capture_receipt: bool,
    ) -> Result<(Account, Option<ObservedUsagePoll>, Option<Value>), ()> {
        let id = report.account.id.clone();
        let complete = report.complete;
        let report_started_at = report.started_at;
        let snapshot = report.snapshot.clone();
        let publication = if capture_receipt && report.complete {
            wait_owner::ReportPublication::ImmediatePollReceipt
        } else {
            wait_owner::ReportPublication::Immediate
        };
        self.apply_quota_snapshot_reported_inner(
            &id,
            snapshot.clone(),
            &snapshot,
            None,
            (wait_origin, publication),
            Some(outside_owner::PollApplication {
                origin: outside_origin,
            }),
            Some(report),
            None,
        )
        .await
        .map(|(account, receipt, snapshot, quota_applied)| {
            if complete && quota_applied && snapshot["pending_resets"].is_null() {
                self.observe_polled_placement_capacity(&account, &snapshot, report_started_at);
            }
            let receipt = receipt.and_then(|receipt| match receipt {
                wait_owner::ReportReceipt::Poll(receipt) => Some(receipt),
                wait_owner::ReportReceipt::Http(_) => None,
            });
            (account, receipt, quota_applied.then_some(snapshot))
        })
    }

    fn observe_polled_placement_capacity(
        &self,
        account: &Account,
        reported: &Value,
        started_at: DateTime<Utc>,
    ) {
        // Measurement timestamps describe dispatch for both providers. This
        // private copy does not alter quota reduction or native health proofs.
        let mut measured = reported.clone();
        if let Some(windows) = measured["windows"].as_array_mut() {
            if account.provider == Provider::Codex {
                windows.retain(|w| w["observed_at"] == json!(started_at));
            }
            for window in windows {
                if !window["observed_at"].is_null() {
                    window["observed_at"] = Value::String(started_at.to_rfc3339());
                }
            }
        }
        let blocked = self.outside_protected(&account.id)
            || self.inflight.lock().map_or(true, |counts| {
                counts.get(&account.id).copied().unwrap_or(0) > 0
            });
        self.obs
            .observe_placement_capacity(account, &measured, blocked, Utc::now());
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_quota_snapshot_reported_inner(
        &self,
        id: &str,
        snapshot: Value,
        reported: &Value,
        model: Option<&str>,
        publication: (Option<ReportOrigin>, wait_owner::ReportPublication),
        outside: Option<outside_owner::PollApplication>,
        poll: Option<PollUsageReport>,
        reset: Option<reset_recovery::ResetRecovery>,
    ) -> Result<(Account, Option<wait_owner::ReportReceipt>, Value, bool), ()> {
        let (origin, publication) = publication;
        let mut reported = reported.clone();
        let store = self.store.clone();
        let wait_owner = self.wait_owner.clone();
        let obs = self.obs.clone();
        let notices = self.quota_notices.clone();
        let account_id = id.to_owned();
        let model = model.map(str::to_owned);
        let released_quota = self.released_quota.clone();
        let outside_owner = self.outside_owner.clone();
        let outside_inflight = self.inflight.clone();
        let probes = self.probes.clone();
        let volatile = self.volatile.clone();
        let usage_window_history = self.usage_window_history.clone();
        let events = self.events.clone();
        let (account, snapshot, pending, quota_applied) =
            crate::boxes::spawn_blocking(move || -> Result<_, ()> {
                let _guard = store.transaction().map_err(|_| ())?;
                let mut snapshot = snapshot;
                let mut removed_windows = BTreeSet::new();
                let mut history_update = None;
                if let Some(report) = &poll {
                    let current = store.read_account_unlocked(&account_id).map_err(|_| ())?;
                    let tokens = store.tokens_unlocked(&current).map_err(|_| ())?;
                    let time = |value: &Value| value.as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok());
                    let previous = obs.quota_snapshot(&account_id);
                    // Receipt time cannot make an old credential/request newer.
                    if store.writes_stopped()
                        || current.provider != Provider::Codex
                        || current.source != report.account.source
                        || current.identity != report.account.identity
                        || current.token_meta != report.account.token_meta
                        || tokens.access_token != *report.access_token
                        || current.plan_observed_at.is_some_and(|at| at >= report.started_at)
                        || report.started_at > Utc::now()
                    {
                        return Err(());
                    }
                    // A label/header mutation can invalidate quota provenance
                    // without invalidating this token's descriptive plan result.
                    // Keep all receipt, inventory and probe effects on the strict
                    // lane; never accept or rebase this already captured origin.
                    if current.generation != report.account.generation
                        || previous.as_ref().and_then(|value| time(&value["observed_at"]))
                            .is_some_and(|at| at >= report.started_at)
                    {
                        let plan = reported["plan"].as_str().filter(|plan| matches!(
                            *plan, "free" | "plus" | "pro" | "prolite" | "promax" | "team" | "business" | "enterprise" | "edu" | "go" | "max"
                        )).ok_or(())?;
                        let previous_plan = current.plan.clone();
                        let mut ran = false;
                        let account = store.update_metadata_with_cause_unlocked(
                            &account_id,
                            crate::accounts::MetadataCause::Mutation(crate::accounts::MetadataMutation::Ordinary),
                            |account| {
                                ran = true;
                                // Merge only descriptive fields into the actual
                                // current record. Keep ordinary native expiry,
                                // all settings and every independent hold.
                                account.plan = Some(plan.to_owned());
                                account.plan_observed_at = Some(report.started_at);
                                if let Some(subscription) = account.subscription.as_mut()
                                    && let crate::accounts::SubscriptionMetadata::Codex { active_until: Some(until), .. } = subscription
                                {
                                    let until = *until;
                                    subscription.mark_codex_end_checked(until, report.started_at);
                                }
                            },
                        ).map_err(|_| ())?;
                        if !ran {
                            return Err(());
                        }
                        if previous_plan != account.plan {
                            obs.record_plan_change(&account, previous_plan.as_deref());
                        }
                        return Ok((account, snapshot, None, false));
                    }
                    let mut history = usage_window_history.lock().map_err(|_| ())?
                        .get(&account_id).cloned().unwrap_or_default();
                    if history.generation != current.generation {
                        history = UsageWindowHistory { generation: current.generation, ..Default::default() };
                    }
                    let observed_plan = reported["plan"].as_str();
                    history.pending_plan_change |= observed_plan.is_some_and(|plan| {
                        current.plan.as_deref().is_some_and(|old| old != plan)
                            || previous.as_ref().and_then(|value| value["plan"].as_str()).is_some_and(|old| old != plan)
                    });
                    // A partial observation never proves absence or advances a run
                    // of complete omissions. A remembered plan change waits for a
                    // complete report rather than discarding a partial window.
                    if !report.complete {
                        history.missing.clear();
                    }
                    if report.complete {
                        let windows = snapshot["windows"].as_array().ok_or(())?;
                        let mut inventory = previous.as_ref()
                            .and_then(|value| value["windows"].as_array()).cloned().unwrap_or_default();
                        // Usage cache publication can outlive a failed metadata
                        // write. The durable causing window remains absence
                        // evidence on retry even when it is no longer cached.
                        let native_cause = current.quota_cooling.as_ref().filter(|cause| {
                            !inventory.iter().any(|window| window["name"] == cause.window)
                        });
                        if let Some(cause) = native_cause {
                            inventory.push(json!({"name":cause.window,"observed_at":cause.started_at}));
                        }
                        history.missing.retain(|name, _| inventory.iter().any(|window| window["name"] == name.as_str()));
                        for old in &inventory {
                            let Some(name) = old["name"].as_str() else { continue };
                            if windows.iter().any(|window| window["name"] == name) {
                                history.missing.remove(name);
                                continue;
                            }
                            let count = history.missing.entry(name.to_owned()).or_default();
                            *count = count.saturating_add(1);
                            if (history.pending_plan_change || *count >= 2)
                                && time(&old["observed_at"]).is_none_or(|at| at < report.started_at)
                            {
                                removed_windows.insert(name.to_owned());
                            }
                        }
                        history.pending_plan_change = false;
                    }
                    // Force the root timestamp to the captured send time even if a
                    // caller accidentally supplied a response-completion timestamp.
                    snapshot["observed_at"] = json!(report.started_at);
                    let cause = current.quota_cooling.as_ref().filter(|cause| {
                        removed_windows.contains(&cause.window) && report.started_at > cause.started_at
                    });
                    // 누락된 창은 캐시에만 보존한다. 직접 측정한 표본에 섞지 않는다.
                    (snapshot, reported) = obs.observe_codex_poll_reported(
                        &account_id, snapshot, &removed_windows, cause, report.reset_windows
                    ).ok_or(())?;
                    history_update = Some(history);
                }
                // Consume the pre-send ordinal before classification, even for a
                // partial or nonqualifying raw report. Never capture on receipt.
                let mut application =
                    origin.and_then(|origin| wait_owner.accept(&account_id, origin));
                // Reset observations arrive RAW. Neither Claude's ordinary
                // complete flag nor a cache merged before Store proves coverage.
                let mut recover_reset = false;
                let mut reset_published = reset.is_none();
                if let Some(reset) = &reset {
                    let current = store.read_account_unlocked(&account_id).map_err(|_| ())?;
                    let live = obs.quota_snapshot(&account_id);
                    let covered = reset.complete() && Observability::reset_window_coverage(
                        &reported, live.as_ref(), reset.started_at(), Utc::now());
                    if application.is_some() && covered && reset.can_recover(&current, &reported, Utc::now()) {
                        if let Some(merged) = obs.observe_poll_after_reset(
                            &account_id, snapshot.clone(), reset.cleared(), reset.started_at()) {
                            snapshot = merged;
                            reset_published = true;
                            recover_reset = true;
                        } else {
                            // A newer header/expanded live inventory won the
                            // cache lock. Never retry retirement with old facts.
                            snapshot = obs.quota_snapshot(&account_id).ok_or(())?;
                        }
                    } else if let Some(merged) = obs.observe_reset_poll(&account_id, snapshot, covered, reset.started_at()) {
                        snapshot = merged;
                        reset_published = true;
                    } else {
                        snapshot = obs.quota_snapshot(&account_id).ok_or(())?;
                    }
                }
                let report_model = model.clone();
                let time = |v: &Value| v.as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok());
                let mut model = model;
                if let Some(current) = obs.quota_snapshot(&account_id) {
                    if reset.is_some() && current != snapshot {
                        // A cache change after the successful insert can only
                        // veto publication; equality never grants authority.
                        reset_published = false;
                        model = None;
                        snapshot = current;
                    } else if let Some((new, incoming)) =
                        time(&current["observed_at"]).zip(time(&snapshot["observed_at"]))
                        && new >= incoming
                    {
                        if new > incoming {
                            model = None;
                        }
                        snapshot = current;
                    }
                }
                if !reset_published {
                    recover_reset = false;
                    drop(application.take());
                }
                if reset_published && let Ok(mut released) = released_quota.lock()
                    && let Some(release) = released.get_mut(&account_id)
                {
                    release.observe(&reported, &snapshot);
                }
                let week_changed = poll.as_ref().zip(history_update.as_mut()).is_some_and(|(report, history)|
                    confirms_new_codex_week(report, &snapshot, Utc::now(), history));
                if recover_reset || week_changed {
                    // Release is not reproducible by the ordinary UsageSnapshot
                    // reducer. Its native hook revokes the old origin; never
                    // own-rotate or mint a quota/readiness proof for this change.
                    drop(application.take());
                }
                let attributed = application.is_some();
                let cause = if recover_reset || week_changed {
                    crate::accounts::MetadataCause::Mutation(crate::accounts::MetadataMutation::Release)
                } else {
                    match application.as_mut() {
                        Some(report) => crate::accounts::MetadataCause::UsageReport(report),
                        None => crate::accounts::MetadataCause::Mutation(
                            crate::accounts::MetadataMutation::Ordinary,
                        ),
                    }
                };
                let mut ran = false;
                let mut candidate = None;
                let mut readiness = None;
                let mut plan_change = None;
                let mut removed_quota_hold = false;
                let account = store
                    .update_metadata_with_cause_unlocked(&account_id, cause, |account| {
                        ran = true;
                        let mut health_snapshot = snapshot.clone();
                        if let Ok(released) = released_quota.lock()
                            && let Some(release) = released.get(&account_id)
                        {
                            filter_released_quota(account, &mut health_snapshot, release);
                        }
                        let applied_at = Utc::now();
                        if account.provider == Provider::Codex
                            && let Some(observed_at) = poll.as_ref().map(|report| report.started_at)
                            && account.plan_observed_at.is_none_or(|old| observed_at > old)
                            && let Some(plan) = reported["plan"].as_str().filter(|plan| matches!(
                                *plan, "free" | "plus" | "pro" | "prolite" | "promax" | "team" | "business" | "enterprise" | "edu" | "go" | "max"
                            ))
                        {
                            let previous = account.plan.clone();
                            account.apply_health_signal(
                                crate::accounts::HealthSignal::PlanObservation { plan: Some(plan.to_owned()) },
                                applied_at,
                            );
                            account.plan_observed_at = Some(observed_at);
                            if let Some(subscription) = account.subscription.as_mut()
                                && let crate::accounts::SubscriptionMetadata::Codex { active_until: Some(until), .. } = subscription
                            {
                                let until = *until;
                                subscription.mark_codex_end_checked(until, observed_at);
                            }
                            if previous != account.plan {
                                plan_change = Some(previous);
                            }
                        }
                        // Descriptive facts were fenced above. The proof must
                        // reproduce the quota reducer alone, with those same
                        // facts on both sides of its exact native comparison.
                        let before = attributed.then(|| account.clone());
                        // Retire only the removed window's native quota hold.
                        // The cache owner fenced freshness and retired inherited
                        // rejection; the reducer reapplies current quota evidence.
                        if account.quota_cooling.as_ref().is_some_and(|cause| {
                            removed_windows.contains(&cause.window)
                                && poll.as_ref().is_some_and(|report| report.started_at > cause.started_at)
                        }) && matches!(account.health, Health::Cooling { reason: HealthReason::Quota, .. })
                        {
                            account.health = Health::Ready;
                            account.quota_cooling = None;
                            account.quota_credit_releasable = false;
                            removed_quota_hold = true;
                        }
                        if recover_reset || week_changed {
                            account.health = Health::Ready;
                            account.quota_cooling = None;
                            account.quota_credit_releasable = false;
                        }
                        account.apply_health_signal(
                            crate::accounts::HealthSignal::UsageSnapshot {
                                snapshot: health_snapshot,
                                model: model.clone(),
                                projected_allowance: 0.0,
                            },
                            applied_at,
                        );
                        if let Some(before) = before {
                            readiness = wait_owner::classify_readiness(
                                &before,
                                account,
                                &reported,
                                report_model.as_deref(),
                                applied_at,
                            );
                            candidate = wait_owner::classify(
                                &before,
                                account,
                                &reported,
                                report_model.as_deref(),
                                applied_at,
                            );
                        }
                    })
                    .map_err(|_| ())?;
                if ran && !store.writes_stopped() && let Some(mut history) = history_update {
                    // Metadata writes advance the native generation too. Retain
                    // a committed omission run across our own successful write.
                    history.generation = account.generation;
                    usage_window_history.lock().map_err(|_| ())?.insert(account_id.clone(), history);
                }
                // Stopped updates may return Ok without running the reducer. The
                // registry also rejects an independently expired/released permit.
                let pending = if ran
                    && !store.writes_stopped()
                    && let Some(application) = application
                {
                    // No healthy ShortQuotaProof or new producer receipt. Readiness
                    // is only for existing suspended records and exact durable gen.
                    let readiness_guards = readiness.as_ref().and_then(|_| {
                        // Hold native runtime vetoes THROUGH publication, in the
                        // same order as existing registration/consumption gates.
                        let released = released_quota.lock().ok()?;
                        let probes = probes.lock().ok()?;
                        let volatile = volatile.lock().ok()?;
                        Some((released, probes, volatile))
                    });
                    let readiness = readiness.filter(|_| {
                        readiness_guards
                            .as_ref()
                            .is_some_and(|(released, probes, volatile)| {
                                !released
                                    .get(&account_id)
                                    .is_some_and(|release| release.pending)
                                    && !probes.contains(&account_id)
                                    && !volatile.contains_key(&account_id)
                                    && store
                                        .tokens_unlocked(&account)
                                        .is_ok_and(|tokens| !tokens.access_token.is_empty())
                            })
                    });
                    if candidate.is_none()
                        && matches!(
                            publication,
                            wait_owner::ReportPublication::Immediate
                                | wait_owner::ReportPublication::ImmediatePollReceipt
                        )
                        && let Some(readiness) = readiness
                    {
                        application.finish_readiness(readiness, &account);
                        None
                    } else {
                        match publication {
                            wait_owner::ReportPublication::Immediate => {
                                application.finish(candidate);
                                None
                            }
                            wait_owner::ReportPublication::ImmediatePollReceipt => application
                                .finish_poll(candidate)
                                .map(wait_owner::ReportReceipt::Poll),
                            wait_owner::ReportPublication::DeferredHttp429 => application
                                .seal_http(candidate, &account)
                                .map(wait_owner::ReportReceipt::Http),
                        }
                    }
                } else {
                    None
                };
                apply_snapshot_notices(
                    &obs,
                    &notices,
                    &account_id,
                    &account,
                    &snapshot,
                    model.as_deref(),
                );
                let publish_outside = ran && !store.writes_stopped() && outside.is_some() && reset_published
                    && snapshot["pending_resets"].is_null();
                if publish_outside
                    && let Some(outside_owner::PollApplication {
                        origin: Some(origin),
                    }) = outside
                {
                    let active = outside_inflight
                        .lock()
                        .map(|counts| counts.get(&account_id).copied().unwrap_or(0) > 0)
                        .unwrap_or(true);
                    outside_owner.observe(&account_id, &reported, origin, active);
                }
                // Native selection can take the inverse Store/bindings order.
                // Finish persistence, release Store, then publish under mutations.
                drop(_guard);
                if let Some(previous) = plan_change {
                    obs.record_plan_change(&account, previous.as_deref());
                }
                if week_changed && account.health == Health::Ready {
                    tracing::info!(account = %account_id, "Confirmed a new Codex week after a windowless quota hold");
                    let _ = events.send(json!({"event":"quota_hold_cleared","data":{
                        "id":account_id,"reason":"confirmed_new_week"
                    }}));
                }
                if removed_quota_hold && account.health == Health::Ready {
                    tracing::info!(account = %account_id, reason = "window_gone_after_plan_change", "Quota window removed by complete usage report");
                    let _ = events.send(json!({"event":"quota_hold_cleared","data":{
                        "id":account_id,"reason":"window_gone_after_plan_change"
                    }}));
                }
                if publish_outside {
                    outside_owner.publish();
                }
                Ok((account, snapshot, pending, reset_published))
            })
            .await
            .map_err(|_| ())??;
        if quota_applied {
            let _ = self
                .events
                .send(json!({"event":"quota_updated","data":{"id":id,"snapshot":snapshot}}));
        }
        Ok((account, pending, snapshot, quota_applied))
    }

    pub fn cache_limit(&self, id: &str, status: StatusCode, headers: &HeaderMap, raw: &[u8]) {
        if raw.len() > 65536 {
            return;
        }
        let headers = headers
            .iter()
            .filter(|(name, _)| {
                let n = name.as_str();
                n.starts_with("x-codex-")
                    || n.starts_with("anthropic-ratelimit-")
                    || matches!(n, "retry-after" | "content-type" | "content-encoding")
            })
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        if let Ok(mut limits) = self.limits.lock() {
            limits.insert(
                id.into(),
                LimitResponse {
                    status,
                    headers,
                    body: Bytes::copy_from_slice(raw),
                },
            );
        }
    }

    pub async fn unavailable(
        &self,
        provider: Provider,
        websocket: bool,
        model: Option<&str>,
    ) -> Response {
        let poller = self
            .poller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(poller) = poller {
            poller.before_unavailable(provider).await;
        }
        self.unavailable_known(provider, websocket, model).await
    }

    /// D41/B': when C7.5 alone keeps an otherwise usable account from serving,
    /// and when to retry: the crossed window's reset, or the next permitted
    /// usage poll when only stale, missing or post-reset evidence blocks.
    pub(crate) fn reserve_until(
        &self,
        a: &Account,
        model: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<(DateTime<Utc>, crate::accounts::health::ReserveBlock)> {
        if (a.reserve_5h == 0 && a.reserve_7d == 0) || !a.eligible_at(model, now) {
            return None;
        }
        let block = self.effective_reserve_block(a, now)?;
        // A 100 % reserve never ends by itself: the account is unusable for
        // routing (row 15), not a limit to retry against (D41).
        if block.cause == crate::accounts::health::ReserveCause::Full {
            return None;
        }
        let until = block
            .reset_at
            .filter(|reset| {
                block.cause == crate::accounts::health::ReserveCause::Crossed && *reset > now
            })
            .unwrap_or(now + Duration::seconds(RESERVE_POLL_RETRY_SECS));
        Some((until, block))
    }

    /// D41/B': a refused move off a reserve-blocked source answers like row
    /// 14, retrying at the earlier of the reserve reset and the guard's end.
    pub(crate) async fn reserve_guard_response(
        &self,
        provider: Provider,
        websocket: bool,
        model: Option<&str>,
        source: Option<&str>,
        guard_until: DateTime<Utc>,
        rejections: &BTreeMap<String, &'static str>,
    ) -> Option<Response> {
        let store = self.store.clone();
        let id = source?.to_owned();
        let account = crate::boxes::spawn_blocking(move || store.load(&id))
            .await
            .ok()?
            .ok()?;
        let now = Utc::now();
        let (until, block) = self.reserve_until(&account, model, now)?;
        let until = until.min(guard_until).max(now + Duration::seconds(1));
        if provider == Provider::Claude {
            let refusal = self
                .claude_refusal(
                    model,
                    rejections,
                    Some((&account, "reserve", Some(&block), until)),
                )
                .await;
            let mut response =
                reserve_limit_response(provider, websocket, &refusal.message, until, None);
            refusal.attach(&mut response);
            return Some(response);
        }
        let message = unavailable_message::reserve_sentence(
            &account.id,
            &block,
            until,
            &format!("quota-baton: no usable {} account now", provider.as_str()),
        );
        let promo = unavailable_message::codex_promo(
            unavailable_message::PromoKind::MoveGuard,
            &account.id,
            Some(&block),
        );
        let mut response =
            reserve_limit_response(provider, websocket, &message, until, promo.as_deref());
        let reasons = unavailable_message::reserve_sentence(
            &account.id,
            &block,
            until,
            &self.unavailable_message(provider, model, rejections).await,
        );
        RefusalLog::codex(
            "move_guard",
            Some(&account.id),
            Some(&block),
            false,
            Some(until),
            promo.is_some(),
            reasons,
        )
        .attach(&mut response);
        Some(response)
    }

    /// Only the authorized strict anchor can supply this limit response.
    /// Other unavailable states remain policy refusals, never pool evidence.
    pub(crate) async fn strict_quota_response(
        &self,
        id: &str,
        provider: Provider,
        websocket: bool,
        model: Option<&str>,
        rejections: &BTreeMap<String, &'static str>,
    ) -> Option<Response> {
        let store = self.store.clone();
        let id = id.to_owned();
        let mut account = crate::boxes::spawn_blocking(move || store.load(&id))
            .await
            .ok()?
            .ok()?;
        if !matches!(
            account.health,
            Health::Ready
                | Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
        ) {
            return None;
        }
        if let Some(health) = self
            .volatile
            .lock()
            .ok()
            .and_then(|v| v.get(&account.id).cloned())
            && let Health::Cooling { until, scope, .. } = &health
            && *until > Utc::now()
            && (scope == "account"
                || scope
                    .strip_prefix("model:")
                    .is_some_and(|m| model == Some(m)))
        {
            account.health = health;
        }
        if account.provider != provider || account.user_state != UserState::Active {
            return None;
        }
        // D41/B': strict never moves; a reserve-blocked anchor answers row 14.
        if let Some((until, block)) = self.reserve_until(&account, model, Utc::now()) {
            if provider == Provider::Claude {
                let refusal = self
                    .claude_refusal(
                        model,
                        rejections,
                        Some((&account, "reserve", Some(&block), until)),
                    )
                    .await;
                let mut response =
                    reserve_limit_response(provider, websocket, &refusal.message, until, None);
                refusal.attach(&mut response);
                return Some(response);
            }
            let message = unavailable_message::reserve_sentence(
                &account.id,
                &block,
                until,
                &format!("quota-baton: strict account {} is not serving", account.id),
            );
            let promo = unavailable_message::codex_promo(
                unavailable_message::PromoKind::Strict,
                &account.id,
                Some(&block),
            );
            let mut response =
                reserve_limit_response(provider, websocket, &message, until, promo.as_deref());
            let reasons = unavailable_message::reserve_sentence(
                &account.id,
                &block,
                until,
                &self.unavailable_message(provider, model, rejections).await,
            );
            RefusalLog::codex(
                "strict",
                Some(&account.id),
                Some(&block),
                false,
                Some(until),
                promo.is_some(),
                reasons,
            )
            .attach(&mut response);
            return Some(response);
        }
        let Health::Cooling {
            reason: HealthReason::Quota,
            until,
            scope,
        } = &account.health
        else {
            return None;
        };
        let now = Utc::now();
        if *until <= now
            || !(scope == "account"
                || scope
                    .strip_prefix("model:")
                    .is_some_and(|m| model == Some(m)))
        {
            return None;
        }
        let seconds = (*until - now).num_seconds().max(1);
        let mut response = if !websocket
            && let Some(cache) = self
                .limits
                .lock()
                .ok()
                .and_then(|m| m.get(&account.id).cloned())
                .filter(|c| c.status == StatusCode::TOO_MANY_REQUESTS)
        {
            let mut response = Response::new(Body::from(cache.body));
            *response.status_mut() = cache.status;
            *response.headers_mut() = cache.headers;
            if provider == Provider::Codex {
                RefusalLog::codex(
                    "strict",
                    Some(&account.id),
                    None,
                    true,
                    Some(*until),
                    false,
                    self.unavailable_message(provider, model, rejections).await,
                )
                .attach(&mut response);
            }
            response
        } else {
            let mut error = if provider == Provider::Codex {
                json!({"error":{"type":"usage_limit_reached","message":"quota-baton: bound account is cooling","resets_at":until.timestamp(),"resets_in_seconds":seconds}})
            } else {
                json!({"type":"error","error":{"type":"rate_limit_error","message":"quota-baton: bound account is cooling"}})
            };
            let refusal = if provider == Provider::Claude {
                let refusal = self
                    .claude_refusal(model, rejections, Some((&account, "quota", None, *until)))
                    .await;
                error["error"]["message"] = refusal.message.clone().into();
                Some(refusal)
            } else {
                None
            };
            let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(error)).into_response();
            if let Some(refusal) = refusal {
                refusal.attach(&mut response);
            } else if provider == Provider::Codex {
                let promo = unavailable_message::codex_promo(
                    unavailable_message::PromoKind::Limit,
                    &account.id,
                    None,
                );
                insert_promo(&mut response, provider, promo.as_deref());
                RefusalLog::codex(
                    "strict",
                    Some(&account.id),
                    None,
                    true,
                    Some(*until),
                    promo.is_some(),
                    self.unavailable_message(provider, model, rejections).await,
                )
                .attach(&mut response);
            }
            response
        };
        response.headers_mut().insert(
            "retry-after",
            HeaderValue::from_str(&seconds.to_string()).ok()?,
        );
        Some(response)
    }

    pub(crate) async fn unavailable_known(
        &self,
        provider: Provider,
        websocket: bool,
        model: Option<&str>,
    ) -> Response {
        self.unavailable_known_with_rejections(provider, websocket, model, &BTreeMap::new())
            .await
    }

    pub(crate) async fn unavailable_known_with_rejections(
        &self,
        provider: Provider,
        websocket: bool,
        model: Option<&str>,
        rejections: &BTreeMap<String, &'static str>,
    ) -> Response {
        let store = self.store.clone();
        let accounts = crate::boxes::spawn_blocking(move || store.list())
            .await
            .ok()
            .and_then(Result::ok);
        let list_known = accounts.is_some();
        let accounts = accounts.unwrap_or_default();
        let entitled = self.model_entitled_accounts(&accounts, provider, model);
        let candidates: Vec<_> = accounts
            .iter()
            .filter(|a| {
                a.provider == provider
                    && a.user_state == UserState::Active
                    && entitled.contains(&a.id)
            })
            .collect();
        let volatile = self.volatile.lock().map(|v| v.clone()).unwrap_or_default();
        let now = Utc::now();
        let mut cooling = Vec::new();
        let mut reserve_blocks = BTreeMap::new();
        for a in &candidates {
            let quota = self.model_quota_status(a, model, now);
            if let Some(until) = quota
                .as_ref()
                .map(|status| status.reset_at)
                .or_else(|| self.model_limited_until(a, model, now))
            {
                // A cached, exact-model exhausted window can block an otherwise
                // Ready row too. Combine concurrent holds per account before
                // taking the earliest recovery across entitled accounts.
                let cooling_for = |reason: HealthReason| {
                    std::iter::once(&a.health).chain(volatile.get(&a.id)).any(|health| {
                        matches!(health, Health::Cooling { reason: r, until, scope }
                            if *r == reason && *until > now && (scope == "account" || model.is_some_and(|m| scope == &format!("model:{m}"))))
                    })
                };
                let genuine = cooling_for(HealthReason::Quota);
                let auth = cooling_for(HealthReason::Auth);
                let replay = genuine || auth;
                // Auth cooling keeps its place in the earliest-retry order
                // (row 14), but C6.5 explains only a genuine usage limit
                // (native or reconstructed) as one.
                let limit = genuine || quota.is_some();
                let priority = replay || limit;
                let cause = if limit {
                    Some("quota")
                } else if auth {
                    Some("auth")
                } else {
                    None
                };
                cooling.push((*a, until, replay, priority, limit, cause));
            }
            if self.probing(&a.id)
                || ((a.auth_probe_pending || a.auth_failures > 0) && a.health == Health::Ready)
            {
                cooling.push((*a, now + Duration::seconds(1), false, false, false, None));
            }
            // D41/B': a reserve block ends by itself like a genuine limit, so it
            // is answered as row 14, but never with a cached genuine body.
            if let Some((until, block)) = self.reserve_until(a, model, now) {
                cooling.push((*a, until, false, true, false, None));
                reserve_blocks.insert(a.id.clone(), (until, block));
            } else if provider == Provider::Claude
                && rejections.get(&a.id) == Some(&"reserve")
                && let Some(block) = self.effective_reserve_block(a, now)
                && block.cause == crate::accounts::health::ReserveCause::Full
            {
                reserve_blocks.insert(a.id.clone(), (now, block));
            }
        }
        // Display metadata comes from this branch's existing operational holds,
        // never a second eligibility or gate evaluation by the formatter.
        let mut until_by_account = BTreeMap::new();
        for (account, until, _, _, _, _) in &cooling {
            until_by_account
                .entry(account.id.clone())
                .and_modify(|value: &mut DateTime<Utc>| *value = (*value).max(*until))
                .or_insert(*until);
        }
        let refusal = (provider == Provider::Claude).then(|| {
            ClaudeRefusal::new(
                model,
                list_known.then_some(accounts.as_slice()),
                rejections,
                &until_by_account,
                &reserve_blocks,
            )
        });
        let mut message = refusal.as_ref().map_or_else(
            || {
                unavailable_message::format_accounts(
                    provider,
                    model,
                    list_known.then_some(accounts.as_slice()),
                    rejections,
                    &until_by_account,
                )
            },
            |refusal| refusal.message.clone(),
        );
        if !cooling.is_empty() {
            // Genuine native or reconstructed quota limits, auth cooling and
            // reserves precede other fallback cooling. Within that group, use
            // the earliest entitled recovery; only a native selected account
            // can replay its body.
            cooling
                .sort_by_key(|(_, until, replay, priority, _, _)| (!*priority, *until, !*replay));
            let (a, until, replay, _, limit, cause) = cooling[0];
            let reserve_block = reserve_blocks.get(&a.id).map(|(_, block)| block);
            if provider != Provider::Claude
                && let Some(block) = reserve_block
            {
                message = unavailable_message::reserve_sentence(&a.id, block, until, &message);
            }
            // C6.5: a reserve or a genuine limit explains itself in Codex; an
            // auth-probe or other non-limit hold carries no promo.
            let kind = match (reserve_block, limit) {
                (Some(_), _) => Some(unavailable_message::PromoKind::Reserve),
                (None, true) => Some(unavailable_message::PromoKind::Limit),
                (None, false) => None,
            };
            let seconds = (until - Utc::now()).num_seconds().max(1);
            let mut result = if !websocket
                && replay
                && let Some(cache) = self.limits.lock().ok().and_then(|m| m.get(&a.id).cloned())
            {
                let mut r = Response::new(Body::from(cache.body));
                *r.status_mut() = cache.status;
                *r.headers_mut() = cache.headers;
                if provider == Provider::Codex {
                    RefusalLog::codex(
                        if limit { "limit" } else { "hold" },
                        Some(&a.id),
                        None,
                        false,
                        Some(until),
                        false,
                        message.clone(),
                    )
                    .with_cause(cause)
                    .attach(&mut r);
                }
                r
            } else {
                let promo = kind
                    .and_then(|kind| unavailable_message::codex_promo(kind, &a.id, reserve_block));
                let mut response =
                    synthesized_limit(provider, &message, until, seconds, promo.as_deref());
                if let Some(refusal) = refusal {
                    refusal.attach(&mut response);
                } else if provider == Provider::Codex {
                    RefusalLog::codex(
                        match kind {
                            Some(unavailable_message::PromoKind::Reserve) => "reserve",
                            Some(_) => "limit",
                            None => "hold",
                        },
                        Some(&a.id),
                        reserve_block,
                        false,
                        Some(until),
                        promo.is_some(),
                        message.clone(),
                    )
                    .with_cause(if reserve_block.is_some() { None } else { cause })
                    .attach(&mut response);
                }
                response
            };
            result.headers_mut().insert(
                "retry-after",
                HeaderValue::from_str(&seconds.to_string()).unwrap(),
            );
            result
        } else {
            if provider != Provider::Claude
                && candidates.iter().any(|a| {
                    self.effective_reserve_block(a, now).is_some_and(|block| {
                        block.cause != crate::accounts::health::ReserveCause::Full
                    })
                })
            {
                tracing::warn!(
                    provider = provider.as_str(),
                    "answered no-usable-account while an account is reserve-blocked"
                );
            }
            let mut error = json!({"error":{"type":"invalid_request_error","message":message}});
            if provider == Provider::Claude {
                error["type"] = "error".into();
            }
            let mut response = (StatusCode::BAD_REQUEST, Json(error)).into_response();
            if let Some(refusal) = refusal {
                refusal.attach(&mut response);
            } else if provider == Provider::Codex {
                RefusalLog::codex("no_usable", None, None, false, None, false, message)
                    .attach(&mut response);
            }
            response
        }
    }
}

/// Retry advice while only stale or missing reserve evidence blocks: inside
/// the 5–60 s band of D41/B', past the next scheduled usage poll attempt.
const RESERVE_POLL_RETRY_SECS: i64 = 30;

/// The synthesized C6.2 limit shape (row 14 without a cached genuine body).
fn synthesized_limit(
    provider: Provider,
    message: &str,
    until: DateTime<Utc>,
    seconds: i64,
    promo: Option<&str>,
) -> Response {
    let error = if provider == Provider::Codex {
        json!({"error":{"type":"usage_limit_reached","message":message,"resets_at":until.timestamp(),"resets_in_seconds":seconds}})
    } else {
        json!({"type":"error","error":{"type":"rate_limit_error","message":message}})
    };
    let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(error)).into_response();
    insert_promo(&mut response, provider, promo);
    response
}

/// C6.5: the one server text Codex shows for `usage_limit_reached`. Codex
/// only; the builder already guarantees a visible-ASCII value.
fn insert_promo(response: &mut Response, provider: Provider, promo: Option<&str>) {
    if provider == Provider::Codex
        && let Some(value) = promo.and_then(|p| HeaderValue::from_str(p).ok())
    {
        response
            .headers_mut()
            .insert("x-codex-promo-message", value);
    }
}

/// The synthesized C6.2 limit shape; a reserve block never replays a body.
fn reserve_limit_response(
    provider: Provider,
    _websocket: bool,
    message: &str,
    until: DateTime<Utc>,
    promo: Option<&str>,
) -> Response {
    let seconds = (until - Utc::now()).num_seconds().max(1);
    let mut result = synthesized_limit(provider, message, until, seconds, promo);
    result.headers_mut().insert(
        "retry-after",
        HeaderValue::from_str(&seconds.to_string()).unwrap(),
    );
    result
}

/// Per-provider subscription pool counts shared by admin state and CLI status.
/// Paused/disabled/relogin/probe-pending accounts are unavailable; active
/// canonical coolings are grouped by reason. No credential fields are read.
pub fn pool_counts(accounts: &[Value]) -> Value {
    serde_json::to_value(typed_pool_counts(accounts))
        .expect("pool counts contain only JSON-safe fields")
}

/// Typed form for the shared admin response. The compatibility Value wrapper
/// above preserves existing internal consumers; classification is computed once.
pub fn typed_pool_counts(accounts: &[Value]) -> qb_proto::admin_pool::AdminPools {
    let mut pools: qb_proto::admin_pool::AdminPools = Default::default();
    for account in accounts {
        let Some(provider @ ("claude" | "codex")) = account["provider"].as_str() else {
            continue;
        };
        let pool = if provider == "claude" {
            &mut pools.claude
        } else {
            &mut pools.codex
        };
        let kind = account["health"]["kind"].as_str().unwrap_or("unknown");
        if account["user_state"] != "active"
            || account["probe_pending"] == true
            || !matches!(kind, "ready" | "cooling")
        {
            pool.unavailable += 1;
        } else if kind == "cooling" {
            // Store-backed views have already expired their health. A volatile
            // store-error remains blocked until its pending write succeeds,
            // even after its displayed retry deadline.
            let reason = account["health"]["reason"]
                .as_str()
                .filter(|reason| {
                    matches!(
                        *reason,
                        "quota"
                            | "rate"
                            | "auth"
                            | "permission"
                            | "payment"
                            | "store_error"
                            | "link_stale"
                    )
                })
                .unwrap_or("unknown");
            pool.cooling.increment(reason);
        } else {
            pool.eligible += 1;
        }
    }
    pools
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn c6_4_pools_count_each_provider_and_cooling_reason_without_credentials() {
        let accounts = vec![
            json!({"provider":"claude","user_state":"active","health":{"kind":"ready"}}),
            json!({"provider":"claude","user_state":"active","health":{"kind":"cooling","reason":"payment","until":"2099-01-01T00:00:00Z"}}),
            json!({"provider":"claude","user_state":"disabled","health":{"kind":"ready"}}),
            json!({"provider":"codex","user_state":"active","health":{"kind":"cooling","reason":"quota","until":"2099-01-01T00:00:00Z"}}),
            json!({"provider":"codex","user_state":"active","health":{"kind":"needs_relogin"}}),
            // Volatile persistence failures do not expire into eligibility.
            json!({"provider":"codex","user_state":"active","health":{"kind":"cooling","reason":"store_error","until":"2000-01-01T00:00:00Z"}}),
        ];
        assert_eq!(
            pool_counts(&accounts),
            json!({
                "claude":{"eligible":1,"cooling":{"payment":1},"unavailable":1},
                "codex":{"eligible":0,"cooling":{"quota":1,"store_error":1},"unavailable":1}
            })
        );
    }
}

// Tests-only addition for crates/qb-core/src/account_runtime.rs.
// Append after the staged production candidate; do not replace production code.
#[cfg(test)]
mod r1_rate_tests {
    use super::*;
    use futures_util::poll;
    use std::task::Poll;

    const ID: &str = "synthetic-r1-rate";

    struct Fixture {
        runtime: Arc<AccountRuntime>,
        // Declared last: runtime/store/observability drop before the home.
        _home: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".sandbox/r1-rate-test-fixtures");
            std::fs::create_dir_all(&base).unwrap();
            let home = qb_testkit::fixture::home_in(base).unwrap();
            let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            Self {
                runtime: AccountRuntime::new(store, obs, 1.0),
                _home: home,
            }
        }
    }

    #[tokio::test]
    async fn tray2_pending_replacement_during_await_is_not_consumed_for_same_or_other_session() {
        let f = Fixture::new();
        let cpa = f._home.path().join("synthetic-pending");
        std::fs::create_dir_all(&cpa).unwrap();
        std::fs::write(cpa.join("pending.json"), serde_json::to_vec(&json!({
            "type":"codex","email":"pending@example.invalid","account_id":"synthetic-pending",
            "access_token":"synthetic-access-pending","refresh_token":"synthetic-refresh-pending",
            "expired":"2099-01-01T00:00:00Z"
        })).unwrap()).unwrap();
        crate::platform::seed_account_fixtures(
            &f.runtime.store,
            &cpa,
            &["codex:pending@example.invalid".into()],
            false,
        )
        .unwrap();
        let id = f.runtime.store.list().unwrap()[0].id.clone();
        for replacement_session in ["codex:S", "codex:T"] {
            let s = quota_session(Some("codex:S"));
            let replacement_hash = quota_session(Some(replacement_session));
            let first = f
                .runtime
                .pending_quota(&id, s.clone(), Some("private-model"))
                .await
                .unwrap();
            let (enumerated_tx, enumerated_rx) = tokio::sync::oneshot::channel();
            let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
            let runtime = f.runtime.clone();
            let consumer = crate::boxes::spawn(async move {
                let ticket = runtime.pending_quota_tickets(s.as_deref()).pop().unwrap();
                enumerated_tx.send(()).unwrap();
                // Deterministic suspension at the production enumerate/await/take boundary.
                resume_rx.await.unwrap();
                runtime.take_pending_quota(&ticket)
            });
            enumerated_rx.await.unwrap();
            let replacement = f
                .runtime
                .pending_quota(&id, replacement_hash.clone(), Some("private-model"))
                .await
                .unwrap();
            assert_eq!(first.state, replacement.state);
            assert_ne!(first.version, replacement.version);
            resume_tx.send(()).unwrap();
            assert!(
                !consumer.await.unwrap(),
                "stale consumer removed a replacement pending error"
            );
            let retained = f.runtime.pending_quota_tickets(replacement_hash.as_deref());
            assert_eq!(retained.len(), 1);
            assert!(retained[0] == replacement);
            assert!(f.runtime.take_pending_quota(&replacement));
        }
    }

    fn at(start: Instant, seconds: u64) -> Instant {
        start + StdDuration::from_secs(seconds)
    }

    // Two non-quiet windows: [0,2] and [2,6]. Quiet step windows then
    // end at 10 and 14; independent spacing decay starts at 2+60=62.
    fn two_windows(runtime: &AccountRuntime, start: Instant) {
        let first = runtime.observe_429_at(ID, start, start, None, 1.0);
        assert_eq!(first.rate_step, 1);
        assert_eq!(first.rate_backoff_until, Some(at(start, 2)));
        assert_eq!(first.rate_release_interval, MIN_RELEASE);
        let second = runtime.observe_429_at(ID, at(start, 2), at(start, 2), None, 1.0);
        assert_eq!(second.rate_step, 2);
        assert_eq!(second.rate_backoff_until, Some(at(start, 6)));
        assert_eq!(second.rate_release_interval, StdDuration::from_millis(500));
    }

    #[test]
    fn draining_an_upper_step_keeps_its_original_quiet_schedule() {
        for removal in ["release", "deadline", "cancellation"] {
            let f = Fixture::new();
            let start = Instant::now();
            two_windows(&f.runtime, start);
            {
                let mut states = f.runtime.pacing.lock().unwrap();
                let state = states.get_mut(ID).unwrap();
                let waiter = Arc::new(PacingWaiter {
                    deadline: at(start, 60),
                    forced: std::sync::atomic::AtomicBool::new(removal == "deadline"),
                    notify: Notify::new(),
                    cancelled: std::sync::atomic::AtomicBool::new(removal == "cancellation"),
                });
                state.waiting.push_back(waiter);
                // Drain at8, between the window ending6 and quiet boundary10.
                state.waiting.pop_front();
                AccountRuntime::finish_queue_transition(state, true, at(start, 8));
            }
            assert_eq!(
                f.runtime
                    .pacing_snapshot_at(ID, at(start, 10) - StdDuration::from_nanos(1))
                    .rate_step,
                2,
                "{removal}"
            );
            assert_eq!(
                f.runtime.pacing_snapshot_at(ID, at(start, 10)).rate_step,
                1,
                "{removal}"
            );
            assert_eq!(
                f.runtime.pacing_snapshot_at(ID, at(start, 14)).rate_step,
                0,
                "{removal}"
            );
            let g = Fixture::new();
            two_windows(&g.runtime, start);
            {
                let mut states = g.runtime.pacing.lock().unwrap();
                let state = states.get_mut(ID).unwrap();
                AccountRuntime::finish_queue_transition(state, true, at(start, 8));
            }
            let next = g
                .runtime
                .observe_429_at(ID, at(start, 11), at(start, 11), None, 1.0);
            assert_eq!(next.rate_step, 2, "{removal}");
            assert_eq!(next.rate_backoff_until, Some(at(start, 15)), "{removal}");
        }
    }
    #[tokio::test]
    async fn actual_fifo_release_starts_the_last_quiet_interval_at_drain() {
        let f = Fixture::new();
        f.runtime.observe_429(ID, None);
        let guards = futures_util::future::join_all((0..16).map(|_| f.runtime.admit(ID))).await;
        let drained = f
            .runtime
            .pacing
            .lock()
            .unwrap()
            .get(ID)
            .unwrap()
            .last_release
            .unwrap();
        tokio::time::sleep_until(tokio::time::Instant::from_std(
            drained + StdDuration::from_millis(400),
        ))
        .await;
        assert_eq!(
            f.runtime.pacing_snapshot(ID).rate_step,
            1,
            "the FIFO drained between decay boundaries"
        );
        let _first = f.runtime.admit(ID).await;
        let before = Instant::now();
        let _next = f.runtime.admit(ID).await;
        assert!(
            before.elapsed() >= StdDuration::from_millis(180),
            "post-drain admissions still need spacing"
        );
        let until = {
            let states = f.runtime.pacing.lock().unwrap();
            states.get(ID).unwrap().step_decay_at.unwrap()
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(
            until + StdDuration::from_millis(30),
        ))
        .await;
        assert_eq!(f.runtime.pacing_snapshot(ID).rate_step, 0);
        drop(guards);
    }
    #[test]
    fn a_queued_tail_keeps_a_full_quiet_interval_from_the_actual_drain() {
        for removal in ["release", "deadline", "cancellation"] {
            let f = Fixture::new();
            let start = Instant::now();
            f.runtime.observe_429_at(ID, start, start, None, 1.0);
            let waiter = Arc::new(PacingWaiter {
                deadline: at(start, 60),
                forced: std::sync::atomic::AtomicBool::new(false),
                notify: Notify::new(),
                cancelled: std::sync::atomic::AtomicBool::new(false),
            });
            f.runtime
                .pacing
                .lock()
                .unwrap()
                .get_mut(ID)
                .unwrap()
                .waiting
                .push_back(waiter);
            assert_eq!(f.runtime.pacing_snapshot_at(ID, at(start, 4)).rate_step, 1);
            let drained = at(start, 5) + StdDuration::from_millis(750);
            {
                let mut states = f.runtime.pacing.lock().unwrap();
                let state = states.get_mut(ID).unwrap();
                let waiter = state.waiting.pop_front().unwrap();
                if removal == "cancellation" {
                    waiter.cancelled.store(true, Ordering::Release);
                }
                if removal == "deadline" {
                    waiter.forced.store(true, Ordering::Release);
                }
                AccountRuntime::finish_queue_transition(state, true, drained);
            }
            assert_eq!(
                f.runtime.pacing_snapshot_at(ID, at(start, 6)).rate_step,
                1,
                "{removal}"
            );
            let until = drained + StdDuration::from_secs(2);
            assert_eq!(
                f.runtime
                    .pacing_snapshot_at(ID, until - StdDuration::from_nanos(1))
                    .rate_step,
                1,
                "{removal}"
            );
            assert_eq!(
                f.runtime.pacing_snapshot_at(ID, until).rate_step,
                0,
                "{removal}"
            );
        }
    }
    #[test]
    fn r1_step_decays_at_full_quiet_backoff_boundaries_not_sixty_seconds() {
        let f = Fixture::new();
        let start = Instant::now();
        two_windows(&f.runtime, start);
        let window_end = f.runtime.pacing_snapshot_at(ID, at(start, 6));
        assert!(window_end.rate_backoff_until.is_none());
        assert_eq!(
            window_end.rate_step, 2,
            "the 429-bearing window was not quiet"
        );
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 10) - StdDuration::from_nanos(1))
                .rate_step,
            2
        );
        let first_quiet = f.runtime.pacing_snapshot_at(ID, at(start, 10));
        assert_eq!(
            first_quiet.rate_step, 1,
            "one complete quiet backoff interval"
        );
        assert_eq!(
            first_quiet.rate_release_interval,
            StdDuration::from_millis(500)
        );
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 14) - StdDuration::from_nanos(1))
                .rate_step,
            1
        );
        let second_quiet = f.runtime.pacing_snapshot_at(ID, at(start, 14));
        assert_eq!(second_quiet.rate_step, 0);
        assert_eq!(
            second_quiet.rate_release_interval,
            StdDuration::from_millis(500)
        );
    }

    #[test]
    fn r1_step_snapshots_do_not_move_release_decay_anchor_or_double_apply_decay() {
        let f = Fixture::new();
        let start = Instant::now();
        two_windows(&f.runtime, start);
        assert_eq!(f.runtime.pacing_snapshot_at(ID, at(start, 14)).rate_step, 0);
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 62) - StdDuration::from_nanos(1))
                .rate_release_interval,
            StdDuration::from_millis(500)
        );
        let first = f.runtime.pacing_snapshot_at(ID, at(start, 62));
        assert_eq!(first.rate_release_interval, StdDuration::from_millis(375));
        assert_eq!(
            f.runtime.pacing_snapshot_at(ID, at(start, 62)),
            first,
            "lazy decay is idempotent"
        );
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 122))
                .rate_release_interval,
            StdDuration::from_micros(281_250)
        );
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 182))
                .rate_release_interval,
            MIN_RELEASE
        );
        let states = f.runtime.pacing.lock().unwrap();
        assert_eq!(
            states[ID].last_429,
            Some(at(start, 2)),
            "a decay is not another 429"
        );
    }

    #[test]
    fn r1_late_inflight_429_extends_window_and_restarts_both_quiet_clocks() {
        let f = Fixture::new();
        let start = Instant::now();
        two_windows(&f.runtime, start);
        // Sent before this window was set: it may extend the gate but must not
        // count as a new step. The new quiet boundaries are 13,17 and 65.
        let late = f.runtime.observe_429_at(ID, start, at(start, 5), None, 1.0);
        assert_eq!(late.rate_step, 2);
        assert_eq!(late.rate_backoff_until, Some(at(start, 9)));
        assert_eq!(f.runtime.pacing_snapshot_at(ID, at(start, 10)).rate_step, 2);
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 13) - StdDuration::from_nanos(1))
                .rate_step,
            2
        );
        assert_eq!(f.runtime.pacing_snapshot_at(ID, at(start, 13)).rate_step, 1);
        assert_eq!(f.runtime.pacing_snapshot_at(ID, at(start, 17)).rate_step, 0);
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 62))
                .rate_release_interval,
            StdDuration::from_millis(500)
        );
        assert_eq!(
            f.runtime
                .pacing_snapshot_at(ID, at(start, 65))
                .rate_release_interval,
            StdDuration::from_millis(375)
        );
    }

    #[test]
    fn r1_quiet_step_zero_removes_spacing_before_release_interval_reaches_floor() {
        let f = Fixture::new();
        let start = Instant::now();
        two_windows(&f.runtime, start);
        let now = at(start, 14);
        let snapshot = f.runtime.pacing_snapshot_at(ID, now);
        assert_eq!(snapshot.rate_step, 0);
        assert_eq!(
            snapshot.rate_release_interval,
            StdDuration::from_millis(500)
        );
        for _ in 0..32 {
            assert!(
                f.runtime.admit_at(ID, now),
                "step zero must not retain a spacing gate"
            );
        }
    }

    fn queue_deadlines(runtime: &AccountRuntime) -> Vec<Instant> {
        runtime.pacing.lock().unwrap()[ID]
            .waiting
            .iter()
            .map(|w| w.deadline)
            .collect()
    }

    fn last_release(runtime: &AccountRuntime) -> Option<Instant> {
        runtime.pacing.lock().unwrap()[ID].last_release
    }

    fn block(runtime: &AccountRuntime) {
        runtime.observe_429(ID, Some(StdDuration::from_secs(30)));
    }

    // Open the backoff only; deliberately leave last_release intact so the
    // real release_loop still enforces normal/forced release spacing.
    fn open_backoff(runtime: &AccountRuntime) {
        let mut states = runtime.pacing.lock().unwrap();
        let state = states.get_mut(ID).unwrap();
        state.backoff_until = None;
        state.wake.notify_one();
    }

    #[tokio::test]
    async fn r1_admit_until_uses_minimum_of_caller_deadline_and_local_cap() {
        let f = Fixture::new();
        block(&f.runtime);
        f.runtime.set_rate_hold_secs(1);
        let before = Instant::now();
        let mut local = Box::pin(f.runtime.admit_until(ID, at(before, 20)));
        assert!(poll!(local.as_mut()).is_pending());
        let after = Instant::now();
        let queued = queue_deadlines(&f.runtime);
        assert_eq!(queued.len(), 1);
        assert!(queued[0] >= at(before, 1) && queued[0] <= at(after, 1));
        drop(local);
        let caller = Instant::now() + StdDuration::from_millis(100);
        let mut shorter = Box::pin(f.runtime.admit_until(ID, caller));
        assert!(poll!(shorter.as_mut()).is_pending());
        assert_eq!(*queue_deadlines(&f.runtime).last().unwrap(), caller);
        drop(shorter);
        tokio::task::yield_now().await;
        assert!(queue_deadlines(&f.runtime).is_empty());
        assert!(!f.runtime.pacing.lock().unwrap()[ID].release_task);
        assert!(last_release(&f.runtime).is_none());
    }

    #[tokio::test]
    async fn r1_retries_reuse_one_absolute_budget_and_expired_retry_is_immediate() {
        let f = Fixture::new();
        block(&f.runtime);
        open_backoff(&f.runtime);
        let deadline = Instant::now() + StdDuration::from_millis(120);
        let first = f.runtime.admit_until(ID, deadline).await;
        assert!(!first.forced());
        block(&f.runtime); // A retry sees a new 429, not a new request budget.
        let mut retry = Box::pin(f.runtime.admit_until(ID, deadline));
        assert!(poll!(retry.as_mut()).is_pending());
        assert_eq!(*queue_deadlines(&f.runtime).last().unwrap(), deadline);
        let forced = tokio::time::timeout(StdDuration::from_millis(600), retry)
            .await
            .expect("retry renewed the total request budget");
        assert!(forced.forced());
        assert!(
            last_release(&f.runtime).unwrap() < deadline,
            "an unsent timeout cannot consume a release slot"
        );
        block(&f.runtime);
        let mut expired = Box::pin(f.runtime.admit_until(ID, deadline));
        let Poll::Ready(final_admission) = poll!(expired.as_mut()) else {
            panic!("already exhausted absolute budget was queued again");
        };
        assert!(final_admission.forced());
        assert!(queue_deadlines(&f.runtime).is_empty());
    }

    #[tokio::test]
    async fn r1_forced_admission_updates_shared_clock_before_next_normal_release() {
        let f = Fixture::new();
        block(&f.runtime);
        let forced = f.runtime.admit_until(ID, Instant::now()).await;
        assert!(forced.forced());
        assert!(
            last_release(&f.runtime).is_none(),
            "unsent expiry is not dispatch"
        );
        let before = Instant::now();
        f.runtime.record_forced_send(ID);
        let stamp = last_release(&f.runtime).expect("actual forced send must update shared clock");
        assert!(stamp >= before && stamp <= Instant::now());
        open_backoff(&f.runtime);
        let interval = f.runtime.pacing_snapshot(ID).rate_release_interval;
        assert!(
            !f.runtime
                .admit_at(ID, stamp + interval - StdDuration::from_nanos(1))
        );
        assert!(f.runtime.admit_at(ID, stamp + interval));
    }

    #[tokio::test]
    async fn unsent_expired_waiter_does_not_spend_the_next_waiters_release_slot() {
        let f = Fixture::new();
        block(&f.runtime);
        let mut expired = Box::pin(
            f.runtime
                .admit_until(ID, Instant::now() + StdDuration::from_millis(20)),
        );
        let mut next = Box::pin(
            f.runtime
                .admit_until(ID, Instant::now() + StdDuration::from_secs(10)),
        );
        assert!(poll!(expired.as_mut()).is_pending());
        assert!(poll!(next.as_mut()).is_pending());
        assert!(expired.await.forced());
        assert!(
            last_release(&f.runtime).is_none(),
            "an unsent timeout consumed a release slot"
        );
        open_backoff(&f.runtime);
        assert!(!next.await.forced());
        assert!(last_release(&f.runtime).is_some());
    }
    #[tokio::test]
    async fn open_gate_after_old_rate_deadline_is_a_normal_release_with_shared_clock() {
        let f = Fixture::new();
        block(&f.runtime);
        open_backoff(&f.runtime);
        let before = Instant::now();
        let forced = f
            .runtime
            .admit_until(ID, before - StdDuration::from_millis(1))
            .await;
        assert!(
            !forced.forced(),
            "an open gate does not spend an expired pacing wait budget"
        );
        let stamp = last_release(&f.runtime).expect("normal release did not update the clock");
        assert!(stamp >= before && stamp <= Instant::now());
        let interval = f.runtime.pacing_snapshot(ID).rate_release_interval;
        assert!(
            !f.runtime
                .admit_at(ID, stamp + interval - StdDuration::from_nanos(1))
        );
        assert!(f.runtime.admit_at(ID, stamp + interval));
    }

    #[tokio::test]
    async fn r1_normal_waiters_stay_fifo_and_cancelled_middle_consumes_no_release() {
        let f = Fixture::new();
        block(&f.runtime);
        let deadline = at(Instant::now(), 5);
        let mut first = Box::pin(f.runtime.admit_until(ID, deadline));
        let mut cancelled = Box::pin(f.runtime.admit_until(ID, deadline));
        let mut last = Box::pin(f.runtime.admit_until(ID, deadline));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(cancelled.as_mut()).is_pending());
        assert!(poll!(last.as_mut()).is_pending());
        assert_eq!(queue_deadlines(&f.runtime).len(), 3);
        drop(cancelled);
        open_backoff(&f.runtime);
        let first_guard = tokio::time::timeout(StdDuration::from_millis(200), first)
            .await
            .unwrap();
        assert!(!first_guard.forced());
        let first_stamp = last_release(&f.runtime).unwrap();
        assert!(
            poll!(last.as_mut()).is_pending(),
            "normal tail overtook release spacing"
        );
        let last_guard = tokio::time::timeout(StdDuration::from_millis(700), last)
            .await
            .unwrap();
        assert!(!last_guard.forced());
        let last_stamp = last_release(&f.runtime).unwrap();
        let gap = last_stamp.duration_since(first_stamp);
        assert!(
            gap >= MIN_RELEASE && gap < MIN_RELEASE * 2,
            "cancelled middle consumed a release slot: {gap:?}"
        );
        assert!(queue_deadlines(&f.runtime).is_empty());
    }

    #[tokio::test]
    async fn r1_earlier_tail_deadline_wakes_sleeping_head_without_normal_fifo_bypass() {
        let f = Fixture::new();
        block(&f.runtime);
        let mut head = Box::pin(f.runtime.admit_until(ID, at(Instant::now(), 5)));
        assert!(poll!(head.as_mut()).is_pending());
        // Let the actual release task sleep on the head's later deadline.
        tokio::task::yield_now().await;
        let deadline = Instant::now() + StdDuration::from_millis(80);
        let mut tail = Box::pin(f.runtime.admit_until(ID, deadline));
        assert!(poll!(tail.as_mut()).is_pending());
        let tail_guard = tokio::time::timeout(StdDuration::from_millis(600), tail)
            .await
            .expect("earlier tail failed to wake the head's release-loop sleep");
        assert!(tail_guard.forced());
        assert!(
            last_release(&f.runtime).is_none(),
            "unsent tail expiry must not consume the head's release slot"
        );
        assert!(
            poll!(head.as_mut()).is_pending(),
            "head bypassed the still-closed gate"
        );
        assert_eq!(queue_deadlines(&f.runtime).len(), 1);
        open_backoff(&f.runtime);
        let head_guard = tokio::time::timeout(StdDuration::from_millis(700), head)
            .await
            .unwrap();
        assert!(!head_guard.forced());
        assert!(last_release(&f.runtime).unwrap() >= deadline);
        assert!(queue_deadlines(&f.runtime).is_empty());
    }

    #[tokio::test]
    async fn r1_cancelled_earlier_tail_neither_forces_nor_updates_release_clock() {
        let f = Fixture::new();
        block(&f.runtime);
        let mut head = Box::pin(f.runtime.admit_until(ID, at(Instant::now(), 5)));
        assert!(poll!(head.as_mut()).is_pending());
        let mut cancelled = Box::pin(
            f.runtime
                .admit_until(ID, Instant::now() + StdDuration::from_millis(30)),
        );
        assert!(poll!(cancelled.as_mut()).is_pending());
        drop(cancelled);
        tokio::time::sleep(StdDuration::from_millis(60)).await;
        assert!(
            last_release(&f.runtime).is_none(),
            "cancelled deadline created a phantom forced send"
        );
        assert!(poll!(head.as_mut()).is_pending());
        open_backoff(&f.runtime);
        let head_guard = tokio::time::timeout(StdDuration::from_millis(200), head)
            .await
            .unwrap();
        assert!(!head_guard.forced());
        assert!(queue_deadlines(&f.runtime).is_empty());
    }

    #[tokio::test]
    async fn r1_unpaced_admit_until_never_queues_or_starts_spacing() {
        let f = Fixture::new();
        let deadline = at(Instant::now(), 5);
        let mut guards = Vec::new();
        for _ in 0..32 {
            let mut future = Box::pin(f.runtime.admit_until(ID, deadline));
            let Poll::Ready(guard) = poll!(future.as_mut()) else {
                panic!("unpaced account was queued or concurrency-limited");
            };
            assert!(!guard.forced());
            guards.push(guard); // Keep all admissions live concurrently.
        }
        assert!(queue_deadlines(&f.runtime).is_empty());
        assert!(last_release(&f.runtime).is_none());
        assert!(!f.runtime.pacing.lock().unwrap()[ID].release_task);
        assert_eq!(guards.len(), 32);
    }
}

fn apply_snapshot_notices(
    obs: &Observability,
    notices: &Mutex<QuotaNotices>,
    id: &str,
    account: &Account,
    snapshot: &Value,
    origin_model: Option<&str>,
) {
    if crate::credits::serving_ended(snapshot) {
        dashboard_credit_observation(obs, id, false, snapshot);
    }
    if let Ok(mut notices) = notices.lock() {
        let recovered = notices.get(id).is_some_and(|entry| {
            let notice = &entry.notice;
            let time = |value: &Value| value.as_str().and_then(|v| v.parse::<DateTime<Utc>>().ok());
            let old_reset = time(&notice["reset_at"]);
            let observed = time(&notice["observed_at"]);
            crate::credits::serving_ended(snapshot) && notice["action"] == "credits"
                || snapshot["windows"].as_array().is_some_and(|windows| {
                    !windows.is_empty()
                        && windows.iter().all(|w| {
                            w["used_pct"].as_f64().is_some_and(|p| p < 99.0)
                                && time(&w["observed_at"])
                                    .zip(observed)
                                    .is_some_and(|(new, old)| new > old && new <= Utc::now())
                        })
                })
                || snapshot["windows"].as_array().is_some_and(|windows| {
                    windows.iter().any(|w| {
                        w["name"] == notice["window"]
                            && w["used_pct"].as_f64().is_some_and(|p| p < 100.0)
                            && time(&w["observed_at"])
                                .zip(observed)
                                .is_some_and(|(new, old)| new > old && new <= Utc::now())
                            && time(&w["reset_at"])
                                .zip(old_reset)
                                .is_some_and(|(new, old)| {
                                    (new - old).abs() > Duration::seconds(300)
                                })
                    })
                })
        });
        if recovered {
            notices.remove(id);
        }
        // A merged old window on a plan/credit-only update is not new quota evidence.
        let fresh_usage = snapshot["windows"].as_array().is_some_and(|windows| {
            windows.iter().any(|w| {
                w["observed_at"].as_str().is_some()
                    && w["observed_at"] == snapshot["observed_at"]
                    && w["observed_at"]
                        .as_str()
                        .and_then(|v| v.parse::<DateTime<Utc>>().ok())
                        .is_some_and(|time| {
                            time <= Utc::now()
                                && Utc::now().signed_duration_since(time).num_seconds() <= 300
                        })
            })
        });
        if !notices.contains_key(id)
            && notices.len() < 4096
            && fresh_usage
            && account.user_state == UserState::Active
            && !account.drain
            && crate::relay::notices::quota_applies(account, origin_model)
        {
            notices.insert(
                id.to_owned(),
                QuotaNoticeEntry {
                    provider: account.provider,
                    notice: Value::Null,
                    state: notice_state(account),
                    model: origin_model.map(str::to_owned),
                },
            );
        }
    }
}

fn publish_quota_notice(
    notices: &Mutex<QuotaNotices>,
    events: &broadcast::Sender<Value>,
    account: &Account,
    notice: Value,
    model: Option<&str>,
) {
    if account.user_state != UserState::Active || account.drain {
        return;
    }
    let Ok(mut notices) = notices.lock() else {
        return;
    };
    if notices.len() >= 4096 && !notices.contains_key(&account.id) {
        return;
    }
    if notices.get(&account.id).is_some_and(|entry| {
        entry.model.as_deref() == model
            && [
                "action",
                "window",
                "reset_at",
                "next_account",
                "earliest_account",
                "model_limited",
            ]
            .iter()
            .all(|key| entry.notice[*key] == notice[*key])
    }) {
        return;
    }
    notices.insert(
        account.id.clone(),
        QuotaNoticeEntry {
            provider: account.provider,
            notice: notice.clone(),
            state: notice_state(account),
            model: model.map(str::to_owned),
        },
    );
    drop(notices);
    let mut data = notice;
    data["kind"] = json!("quota_notice");
    data["account"] = json!(account.id);
    let _ = events.send(json!({"event":"core_warning","data":data}));
}

fn credit_protected(account: &Account, snapshot: &Value) -> bool {
    account.provider == Provider::Codex
        && !account.allow_credits
        && matches!(&account.health, Health::Cooling { reason: HealthReason::Quota, scope, .. }
            if snapshot["signals"]["serving_from_credits"] == true
                || snapshot["signals"]["active_limit"] == "credits"
                || (scope == "account" && crate::credits::entitled(snapshot)))
}

fn dashboard_credit_observation(obs: &Observability, id: &str, serving: bool, snapshot: &Value) {
    if let Ok(account) = id.to_owned().try_into() {
        obs.dashboard()
            .usage(crate::dashboard::history::UsageObservation {
                account,
                observed_at: Utc::now(),
                window: None,
                credits: Some(crate::dashboard::history::CreditsObservation {
                    serving,
                    balance: snapshot["credits"]["balance"]
                        .as_f64()
                        .filter(|n| n.is_finite() && *n >= 0.0),
                }),
            });
    }
}

fn paid_observation_allowed(account: &Account) -> bool {
    account.provider == Provider::Codex
        && account.allow_credits
        && account
            .payment_until
            .is_none_or(|until| until <= Utc::now())
        && matches!(
            account.health,
            Health::Ready
                | Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
        )
}

fn notice_state(account: &Account) -> Value {
    json!([
        account.health,
        account.user_state,
        account.drain,
        account.allow_credits,
        account.quota_cooling,
        account.payment_until
    ])
}

/// Same bounded digest used by Completion; raw affinity keys stay private.
pub(crate) fn quota_session(key: Option<&str>) -> Option<String> {
    key.map(|key| {
        Sha256::digest(key.as_bytes())[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    })
}

// Append as an inline unit module to account_runtime.rs after branch integration.
#[cfg(test)]
mod r5_view_tests {
    use super::*;

    #[tokio::test]
    async fn credits_original_http_and_stream_revision_cannot_attach_to_a_later_reset() {
        for stream in [false, true] {
            let home = qb_testkit::fixture::home_in(
                std::env::current_exe()
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .parent()
                    .unwrap(),
            )
            .unwrap();
            let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            let runtime = AccountRuntime::new(store.clone(), obs.clone(), 0.0);
            let mut account = crate::accounts::health::tests::fixture();
            account.allow_credits = true;
            let id = account.id.clone();
            store
                .save(
                    &account,
                    &crate::accounts::Tokens {
                        access_token: "synthetic-access".into(),
                        refresh_token: "synthetic-refresh".into(),
                        id_token: None,
                    },
                    None,
                )
                .unwrap();
            let mut paid = HeaderMap::new();
            paid.insert("x-codex-active-limit", "credits".parse().unwrap());
            let paid_event = json!({"type":"codex.rate_limits","active_limit":"credits"});
            let mut delayed = std::pin::pin!(async {
                if stream {
                    runtime.observe_codex_event(&id, &paid_event).await;
                } else {
                    let revision = runtime.observe_headers(&id, Provider::Codex, &paid).await;
                    runtime.credit_headers(&id, &paid, &revision).await;
                }
            });
            {
                let _gate = store.transaction().unwrap();
                let waker = futures_util::task::noop_waker();
                let mut context = std::task::Context::from_waker(&waker);
                assert!(std::future::Future::poll(delayed.as_mut(), &mut context).is_pending());
                let mut reset = HeaderMap::new();
                reset.insert("x-codex-primary-used-percent", "0".parse().unwrap());
                reset.insert(
                    "x-codex-primary-reset-at",
                    (Utc::now() + Duration::hours(5))
                        .timestamp()
                        .to_string()
                        .parse()
                        .unwrap(),
                );
                obs.observe_headers(&id, Provider::Codex, &reset);
            }
            delayed.await;
            assert_eq!(runtime.views().await.unwrap()[0]["credits_in_use"], false);
            assert!(obs.quota_snapshot(&id).unwrap()["paid_serving_observed_at"].is_null());
            assert!(
                obs.dashboard()
                    .usage_page(1)
                    .unwrap()
                    .accounts
                    .iter()
                    .all(|a| a.credits_spans.is_empty())
            );
        }
    }

    #[tokio::test]
    async fn hidden_names_follow_the_saved_setting_and_never_change() {
        let home = qb_testkit::fixture::home_in(
            std::env::current_exe()
                .unwrap()
                .canonicalize()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .unwrap();
        let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
        let obs = Arc::new(Observability::new(home.path(), None).unwrap());
        let runtime = AccountRuntime::new(store.clone(), obs, 0.0);
        let account = crate::accounts::health::tests::fixture();
        let tokens = crate::accounts::Tokens {
            access_token: "synthetic-access".into(),
            refresh_token: "synthetic-refresh".into(),
            id_token: None,
        };
        store.save(&account, &tokens, None).unwrap();
        let config = home.path().join("config.toml");
        let base = std::fs::read_to_string(&config).unwrap();
        let save = |tray: &str| std::fs::write(&config, format!("{base}[tray]\n{tray}")).unwrap();
        let shown = async || {
            let view = runtime.views().await.unwrap().remove(0);
            view.get("private_name").cloned()
        };
        assert_eq!(shown().await, None);
        save("private_names = true\n");
        let first = shown().await.unwrap();
        assert!(first.as_str().unwrap().contains("***"), "{first}");
        // Settings that cannot be read keep names hidden.
        save("private_names = \n");
        assert_eq!(shown().await.as_ref(), Some(&first));
        save("private_names = false\n");
        assert_eq!(shown().await, None);
        save("private_names = true\n");
        assert_eq!(shown().await, Some(first));
    }

    #[tokio::test]
    async fn credits_delayed_success_cannot_reopen_a_newer_off_or_empty_span() {
        for off in [false, true] {
            let home = qb_testkit::fixture::home_in(
                std::env::current_exe()
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .parent()
                    .unwrap(),
            )
            .unwrap();
            let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            let runtime = AccountRuntime::new(store.clone(), obs.clone(), 0.0);
            let mut account = crate::accounts::health::tests::fixture();
            account.allow_credits = true;
            let id = account.id.clone();
            store
                .save(
                    &account,
                    &crate::accounts::Tokens {
                        access_token: "synthetic-access".into(),
                        refresh_token: "synthetic-refresh".into(),
                        id_token: None,
                    },
                    None,
                )
                .unwrap();
            let mut paid = HeaderMap::new();
            paid.insert("x-codex-active-limit", "credits".parse().unwrap());
            paid.insert("x-codex-credits-has-credits", "true".parse().unwrap());
            obs.observe_headers(&id, Provider::Codex, &paid);
            runtime
                .credit_headers(
                    &id,
                    &paid,
                    &QuotaObservation {
                        observed_at: obs.quota_snapshot(&id).unwrap()["observed_at"].clone(),
                        ..Default::default()
                    },
                )
                .await;
            assert_eq!(runtime.views().await.unwrap()[0]["credits_in_use"], true);
            let revision = QuotaObservation {
                observed_at: obs.quota_snapshot(&id).unwrap()["observed_at"].clone(),
                ..Default::default()
            };
            let mut pending = std::pin::pin!(runtime.credit_headers(&id, &paid, &revision));
            {
                let _gate = store.transaction().unwrap();
                let waker = futures_util::task::noop_waker();
                let mut context = std::task::Context::from_waker(&waker);
                assert!(std::future::Future::poll(pending.as_mut(), &mut context).is_pending());
                if off {
                    store
                        .update_metadata_unlocked(&id, |a| a.allow_credits = false)
                        .unwrap();
                } else {
                    let mut empty = HeaderMap::new();
                    empty.insert("x-codex-credits-balance", "-1".parse().unwrap());
                    obs.observe_headers(&id, Provider::Codex, &empty);
                }
                dashboard_credit_observation(&obs, &id, false, &obs.quota_snapshot(&id).unwrap());
            }
            if !off {
                runtime
                    .apply_quota_snapshot(&id, obs.quota_snapshot(&id).unwrap(), None)
                    .await
                    .unwrap();
            }
            pending.await;
            assert_eq!(runtime.views().await.unwrap()[0]["credits_in_use"], false);
            let history = obs.dashboard().usage_page(1).unwrap();
            assert!(
                history
                    .accounts
                    .iter()
                    .flat_map(|a| &a.credits_spans)
                    .all(|s| s.1.is_some())
            );
            if !off {
                let old_stop = obs.quota_snapshot(&id).unwrap();
                obs.observe_headers(&id, Provider::Codex, &paid);
                runtime
                    .credit_headers(
                        &id,
                        &paid,
                        &QuotaObservation {
                            observed_at: obs.quota_snapshot(&id).unwrap()["observed_at"].clone(),
                            ..Default::default()
                        },
                    )
                    .await;
                assert_eq!(runtime.views().await.unwrap()[0]["credits_in_use"], true);
                runtime
                    .apply_quota_snapshot(&id, old_stop, None)
                    .await
                    .unwrap();
                assert_eq!(runtime.views().await.unwrap()[0]["credits_in_use"], true);
                assert!(
                    obs.dashboard()
                        .usage_page(1)
                        .unwrap()
                        .accounts
                        .iter()
                        .flat_map(|a| &a.credits_spans)
                        .any(|s| s.1.is_none())
                );
            }
        }
    }

    #[tokio::test]
    async fn r5_view_preserves_pool_membership_limiting_window_and_observation_time() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r5-view-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
        let obs = Arc::new(Observability::new(home.path(), None).unwrap());
        let runtime = AccountRuntime::new(store.clone(), obs.clone(), 1.0);
        let now = Utc::now();
        let reset = now + Duration::hours(2);
        let mut expected = std::collections::BTreeMap::new();
        let mut quota_id = String::new();
        for case in [
            "ready", "drained", "paused", "disabled", "quota", "auth", "relogin",
        ] {
            let mut a = crate::accounts::health::tests::fixture();
            a.identity = crate::accounts::Identity::Codex {
                user_id: Some(format!("synthetic-r5-{case}")),
                account_id: format!("synthetic-r5-workspace-{case}"),
                email: format!("r5-{case}@example.invalid"),
            };
            a.id = a.identity.id();
            a.token_meta.expires_at = Some(now + Duration::days(1));
            a.drain = case == "drained";
            if case == "paused" {
                a.user_state = UserState::Paused;
            }
            if case == "disabled" {
                a.user_state = UserState::Disabled;
            }
            if case == "auth" {
                a.auth_probe_pending = true;
            }
            if case == "relogin" {
                a.health = Health::NeedsRelogin {
                    reason: "synthetic".into(),
                    since: now,
                };
            }
            if case == "quota" {
                a.health = Health::Cooling {
                    reason: HealthReason::Quota,
                    until: reset,
                    scope: "account".into(),
                };
                a.quota_cooling = Some(crate::accounts::QuotaCooling {
                    window: "7d".into(),
                    reset_at: reset,
                    started_at: now,
                });
                quota_id = a.id.clone();
            }
            let a = store
                .save(
                    &a,
                    &crate::accounts::Tokens {
                        access_token: format!("synthetic-r5-access-{case}"),
                        refresh_token: format!("synthetic-r5-refresh-{case}"),
                        id_token: None,
                    },
                    None,
                )
                .unwrap();
            expected.insert(a.id.clone(), matches!(case, "ready" | "drained"));
            obs.observe_poll(&a.id, json!({"observed_at":now,"source":"poll","windows":[{"name":"7d","used_pct":if case=="quota" {100.0}else{25.0},"reset_at":reset,"observed_at":now}]}), true).unwrap();
        }
        let views = runtime.views().await.unwrap();
        assert_eq!(views.len(), expected.len());
        for view in &views {
            assert_eq!(
                view["pool_eligible"],
                expected[view["id"].as_str().unwrap()]
            );
            assert_eq!(view["observed_at"], json!(now));
            assert!(view.get("access_token").is_none());
            assert!(view.get("refresh_token").is_none());
        }
        let pools = pool_counts(&views);
        assert_eq!(
            pools["codex"]["eligible"].as_u64(),
            Some(views.iter().filter(|a| a["pool_eligible"] == true).count() as u64)
        );
        let quota = views.iter().find(|a| a["id"] == quota_id).unwrap();
        assert_eq!(quota["quota_cooling"]["window"], "7d");
        assert_eq!(quota["quota_cooling"]["reset_at"], json!(reset));
    }
}
