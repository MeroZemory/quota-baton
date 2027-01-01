use super::*;
use serde_json::json;

fn observation(now: DateTime<Utc>, used: f64) -> Value {
    json!({"observed_at":now,"credits":{"has_credits":false,"unlimited":false,"balance":0.0},
      "windows":[{"name":"7d","used_pct":used,"observed_at":now,"reset_at":now+chrono::Duration::days(2)}]})
}

#[test]
fn pace_cli_keeps_custom_and_ambiguous_tiers() {
    for (input, expected) in [
        (r#"{"service_tier":"priority"}"#, Original::Fast),
        (
            r#"{"input":{"service_tier":"priority"}}"#,
            Original::Standard,
        ),
        (r#"{"service_tier":"default"}"#, Original::Standard),
        (r#"{"service_tier":"flex"}"#, Original::Other),
        (r#"{"service_tier":null}"#, Original::Other),
        (
            r#"{"service_tier":"priority","service_tier":"default"}"#,
            Original::Other,
        ),
        ("{", Original::Other),
    ] {
        assert_eq!(original(input.as_bytes()), expected);
    }
}

#[test]
fn pace_both_directions_and_safety() {
    let now = Utc::now();
    let t = now.timestamp();
    let s = sample(&observation(now, 50.), now, t + 3600, [0, 5]).unwrap();
    let a = Track::default();
    let choose = |slow, bounds, can| a.advise(Mode::Balance, slow, &s, t, bounds, can);
    assert_eq!(choose(true, Some((120, 900)), false), Ok(STANDARD));
    assert_eq!(choose(false, Some((120, 900)), true), Err("no_slow"));
    assert_eq!(choose(true, Some((3000, 4000)), true), Err("balanced"));
    assert_eq!(choose(true, Some((4200, 5000)), true), Ok(FAST));
    assert_eq!(choose(true, Some((4200, 5000)), false), Err("protected"));
    assert_eq!(choose(false, None, true), Err("unknown"));
    assert_eq!(a.advise(Mode::Boost, false, &s, t, None, true), Ok(FAST));
    assert_eq!(
        a.advise(Mode::Boost, false, &s, t, None, false),
        Err("protected")
    );
    assert_eq!(
        a.advise(Mode::Boost, false, &s, t + 3600, None, true),
        Err("limited")
    );
    let unconfirmed = Track {
        unconfirmed: true,
        ..Default::default()
    };
    assert_eq!(
        unconfirmed.advise(Mode::Balance, true, &s, t, Some((4100, 4500)), true),
        Err("unconfirmed")
    );
    let spent = Track {
        last_raise: Some(now),
        ..Default::default()
    };
    assert_eq!(
        spent.advise(Mode::Balance, true, &s, t, Some((4100, 4500)), true),
        Err("waiting")
    );
}

#[test]
fn pace_quota_and_credit_uncertainty_never_increases_cost() {
    let now = Utc::now();
    let mut q = observation(now, 80.);
    let end = now.timestamp() + 3600;
    assert!(sample(&q, now, end, [10, 0]).is_err());
    assert!(sample(&q, now + chrono::Duration::seconds(301), end, [0, 0]).is_err());
    let mut short = q["windows"][0].clone();
    short["name"] = json!("5h");
    short["used_pct"] = json!(89.8);
    q["windows"].as_array_mut().unwrap().push(short);
    let s = sample(&q, now, end, [10, 0]).unwrap();
    assert!(s.room < 0.21);
    assert_eq!(
        Track::default().advise(Mode::Boost, false, &s, now.timestamp(), None, true),
        Err("protected")
    );
    assert!(safe_credits(&q["credits"]));
    for c in [
        json!(null),
        json!({}),
        json!({"unlimited":true,"has_credits":false}),
        json!({"unlimited":false,"has_credits":true}),
        json!({"unlimited":false,"has_credits":false,"balance":null}),
        json!({"unlimited":false,"has_credits":false,"balance":1}),
    ] {
        assert!(!safe_credits(&c));
    }
}

#[test]
fn pace_cycle_cannot_transfer_to_another_grant_or_reset() {
    let now = Utc::now();
    let at = now.timestamp();
    let end = at + 9000;
    let s = sample(&observation(now, 42.), now, end, [0, 0]).unwrap();
    let mut a = Track::default();
    assert!(a.observe(&s, end, at));
    assert!(!a.observe(&s, end + 300, at));
    assert!(!a.observe(&s, end, at));
    let mut a = Track::default();
    assert!(a.observe(&s, end, at));
    let next = sample(&observation(now, 0.), now, end, [0, 0]).unwrap();
    assert!(!a.observe(&next, end, at));
    let mut a = Track::default();
    assert!(a.observe(&s, end, at));
    assert!(!a.observe(&s, end, end));
}

#[tokio::test]
async fn pace_dispatch_uses_live_scope_original_and_newest_quota() {
    use crate::{
        accounts::{AccountStore, Identity, Tokens},
        config::Config,
        observability::Observability,
    };
    use std::sync::Arc;
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/pace-tests");
    std::fs::create_dir_all(&base).unwrap();
    let home = qb_testkit::fixture::tempdir_in(base).unwrap();
    qb_testkit::fixture::configure_home(home.path()).unwrap();
    let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
    let mut a = crate::accounts::health::tests::fixture();
    a.provider = Provider::Codex;
    a.identity = Identity::Codex {
        user_id: None,
        account_id: "synthetic-pace".into(),
        email: "synthetic@example.invalid".into(),
    };
    a.id = a.identity.id();
    a.allow_credits = false;
    a.drain = false;
    a.reserve_7d = 0;
    a.reserve_5h = 0;
    a.token_meta.expires_at = Some(Utc::now() + chrono::Duration::days(1));
    let id = store
        .save(
            &a,
            &Tokens {
                access_token: "synthetic".into(),
                refresh_token: "synthetic".into(),
                id_token: None,
            },
            None,
        )
        .unwrap()
        .id;
    let obs = Arc::new(Observability::new(home.path(), None).unwrap());
    let cfg = Config {
        codex_pace: CodexPace {
            mode: Mode::Boost,
            until: Utc::now().timestamp() + 1800,
            slow_fast: false,
            account_first: true,
            after_goal: false,
            use_reserve: false,
            accounts: vec![id.clone()],
        },
        ..Config::default()
    };
    let mut headers = axum::http::HeaderMap::new();
    for (k, v) in [
        ("x-codex-secondary-used-percent", "42"),
        ("x-codex-secondary-window-minutes", "10080"),
        ("x-codex-secondary-reset-after-seconds", "7200"),
        ("x-codex-credits-has-credits", "false"),
        ("x-codex-credits-unlimited", "false"),
        ("x-codex-credits-balance", "0"),
    ] {
        headers.insert(k, v.parse().unwrap());
    }
    let now = Utc::now();
    for i in 0..4 {
        obs.dashboard().observe_usage_forecast(
            &id,
            "7d",
            38. + i as f64,
            Some(now + chrono::Duration::hours(2)),
            now - chrono::Duration::minutes(40 - i * 10),
        );
    }
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    let relay = RelayState::new(store.clone(), &cfg, obs.clone(), Arc::default()).unwrap();
    assert_eq!(store.codex_pace().mode, Mode::Off);
    let apply = |plan: &CodexPace| {
        let current = relay.live_settings(None).unwrap();
        let patch = serde_json::from_value(json!({"revision":current.revision, "codex_pace":plan}))
            .unwrap();
        let updated = relay.live_settings(Some(&patch)).unwrap();
        assert_eq!(&updated.runtime.unwrap().codex_pace, plan);
    };
    apply(&cfg.codex_pace);
    let model = Some("gpt-6.3-astra");
    assert!(relay.pace_proposal(&id, model).await.is_none());
    // 재시작 전의 관측만 복구된 상태에서는 사용자가 다시 켜도 새 관측을 기다린다.
    assert_eq!(relay.pace.status(&cfg.codex_pace)[&id], "waiting");
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    assert!(relay.pace_proposal("cx-000000", model).await.is_none());
    assert!(
        relay
            .pace_proposal(&id, Some("unsupported"))
            .await
            .is_none()
    );
    let offer = relay.pace_proposal(&id, model).await.unwrap();
    // 실제 HTTP 준비·전송은 같은 원본에서 시작하고 정책 해제 시 이전 변환을 사용하지 않는다.
    use crate::relay::tier_http::{Encoding, dispatch, prepare};
    let body = r#"{"model":"gpt-6.3-astra","input":[]}"#;
    let upload = crate::relay::upload::read(
        axum::body::Body::from(body),
        4096,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        relay.budget.clone(),
        false,
    )
    .await
    .unwrap();
    let (raw, ready) = prepare(
        upload.body,
        Encoding::Plain,
        offer.tier,
        relay.budget.clone(),
    )
    .await;
    let decided = relay.commit_pace(&id, &offer, ready.as_ref().unwrap().original);
    let sent = dispatch(raw, ready, decided, &mut axum::http::HeaderMap::new()).unwrap();
    let bytes = axum::body::to_bytes(axum::body::Body::new(sent), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["service_tier"],
        "priority"
    );
    let retry = upload.retained.unwrap().retry_body().await.unwrap();
    assert!(relay.pace_proposal("cx-000000", model).await.is_none());
    let retried = dispatch(retry, None, None, &mut axum::http::HeaderMap::new()).unwrap();
    assert_eq!(
        axum::body::to_bytes(axum::body::Body::new(retried), 4096)
            .await
            .unwrap(),
        body.as_bytes()
    );
    assert_eq!(relay.commit_pace(&id, &offer, Original::Fast), None);
    assert_eq!(relay.commit_pace(&id, &offer, Original::Other), None);
    store.set_codex_speed_for_test(&id, "standard", cfg.codex_pace.until);
    assert_eq!(relay.commit_pace(&id, &offer, Original::Standard), None);
    // 수동 우선에서는 수동 표준으로, 전역 우선에서는 같은 고정값을 보존한 채 부스트로 보낸다.
    assert_eq!(
        relay.manual_speed(&id, Utc::now().timestamp()),
        Some(STANDARD)
    );
    let global = CodexPace {
        account_first: false,
        ..cfg.codex_pace.clone()
    };
    apply(&global);
    relay.pace.reset(BTreeMap::from([(id.clone(), None)]));
    assert_eq!(relay.manual_speed(&id, Utc::now().timestamp()), None);
    assert_eq!(relay.pace.status(&global)[&id], "target_unknown");
    apply(&global);
    assert_eq!(relay.manual_speed(&id, Utc::now().timestamp()), None);
    assert_eq!(
        store.fixed_tier(&id, Utc::now().timestamp()),
        Some(STANDARD)
    );
    let override_offer = relay.pace_proposal(&id, model).await.unwrap();
    assert_eq!(
        relay.commit_pace(&id, &override_offer, Original::Standard),
        Some(FAST)
    );
    apply(&cfg.codex_pace);
    assert_eq!(
        relay.commit_pace(&id, &override_offer, Original::Standard),
        None
    );
    assert_eq!(
        relay.manual_speed(&id, Utc::now().timestamp()),
        Some(STANDARD)
    );
    store.initialize_codex_speed(&Default::default());
    let balance = CodexPace {
        mode: Mode::Balance,
        slow_fast: true,
        ..cfg.codex_pace.clone()
    };
    apply(&balance);
    let first = relay.pace_proposal(&id, model).await.unwrap();
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    assert_eq!(relay.commit_pace(&id, &first, Original::Standard), None);
    assert!(!relay.zero_credit_confirmed(&id, Utc::now() + chrono::Duration::minutes(6)));
    // HTTP와 WS가 같은 관측으로 동시에 준비해도 실제로 전송할 수 있는 가속은 하나다.
    let mut waiting = Vec::new();
    for _ in 0..20 {
        let candidate = relay.pace_proposal(&id, model).await;
        assert!(candidate.is_some(), "{:?}", relay.pace.status(&balance));
        waiting.push(candidate.unwrap());
    }
    let barrier = std::sync::Barrier::new(waiting.len());
    let relay_ref = &relay;
    let account = &id;
    let wait = &barrier;
    let fast = std::thread::scope(|scope| {
        let handles = waiting
            .iter()
            .map(|p| {
                scope.spawn(move || {
                    wait.wait();
                    relay_ref.commit_pace(account, p, Original::Standard)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|tier| *tier == Some(FAST))
            .count()
    });
    assert_eq!(fast, 1);
    assert!(relay.pace_proposal(&id, model).await.is_none());
    let epoch = waiting[0].feedback_epoch().unwrap();
    relay.pace.feedback(&id, epoch, "default");
    assert_eq!(relay.pace.status(&balance)[&id], "unconfirmed");
    apply(&CodexPace::default());
    apply(&balance);
    assert!(relay.pace_proposal(&id, model).await.is_none());
    assert_eq!(relay.pace.status(&balance)[&id], "waiting");
    apply(&cfg.codex_pace);
    let blocked = relay.pace_proposal(&id, model).await.unwrap();
    let (raw, ready) = prepare(
        reqwest::Body::from(body),
        Encoding::Plain,
        blocked.tier,
        relay.budget.clone(),
    )
    .await;
    apply(&cfg.codex_pace);
    let decided = relay.commit_pace(&id, &blocked, Original::Standard);
    assert_eq!(decided, None);
    let sent = dispatch(raw, ready, decided, &mut axum::http::HeaderMap::new()).unwrap();
    assert_eq!(
        axum::body::to_bytes(axum::body::Body::new(sent), 4096)
            .await
            .unwrap(),
        body.as_bytes()
    );
    let offer = relay.pace_proposal(&id, model).await.unwrap();
    headers.insert("x-codex-secondary-used-percent", "100".parse().unwrap());
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    assert_eq!(relay.commit_pace(&id, &offer, Original::Standard), None);
    assert!(relay.pace_proposal(&id, model).await.is_none());
    assert_eq!(relay.commit_pace(&id, &offer, Original::Standard), None);
    assert_eq!(relay.pace.status(&cfg.codex_pace)[&id], "protected");
    // 방금 적용한 계획에서 아직 한 번도 전송하지 않은 사이 주간 회차가 바뀐다.
    apply(&cfg.codex_pace);
    let at = Utc::now();
    let reset = at + chrono::Duration::days(7);
    let poll = json!({"source":"poll","observed_at":at,"windows":[
        {"name":"7d","used_pct":1.,"observed_at":at,"reset_at":reset}
    ]});
    obs.observe_codex_poll_reported(&id, poll, &Default::default(), None, 0)
        .unwrap();
    let runtime = relay.live_settings(None).unwrap().runtime.unwrap();
    assert_eq!(runtime.codex_pace_status[&id], "stopped");
    assert!(relay.pace_proposal(&id, model).await.is_none());
    let live = relay.live_settings(None).unwrap();
    let earlier = Utc::now().timestamp() + 360;
    let patch = serde_json::from_value(
        json!({"revision": live.revision,"codex_reset_at":earlier,"codex_pace":balance}),
    )
    .unwrap();
    let runtime = relay.live_settings(Some(&patch)).unwrap().runtime.unwrap();
    assert_eq!(runtime.codex_pace_deadlines[&id], earlier);
    assert_eq!(
        relay.pace_target(&id, &balance, Utc::now()).unwrap().end,
        earlier
    );
    assert_eq!(
        relay
            .pace_target(&id, &cfg.codex_pace, Utc::now())
            .unwrap()
            .end,
        cfg.codex_pace.until
    );
    relay.pace.reset(Default::default());
    assert!(relay.pace.status(&cfg.codex_pace).is_empty());
}

#[test]
fn pace_five_hour_reset_is_not_the_weekly_spending_target() {
    let now = Utc::now();
    let mut q = observation(now, 75.);
    q["windows"].as_array_mut().unwrap().push(json!({
        "name":"5h","used_pct":5,"observed_at":now,"reset_at": now + chrono::Duration::minutes(10)
    }));
    let end = now.timestamp() + 7200;
    let s = sample(&q, now, end, [0, 0]).unwrap();
    assert_eq!(s.valid_until, now.timestamp() + 600);
    assert_eq!(s.end, end);
    assert_eq!(
        Track::default().advise(
            Mode::Balance,
            true,
            &s,
            now.timestamp(),
            Some((3000, 4200)),
            true
        ),
        Ok(STANDARD)
    );
}

#[test]
fn pace_feedback_cannot_cross_a_policy_change() {
    let controller = Controller::default();
    let plan = CodexPace {
        mode: Mode::Balance,
        accounts: vec!["cx-123abc".into()],
        until: 100,
        slow_fast: true,
        account_first: false,
        after_goal: false,
        use_reserve: false,
    };
    let targets = BTreeMap::from([(
        "cx-123abc".to_string(),
        Some(Target {
            goal: (false, 0),
            end: i64::MAX,
            grant: None,
        }),
    )]);
    controller.reset(targets.clone());
    controller.feedback("cx-123abc", 1, "default");
    assert_eq!(controller.status(&plan)["cx-123abc"], "unconfirmed");
    controller.reset(targets);
    controller.feedback("cx-123abc", 1, "unknown");
    assert_eq!(controller.status(&plan)["cx-123abc"], "waiting");
    controller.feedback("cx-123abc", 2, "priority");
    assert_eq!(controller.status(&plan)["cx-123abc"], "waiting");
}

#[tokio::test]
async fn pace_reserve_plan_dispatch_and_restore() {
    use crate::{
        accounts::{AccountStore, Identity, Tokens},
        config::Config,
        observability::Observability,
    };
    use std::sync::Arc;
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/pace-tests");
    std::fs::create_dir_all(&base).unwrap();
    let home = qb_testkit::fixture::tempdir_in(base).unwrap();
    qb_testkit::fixture::configure_home(home.path()).unwrap();
    let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
    let mut a = crate::accounts::health::tests::fixture();
    a.provider = Provider::Codex;
    a.identity = Identity::Codex {
        user_id: None,
        account_id: "synthetic-pace".into(),
        email: "synthetic@example.invalid".into(),
    };
    a.id = a.identity.id();
    a.allow_credits = false;
    a.drain = false;
    a.reserve_7d = 40;
    a.reserve_5h = 50;
    a.token_meta.expires_at = Some(Utc::now() + chrono::Duration::days(1));
    let id = store
        .save(
            &a,
            &Tokens {
                access_token: "synthetic".into(),
                refresh_token: "synthetic".into(),
                id_token: None,
            },
            None,
        )
        .unwrap()
        .id;
    let obs = Arc::new(Observability::new(home.path(), None).unwrap());
    let cfg = Config {
        codex_pace: CodexPace {
            mode: Mode::Boost,
            until: Utc::now().timestamp() + 1800,
            slow_fast: false,
            account_first: true,
            after_goal: false,
            use_reserve: true,
            accounts: vec![id.clone()],
        },
        ..Config::default()
    };
    let mut headers = axum::http::HeaderMap::new();
    for (k, v) in [
        ("x-codex-secondary-used-percent", "60"),
        ("x-codex-secondary-window-minutes", "10080"),
        ("x-codex-secondary-reset-after-seconds", "7200"),
        ("x-codex-credits-has-credits", "true"),
        ("x-codex-credits-unlimited", "false"),
        ("x-codex-credits-balance", "55"),
    ] {
        headers.insert(k, v.parse().unwrap());
    }
    let now = Utc::now();
    for i in 0..4 {
        obs.dashboard().observe_usage_forecast(
            &id,
            "7d",
            38. + i as f64,
            Some(now + chrono::Duration::hours(2)),
            now - chrono::Duration::minutes(40 - i * 10),
        );
    }
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    let relay = RelayState::new(store.clone(), &cfg, obs.clone(), Arc::default()).unwrap();
    assert_eq!(store.codex_pace().mode, Mode::Off);
    let apply = |plan: &CodexPace| {
        let current = relay.live_settings(None).unwrap();
        let patch = serde_json::from_value(json!({"revision":current.revision, "codex_pace":plan}))
            .unwrap();
        let updated = relay.live_settings(Some(&patch)).unwrap();
        assert_eq!(&updated.runtime.unwrap().codex_pace, plan);
    };

    let model = Some("gpt-6.3-astra");
    let dispatch = || relay.dispatch_data_allowed(None, &id, model);
    assert!(!dispatch().await);
    for soft in [false, true] {
        store.set_quota_policy(
            &id,
            crate::config::QuotaPolicy {
                soft_5h: soft,
                soft_7d: soft,
                ..Default::default()
            },
        );
        for mode in [Mode::Boost, Mode::Balance] {
            let plan = CodexPace {
                mode,
                ..cfg.codex_pace.clone()
            };
            apply(&plan);
            obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
                .unwrap();
            assert!(dispatch().await);
            assert!(relay.reserve_dispatch_allowed(&id, model));
            let account = store.load(&id).unwrap();
            assert_eq!((account.reserve_5h, account.reserve_7d), (50, 40));
            assert!(relay.pace_proposal(&id, model).await.is_none());
            apply(&CodexPace {
                use_reserve: false,
                ..plan.clone()
            });
            assert!(!dispatch().await);
            assert!(!relay.reserve_dispatch_allowed(&id, model));
            apply(&plan);
            assert!(dispatch().await);
            apply(&CodexPace::default());
            assert!(!relay.reserve_dispatch_allowed(&id, model));
        }
    }
    apply(&cfg.codex_pace);
    let q = obs.quota_snapshot(&id).unwrap();
    assert!(
        !relay
            .pace
            .reserve_active("other", &cfg.codex_pace, &q, Utc::now())
    );
    assert!(!relay.pace.reserve_active(
        &id,
        &cfg.codex_pace,
        &q,
        Utc::now() + chrono::Duration::minutes(6)
    ));
    assert!(!relay.pace.reserve_active(
        &id,
        &cfg.codex_pace,
        &q,
        Utc::now() + chrono::Duration::minutes(31)
    ));
    let mut uncertain = q.clone();
    uncertain["pending_resets"] = json!({"7d":true});
    assert!(
        !relay
            .pace
            .reserve_active(&id, &cfg.codex_pace, &uncertain, Utc::now())
    );
    // 일반 유연 예외는 다음 요청만 허용한다. 별도 승인 없이 자동 Fast 근거로 쓰지 않는다.
    let mut usual = cfg.codex_pace.clone();
    usual.use_reserve = false;
    usual.until = Utc::now().timestamp() + 7200;
    apply(&usual);
    let mut ordinary = store.load(&id).unwrap();
    ordinary.reserve_5h = 0;
    ordinary.reserve_7d = 15;
    // 관측기는 미래 표본을 버린다. 앞의 양수 크레딧 회차와 분리해 과거 표본만 넣는다.
    let history = qb_testkit::fixture::tempdir_in(home.path()).unwrap();
    qb_testkit::fixture::configure_home(history.path()).unwrap();
    let regular_obs = Observability::new(history.path(), None).unwrap();
    regular_obs.dashboard().attach(&relay.bindings, &cfg);
    let reference = Utc::now();
    let reset = reference + chrono::Duration::minutes(10);
    for i in 0..=4 {
        regular_obs.dashboard().observe_usage_forecast(
            &id,
            "7d",
            81. + f64::from(i),
            Some(reset),
            reference - chrono::Duration::minutes(i64::from(40 - i * 10)),
        );
    }
    let mut quota = observation(reference, 85.);
    quota["windows"][0]["reset_at"] = json!(reset);
    let mut admission = ordinary.clone();
    crate::account_runtime::quota_policy::project(
        &store,
        &regular_obs,
        &mut admission,
        Some(&quota),
        reference,
    );
    assert_eq!(admission.reserve_7d, 0);
    assert!(
        crate::account_runtime::quota_policy::include_reserve(
            &store,
            &regular_obs,
            &mut ordinary,
            Some(&quota),
            reference
        )
        .is_none()
    );
    assert_eq!(ordinary.reserve_7d, 15);
    let constrained = sample(&quota, reference, usual.until, [0, ordinary.reserve_7d]).unwrap();
    assert!(reference.timestamp() < constrained.valid_until);
    assert_eq!(
        Track::default().advise(
            Mode::Boost,
            false,
            &constrained,
            reference.timestamp(),
            None,
            true
        ),
        Err("protected")
    );
    apply(&cfg.codex_pace);
    let set_floor = |value| {
        store
            .update_reserve_settings(&id, None, None, None, Some(value), |a| a.reserve_7d = value)
            .unwrap()
    };
    set_floor(100);
    assert!(!dispatch().await);
    assert!(!relay.reserve_dispatch_allowed(&id, model));
    set_floor(40);
    headers.insert("x-codex-secondary-used-percent", "99".parse().unwrap());
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    assert!(!dispatch().await);
    assert!(!relay.reserve_dispatch_allowed(&id, model));
    headers.insert("x-codex-secondary-used-percent", "100".parse().unwrap());
    obs.observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    assert!(!dispatch().await);
    let mixed = |short: f64, hours: i64| {
        let now = Utc::now();
        let poll = json!({"source":"poll","observed_at":now,"windows":[
            {"name":"7d","used_pct":62.0,"observed_at":now,"reset_at":now+chrono::Duration::days(7)},
            {"name":"5h","used_pct":short,"observed_at":now,"reset_at":now+chrono::Duration::hours(hours)}]});
        obs.observe_codex_poll_reported(&id, poll, &Default::default(), None, 0)
            .unwrap();
    };
    mixed(70., 1);
    assert!(!relay.reserve_dispatch_allowed(&id, model));
    assert_eq!(relay.pace.status(&cfg.codex_pace)[&id], "stopped");
    apply(&cfg.codex_pace);
    assert!(dispatch().await);
    assert!(relay.reserve_dispatch_allowed(&id, model));
    let balance = CodexPace {
        mode: Mode::Balance,
        ..cfg.codex_pace.clone()
    };
    apply(&balance);
    assert!(dispatch().await);
    store.set_quota_policy(
        &id,
        crate::config::QuotaPolicy {
            boost_until: Utc::now().timestamp() + 300,
            ..Default::default()
        },
    );
    assert!(!relay.reserve_dispatch_allowed(&id, model));
    apply(&cfg.codex_pace);
    assert!(dispatch().await);
    mixed(55., 5);
    assert!(!dispatch().await);
    assert!(!relay.reserve_dispatch_allowed(&id, model));
    assert_eq!(relay.pace.status(&cfg.codex_pace)[&id], "stopped");
}

#[test]
fn pace_reserve_stale_reading_can_pin_but_never_authorize_the_next_cycle() {
    let now = Utc::now();
    let end = now.timestamp() + 1800;
    let stale = now - chrono::Duration::seconds(301);
    let mut q = observation(stale, 80.);
    q["windows"][0]["reset_at"] = json!(now + chrono::Duration::seconds(10));
    assert!(sample(&q, now, end, [0, 0]).is_err());
    let mut t = Track::default();
    let baseline = read_sample(&q, now, end, [0, 0], false).unwrap();
    assert!(t.observe(&baseline, end, now.timestamp()));
    let later = now + chrono::Duration::seconds(20);
    let next = sample(&observation(later, 1.), later, end, [0, 0]).unwrap();
    assert!(!t.observe(&next, end, later.timestamp()));
    assert!(t.stopped);
}

#[test]
fn pace_target_lookup_failure_keeps_the_global_plan_until_a_change_is_confirmed() {
    let c = Controller::default();
    let id = "cx-123abc".to_string();
    let plan = CodexPace {
        mode: Mode::Balance,
        accounts: vec![id.clone()],
        until: i64::MAX,
        use_reserve: true,
        ..Default::default()
    };
    let target = |grant: &str| {
        Some(Target {
            end: i64::MAX,
            grant: Some(grant.to_owned()),
            goal: (true, 0),
        })
    };
    c.apply(BTreeMap::from([(id.clone(), target("original"))]), &plan);
    c.check_targets(BTreeMap::from([(id.clone(), None)]), 100);
    assert_eq!(c.status(&plan)[&id], "waiting");
    let now = Utc::now();
    let q = observation(now, 70.);
    c.observe_reserve_cycle(&id, &q, now);
    assert_eq!(
        c.reserve_until(
            &id,
            &plan,
            &q,
            now,
            crate::config::QuotaPolicy {
                boost_expiry: true,
                ..Default::default()
            }
        ),
        None
    );
    c.check_targets(BTreeMap::from([(id.clone(), target("original"))]), 100);
    assert_eq!(c.status(&plan)[&id], "waiting");
    c.check_targets(BTreeMap::from([(id.clone(), target("replacement"))]), 100);
    assert_eq!(c.status(&plan)[&id], "stopped");
}

#[test]
fn pace_grace_requires_an_observation_after_the_goal_in_the_same_cycle() {
    let goal = Utc::now();
    let before = goal - chrono::Duration::seconds(1);
    let after = goal + chrono::Duration::seconds(1);
    for mode in [Mode::Balance, Mode::Boost] {
        let plan = CodexPace {
            mode,
            until: goal.timestamp() + CodexPace::GRACE,
            after_goal: true,
            ..Default::default()
        };
        let mut track = Track::default();
        let first = observation(before, 20.);
        let mut s = sample(&first, before, plan.until, [0, 0]).unwrap();
        assert!(track.observe(&s, plan.until, before.timestamp()));
        s.check_goal(&plan, before, &first).unwrap();
        assert_eq!(s.valid_until, goal.timestamp());
        assert!(s.check_goal(&plan, after, &first).is_err());
        let mut latest = observation(after, 21.);
        let mut s = sample(&latest, after, plan.until, [0, 0]).unwrap();
        s.check_goal(&plan, after, &latest).unwrap();
        assert_eq!(s.valid_until, plan.until);
        assert!(track.observe(&s, plan.until, after.timestamp()));
        latest["pending_resets"] = json!({"7d":true});
        assert!(s.check_goal(&plan, after, &latest).is_err());
        let reset = sample(&observation(after, 0.), after, plan.until, [0, 0]).unwrap();
        assert!(!track.observe(&reset, plan.until, after.timestamp()));
        assert!(!track.observe(&s, plan.until, after.timestamp()));
        assert!(!Track::default().observe(&s, plan.until, plan.until));
    }
}
