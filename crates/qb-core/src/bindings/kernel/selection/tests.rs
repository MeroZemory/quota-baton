use super::*;
use crate::bindings::{
    BindingTable, Candidate, Data, Decision, MoveObservations, PreviewDecision, kernel_shell,
};
use crate::config::RoutingConfig;
use crate::routing::{Mode, On5hLimit, Settings};
use std::sync::Arc;

#[test]
fn global_spread_update_changes_next_kernel_choice_and_preserves_override() {
    let (_home, table) = table();
    let mut data = Data::default();
    let rows = [
        crate::bindings::tests::candidate("spread-a", 10.0, 168, 5),
        crate::bindings::tests::candidate("spread-b", 25.0, 168, 5),
    ];
    let now = Utc::now();
    data.accounts
        .entry("spread-a".into())
        .or_default()
        .recent
        .insert((now, "claude:previous".into()));
    let capture = || {
        kernel_shell::selection_snapshot(
            &table,
            &data,
            SelectionEntry::Ordered,
            Provider::Claude,
            Some("claude:new-spread"),
            None,
            None,
            &rows,
            &[],
            None,
            MoveObservations::untracked(),
            None,
            now,
            true,
            None,
            None,
        )
        .unwrap()
    };
    table.set_spread_thresholds(Some(1), [("spread-b", Some(1))]);
    let before = capture();
    assert_eq!(
        select(&before).unwrap().decision.choice,
        SelectionChoice::Selected {
            account: "spread-b".into()
        }
    );
    let spread = table.set_spread_thresholds(Some(2), []);
    assert_eq!(spread.default, 2);
    assert_eq!(spread.for_account("spread-a"), 2);
    assert_eq!(spread.for_account("spread-b"), 1);
    assert_eq!(table.spread_threshold(), 2);
    assert_eq!(table.spread_threshold_for("spread-b"), 1);
    let after = capture();
    let metrics = &after.selection.as_ref().unwrap().metrics;
    assert_eq!(metrics.config.spread_threshold, 2);
    assert_eq!(metrics.thresholds["spread-b"], 1);
    assert_eq!(
        select(&after).unwrap().decision.choice,
        SelectionChoice::Selected {
            account: "spread-a".into()
        }
    );
    assert_eq!(
        select(&before).unwrap().decision.choice,
        SelectionChoice::Selected {
            account: "spread-b".into()
        }
    );
    table.set_spread_thresholds(Some(3), [("spread-b", None)]);
    assert_eq!(table.spread_threshold_for("spread-b"), 3);
    // A previously captured runtime view stays coherent after another edit.
    assert_eq!(spread.default, 2);
    assert_eq!(spread.for_account("spread-b"), 1);
}

