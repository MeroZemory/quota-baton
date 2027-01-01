//! What the app window's page is told: facts of the shared tray and dashboard
//! model as JSON. No IO, no hidden clock, no quota arithmetic of its own, and
//! no provider error text, admin token or organization ID.
use crate::{
    client::reset_credits as credits,
    dashboard_model::{self as model, Clock, DashboardSnapshot, SessionDetail},
    provider_usage,
    state::{DashboardState, EventFilter, Range},
    v2::{self, DisplayState},
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use qb_core::{paid::PaidKeyView, provider_forecast::SubscriptionOutlook, usage_forecast as fc};
use qb_proto::reset_credits::{
    ResetCreditExpiry, ResetCreditInventory, ResetCreditState, ResetCreditStatus,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

use super::ops::LiveSettings;

/// The breaker that keeps conversations where they are (C7.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveGuard {
    pub observed_at: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub forced: bool,
}

pub struct Inputs<'a> {
    pub snapshot: &'a DashboardSnapshot,
    pub clock: &'a Clock,
    pub settings: &'a LiveSettings,
    pub reset_auto: Option<&'a qb_proto::reset_automation::Status>,
    /// Accounts whose last reset redemption has no known result.
    pub reset_unknown: &'a BTreeMap<String, String>,
    pub paid_revision: Option<&'a str>,
    pub keys: &'a [PaidKeyView],
    pub move_guard: Option<&'a MoveGuard>,
}

