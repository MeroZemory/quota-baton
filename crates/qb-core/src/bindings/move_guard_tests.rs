use super::tests::{candidate, fixture_dir};
use super::*;
use crate::debug_pin::DebugPins;
use std::sync::atomic::AtomicUsize;

fn pick(
    table: &Arc<BindingTable>,
    key: &str,
    candidates: &[Candidate],
    pin: &str,
    now: DateTime<Utc>,
    admit: impl FnOnce(&str) -> bool,
) -> Decision {
    let pins = DebugPins::default();
    pins.set(Provider::Claude, Some(key.into()), pin.into());
    let proof = pins.selection(Provider::Claude, Some(key)).unwrap();
    // This direct fixture models a current observation at each call.
    // Pin authority is separate from source health and observation freshness.
    table.choose_with_hold_at_admitted_proof(
        Provider::Claude,
        Some(key),
        None,
        None,
        candidates,
        candidates,
        MoveObservations::same(MoveObservation::before_collection()),
        Some(pin),
        100,
        false,
        false,
        now,
        None,
        |id| admit(id).then(|| DispatchAdmission::ordinary().with_pin(Some(proof))),
    )
}
fn selected(decision: Decision) -> String {
    match decision {
        Decision::Selected { account, .. } => account,
        other => panic!("expected placement: {other:?}"),
    }
}

fn pick_snapshot(
    table: &Arc<BindingTable>,
    key: &str,
    candidates: &[Candidate],
    evidence: &[Candidate],
    observations: MoveObservations,
    now: DateTime<Utc>,
    calls: &AtomicUsize,
) -> Decision {
    let pins = DebugPins::default();
    pins.set(
        Provider::Claude,
        Some(key.into()),
        candidates[0].account.id.clone(),
    );
    let proof = pins.selection(Provider::Claude, Some(key)).unwrap();
    table.choose_with_hold_at_admitted_proof(
        Provider::Claude,
        Some(key),
        None,
        None,
        candidates,
        evidence,
        observations,
        Some(&candidates[0].account.id),
        100,
        false,
        false,
        now,
        None,
        |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(DispatchAdmission::ordinary().with_pin(Some(proof)))
        },
    )
}

