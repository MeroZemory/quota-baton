//! 같은 마감에 도달하는 계정만 합친다. 서로 다른 구독의 퍼센트는 더하지 않는다.
use super::*;

#[derive(PartialEq)]
pub(super) struct Proof {
    at: DateTime<Utc>,
    end: i64,
    valid_until: i64,
    scale: f64,
    members: Vec<Member>,
}

#[derive(PartialEq)]
struct Member {
    id: String,
    observed: DateTime<Utc>,
    room: f64,
    rate: Option<f64>,
}

fn contribution(
    a: &Account,
    q: &Value,
    s: &Sample,
    facts: &crate::placement_capacity::CapacityFacts,
    f: &crate::usage_forecast::AccountUsageForecast,
    now: DateTime<Utc>,
    fixed: bool,
) -> Option<(f64, Option<f64>)> {
    let mut room = f64::INFINITY;
    let mut rate = None;
    let (_, skip_short) = crate::quota::UsagePoller::pace_windows(a, q, f, now)?;
    for row in q["windows"].as_array()? {
        let name = row["name"].as_str()?;
        let weekly = crate::bindings::account_window(a.provider, row)?;
        if !weekly && skip_short {
            continue;
        }
        let (reset, used) = s.cycle.get(name)?;
        let floor = if weekly { a.reserve_7d } else { a.reserve_5h };
        let left = 100. - used - f64::from(floor);
        let projected = BTreeMap::from([(name.to_owned(), *used)]);
        let tokens = crate::placement_capacity::remaining_tokens(facts, a, q, &projected, now)?;
        if tokens <= 0. {
            return None;
        }
        // 두 창에서 함께 차감되는 요청은 더 작은 한도 한 번만 센다.
        if tokens < room {
            room = tokens;
            if fixed {
                let w = f.windows.iter().find(|w| w.name == name)?;
                if f.truncated
                    || w.truncated
                    || w.awaiting_usage
                    || w.changing
                    || w.observed_at != s.timestamps[name]
                    || w.used_pct != *used
                    || w.reset_at?.timestamp() != *reset
                {
                    return None;
                }
                let r = w.recent_pct_per_hour?;
                if !r.is_finite() || r < 0. {
                    return None;
                }
                rate = Some(r * tokens / left);
            }
        }
    }

    room.is_finite().then_some((room, rate))
}

impl Proof {
    pub(super) fn exhausted(&self) -> bool {
        self.scale == 0.0
    }
    // 현재 속도에서의 소진 시간에 목표 속도 비율을 곱하면 기존 오차 구간을
    // 유지한 채 같은 마감과 비교할 수 있다.
    pub(super) fn adjust(&self, bounds: Option<(i64, i64)>) -> Option<(i64, i64)> {
        let (low, high) = bounds?;
        if self.scale == 0.0 {
            return Some((0, 0));
        }
        Some((
            (low as f64 * self.scale).floor() as i64,
            if high == i64::MAX {
                high
            } else {
                (high as f64 * self.scale).ceil() as i64
            },
        ))
    }

    pub(super) fn current(
        &self,
        relay: &RelayState,
        id: &str,
        p: &Proposal,
        now: DateTime<Utc>,
    ) -> bool {
        now >= self.at
            && now.timestamp() < self.valid_until
            && relay
                .group_balance(id, &p.plan, p.revision, self.at, self.end)
                .is_some_and(|result| result.as_ref().ok() == Some(self))
    }
}

fn share(free: f64, fixed: f64, spent: f64) -> Option<f64> {
    if free <= 0.0
        || fixed < 0.0
        || spent < 0.0
        || ![free, fixed, spent].iter().all(|v| v.is_finite())
    {
        return None;
    }
    let scale = ((free + fixed - spent) / free).max(0.);
    scale.is_finite().then_some(scale)
}

// 확인된 종료만 그룹에서 제외한다. 마감 미확인은 비교 자체를 보류한다.
fn finished(track: &Track, now: i64) -> bool {
    track.end.is_some_and(|end| track.stopped || end <= now)
}

