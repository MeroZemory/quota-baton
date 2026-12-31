//! Account health transitions. Callers classify upstream signals before applying them.
use super::{Account, Health, HealthReason, Provider, QuotaCooling, UserState};
use chrono::{DateTime, Duration, Utc};

// Leave headroom after a request-level rejection near the limit.
const EARLY_RESET_MAX_USED_PCT: f64 = 95.0;

/// Unknown models/windows keep the existing conservative interpretation.
fn claude_window_applies_to_model(window: Option<&str>, model: Option<&str>) -> bool {
    let Some(model) = model else {
        return true;
    };
    let known_family = |name: &str| matches!(name, "fable" | "opus" | "sonnet" | "haiku");
    let family = if known_family(model) {
        model
    } else {
        let Some(canonical) = model.strip_prefix("claude-") else {
            return true;
        };
        let mut parts = canonical.split('-');
        let first = parts.next().unwrap_or_default();
        if known_family(first) {
            first
        } else if !first.is_empty() && first.as_bytes().iter().all(u8::is_ascii_digit) {
            // Older canonical IDs put the generation before the family name.
            let Some(family) = parts
                .find(|part| part.is_empty() || !part.as_bytes().iter().all(u8::is_ascii_digit))
            else {
                return true;
            };
            if known_family(family) {
                family
            } else {
                return true;
            }
        } else {
            return true;
        }
    };
    !matches!(
        (window, family),
        (Some("7d_oi" | "seven_day_opus"), "sonnet" | "haiku")
            | (
                Some("7d_sonnet" | "seven_day_sonnet"),
                "fable" | "opus" | "haiku"
            )
    )
}

#[cfg(test)]
mod claude_model_window_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_model_window_generic_weekly_claim_does_not_widen_request_hold() {
        let now = Utc::now();
        let until = now + Duration::hours(18);
        let mut account = super::tests::fixture();
        account.provider = Provider::Claude;
        account.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Quota,
                until,
                scope: "model:claude-fable-5-2".into(),
            },
            now - Duration::hours(1),
        );
        let before = account.health.clone();
        // The usage poll supplies an allowed account window, retains the older
        // rejected model window, and inherits the request's generic claim.
        let snapshot = json!({"windows":[
            {"name":"7d","used_pct":65.0,"reset_at":until,"observed_at":now,"status":"allowed"},
            {"name":"7d_oi","used_pct":100.0,"reset_at":until,"observed_at":now-Duration::hours(2),"status":"rejected"}
        ],"signals":{"unified_status":"rejected","representative_claim":"seven_day",
            "overage_status":"rejected","retry_after_seconds":71378.0}});
        for model in [None, Some("claude-haiku-4-5"), Some("claude-fable-5-2")] {
            account.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot: snapshot.clone(),
                    model: model.map(str::to_owned),
                    projected_allowance: 0.0,
                },
                now,
            );
            assert_eq!(account.health, before, "{model:?}");
            assert!(account.eligible_at(Some("claude-haiku-4-5"), now));
            assert!(!account.eligible_at(Some("claude-fable-5-2"), now));
        }
        // Repair only the diagnosed poll-created account hold, using its newer
        // causing-window observation; preserve a real model request hold above.
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until,
            scope: "account".into(),
        };
        account.quota_cooling = Some(QuotaCooling {
            window: "7d".into(),
            reset_at: until,
            started_at: now - Duration::minutes(1),
        });
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot: snapshot.clone(),
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
        assert_eq!(account.health, Health::Ready);
        // The same model-context reconstruction used by C7 must still exclude
        // Fable/Opus after the erroneous native account hold has recovered.
        for (model, eligible) in [
            ("claude-haiku-4-5", true),
            ("claude-sonnet-5-5", true),
            ("claude-fable-5-2", false),
            ("claude-opus-5-5", false),
        ] {
            let mut effective = account.clone();
            let mut projection = snapshot.clone();
            projection["signals"] = serde_json::Value::Null;
            effective.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot: projection,
                    model: Some(model.into()),
                    projected_allowance: 0.0,
                },
                now,
            );
            assert_eq!(effective.eligible_at(Some(model), now), eligible, "{model}");
        }
    }

    #[test]
    fn claude_model_window_generic_claim_recovery_requires_unambiguous_account_facts() {
        let now = Utc::now();
        let until = now + Duration::hours(18);
        for case in [
            "account_rejected",
            "account_full",
            "unknown_window",
            "unknown_claim",
            "missing_usage",
            "missing_status",
            "active_limit",
            "limit_reached",
            "paid_serving",
            "insufficient_margin",
            "not_newer",
            "codex",
            "native_account",
            "auth",
            "payment",
        ] {
            let mut account = super::tests::fixture();
            account.provider = Provider::Claude;
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until,
                scope: "account".into(),
            };
            account.quota_cooling = Some(QuotaCooling {
                window: "7d".into(),
                reset_at: until,
                started_at: now - Duration::minutes(1),
            });
            let mut snapshot = json!({"windows":[
                {"name":"7d","used_pct":65,"reset_at":until,"observed_at":now,"status":"allowed"},
                {"name":"7d_oi","used_pct":100,"reset_at":until,"observed_at":now-Duration::hours(2),"status":"rejected"}
            ],"signals":{"unified_status":"rejected","representative_claim":"seven_day"}});
            match case {
                "account_rejected" => snapshot["windows"][0]["status"] = json!("rejected"),
                "account_full" => snapshot["windows"][0]["used_pct"] = json!(100),
                "unknown_window" => snapshot["windows"][1]["name"] = json!("opaque_bucket"),
                "unknown_claim" => {
                    snapshot["signals"]["representative_claim"] = json!("seven_day_unknown")
                }
                "missing_usage" => snapshot["windows"][0]["used_pct"] = json!(null),
                "missing_status" => snapshot["windows"][0]["status"] = json!(null),
                "active_limit" => snapshot["signals"]["active_limit"] = json!("7d"),
                "limit_reached" => snapshot["signals"]["limit_reached"] = json!(true),
                "paid_serving" => snapshot["signals"]["serving_from_credits"] = json!(true),
                "insufficient_margin" => snapshot["windows"][0]["used_pct"] = json!(95.1),
                "not_newer" => {
                    snapshot["windows"][0]["observed_at"] = json!(now - Duration::minutes(1))
                }
                "codex" => account.provider = Provider::Codex,
                "native_account" => account.quota_cooling = None,
                "auth" | "payment" => {
                    account.health = Health::Cooling {
                        reason: if case == "auth" {
                            HealthReason::Auth
                        } else {
                            HealthReason::Payment
                        },
                        until,
                        scope: "account".into(),
                    }
                }
                _ => unreachable!(),
            }
            let before = account.health.clone();
            account.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot,
                    model: None,
                    projected_allowance: 0.0,
                },
                now,
            );
            assert_eq!(account.health, before, "{case}");
        }
    }

    #[test]
    fn claude_model_window_other_family_observation_does_not_replace_native_hold() {
        let now = Utc::now();
        let until = now + Duration::days(1);
        let mut account = super::tests::fixture();
        account.provider = Provider::Claude;
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until,
            scope: "model:claude-fable-5-2".into(),
        };
        account.quota_cooling = Some(QuotaCooling {
            window: "7d_oi".into(),
            reset_at: until,
            started_at: now - Duration::minutes(1),
        });
        let before = account.health.clone();
        account.apply_health_signal(HealthSignal::UsageSnapshot {
            snapshot:json!({"windows":[
                {"name":"7d","used_pct":51,"reset_at":until,"observed_at":now,"status":"allowed"},
                {"name":"7d_oi","used_pct":100,"reset_at":until+Duration::days(1),"observed_at":now,"status":"rejected"}
            ],"signals":{"unified_status":"rejected"}}),
            model:Some("claude-sonnet-5-5".into()), projected_allowance:0.0
        }, now);
        assert_eq!(account.health, before);
        assert!(account.eligible_at(Some("claude-sonnet-5-5"), now));
        assert!(!account.eligible_at(Some("claude-fable-5-2"), now));
    }

    #[test]
    fn claude_model_window_snapshot_preserves_global_attribution_and_request_holds() {
        for (provider, window, model, account_used, held) in [
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-sonnet-5-5"),
                51.0,
                false,
            ),
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-fable-5-2"),
                51.0,
                true,
            ),
            (
                Provider::Claude,
                "7d_sonnet",
                Some("claude-fable-5-2"),
                51.0,
                false,
            ),
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-haiku-4-5"),
                51.0,
                false,
            ),
            (Provider::Claude, "7d_oi", Some("sonnet"), 51.0, false),
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-3-5-sonnet-20241022"),
                51.0,
                false,
            ),
            (Provider::Claude, "7d_oi", Some("opus"), 51.0, true),
            (Provider::Claude, "7d_sonnet", Some("haiku"), 51.0, false),
            (
                Provider::Claude,
                "opaque_bucket",
                Some("claude-sonnet-5-5"),
                51.0,
                true,
            ),
            (
                Provider::Claude,
                "7d_oi",
                Some("synthetic-model"),
                51.0,
                true,
            ),
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-3-unknown-sonnet"),
                51.0,
                true,
            ),
            (Provider::Claude, "7d_oi", None, 51.0, false),
            (
                Provider::Claude,
                "7d_oi",
                Some("claude-sonnet-5-5"),
                100.0,
                true,
            ),
            (
                Provider::Codex,
                "7d_oi",
                Some("claude-sonnet-5-5"),
                51.0,
                true,
            ),
        ] {
            let now = Utc::now();
            let until = now + Duration::days(1);
            let snapshot = json!({"windows":[
                {"name":"7d","used_pct":account_used,"reset_at":until,"observed_at":now,"status":"allowed"},
                {"name":window,"used_pct":100.0,"reset_at":until,"observed_at":now,"status":"rejected"}
            ],"signals":{"unified_status":"rejected"}});
            let mut account = super::tests::fixture();
            account.provider = provider;
            account.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot: snapshot.clone(),
                    model: model.map(str::to_owned),
                    projected_allowance: 0.0,
                },
                now,
            );
            assert_eq!(
                matches!(account.health, Health::Cooling { .. }),
                held,
                "{provider:?} {window} {model:?}"
            );
            if let Some(model) = model {
                account.apply_health_signal(
                    HealthSignal::Cooling {
                        reason: HealthReason::Quota,
                        until: until + Duration::hours(1),
                        scope: format!("model:{model}"),
                    },
                    now,
                );
                let actual_rejection = account.health.clone();
                account.apply_health_signal(
                    HealthSignal::UsageSnapshot {
                        snapshot,
                        model: Some(model.into()),
                        projected_allowance: 0.0,
                    },
                    now,
                );
                assert_eq!(
                    account.health, actual_rejection,
                    "actual request rejection remains authoritative"
                );
            }
        }
    }
}

// R33: Claude reports `allowed_warning` ("allowed, approaching the limit") on
// account windows. It serves requests, so it must not widen a model rejection.
#[cfg(test)]
mod r33_allowed_warning_tests {
    use super::*;
    use serde_json::{Value, json};

    const FABLE: &str = "claude-fable-5-2";
    const HAIKU: &str = "claude-haiku-4-5";

    fn claude() -> Account {
        let mut account = super::tests::fixture();
        account.provider = Provider::Claude;
        account
    }

