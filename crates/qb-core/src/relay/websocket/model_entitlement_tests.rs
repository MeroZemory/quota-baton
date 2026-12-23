//! R30 through the real authenticated upgrade/pump and the existing WS fake.
//! No real credentials, usage polls, native owner or reset-credit calls.
use super::*;
use crate::{
    accounts::{Account, AccountStore, Identity, Tokens},
    bindings::{Candidate, Decision, LaunchRequest},
    catalog::{RefreshFailure, RefreshMode},
    config::Config,
    http::{RunningServers, spawn_with_routes},
    launch_tokens::{LaunchMetadata, LaunchToken},
    local_secrets::LocalSecrets,
    observability::Observability,
};
use futures_util::{SinkExt, StreamExt};
use qb_testkit::websocket::{Message, WebSocketUpstream};
use serde_json::json;
use std::{collections::BTreeMap, future::Future};
use tokio_tungstenite::{MaybeTlsStream, connect_async, tungstenite::client::IntoClientRequest};

const THREAD: &str = "a1111111-2222-4333-8444-555555555555";
const ROOT: &str = "codex:a1111111-2222-4333-8444-555555555555";
const ANCHOR: &str = "launch:synthetic-r30-ws";
const OLD: &str = "r30-old";
const MODEL: &str = "r30-only-b";
// Preserve whitespace and extensions through the client's own retry.
const CREATE: &str =
    " {\"type\":\"response.create\",\"model\":\"r30-only-b\",\"input\":[],\"extension\":17} ";
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[track_caller]
fn require<T, E>(value: Result<T, E>) -> T {
    match value {
        Ok(value) => value,
        Err(_) => panic!("synthetic R30 WS operation failed"),
    }
}

async fn bounded<F: Future>(future: F) -> F::Output {
    bounded_stage("bounded operation", future).await
}

async fn bounded_stage<F: Future>(stage: &str, future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap_or_else(|_| panic!("synthetic R30 WS stage timed out: {stage}"))
}

struct Fixture {
    relay: Arc<RelayState>,
    upstream: WebSocketUpstream,
    servers: RunningServers,
    accounts: [Account; 2],
    token: Option<LaunchToken>,
    _home: tempfile::TempDir,
}

impl Fixture {
    async fn new(managed: bool, source_supports_model: bool, strict: bool) -> Self {
        Self::new_with_fresh_exec(managed, source_supports_model, strict, false).await
    }