#[test]
fn r21_measured_room_changes_only_measured_placement_and_replays_raw_facts() {
    use crate::bindings::kernel::selection_capacity::{
        CapacityFacts, CapacitySample, WindowSamples,
    };
    let (_home, table) = table();
    let mut free = crate::bindings::tests::candidate("capacity-a", 20.0, 168, 5);
    free.account.provider = Provider::Codex;
    free.account.plan = Some("free".into());
    let mut pro = free.clone();
    pro.account.id = "capacity-b".into();
    pro.account.plan = Some("pro".into());
    let rows = vec![free, pro];
    let now = Utc::now();
    let data = table.data.lock().unwrap();
    let mut inputs = kernel_shell::selection_snapshot(
        &table,
        &data,
        SelectionEntry::Ordered,
        Provider::Codex,
        None,
        None,
        None,
        &rows,
        &rows,
        None,
        MoveObservations::untracked(),
        None,
        now,
        true,
        None,
        None,
    )
    .unwrap();
    let chosen = |inputs: &DecisionInputs| select(inputs).unwrap().decision;
    let legacy = chosen(&inputs);
    assert_eq!(
        legacy.choice,
        SelectionChoice::Selected {
            account: "capacity-a".into()
        }
    );
    let measured = |row: &Candidate, tokens: u64, n: usize| CapacityFacts {
        plan: row.account.plan.clone().unwrap(),
        provider: row.account.provider,
        windows: row.quota.as_ref().unwrap()["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                let end: DateTime<Utc> = w["observed_at"].as_str().unwrap().parse().unwrap();
                (
                    w["name"].as_str().unwrap().to_owned(),
                    WindowSamples {
                        samples: (0..n)
                            .map(|i| CapacitySample {
                                input_tokens: tokens,
                                used_pct_delta: 1.0,
                                start_at: end - chrono::Duration::seconds((n - i) as i64 * 20),
                                end_at: end - chrono::Duration::seconds((n - i) as i64 * 20 - 10),
                                reset_at: w["reset_at"].as_str().unwrap().parse().unwrap(),
                            })
                            .collect(),
                    },
                )
            })
            .collect(),
    };
    // No capacity is inferred from the Free/Pro names. Only the raw intervals
    // distinguish their token room, with the same actual percent and resets.
    let s = inputs.selection.as_mut().unwrap();
    s.metrics
        .capacity
        .as_mut()
        .unwrap()
        .insert(rows[0].account.id.clone(), measured(&rows[0], 100, 3));
    s.metrics
        .capacity
        .as_mut()
        .unwrap()
        .insert(rows[1].account.id.clone(), measured(&rows[1], 10_000, 3));
    let weighted = chosen(&inputs);
    assert_eq!(
        weighted.choice,
        SelectionChoice::Selected {
            account: "capacity-b".into()
        }
    );
    let before = serde_json::to_value(&inputs).unwrap();
    let record =
        crate::bindings::permit_tape::selection::capture(&inputs, &weighted, |_, id| id.to_owned())
            .unwrap();
    assert_eq!(
        crate::bindings::permit_tape::selection::replay(&record).unwrap(),
        record.actual
    );
    assert_eq!(serde_json::to_value(&inputs).unwrap(), before);
    let mut fallback = inputs.clone();
    fallback
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .config
        .gate_weekly_pct = 1.0;
    fallback
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .config
        .gate_weekly_near_reset_pct = 1.0;
    assert_eq!(chosen(&fallback).choice, weighted.choice);
    let mut done = inputs.clone();
    let metrics = &mut done.selection.as_mut().unwrap().metrics;
    metrics
        .boost_runout
        .insert("capacity-b".into(), (100, 150, true));
    assert_eq!(chosen(&done).choice, weighted.choice);
    for (lower, expected) in [
        (90, &weighted.choice),
        (150, &weighted.choice),
        (151, &legacy.choice),
    ] {
        done.selection
            .as_mut()
            .unwrap()
            .metrics
            .boost_runout
            .insert("capacity-a".into(), (lower, 300, false));
        let decision = chosen(&done);
        assert_eq!(&decision.choice, expected);
        let record = crate::bindings::permit_tape::selection::capture(&done, &decision, |_, id| {
            format!("anon-{id}")
        })
        .unwrap();
        assert_eq!(
            crate::bindings::permit_tape::selection::replay(&record).unwrap(),
            record.actual
        );
    }
    done.selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_runout
        .get_mut("capacity-b")
        .unwrap()
        .2 = false;
    assert_eq!(chosen(&done).choice, weighted.choice);
    done.selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_runout
        .get_mut("capacity-b")
        .unwrap()
        .2 = true;
    done.selection.as_mut().unwrap().candidates[0]
        .account
        .reserve_7d = 100;
    assert_eq!(chosen(&done).choice, weighted.choice);
    let mut priority = inputs.clone();
    let earlier = now + chrono::Duration::minutes(5);
    let later = now + chrono::Duration::minutes(20);
    priority.selection.as_mut().unwrap().metrics.boost_deadlines =
        BTreeMap::from([("capacity-a".into(), earlier), ("capacity-b".into(), later)]);
    // 공통 시각이 같을 때에는 이전의 절대량 비교를 유지한다.
    let mut shared = priority.clone();
    shared
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_deadlines
        .insert("capacity-b".into(), earlier);
    assert_eq!(chosen(&shared).choice, weighted.choice);
    // 더 빨리 소진되는 쪽은 공통 마감 우선 후보에서 빠진다.
    shared
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_deadlines
        .remove("capacity-b");
    assert_eq!(chosen(&shared).choice, legacy.choice);
    let decision = chosen(&priority);
    assert_eq!(decision.choice, legacy.choice);
    let tape = crate::bindings::permit_tape::selection::capture(&priority, &decision, |_, id| {
        format!("anon-{id}")
    })
    .unwrap();
    assert_eq!(
        crate::bindings::permit_tape::selection::replay(&tape).unwrap(),
        tape.actual
    );
    priority.selection.as_mut().unwrap().candidates[0]
        .account
        .reserve_5h = 100;
    assert_eq!(chosen(&priority).choice, weighted.choice);
    priority.selection.as_mut().unwrap().candidates[0]
        .account
        .reserve_5h = 0;
    priority
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_deadlines
        .insert("capacity-a".into(), now);
    assert_eq!(chosen(&priority).choice, weighted.choice);
    // 비율은 같고 B의 1%p당 처리량은 2배다. B가 50%를 남기면
    // A 80×100 > B 30×200이다. 어느 한도가 병목이든 A가 이긴다.
    let mut reserved = inputs.clone();
    reserved
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .capacity
        .as_mut()
        .unwrap()
        .insert(rows[1].account.id.clone(), measured(&rows[1], 200, 3));
    assert_eq!(chosen(&reserved).choice, weighted.choice);
    for (five, week) in [(50, 0), (0, 50)] {
        let b = &mut reserved.selection.as_mut().unwrap().candidates[1].account;
        b.reserve_5h = five;
        b.reserve_7d = week;
        let decision = chosen(&reserved);
        assert_eq!(decision.choice, legacy.choice);
        let captured =
            crate::bindings::permit_tape::selection::capture(&reserved, &decision, |_, id| {
                id.to_owned()
            })
            .unwrap();
        assert_eq!(
            crate::bindings::permit_tape::selection::replay(&captured).unwrap(),
            captured.actual
        );
    }
    let mut unrecorded = serde_json::to_value(&record).unwrap();
    unrecorded["inputs"]["selection"]["metrics"]
        .as_object_mut()
        .unwrap()
        .remove("capacity");
    let unrecorded = serde_json::from_value(unrecorded).unwrap();
    assert_eq!(
        crate::bindings::permit_tape::selection::replay(&unrecorded),
        Err(crate::bindings::permit_tape::WireRefusal::CapacityFactsMissing),
        "an unrecorded readset must not become zero samples or zero moves",
    );

    // Below N, a legacy unweighted winner remains unchanged; mixed units are
    // never compared pairwise and no guessed equal token capacity is supplied.
    inputs
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .capacity
        .as_mut()
        .unwrap()
        .insert(rows[0].account.id.clone(), measured(&rows[0], 100, 2));
    assert_eq!(chosen(&inputs), legacy);
    inputs.selection.as_mut().unwrap().candidates.truncate(1);
    assert_eq!(
        chosen(&inputs).choice,
        SelectionChoice::Selected {
            account: "capacity-a".into()
        }
    );
}