#[test]
fn r14_old_cooling_snapshot_before_arrival_cannot_authorize_another_move() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let key = "claude:prearrival-source";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    let old_observed = MoveObservation::before_collection();
    let mut old = cs.clone();
    old[1].account.apply_health_signal(
        HealthSignal::Cooling {
            reason: HealthReason::Payment,
            until: now + chrono::Duration::hours(6),
            scope: "account".into(),
        },
        now,
    );
    // A different request observes B recovered Ready and commits A -> B.
    selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
    let calls = AtomicUsize::new(0);
    assert!(matches!(
        pick_snapshot(
            &table,
            key,
            &old[2..],
            &old,
            MoveObservations::same(old_observed),
            now,
            &calls
        ),
        Decision::MoveHeld { .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(table.current(Some(key)), Some(cs[1].account.id.clone()));

    // A real new failure after arrival still qualifies at the default budget.
    let fresh_observed = MoveObservation::before_collection();
    let mut fresh = cs.clone();
    fresh[1].account.apply_health_signal(
        HealthSignal::Cooling {
            reason: HealthReason::Payment,
            until: now + chrono::Duration::hours(6),
            scope: "account".into(),
        },
        now,
    );
    assert_eq!(
        selected(pick_snapshot(
            &table,
            key,
            &fresh[2..],
            &fresh,
            MoveObservations::same(fresh_observed),
            now,
            &calls
        )),
        cs[2].account.id
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn r14_old_ready_destination_before_departure_cannot_prove_recovery() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let mut cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
    ];
    let key = "claude:predeparture-target";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    let old_observed = MoveObservation::before_collection();
    let old_ready = [cs[0].clone()];
    cs[0].account.apply_health_signal(
        HealthSignal::Cooling {
            reason: HealthReason::Payment,
            until: now + chrono::Duration::hours(6),
            scope: "account".into(),
        },
        now,
    );
    selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
    // Isolate return protection after the ten-minute session budget expires.
    let later = now + chrono::Duration::minutes(11);
    let calls = AtomicUsize::new(0);
    let source_observed = MoveObservation::before_collection();
    assert!(matches!(
        pick_snapshot(
            &table,
            key,
            &old_ready,
            &cs,
            MoveObservations {
                source: source_observed,
                target: old_observed,
                refreshed: false,
            },
            later,
            &calls
        ),
        Decision::MoveHeld { .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(table.current(Some(key)), Some(cs[1].account.id.clone()));

    let recovered_observed = MoveObservation::before_collection();
    cs[0].account.health = Health::Ready;
    cs[0].account.payment_until = None;
    cs[0].account.payment_failures = 0;
    let recovered_ready = [cs[0].clone()];
    assert_eq!(
        selected(pick_snapshot(
            &table,
            key,
            &recovered_ready,
            &cs,
            MoveObservations {
                source: source_observed,
                target: recovered_observed,
                refreshed: false,
            },
            later,
            &calls
        )),
        cs[0].account.id
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn r14_real_selection_checks_before_target_admission_and_preserves_affinity() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = events.clone();
    table.set_move_guard_observer(Arc::new(move |e| observed.lock().unwrap().push(e.clone())));
    let key = "claude:guard-test";
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true)),
        cs[0].account.id
    );
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true)),
        cs[1].account.id
    );
    // Child aliases share the root's successful move budget.
    assert_eq!(
        selected(pick(
            &table,
            "claude:guard-test:agent:child",
            &cs,
            &cs[2].account.id,
            now,
            |id| {
                assert_eq!(id, cs[1].account.id);
                true
            }
        )),
        cs[1].account.id
    );
    assert_eq!(
        table.current(Some(key)).as_deref(),
        Some(cs[1].account.id.as_str())
    );
    assert_eq!(
        events.lock().unwrap().last().unwrap().reason,
        "session_ten_minutes"
    );
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[0].account.id, now, |id| {
            assert_eq!(id, cs[1].account.id);
            true
        })),
        cs[1].account.id
    );
    assert_eq!(events.lock().unwrap().last().unwrap().reason, "ping_pong");
}

#[test]
fn r14_failed_admission_never_consumes_budget_and_forced_refusal_never_admits() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let key = "claude:admit-test";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    assert!(matches!(
        pick(&table, key, &cs, &cs[1].account.id, now, |_| false),
        Decision::None
    ));
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true)),
        cs[1].account.id
    );
    let calls = AtomicUsize::new(0);
    // Source was excluded for this retry: absence cannot grant fresh evidence.
    assert!(matches!(
        pick(&table, key, &cs[2..], &cs[2].account.id, now, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            true
        }),
        Decision::MoveHeld { .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        table.current(Some(key)).as_deref(),
        Some(cs[1].account.id.as_str())
    );
}

#[test]
fn r14_no_source_evidence_cannot_prove_changed_return_destination() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let a = candidate("cl-111111", 10., 10, 2);
    let b = candidate("cl-222222", 20., 20, 3);
    let key = "claude:missing-evidence";
    selected(pick(
        &table,
        key,
        std::slice::from_ref(&a),
        &a.account.id,
        now,
        |_| true,
    ));
    selected(pick(
        &table,
        key,
        std::slice::from_ref(&b),
        &b.account.id,
        now,
        |_| true,
    ));
    let later = now + chrono::Duration::minutes(11);
    assert!(matches!(
        pick(
            &table,
            key,
            std::slice::from_ref(&a),
            &a.account.id,
            later,
            |_| panic!("must refuse")
        ),
        Decision::MoveHeld { .. }
    ));
}

#[test]
fn r14_observed_limit_is_fresh_unusable_evidence_not_guard_keep() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let mut cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let key = "claude:fresh-quota";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
    cs[1].quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(100);
    // Metadata remains Ready. The same effective limit used by selection must
    // grant the fresh-unusable exception rather than keep an exhausted source.
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[2].account.id, now, |id| {
            assert_eq!(id, cs[2].account.id);
            true
        })),
        cs[2].account.id
    );
}