    /// Request-header snapshot of the 2026-11-20 rejection: account windows
    /// `five`/`seven` as given, `7d_oi` rejected at 100 %.
    fn headers(
        five: (&str, f64),
        seven: (&str, f64),
        now: DateTime<Utc>,
    ) -> (Value, DateTime<Utc>) {
        let short = now + Duration::minutes(96);
        let weekly = now + Duration::days(2);
        let snapshot = json!({"source":"headers","observed_at":now,"windows":[
            {"name":"5h","used_pct":five.1,"reset_at":short,"observed_at":now,"status":five.0},
            {"name":"7d","used_pct":seven.1,"reset_at":weekly,"observed_at":now,"status":seven.0},
            {"name":"7d_oi","used_pct":100.0,"reset_at":weekly,"observed_at":now,"status":"rejected"}
        ],"signals":{"unified_status":"rejected","unified_reset_at":weekly,
            "representative_claim":"five_hour","retry_after_seconds":172800.0}});
        (snapshot, weekly)
    }

    fn apply(snapshot: &Value, now: DateTime<Utc>) -> Account {
        let mut account = claude();
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot: snapshot.clone(),
                model: Some(FABLE.into()),
                projected_allowance: 0.0,
            },
            now,
        );
        account
    }

    #[test]
    fn allowed_warning_and_allowed_account_windows_keep_the_rejection_model_scoped() {
        let now = Utc::now();
        for (five, seven) in [
            (("allowed_warning", 52.0), ("allowed_warning", 44.0)),
            (("allowed_warning", 52.0), ("allowed", 44.0)),
            (("allowed", 52.0), ("allowed_warning", 44.0)),
            (("allowed", 52.0), ("allowed", 44.0)),
        ] {
            let (snapshot, weekly) = headers(five, seven, now);
            let account = apply(&snapshot, now);
            assert_eq!(
                account.health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    until: weekly,
                    scope: format!("model:{FABLE}"),
                },
                "{five:?} {seven:?}"
            );
            let cause = account
                .quota_cooling
                .as_ref()
                .expect("the hold has a cause");
            assert_eq!((cause.window.as_str(), cause.reset_at), ("7d_oi", weekly));
            assert!(account.eligible_at(Some(HAIKU), now + Duration::seconds(1)));
            assert!(!account.eligible_at(Some(FABLE), now + Duration::seconds(1)));
        }
    }

    #[test]
    fn other_account_window_states_still_widen_the_rejection_to_the_account() {
        let now = Utc::now();
        for (name, five, seven) in [
            (
                "rejected_5h",
                ("rejected", 100.0),
                ("allowed_warning", 44.0),
            ),
            (
                "rejected_7d",
                ("allowed_warning", 52.0),
                ("rejected", 100.0),
            ),
            (
                "full_5h_warning",
                ("allowed_warning", 100.0),
                ("allowed_warning", 44.0),
            ),
            (
                "unknown_status",
                ("allowed_warn", 52.0),
                ("allowed_warning", 44.0),
            ),
            ("null_status", ("", 52.0), ("allowed_warning", 44.0)),
        ] {
            let (mut snapshot, _) = headers(five, seven, now);
            if name == "null_status" {
                snapshot["windows"][0]["status"] = Value::Null;
            }
            let account = apply(&snapshot, now);
            assert!(
                matches!(&account.health, Health::Cooling { scope, .. } if scope == "account"),
                "{name}: {:?}",
                account.health
            );
            assert!(
                !account.eligible_at(Some(HAIKU), now + Duration::seconds(1)),
                "{name}"
            );
        }
    }

    /// Observed windows as the response-header snapshot carries them.
    fn observed(rows: &[(&str, &str, DateTime<Utc>)]) -> Value {
        let windows: Vec<Value> = rows
            .iter()
            .map(|(name, status, reset)| {
                json!({"name":name,"status":status,"reset_at":reset,"used_pct":100.0})
            })
            .collect();
        json!({"source":"headers","windows":windows})
    }

    #[test]
    fn attribute_quota_cause_only_fills_a_missing_cause_for_a_claude_quota_hold() {
        let now = Utc::now();
        let reset = now + Duration::days(2);
        let snapshot = observed(&[
            ("5h", "allowed_warning", now + Duration::minutes(96)),
            ("7d", "allowed_warning", reset),
            ("7d_oi", "rejected", reset),
        ]);
        let hold = |account: &mut Account, until| {
            account.apply_health_signal(
                HealthSignal::Cooling {
                    reason: HealthReason::Quota,
                    until,
                    scope: format!("model:{FABLE}"),
                },
                now,
            );
        };
        // The hold deadline is the window reset, within 300 s either way.
        for skew in [0, 299, -299, 300] {
            let mut account = claude();
            hold(&mut account, reset + Duration::seconds(skew));
            assert_eq!(
                account.quota_cooling, None,
                "a bare request hold has no cause"
            );
            assert!(account.attribute_quota_cause(&snapshot, now), "{skew}");
            assert_eq!(
                account.quota_cooling,
                Some(QuotaCooling {
                    window: "7d_oi".into(),
                    reset_at: reset,
                    started_at: now
                }),
                "only the rejected window is the cause, never the allowed 7d at the same reset"
            );
            assert_eq!(
                account.health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    until: reset + Duration::seconds(skew),
                    scope: format!("model:{FABLE}"),
                },
                "attribution never changes health"
            );
        }
        // The nearest rejected window wins.
        let mut account = claude();
        hold(&mut account, reset);
        let two = observed(&[
            ("5h", "rejected", reset - Duration::seconds(200)),
            ("7d_oi", "rejected", reset - Duration::seconds(10)),
        ]);
        assert!(account.attribute_quota_cause(&two, now));
        assert_eq!(
            account.quota_cooling.as_ref().map(|c| c.window.as_str()),
            Some("7d_oi")
        );
        // No rejected window at the deadline, a reset already past, or no windows.
        for (name, snapshot) in [
            (
                "deadline is another window's",
                observed(&[("7d_oi", "rejected", reset + Duration::seconds(301))]),
            ),
            (
                "allowed windows are not causes",
                observed(&[("7d", "allowed", reset), ("5h", "allowed_warning", reset)]),
            ),
            (
                "past reset",
                observed(&[("7d_oi", "rejected", now - Duration::seconds(1))]),
            ),
            ("no windows", json!({"source":"headers"})),
        ] {
            let mut account = claude();
            hold(&mut account, reset);
            assert!(!account.attribute_quota_cause(&snapshot, now), "{name}");
            assert_eq!(account.quota_cooling, None, "{name}");
        }
        // Not Claude, not a quota hold, or a cause already recorded.
        let mut account = super::tests::fixture();
        hold(&mut account, reset);
        assert!(!account.attribute_quota_cause(&snapshot, now));
        assert_eq!(account.quota_cooling, None);
        let mut account = claude();
        assert!(!account.attribute_quota_cause(&snapshot, now));
        account.health = Health::Cooling {
            reason: HealthReason::Rate,
            until: reset,
            scope: "account".into(),
        };
        assert!(!account.attribute_quota_cause(&snapshot, now));
        assert_eq!(account.quota_cooling, None);
        let mut account = claude();
        hold(&mut account, reset);
        let earlier = QuotaCooling {
            window: "5h".into(),
            reset_at: reset,
            started_at: now - Duration::minutes(3),
        };
        account.quota_cooling = Some(earlier.clone());
        assert!(!account.attribute_quota_cause(&snapshot, now));
        assert_eq!(account.quota_cooling, Some(earlier));
    }
}

/// The cause record for a snapshot window. This is the only production
/// constructor of a hold's cause: it copies the window's own name and never
/// invents one.
fn quota_cooling_for(
    w: &serde_json::Value,
    reset_at: DateTime<Utc>,
    started_at: DateTime<Utc>,
) -> Option<QuotaCooling> {
    w["name"].as_str().map(|name| QuotaCooling {
        window: name.into(),
        reset_at,
        started_at,
    })
}

/// A health-owner judgement about this account at this exact selection instant.
/// Missing credentials, retry exclusion and WS capacity are not health facts.
pub(crate) struct UnusableEvidence {
    account: String,
    model: Option<String>,
    at: DateTime<Utc>,
}

impl UnusableEvidence {
    /// `accepted` is the binding owner's existing-session drain exemption.
    /// Evaluate the normalized account, including model-scoped cooling, rather
    /// than a filtered candidate list or a proposed move reason.
    pub(crate) fn observe(
        account: &Account,
        model: Option<&str>,
        accepted: bool,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        (!account.eligible_at(model, now) || (account.drain && !accepted)).then(|| Self {
            account: account.id.clone(),
            model: model.map(str::to_owned),
            at: now,
        })
    }

    pub(crate) fn applies_to_context(
        &self,
        account: &str,
        model: Option<&str>,
        now: DateTime<Utc>,
    ) -> bool {
        self.applies_to(account, now) && self.model.as_deref() == model
    }

    pub(crate) fn applies_to(&self, account: &str, now: DateTime<Utc>) -> bool {
        self.account == account && self.at == now
    }
}

/// C7.5 move evidence (D41): the source is otherwise usable, but its reserve
/// blocks dispatch, either below the reserve or without fresh evidence. Like
/// `UnusableEvidence` it is valid only for the account and instant it observed.
#[derive(Clone, Debug)]
pub(crate) struct ReserveBlockedEvidence {
    account: String,
    model: Option<String>,
    at: DateTime<Utc>,
    block: ReserveBlock,
}

impl ReserveBlockedEvidence {
    pub(crate) fn observe(
        account: &Account,
        snapshot: Option<&serde_json::Value>,
        model: Option<&str>,
        accepted: bool,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        if UnusableEvidence::observe(account, model, accepted, now).is_some() {
            return None;
        }
        let block = account.reserve_block(snapshot, now)?;
        Some(Self {
            account: account.id.clone(),
            model: model.map(str::to_owned),
            at: now,
            block,
        })
    }

    pub(crate) fn applies_to_context(
        &self,
        account: &str,
        model: Option<&str>,
        now: DateTime<Utc>,
    ) -> bool {
        self.account == account && self.at == now && self.model.as_deref() == model
    }

    pub(crate) fn block(&self) -> &ReserveBlock {
        &self.block
    }
}

/// Why C7.5 blocks one protected window (D41).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReserveCause {
    /// A fresh reading of the current window is at or below the reserve.
    Crossed,
    /// The window was observed, but not within the freshness bound.
    Stale,
    /// No usable reading of the window exists.
    Missing,
    /// The reset time has passed, yet a reading taken after it still shows the
    /// reserve crossed (reporting lag): blocked until the next observation.
    Expired,
    /// The whole window is reserved (100 %): never dispatched through QB, so
    /// routing treats the account as unusable, not as a limit that resets.
    Full,
}

impl ReserveCause {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Crossed => "crossed",
            Self::Stale => "stale",
            Self::Missing => "missing",
            Self::Expired => "expired",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReserveBlock {
    pub(crate) weekly: bool,
    pub(crate) cause: ReserveCause,
    /// Reported remaining percentage, when a reading exists.
    pub(crate) remaining: Option<f64>,
    pub(crate) reserve: u8,
    pub(crate) reset_at: Option<DateTime<Utc>>,
    /// The account has a quota snapshot at all.
    pub(crate) observed: bool,
}

impl ReserveBlock {
    pub(crate) fn window(&self) -> &'static str {
        if self.weekly { "7d" } else { "5h" }
    }

    /// Move-evidence identity (D41/A'): account-independent part of
    /// (account, window, reset_at, crossed|evidence-missing). The remaining
    /// percentage is excluded so one incident is shared by every leaving group.
    pub(crate) fn identity(&self) -> (bool, Option<DateTime<Utc>>, bool) {
        (self.weekly, self.reset_at, self.crossed())
    }