    async fn new_with_fresh_exec(
        managed: bool,
        source_supports_model: bool,
        strict: bool,
        fresh_exec: bool,
    ) -> Self {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.sandbox/tests/r30-ws-entitlements");
        require(std::fs::create_dir_all(&base));
        let home = require(qb_testkit::fixture::home_in(base));
        let upstream = require(bounded(WebSocketUpstream::start()).await);
        upstream.state.set_echo(false);
        upstream.state.keep_old_connections();
        let store = Arc::new(require(AccountStore::acquire(home.path())));
        let mut accounts = Vec::new();
        for suffix in ["a", "b"] {
            let identity = Identity::Codex {
                account_id: format!("synthetic-r30-ws-{suffix}"),
                user_id: None,
                email: format!("r30-ws-{suffix}@example.invalid"),
            };
            let account: Account = require(serde_json::from_value(json!({
                "schema":1,"id":identity.id(),"provider":"codex","label":suffix,
                "email":format!("r30-ws-{suffix}@example.invalid"),"identity":identity,
                "source":{"kind":"oauth"},"user_state":"active","health":{"kind":"ready"},
                "generation":0,
                "token_meta":{"expires_at":"2099-01-01T00:00:00Z","refresh_uncertain":false}
            })));
            accounts.push(require(store.save(
                &account,
                &Tokens {
                    access_token: format!("synthetic-r30-ws-access-{suffix}"),
                    refresh_token: format!("synthetic-r30-ws-refresh-{suffix}"),
                    id_token: None,
                },
                None,
            )));
        }
        let accounts: [Account; 2] = accounts.try_into().ok().unwrap();
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        // Strict is a scoped session policy; global Strict is invalid.
        config.routing.mode = crate::routing::Mode::Recover;
        config.websocket.idle_close_secs = 60;
        config.upstream.codex_base = upstream.url.clone();
        config.upstream.anthropic_base = upstream.url.clone();
        config.upstream.codex_usage_base = upstream.url.clone();
        config.upstream.claude_usage_base = upstream.url.clone();
        #[cfg(debug_assertions)]
        {
            config.upstream.codex_token_endpoint = Some(format!("{}/token", upstream.url));
            config.upstream.claude_token_endpoint = Some(format!("{}/token", upstream.url));
        }
        let relay = Arc::new(
            RelayState::new(
                store,
                &config,
                Arc::new(require(Observability::new(home.path(), None))),
                Arc::new(DebugPins::default()),
            )
            .unwrap_or_else(|_| panic!("synthetic R30 WS relay initialization failed")),
        );
        let source_models = if source_supports_model {
            vec![OLD, MODEL]
        } else {
            vec![OLD]
        };
        for (account, models) in [
            (&accounts[0], source_models),
            (&accounts[1], vec![OLD, MODEL]),
        ] {
            require(
                relay
                    .catalogs
                    .begin_refresh(&account.id, RefreshMode::Force),
            )
            .unwrap()
            .finish_with_client_version(
                Ok(json!({"models":models.iter().map(|id| json!({"slug":id})).collect::<Vec<_>>()})),
                Some(relay.codex_catalog_version.effective().to_string()),
            )
            .unwrap();
        }
        let candidate = Candidate {
            account: accounts[0].clone(),
            quota: None,
            inflight: 0,
        };
        let token = if fresh_exec {
            let entitled = Candidate {
                account: accounts[1].clone(),
                quota: None,
                inflight: 0,
            };
            for key in ["codex:r32-other-one", "codex:r32-other-two"] {
                match relay.bindings.choose(
                    Provider::Codex,
                    Some(key),
                    None,
                    Some(MODEL),
                    std::slice::from_ref(&entitled),
                    None,
                    0,
                ) {
                    Decision::Selected { lease, .. } => lease.dispatched(),
                    _ => panic!("could not seed entitled account's existing work"),
                }
            }
            assert!(relay.bindings.current(Some(ROOT)).is_none());
            None
        } else if managed {
            let models = BTreeSet::from([OLD.to_owned()]);
            require(relay.bindings.place_launch(
                LaunchRequest {
                    anchor_key: ANCHOR,
                    resume_key: None,
                    model: Some(OLD),
                    model_is_explicit: true,
                    account_pref: Some(&accounts[0].id),
                    allow_move_for_model: false,
                },
                std::slice::from_ref(&candidate),
                &BTreeMap::from([(accounts[0].id.clone(), models.clone())]),
                chrono::Utc::now(),
            ));
            require(
                relay
                    .bindings
                    .resolve_launch(Some(ANCHOR), Some(ROOT), chrono::Utc::now()),
            );
            Some(require(relay.launch_tokens.issue(LaunchMetadata {
                binding_anchor_key: ANCHOR.into(),
                advertised_models: models,
            })))
        } else {
            match relay.bindings.choose(
                Provider::Codex,
                Some(ROOT),
                None,
                Some(OLD),
                &[candidate],
                None,
                0,
            ) {
                Decision::Selected { lease, .. } => {
                    lease.dispatched();
                }
                _ => panic!("synthetic initial placement refused"),
            }
            None
        };
        if strict {
            // Adoption retains the managed launch's original policy identity.
            let policy_key = if managed { ANCHOR } else { ROOT };
            require(relay.bindings.policies.set_session(
                &crate::routing::session_id(policy_key),
                Some(crate::routing::Settings {
                    mode: crate::routing::Mode::Strict,
                    reset_wait_secs: config.routing.reset_hold_secs,
                    on_5h_limit: crate::routing::On5hLimit::Wait,
                }),
                None,
                Some(&accounts[0].id),
            ));
            let plan = relay.bindings.routing_plan(Some(ROOT));
            assert_eq!(plan.settings.mode, crate::routing::Mode::Strict);
            assert_eq!(plan.anchor.as_deref(), Some(accounts[0].id.as_str()));
        }
        if !fresh_exec {
            let lease = relay.bindings.begin_request(Some(ROOT), &accounts[0].id);
            lease.dispatched();
            drop(lease);
        }
        let servers = require(
            spawn_with_routes(
                &config,
                LocalSecrets {
                    client_key: "synthetic-r30-ws-client".into(),
                    admin_token: "synthetic-r30-ws-admin".into(),
                },
                super::super::router(relay.clone()),
                axum::Router::new(),
            )
            .await,
        );
        Self {
            relay,
            upstream,
            servers,
            accounts,
            token,
            _home: home,
        }
    }

    async fn connect(&self) -> Socket {
        self.connect_with_agent(None).await
    }

