#![cfg(windows)]

//! C7/C8 regressions through loopback HTTP and the runtime admin router.
#[path = "support/d41_reserve_relay.rs"]
mod d41_reserve_relay;
#[path = "support/n5c_launch_http.rs"]
mod n5c_launch_http;
#[path = "support/routing_http.rs"]
mod routing_http;
#[cfg(feature = "testkit")]
#[path = "support/routing_wait_http.rs"]
mod routing_wait_http;
use axum::http::{HeaderMap, StatusCode};
use chrono::{Duration as ChronoDuration, Utc};
use qb_core::{
    accounts::{AccountStore, Health, HealthReason, Provider, QuotaCooling, import},
    config::Config,
    debug_pin::DebugPins,
    http::{self, RunningServers},
    local_secrets::LocalSecrets,
    observability::Observability,
    relay::{self, RelayState},
};
use qb_testkit::{ScriptedResponse, ScriptedUpstream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

// 테스트 활성 대기·클라이언트 요청의 상한(실패 시에만 의미). 전체 행렬 부하를 감안한다.
const DEADLINE: Duration = Duration::from_secs(15);
const RAW: &str = r#"{ "input": "conversation-marker", "encrypted_content": "verbatim" }"#;
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    servers: RunningServers,
    state: Arc<RelayState>,
    store: Arc<AccountStore>,
    obs: Arc<Observability>,
    fake: ScriptedUpstream,
    client: reqwest::Client,
    home: PathBuf,
    _root: tempfile::TempDir,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Harness {
    async fn new(provider: Provider) -> Self {
        Self::with_hold(provider, 60).await
    }

    async fn with_hold(provider: Provider, reset_hold_secs: u64) -> Self {
        Self::with_limits(provider, reset_hold_secs, 300, 60).await
    }
    async fn with_limits(
        provider: Provider,
        reset_hold_secs: u64,
        request_timeout_secs: u64,
        rate_hold_secs: u64,
    ) -> Self {
        Self::with_limits_and_config(
            provider,
            reset_hold_secs,
            request_timeout_secs,
            rate_hold_secs,
            |_| {},
        )
        .await
    }

    async fn with_limits_and_config(
        provider: Provider,
        reset_hold_secs: u64,
        request_timeout_secs: u64,
        rate_hold_secs: u64,
        configure: impl FnOnce(&mut Config),
    ) -> Self {
        Self::with_initial_usage(
            provider,
            reset_hold_secs,
            request_timeout_secs,
            rate_hold_secs,
            configure,
            true,
        )
        .await
    }

    async fn with_initial_usage(
        provider: Provider,
        reset_hold_secs: u64,
        request_timeout_secs: u64,
        rate_hold_secs: u64,
        configure: impl FnOnce(&mut Config),
        seed_usage: bool,
    ) -> Self {
        // Waiting behind other bounded cases is separate from the HTTP deadline.
        let serial = tokio::time::timeout(Duration::from_secs(120), SERIAL.lock())
            .await
            .unwrap();
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.sandbox/m4b");
        fs::create_dir_all(&base).unwrap();
        let root = qb_testkit::fixture::tempdir_in(base).unwrap();
        let home = root.path().join("home");
        let cpa = root.path().join("cpa");
        fs::create_dir_all(&cpa).unwrap();
        let mut activate = Vec::new();
        for i in 0..2 {
            let email = format!("m4b-{i}@example.invalid");
            let account = json!({
                "type": provider.as_str(), "email": email,
                "account_id": format!("synthetic-{i}"), "account_uuid": format!("uuid-{i}"),
                "organization_uuid": "org-fixture", "access_token": format!("synthetic-access-{i}"),
                "refresh_token": format!("synthetic-refresh-{i}"), "id_token": "synthetic-id",
                "expired": "2099-01-01T00:00:00Z", "last_refresh": "2026-01-01T00:00:00Z"
            });
            fs::write(
                cpa.join(format!("{i}.json")),
                serde_json::to_vec(&account).unwrap(),
            )
            .unwrap();
            activate.push(format!("{}:{email}", provider.as_str()));
        }
        let store = tokio::time::timeout(DEADLINE, async {
            loop {
                match AccountStore::acquire(&home) {
                    Ok(store) => break Arc::new(store),
                    Err(qb_core::accounts::StoreError::LeaseBusy) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("synthetic store: {error}"),
                }
            }
        })
        .await
        .unwrap();
        import::run(&store, &cpa, &activate, false).unwrap();
        let fake = tokio::time::timeout(DEADLINE, ScriptedUpstream::start())
            .await
            .unwrap()
            .unwrap();
        let mut config = Config::default();
        config.routing.reset_hold_secs = reset_hold_secs;
        config.routing.request_timeout_secs = request_timeout_secs;
        // Synthetic short deadlines must still satisfy the production trip bound.
        config.routing.move_guard.trip_seconds = config
            .routing
            .move_guard
            .trip_seconds
            .min(request_timeout_secs.saturating_sub(1));
        config.routing.rate_hold_secs = rate_hold_secs;
        config.server.data_port = 0;
        config.server.admin_port = 0;
        config.upstream.anthropic_base = fake.url.clone();
        config.upstream.codex_base = fake.url.clone();
        configure(&mut config);
        let obs = Arc::new(Observability::new(&home, None).unwrap());
        let state = Arc::new(
            RelayState::new(
                store.clone(),
                &config,
                obs.clone(),
                Arc::new(DebugPins::default()),
            )
            .unwrap()
            .with_token_endpoint(provider, fake.url.clone()),
        );
        let servers = tokio::time::timeout(
            DEADLINE,
            http::spawn_with_routes(
                &config,
                LocalSecrets {
                    client_key: "synthetic-client".into(),
                    admin_token: "synthetic-admin".into(),
                },
                relay::router(state.clone()),
                qb_core::admin::runtime_routes(state.clone(), 0),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(DEADLINE)
            .build()
            .unwrap();
        let harness = Self {
            servers,
            state,
            store,
            obs,
            fake,
            client,
            home,
            _root: root,
            _serial: serial,
        };
        if seed_usage {
            for id in harness.ids() {
                harness
                    .state
                    .accounts
                    .observe_headers(&id, provider, &usage(provider, 10))
                    .await;
            }
        }
        harness
    }

    async fn restart(self) -> Self {
        self.restart_with_fixture(|_| {}).await
    }

    async fn restart_with_fixture(self, edit: impl FnOnce(&Path)) -> Self {
        self.restart_with_config(edit, |_| {}).await
    }

    async fn restart_with_config(
        self,
        edit: impl FnOnce(&Path),
        configure: impl FnOnce(&mut Config),
    ) -> Self {
        self.state.bindings.flush().unwrap();
        self.obs.flush().unwrap();
        let Self {
            mut servers,
            state,
            store,
            obs,
            fake,
            client,
            home,
            _root,
            _serial,
        } = self;
        servers.data_task.abort();
        servers.admin_task.abort();
        let _ = tokio::time::timeout(DEADLINE, &mut servers.data_task)
            .await
            .unwrap();
        let _ = tokio::time::timeout(DEADLINE, &mut servers.admin_task)
            .await
            .unwrap();
        drop(servers);
        // Close accepted keep-alive connections before reacquiring the lease.
        drop(client);
        drop(state);
        drop(store);
        drop(obs);
        // Edit synthetic persisted state only after every writer has stopped.
        edit(&home);
        let store = tokio::time::timeout(DEADLINE, async {
            loop {
                match AccountStore::acquire(&home) {
                    Ok(store) => break Arc::new(store),
                    Err(qb_core::accounts::StoreError::LeaseBusy) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("restarted synthetic store: {error}"),
                }
            }
        })
        .await
        .unwrap();
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        config.upstream.anthropic_base = fake.url.clone();
        config.upstream.codex_base = fake.url.clone();
        configure(&mut config);
        let obs = Arc::new(Observability::new(&home, None).unwrap());
        let state = Arc::new(
            RelayState::new(
                store.clone(),
                &config,
                obs.clone(),
                Arc::new(DebugPins::default()),
            )
            .unwrap()
            .with_token_endpoint(Provider::Codex, fake.url.clone()),
        );
        let servers = tokio::time::timeout(
            DEADLINE,
            http::spawn_with_routes(
                &config,
                LocalSecrets {
                    client_key: "synthetic-client".into(),
                    admin_token: "synthetic-admin".into(),
                },
                relay::router(state.clone()),
                qb_core::admin::runtime_routes(state.clone(), 0),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(DEADLINE)
            .build()
            .unwrap();
        Self {
            servers,
            state,
            store,
            obs,
            fake,
            client,
            home,
            _root,
            _serial,
        }
    }

    fn ids(&self) -> Vec<String> {
        self.store
            .list()
            .unwrap()
            .into_iter()
            .map(|account| account.id)
            .collect()
    }

    async fn send(
        &self,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String, Vec<u8>) {
        let mut request = self
            .client
            .post(format!("http://{}{path}", self.servers.data_addr))
            .bearer_auth("synthetic-client")
            .header("content-type", "application/json")
            .body(body.to_owned());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let account = response
            .headers()
            .get("x-quota-baton-account")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = response.bytes().await.unwrap().to_vec();
        (status, account, body)
    }

    async fn turn(&self, path: &str, headers: &[(&str, &str)], body: &str) -> String {
        let (status, account, _) = self.send(path, headers, body).await;
        assert_eq!(status, 200);
        assert!(!account.is_empty());
        account
    }

    async fn admin(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let routing_get = method == reqwest::Method::GET && path == "/admin/v1/routing";
        let is_post = method == reqwest::Method::POST;
        let is_patch = method == reqwest::Method::PATCH;
        let mut request = self
            .client
            .request(method, format!("http://{}{path}", self.servers.admin_addr))
            .bearer_auth("synthetic-admin");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        let bytes = response.bytes().await.unwrap();
        if routing_get {
            routing_get_roundtrip(&bytes);
        }
        if is_post && path == "/admin/v1/routing" {
            action_roundtrip::<qb_proto::admin_action::RoutingMutationReply>(&bytes);
        } else if is_post && path == "/admin/v1/routing/move-guard/clear" {
            action_roundtrip::<qb_proto::admin_action::ClearedReply>(&bytes);
        } else if let Some(tail) = path.strip_prefix("/admin/v1/accounts/") {
            type AccountReply = qb_proto::admin_action::AccountActionReply<
                Provider,
                qb_core::accounts::UserState,
                Health,
            >;
            type ReleasedReply = qb_proto::admin_action::ReleaseHoldReply<
                Provider,
                qb_core::accounts::UserState,
                Health,
            >;
            if is_patch && !tail.contains('/') {
                action_roundtrip::<AccountReply>(&bytes);
            } else if is_post && let Some((_, action)) = tail.split_once('/') {
                match action {
                    "pause" | "resume" | "enable" | "disable" => {
                        action_roundtrip::<AccountReply>(&bytes)
                    }
                    "release-hold" => action_roundtrip::<ReleasedReply>(&bytes),
                    _ => {}
                }
            }
        }
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn drain(&self, id: &str) {
        let result = self
            .admin(
                reqwest::Method::PATCH,
                &format!("/admin/v1/accounts/{id}"),
                Some(json!({"drain": true})),
            )
            .await;
        assert_eq!(result["drain"], true);
    }

    async fn pause(&self, id: &str) {
        self.admin(
            reqwest::Method::POST,
            &format!("/admin/v1/accounts/{id}/pause"),
            None,
        )
        .await;
    }

    async fn counts(&self, expected: &[(&str, u64)]) {
        tokio::time::timeout(DEADLINE, async {
            loop {
                let state = self
                    .admin(reqwest::Method::GET, "/admin/v1/state", None)
                    .await;
                let total: u64 = expected.iter().map(|(_, count)| count).sum();
                if state["bindings"]["count"] == total
                    && expected.iter().all(|(id, count)| {
                        state["accounts"].as_array().unwrap().iter().any(|account| {
                            account["id"] == *id && account["bound_sessions"] == *count
                        })
                    })
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("runtime admin binding counts did not converge");
    }

    fn ledger(&self) -> Vec<Value> {
        self.obs.flush().unwrap();
        fs::read_dir(self.home.join("ledger"))
            .unwrap()
            .flat_map(|entry| {
                let text = fs::read_to_string(entry.unwrap().path()).unwrap();
                for secret in [
                    "synthetic-access",
                    "synthetic-refresh",
                    "synthetic-id",
                    "synthetic-client",
                    "synthetic-admin",
                    "conversation-marker",
                    "ledger-session",
                ] {
                    assert!(!text.contains(secret), "ledger leaked {secret}");
                }
                text.lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

#[tokio::test]
async fn r15_launch_route_shared_response_exact_roundtrip() {
    let h = Harness::new(Provider::Codex).await;
    tokio::time::timeout(DEADLINE, async {
        // Follow the protected m4a_http R11 route harness: the general m4b
        // fixture has data_port=0, which issuance deliberately rejects.
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        let servers = http::spawn_with_routes(
            &config,
            LocalSecrets {
                client_key: "synthetic-client".into(),
                admin_token: "synthetic-admin".into(),
            },
            relay::router(h.state.clone()),
            qb_core::admin::runtime_routes(h.state.clone(), h.servers.data_addr.port()),
        )
        .await
        .unwrap();
        let url = format!("http://{}/admin/v1/launches", servers.admin_addr);
        let request = json!({"model":"synthetic-model", "model_is_explicit":true});
        let denied = h.client.post(&url).json(&request).send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        denied.bytes().await.unwrap();
        assert!(h.fake.state.requests().is_empty());
        for _ in h.ids() {
            h.fake.state.push(ScriptedResponse::json(
                StatusCode::OK,
                r#"{"models":[{"slug":"synthetic-model"}]}"#,
            ));
        }
        let response = h
            .client
            .post(&url)
            .bearer_auth("synthetic-admin")
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["pragma"], "no-cache");
        assert_eq!(response.headers()["content-type"], "application/json");
        // Actual protected-route bytes, not a constructed stand-in reply.
        let body = response.bytes().await.unwrap();
        let reply: qb_proto::admin_launch::LaunchReply = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            serde_json::to_vec(&reply).unwrap().as_slice(),
            body.as_ref()
        );
        assert!(h.ids().contains(&reply.account));
        assert_eq!(reply.model.as_deref(), Some("synthetic-model"));
        assert_eq!(reply.catalog_url, format!("{}/models", reply.base_url));
        let prefix = format!("http://127.0.0.1:{}/l/", h.servers.data_addr.port());
        let token = reply
            .base_url
            .strip_prefix(&prefix)
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        assert_eq!(token.len(), 43);
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        );
        assert!(!h.fake.state.requests().is_empty());
        servers.shutdown();
        servers.wait_for_listener_close().await;
    })
    .await
    .expect("synthetic launch response contract deadline");
}

fn action_roundtrip<T: serde::de::DeserializeOwned + serde::Serialize>(body: &[u8]) {
    let reply: T = serde_json::from_slice(body)
        .unwrap_or_else(|_| panic!("admin action body violates shared contract"));
    let encoded =
        serde_json::to_vec(&reply).unwrap_or_else(|_| panic!("admin action body encoding failed"));
    assert!(
        encoded.as_slice() == body,
        "admin action body changed on roundtrip"
    );
}

#[tokio::test]
async fn r15_action_ack_routes_keep_shapes_and_auth() {
    let h = Harness::new(Provider::Codex).await;
    let id = h.ids()[0].clone();
    let policies_before = h.state.bindings.policies.list();
    let state_before = h.store.load(&id).unwrap().user_state;
    for path in [
        "/admin/v1/routing".to_owned(),
        "/admin/v1/routing/move-guard/clear".to_owned(),
        format!("/admin/v1/accounts/{id}/pause"),
    ] {
        let denied = h
            .client
            .post(format!("http://{}{path}", h.servers.admin_addr))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        denied.bytes().await.unwrap();
    }
    assert_eq!(h.state.bindings.policies.list(), policies_before);
    assert_eq!(h.store.load(&id).unwrap().user_state, state_before);
    let native = "12345678-1234-4234-8234-123456789abc";
    let updated = h
        .admin(
            reqwest::Method::POST,
            "/admin/v1/routing",
            Some(json!({"kind":"claude_urgent_launch", "session_id":native})),
        )
        .await;
    assert_eq!(updated, json!({"updated":true}));
    let project = h.admin(reqwest::Method::POST, "/admin/v1/routing", Some(json!({"kind":"project", "name":"synthetic action project", "settings":{"mode":"strict", "reset_wait_secs":0}}))).await;
    assert_eq!(project.as_object().unwrap().len(), 1);
    assert!(!project["id"].as_str().unwrap().is_empty());
    let session_id = qb_core::routing::session_id(&format!("claude:{native}"));
    for request in [
        json!({"kind":"urgent", "id":session_id, "on_5h_limit":"wait"}),
        json!({"kind":"session", "id":session_id, "project":project["id"]}),
    ] {
        assert_eq!(
            h.admin(reqwest::Method::POST, "/admin/v1/routing", Some(request))
                .await,
            json!({"updated":true})
        );
    }
    assert_eq!(
        h.admin(
            reqwest::Method::POST,
            "/admin/v1/routing/move-guard/clear",
            None
        )
        .await,
        json!({"cleared":true})
    );
    for (action, expected_state) in [
        ("pause", qb_core::accounts::UserState::Paused),
        ("resume", qb_core::accounts::UserState::Active),
        ("disable", qb_core::accounts::UserState::Disabled),
        ("enable", qb_core::accounts::UserState::Active),
    ] {
        let reply = h
            .admin(
                reqwest::Method::POST,
                &format!("/admin/v1/accounts/{id}/{action}"),
                None,
            )
            .await;
        let account = h.store.load(&id).unwrap();
        assert_eq!(account.user_state, expected_state);
        // Original producer expression is the legacy wire oracle; values come
        // from the persisted mutation, never a preconstructed shared DTO.
        assert_eq!(
            reply,
            json!({"id":account.id,"provider":account.provider,"label":account.label,"email":account.email,"plan":account.plan,"user_state":account.user_state,"health":account.health,"drain":account.drain,"allow_credits":account.allow_credits})
        );
    }
    let reply = h
        .admin(
            reqwest::Method::PATCH,
            &format!("/admin/v1/accounts/{id}"),
            Some(json!({"label":"synthetic patched", "drain":true, "allow_credits":true})),
        )
        .await;
    assert_eq!(reply["label"], "synthetic patched");
    assert_eq!(reply["drain"], true);
    assert_eq!(reply["allow_credits"], true);
    assert!(h.fake.state.requests().is_empty());
}

fn routing_get_roundtrip(body: &[u8]) {
    let reply: qb_proto::admin_routing::RoutingGet = serde_json::from_slice(body)
        .unwrap_or_else(|_| panic!("routing GET violates shared contract"));
    let encoded = serde_json::to_vec(&reply).unwrap();
    assert!(
        encoded.as_slice() == body,
        "routing GET roundtrip changed bytes"
    );
}

// Dedicated to the new contract case; existing Harness drop semantics stay unchanged.
async fn routing_contract_cleanup(h: Harness) -> Result<(), String> {
    let Harness {
        mut servers,
        state,
        store,
        obs,
        fake,
        client,
        home,
        _root,
        _serial,
    } = h;
    let limit = Duration::from_secs(10);
    let mut errors = Vec::new();
    servers.shutdown();
    drop(client);
    for task in [&mut servers.data_task, &mut servers.admin_task] {
        match tokio::time::timeout(limit, &mut *task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(_) => errors.push("server task failed"),
            Err(_) => {
                errors.push("server shutdown timed out");
                task.abort();
                // Reap after abort too: dropping a JoinHandle is not completion.
                let _ = task.await;
            }
        }
    }
    drop(servers);
    // Retain on any teardown failure (including a panicking cleanup thread).
    // No TempDir destructor may race outstanding owners.
    let root = _root.keep();
    let cleanup = std::thread::spawn(move || {
        drop(state);
        drop(fake);
        if Arc::strong_count(&store) != 1 {
            errors.push("fixture store owners remain after server join");
        }
        // AccountRuntime installs a store observer that owns an obs clone.
        // Release that callback before checking the remaining writer owner.
        drop(store);
        if Arc::strong_count(&obs) != 1 {
            errors.push("fixture observability owners remain after store drop");
        }
        if obs.flush().is_err() {
            errors.push("observability flush failed");
        }
        // Outside Tokio, Observability::drop stops and joins its writer inline.
        drop(obs);
        drop(home);
        if !errors.is_empty() {
            return Err(format!(
                "{}; retained {}",
                errors.join("; "),
                root.display()
            ));
        }
        std::fs::remove_dir_all(&root)
            .map_err(|error| format!("synthetic home removal failed: {error}"))?;
        if root.exists() {
            return Err("synthetic home remains after removal".into());
        }
        Ok(())
    })
    .join()
    .unwrap_or_else(|_| Err("ordinary cleanup thread panicked; synthetic home retained".into()));
    drop(_serial);
    cleanup
}

#[tokio::test]
async fn r15_routing_get_real_body_keeps_graph_and_forecast_variants() {
    use futures_util::FutureExt;
    for enabled in [false, true] {
        let h = Harness::with_limits_and_config(Provider::Codex, 60, 300, 60, |config| {
            config.routing.forecast_shadow = enabled;
        })
        .await;
        let body = std::panic::AssertUnwindSafe(async {
        let url = format!("http://{}/admin/v1/routing", h.servers.admin_addr);
        let denied = h.client.get(&url).send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        denied.bytes().await.unwrap();
        let id = h
            .turn(
                "/v1/responses",
                &[("session-id", "synthetic-routing-contract")],
                RAW,
            )
            .await;
        let project = h.admin(reqwest::Method::POST, "/admin/v1/routing", Some(json!({"kind":"project", "name":"synthetic routing", "settings":{"mode":"strict", "reset_wait_secs":7}}))).await;
        let session = qb_core::routing::session_id("codex:synthetic-routing-contract");
        h.admin(
            reqwest::Method::POST,
            "/admin/v1/routing",
            Some(json!({"kind":"session", "id":session, "project":project["id"]})),
        )
        .await;
        let view = h
            .admin(reqwest::Method::GET, "/admin/v1/routing", None)
            .await;
        assert!(!view["projects"].as_object().unwrap().is_empty());
        assert!(!view["sessions"].as_object().unwrap().is_empty());
        assert!(
            view["observed_sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == session && s["account"] == id)
        );
        let forecasts = view["forecast_shadow"].as_array().unwrap();
        assert_eq!(forecasts.len(), h.ids().len());
        for forecast in forecasts {
            let forecast = &forecast["forecast"];
            assert_eq!(forecast["enabled"], enabled);
            assert_eq!(forecast["placement_effect"], false);
            if enabled {
                assert_eq!(forecast.as_object().unwrap().len(), 6);
                let windows = forecast["windows"].as_array().unwrap();
                assert!(!windows.is_empty());
                assert!(
                    windows
                        .iter()
                        .all(|w| w["status"] == "fallback" && w.as_object().unwrap().len() == 3)
                );
            } else {
                assert_eq!(forecast.as_object().unwrap().len(), 2);
            }
        }
        }).catch_unwind().await;
        let cleanup = routing_contract_cleanup(h).await;
        if let Err(panic) = body {
            if let Err(error) = cleanup {
                eprintln!("{error}");
            }
            std::panic::resume_unwind(panic);
        }
        cleanup.unwrap_or_else(|error| panic!("{error}"));
    }
}

fn usage(provider: Provider, percent: u32) -> HeaderMap {
    let mut headers = HeaderMap::new();
    match provider {
        Provider::Claude => {
            for window in ["5h", "7d"] {
                headers.insert(
                    format!("anthropic-ratelimit-unified-{window}-utilization")
                        .parse::<axum::http::HeaderName>()
                        .unwrap(),
                    (f64::from(percent) / 100.0).to_string().parse().unwrap(),
                );
                headers.insert(
                    format!("anthropic-ratelimit-unified-{window}-reset")
                        .parse::<axum::http::HeaderName>()
                        .unwrap(),
                    (Utc::now().timestamp() + 86400)
                        .to_string()
                        .parse()
                        .unwrap(),
                );
            }
        }
        Provider::Codex => {
            for (slot, minutes) in [("primary", 300), ("secondary", 10080)] {
                for (suffix, value) in [
                    ("used-percent", percent.to_string()),
                    ("window-minutes", minutes.to_string()),
                    ("reset-at", (Utc::now().timestamp() + 86400).to_string()),
                ] {
                    headers.insert(
                        format!("x-codex-{slot}-{suffix}")
                            .parse::<axum::http::HeaderName>()
                            .unwrap(),
                        value.parse().unwrap(),
                    );
                }
            }
        }
    }
    headers
}

fn near_reset_limit() -> ScriptedResponse {
    ScriptedResponse::json(
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":2,"message":"synthetic quota"}}"#,
    )
}

#[tokio::test]
async fn precommit_quota_reset_hold_retries_same_account_once_with_exact_body() {
    let h = Harness::with_hold(Provider::Codex, 3).await;
    let headers = [("session-id", "in-request-hold")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    h.fake.state.push(near_reset_limit());
    h.fake
        .state
        .push(ScriptedResponse::json(StatusCode::OK, "{\"held\":true}"));
    let start = Instant::now();
    let (status, account, body) = h.send("/v1/responses", &headers, RAW).await;
    let elapsed = start.elapsed();
    assert_eq!(status, 200);
    assert_eq!(account, first);
    assert_eq!(body, b"{\"held\":true}");
    assert!(elapsed >= Duration::from_millis(1500), "{elapsed:?}");
    // 3초 hold 한 번 안에서 끝났는지(두 번째 hold 없음)만 본다. 부하 여유를 둔다.
    assert!(elapsed < Duration::from_millis(6000), "{elapsed:?}");
    let attempts = h.fake.state.requests();
    assert_eq!(attempts.len(), 3);
    for attempt in &attempts {
        assert_eq!(
            attempt.headers["authorization"],
            attempts[0].headers["authorization"]
        );
        assert_eq!(attempt.body.as_ref(), RAW.as_bytes());
    }
    assert!(
        !h.ledger()
            .iter()
            .any(|row| row["event"] == "binding_move" && !row["from"].is_null())
    );
}

#[tokio::test]
async fn second_precommit_429_fails_over_immediately_without_another_hold() {
    // Buffer these replies: ScriptedUpstream sleeps even for zero-delay chunks,
    // which would introduce an unrelated timer into the frozen-clock proof.
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
    let paused_tx = Arc::new(std::sync::Mutex::new(Some(paused_tx)));
    let app = axum::Router::new().fallback({
        let requests = requests.clone();
        move |request: axum::extract::Request| {
            let requests = requests.clone();
            let paused_tx = paused_tx.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, 1024).await.unwrap();
                let index = {
                    let mut requests = requests.lock().unwrap();
                    let index = requests.len();
                    requests.push(qb_testkit::RecordedRequest {
                        method: parts.method,
                        path_and_query: parts.uri.path_and_query().unwrap().as_str().into(),
                        headers: parts.headers,
                        body,
                        received_at: Instant::now(),
                    });
                    index
                };
                let reply = match index {
                    0 => ScriptedResponse::json(StatusCode::OK, "{\"fake\":true}"),
                    1 | 2 => near_reset_limit(),
                    3 => ScriptedResponse::json(StatusCode::OK, "{\"failover\":true}"),
                    _ => panic!("unexpected upstream attempt"),
                };
                assert_eq!(reply.chunks.len(), 1);
                assert_eq!(reply.chunks[0].0, Duration::ZERO);
                let mut response = axum::response::Response::new(axum::body::Body::from(
                    reply.chunks[0].1.clone(),
                ));
                *response.status_mut() = reply.status;
                *response.headers_mut() = reply.headers;
                if index == 2 {
                    // Freeze before A's second rejection reaches the relay, not
                    // merely when its request is captured. The first hold uses
                    // real time because account eligibility also checks Utc.
                    tokio::time::pause();
                    paused_tx
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(tokio::time::Instant::now())
                        .unwrap();
                }
                response
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    struct UpstreamTask(tokio::task::JoinHandle<()>);
    impl Drop for UpstreamTask {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _upstream = UpstreamTask(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    let h = Harness::with_limits_and_config(Provider::Codex, 3, 300, 60, |config| {
        config.upstream.codex_base = url;
    })
    .await;
    let headers = [("session-id", "hold-once")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    let request = h.send("/v1/responses", &headers, RAW);
    tokio::pin!(request);
    let frozen_at = tokio::select! {
        biased;
        frozen_at = paused_rx => frozen_at.expect("second quota response barrier dropped"),
        _ = &mut request => panic!("request completed without A's second quota rejection"),
    };
    let watchdog = Instant::now();
    let (status, account, body) = loop {
        tokio::select! {
            biased;
            result = &mut request => break result,
            _ = tokio::task::yield_now() => {
                // Keep runnable work so Tokio cannot auto-advance a second hold.
                // The existing HTTP deadline bounds liveness, not hold duration.
                assert!(watchdog.elapsed() < DEADLINE,
                    "failover did not complete with the second reset timer frozen");
            }
        }
    };
    assert_eq!(tokio::time::Instant::now(), frozen_at);
    tokio::time::resume();
    assert_eq!(status, 200);
    assert_eq!(account, other);
    assert_eq!(body, b"{\"failover\":true}");
    let attempts = requests.lock().unwrap().clone();
    assert_eq!(attempts.len(), 4);
    let first_hold = attempts[2].received_at - attempts[1].received_at;
    assert!(first_hold >= Duration::from_millis(1500), "{first_hold:?}");
    assert_eq!(
        attempts[1].headers["authorization"],
        attempts[0].headers["authorization"]
    );
    assert_eq!(
        attempts[2].headers["authorization"],
        attempts[0].headers["authorization"]
    );
    assert_ne!(
        attempts[3].headers["authorization"],
        attempts[0].headers["authorization"]
    );
    assert!(
        attempts
            .iter()
            .all(|attempt| attempt.body.as_ref() == RAW.as_bytes())
    );
    h.counts(&[(&first, 0), (&other, 1)]).await;
    let row = h
        .ledger()
        .into_iter()
        .find(|row| row["attempts"] == 3 && row["status"] == 200 && row["outcome"] == "ok")
        .expect("successful A/A/B request missing from ledger");
    let details = row["attempt_details"].as_array().unwrap();
    assert_eq!(details.len(), 3);
    assert_eq!(details[0]["account"], first);
    assert_eq!(details[1]["account"], first);
    assert_eq!(details[2]["account"], other);
    assert_eq!(details[0]["failover_reason"], "reset_hold_retry");
    assert_eq!(details[1]["failover_reason"], "quota");
    assert_eq!(
        details
            .iter()
            .filter(|attempt| attempt["failover_reason"] == "reset_hold_retry")
            .count(),
        1
    );
}

#[tokio::test]
async fn next_request_can_hold_again_after_failed_hold_without_a_move() {
    let h = Harness::with_hold(Provider::Codex, 3).await;
    let headers = [("session-id", "hold-per-request")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.pause(&other).await;
    for _ in 0..2 {
        // Use one clock sample and leave enough margin for a busy full-suite
        // process before relay selection starts.  The assertion is about the
        // reset hold, not about racing a two-second wall-clock boundary.
        let now = Utc::now();
        h.store
            .update_metadata(&first, |account| {
                account.health = Health::Cooling {
                    reason: HealthReason::Quota,
                    until: now + ChronoDuration::seconds(30),
                    scope: "account".into(),
                };
                account.quota_cooling = Some(QuotaCooling {
                    window: "7d".into(),
                    reset_at: now + ChronoDuration::milliseconds(2500),
                    started_at: now,
                });
            })
            .unwrap();
        // Atomic metadata writes can consume part of the reset interval under
        // full-suite IO load. Verify waiting until the actual deadline rather
        // than charging setup time to the request's elapsed time.
        let remaining = (now + ChronoDuration::milliseconds(2500) - Utc::now())
            .to_std()
            .unwrap_or_default();
        let start = Instant::now();
        let (status, _, body) = h.send("/v1/responses", &headers, RAW).await;
        let elapsed = start.elapsed();
        assert_eq!(status, 429);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["type"],
            "usage_limit_reached"
        );
        assert!(
            elapsed >= remaining.saturating_sub(Duration::from_millis(100)),
            "{elapsed:?}, remaining {remaining:?}"
        );
        assert!(elapsed < Duration::from_millis(3500), "{elapsed:?}");
        assert_eq!(h.fake.state.requests().len(), 1);
        h.counts(&[(&first, 1), (&other, 0)]).await;
    }
}

#[tokio::test]
async fn sticky_http_above_gate_keeps_binding_but_new_session_uses_other_account() {
    let h = Harness::new(Provider::Codex).await;
    let mut response = ScriptedResponse::json(StatusCode::OK, "{}");
    response.headers = usage(Provider::Codex, 95);
    h.fake.state.push(response);
    let first = h
        .turn("/v1/responses", &[("session-id", "warm")], RAW)
        .await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "warm")], RAW)
            .await,
        first
    );
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "fresh")], RAW)
            .await,
        other
    );
    h.counts(&[(&first, 1), (&other, 1)]).await;
}

#[tokio::test]
async fn projected_credit_limit_only_spreads_placement_and_never_cools_warm_binding() {
    let h = Harness::with_limits_and_config(Provider::Codex, 60, 300, 60, |config| {
        // Isolate reservation projection: only the ten pending requests should
        // raise observed 89% to 99%. Keep D20 charge/cap from deciding this
        // three-session proof; their defaults have separate anti-herding tests.
        config.routing.placement_allowance_pct = 0.0;
        config.routing.weak_evidence_new_sessions = 3;
    })
    .await;
    let headers = [("session-id", "projected-credit-limit")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.counts(&[(&first, 1), (&other, 0)]).await;
    assert!(!h.store.load(&first).unwrap().allow_credits);
    assert_eq!(h.state.accounts.inflight_count(&first), 0);
    assert_eq!(h.state.bindings.pending_count(&first), 0);

    let reset = Utc::now() + ChronoDuration::hours(1);
    let mut observed = usage(Provider::Codex, 89);
    for name in ["x-codex-primary-reset-at", "x-codex-secondary-reset-at"] {
        observed.insert(name, reset.timestamp().to_string().parse().unwrap());
    }
    h.state
        .accounts
        .observe_headers(&first, Provider::Codex, &observed)
        .await;
    assert_eq!(h.store.load(&first).unwrap().health, Health::Ready);
    h.state
        .accounts
        .observe_headers(&other, Provider::Codex, &usage(Provider::Codex, 95))
        .await;
    assert_eq!(
        h.turn(
            "/v1/responses",
            &[("session-id", "projection-control")],
            RAW
        )
        .await,
        first,
        "without pending work the known-passing account wins placement"
    );

    // Reservations alone supply the extra 10% that reaches the no-credits limit.
    let reservations: Vec<_> = (0..10)
        .map(|_| h.state.bindings.begin_request(None, &first))
        .collect();
    assert_eq!(h.state.bindings.pending_count(&first), 10);
    assert_eq!(h.state.accounts.inflight_count(&first), 0);
    let upstream_calls = h.fake.state.requests().len();
    assert_eq!(upstream_calls, 2);
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "projection-new")], RAW)
            .await,
        other
    );
    assert_eq!(h.fake.state.requests().len(), upstream_calls + 2);
    assert_eq!(h.state.accounts.inflight_count(&first), 0);
    assert_eq!(h.state.bindings.pending_count(&first), 10);
    assert_eq!(h.store.load(&first).unwrap().health, Health::Ready);
    assert!(h.store.load(&first).unwrap().quota_cooling.is_none());
    drop(reservations);
    assert_eq!(h.state.bindings.pending_count(&first), 0);
    assert_eq!(h.store.load(&first).unwrap().health, Health::Ready);
    assert!(h.store.load(&first).unwrap().quota_cooling.is_none());
    h.counts(&[(&first, 2), (&other, 1)]).await;
}

#[tokio::test]
async fn r8_unobserved_burst_spreads_actual_relay_credentials_and_ledgers_placement_evidence() {
    for provider in [Provider::Claude, Provider::Codex] {
        let h = Harness::with_initial_usage(provider, 60, 300, 60, |_| {}, false).await;
        let ids = h.ids();
        let mut counts = [0_u64; 2];
        let path = if provider == Provider::Claude {
            "/v1/messages"
        } else {
            "/v1/responses"
        };
        let session_header = if provider == Provider::Claude {
            "x-claude-code-session-id"
        } else {
            "session-id"
        };
        for n in 0..10 {
            let session = format!("r8-unobserved-{n}");
            let id = h.turn(path, &[(session_header, &session)], RAW).await;
            let index = ids.iter().position(|candidate| candidate == &id).unwrap();
            counts[index] += 1;
            assert!(counts[0].abs_diff(counts[1]) <= 1);
            let account = h.store.load(&id).unwrap();
            let tokens = h.store.tokens(&account).unwrap();
            let requests = h.fake.state.requests();
            assert_eq!(requests.len(), n + 1);
            assert_eq!(
                requests[n].headers["authorization"],
                format!("Bearer {}", tokens.access_token.as_str())
            );
            assert_eq!(requests[n].body.as_ref(), RAW.as_bytes());
            // The stored affinity must agree with the actual credential sent.
            assert_eq!(
                h.state
                    .bindings
                    .current(Some(&format!("{}:{session}", provider.as_str()))),
                Some(id)
            );
        }
        assert_eq!(counts, [5, 5]);
        let key = format!("{}:r8-unobserved-0", provider.as_str());
        let first = h.state.bindings.current(Some(&key)).unwrap();
        assert_eq!(
            h.turn(path, &[(session_header, "r8-unobserved-0")], RAW)
                .await,
            first
        );
        assert_eq!(h.fake.state.requests().len(), 11);
        h.counts(&[(&ids[0], 5), (&ids[1], 5)]).await;
        let rows = h.ledger();
        let placements: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "placement")
            .collect();
        assert_eq!(placements.len(), 10);
        assert!(
            placements
                .iter()
                .all(|row| row["evidence"] == "weak" && row["charge"] == 2.0)
        );
        assert!(
            placements[..2]
                .iter()
                .all(|row| row["capped"] == false && row["placed_since_obs"] == 0)
        );
        assert!(placements[2..].iter().all(|row| row["capped"] == true));
        for id in ids {
            let account = h.store.load(&id).unwrap();
            assert_eq!(account.health, Health::Ready);
            assert!(account.quota_cooling.is_none());
        }
    }
}

#[tokio::test]
async fn drain_blocks_new_placements_and_preserves_existing_http_binding() {
    let h = Harness::new(Provider::Codex).await;
    let first = h
        .turn("/v1/responses", &[("session-id", "existing")], RAW)
        .await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "existing")], RAW)
            .await,
        first
    );
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "new")], RAW).await,
        other
    );
    h.counts(&[(&first, 1), (&other, 1)]).await;
}