    /// A crossing is changed source evidence that can override the ping-pong
    /// guard once; stale or missing evidence is an absence, never fresh.
    pub(crate) fn crossed(&self) -> bool {
        matches!(
            self.cause,
            ReserveCause::Crossed | ReserveCause::Expired | ReserveCause::Full
        )
    }

    /// D41/A': whether this block alone may move a bound group. `strict`
    /// groups never move, a block within `hold_secs` of its window reset is a
    /// hold, and stale or missing evidence moves only after this request has
    /// refreshed usage and the evidence is still insufficient (`refreshed`);
    /// missing evidence also needs a quota reading to exist at all.
    /// D44: a crossing near its reset holds only when the request can wait
    /// for it (`hold_possible`); otherwise it moves like a far crossing.
    /// The post-reset reporting lag (`Expired`) still never moves near reset.
    pub(crate) fn movable(
        &self,
        strict: bool,
        hold_possible: bool,
        hold_secs: u64,
        refreshed: bool,
        now: DateTime<Utc>,
    ) -> bool {
        if strict {
            return false;
        }
        let beyond_hold = || {
            self.reset_at
                .is_none_or(|reset| (reset - now).num_seconds().unsigned_abs() > hold_secs)
        };
        match self.cause {
            ReserveCause::Crossed => !hold_possible || beyond_hold(),
            ReserveCause::Expired => beyond_hold(),
            ReserveCause::Full => true,
            ReserveCause::Stale => refreshed,
            ReserveCause::Missing => refreshed && self.observed,
        }
    }

    /// Departure evidence for the move guard: the source's semantic evidence
    /// plus this block's identity, so one incident is shared (D41/A').
    pub(crate) fn departure_evidence(&self, base: u64) -> u64 {
        use sha2::{Digest, Sha256};
        if base == 0 {
            return 0;
        }
        let value =
            serde_json::to_vec(&(base, self.identity())).expect("reserve identity serializes");
        u64::from_be_bytes(Sha256::digest(value)[..8].try_into().unwrap()).max(1)
    }

    /// How far the window went past the reserve, in percentage points.
    pub(crate) fn overshoot(&self) -> Option<f64> {
        self.remaining
            .map(|remaining| (f64::from(self.reserve) - remaining).max(0.0))
    }

    pub(crate) fn detail(&self) -> String {
        let name = self.window();
        match (self.cause, self.remaining) {
            (ReserveCause::Full, _) => format!("{name} reserve 100% (never dispatched)"),
            (ReserveCause::Crossed | ReserveCause::Expired, Some(remaining)) => format!(
                "{name} remaining {remaining:.0}% <= reserve {}%",
                self.reserve
            ),
            (cause, _) => format!("{name} {} evidence", cause.as_str()),
        }
    }
}

struct ReserveSlot {
    block: Option<ReserveBlock>,
    refresh: bool,
}

/// One protected window under C7.5 and D41/E'. `max_age` bounds a reading
/// of the current window; a reading taken before a reset that has passed is
/// a finished window and counts as reset at any age.
fn reserve_slot(
    provider: super::Provider,
    snapshot: Option<&serde_json::Value>,
    weekly: bool,
    floor: u8,
    now: DateTime<Utc>,
    max_age: i64,
) -> ReserveSlot {
    let date = |value: &serde_json::Value| {
        value
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc))
    };
    let fresh = |observed: Option<DateTime<Utc>>| {
        observed
            .is_some_and(|observed| observed <= now && now - observed <= Duration::seconds(max_age))
    };
    let blocked = |cause, remaining, reset_at| ReserveSlot {
        block: Some(ReserveBlock {
            weekly,
            cause,
            remaining,
            reserve: floor,
            reset_at,
            observed: snapshot.is_some(),
        }),
        refresh: true,
    };
    if floor >= 100 {
        return ReserveSlot {
            refresh: false,
            ..blocked(ReserveCause::Full, None, None)
        };
    }
    let Some(windows) = snapshot.and_then(|s| s["windows"].as_array()) else {
        return blocked(ReserveCause::Missing, None, None);
    };
    let mut found = false;
    let mut refresh = false;
    for window in windows
        .iter()
        .filter(|w| crate::bindings::account_window(provider, w) == Some(weekly))
    {
        found = true;
        let used = window["used_pct"]
            .as_f64()
            .filter(|used| used.is_finite() && (0.0..=100.0).contains(used));
        let observed = date(&window["observed_at"]).filter(|observed| *observed <= now);
        let reset = date(&window["reset_at"]);
        let remaining = used.map(|used| 100.0 - used);
        let (Some(used), Some(observed)) = (used, observed) else {
            return blocked(ReserveCause::Missing, remaining, reset);
        };
        match reset {
            // The reading belongs to a window that has since reset.
            Some(reset) if reset <= now && observed < reset => {
                refresh = true;
                continue;
            }
            // An unstarted window reports no reset.
            None if used == 0.0 => {}
            None => return blocked(ReserveCause::Missing, remaining, None),
            Some(_) => {}
        }
        if !fresh(Some(observed)) {
            return blocked(ReserveCause::Stale, remaining, reset);
        }
        if 100.0 - used <= f64::from(floor) {
            let cause = if reset.is_some_and(|reset| reset <= now) {
                ReserveCause::Expired
            } else {
                ReserveCause::Crossed
            };
            return blocked(cause, remaining, reset);
        }
    }
    if !found {
        // A fresh observation without this window shows it unstarted.
        let observed = snapshot.and_then(|s| date(&s["observed_at"]));
        if !fresh(observed) {
            return blocked(ReserveCause::Missing, None, None);
        }
    }
    ReserveSlot {
        block: None,
        refresh,
    }
}

#[derive(Clone, Debug)]
pub enum HealthSignal {
    TerminalRefresh {
        reason: String,
    },
    Revoked {
        reason: String,
    },
    AuthAfterRefresh,
    StaleToken401,
    ReloginCompleted,
    StoreFailure,
    LinkStale {
        retry_at: DateTime<Utc>,
    },
    NewerLinkedToken,
    NoChange,
    Cooling {
        reason: HealthReason,
        until: DateTime<Utc>,
        scope: String,
    },
    Ready,
    /// Native profile observation; None/unknown is not evidence of paid recovery.
    PlanObservation {
        plan: Option<String>,
    },
    UsageSnapshot {
        snapshot: serde_json::Value,
        model: Option<String>,
        projected_allowance: f64,
    },
}

impl Health {
    /// Expiry enables the next real request to probe the account. Auth backoff
    /// history remains on Account so a failed probe doubles the next delay.
    pub fn expire(&mut self, now: DateTime<Utc>) -> bool {
        if matches!(self, Self::Cooling { until, .. } if *until <= now) {
            *self = Self::Ready;
            true
        } else {
            false
        }
    }
}

/// Credential presence is checked by selection; drain gates new sessions only.
pub fn eligible(account: &Account, model: Option<&str>, tried: &[String]) -> bool {
    account.eligible(model) && !tried.iter().any(|id| id == &account.id)
}

impl Account {
    /// Reserve settings gate dispatch only, independently of health and polling.
    /// A refill needs evidence; D41/E' lists the idle shapes that count as one.
    pub(crate) fn reserve_eligible_at(
        &self,
        snapshot: Option<&serde_json::Value>,
        now: DateTime<Utc>,
    ) -> bool {
        self.reserve_block(snapshot, now).is_none()
    }

    /// Check each protected window independently: a fresh 5h header can coexist
    /// with an old weekly observation. A low but fresh balance needs no extra
    /// poll; a passed reset is enough to dispatch but still needs a new reading.
    pub(crate) fn reserve_refresh_due(
        &self,
        snapshot: Option<&serde_json::Value>,
        now: DateTime<Utc>,
    ) -> bool {
        self.reserve_slots().any(|(weekly, floor)| {
            let state = reserve_slot(self.provider, snapshot, weekly, floor, now, 600);
            match state.block {
                Some(block) => !matches!(block.cause, ReserveCause::Crossed | ReserveCause::Full),
                None => state.refresh,
            }
        })
    }