    async fn connect_with_agent(&self, agent: Option<&'static str>) -> Socket {
        let path = self.token.as_ref().map_or_else(
            || "/v1/responses".to_owned(),
            |token| format!("/l/{}/v1/responses", token.expose_secret()),
        );
        let mut request =
            require(format!("ws://{}{path}", self.servers.data_addr).into_client_request());
        request.headers_mut().insert(
            "authorization",
            "Bearer synthetic-r30-ws-client".parse().unwrap(),
        );
        request
            .headers_mut()
            .insert("session-id", THREAD.parse().unwrap());
        if let Some(agent) = agent {
            request
                .headers_mut()
                .insert("user-agent", HeaderValue::from_static(agent));
        }
        let (socket, response) = match bounded_stage("client upgrade", connect_async(request)).await
        {
            Ok(upgraded) => upgraded,
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                panic!(
                    "synthetic R30 WS client upgrade refused: status={}",
                    response.status()
                );
            }
            Err(_) => panic!("synthetic R30 WS client upgrade transport failed"),
        };
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        socket
    }

    fn current_upstream_identity(&self) -> String {
        self.upstream
            .state
            .requests()
            .iter()
            .rev()
            .find(|request| request.path_and_query == "/responses")
            .expect("actual provider upgrade")
            .headers["chatgpt-account-id"]
            .to_str()
            .unwrap()
            .to_owned()
    }

    async fn finish(self) {
        self.servers.shutdown();
        bounded(self.servers.wait_for_listener_close()).await;
        self.servers.data_task.abort();
        self.servers.admin_task.abort();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.servers.shutdown();
        self.servers.data_task.abort();
        self.servers.admin_task.abort();
    }
}

async fn next(socket: &mut Socket) -> Message {
    loop {
        match require(
            bounded_stage("client frame read", socket.next())
                .await
                .expect("synthetic client frame"),
        ) {
            Message::Ping(bytes) => {
                require(socket.send(Message::Pong(bytes)).await);
            }
            Message::Pong(_) => {}
            message => return message,
        }
    }
}

#[tokio::test]
async fn r32_model_less_exec_reconnect_completes_on_entitled_account() {
    let f = Fixture::new_with_fresh_exec(false, false, false, true).await;
    let agent = Some("codex_exec/0.170.0");
    let mut original = f.connect_with_agent(agent).await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-a");
    require(bounded(original.send(Message::text(CREATE))).await);
    assert!(matches!(next(&mut original).await,
        Message::Close(Some(frame)) if frame.code == 1012.into()));
    drop(original);

    let mut reconnected = f.connect_with_agent(agent).await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-b");
    const DONE: &str = r#"{"type":"response.completed","response":{"id":"r32","status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#;
    f.upstream.state.push_reply([Message::text(DONE)]);
    require(bounded(reconnected.send(Message::text(CREATE))).await);
    assert_eq!(next(&mut reconnected).await, Message::text(DONE));
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)).as_deref(),
        Some(f.accounts[1].id.as_str())
    );
    let frames: Vec<_> = f
        .upstream
        .state
        .messages()
        .into_iter()
        .filter(|message| matches!(message, Message::Text(_) | Message::Binary(_)))
        .collect();
    assert_eq!(frames, [Message::text(CREATE)]);
    let _ = reconnected.close(None).await;
    f.finish().await;
}

async fn unsent_model_reconnect(managed: bool, binary: bool) {
    let f = Fixture::new(managed, false, false).await;
    let mut original = f.connect().await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-a");
    let create = if binary {
        Message::Binary(CREATE.as_bytes().to_vec().into())
    } else {
        Message::text(CREATE)
    };
    require(bounded(original.send(create.clone())).await);
    assert!(
        matches!(next(&mut original).await, Message::Close(Some(frame)) if frame.code == 1012.into())
    );
    // The close is the causal barrier: no create was ever sent to old A.
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|message| !matches!(message, Message::Text(_) | Message::Binary(_)))
    );
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[0].id.clone()),
        "preview must not publish through a live socket pin"
    );
    let _ = original.close(None).await;
    drop(original);
    bounded(async {
        while f.relay.inflight_requests.load(Ordering::Acquire) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut retried = f.connect().await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-b");
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[1].id.clone())
    );
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|message| !matches!(message, Message::Text(_) | Message::Binary(_))),
        "server must not replay the held frame on reconnect"
    );
    const DONE: &str = r#"{"type":"response.completed","response":{"id":"r30-retry","status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#;
    f.upstream.state.push_reply([Message::text(DONE)]);
    require(bounded(retried.send(create.clone())).await);
    assert_eq!(next(&mut retried).await, Message::text(DONE));
    let frames: Vec<_> = f
        .upstream
        .state
        .messages()
        .into_iter()
        .filter(|message| matches!(message, Message::Text(_) | Message::Binary(_)))
        .collect();
    assert_eq!(
        frames,
        vec![create],
        "only the client's byte-preserved retry may reach B"
    );
    let _ = retried.close(None).await;
    f.finish().await;
}

#[tokio::test]
async fn managed_unsent_model_change_reconnects_before_any_create_reaches_old_account() {
    unsent_model_reconnect(true, false).await;
}

#[tokio::test]
async fn ordinary_binary_known_model_change_reconnects_and_client_retry_reaches_entitled_account() {
    unsent_model_reconnect(false, true).await;
}

