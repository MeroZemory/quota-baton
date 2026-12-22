//! D45: reopening a conversation whose account only a limit blocks.
use super::*;
use crate::accounts::{Health, HealthReason};

const NAME: &str = "d45-limited-owner";
const KEY: &str = "codex:d45-limited-owner";

struct Resume {
    f: Fixture,
    second: String,
    reset: chrono::DateTime<chrono::Utc>,
}

impl Resume {
    /// A conversation on `f.id` with the model `common`; a second account exists.
    async fn new() -> Self {
        let f = Fixture::with_usage_fake().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        warm_issue_catalog(&f, &second, &["common"]).await;
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(first.account, f.id);
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        f.relay
            .bindings
            .resolve_launch(
                Some(&pin.metadata().binding_anchor_key),
                Some(KEY),
                chrono::Utc::now(),
            )
            .unwrap();
        drop(pin);
        // It has already sent a request there, so a drain leaves it alone.
        f.relay
            .bindings
            .begin_request_async(Some(KEY), &f.id)
            .await
            .unwrap()
            .dispatched();
        Self {
            f,
            second,
            reset: chrono::Utc::now() + chrono::Duration::days(6),
        }
    }

    fn edit(&self, id: &str, change: impl FnOnce(&mut Account)) {
        self.f.relay.store.update_metadata(id, change).unwrap();
    }

    fn limit_owner(&self) {
        self.edit(&self.f.id, |account| {
            quota_hold(account, None, self.reset);
            account.quota_cooling.as_mut().unwrap().window = "7d".into();
        });
    }

    fn drain_second(&self) {
        self.edit(&self.second, |account| account.drain = true);
    }

    /// The core restarted: no menu is in memory.
    fn forget_menus(&self) {
        for id in [&self.f.id, &self.second] {
            self.f.relay.catalogs.remove(id).unwrap();
        }
    }

    fn request() -> LaunchRequest {
        LaunchRequest {
            resume_id: Some(NAME.into()),
            ..issue_request(None)
        }
    }

    async fn resume(&self) -> Result<LaunchReply, LaunchError> {
        self.f.relay.issue_launch(Self::request(), 10200).await
    }

    /// Resume plus the diagnostics the terminal would show.
    async fn diagnosed(&self) -> (Result<LaunchReply, LaunchError>, serde_json::Value) {
        let operation = crate::issue_operation::IssueOperation::new(
            tokio::time::Instant::now() + ISSUE_CATALOG_BUDGET,
        );
        let result = self
            .f
            .relay
            .issue_launch_for_operation(Self::request(), 10200, operation.clone())
            .await;
        let report = serde_json::to_value(operation.report().clone()).unwrap();
        (result, report)
    }

    fn owner(&self) -> Option<String> {
        self.f.relay.bindings.current(Some(KEY))
    }

    /// Every account move or placement written so far.
    fn moves(&self) -> usize {
        self.f.relay.observability.flush().unwrap();
        let mut count = 0;
        for entry in fs::read_dir(self.f.relay.store.home().join("ledger")).unwrap() {
            let text = fs::read_to_string(entry.unwrap().path()).unwrap();
            count += text.matches("\"binding_move\"").count();
            count += text.matches("\"event\":\"placement\"").count();
        }
        count
    }
}

fn assert_limited(error: LaunchError, owner: &str, reset: chrono::DateTime<chrono::Utc>) {
    let LaunchError::ModelLimited {
        retry_after,
        earliest_account,
        reset_at,
    } = error
    else {
        panic!("expected model_limited, got {error:?}");
    };
    assert_eq!(earliest_account, owner);
    assert_eq!(reset_at, reset);
    assert!(retry_after > 5 * 86_400, "{retry_after}");
}