fn table() -> (tempfile::TempDir, Arc<BindingTable>) {
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    let base = executable
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".sandbox/selection-kernel-tests");
    std::fs::create_dir_all(&base).unwrap();
    let root = qb_testkit::fixture::tempdir_in(base).unwrap();
    let home = root.path().join("home");
    crate::platform::create_private_directory_new(&home).unwrap();
    crate::platform::create_private_directory_new(&home.join("state")).unwrap();
    let table = BindingTable::new(
        &home,
        RoutingConfig {
            mode: Mode::Recover,
            ..RoutingConfig::default()
        },
    )
    .unwrap();
    (root, table)
}

fn rows() -> Vec<Candidate> {
    let a = crate::bindings::tests::candidate("selection-a", 20.0, 168, 5);
    let mut b = crate::bindings::tests::candidate("selection-b", 10.0, 168, 5);
    b.quota = a.quota.clone();
    b.quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(10.0);
    vec![a, b]
}

fn place(table: &Arc<BindingTable>, key: &str, rows: &[Candidate]) -> String {
    match table.choose(Provider::Claude, Some(key), None, None, rows, None, 32) {
        Decision::Selected { account, lease, .. } => {
            lease.dispatched();
            account
        }
        other => panic!("native fixture placement refused: {other:?}"),
    }
}