#[tokio::test]
async fn strict_managed_model_change_never_forwards_or_reconnects_around_consent() {
    let f = Fixture::new(true, false, true).await;
    let mut socket = f.connect().await;
    require(bounded(socket.send(Message::text(CREATE))).await);
    let reply = next(&mut socket).await;
    assert!(matches!(reply, Message::Text(ref text) if text.contains("model_not_supported")));
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[0].id.clone())
    );
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|message| !matches!(message, Message::Text(_) | Message::Binary(_)))
    );
    let _ = socket.close(None).await;
    f.finish().await;
}

#[tokio::test]
async fn model_change_does_not_reconnect_or_interrupt_an_older_committed_turn() {
    let f = Fixture::new(true, false, false).await;
    let mut socket = f.connect().await;
    const CREATED: &str = r#"{"type":"response.created","response":{"id":"r30-older"}}"#;
    f.upstream.state.push_reply([Message::text(CREATED)]);
    let old_create =
        Message::text(json!({"type":"response.create","model":OLD,"input":[]}).to_string());
    require(bounded(socket.send(old_create.clone())).await);
    assert_eq!(next(&mut socket).await, Message::text(CREATED));
    require(bounded(socket.send(Message::text(CREATE))).await);
    assert!(
        matches!(next(&mut socket).await, Message::Text(ref text) if text.contains("model_not_supported"))
    );
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[0].id.clone())
    );
    const DONE: &str =
        r#"{"type":"response.completed","response":{"id":"r30-older","status":"completed"}}"#;
    require(f.upstream.state.send(Message::text(DONE)));
    assert_eq!(next(&mut socket).await, Message::text(DONE));
    let creates: Vec<_> = f
        .upstream
        .state
        .messages()
        .into_iter()
        .filter(|message| matches!(message, Message::Text(_) | Message::Binary(_)))
        .collect();
    assert_eq!(creates, vec![old_create]);
    let _ = socket.close(None).await;
    f.finish().await;
}