#[test]
fn r14_excluded_source_needs_fresh_unusable_evidence() {
    for state in ["unknown", "ready", "ready_changed", "payment", "quota"] {
        let root = fixture_dir();
        let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
        let now = Utc::now();
        let mut cs = [
            candidate("cl-111111", 10., 10, 2),
            candidate("cl-222222", 20., 20, 3),
            candidate("cl-333333", 30., 30, 4),
        ];
        let key = "claude:excluded-evidence";
        selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
        selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
        match state {
            "ready_changed" => {
                // A changed fingerprint without actual unusability cannot
                // authorize another move, even with a fresh source collection.
                let before = semantic_evidence(Some(&cs[1].account));
                cs[1].account.allow_credits = !cs[1].account.allow_credits;
                assert_ne!(semantic_evidence(Some(&cs[1].account)), before);
            }
            "payment" => {
                cs[1].account.apply_health_signal(
                    HealthSignal::Cooling {
                        reason: HealthReason::Payment,
                        until: now + chrono::Duration::hours(6),
                        scope: "account".into(),
                    },
                    now,
                );
            }
            "quota" => {
                cs[1].quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(100);
            }
            _ => {}
        }
        let evidence = if state == "unknown" { &[][..] } else { &cs[..] };
        assert_eq!(semantic_evidence(None), 0);
        let calls = AtomicUsize::new(0);
        let pins = DebugPins::default();
        pins.set(Provider::Claude, Some(key.into()), cs[2].account.id.clone());
        let proof = pins.selection(Provider::Claude, Some(key)).unwrap();
        let choice = table.choose_with_hold_at_admitted_proof(
            Provider::Claude,
            Some(key),
            None,
            None,
            &cs[2..], // The actual source B remains excluded from eligibility.
            evidence,
            MoveObservations::same(MoveObservation::before_collection()),
            Some(&cs[2].account.id),
            100,
            false,
            false,
            now,
            None,
            |id| {
                assert_eq!(id, cs[2].account.id);
                calls.fetch_add(1, Ordering::SeqCst);
                Some(DispatchAdmission::ordinary().with_pin(Some(proof)))
            },
        );
        if matches!(state, "payment" | "quota") {
            assert_eq!(selected(choice), cs[2].account.id, "{state}");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        } else {
            assert!(matches!(choice, Decision::MoveHeld { .. }), "{state}");
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(table.current(Some(key)), Some(cs[1].account.id.clone()));
        }
    }
}

#[test]
fn r14_global_refusal_does_not_keep_effectively_exhausted_source() {
    let root = fixture_dir();
    let mut cfg = RoutingConfig::default();
    cfg.move_guard.global_ten_minutes = 1;
    let table = BindingTable::new(root.path(), cfg).unwrap();
    let now = Utc::now();
    let mut cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let key = "claude:global-quota";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
    cs[1].quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(100);
    assert!(matches!(
        pick(&table, key, &cs, &cs[2].account.id, now, |_| panic!(
            "no source or target admission"
        )),
        Decision::MoveHeld { .. }
    ));
}

#[test]
fn r14_guard_veto_preserves_overload_mark() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let cs = [
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 30., 30, 4),
    ];
    let key = "claude:marked-guard";
    selected(pick(&table, key, &cs, &cs[0].account.id, now, |_| true));
    selected(pick(&table, key, &cs, &cs[1].account.id, now, |_| true));
    table.data.lock().unwrap().overload_marks.insert(
        key.into(),
        OverloadMark {
            expires: now + chrono::Duration::minutes(5),
            from: cs[1].account.id.clone(),
            target: cs[2].account.id.clone(),
        },
    );
    assert_eq!(
        selected(pick(&table, key, &cs, &cs[2].account.id, now, |_| true)),
        cs[1].account.id
    );
    assert!(table.data.lock().unwrap().overload_marks.contains_key(key));
}