fn at(t: DateTime<Utc>) -> Value {
    t.to_rfc3339_opts(SecondsFormat::Secs, true).into()
}
fn opt(t: Option<DateTime<Utc>>) -> Value {
    t.map_or(Value::Null, at)
}
fn stamp(t: Option<&str>) -> Value {
    opt(t.and_then(v2::timestamp))
}
fn percent(v: f64) -> Value {
    ((v * 10.).round() / 10.).into()
}
/// Codes only: anything that could be a provider's sentence is dropped.
pub(super) fn code(value: Option<&str>) -> Option<&str> {
    value.filter(|v| {
        !v.is_empty()
            && v.len() <= 64
            && v.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// Accounts in the core's order, Claude first, never re-sorted by usage. Rows
/// the tray folds away get their measured facts back.
fn accounts(snapshot: &DashboardSnapshot, now: DateTime<Utc>) -> Vec<v2::AccountRow> {
    let rows = model::account_rows(&snapshot.accounts);
    let mut result: Vec<v2::AccountRow> = Vec::with_capacity(rows.len());
    for provider in ["claude", "codex"] {
        for raw in &snapshot.accounts.raw.accounts {
            if raw.provider != provider {
                continue;
            }
            if let Some(row) = rows.iter().find(|r| r.paid.is_none() && r.raw.id == raw.id) {
                result.push(if row.excluded_reason.is_some() {
                    v2::detailed_row(row, now)
                } else {
                    (*row).clone()
                });
            }
        }
    }
    result
}

pub fn state(input: &Inputs<'_>) -> Value {
    let Inputs {
        snapshot,
        clock,
        settings,
        ..
    } = input;
    let now = clock.utc();
    let rows = accounts(snapshot, now);
    let known: Vec<&str> = rows.iter().map(|r| r.raw.id.as_str()).collect();
    let usage = provider_usage::project_snapshot(snapshot, clock);
    let auto = input.reset_auto;
    let cost = snapshot.sessions.move_cost.as_ref();
    let supported = settings
        .runtime
        .as_ref()
        .is_some_and(|r| r.pace_reserve_supported);
    let plan = |pace: &qb_core::config::CodexPace| {
        let mut value = json!(pace);
        if !supported {
            value.as_object_mut().unwrap().remove("use_reserve");
        }
        value
    };
    json!({
        "now": at(now),
        "data_at": opt(snapshot.data_at),
        "version": qb_core::BUILD_VERSION,
        "core_version": snapshot.accounts.raw.version,
        "language": settings.language,
        "theme": settings.theme,
        "revision": settings.revision,
        "paid_revision": input.paid_revision,
        "settings": {
            "limit_layout": settings.limit_layout,
            "limit_text": settings.limit_text,
            "private_names": settings.private_names,
            "burst_new_sessions": settings.burst_new_sessions,
            "spread_threshold": settings.spread_threshold,
            "codex_reset_at": settings.codex_reset_at,
            "codex_pace": settings.codex_pace.as_ref().map(plan),
            "claude_reset_at": settings.claude_reset_at,
            "gate_weekly_pct": settings.gate_weekly_pct,
            "gate_weekly_pct_max": settings.gate_weekly_pct_max,
        },
        "runtime": settings.runtime.as_ref().map(|r| json!({
            "burst_new_sessions": r.burst_new_sessions,
            "spread_threshold": r.spread_threshold,
            "codex_reset_at": r.codex_reset_at,
            "pace_grace_secs": r.pace_grace_secs,
            "codex_pace": settings.codex_pace.as_ref().map(|_| plan(&r.codex_pace)),
            "claude_reset_at": r.claude_reset_at,
            "gate_weekly_pct": r.gate_weekly_pct,
        })),
        // Without a core read there is nothing to compare.
        "runtime_mismatch": snapshot.data_at.is_some() && runtime_mismatch(settings, &known, now),
        "providers": snapshot.accounts.summaries.iter()
            .map(|s| provider(s, &rows, &usage, now)).collect::<Vec<_>>(),
        "accounts": rows.iter().map(|r| account(r, input, &known, now)).collect::<Vec<_>>(),
        "keys": keys(input.keys),
        // The key storage could not be read: no keys here does not mean none is on.
        "keys_unreadable": input.paid_revision.is_none(),
        "conversations": conversations(snapshot, clock),
        "conversations_truncated": snapshot.sessions.truncated,
        "reset_auto": auto.map(|s| json!({
            "revision": s.revision,
            "warning": s.warning,
            "blocked_until": stamp(s.blocked_until.as_deref()),
            "events": s.events.iter().map(|e| json!({
                "at": stamp(Some(&e.at)), "account": e.account, "kind": e.kind,
                "expires_at": stamp(e.expires_at.as_deref()),
            })).collect::<Vec<_>>(),
        })),
        "move_guard": input.move_guard.map(|g| json!({
            "observed_at": at(g.observed_at), "until": at(g.until), "forced": g.forced,
        })),
        "move_cost": cost.map(|c| json!({
            "hour_tokens": c.hour.tokens,
            "day_tokens": c.rolling24h.tokens,
            "known": c.rolling24h.known_count,
            "unknown": c.rolling24h.unknown_count,
            "observed_since": opt(c.rolling24h.observed_since),
            "lines": c.lines_at(*clock.now.offset()),
        })),
    })
}

/// Saved settings that the running core has not taken over.
fn runtime_mismatch(settings: &LiveSettings, accounts: &[&str], now: DateTime<Utc>) -> bool {
    settings.runtime.as_ref().is_none_or(|runtime| {
        runtime.burst_new_sessions != settings.burst_new_sessions
            || runtime.spread_threshold != settings.spread_threshold
            || runtime.codex_reset_at != settings.codex_reset_at
            || settings.codex_pace.as_ref().is_some_and(|saved| {
                // 지난 시한은 디스크에 남지만 실행 중인 조절은 꺼진다.
                if saved.until <= now.timestamp() {
                    runtime.codex_pace.mode != qb_core::config::CodexPaceMode::Off
                        && runtime.codex_pace.until > now.timestamp()
                } else {
                    &runtime.codex_pace != saved
                }
            })
            || runtime.claude_reset_at != settings.claude_reset_at
            || runtime.gate_weekly_pct != settings.gate_weekly_pct
            || accounts.iter().any(|id| {
                let expected = settings
                    .accounts
                    .get(*id)
                    .and_then(|a| a.spread_threshold)
                    .unwrap_or(settings.spread_threshold);
                runtime.account_spread_thresholds.get(*id) != Some(&expected)
            })
    })
}

fn state_code(row: &v2::AccountRow) -> &'static str {
    use DisplayState::*;
    match row.state {
        InUse | Drain | Ready if row.raw.reserve_blocked => "reserve",
        Relogin => "relogin",
        LinkStale => "link_stale",
        StoreError => "store_error",
        Payment => "payment",
        Permission => "permission",
        PlanWithoutClaudeCode => "plan_without_claude_code",
        Credits => "credits",
        Paused => "paused",
        Quota => "quota",
        Auth => "auth",
        InUse => "in_use",
        Drain => "drain",
        Ready => "ready",
        Disabled => "disabled",
    }
}

fn account(row: &v2::AccountRow, input: &Inputs<'_>, known: &[&str], now: DateTime<Utc>) -> Value {
    let a = &row.raw;
    let forecast = v2::account_forecast(a, now);
    let reserve_end = input
        .snapshot
        .data_at
        .filter(|_| input.snapshot.connection.core_ok)
        .and_then(|_| a.pace_reserve_until(now));
    let relogin = a.health.kind == "needs_relogin";
    let limited = |w: &v2::WindowMetric| {
        if (v2::quota(a)
            && a.quota_cooling
                .as_ref()
                .is_some_and(|q| q.window == w.raw.name))
            || w.raw.used_pct.is_some_and(|used| used >= 100.)
        {
            Some("quota")
        } else if v2::at_reserve(a, w) {
            Some("reserve")
        } else {
            None
        }
    };
    let state = state_code(row);
    let until = match state {
        // Every window at its reserve has to reset before requests resume.
        "reserve" => v2::reserve_until(row),
        "quota" => a
            .quota_cooling
            .as_ref()
            .and_then(|q| q.reset_at.as_deref())
            .or(a.health.until.as_deref())
            .and_then(v2::timestamp),
        _ if v2::account_cooling(a) => a.health.until.as_deref().and_then(v2::timestamp),
        _ => None,
    };
    let next = a
        .extra
        .get("quota_notice")
        .and_then(|n| n.get("next_account"))
        .and_then(Value::as_str)
        .filter(|id| known.contains(id));
    let runtime = input.settings.runtime.as_ref();
    let reset_open = v2::reset_credit_account_refusal(a);
    let subscription = match &a.subscription {
        Some(qb_proto::AdminSubscription::Claude { created_at }) => {
            json!({"kind": "since", "at": stamp(Some(created_at))})
        }
        Some(qb_proto::AdminSubscription::Codex {
            active_until: Some(until),
            last_checked,
            ..
        }) => {
            json!({"kind": "until", "at": stamp(Some(until)), "checked_at": stamp(last_checked.as_deref())})
        }
        _ => Value::Null,
    };
    let mut detail = json!({
        "id": a.id,
        "provider": a.provider,
        "name": {
            "main": row.name_parts.main,
            "tag": row.name_parts.tag,
            "full": row.name,
            "email": a.email.as_deref().filter(|e| !e.trim().is_empty()).map(model::clean),
        },
        "plan": row.plan,
        "subscription": subscription,
        "notes": v2::subscription_lines(a, now.with_timezone(&chrono::Local).fixed_offset()),
        "outside_used": a.outside_used,
        "pool_eligible": a.pool_eligible,
        "state": state,
        "state_text": row.chip.as_ref().map(|c| &c.text),
        "state_until": opt(until),
        "next_account": next,
        "windows": row.windows.iter().filter(|w| w.account_scoped || w.remaining.is_some()).map(|w| {
            let pending = w.reset_pending();
            let f = forecast.windows.iter().find(|f| !pending && f.name == w.raw.name);
            json!({
                "name": w.raw.name,
                "label": w.label,
                "scope": if w.account_scoped { "account" } else { "model" },
                "remaining_pct": w.remaining,
                "below_one_pct": v2::below_one_percent(w),
                "reset_at": opt(w.reset),
                "reset_pending": pending,
                "observed_at": if pending { Value::Null } else { stamp(w.raw.observed_at.as_deref().or(a.observed_at.as_deref())) },
                "stale": pending || relogin || w.remaining.is_none(),
                "pace_pct": w.pace_remaining(now).map(|v| percent(f64::from(v) * 100.)),
                "expiry_marks": marks(row, w, now),
                "goal_pct": w.goal.as_ref().map(|g| percent(f64::from(g.fraction) * 100.)),
                "goal_tooltip": w.goal.as_ref().map(|g| &g.tooltip),
                "reserve_pct": if reserve_end.is_some() { v2::reserve_floor(a, w).unwrap_or(0) }
                    else { v2::saved_reserve(a, w) },
                "reserve_field": v2::reserve_field(w),
                "limited": if w.account_scoped { limited(w) } else { w.model_limited.then_some("quota") },
                "forecast": f.map(window_forecast),
                "pace": f.and_then(|f| pace_sample(&w.raw, f, a.usage_forecast.as_ref()?.as_of)),
            })
        }).collect::<Vec<_>>(),
        "model_limits": model_limit(a),
        "forecast_lines": row.forecast_lines,
        "forecast_tooltip": row.forecast_tooltip,
        "forecast_warning": row.forecast_warning,
        "user_state": a.user_state,
        "drain": a.drain,
        "quota_policy": input.settings.accounts.get(&a.id).and_then(|s|s.quota_policy),
        "capacity_tokens":a.placement_capacity_tokens,
        "reserve_status": input.snapshot.data_at.filter(|_| input.snapshot.connection.core_ok).and_then(|_|v2::reserve_status::app(a)),
        "reserve_5h": a.reserve_5h,
        "reserve_7d": a.reserve_7d,
        "spread_threshold": input.settings.accounts.get(&a.id).and_then(|s| s.spread_threshold),
        "effective_spread_threshold": runtime
            .and_then(|r| r.account_spread_thresholds.get(&a.id)),
        "active_conversations": a.active_sessions,
        "bound_conversations": a.bound_sessions,
        "waiting_requests": a.pacing.waiting,
        "pacing_until": stamp(a.pacing.backoff_until.as_deref()),
        "credits": (a.provider == "codex").then(|| json!({
            "has_credits": a.credits.as_ref().and_then(|c| c.has_credits),
            "balance": a.credits.as_ref().and_then(|c| c.balance.as_ref()),
            "unlimited": a.credits.as_ref().and_then(|c| c.unlimited),
            "per_hour": a.recent_credits_per_hour,
            "allowed": a.allow_credits,
            "in_use": v2::actual_credits(a),
            "protected": v2::credit_protected(a),
            "guard": !a.allow_credits && v2::has_available_credits(a),
        })),
        "reset": reset(a, input, now, reset_open),
        "login": {
            "ok": !relogin,
            "reason": relogin.then(|| code(a.health.reason.as_deref())).flatten(),
            "expires_at": stamp(a.token_expires_at.as_deref()),
            "last_refresh_at": stamp(a.extra.get("last_refresh_at").and_then(Value::as_str)),
            "attention": a.refresh_attention,
            "source": login_source(&a.source),
        },
        "can": {
            "refresh_usage": row.menu.show_refresh_usage,
            "release_hold": row.menu.show_release_hold,
            "relogin": row.menu.show_relogin,
            "refresh_token": row.menu.show_refresh_token,
            "reset": reset_open.is_none()
                && matches!(a.provider.as_str(), "claude" | "codex")
                && !(a.provider == "codex"
                    && a.reset_credits.as_ref().is_some_and(|i| i.available_count == Some(0))),
            "delete": true,
        },
    });
    detail["pace_uses_reserve"] = json!(reserve_end.is_some());
    detail["pace_reserve_until"] = json!(reserve_end.map(|at| at.timestamp()));
    if a.provider == "codex"
        && input.settings.codex_speed.is_some()
        && let Some(runtime) = runtime
    {
        detail["speed_supported"] = json!(true);
        detail["speed"] = json!(runtime.codex_speed.get(&a.id));
    }
    if a.provider == "codex"
        && input.settings.codex_pace.is_some()
        && let Some(runtime) = runtime
    {
        let status = runtime.codex_pace_status.get(&a.id).map(String::as_str);
        detail["pace_status"] = json!(code(status));
        // 0은 리셋권 마감을 확인할 수 없는 경우다. 별도 마감이 없는 계정은 null이다.
        detail["pace_deadline"] = json!(runtime.codex_pace_deadlines.get(&a.id));
    }
    detail
}

fn marks(row: &v2::AccountRow, w: &v2::WindowMetric, now: DateTime<Utc>) -> Vec<Value> {
    row.credit_paces(w, now)
        .iter()
        .map(|p| json!({"pct": percent(f64::from(p.fraction) * 100.), "tooltip": p.tooltip}))
        .collect()
}

// 주간 예측의 대표값은 회차 평균이다. 통합 속도에는 같은 관측의 최근 표본을 따로 준다.
fn pace_sample(w: &v2::Window, f: &fc::WindowUsageForecast, as_of: DateTime<Utc>) -> Option<Value> {
    if f.awaiting_usage
        || w.observed_at.as_deref().and_then(v2::timestamp)? != f.observed_at
        || (w.reset_at.as_deref().and_then(v2::timestamp)? - f.reset_at?).abs()
            > Duration::seconds(1)
        || w.used_pct? != f.used_pct
        || f.observed_at > as_of
    {
        return None;
    }
    Some(json!({
        "as_of": at(as_of),
        "recent_start": opt(f.recent_span_start),
        "recent_rate": f.recent_pct_per_hour,
        "recent_changing": f.secondary_recent.as_ref().map_or(f.changing, |r| r.changing),
        "average_rate": f.average_pct_per_hour,
        "truncated": f.truncated,
    }))
}

#[test]
fn weekly_pace_keeps_recent_changes_separate_and_rejects_mixed_samples() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let reset = now + Duration::days(2);
    let start = now - Duration::minutes(30);
    let mut raw = v2::Window {
        name: "7d".into(),
        observed_at: Some(now.to_rfc3339()),
        reset_at: Some(reset.to_rfc3339()),
        used_pct: Some(22.0),
        ..Default::default()
    };
    let f = fc::WindowUsageForecast {
        name: raw.name.clone(),
        window_seconds: 604800,
        observed_at: now,
        used_pct: 22.0,
        reset_at: Some(reset),
        awaiting_usage: false,
        recent_pct_per_hour: Some(4.0),
        average_pct_per_hour: Some(0.2),
        recent_span_start: Some(start),
        measurement_start: Some(now - Duration::days(5)),
        basis: Some(fc::ForecastBasis::Average),
        exhaustion_at: None,
        seconds_to_exhaustion: None,
        outcome: fc::ForecastOutcome::NoExhaustionBeforeReset,
        changing: true,
        secondary_recent: Some(fc::UsageProjection {
            pct_per_hour: 4.0,
            measurement_start: start,
            exhaustion_at: None,
            seconds_to_exhaustion: None,
            outcome: fc::ForecastOutcome::NoFiniteForecast,
            changing: false,
        }),
        truncated: false,
    };
    let sample = pace_sample(&raw, &f, now).unwrap();
    assert_eq!(window_forecast(&f)["pct_per_hour"], 0.2);
    assert_eq!(sample["recent_rate"], 4.0);
    assert_eq!(sample["recent_changing"], false);
    raw.reset_at = Some((reset + Duration::seconds(1)).to_rfc3339());
    assert!(pace_sample(&raw, &f, now).is_some());
    raw.reset_at = Some((reset + Duration::seconds(2)).to_rfc3339());
    assert!(pace_sample(&raw, &f, now).is_none());
    raw.reset_at = Some(reset.to_rfc3339());
    raw.used_pct = Some(23.0);
    assert!(pace_sample(&raw, &f, now).is_none());
    raw.used_pct = Some(22.0);
    raw.observed_at = Some(start.to_rfc3339());
    assert!(pace_sample(&raw, &f, now).is_none());
}

fn window_forecast(f: &fc::WindowUsageForecast) -> Value {
    use fc::{ForecastBasis, ForecastOutcome::*};
    json!({
        "outcome": match f.outcome {
            Exhaustion => "runs_out",
            Exhausted => "out",
            NoExhaustionBeforeReset | NoFiniteForecast => "lasts",
            Measuring | ResetPending => "measuring",
        },
        "exhaustion_at": opt(f.exhaustion_at),
        "pct_per_hour": match f.basis {
            Some(ForecastBasis::Recent) => f.recent_pct_per_hour,
            Some(ForecastBasis::Average) => f.average_pct_per_hour,
            None => None,
        },
        "basis": match f.basis {
            Some(ForecastBasis::Recent) => Some("recent"),
            Some(ForecastBasis::Average) => Some("average"),
            None => None,
        },
        "changing": f.changing,
    })
}

fn model_limit(a: &v2::Account) -> Vec<Value> {
    let scope = a.health.scope.as_deref().unwrap_or_default();
    if a.health.kind != "cooling" || matches!(scope, "" | "account") {
        return vec![];
    }
    let name = scope.strip_prefix("model:").unwrap_or(scope);
    vec![json!({"model": model::clean(name), "until": stamp(a.health.until.as_deref())})]
}

fn login_source(source: &v2::Source) -> Option<&'static str> {
    if source.linked() {
        return Some("linked");
    }
    let kind = match source {
        v2::Source::Object(s) => s.kind.as_str(),
        v2::Source::Legacy(s) => s.as_str(),
        v2::Source::Other(_) => return None,
    };
    match kind {
        "oauth" => Some("oauth"),
        "takeover" | "cpa" => Some("takeover"),
        _ => None,
    }
}