#[tokio::test]
async fn actual_ws_model_denial_survives_failed_refresh_and_clears_only_on_success() {
    let f = Fixture::new(true, true, false).await;
    let mut socket = f.connect().await;
    f.upstream.state.push_reply([Message::text(r#"{"type":"error","status":400,"error":{"code":"model_not_available","message":"model is not available for this account"}}"#)]);
    require(bounded(socket.send(Message::text(CREATE))).await);
    assert!(
        matches!(next(&mut socket).await, Message::Close(Some(frame)) if frame.code == 1012.into())
    );
    let source = &f.accounts[0].id;
    assert!(require(f.relay.catalogs.is_model_denied(source, MODEL)));
    require(f.relay.catalogs.begin_refresh(source, RefreshMode::Force))
        .unwrap()
        .finish(Err(RefreshFailure::Transport))
        .unwrap();
    assert!(require(f.relay.catalogs.is_model_denied(source, MODEL)));
    assert!(
        require(
            f.relay
                .catalogs
                .entitled_accounts(std::slice::from_ref(source), MODEL, false)
        )
        .is_empty()
    );
    require(f.relay.catalogs.begin_refresh(source, RefreshMode::Force))
        .unwrap()
        .finish(Ok(json!({"models":[{"slug":OLD},{"slug":MODEL}]})))
        .unwrap();
    assert!(!require(f.relay.catalogs.is_model_denied(source, MODEL)));
    assert!(
        require(
            f.relay
                .catalogs
                .entitled_accounts(std::slice::from_ref(source), MODEL, false)
        )
        .contains(source)
    );
    let _ = socket.close(None).await;
    f.finish().await;
}

#[tokio::test]
async fn r32a_selector_reports_the_actual_catalog_and_strict_anchor_gates() {
    let f = Fixture::new(false, false, true).await;
    let mut headers = HeaderMap::new();
    headers.insert("session-id", HeaderValue::from_static(THREAD));
    let session = session::classify(Provider::Codex, "/v1/responses", &headers, &[]);
    assert_eq!(session.key.as_deref(), Some(ROOT));
    let mut completion = Completion::new(
        f.relay.observability.clone(),
        &Method::GET,
        "/v1/responses",
        Provider::Codex,
        &headers,
    );
    completion.record.transport = "ws".into();
    let selected = require(
        f.relay
            .select_launch_request_admitted(
                Provider::Codex,
                &session,
                &mut completion,
                Some(MODEL),
                &BTreeSet::new(),
                None,
                None,
            )
            .await,
    );
    assert!(selected.is_none());
    assert_eq!(
        completion.selection_rejections.get(&f.accounts[0].id),
        Some(&"catalog_entitlement")
    );
    assert_eq!(
        completion.selection_rejections.get(&f.accounts[1].id),
        Some(&"strict_anchor")
    );
    let response = f
        .relay
        .unavailable(&mut completion, Provider::Codex, true, Some(MODEL))
        .await;
    let body = require(axum::body::to_bytes(response.into_body(), 16 * 1024).await);
    let value: serde_json::Value = require(serde_json::from_slice(&body));
    let message = value["error"]["message"].as_str().unwrap();
    for expected in [
        MODEL,
        &f.accounts[0].id,
        &f.accounts[1].id,
        "gate=catalog_entitlement",
        "gate=strict_anchor",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert!(!message.contains("accounts login"));
    assert!(f.upstream.state.requests().is_empty());
    f.finish().await;
}

/// D44 T2 (promoted wsdiag `managed_reserve_70_ws_reconnect_moves_to_96_percent_used`):
/// the incident as it happened moves silently to the eligible account.
#[tokio::test]
async fn d44_ws_reserve_with_eligible_alternative_moves_silently() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(true, true, false).await;
    let mut original = f.connect().await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-a");
    let now = chrono::Utc::now();
    for (a, used, floor) in [(&f.accounts[0], 30, 70), (&f.accounts[1], 96, 0)] {
        f.relay
            .store
            .update_metadata(&a.id, |acct| acct.reserve_7d = floor)
            .unwrap();
        f.relay.observability.observe_poll(&a.id,json!({
      "observed_at":now,"source":"poll","windows":[
      {"name":"primary","used_pct":10,"observed_at":now,"reset_at":now+chrono::Duration::hours(3)},
      {"name":"secondary","used_pct":used,"observed_at":now,"reset_at":now+chrono::Duration::days(6)}
      ]}),true).unwrap();
    }
    let create = Message::text(CREATE.replace(MODEL, OLD));
    require(bounded(original.send(create.clone())).await);
    assert!(
        matches!(next(&mut original).await,Message::Close(Some(frame)) if frame.code==1000.into())
    );
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|m| !matches!(m, Message::Text(_) | Message::Binary(_)))
    );
    let _ = original.close(None).await;
    drop(original);
    bounded(async {
        while f.relay.inflight_requests.load(Ordering::Acquire) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut new = f.connect().await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-b");
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[1].id.clone())
    );
    const DONE: &str = r#"{"type":"response.completed","response":{"id":"r30-retry","status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#;
    f.upstream.state.push_reply([Message::text(DONE)]);
    require(bounded(new.send(create.clone())).await);
    assert_eq!(next(&mut new).await, Message::text(DONE));
    let frames: Vec<_> = f
        .upstream
        .state
        .messages()
        .into_iter()
        .filter(|m| matches!(m, Message::Text(_) | Message::Binary(_)))
        .collect();
    assert_eq!(frames, vec![create]);
    let _ = new.close(None).await;
    assert!(f.ledger().contains("\"reserve_blocked\""));
    assert_eq!(refusals(&log).len(), 0, "{}", log.text());
    f.finish().await;
}

// ---- D44: in-session reserve refusal (isolated mocks only) ----

#[derive(Clone, Default)]
struct TestLog(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for TestLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl TestLog {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// Current-thread test runtime: the server tasks log on this thread.
fn capture_warnings() -> (TestLog, tracing::subscriber::DefaultGuard) {
    let log = TestLog::default();
    let sink = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || sink.clone())
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

fn refusals(log: &TestLog) -> Vec<String> {
    log.text()
        .lines()
        .filter(|line| line.contains("Quota Baton refused request"))
        .map(str::to_owned)
        .collect()
}

#[track_caller]
fn field(line: &str, key: &str, value: &str) {
    assert!(
        line.contains(&format!("{key}={value}")) || line.contains(&format!("{key}=\"{value}\"")),
        "{key}={value} missing: {line}"
    );
}

impl Fixture {
    /// Weekly reserve `floor` on account `i`, read `age` ago at `used` percent.
    fn weekly(
        &self,
        i: usize,
        used: u32,
        floor: u8,
        reset: chrono::DateTime<chrono::Utc>,
        age: chrono::Duration,
    ) {
        let id = &self.accounts[i].id;
        self.relay
            .store
            .update_metadata(id, |a| a.reserve_7d = floor)
            .unwrap();
        let now = chrono::Utc::now();
        let at = now - age;
        self.relay
            .observability
            .observe_poll(id, json!({
                "observed_at":at,"source":"poll","windows":[
                {"name":"primary","used_pct":10,"observed_at":at,"reset_at":now+chrono::Duration::hours(3)},
                {"name":"secondary","used_pct":used,"observed_at":at,"reset_at":reset}
            ]}), true)
            .unwrap();
    }

    fn relogin(&self, i: usize) {
        self.relay
            .store
            .update_metadata(&self.accounts[i].id, |a| {
                a.health = crate::accounts::Health::NeedsRelogin {
                    reason: "token_revoked".into(),
                    since: chrono::Utc::now(),
                };
            })
            .unwrap();
    }

    fn private_labels(&self) {
        for (i, a) in self.accounts.iter().enumerate() {
            self.relay
                .store
                .update_metadata(&a.id, |a| a.label = format!("private-label-{i}"))
                .unwrap();
        }
    }

    fn ledger(&self) -> String {
        self.relay.observability.flush().unwrap();
        std::fs::read_dir(self._home.path().join("ledger"))
            .map(|dir| {
                dir.map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A refused upgrade: status, headers and JSON body.
    async fn refused(&self) -> (StatusCode, HeaderMap, serde_json::Value) {
        let path = self.token.as_ref().map_or_else(
            || "/v1/responses".to_owned(),
            |token| format!("/l/{}/v1/responses", token.expose_secret()),
        );
        let mut request =
            require(format!("ws://{}{path}", self.servers.data_addr).into_client_request());
        request.headers_mut().insert(
            "authorization",
            "Bearer synthetic-r30-ws-client".parse().unwrap(),
        );
        request
            .headers_mut()
            .insert("session-id", THREAD.parse().unwrap());
        match bounded_stage("refused upgrade", connect_async(request)).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                let body = response
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok())
                    .unwrap_or(serde_json::Value::Null);
                (response.status(), response.headers().clone(), body)
            }
            Ok(_) => panic!("upgrade unexpectedly accepted"),
            Err(_) => panic!("refused upgrade transport failed"),
        }
    }

    fn http_completion(&self) -> (session::Session, Completion) {
        let mut headers = HeaderMap::new();
        headers.insert("session-id", HeaderValue::from_static(THREAD));
        let session = session::classify(Provider::Codex, "/v1/responses", &headers, &[]);
        assert_eq!(session.key.as_deref(), Some(ROOT));
        let completion = Completion::new(
            self.relay.observability.clone(),
            &Method::POST,
            "/v1/responses",
            Provider::Codex,
            &headers,
        );
        (session, completion)
    }

    /// The HTTP request boundary: select, and on refusal the single exit.
    async fn http_refusal(&self) -> Response {
        let (session, mut completion) = self.http_completion();
        let selected = require(
            self.relay
                .select_request(
                    Provider::Codex,
                    &session,
                    &mut completion,
                    Some(OLD),
                    &BTreeSet::new(),
                )
                .await,
        );
        assert!(selected.is_none(), "unexpectedly served");
        self.relay
            .unavailable(&mut completion, Provider::Codex, false, Some(OLD))
            .await
    }
}

async fn json_body(response: Response) -> serde_json::Value {
    let body = require(axum::body::to_bytes(response.into_body(), 64 * 1024).await);
    require(serde_json::from_slice(&body))
}

async fn wait_idle(f: &Fixture) {
    bounded(async {
        while f.relay.inflight_requests.load(Ordering::Acquire) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// D44 T1: today's case with nothing else usable. The open socket closes
/// with 1000 and forwards nothing; the reconnect gets row 14 with the
/// in-client explanation, and one refusal warning is logged.
#[tokio::test]
async fn d44_ws_reserve_without_alternative_explains_reserve_in_codex() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(true, true, false).await;
    let mut original = f.connect().await;
    let reset = chrono::Utc::now() + chrono::Duration::days(6);
    f.weekly(0, 30, 70, reset, chrono::Duration::zero());
    f.relogin(1);
    let create = Message::text(CREATE.replace(MODEL, OLD));
    require(bounded(original.send(create)).await);
    assert!(
        matches!(next(&mut original).await, Message::Close(Some(frame)) if frame.code == 1000.into())
    );
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|m| !matches!(m, Message::Text(_) | Message::Binary(_)))
    );
    let _ = original.close(None).await;
    drop(original);
    wait_idle(&f).await;
    let (status, headers, body) = f.refused().await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["type"], "usage_limit_reached", "{body}");
    assert_eq!(body["error"]["resets_at"], reset.timestamp(), "{body}");
    let line = crate::account_runtime::codex_render(&headers);
    for expected in [
        f.accounts[0].id.as_str(),
        "70% of its weekly quota left",
        "70% you reserved",
        "no other Codex account",
        "Keep unused amount under Accounts in the quota-baton app",
    ] {
        assert!(line.contains(expected), "{expected}: {line}");
    }
    let retry: i64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(retry > 0);
    let lines = refusals(&log);
    assert_eq!(lines.len(), 1, "{}", log.text());
    field(&lines[0], "provider", "codex");
    field(&lines[0], "transport", "ws_upgrade");
    field(&lines[0], "answer", "reserve");
    field(&lines[0], "cause", "crossed");
    field(&lines[0], "window", "7d");
    field(&lines[0], "reserve", "70");
    field(&lines[0], "remaining", "70");
    field(&lines[0], "promo", "true");
    assert!(
        f.upstream
            .state
            .messages()
            .iter()
            .all(|m| !matches!(m, Message::Text(_)))
    );
    f.finish().await;
}

/// D44 T3: the same refusal at the HTTP request boundary.
#[tokio::test]
async fn d44_http_reserve_without_alternative_carries_promo() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(false, true, false).await;
    let reset = chrono::Utc::now() + chrono::Duration::days(6);
    f.weekly(0, 30, 70, reset, chrono::Duration::zero());
    f.relogin(1);
    let response = f.http_refusal().await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let line = crate::account_runtime::codex_render(response.headers());
    assert!(
        line.contains(&f.accounts[0].id) && line.contains("70% you reserved"),
        "{line}"
    );
    assert!(response.headers().get("retry-after").is_some());
    let body = json_body(response).await;
    assert_eq!(body["error"]["type"], "usage_limit_reached");
    assert_eq!(body["error"]["resets_at"], reset.timestamp());
    let lines = refusals(&log);
    assert_eq!(lines.len(), 1, "{}", log.text());
    field(&lines[0], "transport", "http");
    field(&lines[0], "answer", "reserve");
    f.finish().await;
}

/// D44 T4: a refused move off a reserve-blocked source names move
/// protection; the retry is the earlier of the reset and the guard's end.
/// The guard state is set on the request as the selector records it.
#[tokio::test]
async fn d44_move_guard_refusal_names_move_protection() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(false, true, false).await;
    let now = chrono::Utc::now();
    f.weekly(
        0,
        30,
        70,
        now + chrono::Duration::days(6),
        chrono::Duration::zero(),
    );
    let guard_end = now + chrono::Duration::minutes(10);
    let (_, mut completion) = f.http_completion();
    completion.record.outcome = "move_guard_hold".into();
    completion.move_guard_source = Some((f.accounts[0].id.clone(), guard_end));
    let response = f
        .relay
        .unavailable(&mut completion, Provider::Codex, false, Some(OLD))
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let line = crate::account_runtime::codex_render(response.headers());
    assert!(
        line.contains("move protection") && line.contains(&f.accounts[0].id),
        "{line}"
    );
    let body = json_body(response).await;
    let resets = body["error"]["resets_at"].as_i64().unwrap();
    assert!((resets - guard_end.timestamp()).abs() <= 2, "{body}");
    let lines = refusals(&log);
    assert_eq!(lines.len(), 1, "{}", log.text());
    field(&lines[0], "answer", "move_guard");
    f.finish().await;
}