    /// The protected window that keeps this account blocked longest, or None
    /// when C7.5 does not block it. A crossing outlasts stale or missing
    /// evidence; of two crossings the later reset wins, so a near 5h reset is
    /// never a hold while the 7d reserve still blocks after it. Ties keep 5h
    /// before 7d.
    pub(crate) fn reserve_block(
        &self,
        snapshot: Option<&serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Option<ReserveBlock> {
        let end = |block: &ReserveBlock| {
            (
                block.crossed(),
                block.reset_at.is_none(),
                block.reset_at.unwrap_or(now),
            )
        };
        self.reserve_slots()
            .filter_map(|(weekly, floor)| {
                reserve_slot(self.provider, snapshot, weekly, floor, now, 900).block
            })
            .reduce(|first, next| {
                if end(&next) > end(&first) {
                    next
                } else {
                    first
                }
            })
    }

    /// C7 reset hold for a crossed reserve (D41/A'): the window resets within
    /// `hold_secs`, so the bound group waits for it instead of moving.
    pub(crate) fn reserve_hold_until(
        &self,
        snapshot: Option<&serde_json::Value>,
        now: DateTime<Utc>,
        hold_secs: u64,
    ) -> Option<DateTime<Utc>> {
        let block = self.reserve_block(snapshot, now)?;
        let reset = block.reset_at?;
        (block.cause == ReserveCause::Crossed
            && reset > now
            && (reset - now).num_seconds().unsigned_abs() <= hold_secs)
            .then_some(reset)
    }

    fn reserve_slots(&self) -> impl Iterator<Item = (bool, u8)> {
        [(false, self.reserve_5h), (true, self.reserve_7d)]
            .into_iter()
            .filter(|(_, floor)| *floor > 0)
    }

    pub fn eligible(&self, model: Option<&str>) -> bool {
        self.eligible_at(model, Utc::now())
    }

    pub fn eligible_at(&self, model: Option<&str>, now: DateTime<Utc>) -> bool {
        self.user_state == UserState::Active && self.health_eligible_at(model, now)
    }

    /// 일시정지 중 사용량 조회에도 같은 요금제·결제·상태 조건을 적용한다.
    /// 대화 배정에는 사용자 상태까지 확인하는 `eligible_at`을 쓴다.
    pub(crate) fn health_eligible_at(&self, model: Option<&str>, now: DateTime<Utc>) -> bool {
        !self.claude_free_plan()
            && self.payment_until.is_none_or(|until| until <= now)
            && match &self.health {
                Health::Ready => true,
                Health::NeedsRelogin { .. } | Health::PlanWithoutClaudeCode => false,
                Health::Cooling { until, scope, .. } => {
                    *until <= now
                        || scope
                            .strip_prefix("model:")
                            .is_some_and(|blocked| model.is_none_or(|m| blocked != m))
                }
            }
    }

    /// D45: only a usage limit or this account's own reserve can be keeping it
    /// from serving `model`. `accepted` is the existing-session drain exemption.
    /// The caller has already found the account unusable; a reserve block or a
    /// limit read from the quota snapshot leaves the stored health untouched.
    pub(crate) fn only_quota_can_block(
        &self,
        model: Option<&str>,
        accepted: bool,
        now: DateTime<Utc>,
    ) -> bool {
        self.user_state == UserState::Active
            && (!self.drain || accepted)
            && !self.claude_free_plan()
            && self.payment_until.is_none_or(|until| until <= now)
            && (self.eligible_at(model, now)
                || matches!(
                    self.health,
                    Health::Cooling {
                        reason: HealthReason::Quota,
                        ..
                    }
                ))
    }

    fn claude_free_plan(&self) -> bool {
        self.provider == Provider::Claude && self.plan.as_deref() == Some("free")
    }

    /// Expire before reading health for a transition, retaining auth probe history.
    pub(crate) fn expire_health(&mut self, now: DateTime<Utc>) -> bool {
        let before = (
            self.health.clone(),
            self.auth_probe_pending,
            self.quota_cooling.clone(),
            self.quota_credit_releasable,
            self.payment_until,
        );
        if let Health::Cooling {
            reason: HealthReason::Payment,
            until,
            ..
        } = self.health
        {
            self.payment_until = Some(self.payment_until.map_or(until, |old| old.max(until)));
        }
        if self.payment_until.is_some_and(|until| until <= now) {
            self.payment_until = None;
        }
        let expired_auth = matches!(self.health, Health::Cooling { reason: HealthReason::Auth, until, .. } if until <= now);
        if self.health.expire(now) {
            self.quota_credit_releasable = false;
            self.auth_probe_pending |= expired_auth;
            self.quota_cooling = None;
        }
        if self.health == Health::Ready
            && let Some(until) = self.payment_until
        {
            self.health = Health::Cooling {
                reason: HealthReason::Payment,
                until,
                scope: "account".into(),
            };
        }
        // Another health reason may temporarily take precedence over the plan hold.
        if self.health == Health::Ready && self.claude_free_plan() {
            self.health = Health::PlanWithoutClaudeCode;
        }
        before
            != (
                self.health.clone(),
                self.auth_probe_pending,
                self.quota_cooling.clone(),
                self.quota_credit_releasable,
                self.payment_until,
            )
    }

    /// Returns whether plan, health or persisted auth backoff changed. User state is
    /// independent and is never modified by an upstream signal.
    pub fn apply_health_signal(&mut self, signal: HealthSignal, now: DateTime<Utc>) -> bool {
        let before = (
            self.plan.clone(),
            self.health.clone(),
            self.auth_failures,
            self.payment_failures,
            self.payment_until,
            self.auth_probe_pending,
            self.quota_cooling.clone(),
            self.quota_credit_releasable,
        );
        self.expire_health(now);
        match signal {
            HealthSignal::TerminalRefresh { reason } | HealthSignal::Revoked { reason } => {
                self.health = if matches!(
                    self.source,
                    super::Source::Cpa {
                        mode: super::ImportMode::Linked,
                        ..
                    }
                ) {
                    Health::Cooling {
                        reason: HealthReason::LinkStale,
                        until: now + Duration::minutes(5),
                        scope: "account".into(),
                    }
                } else {
                    Health::NeedsRelogin { reason, since: now }
                };
                self.quota_cooling = None;
                self.auth_probe_pending = false;
            }
            HealthSignal::PlanObservation { plan } => {
                let eligible = matches!(
                    plan.as_deref(),
                    Some("pro" | "max" | "max_5x" | "max_20x" | "team" | "enterprise")
                );
                // Preserve known Free evidence across an absent or unknown observation,
                // including while auth/payment/quota temporarily owns the health slot.
                if !self.claude_free_plan() || eligible || plan.as_deref() == Some("free") {
                    self.plan = plan;
                }
                if self.provider == Provider::Claude {
                    if eligible && self.health == Health::PlanWithoutClaudeCode {
                        self.health = Health::Ready;
                    } else if self.claude_free_plan()
                        && matches!(
                            self.health,
                            Health::Ready
                                | Health::Cooling {
                                    reason: HealthReason::Permission,
                                    ..
                                }
                        )
                    {
                        self.health = Health::PlanWithoutClaudeCode;
                    }
                }
            }
            HealthSignal::StaleToken401 | HealthSignal::NoChange => {}
            HealthSignal::ReloginCompleted => {
                if !matches!(
                    self.health,
                    Health::PlanWithoutClaudeCode
                        | Health::Cooling {
                            reason: HealthReason::Payment,
                            ..
                        }
                ) {
                    self.health = Health::Ready;
                    self.quota_cooling = None;
                }
                self.auth_failures = 0;
                self.auth_probe_pending = false;
            }
            HealthSignal::NewerLinkedToken => {
                if matches!(
                    self.health,
                    Health::NeedsRelogin { .. }
                        | Health::Cooling {
                            reason: HealthReason::LinkStale,
                            ..
                        }
                ) {
                    self.health = Health::Ready;
                    self.auth_failures = 0;
                    self.auth_probe_pending = false;
                    self.quota_cooling = None;
                }
            }
            HealthSignal::AuthAfterRefresh => {
                if !matches!(self.health, Health::NeedsRelogin { .. }) {
                    let minutes = (15_u64 << self.auth_failures.min(4)).min(240);
                    self.auth_failures = self.auth_failures.saturating_add(1);
                    self.cool(
                        HealthReason::Auth,
                        now + Duration::minutes(minutes as i64),
                        "account".into(),
                    );
                }
            }
            HealthSignal::Cooling {
                reason,
                until,
                scope,
            } => {
                let until = if reason == HealthReason::Payment {
                    let hours = (6_i64 << self.payment_failures.min(2)).min(24);
                    self.payment_failures = self.payment_failures.saturating_add(1);
                    let until = now + Duration::hours(hours);
                    self.payment_until =
                        Some(self.payment_until.map_or(until, |old| old.max(until)));
                    until
                } else {
                    until
                };
                let quota_rejection = reason == HealthReason::Quota;
                self.cool(reason, until, scope);
                if quota_rejection {
                    self.quota_credit_releasable = false;
                }
            }
            HealthSignal::Ready => {
                if !matches!(
                    self.health,
                    Health::NeedsRelogin { .. }
                        | Health::PlanWithoutClaudeCode
                        | Health::Cooling {
                            reason: HealthReason::Payment,
                            ..
                        }
                ) {
                    self.health = Health::Ready;
                    self.quota_cooling = None;
                }
            }
            HealthSignal::UsageSnapshot {
                snapshot,
                model,
                projected_allowance,
            } => {
                self.apply_snapshot(&snapshot, model.as_deref(), projected_allowance, now);
            }
            HealthSignal::StoreFailure => {
                self.cool(
                    HealthReason::StoreError,
                    now + Duration::minutes(5),
                    "account".into(),
                );
            }
            HealthSignal::LinkStale { retry_at } => {
                if matches!(
                    self.source,
                    super::Source::Cpa {
                        mode: super::ImportMode::Linked,
                        ..
                    }
                ) && matches!(self.health, Health::NeedsRelogin { .. })
                {
                    self.health = Health::Ready;
                    self.auth_probe_pending = false;
                }
                self.cool(HealthReason::LinkStale, retry_at, "account".into());
            }
        }
        if !matches!(
            self.health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ) {
            self.quota_credit_releasable = false;
        }
        self.expire_health(now);
        before
            != (
                self.plan.clone(),
                self.health.clone(),
                self.auth_failures,
                self.payment_failures,
                self.payment_until,
                self.auth_probe_pending,
                self.quota_cooling.clone(),
                self.quota_credit_releasable,
            )
    }

    /// Record which rejected Claude window set the current quota hold (R33).
    /// A request-level hold is applied from the response classification, which
    /// knows no window, so its cause was left empty and no release rule could
    /// ever fire. The cause is the observed rejected window whose reset is the
    /// hold deadline (within the same 300 s the early release uses; the nearest
    /// one wins). This only fills a missing cause and never changes health,
    /// scope or deadline.
    pub(crate) fn attribute_quota_cause(
        &mut self,
        snapshot: &serde_json::Value,
        now: DateTime<Utc>,
    ) -> bool {
        if self.provider != Provider::Claude || self.quota_cooling.is_some() {
            return false;
        }
        let Health::Cooling {
            reason: HealthReason::Quota,
            until,
            ..
        } = &self.health
        else {
            return false;
        };
        let until = *until;
        let cause = snapshot["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["status"] == "rejected")
            .filter_map(|w| timestamp(&w["reset_at"]).map(|r| (w, r)))
            .filter(|(_, r)| *r > now && (until - *r).abs() <= Duration::seconds(300))
            .min_by_key(|(_, r)| (until - *r).abs())
            .and_then(|(w, r)| quota_cooling_for(w, r, now));
        let attributed = cause.is_some();
        if attributed {
            self.quota_cooling = cause;
        }
        attributed
    }

    /// Duration and account scope merge independently; account scope never narrows.
    /// The record holds one model scope: a later deadline replaces another model's
    /// scope (C5 permits this); equal or shorter deadlines retain the old model.
    fn cool(&mut self, reason: HealthReason, until: DateTime<Utc>, scope: String) -> bool {
        if matches!(self.health, Health::NeedsRelogin { .. }) {
            return false;
        }
        // A later request failure must not replace the diagnosed durable plan hold.
        if self.health == Health::PlanWithoutClaudeCode
            && matches!(
                reason,
                HealthReason::Permission | HealthReason::Rate | HealthReason::Quota
            )
        {
            return false;
        }
        let (reason, until, scope, incoming) = match &self.health {
            Health::Cooling {
                reason: old_reason,
                until: old_until,
                scope: old_scope,
            } => {
                let incoming = until > *old_until;
                (
                    if incoming { reason } else { *old_reason },
                    until.max(*old_until),
                    if old_scope == "account" || scope == "account" {
                        "account".into()
                    } else if incoming {
                        scope
                    } else {
                        old_scope.clone()
                    },
                    incoming,
                )
            }
            _ => (reason, until, scope, true),
        };
        if reason == HealthReason::Auth {
            self.auth_probe_pending = true;
        }
        let scope_changed =
            matches!(&self.health, Health::Cooling { scope: old, .. } if old != &scope);
        self.health = Health::Cooling {
            reason,
            until,
            scope,
        };
        let same_causing_reset = self
            .quota_cooling
            .as_ref()
            .is_some_and(|evidence| (until - evidence.reset_at).abs() <= Duration::seconds(300));
        if scope_changed || reason != HealthReason::Quota || (incoming && !same_causing_reset) {
            self.quota_cooling = None;
        }
        incoming
    }

    fn apply_snapshot(
        &mut self,
        snapshot: &serde_json::Value,
        model: Option<&str>,
        _allowance: f64,
        now: DateTime<Utc>,
    ) {
        use serde_json::Value;
        if !matches!(
            self.health,
            Health::Ready
                | Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
        ) {
            return;
        }
        let windows = snapshot["windows"].as_array().cloned().unwrap_or_default();
        let reset = |w: &Value| timestamp(&w["reset_at"]);
        let valid: Vec<_> = windows
            .iter()
            .filter(|w| {
                self.provider != Provider::Codex
                    || w["name"].as_str().is_some_and(|name| {
                        matches!(name, "primary" | "secondary")
                            || crate::dashboard::history::WindowName::try_from(
                                name.split('_').next().unwrap_or(name).to_owned(),
                            )
                            .is_ok()
                    })
            })
            .collect();
        let fresh: Vec<_> = valid
            .iter()
            .copied()
            .filter(|w| reset(w).is_none_or(|r| r > now))
            .collect();
        let subbucket = |w: &Value| w["name"].as_str().is_some_and(|n| n.contains('_'));
        let active = snapshot["signals"]["active_limit"]
            .as_str()
            .or(snapshot["signals"]["representative_claim"].as_str());
        let active_matches = |w: &Value| {
            active.is_some_and(|a| {
                w["name"].as_str().is_some_and(|n| {
                    n == a
                        || matches!(
                            (a, n),
                            ("primary", "5h")
                                | ("secondary", "7d")
                                | ("five_hour", "5h")
                                | ("seven_day", "7d")
                                | ("seven_day_opus", "7d_oi")
                        )
                })
            })
        };
        let credit_capable = crate::credits::entitled(snapshot);
        let paid_signal = snapshot["signals"]["serving_from_credits"] == true
            || snapshot["signals"]["active_limit"] == "credits";
        let credits = self.provider == Provider::Codex
            && !self.allow_credits
            && (credit_capable || paid_signal);
        let paid_allowed = self.provider == Provider::Codex && self.allow_credits && credit_capable;
        let hard_hold = matches!(
            self.health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ) && !self.quota_credit_releasable;
        // `limit_reached` reports the subscription windows. With permitted credits
        // available upstream keeps serving from credits, so only an explicit
        // rejection (or a request-level usage_limit_reached, handled in relay)
        // makes the hold global (D19 correction, 2026-10-21 outage).
        // Claude's generic representative claim can name seven_day even when
        // that account window is explicitly allowed and only 7d_oi is rejected.
        // Keep the model rejection, but do not promote it to account evidence.
        // Missing/unknown facts and explicit account-limit claims remain global.
        let model_only_rejection = self.provider == Provider::Claude
            && snapshot["signals"]["active_limit"].is_null()
            && snapshot["signals"]["limit_reached"] != true
            && snapshot["signals"]["serving_from_credits"] != true
            && snapshot["signals"]["representative_claim"]
                .as_str()
                .is_none_or(|claim| {
                    matches!(
                        claim,
                        "five_hour"
                            | "5h"
                            | "seven_day"
                            | "7d"
                            | "seven_day_opus"
                            | "7d_oi"
                            | "seven_day_sonnet"
                            | "7d_sonnet"
                    )
                })
            && fresh
                .iter()
                .any(|w| matches!(w["name"].as_str(), Some("5h" | "7d")))
            && fresh.iter().all(|w| match w["name"].as_str() {
                Some("5h" | "7d") => {
                    // `allowed_warning` is Claude's "allowed, approaching the
                    // limit" and still serves requests (R33, 2026-11-20).
                    (w["status"] == "allowed" || w["status"] == "allowed_warning")
                        && w["used_pct"]
                            .as_f64()
                            .is_some_and(|p| p.is_finite() && (0.0..100.0).contains(&p))
                }
                Some("7d_oi" | "7d_sonnet") => true,
                _ => false,
            })
            && fresh.iter().any(|w| {
                matches!(w["name"].as_str(), Some("7d_oi" | "7d_sonnet"))
                    && w["status"] == "rejected"
            });
        let rejected = snapshot["signals"]["unified_status"] == "rejected" && !model_only_rejection;
        let global = (snapshot["signals"]["limit_reached"] == true && !paid_allowed) || rejected;
        let serving = credits && snapshot["signals"]["serving_from_credits"] == true;
        let qualifies = |w: &Value| {
            w["used_pct"]
                .as_f64()
                // C7 projections guide placement; only observed usage cools.
                .is_some_and(|p| {
                    ((!paid_allowed || subbucket(w)) && p >= 100.0)
                        || (credits && !subbucket(w) && p >= 99.0)
                })
                || w["status"] == "rejected"
                || ((global || serving) && active_matches(w))
        };
        let account_windows: Vec<_> = fresh.iter().copied().filter(|w| !subbucket(w)).collect();
        let triggering: Vec<_> = account_windows
            .iter()
            .copied()
            .filter(|w| qualifies(w))
            .collect();
        let sub_only = active.is_some_and(|a| a.contains('_') || a == "seven_day_opus")
            || (triggering.is_empty() && fresh.iter().any(|w| subbucket(w) && qualifies(w)));
        let account_hold = !triggering.is_empty()
            || ((global || serving)
                && !sub_only
                && (valid.is_empty() || !account_windows.is_empty()));
        let (scope, candidates) = if account_hold {
            (
                Some("account".to_owned()),
                if triggering.is_empty() {
                    account_windows.clone()
                } else {
                    triggering.clone()
                },
            )
        } else {
            (
                model.map(|m| format!("model:{m}")),
                fresh
                    .iter()
                    .copied()
                    .filter(|w| {
                        subbucket(w)
                            && qualifies(w)
                            && (self.provider != Provider::Claude
                                || claude_window_applies_to_model(w["name"].as_str(), model))
                    })
                    .collect::<Vec<_>>(),
            )
        };
        if let Some(scope) = scope
            && (account_hold || !candidates.is_empty())
        {
            let causing = if account_hold && triggering.is_empty() {
                candidates
                    .iter()
                    .filter_map(|w| reset(w).map(|r| (*w, r)))
                    .min_by_key(|(_, r)| *r)
            } else {
                candidates
                    .iter()
                    .filter_map(|w| reset(w).map(|r| (*w, r)))
                    .max_by_key(|(_, r)| *r)
            };
            let until = causing
                .map(|(_, r)| r)
                .or_else(|| account_windows.iter().filter_map(|w| reset(w)).min())
                .unwrap_or(now + Duration::minutes(5));
            let releasable = self.provider == Provider::Codex
                && account_hold
                && !hard_hold
                && !rejected
                && !fresh.iter().any(|w| w["status"] == "rejected");
            let incoming = self.cool(HealthReason::Quota, until, scope);
            self.quota_credit_releasable = releasable;
            if incoming {
                self.quota_cooling = causing.and_then(|(w, r)| quota_cooling_for(w, r, now));
            }
        } else if self.quota_credit_releasable
            && matches!(&self.health, Health::Cooling { scope, .. } if scope == "account")
            && paid_allowed
            && !global
        {
            self.health = Health::Ready;
            self.quota_cooling = None;
        } else if let Some(evidence) = &self.quota_cooling {
            let early = windows.iter().any(|w| {
                w["name"].as_str() == Some(evidence.window.as_str())
                    && timestamp(&w["observed_at"]).is_some_and(|t| t > evidence.started_at)
                    && reset(w).is_some_and(|r| {
                        w["used_pct"].as_f64().is_some_and(|p| {
                            ((r - evidence.reset_at).abs() > Duration::seconds(300) && p < 100.0)
                                || ((r - evidence.reset_at).abs() <= Duration::seconds(300)
                                    && p <= EARLY_RESET_MAX_USED_PCT
                                    && w["status"] != "rejected"
                                    && snapshot["signals"]["limit_reached"] != true
                                    && !rejected)
                        })
                    })
            });
            if early {
                self.health = Health::Ready;
                self.quota_cooling = None;
            }
        }
    }
}

fn timestamp(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    value
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn claude() -> Account {
        let mut account = super::tests::fixture();
        account.provider = Provider::Claude;
        account.identity = super::super::Identity::Claude {
            account_uuid: "synthetic-plan-change".into(),
            organization_uuid: None,
            email: account.email.clone(),
        };
        account.id = account.identity.id();
        account.plan = Some("max_20x".into());
        account
    }

    fn observe(account: &mut Account, plan: Option<&str>, now: DateTime<Utc>) -> bool {
        account.apply_health_signal(
            HealthSignal::PlanObservation {
                plan: plan.map(str::to_owned),
            },
            now,
        )
    }

    #[test]
    fn r18_claude_free_replaces_permission_without_timed_expiry() {
        let now = Utc::now();
        let mut account = claude();
        account.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Permission,
                until: now + Duration::hours(6),
                scope: "account".into(),
            },
            now,
        );
        assert!(observe(&mut account, Some("free"), now));
        assert_eq!(account.plan.as_deref(), Some("free"));
        assert_eq!(account.health, Health::PlanWithoutClaudeCode);
        assert!(!account.health.expire(now + Duration::days(365)));
        assert!(!account.expire_health(now + Duration::days(365)));
        for model in [None, Some("claude-opus")] {
            assert!(!account.eligible_at(model, now + Duration::days(365)));
        }
        assert!(!observe(&mut account, Some("free"), now));
    }