struct Case<'a> {
    key: Option<&'a str>,
    parent: Option<&'a str>,
    rows: &'a [Candidate],
    sources: &'a [Candidate],
    pinned: Option<&'a str>,
    hint: Option<&'a crate::boxes::RootHint>,
    now: DateTime<Utc>,
}

fn compare(table: &BindingTable, data: &Data, case: &Case<'_>) -> SelectionEvaluation {
    compare_for(Provider::Claude, table, data, case)
}

fn compare_for(
    provider: Provider,
    table: &BindingTable,
    data: &Data,
    case: &Case<'_>,
) -> SelectionEvaluation {
    let native = table.legacy_select_with_return_guard_and_root_hint(
        data,
        provider,
        case.key,
        case.parent,
        None,
        case.rows,
        case.sources,
        None,
        MoveObservations::untracked(),
        case.pinned,
        case.now,
        true,
        None,
        case.hint,
    );
    let inputs = kernel_shell::selection_snapshot(
        table,
        data,
        SelectionEntry::ReturnGuard,
        provider,
        case.key,
        case.parent,
        None,
        case.rows,
        case.sources,
        None,
        MoveObservations::untracked(),
        case.pinned,
        case.now,
        true,
        None,
        case.hint,
    )
    .unwrap();
    let actual = select(&inputs).unwrap();
    match (&native.0, &actual.decision.choice) {
        (PreviewDecision::Selected { account: a }, SelectionChoice::Selected { account: b }) => {
            assert_eq!(a, b);
        }
        (PreviewDecision::Hold { until: a }, SelectionChoice::Hold { until: b }) => {
            assert_eq!(a, b)
        }
        (PreviewDecision::None, SelectionChoice::None) => {}
        (a, b) => panic!("native selection differs: {a:?} versus {b:?}"),
    }
    let expected_source = match &native.0 {
        PreviewDecision::Selected { account } => {
            table.rebind_budget_source(data, provider, case.key, account)
        }
        _ => None,
    };
    assert_eq!(expected_source, actual.decision.budget_source);
    let label = match actual.decision.label {
        SelectionLabel::New => "new",
        SelectionLabel::Forced => "forced",
        SelectionLabel::Inherited => "inherited",
        SelectionLabel::MarkWait => "mark_wait",
        SelectionLabel::ColdRebalance => "cold_rebalance",
        SelectionLabel::Overload => "overload",
    };
    assert_eq!(native.1.code(), label);
    assert_eq!(
        native.1.evidence().is_some(),
        actual.decision.rebalance.is_some()
    );
    if let (Some(expected), Some(evidence)) = (native.1.evidence(), &actual.decision.rebalance) {
        assert!(expected.applies_to(
            case.key,
            &evidence.from,
            &evidence.to,
            evidence.model.as_deref(),
            evidence.at,
        ));
    }
    assert_eq!(
        native.2.as_ref().map(|proof| proof.decision_input()),
        actual.decision.sole_target
    );
    actual
}

