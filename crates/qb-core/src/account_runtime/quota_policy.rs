//! 요청을 배정할 때만 적용한다. 저장된 하한이나 계정 상태는 바꾸지 않는다.
use super::*;
use crate::usage_forecast::AccountUsageForecast;

fn slow_window(w: &Value, forecast: &AccountUsageForecast, now: DateTime<Utc>, floor: u8) -> bool {
    let time = |field: &str| w[field].as_str()?.parse::<DateTime<Utc>>().ok();
    let (Some(name), Some(observed), Some(reset), Some(used)) = (
        w["name"].as_str(),
        time("observed_at"),
        time("reset_at"),
        w["used_pct"].as_f64(),
    ) else {
        return false;
    };
    let remaining = 100.0 - used;
    if !(1..100).contains(&floor)
        || remaining > f64::from(floor)
        || remaining <= 1.0
        || reset <= now
        || observed > now
        || now - observed > chrono::Duration::minutes(5)
        || forecast.truncated
    {
        return false;
    }
    let Some(f) = forecast.windows.iter().find(|f| f.name == name) else {
        return false;
    };
    if f.observed_at != observed
        || f.reset_at != Some(reset)
        || f.used_pct != used
        || f.awaiting_usage
        || f.secondary_recent
            .as_ref()
            .map_or(f.changing, |recent| recent.changing)
        || f.truncated
    {
        return false;
    }
    let (Some(recent), Some(average)) = (f.recent_pct_per_hour, f.average_pct_per_hour) else {
        return false;
    };
    // 빠른 쪽의 두 배로 늘어도 1%p 이상 남아야 한다. 정체 구간은 속도 근거가 아니다.
    recent.is_finite()
        && average.is_finite()
        && recent > 0.0
        && average > 0.0
        && recent.max(average) * 2.0 * (reset - observed).num_milliseconds() as f64 / 3_600_000.0
            + 1.0
            < remaining
}

/// 일반 유연 정책에 따른 전송 허용은 자동 가속 권한을 주지 않는다.
/// 두 판단이 공유하는 것은 사용자가 명시적으로 허용한 예약분뿐이다.
pub(crate) fn include_reserve(
    store: &AccountStore,
    obs: &Observability,
    a: &mut Account,
    snapshot: Option<&Value>,
    now: DateTime<Utc>,
) -> Option<i64> {
    if a.provider != Provider::Codex
        || !a.eligible_at(None, now)
        || a.quota_cooling.is_some()
        || a.reserve_5h == 100
        || a.reserve_7d == 100
        || !(1..100).contains(&a.reserve_5h) && !(1..100).contains(&a.reserve_7d)
    {
        return None;
    }
    let plan = store.codex_pace();
    let end = obs
        .pace
        .reserve_until(&a.id, &plan, snapshot?, now, store.quota_policy(&a.id))?;
    for floor in [&mut a.reserve_5h, &mut a.reserve_7d] {
        if *floor < 100 {
            *floor = 0;
        }
    }
    Some(end)
}

pub(crate) fn project(
    store: &AccountStore,
    obs: &Observability,
    a: &mut Account,
    snapshot: Option<&Value>,
    now: DateTime<Utc>,
) {
    project_at(store, obs, a, snapshot, now, true, |id| {
        obs.dashboard().try_count_change(id)
    })
}

pub(crate) fn project_at(
    store: &AccountStore,
    obs: &Observability,
    a: &mut Account,
    snapshot: Option<&Value>,
    now: DateTime<Utc>,
    already_assigned: bool,
    change: impl FnOnce(&str) -> Result<crate::bindings::CountChange, ()>,
) {
    if a.reserve_5h == 0 && a.reserve_7d == 0 {
        return;
    }
    include_reserve(store, obs, a, snapshot, now);
    let p = store.quota_policy(&a.id);
    if !p.soft_5h && !p.soft_7d {
        return;
    }
    let Some(windows) = snapshot.and_then(|s| s["windows"].as_array()) else {
        return;
    };
    let Ok(changed) = change(&a.id) else {
        return;
    };
    for (weekly, enabled, floor) in [
        (false, p.soft_5h, &mut a.reserve_5h),
        (true, p.soft_7d, &mut a.reserve_7d),
    ] {
        if !enabled {
            continue;
        }
        if relaxed_at(a.provider, windows, weekly, *floor, now, |at| {
            let change = changed.for_observation(at, already_assigned).ok()?;
            obs.dashboard()
                .try_placement_usage_forecast(&a.id, at, change)
        })
        .is_some()
        {
            *floor = 0;
        }
    }
}