// These fixtures exercise the real selection -> permit -> policy -> rebind path.
#[test]
fn r13_h_hold_timeout_preserves_committed_emergency_return_reason() {
    let (_root, table, mut cs, now) = r13_h_arrived_source();
    cs[1].account.user_state = UserState::Paused;
    cs[2].account.user_state = UserState::Paused;
    let decision = table.choose_with_hold_at_admitted_proof(
        Provider::Claude,
        Some("claude:r13-h"),
        None,
        None,
        &cs,
        &cs,
        MoveObservations::same(MoveObservation::before_collection()),
        None,
        100,
        false,
        true,
        now,
        None,
        |_| Some(DispatchAdmission::ordinary()),
    );
    match decision {
        Decision::Selected { account, moves, .. } => {
            assert_eq!(account, cs[0].account.id);
            assert_eq!(moves.len(), 1);
            assert_eq!(
                moves[0].reason,
                "ping_pong_return_forced_by_unusable_source"
            );
        }
        other => panic!("timed-out sole return: {other:?}"),
    }
    assert_eq!(table.move_guard.lock().unwrap().recent_moves(now).len(), 2);
}

fn r13_h_arrived_source() -> (
    tempfile::TempDir,
    Arc<BindingTable>,
    Vec<Candidate>,
    DateTime<Utc>,
) {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let now = Utc::now();
    let cs = vec![
        candidate("cl-111111", 10., 10, 2),
        candidate("cl-222222", 20., 20, 3),
        candidate("cl-333333", 90., 30, 4),
    ];
    selected(pick(
        &table,
        "claude:r13-h",
        &cs,
        &cs[0].account.id,
        now,
        |_| true,
    ));
    selected(pick(
        &table,
        "claude:r13-h",
        &cs,
        &cs[1].account.id,
        now,
        |_| true,
    ));
    (root, table, cs, now)
}
fn r13_h_recover(
    table: &Arc<BindingTable>,
    candidates: &[Candidate],
    sources: &[Candidate],
    observations: MoveObservations,
    now: DateTime<Utc>,
    admit: bool,
) -> Decision {
    table.choose_with_hold_at_admitted_proof(
        Provider::Claude,
        Some("claude:r13-h"),
        None,
        None,
        candidates,
        sources,
        observations,
        None,
        100,
        false,
        false,
        now,
        None,
        |_| admit.then(DispatchAdmission::ordinary),
    )
}
#[test]
fn r13_h_actual_sole_return_is_recorded_and_failed_admission_does_not_charge() {
    let (_root, table, mut cs, now) = r13_h_arrived_source();
    cs[1].account.user_state = UserState::Paused;
    cs[2].account.user_state = UserState::Paused;
    let observation = MoveObservations::same(MoveObservation::before_collection());
    assert!(matches!(
        r13_h_recover(&table, &cs, &cs, observation, now, false),
        Decision::None
    ));
    assert_eq!(table.move_guard.lock().unwrap().recent_moves(now).len(), 1);
    match r13_h_recover(&table, &cs, &cs, observation, now, true) {
        Decision::Selected { account, moves, .. } => {
            assert_eq!(account, cs[0].account.id);
            assert_eq!(moves.len(), 1);
            assert_eq!(
                moves[0].reason,
                "ping_pong_return_forced_by_unusable_source"
            );
        }
        other => panic!("sole return: {other:?}"),
    }
    assert_eq!(table.move_guard.lock().unwrap().recent_moves(now).len(), 2);
}
#[test]
fn r13_h_actual_alternative_is_chosen_and_source_only_alternative_vetoes_rescue() {
    for filtered in [false, true] {
        let (_root, table, mut cs, now) = r13_h_arrived_source();
        cs[1].account.user_state = UserState::Paused;
        let candidates = if filtered { &cs[..2] } else { &cs[..] };
        let decision = r13_h_recover(
            &table,
            candidates,
            &cs,
            MoveObservations::same(MoveObservation::before_collection()),
            now,
            true,
        );
        if filtered {
            assert!(matches!(decision, Decision::MoveHeld { .. }));
            assert_eq!(
                table.current(Some("claude:r13-h")),
                Some(cs[1].account.id.clone())
            );
        } else {
            assert_eq!(selected(decision), cs[2].account.id);
        }
    }
}
#[test]
fn r13_h_healthy_stale_and_untracked_sources_cannot_grant_sole_return() {
    for state in ["healthy", "stale", "untracked"] {
        let stale = MoveObservation::before_collection();
        let (_root, table, mut cs, now) = r13_h_arrived_source();
        cs[2].account.user_state = UserState::Paused;
        if state != "healthy" {
            cs[1].account.user_state = UserState::Paused;
        }
        let observations = match state {
            "stale" => MoveObservations::same(stale),
            "untracked" => MoveObservations::untracked(),
            _ => MoveObservations::same(MoveObservation::before_collection()),
        };
        let decision = r13_h_recover(&table, &cs[..1], &cs, observations, now, true);
        assert!(!matches!(decision, Decision::Selected { .. }), "{state}");
        assert_eq!(table.move_guard.lock().unwrap().recent_moves(now).len(), 1);
    }
}