#[tokio::test]
async fn pause_forces_next_http_turn_to_move_and_admin_counts_follow() {
    let h = Harness::new(Provider::Codex).await;
    let first = h
        .turn("/v1/responses", &[("session-id", "paused")], RAW)
        .await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.counts(&[(&first, 1), (&other, 0)]).await;
    h.pause(&first).await;
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "paused")], RAW)
            .await,
        other
    );
    h.counts(&[(&first, 0), (&other, 1)]).await;
}

#[tokio::test]
async fn claude_parent_inheritance_and_forced_move_keep_entire_group_together() {
    let h = Harness::new(Provider::Claude).await;
    let root = [("x-claude-code-session-id", "group")];
    let child = [
        ("x-claude-code-session-id", "group"),
        ("x-claude-code-agent-id", "child"),
        ("x-claude-code-parent-agent-id", "main"),
    ];
    let grandchild = [
        ("x-claude-code-session-id", "group"),
        ("x-claude-code-agent-id", "grandchild"),
        ("x-claude-code-parent-agent-id", "child"),
    ];
    let first = h.turn("/v1/messages", &root, "{}").await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    assert_eq!(h.turn("/v1/messages", &child, "{}").await, first);
    assert_eq!(h.turn("/v1/messages", &grandchild, "{}").await, first);
    h.counts(&[(&first, 3), (&other, 0)]).await;
    h.pause(&first).await;
    assert_eq!(h.turn("/v1/messages", &grandchild, "{}").await, other);
    h.counts(&[(&first, 0), (&other, 3)]).await;
    assert_eq!(h.turn("/v1/messages", &root, "{}").await, other);
    assert_eq!(h.turn("/v1/messages", &child, "{}").await, other);
    let rows = h.ledger();
    let moves: Vec<_> = rows
        .iter()
        .filter(|row| row["event"] == "binding_move" && row["from"] == first)
        .collect();
    assert_eq!(moves.len(), 1, "one event per moved identity group");
    assert_eq!(moves[0]["keys"], 3);
    assert!(
        moves
            .iter()
            .all(|row| row["to"] == other && row["reason"] == "forced")
    );
    assert_eq!(
        moves
            .iter()
            .map(|row| row["bytes_in"].as_u64().unwrap_or(0))
            .sum::<u64>(),
        2,
        "the triggering {{}} request is charged once for the entire three-key group"
    );
}