    #[test]
    fn r18_snapshot_ready_and_credential_refresh_do_not_heal_free() {
        let now = Utc::now();
        let mut account = claude();
        observe(&mut account, Some("free"), now);
        for signal in [
            HealthSignal::Ready,
            HealthSignal::ReloginCompleted,
            HealthSignal::NewerLinkedToken,
            HealthSignal::UsageSnapshot {
                snapshot: serde_json::json!({"windows":[{"name":"5h","used_pct":0}]}),
                model: None,
                projected_allowance: 0.0,
            },
        ] {
            account.apply_health_signal(signal, now);
            assert_eq!(account.health, Health::PlanWithoutClaudeCode);
            assert_eq!(account.plan.as_deref(), Some("free"));
            assert!(!account.eligible_at(None, now));
        }
        // Even an older caller assigning Ready cannot bypass native eligibility.
        account.health = Health::Ready;
        assert!(!account.eligible_at(None, now));
        assert!(account.expire_health(now));
        assert_eq!(account.health, Health::PlanWithoutClaudeCode);
    }

    #[test]
    fn r18_each_known_paid_plan_recovers_only_plan_health() {
        let now = Utc::now();
        for plan in ["pro", "max", "max_5x", "max_20x", "team", "enterprise"] {
            let mut account = claude();
            observe(&mut account, Some("free"), now);
            assert!(observe(&mut account, Some(plan), now));
            assert_eq!(account.plan.as_deref(), Some(plan));
            assert_eq!(account.health, Health::Ready);
            assert!(account.eligible_at(None, now));
            assert!(!observe(&mut account, Some(plan), now));
        }
    }

    #[test]
    fn r18_free_then_request_cooling_retains_durable_plan_and_paid_recovery() {
        let now = Utc::now();
        for reason in [
            HealthReason::Permission,
            HealthReason::Rate,
            HealthReason::Quota,
        ] {
            for scope in ["account", "model:claude-opus"] {
                let mut account = claude();
                observe(&mut account, Some("free"), now);
                let expected = account.clone();
                // Relay observes the Free profile before applying this request signal.
                assert!(!account.apply_health_signal(
                    HealthSignal::Cooling {
                        reason,
                        until: now + Duration::hours(6),
                        scope: scope.into(),
                    },
                    now,
                ));
                assert_eq!(account, expected);
                let mut restored: Account =
                    serde_json::from_value(serde_json::to_value(&account).unwrap()).unwrap();
                assert_eq!(restored.health, Health::PlanWithoutClaudeCode);
                assert!(!restored.expire_health(now + Duration::days(365)));
                assert!(!restored.eligible_at(Some("claude-opus"), now));
                assert!(observe(&mut restored, Some("max_20x"), now));
                assert_eq!(restored.health, Health::Ready);
                assert!(restored.eligible_at(Some("claude-opus"), now));
            }
        }
    }