fn expiry(e: &ResetCreditExpiry) -> Value {
    match e {
        ResetCreditExpiry::At { at } => stamp(Some(at)),
        _ => Value::Null,
    }
}

fn reset(
    a: &v2::Account,
    input: &Inputs<'_>,
    now: DateTime<Utc>,
    account_refusal: Option<&'static str>,
) -> Value {
    if !matches!(a.provider.as_str(), "claude" | "codex") {
        return Value::Null;
    }
    let default = ResetCreditInventory::default();
    let inv = a.reset_credits.as_ref().unwrap_or(&default);
    let line = credits::inventory_line(&a.provider, a.reset_credits.as_ref(), now);
    let grants: Vec<_> = match &inv.claude {
        Some(claude) => claude
            .grants
            .iter()
            .map(|g| {
                json!({
                    "id": g.id,
                    "label": credits::claude_label(g),
                    "detail": credits::claude_choice_detail(inv, g),
                    "expires_at": stamp(g.ends_at.as_deref()),
                    "usable": claude.eligible && g.usable_now,
                    "left": g.resets_left,
                })
            })
            .collect(),
        None => inv
            .grants
            .iter()
            .filter(|g| g.status == ResetCreditStatus::Available)
            .map(|g| {
                json!({
                    "id": g.id,
                    "label": crate::i18n::static_text("리셋권"),
                    "detail": null,
                    "expires_at": expiry(&g.expires_at),
                    "usable": line.can_use,
                    "left": 1,
                })
            })
            .collect(),
    };
    let auto = input.reset_auto.and_then(|s| {
        s.accounts.iter().find(|r| r.id == a.id).map(|r| {
            json!({
                "enabled": r.enabled, "allowed": r.allowed, "binding": r.binding,
                "expires_at": stamp(r.expires_at.as_deref()),
            })
        })
    });
    json!({
        "state": match inv.state {
            ResetCreditState::Unknown => "unknown",
            ResetCreditState::Unsupported => "unsupported",
            ResetCreditState::Fresh => "fresh",
            ResetCreditState::Stale => "stale",
        },
        "observed_at": stamp(inv.observed_at.as_deref()),
        "count": inv.available_count,
        "grants": grants,
        "text": line.text,
        "tooltip": line.tooltip,
        "refusal": account_refusal.map(str::to_owned)
            .or_else(|| a.reset_credits.as_ref()?.refusal.map(credits::refusal_text)),
        // The last use has no known result; nothing more is spent until a refresh settles it.
        "unknown": input.reset_unknown.contains_key(&a.id),
        "auto": auto,
    })
}