#[test]
fn boost_existing_only_moves_a_small_unprotected_conversation_to_the_requested_target() {
    let (_dir, table) = table();
    let mut rows = rows();
    let key = "claude:placement-boost";
    place(&table, key, &rows[..1]);
    table
        .policies
        .set_session(
            &crate::routing::session_id(key),
            Some(Settings {
                mode: Mode::Rebalance,
                reset_wait_secs: 60,
                on_5h_limit: On5hLimit::Wait,
            }),
            None,
            Some(&rows[0].account.id),
        )
        .unwrap();
    let now = Utc::now();
    rows.push(crate::bindings::tests::candidate(
        "selection-c",
        1.0,
        168,
        5,
    ));
    let mut inputs = kernel_shell::selection_snapshot(
        &table,
        &table.data.lock().unwrap(),
        SelectionEntry::Ordered,
        Provider::Claude,
        Some(key),
        None,
        None,
        &rows,
        &rows,
        None,
        MoveObservations::untracked(),
        None,
        now,
        true,
        None,
        None,
    )
    .unwrap();
    let src = &rows[0].account.id;
    let dst = &rows[1].account.id;
    let choose = |i: &DecisionInputs| select(i).unwrap().decision.choice;
    let selected = |id: &String| SelectionChoice::Selected {
        account: id.clone(),
    };
    let s = inputs.selection.as_mut().unwrap();
    s.last_request_bytes.insert(key.into(), 1234);
    s.unknown_cost.remove(key);
    s.metrics
        .boost_deadlines
        .insert(dst.clone(), now + chrono::Duration::minutes(5));
    assert_eq!(choose(&inputs), selected(src));
    inputs
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .boost_moves
        .insert(dst.clone(), true);
    assert_eq!(choose(&inputs), selected(dst));
    let mut shared = inputs.clone();
    let common = now.timestamp() + 3600;
    let s = shared.selection.as_mut().unwrap();
    s.metrics.config.codex_reset_at = common;
    s.metrics
        .boost_deadlines
        .insert(src.clone(), DateTime::from_timestamp(common, 0).unwrap());
    assert_eq!(choose(&shared), selected(src));
    shared
        .selection
        .as_mut()
        .unwrap()
        .metrics
        .config
        .claude_reset_at = common;
    assert_eq!(choose(&shared), selected(dst));
    shared.selection.as_mut().unwrap().provider = Provider::Codex;
    for row in &mut shared.selection.as_mut().unwrap().candidates {
        row.account.provider = Provider::Codex;
    }
    assert_eq!(choose(&shared), selected(dst));
    let decision = select(&inputs).unwrap().decision;
    let tape = crate::bindings::permit_tape::selection::capture(&inputs, &decision, |_, id| {
        id.replace(':', "_")
    })
    .unwrap();
    assert_eq!(
        crate::bindings::permit_tape::selection::replay(&tape).unwrap(),
        tape.actual
    );
    for too_large in [false, true] {
        let mut cold = inputs.clone();
        let s = cold.selection.as_mut().unwrap();
        s.metrics.config.rebalance_idle_secs = 0;
        s.metrics.thresholds.insert(src.clone(), 1);
        s.metrics.thresholds.insert(dst.clone(), 32);
        s.candidates.truncate(2);
        if too_large {
            s.last_request_bytes.insert(key.into(), 1_048_576);
        } else {
            s.metrics.boost_moves.insert(dst.clone(), false);
        }
        assert_eq!(
            choose(&cold),
            selected(src),
            "ordinary cold movement bypassed boost limits"
        );
    }
    for variant in 0..6 {
        let mut frozen = inputs.clone();
        let s = frozen.selection.as_mut().unwrap();
        match variant {
            0 => {
                s.last_request_bytes.insert(key.into(), 524_289);
            }
            1 => {
                s.affinity.pins.insert(key.into());
            }
            2 => {
                s.affinity.active.insert(key.into());
            }
            3 => {
                s.metrics.boost_deadlines.insert(dst.clone(), now);
            }
            4 => {
                s.candidates[1].account.reserve_5h = 100;
            }
            _ => {
                s.metrics.pacing.insert(dst.clone(), true);
            }
        }
        assert_eq!(choose(&frozen), selected(src), "variant {variant}");
    }
}