// 새 관측 없이 시간이 흐른 것만으로 속도가 낮아지지 않게 한다.
fn relaxed_at(
    provider: Provider,
    windows: &[Value],
    weekly: bool,
    floor: u8,
    now: DateTime<Utc>,
    forecast: impl FnOnce(DateTime<Utc>) -> Option<AccountUsageForecast>,
) -> Option<DateTime<Utc>> {
    let mut matching = windows
        .iter()
        .filter(|w| crate::bindings::account_window(provider, w) == Some(weekly));
    let w = matching.next()?;
    let at = w["observed_at"].as_str()?.parse::<DateTime<Utc>>().ok()?;
    if matching.next().is_some() || at > now || now - at > chrono::Duration::minutes(5) {
        return None;
    }
    slow_window(w, &forecast(at)?, now, floor).then_some(at)
}

fn reserve_status(
    a: &Account,
    quota: &Value,
    now: DateTime<Utc>,
    policy: crate::config::QuotaPolicy,
    inflight: u64,
    forecast: impl Fn(DateTime<Utc>) -> Option<AccountUsageForecast>,
    new_possible: impl Fn(DateTime<Utc>) -> bool,
) -> qb_proto::AdminReserveStatus {
    let window = |weekly, flexible: bool| {
        let floor = if weekly { a.reserve_7d } else { a.reserve_5h };
        if floor == 0 {
            return None;
        }
        let mut single = a.clone();
        if weekly {
            single.reserve_5h = 0;
        } else {
            single.reserve_7d = 0;
        }
        let cause = single
            .reserve_block(Some(quota), now)
            .map(|b| b.cause.as_str().to_owned());
        let relaxed = if flexible && cause.is_some() {
            quota["windows"]
                .as_array()
                .and_then(|windows| relaxed_at(a.provider, windows, weekly, floor, now, &forecast))
        } else {
            None
        };
        Some(qb_proto::AdminReserveWindow {
            flexible,
            assigned_allowed: cause.is_none() || relaxed.is_some(),
            new_allowed: cause.is_none() || relaxed.is_some_and(&new_possible),
            cause,
        })
    };
    qb_proto::AdminReserveStatus {
        pace_uses_reserve: false,
        pace_reserve_until: None,
        short: window(false, policy.soft_5h),
        weekly: window(true, policy.soft_7d),
        inflight,
    }
}

impl AccountRuntime {
    pub(super) fn admin_reserve_status(
        &self,
        a: &Account,
        quota: &Value,
        now: DateTime<Utc>,
    ) -> (Account, qb_proto::AdminReserveStatus) {
        // 수동 해제 전의 관측은 원본 게이지에 남지만 배정 판단에서는 제외된다.
        let filtered = (a.reserve_5h > 0 || a.reserve_7d > 0)
            .then(|| self.selection_quota(a, Some(quota.clone())))
            .flatten();
        let quota = filtered.as_ref().unwrap_or(quota);
        let policy = self.store.quota_policy(&a.id);
        let changed = (policy.soft_5h || policy.soft_7d)
            .then(|| self.obs.dashboard().try_count_change(&a.id).ok())
            .flatten();
        // 새 배정이 가능하면 재검사와 변경 시각이 같다. 관측 뒤 한 건만
        // 추가됐으면 재검사에서만 그 직전 시각으로 예측을 읽을 수 있다.
        let mut effective = a.clone();
        let included = include_reserve(&self.store, &self.obs, &mut effective, Some(quota), now);
        let mut status = reserve_status(
            &effective,
            quota,
            now,
            policy,
            self.inflight_count(&a.id) as u64,
            |at| {
                let change = changed?.for_observation(at, true).ok()?;
                self.obs
                    .dashboard()
                    .try_placement_usage_forecast(&a.id, at, change)
            },
            |at| changed.is_some_and(|c| c.for_observation(at, false).is_ok()),
        );
        status.pace_uses_reserve = included.is_some();
        status.pace_reserve_until = included;
        for (window, floor) in [
            (&status.short, &mut effective.reserve_5h),
            (&status.weekly, &mut effective.reserve_7d),
        ] {
            if window
                .as_ref()
                .is_some_and(|w| w.cause.is_some() && w.assigned_allowed)
            {
                *floor = 0;
            }
        }
        (effective, status)
    }
}

pub(crate) fn eligible(
    store: &AccountStore,
    obs: &Observability,
    a: &Account,
    now: DateTime<Utc>,
) -> bool {
    if a.reserve_5h == 0 && a.reserve_7d == 0 {
        return true;
    }
    let snapshot = obs.quota_snapshot(&a.id);
    let mut effective = a.clone();
    project(store, obs, &mut effective, snapshot.as_ref(), now);
    effective.reserve_eligible_at(snapshot.as_ref(), now)
}

