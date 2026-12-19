//! Observation-only P5 comparison. The persisted DTO consists exclusively of UTC
//! hour numbers and aggregate counters. Session usage is process-local.
use super::{Data, kernel};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

const HOURS: i64 = 168;
const SESSION_LIMIT: usize = 256;
const FILE_LIMIT: u64 = 64 * 1024;

#[derive(Default)]
pub(crate) struct SessionBurn {
    sessions: BTreeMap<[u8; 32], SessionSamples>,
}

struct SessionSamples {
    first: i64,
    last: i64,
    minutes: VecDeque<(i64, Option<u64>)>,
}

fn digest(key: &str) -> [u8; 32] {
    Sha256::digest(super::group(key).as_bytes()).into()
}

impl SessionBurn {
    // Only R21's presently measured unit (uncached input) is interchangeable
    // with its per-window sizing estimate. Missing/retried usage is unknown.
    pub(crate) fn observe(
        &mut self,
        key: &str,
        record: &crate::observability::RequestRecord,
        now: DateTime<Utc>,
    ) {
        if record.attempts == 0 && record.attempt_details.is_empty() {
            return;
        }
        let minute = now.timestamp().div_euclid(60);
        self.sessions
            .retain(|_, s| s.last >= minute - 60 && s.last <= minute);
        let key = digest(key);
        if !self.sessions.contains_key(&key) && self.sessions.len() >= SESSION_LIMIT {
            return;
        }
        let tokens = if record.attempts == 1 && record.attempt_details.len() <= 1 {
            record.cache_usage.and_then(|u| u.input_tokens)
        } else {
            None
        };
        let samples = self.sessions.entry(key).or_insert_with(|| SessionSamples {
            first: minute,
            last: minute,
            minutes: VecDeque::new(),
        });
        samples.last = minute;
        while samples
            .minutes
            .front()
            .is_some_and(|(at, _)| *at < minute - 60)
        {
            samples.minutes.pop_front();
        }
        if let Some((_, total)) = samples.minutes.back_mut().filter(|(at, _)| *at == minute) {
            *total = total.zip(tokens).and_then(|(a, b)| a.checked_add(b));
        } else {
            samples.minutes.push_back((minute, tokens));
        }
    }

    pub(crate) fn hourly_tokens(&self, key: &str, now: DateTime<Utc>) -> Option<f64> {
        let minute = now.timestamp().div_euclid(60);
        let samples = self.sessions.get(&digest(key))?;
        if samples.first > minute - 60 || samples.last < minute - 5 || samples.last > minute {
            return None;
        }
        // Both edge minutes are included conservatively (at most 61 minutes).
        let tokens = samples
            .minutes
            .iter()
            .filter(|(at, _)| *at >= minute - 60)
            .try_fold(0u64, |total, (_, tokens)| total.checked_add((*tokens)?))?;
        (tokens > 0).then_some(tokens as f64)
    }
}

#[derive(Default)]
pub(super) struct Runways {
    pub(super) full: BTreeMap<String, bool>,
    pub(super) account_only: BTreeMap<String, bool>,
}