fn provider(
    s: &v2::Summary,
    rows: &[v2::AccountRow],
    usage: &[provider_usage::Projection],
    now: DateTime<Utc>,
) -> Value {
    let outlook = s.outlook.as_ref();
    let next_out = outlook.and_then(|o| match &o.subscription {
        SubscriptionOutlook::Next(n) => {
            let window = rows
                .iter()
                .find(|r| r.raw.id == n.account.id)
                .and_then(|r| {
                    v2::summary_forecast(&r.raw, now)
                        .windows
                        .into_iter()
                        .find(|w| w.exhaustion_at == Some(n.at))
                })
                .map(|w| w.name);
            Some(json!({
                "account": n.account.id, "at": at(n.at), "reset_at": at(n.reset_at),
                "window": window,
            }))
        }
        _ => None,
    });
    let back = outlook.and_then(|o| o.earliest_recovery).map(|t| {
        let account = rows
            .iter()
            .find(|r| r.raw.provider == s.provider && v2::back_at(r) == Some(t));
        json!({"account": account.map(|r| &r.raw.id), "at": at(t)})
    });
    json!({
        "provider": s.provider,
        "verdict": match s.verdict {
            v2::Verdict::NoAccounts => "none",
            v2::Verdict::Off => "off",
            v2::Verdict::Available => "available",
            v2::Verdict::Credits => "credits",
            v2::Verdict::Unavailable => "unavailable",
            v2::Verdict::Unknown => "unknown",
        },
        "usable": s.eligible,
        "total": rows.iter().filter(|r| r.raw.provider == s.provider).count(),
        "todo": s.todo,
        "next_out": next_out,
        "earliest_back": back,
        "measured": outlook.map(|o| o.coverage.measured),
        "measurable": outlook.map(|o| o.coverage.total),
        "detail": s.detail,
        "forecast_line": s.forecast_line,
        "usage": usage.iter()
            .find(|p| matches!(
                (p.provider, s.provider.as_str()),
                (provider_usage::Provider::Claude, "claude") | (provider_usage::Provider::Codex, "codex")
            ))
            .map(projection),
    })
}

