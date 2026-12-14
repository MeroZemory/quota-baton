//! Only display samples are restored. No provider, billing or routing evidence.
use super::*;
use crate::dashboard::{AccountId, history::INPUT_BYTES};

impl Forecasts {
    pub(crate) fn checkpoint(mut self, now: DateTime<Utc>) -> Option<Vec<u8>> {
        self.prune_checkpoint(now);
        // Keep the most recently active accounts when the combined histories exceed the
        // archive cap. Serialize one account at a time to bound scratch space.
        let mut accounts: Vec<_> = self.accounts.into_iter().collect();
        accounts.sort_by_key(|(_, a)| std::cmp::Reverse(a.last_observed));
        let mut out = vec![b'{'];
        for (id, account) in accounts {
            let start = out.len();
            if start > 1 {
                out.push(b',');
            }
            serde_json::to_writer(&mut out, &id).ok()?;
            out.push(b':');
            serde_json::to_writer(&mut out, &account).ok()?;
            if out.len() >= INPUT_BYTES {
                out.truncate(start);
                break;
            }
        }
        out.push(b'}');
        Some(out)
    }

    pub(crate) fn restore(bytes: &[u8], now: DateTime<Utc>) -> Option<Self> {
        if bytes.len() > INPUT_BYTES {
            return None;
        }
        let mut state = Self {
            accounts: serde_json::from_slice(bytes).ok()?,
        };
        if state.accounts.len() > MAX_ACCOUNTS {
            return None;
        }
        state.prune_checkpoint(now);
        Some(state)
    }

    // A crash can leave quota.json newer than the display checkpoint. Use
    // that evidence only to invalidate an old period, never as a fresh step.
    pub(crate) fn check_period(
        &mut self,
        id: &str,
        name: &str,
        at: DateTime<Utc>,
        reset: Option<DateTime<Utc>>,
        used: Option<f64>,
    ) {
        let Some(a) = self.accounts.get_mut(id) else {
            return;
        };
        if let Some(w) = a.windows.get(name)
            && at >= w.last_event_at
            && (stable_reset(w.reset_at, reset, at) != w.reset_at
                || used
                    .zip(w.track.as_ref())
                    .is_some_and(|(p, t)| p < t.last().value))
        {
            a.windows.remove(name);
        }
    }

    fn prune_checkpoint(&mut self, now: DateTime<Utc>) {
        let cutoff = now - Duration::seconds(RECENT_SECONDS);
        self.accounts.retain(|id, a| {
            if AccountId::try_from(id.clone()).is_err()
                || a.last_observed > now
                || a.windows.len() > MAX_WINDOWS_PER_ACCOUNT
            {
                return false;
            }
            a.windows.retain(|name, w| {
                window_seconds(name) == Some(w.window_seconds)
                    && w.last_event_at <= a.last_observed
                    && !w.awaiting_usage
                    && w.reset_at.is_none_or(|reset| reset > now)
                    && w.track
                        .as_ref()
                        .is_some_and(|t| t.valid_series(false, cutoff, w.last_event_at))
            });
            if !a
                .credit
                .as_ref()
                .is_some_and(|t| t.valid_series(true, cutoff, a.last_observed))
            {
                a.credit = None;
                a.pending_credit = None;
            } else if let (Some(t), Some(p)) = (&a.credit, &a.pending_credit)
                && !(p.at > t.last().at
                    && p.at <= a.last_observed
                    && p.value > t.last().value
                    && p.value.is_finite()
                    && t.samples
                        .iter()
                        .any(|s| p.at - s.at <= CREDIT_REORDER_WINDOW && s.value >= p.value))
            {
                return false;
            }
            a.credit.is_some() || !a.windows.is_empty()
        });
    }
}