/// D44 T5: a strict anchor blocked by its reserve never moves and says so.
#[tokio::test]
async fn d44_strict_reserve_refusal_names_strict_routing() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(false, true, true).await;
    f.weekly(
        0,
        30,
        70,
        chrono::Utc::now() + chrono::Duration::days(6),
        chrono::Duration::zero(),
    );
    let response = f.http_refusal().await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let line = crate::account_runtime::codex_render(response.headers());
    assert!(
        line.contains("locked to account") && line.contains("strict routing"),
        "{line}"
    );
    assert!(line.contains(&f.accounts[0].id), "{line}");
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[0].id.clone())
    );
    let lines = refusals(&log);
    assert_eq!(lines.len(), 1, "{}", log.text());
    field(&lines[0], "answer", "strict");
    f.finish().await;
}

/// D44 T6: only an out-of-date reading blocks and the usage poll fails
/// (the fake upstream serves no usage): a short retry that says why.
#[tokio::test]
async fn d44_stale_reserve_refusal_says_reading_out_of_date() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(false, true, false).await;
    f.weekly(
        0,
        20,
        70,
        chrono::Utc::now() + chrono::Duration::days(6),
        chrono::Duration::hours(2),
    );
    f.relogin(1);
    let response = f.http_refusal().await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let line = crate::account_runtime::codex_render(response.headers());
    assert!(line.contains("usage reading is out of date"), "{line}");
    let body = json_body(response).await;
    let seconds = body["error"]["resets_in_seconds"].as_i64().unwrap();
    assert!((5..=60).contains(&seconds), "{body}");
    let lines = refusals(&log);
    assert_eq!(lines.len(), 1, "{}", log.text());
    field(&lines[0], "cause", "stale");
    f.finish().await;
}