/// A step keeps both of its sides; otherwise points closer than a chart pixel
/// are dropped so that 30 accounts stay a small message.
#[derive(Default)]
struct Line {
    points: Vec<Value>,
    last: Option<(DateTime<Utc>, Option<f64>)>,
}
impl Line {
    fn accepts(&self, t: DateTime<Utc>, v: Option<f64>, keep: bool) -> bool {
        if let Some((seen, old)) = self.last {
            let same = old.is_none() == v.is_none();
            let near = match (old, v) {
                (Some(a), Some(b)) => (a - b).abs() < 0.5,
                _ => same,
            };
            if !keep && same && near && t - seen < Self::APART {
                return false;
            }
            if (seen, old) == (t, v) {
                return false;
            }
        }
        true
    }
    const APART: Duration = Duration::seconds(90);
    fn push(&mut self, t: DateTime<Utc>, v: Option<f64>, keep: bool) {
        if !self.accepts(t, v, keep) {
            return;
        }
        self.last = Some((t, v));
        self.points
            .push(json!([at(t), v.map(|v| (v * 100.).round() / 100.)]));
    }
}

// 트레이와 앱에서 같은 기준점과 같은 간격의 표본으로 속도를 구한다.
pub(crate) fn pace_history(mut history: model::UsageHistory, clock: &Clock) -> model::UsageHistory {
    let (from, _) = model::usage_domain(clock);
    for a in &mut history.accounts {
        a.truncated |= a.windows.iter().any(|w| w.truncated);
        for w in &mut a.windows {
            let points = model::normalized_remaining(w, from, clock.utc());
            let mut line = Line::default();
            let last = points.len().saturating_sub(1);
            w.points = points
                .into_iter()
                .enumerate()
                .filter_map(|(i, (t, v))| {
                    if !line.accepts(t, v, i == last) {
                        return None;
                    }
                    line.last = Some((t, v));
                    Some((t, v.map(|v| 100.0 - (v * 100.).round() / 100.)))
                })
                .collect();
        }
    }
    history
}