#[tokio::test]
async fn codex_alpha_search_turn_metadata_shares_response_binding() {
    let h = Harness::new(Provider::Codex).await;
    let first = h
        .turn("/v1/responses", &[("Session-Id", "search-session")], RAW)
        .await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    let metadata = r#"{"session_id":"search-session","turn_id":"synthetic-turn"}"#;
    assert_eq!(
        h.turn(
            "/v1/alpha/search",
            &[("x-codex-turn-metadata", metadata)],
            RAW
        )
        .await,
        first
    );
    assert_eq!(
        h.turn("/v1/responses", &[("session_id", "search-session")], RAW)
            .await,
        first
    );
    h.counts(&[(&first, 1), (&other, 0)]).await;
    assert_eq!(h.fake.state.requests()[1].path_and_query, "/alpha/search");
    assert!(
        h.fake
            .state
            .requests()
            .iter()
            .all(|request| request.body.as_ref() == RAW.as_bytes())
    );
}

#[tokio::test]
async fn claude_tail_metadata_binds_large_body_without_rewriting_it() {
    let h = Harness::new(Provider::Claude).await;
    let body = json!({"model": "fixture", "messages": [{"role": "user", "content": "x".repeat(70 * 1024)}],
        "metadata": {"user_id": json!({"session_id": "tail-session"}).to_string()}, "max_tokens": 1}).to_string();
    let first = h.turn("/v1/messages", &[], &body).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    assert_eq!(
        h.turn(
            "/v1/messages",
            &[("x-claude-code-session-id", "tail-session")],
            "{}"
        )
        .await,
        first
    );
    h.counts(&[(&first, 1), (&other, 0)]).await;
    assert_eq!(h.fake.state.requests()[0].body.as_ref(), body.as_bytes());
}