/// D41 fixture (incident 2026-12-18): cl-b8da25 and cl-a7d3f0, with a 30%
/// reserve on a7d3f0's 5h (`weekly` false) or 7d window. The group `key`
/// first lands on b8da25 and then moves onto a7d3f0 at `now`, so any return
/// falls inside the 30-minute ping-pong window.
fn d41_arrived(
    weekly: bool,
    key: &str,
) -> (
    tempfile::TempDir,
    Arc<BindingTable>,
    Vec<Candidate>,
    DateTime<Utc>,
) {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let mut cs = vec![
        candidate("cl-b8da25", 10., 40, 3),
        candidate("cl-a7d3f0", 20., 40, 3),
    ];
    if weekly {
        cs[1].account.reserve_7d = 30;
    } else {
        cs[1].account.reserve_5h = 30;
    }
    // Candidates stamp their own observation time; decide after them.
    let now = Utc::now();
    assert_eq!(
        selected(pick(&table, key, &cs, "cl-b8da25", now, |_| true)),
        "cl-b8da25"
    );
    assert_eq!(
        selected(pick(&table, key, &cs, "cl-a7d3f0", now, |_| true)),
        "cl-a7d3f0"
    );
    (root, table, cs, now)
}

fn d41_window(c: &mut Candidate, weekly: bool) -> &mut serde_json::Value {
    &mut c.quota.as_mut().unwrap()["windows"][usize::from(weekly)]
}

fn d41_next(
    table: &Arc<BindingTable>,
    key: &str,
    cs: &[Candidate],
    hold_allowed: bool,
    now: DateTime<Utc>,
) -> Decision {
    d41_next_after(table, key, cs, hold_allowed, true, now)
}

/// `refreshed`: this request already ran its usage pre-poll (D41/M1).
fn d41_next_after(
    table: &Arc<BindingTable>,
    key: &str,
    cs: &[Candidate],
    hold_allowed: bool,
    refreshed: bool,
    now: DateTime<Utc>,
) -> Decision {
    let observations = MoveObservations::same(MoveObservation::before_collection());
    table.choose_with_hold_at_admitted_proof(
        Provider::Claude,
        Some(key),
        None,
        None,
        cs,
        cs,
        if refreshed {
            observations.after_refresh()
        } else {
            observations
        },
        None,
        100,
        hold_allowed,
        false,
        now,
        None,
        |_| Some(DispatchAdmission::ordinary()),
    )
}

fn d41_moved_back(decision: Decision) {
    match decision {
        Decision::Selected { account, moves, .. } => {
            assert_eq!(account, "cl-b8da25");
            assert_eq!(moves.len(), 1);
            assert_eq!(moves[0].reason, "reserve_blocked");
        }
        other => panic!("reserve-blocked source must move back: {other:?}"),
    }
}

/// Brief test 1 (5h and 7d): the crossing is changed source evidence, so the
/// group returns inside the ping-pong window with the reserve reason.
#[test]
fn d41_reserve_crossing_moves_a_recently_moved_group_back() {
    for weekly in [false, true] {
        let key = "claude:d41-incident";
        let (_root, table, mut cs, now) = d41_arrived(weekly, key);
        d41_window(&mut cs[1], weekly)["used_pct"] = serde_json::json!(70.0);
        d41_moved_back(d41_next(&table, key, &cs, false, now));
    }
}

