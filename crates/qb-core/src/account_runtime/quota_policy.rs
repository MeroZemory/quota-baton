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
        let mut matching = windows
            .iter()
            .filter(|w| crate::bindings::account_window(a.provider, w) == Some(weekly));
        if let Some(w) = matching.next()
            && matching.next().is_none()
            // 새 관측 없이 시간이 흐른 것만으로 속도가 낮아지지 않게 한다.
            && let Some(at)=w["observed_at"].as_str().and_then(|s|s.parse::<DateTime<Utc>>().ok())
            && at<=now && now-at<=chrono::Duration::minutes(5)
            && let Ok(change)=changed.for_observation(at,already_assigned)
            && let Some(forecast)=obs.dashboard().try_placement_usage_forecast(&a.id,at,change)
            && slow_window(w, &forecast, now, *floor)
        {
            *floor = 0;
        }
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