fn projection(p: &provider_usage::Projection) -> Value {
    let (mut left, mut pace) = (Line::default(), Line::default());
    let last = p.knots.len().saturating_sub(1);
    let gap_edges: std::collections::BTreeSet<_> = p
        .observation_gaps
        .iter()
        .flat_map(|&(start, end)| [start, end])
        .collect();
    for (i, k) in p.knots.iter().enumerate() {
        let edge = i == 0 || i == last || gap_edges.contains(&k.at);
        let step = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() > 1e-6,
            (a, b) => a.is_none() != b.is_none(),
        };
        for (line, a, b, draw) in [
            (
                &mut left,
                k.left.remaining.value,
                k.right.remaining.value,
                k.at <= p.now,
            ),
            (&mut pace, k.left.pace.value, k.right.pace.value, true),
        ] {
            if !draw {
                continue;
            }
            if step(a, b) && i > 0 {
                line.push(k.at, a, true);
                // Past the present, the measured line simply ends.
                if k.at < p.to {
                    line.push(k.at, b, true);
                }
            } else {
                line.push(k.at, b.or(a), edge || k.at == p.now);
            }
        }
    }
    json!({
        "from": at(p.from), "to": at(p.to),
        "points": left.points,
        "observation_gaps": p.observation_gaps.iter().map(|&(start,end)| [at(start),at(end)]).collect::<Vec<_>>(),
        "pace": pace.points,
        "total": p.cohort,
        "left": p.current.remaining.value,
        "gap": p.verdict.map(|v| v.difference),
        "measured": p.current.remaining.known,
        "weekly": p.weekly,
        "free_30_day": p.free_30_day,
        "truncated": p.history_truncated,
        "excluded": {
            "paused": p.excluded_paused, "off": p.excluded_disabled, "other": p.excluded_other,
        },
    })
}

