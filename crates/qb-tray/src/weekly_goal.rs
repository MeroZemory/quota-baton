//! Optional local display targets. Neither the core nor the scheduler reads these.
use crate::v2::{Account, WindowMetric};
use chrono::{DateTime, Duration, Local, Utc};
use serde::Deserialize;
use std::{collections::BTreeMap, io::Read, path::Path, sync::OnceLock};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Goal {
    start: DateTime<Utc>,
    deadline: DateTime<Utc>,
    reset_at: DateTime<Utc>,
    remaining_pct: u8,
}

#[derive(Debug, Clone)]
pub struct Pace {
    pub fraction: f32,
    pub tooltip: String,
}

type Goals = BTreeMap<String, Goal>;
static GOALS: OnceLock<Goals> = OnceLock::new();

/// Called once during live tray startup. Offline rendering stays independent
/// of the user's profile.
pub fn load(home: &Path) {
    GOALS.get_or_init(|| read(home).unwrap_or_default());
}

fn read(home: &Path) -> Option<Goals> {
    const LIMIT: u64 = 16 * 1024;
    let path = home.join("codex-weekly-goals.json");
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > LIMIT as usize {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn pace(a: &Account, w: &WindowMetric, now: DateTime<Utc>) -> Option<Pace> {
    GOALS.get()?.get(&a.id)?.project(a, w, now)
}

/// A dashboard can stay open without receiving another state event.
/// Align refreshes with the rounded countdown, including the exact deadline.
pub fn next_change(view: &crate::v2::View, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let goals = GOALS.get()?;
    view.sections
        .iter()
        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        .filter_map(|row| goals.get(&row.raw.id)?.next_change(now))
        .min()
}

impl Goal {
    fn next_change(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if now >= self.deadline
            || self.start >= self.deadline
            || self.deadline >= self.reset_at
            || self.reset_at - self.start > Duration::days(7)
            || self.remaining_pct > 100
        {
            return None;
        }
        if now < self.start {
            return Some(self.start);
        }
        let minutes = (self.deadline - now).num_minutes();
        let tick = self.deadline - Duration::minutes(minutes);
        Some(if tick > now {
            tick
        } else {
            now + Duration::minutes(1)
        })
    }

    fn project(&self, a: &Account, w: &WindowMetric, now: DateTime<Utc>) -> Option<Pace> {
        let reset = w.reset?;
        let remaining = w.remaining?;
        let floor = crate::v2::reserve_floor(a, w).unwrap_or(0);
        if a.provider != "codex"
            || !w.account_scoped
            || !matches!(w.raw.name.as_str(), "7d" | "secondary" | "10080m")
            || w.pace_remaining(now).is_none()
            || self.remaining_pct > 100
            || self.remaining_pct <= floor
            || self.start > now
            || now >= self.deadline
            || self.deadline >= reset.min(self.reset_at)
            || self.reset_at - self.start > Duration::days(7)
            || (reset - self.reset_at).abs() > Duration::minutes(1)
        {
            return None;
        }
        let left = (self.deadline - now).num_milliseconds().max(1);
        let span = (self.deadline - self.start).num_milliseconds().max(1);
        let target =
            f64::from(floor) + f64::from(self.remaining_pct - floor) * left as f64 / span as f64;
        let rate = f64::from(remaining.saturating_sub(floor)) * 3_600_000. / left as f64;
        let minutes = (left + 59_999) / 60_000;
        let tooltip = crate::i18n::format(
            "내 주간 목표 · {0}까지 {1}% 남기기\n{2}시간 {3}분 남음 · 시간당 {4}%p 필요\n현재 잔여량 {5}% · 목표 잔여량 {6}%",
            &[
                self.deadline
                    .with_timezone(&Local)
                    .format("%m/%d %H:%M")
                    .to_string(),
                floor.to_string(),
                (minutes / 60).to_string(),
                (minutes % 60).to_string(),
                format!("{rate:.1}"),
                remaining.to_string(),
                format!("{target:.1}"),
            ],
        );
        Some(Pace {
            fraction: (target / 100.) as f32,
            tooltip,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        i18n::{UiLanguage, with_language},
        v2,
    };

    fn data() -> (Goal, Account, WindowMetric) {
        let start = "2026-01-01T06:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let goal = Goal {
            start,
            deadline: start + Duration::hours(18),
            reset_at: start + Duration::days(6),
            remaining_pct: 90,
        };
        let account = Account {
            provider: "codex".into(),
            ..Default::default()
        };
        let window = WindowMetric {
            raw: v2::Window {
                name: "7d".into(),
                ..Default::default()
            },
            goal: None,
            label: "Weekly".into(),
            ambiguous_duration: false,
            account_scoped: true,
            used: Some(10),
            remaining: Some(90),
            reset: Some(goal.reset_at),
            reset_text: None,
            model_limited: false,
        };
        (goal, account, window)
    }

    #[test]
    fn fixed_target_and_live_rate_use_different_inputs() {
        let (g, mut a, mut w) = data();
        let mid = g.start + Duration::hours(9);
        with_language(UiLanguage::Ko, || {
            let p = g.project(&a, &w, g.start).unwrap();
            assert_eq!(p.fraction, 0.9);
            assert!(p.tooltip.contains("시간당 5.0%p"));
        });
        with_language(UiLanguage::En, || {
            w.remaining = Some(54);
            let p = g.project(&a, &w, mid).unwrap();
            assert_eq!(p.fraction, 0.45);
            assert!(p.tooltip.contains("6.0 pp/h"));
            a.reserve_7d = 18;
            let p = g.project(&a, &w, mid).unwrap();
            assert_eq!(p.fraction, 0.54);
            assert!(p.tooltip.contains("4.0 pp/h"));
            for left in [18, 15, 0] {
                w.remaining = Some(left);
                assert!(g.project(&a, &w, mid).unwrap().tooltip.contains("0.0 pp/h"));
            }
        });
    }

    #[test]
    fn clock_changes_without_new_observations() {
        let (g, a, w) = data();
        let before = g.start - Duration::seconds(3);
        assert_eq!(g.next_change(before), Some(g.start));
        assert!(g.project(&a, &w, before).is_none());
        assert_eq!(g.next_change(g.start), Some(g.start + Duration::minutes(1)));
        assert_eq!(
            g.next_change(g.start + Duration::seconds(34)),
            Some(g.start + Duration::minutes(1))
        );
        assert_eq!(
            g.project(&a, &w, g.start + Duration::hours(9))
                .unwrap()
                .fraction,
            0.45
        );
        assert_eq!(
            g.next_change(g.deadline - Duration::seconds(4)),
            Some(g.deadline)
        );
        assert_eq!(g.next_change(g.deadline), None);
        assert!(g.project(&a, &w, g.deadline).is_none());
    }

    #[test]
    fn only_during_matching_codex_week() {
        let (g, mut a, mut w) = data();
        let t = g.start;
        for name in ["7d", "secondary", "10080m"] {
            w.raw.name = name.into();
            assert!(g.project(&a, &w, t).is_some());
        }
        for name in ["5h", "7d_oi", "primary", "mystery"] {
            w.raw.name = name.into();
            assert!(g.project(&a, &w, t).is_none());
        }
        w.raw.name = "7d".into();
        assert!(g.project(&a, &w, t - Duration::seconds(1)).is_none());
        assert!(g.project(&a, &w, g.deadline).is_none());
        assert!(g.project(&a, &w, g.deadline + Duration::hours(1)).is_none());
        w.reset = Some(g.reset_at + Duration::hours(1));
        assert!(g.project(&a, &w, t).is_none());
        w.reset = Some(g.reset_at + Duration::seconds(1));
        assert!(g.project(&a, &w, t).is_some());
        w.ambiguous_duration = true;
        assert!(g.project(&a, &w, t).is_none());
        w.ambiguous_duration = false;
        w.account_scoped = false;
        assert!(g.project(&a, &w, t).is_none());
        w.account_scoped = true;
        w.remaining = Some(100);
        assert!(g.project(&a, &w, t).is_some());
        w.remaining = None;
        assert!(g.project(&a, &w, t).is_none());
        w.remaining = Some(45);
        a.provider = "claude".into();
        assert!(g.project(&a, &w, t).is_none());
    }

    #[test]
    fn absent_or_invalid_local_targets_do_not_affect_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codex-weekly-goals.json");
        assert!(read(dir.path()).is_none());
        std::fs::write(&path, b"not json").unwrap();
        assert!(read(dir.path()).is_none());
        std::fs::write(&path, format!("{{}}{}", " ".repeat(16384))).unwrap();
        assert!(read(dir.path()).is_none());
        std::fs::write(&path, r#"{"example":{"start":"2026-01-01T15:00:00+09:00","deadline":"2026-01-02T09:00:00+09:00","reset_at":"2026-01-07T06:00:00Z","remaining_pct":90}}"#).unwrap();
        assert_eq!(read(dir.path()).unwrap()["example"].start, data().0.start);
    }
}