#[tokio::test]
async fn unbound_http_stays_on_last_account_until_pause() {
    let h = Harness::new(Provider::Codex).await;
    let first = h.turn("/v1/responses", &[], RAW).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    assert_eq!(h.turn("/v1/responses", &[], RAW).await, first);
    h.counts(&[(&first, 0), (&other, 0)]).await;
    h.pause(&first).await;
    assert_eq!(h.turn("/v1/responses", &[], RAW).await, other);
    assert_eq!(h.turn("/v1/responses", &[], RAW).await, other);
}

#[tokio::test]
async fn quota_reset_hold_waits_two_seconds_and_keeps_http_binding() {
    let h = Harness::new(Provider::Codex).await;
    let headers = [("session-id", "reset-hold"), ("x-stainless-timeout", "5")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    let cooled = h
        .store
        .update_metadata(&first, |account| {
            let now = Utc::now();
            let reset = now + ChronoDuration::seconds(2);
            account.quota_cooling = Some(QuotaCooling {
                window: "5h".into(),
                reset_at: reset,
                started_at: now,
            });
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: reset,
                scope: "account".into(),
            }
        })
        .unwrap();
    let reset = cooled
        .quota_cooling
        .expect("synthetic reset metadata")
        .reset_at;
    // Durable setup consumes part of the reset interval. Measure only the
    // remaining hold, without letting an already-expired fixture pass.
    let start = Instant::now();
    let remaining = (reset - Utc::now())
        .to_std()
        .expect("synthetic reset expired during metadata setup");
    assert!(
        !remaining.is_zero(),
        "synthetic reset must still be pending"
    );
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    let elapsed = start.elapsed();
    assert!(elapsed >= remaining, "{elapsed:?}, remaining {remaining:?}");
    assert!(elapsed < Duration::from_secs(5));
    assert_eq!(h.fake.state.requests().len(), 2);
}