pub(super) fn runways(
    table: &super::BindingTable,
    data: &Data,
    inputs: &kernel::DecisionInputs,
    account_only: bool,
) -> Runways {
    use kernel::selection_capacity as capacity;

    let Some(observability) = table
        .move_accounting
        .try_lock()
        .ok()
        .and_then(|slot| slot.as_ref()?.upgrade())
    else {
        return Runways::default();
    };
    let tokens = inputs
        .key
        .as_deref()
        .and_then(|key| observability.placement_shadow_session_burn(key, inputs.now));
    if tokens.is_none() && !account_only {
        return Runways::default();
    }
    let Some(selection) = inputs.selection.as_deref() else {
        return Runways::default();
    };
    let mut runways = Runways::default();
    for candidate in &selection.candidates {
        let id = &candidate.account.id;
        let result = (|| {
            let forecast = observability.dashboard().try_placement_usage_forecast(
                id,
                inputs.now,
                data.count_changes.get(id).copied(),
            )?;
            let quota = candidate.quota.as_ref()?;
            let projected = kernel::selection_metrics::projected_windows_for(inputs, candidate)?;
            if projected.is_empty()
                || projected.len() > 16
                || !capacity::compatible(&candidate.account, quota, inputs.now)
            {
                return None;
            }
            let facts = selection
                .metrics
                .capacity
                .as_ref()
                .and_then(|capacities| capacities.get(id))
                .filter(|facts| {
                    tokens.is_some()
                        && facts.valid()
                        && facts.provider == candidate.account.provider
                        && candidate.account.plan.as_deref() == Some(facts.plan.as_str())
                });
            let mut full = tokens.zip(facts).map(|_| true);
            let mut baseline = true;
            for (name, usage) in projected {
                if !capacity::supported(&name) {
                    return None;
                }
                let mut matching = quota["windows"]
                    .as_array()?
                    .iter()
                    .filter(|w| w["name"].as_str() == Some(name.as_str()));
                let raw = matching.next()?;
                if matching.next().is_some() {
                    return None;
                }
                let weekly = super::account_window(candidate.account.provider, raw)?;
                let (at, reset, used) = capacity::observation(raw, inputs.now)?;
                let window = forecast.windows.iter().find(|window| window.name == name)?;
                // Require the same actual observation/reset generation and a stable
                // load regime. A display estimate from another observation may lag.
                if usage < used
                    || window.observed_at != at
                    || window.reset_at != Some(reset)
                    || window.used_pct != used
                    || window.awaiting_usage
                    || window.changing
                    || window.truncated
                {
                    return None;
                }
                let rate = window.recent_pct_per_hour?;
                let reserve = f64::from(if weekly {
                    candidate.account.reserve_7d
                } else {
                    candidate.account.reserve_5h
                });
                let hours = ((reset - inputs.now).num_milliseconds() as f64 / 3_600_000.).min(1.);
                baseline &= fits_rate(usage, reserve, rate, hours)?;
                full = full.and_then(|pass| {
                    let samples = &facts?.windows.get(&name)?.samples;
                    let size = fresh_median(samples, at, reset)?;
                    Some(pass & fits(usage, reserve, rate, tokens?, size, hours)?)
                });
            }
            Some((baseline, full))
        })();
        if let Some((baseline, full)) = result {
            if account_only {
                runways.account_only.insert(id.clone(), baseline);
            }
            if let Some(full) = full {
                runways.full.insert(id.clone(), full);
            }
        }
    }
    runways
}

