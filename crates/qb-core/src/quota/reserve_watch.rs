//! D41 visibility: one activity event and log line per C7.5 reserve-block
//! transition, and a warning when a block without a crossing persists.
use crate::accounts::health::{ReserveBlock, ReserveCause};
use crate::accounts::{Account, UserState};
use crate::dashboard::history::{ActivityData, ActivityInput, ActivityKind};
use chrono::{DateTime, Duration, Utc};
use std::collections::BTreeMap;
use std::sync::Mutex;

struct Tracked {
    key: (bool, ReserveCause, Option<DateTime<Utc>>),
    since: DateTime<Utc>,
    warned: bool,
}

#[derive(Default)]
pub(super) struct ReserveWatch {
    states: Mutex<BTreeMap<String, Tracked>>,
}

/// What one observation pass decided for an account; returned for tests.
#[derive(Debug, PartialEq)]
pub(super) enum Transition {
    Blocked(ReserveBlock),
    Cleared,
    Persisting,
}

impl ReserveWatch {
    /// `stale_after` is two poll intervals: a block other than a crossing that
    /// lasts longer means refreshes are not restoring the evidence.
    pub(super) fn observe(
        &self,
        accounts: &[Account],
        snapshot: impl Fn(&str) -> Option<serde_json::Value>,
        stale_after: Duration,
        now: DateTime<Utc>,
        mut emit: impl FnMut(ActivityInput),
    ) -> Vec<(String, Transition)> {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.retain(|id, _| accounts.iter().any(|a| &a.id == id));
        let mut out = Vec::new();
        for account in accounts {
            let block = (account.user_state == UserState::Active
                && (account.reserve_5h > 0 || account.reserve_7d > 0)
                && account.eligible_at(None, now))
            .then(|| account.reserve_block(snapshot(&account.id).as_ref(), now))
            .flatten();
            let previous = states.get(&account.id).map(|t| t.key);
            match block {
                None => {
                    if states.remove(&account.id).is_some() {
                        tracing::info!(account = %account.id, "reserve block cleared");
                        emit(input(account, ActivityKind::ReserveCleared, None, now));
                        out.push((account.id.clone(), Transition::Cleared));
                    }
                }
                Some(block) => {
                    let key = (block.weekly, block.cause, block.reset_at);
                    if previous == Some(key) {
                        let tracked = states.get_mut(&account.id).expect("tracked state");
                        if block.cause != ReserveCause::Crossed
                            && !tracked.warned
                            && now - tracked.since > stale_after
                        {
                            tracked.warned = true;
                            tracing::warn!(
                                account = %account.id,
                                evidence = block.detail(),
                                "reserve block persists without fresh usage evidence"
                            );
                        }
                        out.push((account.id.clone(), Transition::Persisting));
                        continue;
                    }
                    tracing::warn!(
                        account = %account.id,
                        evidence = block.detail(),
                        reset_at = ?block.reset_at,
                        overshoot_pct = ?block.overshoot(),
                        "reserve blocks new requests on this account"
                    );
                    emit(input(
                        account,
                        ActivityKind::ReserveBlocked,
                        Some(&block),
                        now,
                    ));
                    states.insert(
                        account.id.clone(),
                        Tracked {
                            key,
                            since: now,
                            warned: false,
                        },
                    );
                    out.push((account.id.clone(), Transition::Blocked(block)));
                }
            }
        }
        out
    }
}

fn input(
    account: &Account,
    kind: ActivityKind,
    block: Option<&ReserveBlock>,
    now: DateTime<Utc>,
) -> ActivityInput {
    ActivityInput {
        ts: now,
        kind,
        provider: account.provider,
        account: account.id.clone().try_into().ok(),
        account_to: None,
        notable: kind == ActivityKind::ReserveBlocked,
        data: ActivityData {
            window: block.and_then(|b| b.window().to_owned().try_into().ok()),
            reset_at: block.and_then(|b| b.reset_at),
            reserve: block.map(|b| qb_proto::history_response::ReserveFacts {
                cause: b.cause.as_str().into(),
                reserve_pct: u32::from(b.reserve),
                remaining_pct: b.remaining,
                overshoot_pct: b.overshoot(),
            }),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Provider;
    use serde_json::json;

    fn account() -> Account {
        let mut account = crate::accounts::health::tests::fixture();
        account.provider = Provider::Claude;
        account.reserve_5h = 30;
        account
    }

    #[test]
    fn d41_reserve_transitions_emit_once_with_cause_window_and_overshoot() {
        let watch = ReserveWatch::default();
        let account = account();
        let now = Utc::now();
        let reset = now + Duration::hours(2);
        let snapshot = |used: f64, observed: DateTime<Utc>| {
            json!({"observed_at": observed, "windows":[
                {"name":"5h","used_pct":used,"observed_at":observed,"reset_at":reset}
            ]})
        };
        let mut events = Vec::new();
        let run = |value: serde_json::Value, at, events: &mut Vec<ActivityInput>| {
            watch.observe(
                std::slice::from_ref(&account),
                |_| Some(value.clone()),
                Duration::minutes(10),
                at,
                |e| events.push(e),
            )
        };
        assert!(run(snapshot(40.0, now), now, &mut events).is_empty());
        let crossed = run(snapshot(73.0, now), now, &mut events);
        assert!(
            matches!(&crossed[0].1, Transition::Blocked(b) if b.cause == ReserveCause::Crossed)
        );
        // A changed percentage within the same crossing is the same block.
        let again = run(snapshot(80.0, now), now, &mut events);
        assert_eq!(again[0].1, Transition::Persisting);
        assert_eq!(events.len(), 1);
        let facts = events[0].data.reserve.as_ref().unwrap();
        assert_eq!((facts.cause.as_str(), facts.reserve_pct), ("crossed", 30));
        assert_eq!(facts.overshoot_pct, Some(3.0));
        assert_eq!(
            events[0].data.window.as_ref().map(|w| w.as_str()),
            Some("5h")
        );
        assert_eq!(events[0].data.reset_at, Some(reset));
        let cleared = run(snapshot(10.0, now), now, &mut events);
        assert_eq!(cleared[0].1, Transition::Cleared);
        assert_eq!(events[1].kind, ActivityKind::ReserveCleared);
    }
}