    #[test]
    fn r18_free_still_allows_auth_and_payment_precedence() {
        let now = Utc::now();
        for (signal, reason, minutes) in [
            (HealthSignal::AuthAfterRefresh, HealthReason::Auth, 15),
            (
                HealthSignal::Cooling {
                    reason: HealthReason::Payment,
                    until: now + Duration::hours(1),
                    scope: "account".into(),
                },
                HealthReason::Payment,
                360,
            ),
        ] {
            let mut account = claude();
            observe(&mut account, Some("free"), now);
            assert!(account.apply_health_signal(signal, now));
            assert_eq!(
                account.health,
                Health::Cooling {
                    reason,
                    until: now + Duration::minutes(minutes),
                    scope: "account".into(),
                }
            );
            assert_eq!(
                account.auth_failures,
                u32::from(reason == HealthReason::Auth)
            );
            assert_eq!(account.auth_probe_pending, reason == HealthReason::Auth);
            assert_eq!(
                account.payment_failures,
                u32::from(reason == HealthReason::Payment)
            );
            assert_eq!(
                account.payment_until,
                (reason == HealthReason::Payment).then_some(now + Duration::minutes(minutes))
            );
            let mut expired = account.clone();
            expired.apply_health_signal(HealthSignal::NoChange, now + Duration::days(1));
            assert_eq!(expired.health, Health::PlanWithoutClaudeCode);
            assert!(!expired.eligible_at(None, now + Duration::days(1)));
            account.user_state = UserState::Paused;
            let mut expected = account.clone();
            expected.plan = Some("max_5x".into());
            assert!(observe(&mut account, Some("max_5x"), now));
            assert_eq!(account, expected);
        }
    }

    #[test]
    fn r18_unknown_observations_retain_free_even_under_auth_hold() {
        let now = Utc::now();
        for plan in [
            None,
            Some(""),
            Some("unknown"),
            Some("future-paid-tier"),
            Some("max5x"),
            Some("max20x"),
            Some("MAX"),
            Some(" max "),
            Some("Max_20x"),
            Some("pro "),
        ] {
            let mut account = claude();
            observe(&mut account, Some("free"), now);
            assert!(!observe(&mut account, plan, now));
            assert_eq!(account.health, Health::PlanWithoutClaudeCode);
            account.apply_health_signal(HealthSignal::AuthAfterRefresh, now);
            let auth = account.health.clone();
            assert!(!observe(&mut account, plan, now));
            assert_eq!(account.health, auth);
            assert_eq!(account.plan.as_deref(), Some("free"));
            account.apply_health_signal(HealthSignal::NoChange, now + Duration::days(1));
            assert_eq!(account.health, Health::PlanWithoutClaudeCode);
            assert!(!account.eligible_at(None, now + Duration::days(1)));
        }
    }

    #[test]
    fn r18_plan_observations_preserve_auth_payment_quota_and_user_state() {
        let now = Utc::now();
        for health in [
            Health::NeedsRelogin {
                reason: "synthetic".into(),
                since: now,
            },
            Health::Cooling {
                reason: HealthReason::Auth,
                until: now + Duration::hours(1),
                scope: "account".into(),
            },
            Health::Cooling {
                reason: HealthReason::Payment,
                until: now + Duration::hours(6),
                scope: "account".into(),
            },
            Health::Cooling {
                reason: HealthReason::Quota,
                until: now + Duration::hours(1),
                scope: "model:claude-opus".into(),
            },
        ] {
            let mut account = claude();
            account.health = health.clone();
            account.auth_failures = 2;
            account.auth_probe_pending = true;
            account.payment_failures = 3;
            account.payment_until = Some(now + Duration::hours(6));
            account.user_state = UserState::Paused;
            account.drain = true;
            if matches!(
                health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
            ) {
                account.quota_cooling = Some(QuotaCooling {
                    window: "5h".into(),
                    reset_at: now + Duration::hours(1),
                    started_at: now,
                });
                account.quota_credit_releasable = true;
            }
            let mut expected = account.clone();
            for plan in ["free", "max_20x"] {
                assert!(observe(&mut account, Some(plan), now));
                expected.plan = Some(plan.into());
                assert_eq!(account, expected);
                assert!(!account.eligible_at(None, now));
            }
        }
    }

    #[test]
    fn r18_codex_free_updates_plan_and_remains_eligible() {
        let now = Utc::now();
        let mut account = super::tests::fixture();
        account.plan = Some("plus".into());
        assert!(observe(&mut account, Some("free"), now));
        assert_eq!(account.plan.as_deref(), Some("free"));
        assert_eq!(account.health, Health::Ready);
        assert!(account.eligible_at(None, now + Duration::days(365)));
        assert!(!observe(&mut account, Some("free"), now));
    }