fn fresh_median(
    samples: &[kernel::selection_capacity::CapacitySample],
    at: DateTime<Utc>,
    reset: DateTime<Utc>,
) -> Option<f64> {
    let mut ratios: Vec<_> = samples
        .iter()
        .filter(|s| {
            s.end_at <= at && s.reset_at == reset && at - s.end_at <= chrono::Duration::hours(24)
        })
        .map(|s| s.input_tokens as f64 / s.used_pct_delta)
        .collect();
    if ratios.len() < 3 {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    let mid = ratios.len() / 2;
    Some(if ratios.len().is_multiple_of(2) {
        ratios[mid - 1] / 2. + ratios[mid] / 2.
    } else {
        ratios[mid]
    })
}

fn fits(
    used: f64,
    reserve: f64,
    account_rate: f64,
    tokens: f64,
    size: f64,
    hours: f64,
) -> Option<bool> {
    if [account_rate, tokens, size]
        .iter()
        .any(|v| !v.is_finite() || *v < 0.)
        || size == 0.
    {
        return None;
    }
    fits_rate(used, reserve, account_rate + tokens / size, hours)
}

fn fits_rate(used: f64, reserve: f64, rate: f64, hours: f64) -> Option<bool> {
    if [used, reserve, rate, hours]
        .iter()
        .any(|v| !v.is_finite() || *v < 0.)
        || hours == 0.
    {
        return None;
    }
    Some(used + rate * hours < 100. - reserve)
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Counters {
    decisions: u64,
    comparable: u64,
    different: u64,
    unknown: u64,
    #[serde(default)]
    missed: u64,
    #[serde(default)]
    account_only_decisions: u64,
    #[serde(default)]
    account_only_comparable: u64,
    #[serde(default)]
    account_only_different: u64,
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Summary {
    hours: BTreeMap<i64, Counters>,
    #[serde(skip)]
    dirty: bool,
}

impl Summary {
    pub(super) fn load(path: &Path) -> Self {
        use std::io::Read;
        std::fs::File::open(path)
            .ok()
            .and_then(|file| {
                let mut bytes = Vec::new();
                file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 > FILE_LIMIT {
                    return None;
                }
                serde_json::from_slice::<Self>(&bytes).ok()
            })
            .filter(|s| s.hours.len() <= HOURS as usize)
            .unwrap_or_default()
    }
    fn retain(&mut self, hour: i64) {
        let previous = self.hours.len();
        self.hours.retain(|at, _| *at > hour - HOURS && *at <= hour);
        self.dirty |= self.hours.len() != previous;
    }
    pub(super) fn record(&mut self, now: DateTime<Utc>, compared: Option<bool>) {
        let hour = now.timestamp().div_euclid(3600);
        self.retain(hour);
        let counters = self.hours.entry(hour).or_default();
        counters.decisions = counters.decisions.saturating_add(1);
        if let Some(different) = compared {
            counters.comparable = counters.comparable.saturating_add(1);
            counters.different = counters.different.saturating_add(u64::from(different));
        } else {
            counters.unknown = counters.unknown.saturating_add(1);
        }
        self.dirty = true;
    }
    // Account-only comparisons have a separate denominator: new root proposals
    // whose full session projection may be unknown. Summary lock misses are
    // recorded in the general missed counter, since their root type is unknown.
    pub(super) fn record_account_only(&mut self, now: DateTime<Utc>, compared: Option<bool>) {
        let hour = now.timestamp().div_euclid(3600);
        self.retain(hour);
        let counters = self.hours.entry(hour).or_default();
        counters.account_only_decisions = counters.account_only_decisions.saturating_add(1);
        if let Some(different) = compared {
            counters.account_only_comparable = counters.account_only_comparable.saturating_add(1);
            counters.account_only_different = counters
                .account_only_different
                .saturating_add(u64::from(different));
        }
        self.dirty = true;
    }
    pub(super) fn record_missed(&mut self, now: DateTime<Utc>, count: u64) {
        if count == 0 {
            return;
        }
        let hour = now.timestamp().div_euclid(3600);
        self.retain(hour);
        let counters = self.hours.entry(hour).or_default();
        counters.decisions = counters.decisions.saturating_add(count);
        counters.unknown = counters.unknown.saturating_add(count);
        counters.missed = counters.missed.saturating_add(count);
        self.dirty = true;
    }
    pub(super) fn flush(&mut self, path: &Path, now: DateTime<Utc>) -> std::io::Result<()> {
        self.retain(now.timestamp().div_euclid(3600));
        if self.dirty {
            let bytes = serde_json::to_vec(self)?;
            super::atomic_write(path, &bytes)?;
            self.dirty = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_burn_requires_recent_complete_history_and_normalizes_child_keys() {
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let minute = now.timestamp().div_euclid(60);
        let root_key = "claude:root";
        let mut burn = SessionBurn::default();
        burn.sessions.insert(
            digest(root_key),
            SessionSamples {
                first: minute - 70,
                last: minute,
                minutes: VecDeque::from([
                    (minute - 61, Some(70)),
                    (minute - 40, Some(20)),
                    (minute, Some(30)),
                ]),
            },
        );
        assert_eq!(
            burn.hourly_tokens("claude:root:agent:child", now),
            Some(50.)
        );
        assert_eq!(
            burn.hourly_tokens(root_key, now + chrono::Duration::minutes(6)),
            None
        );
        burn.sessions
            .get_mut(&digest(root_key))
            .unwrap()
            .minutes
            .push_back((minute, None));
        assert_eq!(burn.hourly_tokens(root_key, now), None);
        assert_eq!(burn.hourly_tokens("claude:unobserved", now), None);
    }

    #[test]
    fn reserve_and_runway_are_window_specific() {
        assert_eq!(fits(56., 30., 5., 100., 10., 1.), Some(false));
        assert_eq!(fits(56., 15., 5., 100., 10., 1.), Some(true));
        assert_eq!(fits(56., 30., 5., 100., 10., 0.5), Some(true));
        assert_eq!(fits(56., 30., f64::NAN, 100., 10., 1.), None);
        assert_eq!(fits(56., 30., 5., 100., 0., 1.), None);
    }
    #[test]
    fn fresh_median_ignores_stale_future_and_prior_reset_samples() {
        use kernel::selection_capacity::CapacitySample;
        let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let reset = at + chrono::Duration::hours(2);
        let sample = |end_at, reset_at, input_tokens| CapacitySample {
            input_tokens,
            used_pct_delta: 1.,
            start_at: end_at - chrono::Duration::minutes(1),
            end_at,
            reset_at,
        };
        let samples = [
            sample(at - chrono::Duration::hours(25), reset, 1),
            sample(
                at - chrono::Duration::hours(4),
                at - chrono::Duration::hours(3),
                1,
            ),
            sample(at - chrono::Duration::hours(2), reset, 10),
            sample(at - chrono::Duration::hours(1), reset, 30),
            sample(at, reset, 20),
            sample(at + chrono::Duration::minutes(1), reset, 1),
        ];
        assert_eq!(fresh_median(&samples, at, reset), Some(20.));
        assert_eq!(fresh_median(&samples[..4], at, reset), None);
        assert_eq!(fresh_median(&samples[..5], at, reset), Some(20.));
    }

    #[test]
    fn account_only_counters_are_independent_of_full_comparison() {
        let mut s = Summary::default();
        let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let hour = at.timestamp().div_euclid(3600);
        // No session burn or R21 sizing is needed to distinguish these two
        // accounts by their observed burn over the next hour.
        assert_eq!(fits_rate(65., 30., 6., 1.), Some(false));
        assert_eq!(fits_rate(60., 30., 6., 1.), Some(true));
        assert_eq!(fits_rate(65., 30., 6., 0.5), Some(true));
        assert_eq!(fits_rate(65., 30., f64::NAN, 1.), None);
        for comparison in [Some(true), Some(false), None] {
            s.record(at, None);
            s.record_account_only(at, comparison);
        }
        s.record_missed(at, 1);
        let row = &s.hours[&hour];
        assert_eq!(row.decisions, 4);
        assert_eq!(row.comparable, 0);
        assert_eq!(row.different, 0);
        assert_eq!(row.unknown, 4);
        assert_eq!(row.missed, 1);
        assert_eq!(row.account_only_decisions, 3);
        assert_eq!(row.account_only_comparable, 2);
        assert_eq!(row.account_only_different, 1);
    }

    #[test]
    fn older_summary_defaults_account_only_counters_to_zero() {
        let summary: Summary = serde_json::from_value(serde_json::json!({
            "hours": {
                "472222": {"decisions": 9, "comparable": 1, "different": 1, "unknown": 8, "missed": 2}
            }
        })).unwrap();
        let row = &summary.hours[&472222];
        assert_eq!(row.decisions, 9);
        assert_eq!(row.different, 1);
        assert_eq!(row.missed, 2);
        assert_eq!(row.account_only_decisions, 0);
        assert_eq!(row.account_only_comparable, 0);
        assert_eq!(row.account_only_different, 0);
    }

    #[test]
    fn summary_keeps_seven_days_of_counts_only() {
        let mut s = Summary::default();
        let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        s.record(at, Some(true));
        s.record(at, Some(false));
        s.record(at, None);
        let hour = at.timestamp().div_euclid(3600);
        assert_eq!(s.hours[&hour].decisions, 3);
        assert_eq!(s.hours[&hour].comparable, 2);
        assert_eq!(s.hours[&hour].different, 1);
        assert_eq!(s.hours[&hour].unknown, 1);
        s.record(at + chrono::Duration::hours(HOURS), None);
        assert_eq!(s.hours.len(), 1);
        let value = serde_json::to_value(&s).unwrap();
        let counters = value["hours"].as_object().unwrap().values().next().unwrap();
        assert_eq!(counters.as_object().unwrap().len(), 8);
    }
}
