//! 트레이는 공통 마감에 대한 판정만 보여 준다. 상세 수치와 배율은 앱에서 확인한다.
//! qb-app/ui/usage.js의 byReset과 같은 회차, 보류량 및 오차 범위를 사용한다.
use super::*;
use crate::dashboard_model::UsageHistory;
use chrono::Duration;

#[derive(Default, Deserialize)]
pub struct Plan {
    codex_reset_at: Option<i64>,
    claude_reset_at: Option<i64>,
    #[serde(default)]
    accounts: BTreeMap<String, Policy>,
    #[serde(skip)]
    pub(crate) history: Option<UsageHistory>,
}
#[derive(Deserialize)]
struct Policy {
    quota_policy: Option<qb_core::config::QuotaPolicy>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Pace {
    Behind,
    Limited,
    BehindLimited,
    Accelerating,
    AccelerationRisk,
    Measuring,
    Uncertain,
    Enough,
    Met,
}
struct WindowPace {
    hours: f64,
    earliest: f64,
    latest: f64,
    factor: f64,
}

impl Plan {
    pub(crate) fn from_settings(value: crate::app::TrayPlanSettings) -> Self {
        let mut result = Self {
            codex_reset_at: value
                .runtime
                .as_ref()
                .and_then(|v| v.codex_reset_at)
                .or(value.codex_reset_at),
            claude_reset_at: value
                .runtime
                .as_ref()
                .and_then(|v| v.claude_reset_at)
                .or(value.claude_reset_at),
            ..Default::default()
        };
        for (id, a) in value.accounts {
            if a.quota_policy.is_some() {
                result.accounts.insert(
                    id,
                    Policy {
                        quota_policy: a.quota_policy,
                    },
                );
            }
        }
        result
    }
    pub fn active(&self, now: DateTime<Utc>) -> bool {
        [self.codex_reset_at, self.claude_reset_at]
            .into_iter()
            .flatten()
            .any(|s| s > now.timestamp())
    }
    pub fn apply(&self, view: &mut View, now: DateTime<Utc>) {
        for s in &mut view.summaries {
            let seconds = match s.provider.as_str() {
                "codex" => self.codex_reset_at,
                "claude" => self.claude_reset_at,
                _ => None,
            };
            let Some(end) = seconds
                .and_then(|sec| DateTime::from_timestamp(sec, 0))
                .filter(|t| *t > now)
            else {
                continue;
            };
            let Some(section) = view.sections.iter().find(|x| x.provider == s.provider) else {
                continue;
            };
            let rows = section.rows.iter().filter(|r| {
                let a = &r.raw;
                r.paid.is_none()
                    && a.user_state == "active"
                    && !a.drain
                    && a.pool_eligible != Some(false)
                    && !a.reserve_blocked
                    && !actual_credits(a)
                    && matches!(r.state, DisplayState::InUse | DisplayState::Ready)
            });
            let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
            let mut deadlines = BTreeMap::<DateTime<Utc>, Vec<Pace>>::new();
            let mut statuses = Vec::new();
            for row in rows {
                let due = goal_time(row, now, end);
                let status = self.pace(row, now, end).unwrap_or(Pace::Measuring);
                deadlines.entry(due).or_default().push(status);
                statuses.push(status);
            }
            // 한 계정의 짧은 시한을 나머지 계정에도 적용한 것처럼 표시하지 않는다.
            let clock = if deadlines.len() > 1 {
                if en {
                    "each deadline"
                } else {
                    "계정별 마감"
                }
                .to_owned()
            } else {
                local_time(deadlines.keys().next().copied().unwrap_or(end), now, false)
            };
            let line = caption(&statuses, &clock, en);
            s.accessible_name.push_str(" · ");
            s.accessible_name.push_str(&line);
            let mut notes = Vec::new();
            if deadlines.len() > 1 {
                for (due, group) in deadlines {
                    notes.push(caption(&group, &local_time(due, now, false), en));
                }
            }
            notes.extend(detail(&statuses, en));
            if !notes.is_empty() {
                let extra = notes.join("\n");
                s.accessible_name.push_str(" · ");
                s.accessible_name.push_str(&extra);
                s.tooltip = format!("{extra}\n{}", s.tooltip);
            }
            s.flyout_forecast = line;
        }
    }