#[test]
fn selection_kernel_matches_native_empty_new_bound_parent_pin_and_policy_modes() {
    let (root, table) = table();
    let rows = rows();
    let key = "claude:selection-parity";
    place(&table, key, &rows[..1]);
    for mode in [Mode::Strict, Mode::Recover, Mode::Rebalance] {
        table
            .policies
            .set_session(
                &crate::routing::session_id(key),
                Some(Settings {
                    mode,
                    reset_wait_secs: 60,
                    on_5h_limit: On5hLimit::Wait,
                }),
                None,
                Some(&rows[0].account.id),
            )
            .unwrap();
        let data = table.data.lock().unwrap();
        for supplied in [&rows[..], &rows[..1], &[][..]] {
            for (key, parent) in [
                (None, None),
                (Some("claude:new-selection"), None),
                (Some(key), None),
                (Some("claude:selection-child"), Some(key)),
            ] {
                for pinned in [None, Some(rows[1].account.id.as_str())] {
                    compare(
                        &table,
                        &data,
                        &Case {
                            key,
                            parent,
                            rows: supplied,
                            sources: &rows,
                            pinned,
                            hint: None,
                            now: Utc::now(),
                        },
                    );
                }
            }
        }
    }
    drop(table);
    drop(root);
}

#[test]
fn selection_kernel_keeps_native_tie_order_and_distinct_duplicate_rows() {
    let (_root, table) = table();
    let mut rows = rows();
    rows[0].account.id = "z-native".into();
    rows[1].account.id = "a-native".into();
    rows[1].quota = rows[0].quota.clone();
    let data = table.data.lock().unwrap();
    let result = compare(
        &table,
        &data,
        &Case {
            key: None,
            parent: None,
            rows: &rows,
            sources: &rows,
            pinned: None,
            hint: None,
            now: Utc::now(),
        },
    );
    assert_eq!(
        result.decision.choice,
        SelectionChoice::Selected {
            account: "a-native".into()
        }
    );
    rows[1].account.id = rows[0].account.id.clone();
    rows[0].account.user_state = crate::accounts::UserState::Paused;
    compare(
        &table,
        &data,
        &Case {
            key: Some("claude:duplicate-raw"),
            parent: None,
            rows: &rows,
            sources: &rows[..1],
            pinned: None,
            hint: None,
            now: Utc::now(),
        },
    );
}

#[test]
fn selection_kernel_matches_native_hint_and_outside_source_protection() {
    let (_root, table) = table();
    let rows = rows();
    let old = "claude:hint-old";
    place(&table, old, &rows[..1]);
    let hint = crate::boxes::RootHint::parse(old).unwrap();
    table.set_outside_use(&rows[0].account.id, true);
    for outside_unknown in [false, true] {
        table.set_outside_use_unknown(outside_unknown);
        let data = table.data.lock().unwrap();
        for key in [old, "claude:hint-new"] {
            compare(
                &table,
                &data,
                &Case {
                    key: Some(key),
                    parent: None,
                    rows: &rows,
                    sources: &rows,
                    pinned: None,
                    hint: Some(&hint),
                    now: Utc::now(),
                },
            );
        }
    }
}

#[test]
fn selection_kernel_matches_native_return_alternative_after_real_fixture_move() {
    let (_root, table) = table();
    let mut rows = rows();
    let mut third = rows[0].clone();
    third.account.id = "selection-c".into();
    third.quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(80.0);
    rows.push(third);
    let key = "claude:guard-parity";
    place(&table, key, &rows[..1]);
    rows[0].account.user_state = crate::accounts::UserState::Paused;
    place(&table, key, &rows[..2]);
    rows[0].account.user_state = crate::accounts::UserState::Active;
    rows[0].quota.as_mut().unwrap()["windows"][0]["used_pct"] = serde_json::json!(0.0);
    rows[1].account.user_state = crate::accounts::UserState::Paused;
    let data = table.data.lock().unwrap();
    let result = compare(
        &table,
        &data,
        &Case {
            key: Some(key),
            parent: None,
            rows: &rows,
            sources: &rows,
            pinned: None,
            hint: None,
            now: Utc::now(),
        },
    );
    assert_eq!(
        result.decision.choice,
        SelectionChoice::Selected {
            account: "selection-c".into()
        }
    );
}