impl AccountRuntime {
    pub(crate) fn effective_reserve_block(
        &self,
        a: &Account,
        now: DateTime<Utc>,
    ) -> Option<crate::accounts::health::ReserveBlock> {
        let snapshot = self.obs.quota_snapshot(&a.id);
        let mut effective = a.clone();
        project(
            &self.store,
            &self.obs,
            &mut effective,
            snapshot.as_ref(),
            now,
        );
        effective.reserve_block(snapshot.as_ref(), now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserve_status_keeps_mixed_windows_and_recheck_separate() {
        let mut a = crate::accounts::health::tests::fixture();
        a.reserve_5h = 15;
        a.reserve_7d = 10;
        let policy = crate::config::QuotaPolicy {
            soft_5h: true,
            ..Default::default()
        };
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let reset = now + chrono::Duration::minutes(10);
        let mut f = crate::usage_forecast::Forecasts::default();
        for i in 0..=4 {
            f.observe(
                &a.id,
                "5h",
                81.0 + i as f64,
                Some(reset),
                now - chrono::Duration::minutes(40 - i * 10),
            );
        }
        let quota = serde_json::json!({"windows":[
            {"name":"5h","used_pct":85.0,"reset_at":reset,"observed_at":now},
            {"name":"7d","used_pct":90.0,"reset_at":reset,"observed_at":now}
        ]});
        for (pace, new, expected) in [
            (true, true, (true, true)),
            (true, false, (false, true)),
            (false, false, (false, false)),
        ] {
            let status = reserve_status(
                &a,
                &quota,
                now,
                policy,
                2,
                |at| pace.then(|| f.view(&a.id, at, None)),
                |_| new,
            );
            assert_eq!(status.inflight, 2);
            let short = status.short.unwrap();
            assert!(short.flexible);
            assert_eq!(short.cause.as_deref(), Some("crossed"));
            assert_eq!((short.new_allowed, short.assigned_allowed), expected);
            let weekly = status.weekly.unwrap();
            assert!(!weekly.flexible && !weekly.new_allowed && !weekly.assigned_allowed);
            assert_eq!(weekly.cause.as_deref(), Some("crossed"));
        }
        a.reserve_7d = 0;
        let status = reserve_status(
            &a,
            &quota,
            now + chrono::Duration::minutes(16),
            policy,
            0,
            |_| None,
            |_| false,
        );
        assert!(status.weekly.is_none());
        // 재설정 전 관측만 남으면 이전 창의 도달 판정은 사라진다.
        assert_eq!(status.short.unwrap().cause, None);
        let status = reserve_status(&a, &Value::Null, now, policy, 0, |_| None, |_| false);
        assert_eq!(status.short.unwrap().cause.as_deref(), Some("missing"));
        let mut stale = quota;
        stale["windows"][0]["observed_at"] = serde_json::json!(now - chrono::Duration::minutes(16));
        let status = reserve_status(&a, &stale, now, policy, 0, |_| None, |_| true);
        let short = status.short.unwrap();
        assert_eq!(short.cause.as_deref(), Some("stale"));
        assert!(!short.new_allowed && !short.assigned_allowed);
    }

    #[test]
    fn soft_reserve_requires_matching_fresh_pace_and_margin() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        for name in ["5h", "7d"] {
            let mut f = crate::usage_forecast::Forecasts::default();
            let reset = now + chrono::Duration::minutes(10);
            for i in 0..=4 {
                f.observe(
                    "a",
                    name,
                    81.0 + i as f64,
                    Some(reset),
                    now - chrono::Duration::minutes(40 - i * 10),
                );
            }
            let mut forecast = f.view("a", now, None);
            let mut w =
                serde_json::json!({"name":name,"used_pct":85.0,"reset_at":reset,"observed_at":now});
            assert!(slow_window(&w, &forecast, now, 15), "{forecast:?}");
            let changed = f.view("a", now, Some(now - chrono::Duration::minutes(2)));
            assert!(!slow_window(&w, &changed, now, 15));
            let mut lagged = forecast.clone();
            lagged.windows[0].recent_pct_per_hour = Some(43.0);
            assert!(!slow_window(
                &w,
                &lagged,
                now + chrono::Duration::minutes(4),
                15
            ));
            for n in [0, 14, 100] {
                assert!(!slow_window(&w, &forecast, now, n));
            }
            assert!(!slow_window(
                &w,
                &forecast,
                now + chrono::Duration::minutes(6),
                15
            ));
            assert!(!slow_window(&w, &forecast, reset, 15));
            w["used_pct"] = 86.into();
            assert!(!slow_window(&w, &forecast, now, 15));
            w["used_pct"] = 85.into();
            for rate in [Some(0.0), None, Some(42.0), Some(f64::NAN)] {
                forecast.windows[0].recent_pct_per_hour = rate;
                assert!(!slow_window(&w, &forecast, now, 15));
            }
            forecast.windows[0].recent_pct_per_hour = Some(5.0);
            forecast.windows[0].average_pct_per_hour = Some(100.0);
            assert!(!slow_window(&w, &forecast, now, 15));
        }
    }
}