impl Track {
    fn valid_series(&self, credit: bool, cutoff: DateTime<Utc>, until: DateTime<Utc>) -> bool {
        let Some(first) = self.samples.front() else {
            return false;
        };
        self.samples.len() <= MAX_SAMPLES_PER_SERIES
            && first.at >= self.segment_start
            && self.last().at > cutoff
            && self.last().at <= until
            && self
                .samples
                .iter()
                .all(|s| s.value.is_finite() && s.value >= 0. && (credit || s.value <= 100.))
            && self
                .samples
                .iter()
                .zip(self.samples.iter().skip(1))
                .all(|(a, b)| {
                    a.at < b.at
                        && if credit {
                            a.value >= b.value
                        } else {
                            a.value <= b.value
                        }
                })
            && self.positive_steps.len() <= 2
            && self
                .positive_steps
                .iter()
                .all(|at| *at > self.segment_start && *at <= self.last().at)
            && self
                .positive_steps
                .iter()
                .zip(self.positive_steps.iter().skip(1))
                .all(|(a, b)| a < b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "cx-abcdef";

    #[test]
    fn forecast_checkpoint_preserves_pending_credit_and_rejects_stale_or_invalid_series() {
        let now = Utc::now();
        let mut f = Forecasts::default();
        for (minutes, balance) in [(15, 100.), (2, 90.), (1, 80.), (0, 90.)] {
            f.observe_credit(ID, balance, now - Duration::minutes(minutes));
        }
        let bytes = f.clone().checkpoint(now).unwrap();
        let mut restored = Forecasts::restore(&bytes, now).unwrap();
        assert_eq!(restored.view(ID, now, None), f.view(ID, now, None));
        restored.observe_credit(ID, 120., now + Duration::seconds(1));
        assert_eq!(
            restored
                .view(ID, now + Duration::seconds(1), None)
                .credit
                .unwrap()
                .recent_credits_per_hour,
            None
        );
        for time in [now - Duration::seconds(1), now + Duration::minutes(31)] {
            assert!(
                Forecasts::restore(&bytes, time)
                    .unwrap()
                    .accounts
                    .is_empty()
            );
        }
        let mut malformed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        malformed[ID]["credit"]["samples"] = serde_json::json!([]);
        assert!(
            Forecasts::restore(&serde_json::to_vec(&malformed).unwrap(), now)
                .unwrap()
                .accounts
                .is_empty()
        );
        assert!(Forecasts::restore(b"invalid", now).is_none());
        assert!(Forecasts::restore(&vec![0; INPUT_BYTES + 1], now).is_none());
    }

    #[test]
    fn forecast_checkpoint_equal_fractional_observation_keeps_the_rate() {
        let now = Utc::now();
        let mut f = Forecasts::default();
        let latest = 94.52706955539223;
        for (minutes, used) in [(12, 92.), (6, 93.), (0, latest)] {
            f.observe(ID, "5h", used, None, now - Duration::minutes(minutes));
        }
        let mut restored = Forecasts::restore(&f.clone().checkpoint(now).unwrap(), now).unwrap();
        let later = now + Duration::seconds(5);
        restored.observe(ID, "5h", latest, None, later);
        f.observe(ID, "5h", latest, None, later);
        assert_eq!(restored.view(ID, later, None), f.view(ID, later, None));
    }

    #[test]
    fn forecast_checkpoint_rejects_newer_incompatible_quota_without_creating_a_sample() {
        let now = Utc::now();
        let mut f = Forecasts::default();
        let reset = now + Duration::hours(2);
        f.observe(ID, "5h", 50., Some(reset), now - Duration::minutes(1));
        f.check_period(
            ID,
            "5h",
            now,
            Some(reset + Duration::milliseconds(500)),
            Some(51.),
        );
        assert_eq!(f.view(ID, now, None).windows[0].used_pct, 50.);
        f.check_period(ID, "5h", now, Some(reset + Duration::hours(1)), None);
        assert!(f.view(ID, now, None).windows.is_empty());
    }

    #[test]
    fn forecast_checkpoint_never_reuses_a_previous_quota_period() {
        let now = Utc::now();
        let mut f = Forecasts::default();
        for name in ["5h", "7d"] {
            f.observe(ID, name, 55., Some(now), now - Duration::minutes(5));
        }
        f.observe_reset(ID, "7d", now + Duration::days(7), now);
        let restored = Forecasts::restore(&f.checkpoint(now).unwrap(), now).unwrap();
        assert!(restored.view(ID, now, None).windows.is_empty());
    }
}