impl RelayState {
    pub(super) fn group_balance(
        &self,
        id: &str,
        plan: &CodexPace,
        revision: u64,
        now: DateTime<Utc>,
        end: i64,
    ) -> Option<Result<Proof, &'static str>> {
        if plan.mode != Mode::Balance || !plan.account_first {
            return None;
        }
        let fixed = self.store.active_codex_speed(now.timestamp());
        let members: Vec<_> = {
            let Ok(state) = self.pace.0.try_lock() else {
                return Some(Err("pool_unknown"));
            };
            plan.accounts
                .iter()
                .filter(|key| {
                    !state
                        .accounts
                        .get(*key)
                        .is_some_and(|t| finished(t, now.timestamp()))
                })
                .collect()
        };
        if !members.iter().any(|key| fixed.contains_key(*key)) {
            return None;
        }
        let result = (|| {
            let mut proof = Proof {
                at: now,
                end,
                valid_until: end,
                scale: 1.,
                members: Vec::new(),
            };
            let (mut free, mut fixed_goal, mut spent) = (0., 0., 0.);
            for key in members {
                let target = self.pace_target(key, plan, now)?;
                // 더 이른 개인 마감을 다른 계정이 대신 채웠다고 보지 않는다.
                if target.end < end.min(plan.goal_at()) {
                    continue;
                }
                let mut a = self.store.pace_account(key, revision)?;
                if a.provider != Provider::Codex
                    || !a.eligible_at(None, now)
                    || a.quota_cooling.is_some()
                {
                    return None;
                }
                let q = self.observability.quota_snapshot(key)?;
                crate::account_runtime::quota_policy::include_reserve(
                    &self.store,
                    &self.observability,
                    &mut a,
                    Some(&q),
                    now,
                );
                let mut s = sample(&q, now, target.end, [a.reserve_5h, a.reserve_7d]).ok()?;
                s.check_goal(plan, now, &q).ok()?;
                if s.end.min(plan.goal_at()) != end.min(plan.goal_at()) {
                    continue;
                }
                if s.room <= 1.
                    || s.observed < self.pace.1
                    || !safe_credits(&q["credits"])
                    || a.allow_credits
                    || a.drain
                {
                    return None;
                }
                {
                    let state = self.pace.0.try_lock().ok()?;
                    let t = state.accounts.get(key)?;
                    if t.stopped
                        || t.grant != target.grant
                        || t.end != Some(target.end)
                        || t.cycle.iter().any(|(name, (reset, used))| {
                            s.cycle
                                .get(name)
                                .is_none_or(|(r, u)| r.abs_diff(*reset) > 60 || u < used)
                        })
                    {
                        return None;
                    }
                }
                let facts = self.observability.placement_capacity_facts(key)?;
                let speed = fixed.get(key);
                if let Some(speed) = speed {
                    proof.valid_until = proof.valid_until.min(speed.until);
                }
                let at = q["observed_at"].as_str()?.parse().ok()?;
                let changed = self
                    .bindings
                    .try_count_change(key)
                    .ok()?
                    .for_observation(at, false)
                    .ok()?;
                let f = self
                    .observability
                    .dashboard()
                    .try_placement_usage_forecast(key, now, changed)?;
                let (room, rate) = contribution(&a, &q, &s, &facts, &f, now, speed.is_some())?;
                proof.valid_until = proof
                    .valid_until
                    .min(s.valid_until)
                    .min(s.observed.timestamp() + STALE_SECS);
                proof.members.push(Member {
                    id: key.clone(),
                    observed: s.observed,
                    room,
                    rate,
                });
                let target_rate =
                    room * 3600. / (end.min(plan.goal_at()) - now.timestamp()).max(1) as f64;
                if let Some(r) = rate {
                    fixed_goal += target_rate;
                    spent += r;
                } else {
                    free += target_rate;
                }
            }
            if !proof.members.iter().any(|m| m.id == id) {
                return None;
            }
            proof.scale = share(free, fixed_goal, spent)?;
            Some(proof)
        })();
        Some(result.ok_or("pool_unknown"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pace_group_drops_completed_members_but_keeps_unknown_deadlines() {
        let mut b = Track {
            end: Some(200),
            ..Default::default()
        };
        assert!(!finished(&b, 100));
        assert!(finished(&b, 200));
        b.stopped = true;
        assert!(finished(&b, 100));
        b.end = None;
        assert!(!finished(&b, 100));
    }

    #[test]
    fn pace_share_is_measured_and_never_negative() {
        for (spent, expected) in [(70., 30.), (90., 10.), (110., 0.), (0., 100.)] {
            assert_eq!(40. * share(40., 60., spent).unwrap(), expected);
        }
        assert_eq!(share(0., 60., 70.), None);
        assert_eq!(share(1., 60., f64::NAN), None);
        assert_eq!(share(40., 0., 0.), Some(1.));
    }

    #[test]
    fn pace_group_uses_measured_tokens_and_reserves_only_once() {
        use crate::placement_capacity::{CapacityFacts, CapacitySample, WindowSamples};
        use chrono::Duration;
        let now = Utc::now();
        let reset = now + Duration::hours(5);
        let mut a = crate::accounts::health::tests::fixture();
        a.provider = Provider::Codex;
        a.plan = Some("pro".into());
        a.reserve_5h = 10;
        a.reserve_7d = 5;
        let mut history = crate::usage_forecast::Forecasts::default();
        let mut facts = CapacityFacts {
            plan: "pro".into(),
            provider: a.provider,
            windows: BTreeMap::new(),
        };
        for (name, units) in [("5h", 4), ("7d", 6)] {
            for i in 0..=4 {
                history.observe(
                    &a.id,
                    name,
                    76. + i as f64,
                    Some(reset),
                    now - Duration::minutes(40 - i * 10),
                );
            }
            facts.windows.insert(
                name.into(),
                WindowSamples {
                    samples: (1..=3)
                        .map(|i| CapacitySample {
                            input_tokens: units,
                            used_pct_delta: 1.,
                            start_at: now - Duration::minutes(5 - i),
                            end_at: now - Duration::minutes(4 - i),
                            reset_at: reset,
                        })
                        .collect(),
                },
            );
        }
        let mut f = history.view(&a.id, now, None);
        let windows=["5h","7d"].map(|name|serde_json::json!({"name":name,"used_pct":80,"reset_at":reset,"observed_at":now}));
        let q = serde_json::json!({"windows":windows});
        let s = sample(&q, now, now.timestamp() + 3600, [10, 5]).unwrap();
        for w in &mut f.windows {
            w.recent_pct_per_hour = Some(17.5);
        }
        // 5h 10%p × 4 = 40, 7d 15%p × 6 = 90. 두 창을 합산하지 않는다.
        assert_eq!(
            contribution(&a, &q, &s, &facts, &f, now, true),
            Some((40., Some(70.)))
        );
        assert_eq!(
            contribution(&a, &q, &s, &facts, &f, now, false),
            Some((40., None))
        );
        facts.windows.remove("7d");
        assert!(contribution(&a, &q, &s, &facts, &f, now, true).is_none());
    }
}