    #[test]
    fn r18_durable_plan_hold_serializes_exact_kind_and_roundtrips() {
        let now = Utc::now();
        let mut account = claude();
        observe(&mut account, Some("free"), now);
        let value = serde_json::to_value(&account).unwrap();
        assert_eq!(
            value["health"],
            serde_json::json!({"kind":"plan_without_claude_code"})
        );
        let restored: Account = serde_json::from_value(value).unwrap();
        assert_eq!(restored, account);
        assert!(!restored.eligible_at(None, now + Duration::days(365)));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn unusable_evidence_requires_account_health_not_candidate_exclusion() {
        let mut account = fixture();
        let now = Utc::now();
        assert!(UnusableEvidence::observe(&account, None, false, now).is_none());
        account.health = Health::NeedsRelogin {
            reason: "synthetic revoked".into(),
            since: now,
        };
        let proof = UnusableEvidence::observe(&account, None, false, now).unwrap();
        assert!(proof.applies_to(&account.id, now));
        assert!(!proof.applies_to("other-account", now));
        assert!(!proof.applies_to(&account.id, now + Duration::nanoseconds(1)));
    }

    #[test]
    fn unusable_evidence_preserves_model_expiry_and_existing_drain_exemption() {
        let mut account = fixture();
        let now = Utc::now();
        account.health = Health::Cooling {
            reason: HealthReason::Rate,
            until: now + Duration::minutes(1),
            scope: "model:sample-model".into(),
        };
        assert!(UnusableEvidence::observe(&account, Some("sample-model"), true, now).is_some());
        assert!(UnusableEvidence::observe(&account, Some("other-model"), true, now).is_none());
        assert!(UnusableEvidence::observe(&account, None, true, now).is_none());
        assert!(
            UnusableEvidence::observe(
                &account,
                Some("sample-model"),
                true,
                now + Duration::minutes(1),
            )
            .is_none()
        );
        account.health = Health::Ready;
        account.drain = true;
        assert!(UnusableEvidence::observe(&account, None, false, now).is_some());
        assert!(UnusableEvidence::observe(&account, None, true, now).is_none());
        account.payment_until = Some(now + Duration::minutes(1));
        assert!(UnusableEvidence::observe(&account, None, true, now).is_some());
    }

    #[test]
    fn reserve_floor_boundaries_and_expired_or_unknown_evidence() {
        use serde_json::json;
        let now = Utc::now();
        let mut account = fixture();
        assert!(account.reserve_eligible_at(None, now));
        let snapshot = |used| {
            json!({"windows":[
                {"name":"primary","used_pct":used,"observed_at":now,"reset_at":now+Duration::hours(1)},
                {"name":"secondary","used_pct":50,"observed_at":now,"reset_at":now+Duration::days(1)}
            ]})
        };
        account.reserve_5h = 20;
        assert!(!account.reserve_eligible_at(None, now));
        for (used, allowed) in [(79.999, true), (80.0, false), (80.001, false)] {
            assert_eq!(
                account.reserve_eligible_at(Some(&snapshot(used)), now),
                allowed
            );
        }
        account.reserve_7d = 50;
        assert!(!account.reserve_eligible_at(Some(&snapshot(20.0)), now));
        account.reserve_7d = 49;
        assert!(account.reserve_eligible_at(Some(&snapshot(20.0)), now));
        for (field, value) in [
            ("used_pct", json!(null)),
            ("used_pct", json!(-1)),
            ("used_pct", json!(101)),
            ("observed_at", json!(now - Duration::seconds(901))),
            ("observed_at", json!(now + Duration::seconds(1))),
            ("reset_at", json!(null)),
            ("observed_at", json!(null)),
        ] {
            let mut invalid = snapshot(20.0);
            invalid["windows"][0][field] = value;
            assert!(
                !account.reserve_eligible_at(Some(&invalid), now),
                "{invalid}"
            );
        }
        account.reserve_5h = 100;
        assert!(!account.reserve_eligible_at(Some(&snapshot(0.0)), now));
        account.reserve_5h = 0;
        account.reserve_7d = 0;
        assert!(account.reserve_eligible_at(None, now));
        assert_eq!(account.health, Health::Ready);
    }

    #[test]
    fn reserve_uses_provider_windows_and_requires_every_configured_slot() {
        use serde_json::json;
        let now = Utc::now();
        let mut account = fixture();
        account.reserve_5h = 10;
        account.reserve_7d = 20;
        for (provider, short, long) in [
            (Provider::Codex, "300m", "43200m"),
            (Provider::Codex, "primary", "secondary"),
            (Provider::Claude, "5h", "7d"),
        ] {
            account.provider = provider;
            let mut snapshot = json!({"windows":[
                {"name":short,"used_pct":40,"observed_at":now,"reset_at":now+Duration::hours(1)},
                {"name":long,"used_pct":40,"observed_at":now,"reset_at":now+Duration::days(1)}
            ]});
            assert!(account.reserve_eligible_at(Some(&snapshot), now));
            snapshot["windows"][1]["name"] = json!("7d_oi");
            assert!(!account.reserve_eligible_at(Some(&snapshot), now));
        }
    }

    /// Brief test 6 and D41/E': idle windows are not a deadlock. For 5h and 7d
    /// reserves under Claude and both Codex window spellings: a reading taken
    /// before a passed reset counts as reset at any age; used 0 with no reset,
    /// and a window absent from a fresh observation, count as unstarted; a
    /// reading taken after the reset is still judged by its percentage.
    #[test]
    fn d41_idle_reserve_windows_count_as_reset_and_schedule_a_refresh() {
        use serde_json::json;
        let now = Utc::now();
        for (provider, short, long) in [
            (Provider::Claude, "5h", "7d"),
            (Provider::Codex, "primary", "secondary"),
            (Provider::Codex, "300m", "43200m"),
        ] {
            for weekly in [false, true] {
                let mut account = fixture();
                account.provider = provider;
                if weekly {
                    account.reserve_7d = 15;
                } else {
                    account.reserve_5h = 30;
                }
                let (name, other) = if weekly { (long, short) } else { (short, long) };
                let label = format!("{provider:?} {name}");
                let snapshot = |window: serde_json::Value| {
                    json!({"observed_at": now, "windows": [window,
                        {"name": other, "used_pct": 10, "observed_at": now,
                         "reset_at": now + Duration::days(2)}]})
                };
                // The incident: 0% observed one minute after a reset that passed.
                let live = snapshot(json!({"name": name, "used_pct": 0,
                    "observed_at": now - Duration::minutes(5),
                    "reset_at": now - Duration::minutes(6)}));
                assert!(
                    account.reserve_eligible_at(Some(&live), now),
                    "{label} live"
                );
                // A pre-reset reading of any age and percentage is a finished window.
                for (age, used) in [(10, 95.0), (60 * 24 * 3, 72.0)] {
                    let old = snapshot(json!({"name": name, "used_pct": used,
                        "observed_at": now - Duration::minutes(age),
                        "reset_at": now - Duration::minutes(1)}));
                    assert!(
                        account.reserve_eligible_at(Some(&old), now),
                        "{label} pre-reset {age}"
                    );
                    assert!(
                        account.reserve_refresh_due(Some(&old), now),
                        "{label} refresh {age}"
                    );
                }
                // A post-reset reading that still shows the old usage stays blocked.
                let lag = snapshot(json!({"name": name, "used_pct": 90,
                    "observed_at": now - Duration::minutes(1),
                    "reset_at": now - Duration::minutes(2)}));
                assert!(!account.reserve_eligible_at(Some(&lag), now), "{label} lag");
                assert!(
                    account.reserve_refresh_due(Some(&lag), now),
                    "{label} lag refresh"
                );
                assert_eq!(
                    account.reserve_block(Some(&lag), now).map(|b| b.cause),
                    Some(ReserveCause::Expired),
                    "{label}"
                );
                // Unstarted: used 0 with an explicit null reset.
                let unstarted = snapshot(json!({"name": name, "used_pct": 0,
                    "observed_at": now, "reset_at": null}));
                assert!(
                    account.reserve_eligible_at(Some(&unstarted), now),
                    "{label} null reset"
                );
                // Absent from a fresh observation.
                let mut absent = snapshot(json!({"name": other, "used_pct": 10,
                    "observed_at": now, "reset_at": now + Duration::days(2)}));
                absent["windows"].as_array_mut().unwrap().truncate(1);
                assert!(
                    account.reserve_eligible_at(Some(&absent), now),
                    "{label} absent"
                );
                // ... but not from an old one, and never without any snapshot.
                absent["observed_at"] = json!(now - Duration::minutes(20));
                assert!(
                    !account.reserve_eligible_at(Some(&absent), now),
                    "{label} absent stale"
                );
                assert!(!account.reserve_eligible_at(None, now), "{label} none");
            }
        }
    }

    /// D41/A': strict never moves, a block within the hold bound of its reset
    /// holds, stale evidence moves after a refresh, missing evidence moves only
    /// after a refresh and with a reading, a full reserve always moves.
    #[test]
    fn d41_reserve_block_movability() {
        let now = Utc::now();
        let block = |cause, reset: Option<i64>, observed| ReserveBlock {
            weekly: false,
            cause,
            remaining: Some(25.0),
            reserve: 30,
            reset_at: reset.map(|s| now + Duration::seconds(s)),
            observed,
        };
        for refreshed in [false, true] {
            let movable = |b: ReserveBlock, strict| b.movable(strict, true, 60, refreshed, now);
            assert!(movable(
                block(ReserveCause::Crossed, Some(3600), true),
                false
            ));
            assert!(!movable(
                block(ReserveCause::Crossed, Some(3600), true),
                true
            ));
            assert!(!movable(
                block(ReserveCause::Crossed, Some(30), true),
                false
            ));
            assert!(!movable(
                block(ReserveCause::Expired, Some(-30), true),
                false
            ));
            assert!(movable(
                block(ReserveCause::Expired, Some(-3600), true),
                false
            ));
            assert!(movable(block(ReserveCause::Full, None, true), false));
            assert!(!movable(block(ReserveCause::Full, None, true), true));
            // D44 (F2/F3): a near crossing that cannot wait moves; strict and
            // the post-reset reporting lag still never move near the reset.
            let no_hold = |b: ReserveBlock, strict| b.movable(strict, false, 60, refreshed, now);
            assert!(no_hold(block(ReserveCause::Crossed, Some(30), true), false));
            assert!(!no_hold(block(ReserveCause::Crossed, Some(30), true), true));
            assert!(!no_hold(
                block(ReserveCause::Expired, Some(-30), true),
                false
            ));
            // M1: stale or missing evidence moves only after this request's
            // usage refresh left it insufficient.
            assert_eq!(
                movable(block(ReserveCause::Stale, Some(3600), true), false),
                refreshed
            );
            assert_eq!(
                movable(block(ReserveCause::Missing, None, true), false),
                refreshed
            );
            assert!(!movable(block(ReserveCause::Missing, None, false), false));
        }
        // The move identity ignores the remaining percentage.
        let mut other = block(ReserveCause::Crossed, Some(3600), true);
        other.remaining = Some(2.0);
        assert_eq!(
            other.departure_evidence(7),
            block(ReserveCause::Crossed, Some(3600), true).departure_evidence(7)
        );
        assert_ne!(
            block(ReserveCause::Stale, Some(3600), true).departure_evidence(7),
            block(ReserveCause::Crossed, Some(3600), true).departure_evidence(7)
        );
    }

    pub(crate) fn fixture() -> Account {
        let identity = super::super::Identity::Codex {
            user_id: None,
            account_id: "synthetic-hardening".into(),
            email: "hardening@example.invalid".into(),
        };
        Account {
            schema: 1,
            subscription: None,
            plan_observed_at: None,
            id: identity.id(),
            provider: Provider::Codex,
            label: "fixture".into(),
            email: "hardening@example.invalid".into(),
            plan: None,
            identity,
            source: super::super::Source::Oauth,
            user_state: UserState::Active,
            health: Health::Ready,
            auth_failures: 0,
            payment_failures: 0,
            payment_until: None,
            auth_probe_pending: false,
            quota_cooling: None,
            drain: false,
            allow_credits: false,
            reserve_5h: 0,
            reserve_7d: 0,
            quota_credit_releasable: false,
            generation: 0,
            token_meta: super::super::TokenMeta::default(),
        }
    }

    #[test]
    fn m51_linked_terminal_signals_cool_and_legacy_link_stale_recovers() {
        let now = Utc::now();
        for signal in [
            HealthSignal::Revoked {
                reason: "token_revoked".into(),
            },
            HealthSignal::TerminalRefresh {
                reason: "invalid_grant".into(),
            },
            HealthSignal::LinkStale {
                retry_at: now + Duration::minutes(5),
            },
        ] {
            let mut owned = fixture();
            owned.health = Health::NeedsRelogin {
                reason: "legacy".into(),
                since: now,
            };
            let mut linked = owned.clone();
            linked.source = super::super::Source::Cpa {
                mode: super::super::ImportMode::Linked,
                dir: std::path::PathBuf::from("synthetic-unused-cpa"),
                r#match: super::super::SourceMatch::from(&linked.identity),
            };
            owned.apply_health_signal(signal.clone(), now);
            assert!(matches!(owned.health, Health::NeedsRelogin { .. }));
            linked.apply_health_signal(signal, now);
            assert_eq!(
                linked.health,
                Health::Cooling {
                    reason: HealthReason::LinkStale,
                    until: now + Duration::minutes(5),
                    scope: "account".into(),
                }
            );
            linked.apply_health_signal(HealthSignal::NewerLinkedToken, now);
            assert_eq!(linked.health, Health::Ready);
        }
    }

    #[test]
    fn outage_2026_10_21_limit_reached_with_permitted_credits_stays_ready() {
        // Live: 7d at 100 %, limit_reached=true, has_credits with a positive balance and
        // allow_credits=true. Upstream serves from credits, so the poll must not cool.
        let now = Utc::now();
        let mut account = fixture();
        account.allow_credits = true;
        let snapshot = serde_json::json!({
            "windows":[{"name":"7d","used_pct":100.0,"reset_at":now + Duration::days(5),"observed_at":now}],
            "credits":{"has_credits":true,"unlimited":false,"balance":62488.66},
            "signals":{"limit_reached":true}
        });
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot: snapshot.clone(),
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
        assert_eq!(account.health, Health::Ready);
        // Without permission the same snapshot still cools.
        let mut denied = fixture();
        denied.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot,
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
        assert!(matches!(
            denied.health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ));
    }

    #[test]
    fn outage_phantom_codex_windows_never_cool() {
        let now = Utc::now();
        for name in ["0m", "unknown"] {
            let mut account = fixture();
            account.apply_health_signal(HealthSignal::UsageSnapshot {
                snapshot: serde_json::json!({"windows":[{"name":name,"used_pct":100,"status":"rejected","reset_at":now+Duration::days(5)}]}),
                model:None, projected_allowance:0.0,
            }, now);
            assert_eq!(account.health, Health::Ready, "{name}");
        }
    }

    #[test]
    fn outage_provider_buckets_without_duration_keep_explicit_quota_and_reset() {
        let now = Utc::now();
        let reset = now + Duration::hours(1);
        for name in ["primary", "secondary"] {
            for used in [serde_json::Value::Null, serde_json::json!(100)] {
                let mut account = fixture();
                account.apply_health_signal(
                    HealthSignal::UsageSnapshot {
                        snapshot: serde_json::json!({
                            "windows":[{"name":name,"used_pct":used,"reset_at":reset}],
                            "signals":{"limit_reached":true,"active_limit":name}
                        }),
                        model: None,
                        projected_allowance: 0.0,
                    },
                    now,
                );
                assert_eq!(
                    account.health,
                    Health::Cooling {
                        reason: HealthReason::Quota,
                        until: reset,
                        scope: "account".into()
                    }
                );
                assert!(account.quota_credit_releasable);
            }
        }
    }

    #[test]
    fn outage_phantom_windows_do_not_veto_account_level_signals() {
        let now = Utc::now();
        for signals in [
            serde_json::json!({"limit_reached":true}),
            serde_json::json!({"serving_from_credits":true}),
        ] {
            for name in ["0m", "unknown"] {
                let mut account = fixture();
                account.apply_health_signal(HealthSignal::UsageSnapshot {
                    snapshot: serde_json::json!({
                        "windows":[{"name":name,"used_pct":100,"reset_at":now+Duration::days(5)}],
                        "signals":signals,"credits":{"has_credits":true,"balance":12.5}
                    }), model:None, projected_allowance:0.0,
                }, now);
                assert_eq!(
                    account.health,
                    Health::Cooling {
                        reason: HealthReason::Quota,
                        until: now + Duration::minutes(5),
                        scope: "account".into()
                    },
                    "{name}: {signals}"
                );
                assert!(account.quota_credit_releasable);
            }
        }
    }

    #[test]
    fn outage_poll_limit_is_releasable_but_real_rejection_is_not() {
        let now = Utc::now();
        for rejected in [false, true] {
            let mut account = fixture();
            let mut snapshot = serde_json::json!({
                "windows":[{"name":"7d","used_pct":100,"reset_at":now+Duration::days(5)}],
                "signals":{"limit_reached":true},"credits":{"has_credits":true,"balance":12.5}
            });
            if rejected {
                snapshot["signals"]["unified_status"] = "rejected".into();
            }
            account.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot: snapshot.clone(),
                    model: None,
                    projected_allowance: 0.0,
                },
                now,
            );
            assert!(matches!(
                account.health,
                Health::Cooling {
                    reason: HealthReason::Quota,
                    ..
                }
            ));
            assert_eq!(account.quota_credit_releasable, !rejected);
            account.allow_credits = true;
            account.apply_health_signal(
                HealthSignal::UsageSnapshot {
                    snapshot,
                    model: None,
                    projected_allowance: 0.0,
                },
                now,
            );
            assert_eq!(account.health == Health::Ready, !rejected);
        }
    }

    #[test]
    fn outage_expired_real_window_is_not_a_phantom_fallback() {
        let now = Utc::now();
        let mut account = fixture();
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot: serde_json::json!({
                    "windows":[{"name":"5h","used_pct":100,"reset_at":now-Duration::seconds(1)}],
                    "signals":{"limit_reached":true}
                }),
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
        assert_eq!(account.health, Health::Ready);
    }

    #[test]
    fn placement_projection_never_creates_credit_cooling() {
        let now = Utc::now();
        let mut account = fixture();
        let snapshot = serde_json::json!({"windows":[{
            "name":"5h", "used_pct":98.0, "reset_at":now + Duration::hours(1),
            "observed_at":now
        }]});
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot,
                model: None,
                projected_allowance: 50.0,
            },
            now,
        );
        assert_eq!(account.health, Health::Ready);
        assert_eq!(account.quota_cooling, None);
    }

    #[test]
    fn r1_expired_account_cooling_does_not_widen_model_transition() {
        let now = Utc::now();
        for reason in [HealthReason::Rate, HealthReason::Auth, HealthReason::Quota] {
            let mut account = fixture();
            account.health = Health::Cooling {
                reason,
                until: now,
                scope: "account".into(),
            };
            account.quota_cooling = Some(QuotaCooling {
                window: "5h".into(),
                reset_at: now,
                started_at: now - Duration::hours(1),
            });
            account.auth_failures = 2;
            assert!(account.apply_health_signal(
                HealthSignal::Cooling {
                    reason: HealthReason::Permission,
                    until: now + Duration::hours(1),
                    scope: "model:X".into()
                },
                now
            ));
            assert!(matches!(account.health, Health::Cooling { scope, .. } if scope == "model:X"));
            assert_eq!(account.quota_cooling, None);
            assert_eq!(account.auth_failures, 2);
            assert_eq!(account.auth_probe_pending, reason == HealthReason::Auth);
        }
    }

    #[test]
    fn r1_expiry_applies_to_no_change_and_auth_transitions() {
        let now = Utc::now();
        let mut account = fixture();
        account.health = Health::Cooling {
            reason: HealthReason::Auth,
            until: now,
            scope: "account".into(),
        };
        account.auth_failures = 2;
        assert!(account.apply_health_signal(HealthSignal::NoChange, now));
        assert_eq!(account.health, Health::Ready);
        assert!(account.auth_probe_pending);
        account.apply_health_signal(HealthSignal::AuthAfterRefresh, now);
        assert_eq!(account.auth_failures, 3);
        assert_eq!(
            account.health,
            Health::Cooling {
                reason: HealthReason::Auth,
                until: now + Duration::minutes(60),
                scope: "account".into()
            }
        );
    }

    #[test]
    fn r2_single_model_scope_replacement_uses_later_deadline() {
        let now = Utc::now();
        let mut account = fixture();
        for (model, minutes) in [("X", 60), ("Y", 30), ("Y", 60), ("Y", 120)] {
            account.apply_health_signal(
                HealthSignal::Cooling {
                    reason: HealthReason::Permission,
                    until: now + Duration::minutes(minutes),
                    scope: format!("model:{model}"),
                },
                now,
            );
            let expected = if minutes == 120 { "Y" } else { "X" };
            assert!(!account.eligible_at(Some(expected), now));
            assert!(account.eligible_at(Some(if expected == "X" { "Y" } else { "X" }), now));
        }
        account.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Quota,
                until: now + Duration::minutes(10),
                scope: "account".into(),
            },
            now,
        );
        account.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Permission,
                until: now + Duration::minutes(180),
                scope: "model:Z".into(),
            },
            now,
        );
        assert!(!account.eligible_at(None, now));
        assert!(matches!(account.health, Health::Cooling { scope, .. } if scope == "account"));
    }
    #[test]
    fn c6_4_payment_backoff_persists_and_clears_only_after_deadline() {
        let mut account = fixture();
        let mut now = Utc::now();
        for (index, hours) in [6, 12, 24, 24].into_iter().enumerate() {
            account.apply_health_signal(
                HealthSignal::Cooling {
                    reason: HealthReason::Payment,
                    until: now + Duration::hours(6),
                    scope: "account".into(),
                },
                now,
            );
            let expected = Health::Cooling {
                reason: HealthReason::Payment,
                until: now + Duration::hours(hours),
                scope: "account".into(),
            };
            assert_eq!(account.health, expected);
            assert_eq!(account.payment_failures, index as u32 + 1);
            for signal in [
                HealthSignal::Ready,
                HealthSignal::ReloginCompleted,
                HealthSignal::UsageSnapshot {
                    snapshot: serde_json::json!({"windows":[{"name":"5h","used_pct":0}]}),
                    model: None,
                    projected_allowance: 0.0,
                },
            ] {
                account.apply_health_signal(signal, now);
                assert_eq!(account.health, expected);
            }
            account = serde_json::from_value(serde_json::to_value(&account).unwrap()).unwrap();
            assert_eq!(account.payment_failures, index as u32 + 1);
            now += Duration::hours(hours);
            account.apply_health_signal(HealthSignal::NoChange, now);
            assert_eq!(account.health, Health::Ready);
        }
        let mut legacy = serde_json::to_value(account).unwrap();
        legacy.as_object_mut().unwrap().remove("payment_failures");
        let legacy: Account = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.payment_failures, 0);
    }
    #[test]
    fn c6_4_payment_deadline_survives_other_health_and_relogin() {
        let now = Utc::now();
        let mut a = fixture();
        a.source = super::super::Source::Oauth;
        let payment = now + Duration::hours(6);
        a.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Payment,
                until: payment,
                scope: "account".into(),
            },
            now,
        );
        a.apply_health_signal(
            HealthSignal::Cooling {
                reason: HealthReason::Quota,
                until: now + Duration::hours(24),
                scope: "account".into(),
            },
            now,
        );
        assert!(matches!(
            a.health,
            Health::Cooling {
                reason: HealthReason::Quota,
                ..
            }
        ));
        assert_eq!(a.payment_until, Some(payment));
        a.apply_health_signal(HealthSignal::Ready, now);
        assert_eq!(
            a.health,
            Health::Cooling {
                reason: HealthReason::Payment,
                until: payment,
                scope: "account".into()
            }
        );
        a.apply_health_signal(
            HealthSignal::Revoked {
                reason: "synthetic-revocation".into(),
            },
            now,
        );
        assert!(matches!(a.health, Health::NeedsRelogin { .. }));
        a.apply_health_signal(HealthSignal::ReloginCompleted, now);
        assert_eq!(a.payment_until, Some(payment));
        assert!(!a.eligible_at(None, now));
        a.apply_health_signal(HealthSignal::NoChange, payment);
        assert_eq!(a.payment_until, None);
        assert!(a.eligible_at(None, payment));
    }
}