/// D44 T9: one warning per Codex refusal, with per-account reasons and no
/// session id, resume id or account label.
#[tokio::test]
async fn d44_every_codex_refusal_logs_reasons_without_identities() {
    let now = chrono::Utc::now();
    for case in ["reserve", "move_guard", "no_usable"] {
        let (log, _guard) = capture_warnings();
        let f = Fixture::new(false, true, false).await;
        f.private_labels();
        let response = match case {
            "reserve" => {
                f.weekly(
                    0,
                    30,
                    70,
                    now + chrono::Duration::days(6),
                    chrono::Duration::zero(),
                );
                f.relogin(1);
                f.http_refusal().await
            }
            "move_guard" => {
                f.weekly(
                    0,
                    30,
                    70,
                    now + chrono::Duration::days(6),
                    chrono::Duration::zero(),
                );
                let (_, mut completion) = f.http_completion();
                completion.record.outcome = "move_guard_hold".into();
                completion.move_guard_source = Some((
                    f.accounts[0].id.clone(),
                    now + chrono::Duration::minutes(10),
                ));
                f.relay
                    .unavailable(&mut completion, Provider::Codex, false, Some(OLD))
                    .await
            }
            _ => {
                f.relogin(0);
                f.relogin(1);
                f.http_refusal().await
            }
        };
        let status = response.status();
        assert_eq!(
            status,
            if case == "no_usable" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::TOO_MANY_REQUESTS
            },
            "{case}"
        );
        // A caller's Claude log hook is a no-op for Codex: still one line.
        let mut response = response;
        crate::account_runtime::ClaudeRefusal::log(&mut response);
        let lines = refusals(&log);
        assert_eq!(lines.len(), 1, "{case}: {}", log.text());
        let line = &lines[0];
        field(line, "provider", "codex");
        field(line, "transport", "http");
        field(line, "status", &status.as_u16().to_string());
        field(line, "answer", case);
        if case == "no_usable" {
            field(line, "account", "-");
            field(line, "retry_at", "-");
            field(line, "promo", "false");
        } else {
            field(line, "account", &f.accounts[0].id);
            field(line, "promo", "true");
            assert!(line.contains("retry_at=20"), "{line}");
        }
        for account in &f.accounts {
            assert!(
                line.contains(&format!("{} ", account.id))
                    || line.contains(&format!("{}:", account.id)),
                "{line}"
            );
        }
        assert!(line.contains("[gate="), "{line}");
        assert!(!line.contains(THREAD), "{line}");
        assert!(!line.contains("private-label"), "{line}");
        f.finish().await;
    }
}