#[test]
fn p5_shadow_keeps_native_choice_and_falls_back_on_unknown_or_all_fail() {
    let (_home, table) = table();
    let rows = rows();
    let d = table.data.lock().unwrap();
    let inputs = kernel_shell::selection_snapshot(
        &table,
        &d,
        SelectionEntry::ReturnGuard,
        Provider::Claude,
        Some("claude:new-shadow"),
        None,
        None,
        &rows,
        &rows,
        None,
        MoveObservations::untracked(),
        None,
        Utc::now(),
        true,
        None,
        None,
    )
    .unwrap();
    let live = select(&inputs).unwrap().decision;
    let SelectionChoice::Selected { account: actual } = &live.choice else {
        panic!("fixture not selected")
    };
    let alternative = rows
        .iter()
        .find(|r| r.account.id != *actual)
        .unwrap()
        .account
        .id
        .clone();
    let map = BTreeMap::from([(actual.clone(), false), (alternative.clone(), true)]);
    let shadow = RunwayComparison {
        runway: &map,
        comparable: std::cell::Cell::new(false),
    };
    let hypothetical = select_with_shadow(&inputs, Some(&shadow)).unwrap().decision;
    assert!(shadow.comparable.get());
    assert_eq!(
        hypothetical.choice,
        SelectionChoice::Selected {
            account: alternative.clone()
        }
    );
    assert_eq!(select(&inputs).unwrap().decision, live);
    for map in [
        BTreeMap::from([(actual.clone(), false)]),
        BTreeMap::from([(actual.clone(), false), (alternative, false)]),
    ] {
        let shadow = RunwayComparison {
            runway: &map,
            comparable: std::cell::Cell::new(false),
        };
        assert_eq!(
            select_with_shadow(&inputs, Some(&shadow)).unwrap().decision,
            live
        );
        assert_eq!(shadow.comparable.get(), map.len() == 2);
    }
}