#[tokio::test]
async fn quota_reset_hold_ignores_client_timeout_and_moves_immediately_after_bounded_hold() {
    let h = Harness::with_hold(Provider::Codex, 3).await;
    let first = h
        .turn("/v1/responses", &[("session-id", "hold-timeout")], RAW)
        .await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.store
        .update_metadata(&first, |account| {
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: Utc::now() + ChronoDuration::seconds(30),
                scope: "account".into(),
            };
            account.quota_cooling = Some(QuotaCooling {
                window: "7d".into(),
                reset_at: Utc::now() + ChronoDuration::seconds(2),
                started_at: Utc::now(),
            });
        })
        .unwrap();
    let start = Instant::now();
    assert_eq!(
        h.turn(
            "/v1/responses",
            &[
                ("session-id", "hold-timeout"),
                ("x-stainless-timeout", "0.1")
            ],
            RAW
        )
        .await,
        other
    );
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(1500), "{elapsed:?}");
    // Two-second reset plus local HTTP overhead; no second hold or 30s cooling wait.
    assert!(elapsed < Duration::from_millis(3500), "{elapsed:?}");
    assert!(matches!(
        h.store.load(&first).unwrap().health,
        Health::Cooling { .. }
    ));
    assert_eq!(h.fake.state.requests().len(), 2);
    h.counts(&[(&first, 0), (&other, 1)]).await;
}