fn keys(all: &[PaidKeyView]) -> Vec<Value> {
    let mut names = v2::key_names(all);
    all.iter()
        .map(|key| {
            let same_org = |peer: &&PaidKeyView| {
                key.organization.is_some() && peer.organization == key.organization
            };
            let name = names.remove(&key.id).unwrap_or_default();
            json!({
                "id": key.id,
                "label": key.label,
                "name": {"main": name.main, "tag": name.tag, "full": name.full()},
                "enabled": key.enabled,
                "verified": key.organization.is_some(),
                "effective_daily": all.iter().filter(same_org)
                    .filter_map(|k| k.caps.map(|c| c.daily)).min(),
                "effective_total": all.iter().filter(same_org)
                    .filter_map(|k| k.caps.and_then(|c| c.total)).min(),
                "shared_active": all.iter().filter(same_org)
                    .any(|k| k.id != key.id && k.enabled),
                "quarantined": key.quarantined,
                "in_flight": key.in_flight,
                "daily_spent": key.daily_spent,
                "total_spent": key.total_spent,
                "caps": key.caps,
            })
        })
        .collect()
}

fn conversations(snapshot: &DashboardSnapshot, clock: &Clock) -> Vec<Value> {
    let mut state = DashboardState::default();
    state.refresh_session_actions(&snapshot.sessions.sessions, true);
    snapshot
        .sessions
        .sessions
        .iter()
        .filter(|s| model::hash(&s.id).is_some())
        .map(|s| {
            let row = model::session_row(s, &snapshot.accounts, clock, &state);
            let routing = row.routing.as_ref();
            let urgent = routing.map(|r| r.urgent());
            let waiting = if let Some(w) = &row.quota_wait {
                json!({"kind": "quota", "until": at(w.reset_at), "count": w.waiting})
            } else if let Some(p) = s
                .pacing_wait
                .as_ref()
                .filter(|p| p.waiting.unwrap_or(0) > 0)
            {
                json!({"kind": "rate", "until": null, "since": opt(p.since), "count": p.waiting})
            } else {
                Value::Null
            };
            json!({
                "id": s.id,
                "short_id": row.short_id,
                "provider": s.provider,
                "account": s.account,
                "label": row.label,
                "label_source": row.label_source,
                "client": row.client,
                "model": s.model.as_deref().map(model::clean).filter(|m| !m.is_empty()),
                "started_at": opt(s.first_seen_at),
                "last_used_at": opt(s.last_used_at),
                "active": s.active,
                "inflight": row.inflight.then(|| json!({
                    "requests": s.inflight.requests.unwrap_or(1).max(1),
                    "since": opt(s.inflight.oldest_started_at),
                })),
                "inflight_known": s.inflight_known,
                "requests_today": row.request_count,
                "failures_today": s.failures_today.filter(|_| s.counters_complete),
                "counters_complete": s.counters_complete,
                "waiting": waiting,
                "waiting_known": s.quota_wait_known,
                "moves_today": s.moves_known.then(|| s.moves_today.iter()
                    .filter(|m| m.at.is_some_and(|t| t >= clock.day_start && t < clock.day_end))
                    .count()),
                "action_id": routing.filter(|_| row.urgency_enabled).map(|r| &r.action_id),
                "mode": routing.map(|r| &r.mode),
                "urgent": urgent,
                "can_move": row.urgency_enabled && row.quota_wait.is_some() && s.quota_wait_known
                    && routing.is_some_and(|r| r.mode != "strict" && !r.urgent()),
                "subagents_today": s.subagents_today.filter(|_| s.subagents_known),
                "outside_git": s.provider == "codex" && s.outside_git == Some(true),
                "memo": row.memo,
            })
        })
        .collect()
}