/// Requester item 1, through the authenticated admin boundary the CLI uses.
#[tokio::test]
async fn d45_limited_owner_without_a_menu_reports_the_limit_not_the_catalog() {
    let r = Resume::new().await;
    r.limit_owner();
    r.drain_second();
    let mut config = Config::default();
    config.server.data_port = 0;
    config.server.admin_port = 0;
    let mut servers = crate::http::spawn_with_routes(
        &config,
        crate::local_secrets::LocalSecrets {
            client_key: "synthetic-d45-client".into(),
            admin_token: "synthetic-d45-admin".into(),
        },
        crate::relay::router(r.f.relay.clone()),
        crate::admin::runtime_routes(r.f.relay.clone(), 10200),
    )
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for disabled in [false, true] {
        if disabled {
            r.edit(&r.second, |a| a.user_state = UserState::Disabled);
        }
        r.forget_menus();
        r.f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
        let response = client
            .post(format!("http://{}/admin/v1/launches", servers.admin_addr))
            .bearer_auth("synthetic-d45-admin")
            .json(&json!({"resume_id": NAME}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = response.bytes().await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let error = &value["error"];
        assert_eq!(error["code"], "launch_unavailable", "{value}");
        assert_eq!(error["reason"], "model_limited", "{value}");
        assert_eq!(error["earliest_account"], r.f.id);
        assert_eq!(error["reset_at"], json!(r.reset));
        assert!(error["retry_after"].as_u64().unwrap() > 5 * 86_400);
        assert!(error["diagnostics"]["cause"].is_null(), "{value}");
        let shown = crate::launch_diagnostics::admin_message(&bytes).unwrap();
        for catalog in ["Model verification did not complete", "catalog_lookup"] {
            assert!(!shown.contains(catalog), "{shown}");
        }
        assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()));
    }
    servers.shutdown();
    (&mut servers.data_task).await.unwrap().unwrap();
    (&mut servers.admin_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn d45_catalog_failure_on_a_usable_account_still_says_catalog() {
    let r = Resume::new().await;
    r.limit_owner();
    r.forget_menus();
    // Neither the usable account's menu nor the owner's can be read.
    for _ in 0..2 {
        r.f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
    }
    let (result, report) = r.diagnosed().await;
    let result = result.map(|reply| reply.account);
    assert!(
        matches!(result, Err(LaunchError::Unavailable)),
        "{result:?}"
    );
    assert_eq!(report["cause"], "catalog", "{report}");
}

/// Requester item 3 and the limit answer of the reopened conversation.
#[tokio::test]
async fn d45_limited_owner_reopens_in_place_and_requests_get_the_limit() {
    let r = Resume::new().await;
    r.limit_owner();
    r.drain_second();
    r.forget_menus();
    let moves = r.moves();
    // Only the owner's menu is requested; the drained account's never is.
    r.f.reply(
        StatusCode::OK,
        json!({"models":[{"slug":"common"},{"slug":"other"}]}),
    );
    let before = r.f.upstream.state.requests().len();
    let reply = r.resume().await.expect("a limited owner can be reopened");
    assert_eq!(reply.account, r.f.id);
    assert_eq!(reply.model.as_deref(), Some("common"));
    let requests = r.f.upstream.state.requests();
    assert_eq!(requests.len(), before + 1);
    assert!(requests[before].path_and_query.starts_with("/models"));
    assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()));
    assert_eq!(r.moves(), moves, "no account move and no new placement");

    let mut config = Config::default();
    config.server.data_port = 0;
    config.server.admin_port = 0;
    let mut servers = crate::http::spawn_with_routes(
        &config,
        crate::local_secrets::LocalSecrets {
            client_key: "synthetic-d45-client".into(),
            admin_token: "synthetic-d45-admin".into(),
        },
        crate::relay::router(r.f.relay.clone()),
        crate::admin::runtime_routes(r.f.relay.clone(), 10200),
    )
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!(
        "http://{}/l/{}/v1",
        servers.data_addr,
        issued_handle(&reply)
    );
    // The client reads its menu before anything else.
    let menu: serde_json::Value = client
        .get(format!("{base}/models"))
        .bearer_auth("synthetic-d45-client")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(menu["models"][0]["slug"], "common");
    let sent = client
        .post(format!("{base}/responses"))
        .bearer_auth("synthetic-d45-client")
        .header("session-id", NAME)
        .json(&json!({"model":"common","input":"synthetic","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), StatusCode::TOO_MANY_REQUESTS);
    let refused: serde_json::Value = sent.json().await.unwrap();
    assert_eq!(refused["error"]["type"], "usage_limit_reached", "{refused}");
    assert_eq!(
        refused["error"]["resets_at"],
        r.reset.timestamp(),
        "{refused}"
    );
    assert!(
        r.f.upstream
            .state
            .requests()
            .iter()
            .all(|request| request.path_and_query != "/responses"),
        "a limited owner never reaches the provider"
    );
    assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()));
    servers.shutdown();
    (&mut servers.data_task).await.unwrap().unwrap();
    (&mut servers.admin_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn d45_reserve_owner_reopens_and_an_unreachable_menu_uses_the_last_known_one() {
    // Protected by its own reserve, with a fresh reading below it.
    let r = Resume::new().await;
    let now = chrono::Utc::now();
    r.edit(&r.f.id, |a| a.reserve_7d = 70);
    r.f.relay.observability.observe_poll(&r.f.id, json!({
        "observed_at":now,"source":"poll","windows":[
            {"name":"primary","used_pct":10,"observed_at":now,"reset_at":now+chrono::Duration::hours(3)},
            {"name":"secondary","used_pct":40,"observed_at":now,"reset_at":r.reset}
        ]
    }),true).unwrap();
    r.drain_second();
    let moves = r.moves();
    assert_eq!(r.resume().await.unwrap().account, r.f.id);
    assert_eq!(r.moves(), moves);

    // Limited, and every menu request fails: the last known menu is enough.
    let r = Resume::new().await;
    r.limit_owner();
    r.drain_second();
    r.f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
    assert!(
        r.f.relay
            .launch_catalog(&r.f.id, true, false)
            .await
            .is_err()
    );
    r.f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
    assert_eq!(r.resume().await.unwrap().account, r.f.id);

    // A draining owner still keeps its own conversation.
    r.edit(&r.f.id, |a| a.drain = true);
    assert_eq!(r.resume().await.unwrap().account, r.f.id);

    // A model outside that menu is still refused, not opened on trust.
    let refused =
        r.f.relay
            .issue_launch(
                LaunchRequest {
                    model: Some("absent".into()),
                    model_is_explicit: true,
                    ..Resume::request()
                },
                10200,
            )
            .await;
    assert!(refused.is_err());
    assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()));
}

/// A drain keeps the account's own conversations, also when no menu survived
/// the restart: only the owner's menu is read again.
#[tokio::test]
async fn d45_limited_and_draining_owner_reopens_after_a_restart() {
    let r = Resume::new().await;
    r.limit_owner();
    r.edit(&r.f.id, |a| a.drain = true);
    r.drain_second();
    r.forget_menus();
    let moves = r.moves();
    let before = r.f.upstream.state.requests().len();
    r.f.reply(StatusCode::OK, json!({"models":[{"slug":"common"}]}));
    assert_eq!(r.resume().await.unwrap().account, r.f.id);
    assert_eq!(r.f.upstream.state.requests().len(), before + 1);
    assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()));
    assert_eq!(r.moves(), moves);
}