#[tokio::test]
async fn rn1_successful_reset_hold_then_payment_failover_is_forced() {
    let h = Harness::with_hold(Provider::Codex, 3).await;
    let headers = [("session-id", "hold-then-payment")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    h.store
        .update_metadata(&first, |a| {
            let now = Utc::now();
            let reset = now + ChronoDuration::seconds(2);
            a.quota_cooling = Some(QuotaCooling {
                window: "5h".into(),
                reset_at: reset,
                started_at: now,
            });
            a.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: reset,
                scope: "account".into(),
            };
        })
        .unwrap();
    h.fake.state.push(ScriptedResponse::json(
        StatusCode::PAYMENT_REQUIRED,
        r#"{"error":{"type":"payment_required"}}"#,
    ));
    let next = h.turn("/v1/responses", &headers, RAW).await;
    assert_ne!(next, first);
    h.obs.flush().unwrap();
    let records: Vec<Value> = fs::read_dir(h.home.join("ledger"))
        .unwrap()
        .flat_map(|entry| {
            fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    let moved = records
        .iter()
        .find(|row| row["event"] == "binding_move" && row["from"] == first)
        .unwrap();
    assert_eq!(moved["reason"], "forced");
}

#[tokio::test]
async fn forced_move_keeps_body_verbatim_and_request_ledger_session_hashed() {
    let h = Harness::new(Provider::Codex).await;
    let headers = [("session-id", "ledger-session")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    h.pause(&first).await;
    let usage_body = r#"{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":80,"opaque":"conversation-marker"}},"output":"conversation-marker"}"#;
    h.fake
        .state
        .push(ScriptedResponse::json(StatusCode::OK, usage_body));
    let (status, second, body) = h.send("/v1/responses", &headers, RAW).await;
    assert_eq!(status, 200);
    assert_eq!(body, usage_body.as_bytes());
    assert_ne!(first, second);
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, second);
    assert!(
        h.fake
            .state
            .requests()
            .iter()
            .all(|request| request.body.as_ref() == RAW.as_bytes())
    );
    let hash: String = Sha256::digest(b"codex:ledger-session")[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let rows = h.ledger();
    let requests: Vec<_> = rows
        .iter()
        .filter(|row| row["transport"] == "http")
        .collect();
    assert_eq!(requests.len(), 3);
    assert_ne!(
        requests[0]["after_move"], true,
        "initial placement is not a move"
    );
    assert_eq!(
        requests[1]["after_move"], true,
        "the first turn on the moved binding is marked"
    );
    assert_ne!(
        requests[2]["after_move"], true,
        "the marker is consumed by one turn"
    );
    for row in &requests {
        assert_eq!(row["session"], hash);
        assert_eq!(row["bytes_in"], RAW.len() as u64);
    }
    let cached: Vec<_> = requests
        .iter()
        .filter(|row| row.get("cache_usage").is_some_and(|usage| !usage.is_null()))
        .collect();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0]["account"], second);
    assert_eq!(
        cached[0]["cache_usage"],
        json!({
            "input_tokens": 100, "cached_tokens": 80, "cache_creation_input_tokens": null,
        })
    );
    let moves: Vec<_> = rows
        .iter()
        .filter(|row| row["event"] == "binding_move")
        .collect();
    assert_eq!(
        moves.len(),
        2,
        "one placement and one forced move; sticky turn emits none"
    );
    assert_eq!(moves[0]["session"], hash);
    assert_eq!(moves[0]["from"], Value::Null);
    assert_eq!(moves[0]["to"], first);
    assert_eq!(moves[0]["reason"], "new");
    assert_eq!(moves[1]["session"], hash);
    assert_eq!(moves[1]["from"], first);
    assert_eq!(moves[1]["to"], second);
    assert_eq!(moves[1]["reason"], "forced");
    for row in moves {
        assert_eq!(row["bytes_in"], RAW.len() as u64);
    }
}

#[tokio::test]
async fn claude_forced_move_records_only_numeric_cache_usage_and_preserves_response() {
    let h = Harness::new(Provider::Claude).await;
    let headers = [("x-claude-code-session-id", "ledger-session")];
    let first = h.turn("/v1/messages", &headers, RAW).await;
    h.pause(&first).await;
    let usage_body = r#"{"usage":{"input_tokens":100,"cache_read_input_tokens":80,"cache_creation_input_tokens":20,"opaque":"conversation-marker"},"content":[{"type":"text","text":"conversation-marker"}]}"#;
    h.fake
        .state
        .push(ScriptedResponse::json(StatusCode::OK, usage_body));
    let (status, second, body) = h.send("/v1/messages", &headers, RAW).await;
    assert_eq!(status, 200);
    assert_ne!(first, second);
    assert_eq!(body, usage_body.as_bytes());
    let rows = h.ledger();
    let placements: Vec<_> = rows
        .iter()
        .filter(|row| row["event"] == "binding_move" && row["reason"] == "new")
        .collect();
    assert_eq!(
        placements.len(),
        1,
        "Claude emits the same new-binding event as Codex"
    );
    assert_eq!(placements[0]["from"], Value::Null);
    assert_eq!(placements[0]["to"], first);
    assert_eq!(placements[0]["bytes_in"], RAW.len() as u64);
    let hash: String = Sha256::digest(b"claude:ledger-session")[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(placements[0]["session"], hash);
    let cached: Vec<_> = rows
        .iter()
        .filter(|row| row.get("cache_usage").is_some_and(|usage| !usage.is_null()))
        .collect();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0]["account"], second);
    assert_eq!(
        cached[0]["cache_usage"],
        json!({
            "input_tokens": 100, "cached_tokens": 80, "cache_creation_input_tokens": 20,
        })
    );
    assert_eq!(h.fake.state.requests().len(), 2);
    assert!(
        h.fake
            .state
            .requests()
            .iter()
            .all(|request| request.body.as_ref() == RAW.as_bytes())
    );
}