/// Remaining percent of every account over the shared chart range.
pub fn history(snapshot: &DashboardSnapshot, clock: &Clock) -> Value {
    let (from, to) = model::usage_domain(clock);
    let accounts: Vec<Value> = model::usage_tiles(snapshot, clock)
        .into_iter()
        .filter(|t| matches!(t.provider.as_str(), "claude" | "codex"))
        .map(|t| {
            let windows: Vec<_> = t
                .series
                .iter()
                .map(|s| {
                    let mut line = Line::default();
                    let last = s.points.len().saturating_sub(1);
                    for (i, (when, left)) in s.points.iter().enumerate() {
                        line.push(*when, *left, i == last);
                    }
                    let forecast =
                        t.projections
                            .iter()
                            .find(|p| p.raw_name == s.raw_name)
                            .map(|p| {
                                p.points
                                    .map(|(when, left)| json!([at(when), percent(left)]))
                            });
                    json!({
                        "name": s.raw_name,
                        "label": s.name,
                        "points": line.points,
                        "resets": s.resets.iter().chain(&s.future_resets)
                            .filter(|t| **t <= to).map(|t| at(*t)).collect::<Vec<_>>(),
                        "forecast": forecast,
                    })
                })
                .collect();
            let spans: Vec<_> = t
                .credits_spans
                .iter()
                .map(|(a, b)| json!([at(*a), at(*b)]))
                .collect();
            json!({
                "account": t.id, "windows": windows, "credits_spans": spans,
                "truncated": t.truncated,
            })
        })
        .collect();
    json!({
        "from": at(from), "to": at(to),
        "accounts": accounts, "truncated": snapshot.usage.truncated,
    })
}

fn category(filter: EventFilter) -> &'static str {
    match filter {
        EventFilter::Notable => "notable",
        EventFilter::Tasks => "tasks",
        EventFilter::Moves => "moves",
        EventFilter::Pacing => "pacing",
        EventFilter::Credits => "credits",
        EventFilter::Tokens => "tokens",
        EventFilter::All => "all",
    }
}

/// An icon hint; the words come from the shared event model.
fn event_tag(kind: &str) -> &'static str {
    match kind {
        "quota_reached" => "limit",
        "quota_reset" => "reset",
        "credits_started" | "credits_stopped" => "credits",
        "move" => "move",
        "rate_hold" | "burst" | "overload_detected" => "rate",
        "token_refresh" | "linked_reload" | "login" => "token",
        "needs_relogin"
        | "link_stale"
        | "payment"
        | "permission"
        | "store_error"
        | "plan_without_claude_code" => "task",
        _ => "settings",
    }
}

pub fn activity(snapshot: &DashboardSnapshot, clock: &Clock, days: u8) -> Value {
    let mut state = DashboardState {
        event_filter: EventFilter::All,
        event_days: days,
        range: Range::All,
        ..Default::default()
    };
    let view = model::project(snapshot, &mut state, clock);
    let rows: Vec<_> = view
        .events
        .iter()
        .map(|e| {
            json!({
                "at": opt(e.at),
                "kind": e.kind,
                "category": if EventFilter::Tokens.matches(e) { "tokens" } else { category(e.category) },
                "notable": e.notable,
                "tag": event_tag(&e.kind),
                "tag_label": e.tag,
                "title": e.title,
                "body": e.body,
                "account": e.account,
                "conversation": e.session,
                "conversation_label": e.session_label,
                "moved": e.moved_sessions.iter()
                    .map(|(id, label)| json!({"conversation": id, "label": label}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let counts: Map<String, Value> = view
        .event_counts
        .iter()
        .map(|(f, n)| (category(*f).to_owned(), (*n).into()))
        .collect();
    json!({"rows": rows, "counts": counts, "truncated": snapshot.activity_truncated})
}

pub fn conversation(snapshot: &DashboardSnapshot, clock: &Clock, detail: &SessionDetail) -> Value {
    let state = DashboardState::default();
    let d = model::detail_view(detail, &snapshot.accounts, clock, false, &state);
    json!({
        "id": d.id, "title": d.title, "subtitle": d.subtitle, "raw_prefix": d.raw_prefix,
        "status": d.status, "account_status": d.account_status, "facts": d.facts,
        "timeline": model::placements_today(detail, clock).into_iter().map(|p| json!({
            "at": opt(p.at), "account": p.account, "from": p.from,
            "reason": model::placement_reason(p),
            "cache": model::cache_sentence(p.next_turn_cache.as_deref()),
        })).collect::<Vec<_>>(),
        "requests": model::newest_requests(detail).into_iter().map(|r| json!({
            "at": opt(r.ts),
            "outcome": model::outcome(r, &snapshot.accounts),
            "failed": matches!(r.outcome.as_str(), "relayed_rate_429" | "relayed_rate429" | "network_error" | "upstream_error"),
            "first_reply_ms": r.ttfb_ms, "duration_ms": r.dur_ms,
        })).collect::<Vec<_>>(),
    })
}