/// D30 amendment 1, for both providers and for marked and unknown state.
#[test]
fn outside_use_is_a_last_resort_only_for_a_stopped_source() {
    for provider in [Provider::Claude, Provider::Codex] {
        let (_root, table) = table();
        let key = format!("{}:outside-stopped", provider.as_str());
        let mut rows: Vec<_> = ["source", "marked", "clean"]
            .map(|id| crate::bindings::tests::candidate(id, 10.0, 168, 5))
            .into();
        for row in &mut rows {
            row.account.provider = provider;
        }
        match table.choose(provider, Some(&key), None, None, &rows[..1], None, 1) {
            Decision::Selected { lease, .. } => lease.dispatched(),
            other => panic!("fixture placement failed: {other:?}"),
        }
        table.set_outside_use("marked", true);
        let select_rows = |rows: &[Candidate], sources: &[Candidate], pinned: Option<&str>| {
            let data = table.data.lock().unwrap();
            let case = Case {
                key: Some(&key),
                parent: None,
                rows,
                sources,
                pinned,
                hint: None,
                now: Utc::now(),
            };
            compare_for(provider, &table, &data, &case)
        };
        let choice = |evaluation: &SelectionEvaluation| match &evaluation.decision.choice {
            SelectionChoice::Selected { account } => account.clone(),
            other => format!("{other:?}"),
        };
        let gate = |evaluation: &SelectionEvaluation, id: &str| {
            evaluation
                .rejections
                .iter()
                .find(|(account, _)| account == id)
                .map(|(_, gate)| *gate)
        };
        for unknown in [false, true] {
            table.set_outside_use_unknown(unknown);
            // Healthy source: never displaced, not even by a pin.
            rows[0].account.health = Health::Ready;
            let healthy = select_rows(&rows, &rows, Some("marked"));
            assert_eq!(choice(&healthy), "source");
            assert_eq!(gate(&healthy, "marked"), Some("outside_use_destination"));
            assert_eq!(
                gate(&healthy, "clean"),
                unknown.then_some("outside_use_state_unknown")
            );
            // Filtered from this attempt, yet healthy: still not a stopped session.
            let filtered = select_rows(&rows[1..2], &rows, None);
            assert_eq!(filtered.decision.choice, SelectionChoice::None);
            let unproven = select_rows(&rows[1..2], &[], None);
            assert_eq!(unproven.decision.choice, SelectionChoice::None);
            // Gone from the full account evidence: the account was deleted.
            assert_eq!(choice(&select_rows(&rows[1..], &rows[1..], None)), "clean");
            let deleted = select_rows(&rows[1..2], &rows[1..2], None);
            assert_eq!(choice(&deleted), "marked");
            // Stopped source: the unmarked account first, the marked one last.
            rows[0].account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: Utc::now() + chrono::Duration::days(5),
                scope: "account".into(),
            };
            let preferred = select_rows(&rows, &rows, Some("marked"));
            assert_eq!(choice(&preferred), "clean");
            let last = select_rows(&rows[..2], &rows[..2], None);
            assert_eq!(choice(&last), "marked");
            assert!(last.decision.sole_target.is_some());
            // The same answer when a retry filtered the source from the list.
            assert_eq!(
                choice(&select_rows(&rows[1..2], &rows[..2], None)),
                "marked"
            );
            // Other gates still apply to the last resort.
            let mut paused = rows[..2].to_vec();
            paused[1].account.user_state = crate::accounts::UserState::Paused;
            let none = select_rows(&paused, &paused, None);
            assert_eq!(none.decision.choice, SelectionChoice::None);
            // An account the user paused is as stopped as an exhausted one.
            rows[0].account.health = Health::Ready;
            rows[0].account.user_state = crate::accounts::UserState::Paused;
            assert_eq!(choice(&select_rows(&rows[..2], &rows[..2], None)), "marked");
            rows[0].account.user_state = crate::accounts::UserState::Active;
        }
    }
}

/// The incident of 2027-01-01: previews and the chooser both strand the
/// session, so a reconnect was never even attempted.
#[test]
fn stopped_session_preview_and_chooser_agree_on_an_unknown_destination() {
    let (_root, table) = table();
    let key = "codex:incident";
    let mut rows: Vec<_> = ["source", "target"]
        .map(|id| crate::bindings::tests::candidate(id, 10.0, 168, 5))
        .into();
    for row in &mut rows {
        row.account.provider = Provider::Codex;
    }
    match table.choose(Provider::Codex, Some(key), None, None, &rows[..1], None, 1) {
        Decision::Selected { lease, .. } => lease.dispatched(),
        other => panic!("fixture placement failed: {other:?}"),
    }
    table.set_outside_use_unknown(true);
    let preview = |rows: &[Candidate]| {
        table.preview_with_sources(
            Provider::Codex,
            Some(key),
            None,
            None,
            &rows[1..],
            rows,
            None,
        )
    };
    assert!(matches!(preview(&rows), PreviewDecision::None));
    rows[0].account.health = Health::Cooling {
        reason: HealthReason::Quota,
        until: Utc::now() + chrono::Duration::days(5),
        scope: "account".into(),
    };
    assert!(matches!(preview(&rows), PreviewDecision::Selected { account } if account == "target"));
    assert!(matches!(
        table.choose(Provider::Codex, Some(key), None, None, &rows, None, 1),
        Decision::Selected { account, .. } if account == "target"
    ));
    assert_eq!(table.current(Some(key)).as_deref(), Some("target"));
}