/// D44 T10 (F2): a crossed reserve whose reset is 30 s away cannot be held
/// within the 10 s upgrade budget, so the upgrade moves instead of refusing.
#[tokio::test]
async fn d44_ws_reserve_reset_in_30s_moves_instead_of_refusing() {
    let (log, _guard) = capture_warnings();
    let f = Fixture::new(true, true, false).await;
    let now = chrono::Utc::now();
    f.weekly(
        0,
        30,
        70,
        now + chrono::Duration::seconds(30),
        chrono::Duration::zero(),
    );
    f.weekly(
        1,
        96,
        0,
        now + chrono::Duration::days(6),
        chrono::Duration::zero(),
    );
    let mut socket = f.connect().await;
    assert_eq!(f.current_upstream_identity(), "synthetic-r30-ws-b");
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[1].id.clone())
    );
    assert!(f.ledger().contains("\"reserve_blocked\""));
    assert_eq!(refusals(&log).len(), 0, "{}", log.text());
    let _ = socket.close(None).await;
    f.finish().await;
}

/// D44 T10b (control): over HTTP the same crossing still holds for the
/// reset; the reset takes effect during the hold and the owner serves.
#[tokio::test]
async fn d44_http_reserve_reset_in_30s_still_holds() {
    let f = Fixture::new(false, true, false).await;
    let now = chrono::Utc::now();
    f.weekly(
        0,
        30,
        70,
        now + chrono::Duration::seconds(3),
        chrono::Duration::zero(),
    );
    f.weekly(
        1,
        96,
        0,
        now + chrono::Duration::days(6),
        chrono::Duration::zero(),
    );
    let relay = f.relay.clone();
    let owner = f.accounts[0].id.clone();
    let reset = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // Scripted usage after the reset: a new window at 0% used.
        let now = chrono::Utc::now();
        relay
            .observability
            .observe_poll(&owner, json!({
                "observed_at":now,"source":"poll","windows":[
                {"name":"primary","used_pct":0,"observed_at":now,"reset_at":now+chrono::Duration::hours(5)},
                {"name":"secondary","used_pct":0,"observed_at":now,"reset_at":now+chrono::Duration::days(7)}
            ]}), true)
            .unwrap();
    });
    let (session, mut completion) = f.http_completion();
    let selected = tokio::time::timeout(
        Duration::from_secs(20),
        f.relay.select_request(
            Provider::Codex,
            &session,
            &mut completion,
            Some(OLD),
            &BTreeSet::new(),
        ),
    )
    .await
    .expect("hold ends within its bound");
    require(reset.await);
    let selected = require(selected).expect("the owner serves after its reset");
    assert_eq!(selected.id, f.accounts[0].id);
    assert_eq!(
        f.relay.bindings.current(Some(ROOT)),
        Some(f.accounts[0].id.clone())
    );
    assert!(!f.ledger().contains("\"reserve_blocked\""));
    f.finish().await;
}