/// D41/A' and E'(3): a crossing whose window resets within the hold bound
/// holds like a genuine limit. D44 (F2/F3) replaced "never moves when the
/// hold is not allowed": a request that cannot wait moves like a far crossing.
#[test]
fn d41_reserve_crossing_near_its_reset_holds_instead_of_moving() {
    for weekly in [false, true] {
        let key = "claude:d41-near-reset";
        let (_root, table, mut cs, now) = d41_arrived(weekly, key);
        let hold = table.routing_plan(Some(key)).settings.reset_wait_secs;
        assert!(hold >= 10, "fixture needs a positive reset hold");
        let reset = now + chrono::Duration::seconds(5);
        let window = d41_window(&mut cs[1], weekly);
        window["used_pct"] = serde_json::json!(75.0);
        window["reset_at"] = serde_json::json!(reset);
        match d41_next(&table, key, &cs, true, now) {
            Decision::Hold { until } => assert_eq!(until, reset),
            other => panic!("near-reset reserve must hold: {other:?}"),
        }
        assert!(
            matches!(d41_next(&table, key, &cs, false, now), Decision::Selected { ref account, .. } if account == "cl-b8da25"),
            "D44: a near-reset reserve block that cannot hold moves"
        );
    }
}

/// Brief test 2 under D41/A'(3): stale evidence is an absence, not a new
/// observation. A recently moved group keeps the ordinary ping-pong guard (no
/// emergency return); a group that did not just arrive moves with the reason.
#[test]
fn d41_stale_reserve_evidence_moves_only_under_ordinary_limits() {
    for weekly in [false, true] {
        let key = "claude:d41-stale";
        let (_root, table, mut cs, now) = d41_arrived(weekly, key);
        d41_window(&mut cs[1], weekly)["observed_at"] =
            serde_json::json!(now - chrono::Duration::minutes(20));
        assert!(
            matches!(
                d41_next(&table, key, &cs, false, now),
                Decision::MoveHeld { .. }
            ),
            "stale evidence must not use the emergency return"
        );
        let settled = "claude:d41-stale-settled";
        let fresh = {
            let mut fresh = cs.clone();
            d41_window(&mut fresh[1], weekly)["observed_at"] = serde_json::json!(now);
            fresh
        };
        assert_eq!(
            selected(pick(&table, settled, &fresh, "cl-a7d3f0", now, |_| true)),
            "cl-a7d3f0"
        );
        d41_moved_back(d41_next(&table, settled, &cs, false, now));
    }
}

/// D41/A': without any quota reading the first poll must answer before a move.
#[test]
fn d41_missing_reserve_evidence_without_any_reading_does_not_move() {
    let key = "claude:d41-missing";
    let (_root, table, mut cs, now) = d41_arrived(false, key);
    cs[1].quota = None;
    assert!(!matches!(
        d41_next(&table, key, &cs, false, now),
        Decision::Selected { ref account, .. } if account == "cl-b8da25"
    ));
}

/// Review M1 (PC wake): stale or missing evidence never moves a group before
/// this request has refreshed usage; the relay then polls and reselects.
#[test]
fn d41_stale_reserve_evidence_moves_only_after_this_requests_refresh() {
    for weekly in [false, true] {
        let root = fixture_dir();
        let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
        let mut cs = vec![
            candidate("cl-b8da25", 10., 40, 3),
            candidate("cl-a7d3f0", 20., 40, 3),
        ];
        if weekly {
            cs[1].account.reserve_7d = 30;
        } else {
            cs[1].account.reserve_5h = 30;
        }
        let now = Utc::now();
        let key = "claude:d41-wake";
        assert_eq!(
            selected(pick(&table, key, &cs, "cl-a7d3f0", now, |_| true)),
            "cl-a7d3f0"
        );
        // The state was saved before a 40-minute sleep: every reading is stale.
        let later = now + chrono::Duration::minutes(40);
        for refreshed in [false, true] {
            let decision = d41_next_after(&table, key, &cs, false, refreshed, later);
            let moved =
                matches!(&decision, Decision::Selected { account, .. } if account == "cl-b8da25");
            assert_eq!(
                moved, refreshed,
                "weekly {weekly} refreshed {refreshed}: {decision:?}"
            );
            if !refreshed {
                assert!(matches!(decision, Decision::None), "{decision:?}");
                assert_eq!(table.current(Some(key)).as_deref(), Some("cl-a7d3f0"));
            }
        }
    }
}