// Design 6.1 B1, B2, B4 (HTTP) and B6: Codex rows carry a conversation digest
// from the thread and subagent headers; the raw header never leaves the request.
#[tokio::test]
async fn b1_b2_b4_b6_codex_rows_carry_conversation_digest_without_raw_thread_id() {
    const THREAD_A: &str = "raw-thread-alpha-7f3e";
    const THREAD_B: &str = "raw-thread-beta-91c2";
    let h = Harness::new(Provider::Codex).await;
    let session = ("session-id", "ledger-session");
    for headers in [
        vec![session, ("thread-id", THREAD_A)],
        vec![session, ("thread-id", THREAD_B)],
        vec![
            session,
            ("thread-id", THREAD_A),
            ("x-openai-subagent", "review"),
        ],
    ] {
        h.turn("/v1/responses", &headers, RAW).await;
    }
    h.turn("/v1/responses", &[session], RAW).await;
    h.turn("/v1/alpha/search", &[session], RAW).await;
    let group = "codex:ledger-session";
    let expected = |thread: &str, subagent: Option<&str>| {
        // Design 4.3 encoding, written out independently of the implementation.
        let mut input = b"qb-conv-v1\0".to_vec();
        for value in [group, thread] {
            input.extend(format!("{}:{value}", value.len()).as_bytes());
        }
        match subagent {
            Some(value) => input.extend(format!("{}:{value}", value.len()).as_bytes()),
            None => input.push(b'-'),
        }
        Sha256::digest(&input)[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let session_hash: String = Sha256::digest(group.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let rows: Vec<_> = h
        .ledger()
        .into_iter()
        .filter(|row| row["transport"] == "http")
        .collect();
    assert_eq!(rows.len(), 5);
    for row in &rows {
        assert_eq!(row["session"], session_hash, "one group for every row");
    }
    let convs: Vec<_> = rows
        .iter()
        .map(|row| (row["conv"].clone(), row["conv_source"].clone()))
        .collect();
    assert_eq!(
        convs,
        vec![
            (json!(expected(THREAD_A, None)), json!("thread")),
            (json!(expected(THREAD_B, None)), json!("thread")),
            (json!(expected(THREAD_A, Some("review"))), json!("thread")),
            (Value::Null, json!("none")),
            (Value::Null, json!("none")),
        ]
    );
    // B4: the upstream receives the client's headers and body unchanged.
    let requests = h.fake.state.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].headers["thread-id"], THREAD_A);
    assert_eq!(requests[2].headers["x-openai-subagent"], "review");
    assert!(requests.iter().all(|r| r.body.as_ref() == RAW.as_bytes()));
    // The raw thread values appear in no ledger, log, state file or admin reply.
    let mut texts = Vec::new();
    let mut stack = vec![h.home.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = fs::read(&path) {
                // Byte-range lock files held by the running core cannot be read.
                texts.push(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    for path in ["/admin/v1/state", "/admin/v1/routing"] {
        texts.push(h.admin(reqwest::Method::GET, path, None).await.to_string());
    }
    for text in texts {
        assert!(!text.contains(THREAD_A) && !text.contains(THREAD_B));
    }
}

#[tokio::test]
async fn b6_claude_rows_have_no_conversation_fields() {
    let h = Harness::new(Provider::Claude).await;
    h.turn(
        "/v1/messages",
        &[
            ("x-claude-code-session-id", "ledger-session"),
            ("thread-id", "raw-thread-claude"),
        ],
        RAW,
    )
    .await;
    let rows: Vec<_> = h
        .ledger()
        .into_iter()
        .filter(|row| row["transport"] == "http")
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].get("conv").is_none() && rows[0].get("conv_source").is_none());
    let session: String = Sha256::digest(b"claude:ledger-session")[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(rows[0]["session"], session);
}

// Design 6.1 A1 and A3: the 5m/1h cache write split reaches the ledger from
// both JSON and SSE responses, and the request body with a 1h cache marker and
// the client's beta list reach the upstream unchanged.
#[tokio::test]
async fn a1_a3_claude_cache_write_split_is_recorded_and_request_stays_verbatim() {
    const BODY: &str = r#"{"model":"m","messages":[{"role":"user","content":[{"type":"text","text":"conversation-marker","cache_control":{"type":"ephemeral","ttl":"1h"}}]}]}"#;
    let h = Harness::new(Provider::Claude).await;
    let headers = [
        ("x-claude-code-session-id", "ledger-session"),
        (
            "anthropic-beta",
            "extended-cache-ttl-2025-04-11,existing-beta",
        ),
    ];
    h.fake.state.push(ScriptedResponse::json(
        StatusCode::OK,
        r#"{"usage":{"input_tokens":3,"cache_read_input_tokens":0,"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20}}}"#,
    ));
    let (status, _, _) = h.send("/v1/messages", &headers, BODY).await;
    assert_eq!(status, 200);
    let sse = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"usage":{"input_tokens":4,"cache_read_input_tokens":30,"cache_creation_input_tokens":7,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":7}}}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );
    h.fake.state.push(ScriptedResponse::sse(vec![(
        Duration::ZERO,
        sse.as_bytes().to_vec().into(),
    )]));
    let (status, _, streamed) = h.send("/v1/messages", &headers, BODY).await;
    assert_eq!(status, 200);
    assert_eq!(streamed, sse.as_bytes());
    let usages: Vec<_> = h
        .ledger()
        .into_iter()
        .filter(|row| row["transport"] == "http")
        .map(|row| row["cache_usage"].clone())
        .collect();
    assert_eq!(
        usages,
        vec![
            json!({"input_tokens":3,"cached_tokens":0,"cache_creation_input_tokens":30,
                "cache_creation_5m_input_tokens":10,"cache_creation_1h_input_tokens":20}),
            json!({"input_tokens":4,"cached_tokens":30,"cache_creation_input_tokens":7,
                "cache_creation_5m_input_tokens":0,"cache_creation_1h_input_tokens":7,
                "output_tokens":2}),
        ]
    );
    let requests = h.fake.state.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.body.as_ref(), BODY.as_bytes());
        assert_eq!(
            request.headers["anthropic-beta"],
            "extended-cache-ttl-2025-04-11,existing-beta,oauth-2025-04-20"
        );
    }
}

#[tokio::test]
async fn explicit_bindings_flush_and_restart_preserve_drained_http_session() {
    let h = Harness::new(Provider::Codex).await;
    let headers = [("session-id", "persisted-session")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    let other = h.ids().into_iter().find(|id| id != &first).unwrap();
    h.drain(&first).await;
    h.counts(&[(&first, 1), (&other, 0)]).await;
    let h = h.restart().await;
    let disk: Value =
        serde_json::from_slice(&fs::read(h.home.join("state/bindings.json")).unwrap()).unwrap();
    assert_eq!(disk["schema"], 1);
    let bindings = disk["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0]["key"], "codex:persisted-session");
    assert_eq!(bindings[0]["account"], first);
    chrono::DateTime::parse_from_rfc3339(bindings[0]["last_used"].as_str().unwrap()).unwrap();
    // Check startup loading before any request can create a replacement binding.
    h.counts(&[(&first, 1), (&other, 0)]).await;
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", "after-restart")], RAW)
            .await,
        other
    );
    h.counts(&[(&first, 1), (&other, 1)]).await;
}

// Simulate an hour-idle restart with synthetic persisted metadata. No wall-clock
// hour, live account, or mutable production binding is needed for the cold point.
fn cold_fixture(home: &Path, expired: bool) {
    let path = home.join("state/bindings.json");
    let mut bindings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for binding in bindings["bindings"].as_array_mut().unwrap() {
        binding["last_used"] = json!((Utc::now() - ChronoDuration::hours(2)).to_rfc3339());
    }
    fs::write(path, serde_json::to_vec(&bindings).unwrap()).unwrap();
    let path = home.join("state/quota.json");
    let mut quota: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for account in quota["accounts"].as_object_mut().unwrap().values_mut() {
        for window in account["windows"].as_array_mut().unwrap() {
            window["observed_at"] = json!(
                (Utc::now()
                    - if expired {
                        ChronoDuration::minutes(2)
                    } else {
                        ChronoDuration::hours(2)
                    })
                .to_rfc3339()
            );
            window["used_pct"] = json!(if expired { 95.0 } else { 10.0 });
            window["reset_at"] = json!(
                (Utc::now()
                    + if expired {
                        ChronoDuration::minutes(-1)
                    } else {
                        ChronoDuration::hours(24)
                    })
                .to_rfc3339()
            );
        }
    }
    fs::write(path, serde_json::to_vec(&quota).unwrap()).unwrap();
}

#[tokio::test]
async fn cold_restored_binding_with_old_observations_never_moves_or_ping_pongs() {
    let h = Harness::new(Provider::Codex).await;
    let mut ids = h.ids();
    ids.sort();
    // Bind to the higher id so the old all-stale fallback cannot accidentally
    // select the already-bound account and hide the regression.
    h.state
        .accounts
        .observe_headers(&ids[0], Provider::Codex, &usage(Provider::Codex, 95))
        .await;
    let headers = [("session-id", "cold-old-observation")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    assert_eq!(first, ids[1]);
    let h = h
        .restart_with_fixture(|home| cold_fixture(home, false))
        .await;
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    let h = h
        .restart_with_fixture(|home| cold_fixture(home, false))
        .await;
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    h.counts(&[(&first, 1), (&ids[0], 0)]).await;
    assert!(
        !h.ledger()
            .iter()
            .any(|row| row["event"] == "binding_move" && !row["from"].is_null())
    );
}

#[tokio::test]
async fn cold_binding_with_expired_windows_treats_old_usage_as_zero_and_stays() {
    let h = Harness::new(Provider::Codex).await;
    let mut ids = h.ids();
    ids.sort();
    h.state
        .accounts
        .observe_headers(&ids[0], Provider::Codex, &usage(Provider::Codex, 95))
        .await;
    let headers = [("session-id", "cold-expired-window")];
    let first = h.turn("/v1/responses", &headers, RAW).await;
    assert_eq!(first, ids[1]);
    let h = h
        .restart_with_fixture(|home| cold_fixture(home, true))
        .await;
    assert_eq!(h.turn("/v1/responses", &headers, RAW).await, first);
    assert_eq!(h.store.load(&first).unwrap().health, Health::Ready);
    h.counts(&[(&first, 1), (&ids[0], 0)]).await;
    assert!(
        !h.ledger()
            .iter()
            .any(|row| row["event"] == "binding_move" && !row["from"].is_null())
    );
}

#[tokio::test]
async fn outage_release_hold_requires_confirmation_and_preserves_credentials() {
    let h = Harness::new(Provider::Codex).await;
    let id = h.ids()[0].clone();
    h.store
        .update_metadata(&id, |account| {
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: Utc::now() + ChronoDuration::days(5),
                scope: "account".into(),
            };
            account.quota_credit_releasable = false;
        })
        .unwrap();
    let before = h.store.load(&id).unwrap();
    let account_path = h.home.join("accounts").join(format!("{id}.json"));
    let stored_before: Value = serde_json::from_slice(&fs::read(&account_path).unwrap()).unwrap();
    let before_tokens = h.store.tokens(&h.store.load(&id).unwrap()).unwrap();
    let url = format!(
        "http://{}/admin/v1/accounts/{id}/release-hold",
        h.servers.admin_addr
    );
    let denied = h
        .client
        .post(&url)
        .bearer_auth("synthetic-admin")
        .json(&json!({"confirm":"wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 400);
    assert_eq!(h.store.load(&id).unwrap().health, before.health);
    let unauth = h
        .client
        .post(&url)
        .json(&json!({"confirm":id}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    let result = h
        .admin(
            reqwest::Method::POST,
            &format!("/admin/v1/accounts/{id}/release-hold"),
            Some(json!({"confirm":id})),
        )
        .await;
    assert_eq!(result["released"], true);
    let after = h.store.load(&id).unwrap();
    assert_eq!(after.health, Health::Ready);
    let stored_after: Value = serde_json::from_slice(&fs::read(&account_path).unwrap()).unwrap();
    assert_eq!(
        stored_after["secret_dpapi_b64"],
        stored_before["secret_dpapi_b64"]
    );
    assert!(stored_after["secret_dpapi_b64"].is_string());
    assert_eq!(after.token_meta, before.token_meta);
    assert!(after.generation > before.generation);
    assert_eq!(after.source, before.source);
    assert_eq!(after.user_state, before.user_state);
    assert_eq!(
        h.store
            .tokens(&h.store.load(&id).unwrap())
            .unwrap()
            .access_token,
        before_tokens.access_token
    );
    assert_eq!(
        h.store
            .tokens(&h.store.load(&id).unwrap())
            .unwrap()
            .refresh_token,
        before_tokens.refresh_token
    );
    assert!(h.state.accounts.release_quota_hold(&id).await.is_err());
    h.store
        .update_metadata(&id, |a| {
            a.health = Health::NeedsRelogin {
                reason: "synthetic".into(),
                since: Utc::now(),
            }
        })
        .unwrap();
    assert!(h.state.accounts.release_quota_hold(&id).await.is_err());
    assert!(matches!(
        h.store.load(&id).unwrap().health,
        Health::NeedsRelogin { .. }
    ));
}

#[tokio::test]
async fn outage_release_does_not_authorize_paid_serving_without_credit_metadata() {
    let h = Harness::with_hold(Provider::Codex, 0).await;
    let ids = h.ids();
    h.store
        .update_metadata(&ids[1], |a| {
            a.user_state = qb_core::accounts::UserState::Disabled;
        })
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-codex-active-limit", "credits".parse().unwrap());
    h.state
        .accounts
        .observe_headers(&ids[0], Provider::Codex, &headers)
        .await;
    assert!(matches!(
        h.store.load(&ids[0]).unwrap().health,
        Health::Cooling { .. }
    ));
    assert!(h.state.accounts.release_quota_hold(&ids[0]).await.is_err());
    let before = h.fake.state.requests().len();
    let (status, _, _) = h
        .send(
            "/v1/responses",
            &[("session_id", "synthetic-paid-denial")],
            RAW,
        )
        .await;
    assert_eq!(status, 429);
    assert_eq!(h.fake.state.requests().len(), before);
    assert!(!h.store.load(&ids[0]).unwrap().allow_credits);
}

#[tokio::test]
async fn outage_real_quota_rejection_can_be_operator_probed() {
    let h = Harness::with_hold(Provider::Codex, 0).await;
    let ids = h.ids();
    let id = &ids[0];
    h.store
        .update_metadata(&ids[1], |a| {
            a.user_state = qb_core::accounts::UserState::Disabled
        })
        .unwrap();
    h.fake.state.push(ScriptedResponse::json(StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":3600,"message":"synthetic quota"}}"#));
    let (status, _, _) = h
        .send(
            "/v1/responses",
            &[("session_id", "synthetic-release-probe")],
            RAW,
        )
        .await;
    assert_eq!(status, 429);
    let held = h.store.load(id).unwrap();
    assert!(matches!(
        held.health,
        Health::Cooling {
            reason: HealthReason::Quota,
            ..
        }
    ));
    assert!(!held.quota_credit_releasable);
    // Cached numeric evidence must not immediately undo an explicit probe.
    h.state
        .accounts
        .observe_headers(id, Provider::Codex, &usage(Provider::Codex, 100))
        .await;
    h.admin(
        reqwest::Method::POST,
        &format!("/admin/v1/accounts/{id}/release-hold"),
        Some(json!({"confirm":id})),
    )
    .await;
    h.fake
        .state
        .push(ScriptedResponse::json(StatusCode::OK, r#"{"probe":"ok"}"#));
    let (status, account, body) = h
        .send(
            "/v1/responses",
            &[("session_id", "synthetic-release-probe")],
            RAW,
        )
        .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(account, *id);
    assert_eq!(body, br#"{"probe":"ok"}"#);
    assert_eq!(h.store.load(id).unwrap().health, Health::Ready);
}