#[cfg(test)]
mod early_reset_tests {
    use super::*;
    use serde_json::{Value, json};

    fn held(provider: Provider) -> (Account, DateTime<Utc>, DateTime<Utc>) {
        let mut account = super::tests::fixture();
        account.provider = provider;
        let now = DateTime::parse_from_rfc3339("2026-11-14T16:21:47Z")
            .unwrap()
            .with_timezone(&Utc);
        let reset = DateTime::parse_from_rfc3339("2026-11-16T06:00:00.500136Z")
            .unwrap()
            .with_timezone(&Utc);
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot: json!({"windows":[{"name":"7d","used_pct":100,
                    "reset_at":reset,"observed_at":now}]}),
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
        assert!(account.quota_cooling.is_some());
        assert!(!account.eligible_at(None, now));
        (account, now, reset)
    }

    fn report(account: &mut Account, snapshot: Value, now: DateTime<Utc>) {
        account.apply_health_signal(
            HealthSignal::UsageSnapshot {
                snapshot,
                model: None,
                projected_allowance: 0.0,
            },
            now,
        );
    }

    #[test]
    fn r29_same_reset_release_uses_newer_causing_window_and_95_percent_margin() {
        for provider in [Provider::Claude, Provider::Codex] {
            for used in [46.0, 95.0, 95.001, 97.0] {
                let (mut account, start, reset) = held(provider);
                report(
                    &mut account,
                    json!({"windows":[{"name":"7d","used_pct":used,
                    "status":"allowed_warning","reset_at":reset+Duration::microseconds(3783),
                    "observed_at":start + Duration::seconds(1)}]}),
                    start + Duration::seconds(1),
                );
                let released = used <= 95.0;
                assert_eq!(
                    account.health == Health::Ready,
                    released,
                    "{provider:?}/{used}"
                );
                assert_eq!(account.quota_cooling.is_none(), released);
                assert_eq!(
                    account.eligible_at(None, start + Duration::seconds(1)),
                    released
                );
            }
        }
    }

    #[test]
    fn r29_same_reset_rejects_local_and_global_limit_signals() {
        for provider in [Provider::Claude, Provider::Codex] {
            for (status, signals) in [
                ("rejected", json!({})),
                ("allowed_warning", json!({"limit_reached":true})),
                ("allowed_warning", json!({"unified_status":"rejected"})),
            ] {
                let (mut account, start, reset) = held(provider);
                report(
                    &mut account,
                    json!({"signals":signals,"windows":[{
                    "name":"7d","used_pct":46,"status":status,"reset_at":reset+Duration::microseconds(3783),
                    "observed_at":start + Duration::seconds(1)}]}),
                    start + Duration::seconds(1),
                );
                assert!(!account.eligible_at(None, start + Duration::seconds(1)));
                assert!(account.quota_cooling.is_some());
            }
        }
    }

    #[test]
    fn r29_same_reset_requires_fresh_matching_complete_window_facts() {
        for provider in [Provider::Claude, Provider::Codex] {
            let (held, start, reset) = held(provider);
            for window in [
                json!({"name":"7d","used_pct":46,"reset_at":reset,"observed_at":start}),
                json!({"name":"7d","used_pct":46,"reset_at":reset,"observed_at":start-Duration::seconds(1)}),
                json!({"name":"7d","used_pct":46,"reset_at":reset}),
                json!({"name":"5h","used_pct":46,"reset_at":reset,"observed_at":start+Duration::seconds(1)}),
                json!({"name":"7d","used_pct":46,"observed_at":start+Duration::seconds(1)}),
                json!({"name":"7d","reset_at":reset,"observed_at":start+Duration::seconds(1)}),
            ] {
                let mut account = held.clone();
                report(
                    &mut account,
                    json!({"windows":[window]}),
                    start + Duration::seconds(1),
                );
                assert_eq!(account, held);
            }
        }
    }

    #[test]
    fn r291_live_reset_jitter_and_inclusive_300_second_band_keep_usage_margin() {
        let live_window = DateTime::parse_from_rfc3339("2026-11-16T06:00:00.503919Z")
            .unwrap()
            .with_timezone(&Utc);
        let live_forecast = DateTime::parse_from_rfc3339("2026-11-16T05:59:59.916538Z")
            .unwrap()
            .with_timezone(&Utc);
        for provider in [Provider::Claude, Provider::Codex] {
            for used in [46.0, 95.0, 97.0] {
                let (held, start, reset) = held(provider);
                assert_ne!(live_window, reset);
                assert_ne!(live_forecast, reset);
                assert_eq!(live_window - reset, Duration::microseconds(3783));
                assert_eq!(reset - live_forecast, Duration::microseconds(583598));
                for observed_reset in [
                    live_window,
                    live_forecast,
                    reset - Duration::seconds(300),
                    reset + Duration::seconds(300),
                ] {
                    let mut account = held.clone();
                    report(
                        &mut account,
                        json!({"windows":[{"name":"7d",
                        "used_pct":used,"status":"allowed_warning",
                        "reset_at":observed_reset,
                        "observed_at":start+Duration::seconds(1)}]}),
                        start + Duration::seconds(1),
                    );
                    assert_eq!(
                        account.health == Health::Ready,
                        used <= 95.0,
                        "{provider:?}/{used}/{observed_reset}"
                    );
                    assert_eq!(account.quota_cooling.is_none(), used <= 95.0);
                }
            }
        }
    }

    #[test]
    fn r29_moved_reset_retains_existing_less_than_100_percent_rule() {
        for provider in [Provider::Claude, Provider::Codex] {
            for shift in [-301, 301] {
                let (mut account, start, reset) = held(provider);
                report(
                    &mut account,
                    json!({"windows":[{"name":"7d","used_pct":97,
                    "reset_at":reset+Duration::seconds(shift),
                    "observed_at":start+Duration::seconds(1)}]}),
                    start + Duration::seconds(1),
                );
                assert_eq!(account.health, Health::Ready);
                assert_eq!(account.quota_cooling, None);
            }
        }
    }
}