    fn pace(&self, r: &AccountRow, now: DateTime<Utc>, end: DateTime<Utc>) -> Option<Pace> {
        let a = &r.raw;
        if !takes_requests(a) {
            return None;
        }
        let reserve_end = a.pace_reserve_until(now);
        let end = reserve_end.map_or(end, |at| end.min(at));
        let mut weekly = None;
        let mut short = None;
        let policy = self
            .accounts
            .get(&a.id)
            .and_then(|p| p.quota_policy)
            .unwrap_or_default();
        let forecast = a.usage_forecast.as_ref()?;
        for w in r.windows.iter().filter(|w| w.account_scoped) {
            let (slot, flexible) = match reserve_field(w)? {
                "7d" => (&mut weekly, policy.soft_7d),
                "5h" => (&mut short, policy.soft_5h),
                _ => return None,
            };
            if slot.is_some() {
                return None;
            }
            let sample = forecast.windows.iter().find(|f| f.name == w.raw.name)?;
            let at = timestamp(w.raw.observed_at.as_deref()?)?;
            let age = now - at;
            let reset = timestamp(w.raw.reset_at.as_deref()?)?;
            let left = w.remaining?;
            let until = w.reset?.min(end);
            if at > forecast.as_of
                || forecast.as_of > now
                || age >= Duration::minutes(5)
                || sample.awaiting_usage
                || sample.observed_at != at
                || (sample.reset_at? - reset).abs() > Duration::seconds(1)
                || sample.used_pct != w.raw.used_pct?
                || until <= now
                || left == 0
            {
                return None;
            }
            let guard =
                u8::from(a.provider == "codex" && !a.allow_credits && has_available_credits(a));
            let floor = guard.max(if reserve_end.is_some() {
                reserve_floor(a, w).unwrap_or_default()
            } else {
                saved_reserve(a, w)
            });
            if left <= guard || floor >= 100 || (left <= floor && !(flexible && floor > guard)) {
                return None;
            }
            let recent = sample
                .recent_span_start
                .zip(sample.recent_pct_per_hour)
                .filter(|(t, rate)| at - *t >= Duration::minutes(10) && *rate > 0.)
                .map(|(t, rate)| rate * hours(forecast.as_of - t) / hours(at - t));
            let rate = if let Some(rate) = recent {
                rate
            } else {
                self.history
                    .as_ref()
                    .and_then(|history| {
                        [1, 2]
                            .into_iter()
                            .find_map(|h| historic(history, &a.id, &w.raw.name, at, left, h))
                    })
                    .or(sample.average_pct_per_hour)?
            };
            if !rate.is_finite() || rate <= 0. {
                return None;
            }
            let uncertain = recent.is_none()
                || sample
                    .secondary_recent
                    .as_ref()
                    .map_or(sample.changing, |s| s.changing)
                || sample.truncated
                || a.outside_used;
            let spread = if uncertain { 2. } else { 1. };
            let available = f64::from(left) - f64::from(floor);
            let h = hours(until - now);
            if h <= 0. {
                return None;
            }
            *slot = Some(WindowPace {
                hours: h,
                earliest: ((available - 1.) / (rate * spread) - hours(age)).max(0.),
                latest: (available + 1.) * spread / rate,
                factor: available.max(0.) / h / rate,
            });
        }
        Some(decide(
            weekly.as_ref().or(short.as_ref())?,
            weekly.as_ref().and(short.as_ref()),
        ))
    }
}
// 주간 한도를 우선하고 없을 때만 짧은 한도를 소진 목표로 삼는다.
// 짧은 한도가 먼저 초기화되더라도 주간 사용 목표의 마감은 바꾸지 않는다.
fn goal_time(r: &AccountRow, now: DateTime<Utc>, shared: DateTime<Utc>) -> DateTime<Utc> {
    let Some(until) = r.raw.pace_reserve_until(now) else {
        return shared;
    };
    let goal = r
        .windows
        .iter()
        .find(|w| reserve_field(w) == Some("7d"))
        .or_else(|| r.windows.iter().find(|w| reserve_field(w) == Some("5h")));
    goal.and_then(|w| w.reset)
        .filter(|reset| *reset > now)
        .map_or(shared.min(until), |reset| reset.min(shared).min(until))
}
fn hours(t: Duration) -> f64 {
    t.num_milliseconds() as f64 / 3_600_000.
}
fn decide(goal: &WindowPace, short: Option<&WindowPace>) -> Pace {
    if goal.factor == 0. {
        return Pace::Met;
    }
    if let Some(first) = short
        && first.earliest < goal.latest
        && first.earliest <= goal.hours.min(first.hours) * goal.factor.max(1.)
    {
        let faster_only = first.earliest > goal.hours.min(first.hours);
        return if goal.earliest <= goal.hours {
            if faster_only {
                Pace::AccelerationRisk
            } else {
                Pace::Limited
            }
        } else if faster_only {
            Pace::Accelerating
        } else {
            Pace::BehindLimited
        };
    }
    if goal.latest <= goal.hours {
        Pace::Enough
    } else if goal.earliest > goal.hours {
        Pace::Behind
    } else {
        Pace::Uncertain
    }
}
// 좁은 트레이에는 요점만 남기고, 함께 발생한 위험은 툴팁과 화면 읽기로 구별한다.
fn detail(all: &[Pace], en: bool) -> Option<String> {
    let now = all
        .iter()
        .filter(|p| matches!(p, Pace::Limited | Pace::BehindLimited))
        .count();
    let faster = all
        .iter()
        .filter(|p| matches!(p, Pace::Accelerating | Pace::AccelerationRisk))
        .count();
    let unknown = all
        .iter()
        .filter(|p| matches!(p, Pace::Measuring | Pace::Uncertain))
        .count();
    let mut lines = Vec::new();
    if now > 0 && faster > 0 {
        lines.push(if en {
            format!("5h risk at current pace ({now}) · Only if faster ({faster})")
        } else {
            format!("5시간 한도 주의 · 현재 속도 {now}개 계정 · 가속할 때만 {faster}개 계정")
        });
    }
    if unknown > 0 && (now + faster > 0 || all.contains(&Pace::Behind)) {
        lines.push(if en {
            format!("Pace unknown or uncertain ({unknown})")
        } else {
            format!("속도 미확인 또는 변동 중 {unknown}개 계정")
        });
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}
fn caption(all: &[Pace], clock: &str, en: bool) -> String {
    let missing = all.iter().filter(|p| **p == Pace::Behind).count();
    let (ko, english) = if all.contains(&Pace::BehindLimited)
        || ((missing > 0 || all.contains(&Pace::Accelerating)) && all.contains(&Pace::Limited))
    {
        ("속도 부족 · 5시간 한도 주의", "Behind · 5h risk")
    } else if all.contains(&Pace::Accelerating)
        || (missing > 0 && all.contains(&Pace::AccelerationRisk))
    {
        (
            "속도 부족 · 가속 시 5시간 한도 주의",
            "Behind · 5h risk if faster",
        )
    } else if all.is_empty() {
        ("배정 가능 계정 없음", "None available")
    } else if all.contains(&Pace::Limited) {
        ("5시간 한도 주의", "Check 5h limit")
    } else if all.contains(&Pace::AccelerationRisk) {
        ("가속 시 5시간 한도 주의", "5h risk if faster")
    } else if missing > 0 {
        return if en {
            format!("By {clock} · {missing} behind pace")
        } else {
            format!("{clock}까지 · {missing}개 계정 속도 부족")
        };
    } else if all.contains(&Pace::Measuring) {
        ("속도 확인 중", "Measuring pace")
    } else if all.contains(&Pace::Uncertain) {
        ("예상치 변동 중", "Pace uncertain")
    } else if all.contains(&Pace::Enough) {
        ("목표 달성 예상", "On pace")
    } else {
        ("목표 달성", "Target met")
    };
    if en {
        format!("By {clock} · {english}")
    } else {
        format!("{clock}까지 · {ko}")
    }
}

// 이력은 잔량이 변할 때만 기록된다. 구간 직전의 마지막 관측부터 계산한다.
fn historic(
    history: &UsageHistory,
    id: &str,
    name: &str,
    at: DateTime<Utc>,
    left: u8,
    h: i64,
) -> Option<f64> {
    let a = history.accounts.iter().find(|a| a.id == id)?;
    let mut series = a.windows.iter().filter(|w| w.name == name);
    let w = series.next()?;
    if history.truncated || a.truncated || w.truncated || series.next().is_some() {
        return None;
    }
    let i = w
        .points
        .iter()
        .rposition(|p| p.0 <= at - Duration::hours(h))?;
    let (anchor, first) = w.points[i];
    if w.resets.iter().any(|t| *t >= anchor && *t <= at)
        || a.credits_spans
            .iter()
            .any(|(l, r)| *l <= at && r.is_none_or(|r| r >= anchor))
    {
        return None;
    }
    let first = first?;
    let mut used = first;
    let mut changes = 0;
    let mut previous = None;
    for &(t, v) in &w.points[i..] {
        if t > at {
            break;
        }
        let v = v?;
        if previous.is_some_and(|p| p >= t) || !(0.0..=100.0).contains(&v) || v < used {
            return None;
        }
        changes += usize::from(v > used);
        used = v;
        previous = Some(t);
    }
    (100. - used.round() == f64::from(left) && changes >= 2 && used - first >= 2.)
        .then_some((used - first) / h as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard_model::{AccountHistory, HistoryWindow};
    use crate::i18n::{UiLanguage, with_language};
    use serde_json::json;
    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1800000000, 0).unwrap()
    }
    fn plan() -> Plan {
        Plan {
            codex_reset_at: Some((now() + Duration::hours(8)).timestamp()),
            ..Default::default()
        }
    }
    fn account(name: &str, left: f64, rate: f64) -> Value {
        let at = now();
        let reset = at + Duration::days(4);
        let f = qb_core::usage_forecast::WindowUsageForecast {
            name: "7d".into(),
            window_seconds: 604800,
            observed_at: at,
            used_pct: 100. - left,
            reset_at: Some(reset),
            awaiting_usage: false,
            recent_pct_per_hour: Some(rate),
            average_pct_per_hour: Some(1.),
            recent_span_start: Some(at - Duration::minutes(20)),
            measurement_start: Some(at - Duration::hours(2)),
            basis: Some(qb_core::usage_forecast::ForecastBasis::Recent),
            exhaustion_at: None,
            seconds_to_exhaustion: None,
            outcome: qb_core::usage_forecast::ForecastOutcome::NoExhaustionBeforeReset,
            changing: false,
            secondary_recent: None,
            truncated: false,
        };
        let forecast = qb_core::usage_forecast::AccountUsageForecast {
            as_of: at,
            observed_at: Some(at),
            windows: vec![f],
            earliest_window: None,
            credit: None,
            truncated: false,
        };
        json!({"provider":"codex","id":name,"user_state":"active","pool_eligible":true,
            "source":{"kind":"oauth"},"health":{"kind":"ready"},"usage_forecast":forecast,
            "windows":[{"name":"7d","observed_at":at,"reset_at":reset,"used_pct":100.-left}]})
    }
    fn project(accounts: Vec<Value>) -> View {
        super::super::project(
            &json!({"accounts":accounts,"pools":{"codex":{"eligible":1}}}).to_string(),
            now().into(),
        )
        .unwrap()
    }
    #[test]
    fn shared_goal_only_appears_for_matching_provider_and_active_date() {
        with_language(UiLanguage::Ko, || {
            let mut slow = account("slow", 85., 4.);
            slow["reserve_7d"] = json!(5);
            let mut held = account("held", 90., 1.);
            held["pool_eligible"] = json!(false);
            let mut view = project(vec![account("fast", 11., 12.), slow, held]);
            assert!(view.summaries.iter().all(|s| s.flyout_forecast.is_empty()));
            let original = view.summaries[1].forecast_line.clone();
            let mut expired = plan();
            expired.codex_reset_at = Some(now().timestamp());
            expired.apply(&mut view, now());
            assert!(view.summaries[1].flyout_forecast.is_empty());
            plan().apply(&mut view, now());
            assert!(view.summaries[0].flyout_forecast.is_empty());
            assert!(
                view.summaries[1]
                    .flyout_forecast
                    .contains("1개 계정 속도 부족")
            );
            assert_eq!(original, view.summaries[1].forecast_line);
        });
    }
    #[test]
    fn reserve_guard_and_observation_affect_deadline_verdict() {
        let mut a = account("a", 85., 4.);
        let verdict = |a: &Value| {
            let v = project(vec![a.clone()]);
            plan().pace(&v.sections[1].rows[0], now(), now() + Duration::hours(8))
        };
        assert_eq!(verdict(&a), Some(Pace::Behind));
        a["reserve_7d"] = json!(60);
        assert_eq!(verdict(&a), Some(Pace::Enough));
        a["usage_forecast"]["as_of"] = json!(now() + Duration::seconds(1));
        assert_eq!(verdict(&a), None);
        let mut a = account("b", 2., 0.27);
        a["credits"] = json!({"has_credits":true,"balance":10.0,"unlimited":false});
        assert_eq!(verdict(&a), Some(Pace::Enough));
        a["allow_credits"] = json!(true);
        assert_eq!(verdict(&a), Some(Pace::Uncertain));
    }

    #[test]
    fn reserve_use_ends_before_shared_goal_and_actual_reset() {
        let until = now() + Duration::hours(1);
        let shared = now() + Duration::hours(4);
        let reset = now() + Duration::hours(7);
        let plan = Plan {
            codex_reset_at: Some(shared.timestamp()),
            ..Default::default()
        };
        let mut a = account("early", 60., 20.);
        a["reserve_7d"] = json!(40);
        a["reserve_status"] = json!({
            "pace_uses_reserve":true, "pace_reserve_until":until.timestamp(), "inflight":0
        });
        a["windows"][0]["reset_at"] = json!(reset);
        a["usage_forecast"]["windows"][0]["reset_at"] = json!(reset);
        let raw_eta = now() + Duration::hours(3);
        a["usage_forecast"]["earliest_window"] = json!("7d");
        a["usage_forecast"]["windows"][0]["outcome"] = json!("exhaustion");
        a["usage_forecast"]["windows"][0]["exhaustion_at"] = json!(raw_eta);
        a["usage_forecast"]["windows"][0]["seconds_to_exhaustion"] = json!(10_800);
        for lang in [UiLanguage::Ko, UiLanguage::En] {
            with_language(lang, || {
                let en = lang == UiLanguage::En;
                let mut view = project(vec![a.clone()]);
                let row = &view.sections[1].rows[0];
                assert_eq!(row.raw.pace_reserve_until(now()), Some(until));
                assert_eq!(reserve_floor(&row.raw, &row.windows[0]), None);
                // 잔량 60%를 시간당 20%p씩 쓰면 4시간 안에는 되지만 1시간 안에는 안 된다.
                assert_eq!(plan.pace(row, now(), shared), Some(Pace::Behind));
                let display = summary_forecast(&row.raw, now());
                assert_eq!(display.windows[0].exhaustion_at, None);
                assert_eq!(display.earliest_window, None);
                assert_eq!(display.windows[0].reset_at, Some(reset));
                assert_eq!(
                    account_forecast(&row.raw, now()).windows[0].exhaustion_at,
                    Some(raw_eta)
                );
                assert!(!row.forecast_warning);
                assert!(
                    !row.forecast_tooltip
                        .contains(&local_time(raw_eta, now(), false))
                );
                let early = local_time(until, now(), false);
                let later = local_time(shared, now(), false);
                assert!(row.subscription_lines.iter().any(|s| s.contains(&early)));
                plan.apply(&mut view, now());
                assert_eq!(
                    view.summaries[1].flyout_forecast,
                    caption(&[Pace::Behind], &early, en)
                );
                let mut mixed = project(vec![a.clone(), account("normal", 60., 20.)]);
                plan.apply(&mut mixed, now());
                let summary = &mixed.summaries[1];
                assert!(summary.flyout_forecast.contains(if en {
                    "each deadline"
                } else {
                    "계정별 마감"
                }));
                assert!(
                    summary
                        .tooltip
                        .contains(&caption(&[Pace::Behind], &early, en))
                );
                assert!(
                    summary
                        .tooltip
                        .contains(&caption(&[Pace::Enough], &later, en))
                );
                // 허용 종료 전에 닿을 수 있는 한도의 소진 경고는 그대로 둔다.
                let mut longer = a.clone();
                longer["reserve_status"]["pace_reserve_until"] = json!(shared.timestamp());
                let later = project(vec![longer]);
                let row = &later.sections[1].rows[0];
                assert_eq!(
                    summary_forecast(&row.raw, now()).windows[0].exhaustion_at,
                    Some(raw_eta)
                );
                assert!(row.forecast_warning);
            });
        }
    }

    #[test]
    fn missing_or_elapsed_reserve_deadline_restores_the_saved_floor() {
        let mut a = account("restored", 60., 10.);
        a["reserve_7d"] = json!(40);
        for until in [Value::Null, json!(now().timestamp()), json!(i64::MAX)] {
            a["reserve_status"] = json!({
                "pace_uses_reserve":true,"pace_reserve_until":until,"inflight":0
            });
            let view = project(vec![a.clone()]);
            let row = &view.sections[1].rows[0];
            assert!(!row.raw.pace_uses_reserve());
            assert_eq!(reserve_floor(&row.raw, &row.windows[0]), Some(40));
            let shared = now() + Duration::hours(4);
            assert_eq!(goal_time(row, now(), shared), shared);
            assert_eq!(plan().pace(row, now(), shared), Some(Pace::Enough));
        }
    }
    #[test]
    fn acceleration_only_block_and_missing_data_cannot_turn_into_success() {
        let goal = WindowPace {
            hours: 8.,
            earliest: 15.,
            latest: 17.,
            factor: 2.,
        };
        let short = WindowPace {
            hours: 3.,
            earliest: 4.,
            latest: 6.,
            factor: 1.,
        };
        assert_eq!(decide(&goal, Some(&short)), Pace::Accelerating);
        let near = WindowPace {
            hours: 8.,
            earliest: 39. / 4.9,
            latest: 41. / 4.9,
            factor: 5. / 4.9,
        };
        let near_short = WindowPace {
            hours: 3.,
            earliest: 3.03,
            latest: 3.4,
            factor: 1.,
        };
        let risk = decide(&near, Some(&near_short));
        assert_eq!(risk, Pace::AccelerationRisk);
        assert_eq!(
            caption(&[risk], "09:00", false),
            "09:00까지 · 가속 시 5시간 한도 주의"
        );
        assert!(
            detail(&[risk, Pace::Limited], true)
                .unwrap()
                .contains("Only if faster (1)")
        );
        let both = [Pace::Accelerating, Pace::Limited];
        assert_eq!(
            caption(&both, "09:00", false),
            "09:00까지 · 속도 부족 · 5시간 한도 주의"
        );
        assert_eq!(caption(&both, "09:00", true), "By 09:00 · Behind · 5h risk");
        assert_eq!(
            detail(&both, false).unwrap(),
            "5시간 한도 주의 · 현재 속도 1개 계정 · 가속할 때만 1개 계정"
        );
        assert!(detail(&both, true).unwrap().contains("Only if faster (1)"));
        let mixed = [
            Pace::BehindLimited,
            Pace::Accelerating,
            Pace::Measuring,
            Pace::Uncertain,
        ];
        assert!(detail(&mixed, true).unwrap().contains("uncertain (2)"));
        assert!(detail(&mixed, false).unwrap().contains("변동 중 2개 계정"));
        assert!(detail(&[Pace::Enough], false).is_none());
        assert_eq!(decide(&goal, None), Pace::Behind);
        assert!(caption(&[Pace::Enough, Pace::Measuring], "09:00", true).contains("Measuring"));
        assert!(caption(&[Pace::Enough, Pace::Limited], "09:00", false).contains("5시간"));
        assert!(caption(&[], "09:00", true).contains("None available"));
    }
    #[test]
    fn sparse_history_retains_the_anchor_and_missing_history_uses_average() {
        let at = now();
        let mut a = account("slow", 14., 4.);
        a["usage_forecast"]["windows"][0]["recent_pct_per_hour"] = Value::Null;
        a["usage_forecast"]["windows"][0]["average_pct_per_hour"] = json!(0.7);
        let v = project(vec![a]);
        let row = &v.sections[1].rows[0];
        let mut plan = plan();
        let end = at + Duration::hours(8);
        assert_eq!(plan.pace(row, at, end), Some(Pace::Behind));
        let history = UsageHistory {
            accounts: vec![AccountHistory {
                id: "slow".into(),
                windows: vec![HistoryWindow {
                    name: "7d".into(),
                    points: vec![
                        (at - Duration::hours(4), Some(82.)),
                        (at - Duration::minutes(45), Some(84.)),
                        (at, Some(86.)),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            truncated: false,
        };
        let clock = crate::dashboard_model::Clock {
            now: at.fixed_offset(),
            day_start: at,
            day_end: at + Duration::days(1),
        };
        plan.history = Some(crate::app::view::pace_history(history, &clock));
        assert_eq!(plan.pace(row, at, end), Some(Pace::Enough));
    }

    #[test]
    fn sparse_history_requires_two_changes_and_no_reset_or_credit_gap() {
        let at = now();
        let mut history = UsageHistory {
            accounts: vec![AccountHistory {
                id: "a".into(),
                windows: vec![HistoryWindow {
                    name: "7d".into(),
                    points: vec![
                        (at - Duration::minutes(132), Some(10.)),
                        (at - Duration::minutes(97), Some(11.)),
                        (at - Duration::minutes(35), Some(13.)),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            truncated: false,
        };
        let rate = |h: &UsageHistory| historic(h, "a", "7d", at, 87, 2);
        assert_eq!(rate(&history), Some(1.5));
        history.accounts[0]
            .credits_spans
            .push((at - Duration::minutes(118), None));
        assert_eq!(rate(&history), None);
        history.accounts[0].credits_spans.clear();
        history.accounts[0].windows[0].resets.push(at);
        assert_eq!(rate(&history), None);
    }
}