#[tokio::test]
async fn d45_other_owner_states_and_fresh_launches_still_refuse() {
    type Change = fn(&mut Account, chrono::DateTime<chrono::Utc>);
    let states: [(&str, Change); 6] = [
        ("disabled", |a, _| a.user_state = UserState::Disabled),
        ("paused", |a, _| a.user_state = UserState::Paused),
        ("needs_relogin", |a, _| {
            a.health = Health::NeedsRelogin {
                reason: "synthetic".into(),
                since: chrono::Utc::now(),
            }
        }),
        ("link_stale", |a, until| {
            a.health = Health::Cooling {
                reason: HealthReason::LinkStale,
                until,
                scope: "account".into(),
            }
        }),
        ("payment", |a, until| {
            a.health = Health::Cooling {
                reason: HealthReason::Payment,
                until,
                scope: "account".into(),
            }
        }),
        // Payment also outlives the limit that currently hides it.
        ("payment behind a limit", |a, until| {
            a.payment_until = Some(until)
        }),
    ];
    for (state, change) in states {
        let r = Resume::new().await;
        r.limit_owner();
        r.drain_second();
        r.edit(&r.f.id, |a| change(a, r.reset));
        let result = r.resume().await.map(|reply| reply.account);
        assert!(
            matches!(result, Err(LaunchError::Unavailable)),
            "{state}: {result:?}"
        );
        assert_eq!(r.owner().as_deref(), Some(r.f.id.as_str()), "{state}");
    }

    // A fresh launch has no conversation to keep; it reports the limit.
    let r = Resume::new().await;
    r.limit_owner();
    r.drain_second();
    let fresh =
        r.f.relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await;
    assert_limited(fresh.err().unwrap(), &r.f.id, r.reset);
}

#[tokio::test]
async fn d45_eligible_destination_still_takes_the_conversation() {
    let r = Resume::new().await;
    r.limit_owner();
    let before = r.f.upstream.state.requests().len();
    assert_eq!(r.resume().await.unwrap().account, r.second);
    assert_eq!(r.owner().as_deref(), Some(r.second.as_str()));
    assert_eq!(
        r.f.upstream.state.requests().len(),
        before,
        "the limited owner's menu is not requested"
    );
}