/// Review should-fix 4: with both reserves crossed, a near 5h reset is no hold
/// while the 7d reserve still blocks after it; the group moves directly.
#[test]
fn d41_near_5h_reset_does_not_hold_while_the_7d_reserve_still_blocks() {
    let key = "claude:d41-both";
    let (_root, table, mut cs, now) = d41_arrived(false, key);
    cs[1].account.reserve_7d = 30;
    let near = d41_window(&mut cs[1], false);
    near["used_pct"] = serde_json::json!(75.0);
    near["reset_at"] = serde_json::json!(now + chrono::Duration::seconds(5));
    d41_window(&mut cs[1], true)["used_pct"] = serde_json::json!(80.0);
    let block = cs[1]
        .account
        .reserve_block(cs[1].quota.as_ref(), now)
        .unwrap();
    assert!(block.weekly, "the 7d block outlasts the 5h one");
    d41_moved_back(d41_next(&table, key, &cs, true, now));
}

/// Review should-fix 3: a 100 % reserve never resets, so a bound group leaves
/// it at once, with or without a refresh, and it is never a hold.
#[test]
fn d41_full_reserve_moves_a_bound_group_without_holding() {
    for weekly in [false, true] {
        let key = "claude:d41-full";
        let (_root, table, mut cs, now) = d41_arrived(weekly, key);
        if weekly {
            cs[1].account.reserve_7d = 100;
        } else {
            cs[1].account.reserve_5h = 100;
        }
        let block = cs[1]
            .account
            .reserve_block(cs[1].quota.as_ref(), now)
            .unwrap();
        assert_eq!(block.cause, crate::accounts::health::ReserveCause::Full);
        assert!(!cs[1].account.reserve_refresh_due(cs[1].quota.as_ref(), now));
        d41_moved_back(d41_next_after(&table, key, &cs, true, false, now));
    }
}

/// D41/A'(2): many groups leave one reserve-blocked source within ten minutes.
/// The remaining percentage changes between them, yet they share one incident,
/// so the global move guard never trips and every group is served.
#[test]
fn d41_many_groups_leaving_one_reserve_share_one_incident() {
    let root = fixture_dir();
    let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
    let mut cs = vec![
        candidate("cl-b8da25", 10., 40, 3),
        candidate("cl-a7d3f0", 20., 40, 3),
    ];
    cs[1].account.reserve_5h = 30;
    let now = Utc::now();
    let keys: Vec<_> = (0..9).map(|n| format!("claude:d41-group-{n}")).collect();
    for key in &keys {
        assert_eq!(
            selected(pick(&table, key, &cs, "cl-a7d3f0", now, |_| true)),
            "cl-a7d3f0"
        );
    }
    for (n, key) in keys.iter().enumerate() {
        d41_window(&mut cs[1], false)["used_pct"] = serde_json::json!(70.0 + n as f64);
        let at = now + chrono::Duration::seconds(30 * n as i64);
        d41_moved_back(d41_next(&table, key, &cs, false, at));
    }
    assert_eq!(
        table
            .move_guard
            .lock()
            .unwrap()
            .recent_moves(now + chrono::Duration::minutes(5))
            .len(),
        keys.len()
    );
}

/// Brief test 4 (D41/C): a new group is not placed on an account whose
/// remaining is within reserve + 10 pp while another account passes the gate;
/// as the only candidate it still serves (existing behaviour).
#[test]
fn d41_placement_keeps_ten_points_above_an_enabled_reserve() {
    for weekly in [false, true] {
        let root = fixture_dir();
        let table = BindingTable::new(root.path(), RoutingConfig::default()).unwrap();
        // cl-a: 45% remaining over a 40% reserve; cl-b: 35% remaining, no reserve.
        let mut cs = vec![candidate("cl-a", 55., 40, 3), candidate("cl-b", 65., 40, 3)];
        if weekly {
            cs[0].account.reserve_7d = 40;
        } else {
            cs[0].account.reserve_5h = 40;
        }
        let now = Utc::now();
        assert_eq!(
            selected(d41_next(&table, "claude:d41-place", &cs, false, now)),
            "cl-b"
        );
        assert_eq!(
            selected(d41_next(&table, "claude:d41-only", &cs[..1], false, now)),
            "cl-a"
        );
    }
}
