use super::*;
use axum::{Router, extract::Request, http::StatusCode, response::Response, routing::get};
use std::{
    future::Future,
    path::Path,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Mutex,
};
use tokio_tungstenite::tungstenite::{
    Message as UpstreamMessage, protocol::CloseFrame as UpstreamClose,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_async_with_config, connect_async_with_config,
    tungstenite::protocol::{Role, WebSocketConfig},
};

type Peer = WebSocketStream<TcpStream>;
type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Pair {
    client: Client,
    peer: Peer,
    budget: Arc<InflightBudget>,
    memory_guard: Arc<crate::guard::MemoryGuard>,
    obs: Arc<Observability>,
    home: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
    relay: Option<Arc<crate::relay::RelayState>>,
    drain: Option<tokio::sync::oneshot::Sender<()>>,
}

#[tokio::test]
async fn m7b_guard_pauses_ws_reads_and_resumes() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let create = Message::Text(r#"{"type":"response.create","model":"fixture","input":[]}"#.into());
    tokio::time::sleep(Duration::from_millis(50)).await;
    pair.memory_guard.force_sample(u64::MAX);
    tokio::time::sleep(Duration::from_millis(50)).await;
    pair.client.send(create.clone()).await.unwrap();
    assert!(pair.memory_guard.is_guarded());
    let held = tokio::time::timeout(Duration::from_millis(100), pair.peer.next()).await;
    assert!(held.is_err(), "guarded WS read was admitted");
    pair.memory_guard.force_sample(0);
    assert_eq!(next(&mut pair.peer).await, create);
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(192 * PARSE_LIMIT))
        .max_frame_size(Some(192 * PARSE_LIMIT))
        .write_buffer_size(0)
}

async fn pair(idle_close: Duration, close_after_response: bool, limit: usize) -> Pair {
    pair_with_read_timeout(
        idle_close,
        close_after_response,
        limit,
        UPSTREAM_READ_TIMEOUT,
    )
    .await
}

async fn pair_with_read_timeout(
    idle_close: Duration,
    close_after_response: bool,
    limit: usize,
    read_timeout: Duration,
) -> Pair {
    pair_with_tracking(idle_close, close_after_response, limit, read_timeout, false).await
}

async fn pair_with_tracking(
    idle_close: Duration,
    close_after_response: bool,
    limit: usize,
    read_timeout: Duration,
    tracking: bool,
) -> Pair {
    pair_with_rate_options(
        idle_close,
        close_after_response,
        limit,
        read_timeout,
        tracking,
        None,
    )
    .await
}

async fn pair_with_rate_options(
    idle_close: Duration,
    close_after_response: bool,
    limit: usize,
    read_timeout: Duration,
    tracking: bool,
    rate: Option<(u64, u32)>,
) -> Pair {
    pair_with_pump_timer_probe(
        idle_close,
        close_after_response,
        limit,
        read_timeout,
        tracking,
        rate,
        Default::default(),
    )
    .await
}

#[derive(Default)]
struct PumpOptions {
    timer: Option<Arc<PumpTimerProbe>>,
    short_wait_ua: Option<&'static str>,
    track_account: bool,
}

async fn pair_with_pump_timer_probe(
    idle_close: Duration,
    close_after_response: bool,
    limit: usize,
    read_timeout: Duration,
    tracking: bool,
    rate: Option<(u64, u32)>,
    options: PumpOptions,
) -> Pair {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".work/pump-tests");
    std::fs::create_dir_all(&root).unwrap();
    let home = qb_testkit::fixture::tempdir_in(root).unwrap();
    let obs = Arc::new(Observability::new(home.path(), None).unwrap());
    let budget = InflightBudget::new(limit);
    let memory_guard = Arc::new(crate::guard::MemoryGuard::new(100));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = listener.local_addr().unwrap();
    let mut account = "fake-account".to_owned();
    let track_account = options.track_account;
    let relay = if tracking {
        qb_testkit::fixture::configure_home(home.path()).unwrap();
        let store = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match crate::accounts::AccountStore::acquire(home.path()) {
                    Ok(store) => break Arc::new(store),
                    Err(crate::accounts::StoreError::LeaseBusy) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(error) => panic!("synthetic credential lease: {error}"),
                }
            }
        })
        .await
        .unwrap();
        let mut config = crate::config::Config::default();
        if let Some((hold, retries)) = rate {
            config.routing.rate_hold_secs = hold;
            config.routing.rate_hold_max_retries = retries;
        }
        config.upstream.codex_base = format!("http://{upstream_address}");
        config.upstream.anthropic_base = format!("http://{upstream_address}");
        let relay = Arc::new(
            crate::relay::RelayState::new(store, &config, obs.clone(), Arc::default()).unwrap(),
        );
        if track_account {
            account = save_pace_ws_account(&relay, 0);
        }
        relay
            .bindings
            .import(serde_json::json!({"schema":1,"bindings":[{
                "key":"codex:overlap", "account":account, "last_used":chrono::Utc::now()
            }]}))
            .unwrap();
        Some(relay)
    } else {
        None
    };
    let accept = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        accept_async_with_config(socket, Some(config()))
            .await
            .unwrap()
    });
    let response = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{upstream_address}/responses"))
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 101);
    let socket = response.upgrade().await.unwrap();
    let upstream = UpstreamSocket::from_raw_socket(socket, Role::Client, Some(config())).await;
    let peer = accept.await.unwrap();
    let upstream = Arc::new(Mutex::new(Some(upstream)));
    let handler_obs = obs.clone();
    let handler_budget = budget.clone();
    let handler_memory_guard = memory_guard.clone();
    let handler_relay = relay.clone();
    let handler_timer_probe = options.timer;
    let ua = options.short_wait_ua;
    let (drain, drained) = tokio::sync::oneshot::channel();
    let drained = Arc::new(Mutex::new(Some(drained)));
    let router = Router::new().route(
        "/",
        get(move |mut request: Request| {
            let upstream = upstream.clone();
            let obs = handler_obs.clone();
            let budget = handler_budget.clone();
            let drained = drained.clone();
            let relay = handler_relay.clone();
            let account = account.clone();
            let timer_probe = handler_timer_probe.clone();
            async move {
                let upstream = upstream.lock().await.take().unwrap();
                let drained = drained.lock().await.take().unwrap();
                let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                    request.headers()["sec-websocket-key"].as_bytes(),
                );
                let upgrade = hyper::upgrade::on(&mut request);
                tokio::spawn(async move {
                    let client = ClientSocket::from_raw_socket(
                        hyper_util::rt::TokioIo::new(upgrade.await.unwrap()),
                        Role::Server,
                        Some(config()),
                    )
                    .await;
                    let pump = run_with_read_timeout(
                        client,
                        upstream,
                        Context {
                            launch_pin: None,
                            runtime: relay
                                .as_ref()
                                .filter(|_| track_account)
                                .map(|r| r.accounts.clone()),
                            session: Session {
                                key: relay.as_ref().map(|_| "codex:overlap".into()),
                                ..Session::default()
                            },
                            relay,
                            drain_signal: Some(Box::pin(async move {
                                // Cancellation is not a takeover signal.
                                if drained.await.is_err() {
                                    std::future::pending::<()>().await;
                                }
                            })),
                            credentials: None,
                            budget,
                            memory_guard: handler_memory_guard.clone(),
                            observability: obs,
                            account,
                            headers: {
                                let mut headers = HeaderMap::new();
                                if let Some(ua) = ua {
                                    headers.insert("user-agent", ua.parse().unwrap());
                                    headers.insert("x-test-short-wait", "yes".parse().unwrap());
                                }
                                headers
                            },
                            upstream_url: String::new(),
                            idle_close,
                            close_after_response,
                            capture_ticket: None,
                            connection: "fake-connection".into(),
                        },
                        read_timeout,
                    );
                    if let Some(probe) = timer_probe {
                        PUMP_TIMER_PROBE.scope(probe, pump).await;
                    } else {
                        pump.await;
                    }
                });
                Response::builder()
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-accept", accept)
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let (client, _) = connect_async_with_config(format!("ws://{address}/"), Some(config()), true)
        .await
        .unwrap();
    Pair {
        client,
        peer,
        budget,
        memory_guard,
        obs,
        home,
        server,
        relay,
        drain: Some(drain),
    }
}

async fn next<S>(stream: &mut S) -> UpstreamMessage
where
    S: futures_util::Stream<Item = Result<UpstreamMessage, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

fn records(pair: &Pair) -> Vec<Value> {
    pair.obs.flush().unwrap();
    let mut values = Vec::new();
    for entry in std::fs::read_dir(pair.home.path().join("ledger")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            for line in std::fs::read_to_string(path).unwrap().lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    values.push(value);
                }
            }
        }
    }
    values
}

async fn requests(pair: &Pair, count: usize) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let values: Vec<_> = records(pair)
                .into_iter()
                .filter(|value| value.get("req").is_some())
                .collect();
            if values.len() >= count {
                return values;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[test]
fn bounded_detection_and_type_capture() {
    assert!(response_create(r#"{"input":[],"type":"response.create"}"#));
    assert!(!response_create(r#"{"type":"response.interrupt"}"#));
    let huge = format!(
        "{{ \"type\" : \"response.create\",\"input\":\"{}\"}}",
        "x".repeat(PARSE_LIMIT)
    );
    assert!(response_create(&huge));
    assert!(parsed(&huge).is_none());
    assert!(!response_create(&format!(
        "{{\"type\":\"response. create\",\"input\":\"{}\"}}",
        "x".repeat(PARSE_LIMIT)
    )));
    assert!(!response_create(&format!(
        "{{\"type\":\"response.createX\",\"input\":\"{}\"}}",
        "x".repeat(PARSE_LIMIT)
    )));
    let mut counts = BTreeMap::new();
    for index in 0..150 {
        count_type(
            &mut counts,
            &serde_json::json!({"type":format!("event.{index}")}),
        );
    }
    count_type(
        &mut counts,
        &serde_json::json!({"type":"secret with spaces"}),
    );
    count_type(&mut counts, &serde_json::json!({"type":"sk-fake-secret"}));
    count_type(&mut counts, &serde_json::json!({"type":"event.0"}));
    assert_eq!(counts.len(), TYPE_LIMIT);
    assert_eq!(counts["event.0"], 2);
}

#[tokio::test]
async fn duplex_pong_precedes_large_message_completion_and_keeps_reservation() {
    for role in [Role::Client, Role::Server] {
        duplex_pong_for_role(role).await;
    }
}

async fn duplex_pong_for_role(role: Role) {
    let (relay_io, peer_io) = tokio::io::duplex(1024);
    let peer_role = match role {
        Role::Client => Role::Server,
        Role::Server => Role::Client,
    };
    let relay = WebSocketStream::from_raw_socket(relay_io, role, Some(config())).await;
    let mut peer = WebSocketStream::from_raw_socket(peer_io, peer_role, Some(config())).await;
    let (sink, mut relay_read) = relay.split();
    let budget = InflightBudget::new(PARSE_LIMIT);
    let size = 40 * PARSE_LIMIT;
    let writer = write(
        sink,
        Message::Binary(vec![0x73; size].into()),
        budget.reserve_message(size),
        Delivered {
            bytes: size,
            request: None,
            terminal: None,
            completed: false,
        },
    );
    let reader = async {
        assert_eq!(
            next(&mut relay_read).await,
            Message::Ping(bytes::Bytes::from_static(b"duplex-ping"))
        );
        // 다음 읽기 poll은 자동 pong을 flush한다. 쓰기 잠금을 await 동안 붙잡지 않는다.
        let _ = relay_read.next().await;
    };
    let monitor = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(budget.used(), size);
        peer.send(Message::Ping(bytes::Bytes::from_static(b"duplex-ping")))
            .await
            .unwrap();
        assert_eq!(
            next(&mut peer).await,
            Message::Pong(bytes::Bytes::from_static(b"duplex-ping"))
        );
        assert_eq!(budget.used(), size);
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            _ = writer => panic!("pong보다 먼저 전체 메시지 쓰기가 끝남"),
            _ = reader => panic!("pong 검증 전에 읽기가 끝남"),
            _ = monitor => {},
        }
    })
    .await
    .unwrap();
    assert_eq!(budget.used(), 0);
}

#[tokio::test]
async fn overlapping_creates_keep_reservations_and_match_out_of_order_terminals() {
    let mut pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        4 * PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let relay = pair.relay.as_ref().unwrap().clone();
    let before = relay.bindings.export().unwrap()["bindings"][0]["last_used"].clone();
    let creates = [
        r#"{ "type":"response.create", "model":"first", "input":"first-private" }"#,
        r#"{ "type":"response.create", "model":"second", "input":"second-private" }"#,
    ];
    for (index, create) in creates.iter().enumerate() {
        pair.client
            .send(Message::Text((*create).into()))
            .await
            .unwrap();
        assert_eq!(next(&mut pair.peer).await, Message::Text((*create).into()));
        assert_eq!(
            relay.inflight_requests.load(Ordering::Relaxed),
            (index + 1) as u64
        );
        assert_eq!(relay.bindings.pending_count("fake-account"), index + 1);
        assert!(!records(&pair).iter().any(|row| row.get("req").is_some()));
        assert_eq!(
            relay.bindings.export().unwrap()["bindings"][0]["last_used"],
            before
        );
    }
    let mut created_bytes = Vec::new();
    for id in ["r-first", "r-second"] {
        let raw = format!(r#"{{ "type":"response.created", "response":{{"id":"{id}"}} }}"#);
        created_bytes.push(raw.len());
        pair.peer
            .send(Message::Text(raw.clone().into()))
            .await
            .unwrap();
        assert_eq!(next(&mut pair.client).await, Message::Text(raw.into()));
    }
    // The second turn finishes first; its ID lives at the event's top level.
    let second = r#"{ "type":"response.completed", "response_id":"r-second", "usage":{"input_tokens":200,"input_tokens_details":{"cached_tokens":22},"private":"never-ledger"} }"#;
    pair.peer.send(Message::Text(second.into())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(second.into()));
    let rows = requests(&pair, 1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["model"], "second");
    assert_eq!(rows[0]["bytes_in"], creates[1].len());
    assert_eq!(rows[0]["bytes_out"], created_bytes[1] + second.len());
    assert_eq!(rows[0]["cache_usage"]["cached_tokens"], 22);
    assert_eq!(relay.inflight_requests.load(Ordering::Relaxed), 1);
    assert_eq!(relay.bindings.pending_count("fake-account"), 1);
    // The first turn is still active, and its terminal uses response.id.
    let first = r#"{ "type":"response.completed", "response":{"id":"r-first","usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":11}}} }"#;
    pair.peer.send(Message::Text(first.into())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(first.into()));
    let rows = requests(&pair, 2).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["model"], "first");
    assert_eq!(rows[1]["bytes_in"], creates[0].len());
    assert_eq!(rows[1]["bytes_out"], created_bytes[0] + first.len());
    assert_eq!(rows[1]["cache_usage"]["cached_tokens"], 11);
    assert!(rows.iter().all(|row| row["outcome"] == "ok"));
    assert!(!rows.iter().any(|row| row.to_string().contains("private")));
    // Request logging happens just before the completion fields release guards.
    tokio::time::timeout(Duration::from_secs(3), async {
        while relay.inflight_requests.load(Ordering::Relaxed) != 0
            || relay.bindings.pending_count("fake-account") != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(relay.bindings.export().unwrap()["bindings"][0]["last_used"] != before);
}

#[tokio::test]
async fn pace_ws_interrupted_turn_releases_its_own_headroom_once_on_the_same_socket() {
    use serde_json::json;
    let mut pair = pair_with_pump_timer_probe(
        Duration::from_secs(60),
        false,
        4 * PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
        None,
        PumpOptions {
            track_account: true,
            ..Default::default()
        },
    )
    .await;
    let relay = pair.relay.as_ref().unwrap().clone();
    let account = relay.bindings.current(Some("codex:overlap")).unwrap();
    let active = async |count: usize| {
        // 원장 기록과 계정별 가드는 같은 완료 객체의 서로 다른 Drop에서 정리된다.
        tokio::time::timeout(Duration::from_secs(3), async {
            while relay.accounts.inflight_count(&account) != count
                || relay.inflight_requests.load(Ordering::Relaxed) != count as u64
                || relay.bindings.pending_count(&account) != count
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    };
    let created = |id: &str| json!({"type":"response.created","response":{"id":id}}).to_string();
    relay_turn(&mut pair, &[created("keep")]).await;
    active(1).await;
    for (i, kind) in [
        "response.cancelled",
        "response.incomplete",
        "response.canceled",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("interrupted-{i}");
        relay_turn(&mut pair, &[created(&id)]).await;
        active(2).await;
        for event in [
            json!({"type":kind}),
            json!({"type":kind,"response_id":"other"}),
            json!({"type":kind,"response_id":"keep","response":{"id":id}}),
        ] {
            let frame = Message::text(event.to_string());
            pair.peer.send(frame.clone()).await.unwrap();
            assert_eq!(next(&mut pair.client).await, frame);
            active(2).await;
        }
        let terminal = if i == 0 {
            json!({"type":kind,"response_id":id,"usage":{"output_tokens":33}})
        } else {
            json!({"type":kind,"response":{"id":id,"usage":{"output_tokens":33}}})
        };
        let frame = Message::text(terminal.to_string());
        pair.peer.send(frame.clone()).await.unwrap();
        assert_eq!(next(&mut pair.client).await, frame);
        let rows = requests(&pair, i + 1).await;
        assert_eq!(rows.len(), i + 1);
        assert_ne!(rows[i]["outcome"], "ok");
        assert_eq!(rows[i]["cache_usage"]["output_tokens"], 33);
        assert!(rows[i].get("tool_calls").is_none());
        active(1).await;
        // 이미 끝난 응답의 후속 done은 다른 진행 중인 요청의 여유를 풀 수 없다.
        let duplicate =
            Message::text(json!({"type":"response.done","response":{"id":id}}).to_string());
        pair.peer.send(duplicate.clone()).await.unwrap();
        assert_eq!(next(&mut pair.client).await, duplicate);
        active(1).await;
    }
    let done =
        Message::text(r#"{"type":"response.done","response":{"id":"keep","status":"completed"}}"#);
    pair.peer.send(done.clone()).await.unwrap();
    assert_eq!(next(&mut pair.client).await, done);
    let rows = requests(&pair, 4).await;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3]["outcome"], "ok");
    active(0).await;
}

#[tokio::test]
async fn no_id_error_finishes_pending_create_and_unknown_id_keeps_active_turn() {
    let mut pair = pair(Duration::from_secs(60), false, 4 * PARSE_LIMIT).await;
    for model in ["first", "second"] {
        let raw = format!(r#"{{"type":"response.create","model":"{model}"}}"#);
        pair.client
            .send(Message::Text(raw.clone().into()))
            .await
            .unwrap();
        assert_eq!(next(&mut pair.peer).await, Message::Text(raw.into()));
    }
    for raw in [
        r#"{"type":"response.created","response":{"id":"r-first"}}"#,
        r#"{"type":"response.completed","response_id":"unknown"}"#,
    ] {
        pair.peer.send(Message::Text(raw.into())).await.unwrap();
        assert_eq!(next(&mut pair.client).await, Message::Text(raw.into()));
    }
    assert!(!records(&pair).iter().any(|row| row.get("req").is_some()));
    let error = r#"{"type":"error","status":400,"error":{"code":"invalid_request_error"}}"#;
    pair.peer.send(Message::Text(error.into())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(error.into()));
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["model"], "second");
    assert_eq!(rows[0]["outcome"], "upstream_error");
    let done = r#"{"type":"response.done","usage":{"input_tokens_details":{"cached_tokens":17}}}"#;
    pair.peer.send(Message::Text(done.into())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(done.into()));
    let rows = requests(&pair, 2).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["model"], "first");
    assert_eq!(rows[1]["cache_usage"]["cached_tokens"], 17);
}

#[tokio::test]
async fn terminal_is_recorded_without_eof_and_failed_is_upstream_error() {
    let mut pair = pair(Duration::from_secs(60), false, 4 * PARSE_LIMIT).await;
    for (terminal, outcome) in [
        ("response.completed", "ok"),
        ("response.done", "ok"),
        ("response.failed", "upstream_error"),
    ] {
        let create = r#"{"type":"response.create","input":[]}"#;
        pair.client
            .send(UpstreamMessage::Text(create.into()))
            .await
            .unwrap();
        assert_eq!(
            next(&mut pair.peer).await,
            UpstreamMessage::Text(create.into())
        );
        let terminal_message = serde_json::json!({"type":terminal,"response":{"error":{"code":"server_error","message":"never-ledger-this"}}}).to_string();
        pair.peer
            .send(UpstreamMessage::Text(terminal_message.clone().into()))
            .await
            .unwrap();
        assert_eq!(
            next(&mut pair.client).await,
            UpstreamMessage::Text(terminal_message.into())
        );
        let count = if terminal == "response.completed" {
            1
        } else if terminal == "response.done" {
            2
        } else {
            3
        };
        let rows = requests(&pair, count).await;
        let row = &rows[count - 1];
        assert_eq!(row["outcome"], outcome);
        assert_eq!(row["transport"], "ws");
        assert_eq!(row["status"], 101);
        assert_eq!(row["upstream_status"], 101);
        assert_eq!(row["bytes_in"], create.len());
        if terminal == "response.failed" {
            assert_eq!(row["upstream_error_code"], "server_error");
        }
        assert!(!row.to_string().contains("never-ledger-this"));
    }
    assert_eq!(requests(&pair, 3).await.len(), 3);
}

async fn relay_turn(pair: &mut Pair, events: &[String]) {
    let create = Message::Text(r#"{"type":"response.create","input":[]}"#.into());
    pair.client.send(create.clone()).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, create);
    for event in events {
        let event = Message::Text(event.clone().into());
        pair.peer.send(event.clone()).await.unwrap();
        assert_eq!(next(&mut pair.client).await, event);
    }
}

fn turn_events(items: &[&str], last: Value) -> Vec<String> {
    let mut events = vec![serde_json::json!({"type":"response.created","response":{"id":"r"}})];
    events.extend(items.iter().map(|kind| {
        serde_json::json!({"type":"response.output_item.done",
            "item":{"type":kind,"name":"private-tool","arguments":"private-args"}})
    }));
    events.push(last);
    events.iter().map(Value::to_string).collect()
}

fn turn_end(kind: &str, status: &str) -> Value {
    serde_json::json!({"type":kind,"response":{"id":"r","status":status,
        "usage":{"input_tokens":10,"output_tokens":40}}})
}

#[tokio::test]
async fn ws_turns_record_final_output_and_tool_count() {
    let mut pair = pair(Duration::from_secs(60), false, 4 * PARSE_LIMIT).await;
    // One finished item above the parse limit: relayed whole, never counted.
    let oversized = serde_json::json!({"type":"response.output_item.done",
        "item":{"type":"function_call","arguments":"x".repeat(PARSE_LIMIT)}})
    .to_string();
    let completed = || turn_end("response.completed", "completed");
    let mut large = turn_events(&["function_call"], completed());
    large.insert(1, oversized);
    let cases = [
        (turn_events(&["reasoning", "message"], completed()), Some(0)),
        (
            turn_events(
                &["function_call", "custom_tool_call", "web_search_call"],
                turn_end("response.done", "completed"),
            ),
            Some(3),
        ),
        (large, None),
        (turn_events(&["future_item"], completed()), None),
        (
            turn_events(&["function_call"], turn_end("response.done", "incomplete")),
            None,
        ),
        (
            turn_events(&["function_call"], turn_end("response.failed", "failed")),
            None,
        ),
        // The next turn on the socket starts from its own zero.
        (turn_events(&[], completed()), Some(0)),
    ];
    for (index, (events, tools)) in cases.iter().enumerate() {
        relay_turn(&mut pair, events).await;
        let rows = requests(&pair, index + 1).await;
        let row = &rows[index];
        assert_eq!(
            row.get("tool_calls").and_then(Value::as_u64),
            *tools,
            "case {index}: {row}"
        );
        assert_eq!(row["cache_usage"]["output_tokens"], 40, "case {index}");
        assert!(!row.to_string().contains("private-"));
    }
}

#[tokio::test]
async fn ws_client_leaving_mid_turn_records_no_counts() {
    let mut pair = pair(Duration::from_secs(60), false, 4 * PARSE_LIMIT).await;
    let mut events = turn_events(
        &["function_call"],
        turn_end("response.completed", "completed"),
    );
    events.pop();
    relay_turn(&mut pair, &events).await;
    pair.client.close(None).await.unwrap();
    let rows = requests(&pair, 1).await;
    assert_ne!(rows[0]["outcome"], "ok");
    assert!(rows[0].get("tool_calls").is_none(), "{}", rows[0]);
    assert!(rows[0].get("cache_usage").is_none(), "{}", rows[0]);
}

#[tokio::test]
async fn ws_item_without_response_id_is_not_guessed_between_open_turns() {
    let mut pair = pair(Duration::from_secs(60), false, 4 * PARSE_LIMIT).await;
    relay_turn(&mut pair, &[]).await;
    relay_turn(&mut pair, &[]).await;
    let mut events = vec![
        r#"{"type":"response.created","response":{"id":"a"}}"#.to_owned(),
        r#"{"type":"response.created","response":{"id":"b"}}"#.to_owned(),
        r#"{"type":"response.output_item.done","item":{"type":"function_call"}}"#.to_owned(),
    ];
    for id in ["a", "b"] {
        events.push(format!(
            r#"{{"type":"response.completed","response":{{"id":"{id}","usage":{{"input_tokens":1,"output_tokens":2}}}}}}"#
        ));
    }
    for event in events {
        let event = Message::Text(event.into());
        pair.peer.send(event.clone()).await.unwrap();
        assert_eq!(next(&mut pair.client).await, event);
    }
    for row in requests(&pair, 2).await {
        assert_eq!(row["outcome"], "ok");
        assert_eq!(row["cache_usage"]["output_tokens"], 2);
        assert!(row.get("tool_calls").is_none(), "{row}");
    }
}

#[tokio::test]
async fn precommit_error_and_interrupt_are_verbatim() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    for text in [
        r#"{"type":"response.create"}"#,
        r#"{"type":"response.interrupt"}"#,
    ] {
        pair.client
            .send(UpstreamMessage::Text(text.into()))
            .await
            .unwrap();
        assert_eq!(
            next(&mut pair.peer).await,
            UpstreamMessage::Text(text.into())
        );
    }
    let error = r#"{"type":"error","status":400,"error":{"code":"invalid_request_error","message":"fake"}}"#;
    pair.peer
        .send(UpstreamMessage::Text(error.into()))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.client).await,
        UpstreamMessage::Text(error.into())
    );
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["outcome"], "upstream_error");
    assert_eq!(rows[0]["upstream_error_code"], "invalid_request_error");
    assert_eq!(rows[0]["status"], 400);
    assert_eq!(rows[0]["upstream_status"], 400);
}

#[tokio::test]
async fn error_status_accepts_only_integer_http_statuses() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let cases = [
        (serde_json::json!(100), 100),
        (serde_json::json!(599), 599),
        (serde_json::json!(99), 101),
        (serde_json::json!(600), 101),
        (serde_json::json!(-1), 101),
        (serde_json::json!(400.5), 101),
        (serde_json::json!("400"), 101),
    ];
    for (index, (status, expected)) in cases.into_iter().enumerate() {
        pair.client
            .send(Message::Text(r#"{"type":"response.create"}"#.into()))
            .await
            .unwrap();
        next(&mut pair.peer).await;
        let error =
            serde_json::json!({"type":"error","status":status,"error":{"type":"server_error"}})
                .to_string();
        pair.peer
            .send(Message::Text(error.clone().into()))
            .await
            .unwrap();
        assert_eq!(next(&mut pair.client).await, Message::Text(error.into()));
        let rows = requests(&pair, index + 1).await;
        assert_eq!(rows[index]["status"], expected);
        assert_eq!(rows[index]["upstream_status"], expected);
        assert_eq!(rows[index]["upstream_error_code"], "server_error");
    }
}

#[tokio::test]
async fn r12_9_failed_done_envelopes_record_only_bounded_safe_error_codes_verbatim() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let cases = [
        (
            "response.done",
            "usage_limit_reached".to_owned(),
            Some("usage_limit_reached"),
        ),
        (
            "response.completed",
            "server_error".to_owned(),
            Some("server_error"),
        ),
        ("response.failed", "x".repeat(101), None),
        ("error", "private message with spaces".to_owned(), None),
        ("error", "sk-synthetic-secret".to_owned(), None),
        ("error", "eyJsynthetic".to_owned(), None),
    ];
    for (index, (kind, code, expected)) in cases.into_iter().enumerate() {
        pair.client
            .send(Message::Text(r#"{"type":"response.create"}"#.into()))
            .await
            .unwrap();
        next(&mut pair.peer).await;
        let error = serde_json::json!({"code":code,"message":"never-ledger-payload"});
        let event = if kind == "error" {
            serde_json::json!({"type":kind,"error":error})
        } else {
            serde_json::json!({"type":kind,"response":{"status":"failed","error":error}})
        }
        .to_string();
        pair.peer
            .send(Message::Text(event.clone().into()))
            .await
            .unwrap();
        assert_eq!(next(&mut pair.client).await, Message::Text(event.into()));
        let rows = requests(&pair, index + 1).await;
        let row = &rows[index];
        assert_eq!(row["outcome"], "upstream_error");
        assert_eq!(
            row.get("upstream_error_code").and_then(Value::as_str),
            expected
        );
        assert!(!row.to_string().contains("never-ledger-payload"));
        assert!(!row.to_string().contains("private message"));
        assert!(!row.to_string().contains("synthetic-secret"));
    }
}

#[tokio::test]
async fn forty_mib_single_frames_are_verbatim_in_both_directions() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let bytes = bytes::Bytes::from(vec![0xa5; 40 * PARSE_LIMIT]);
    pair.client
        .send(UpstreamMessage::Binary(bytes.clone()))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        UpstreamMessage::Binary(bytes.clone())
    );
    pair.peer
        .send(UpstreamMessage::Binary(bytes.clone()))
        .await
        .unwrap();
    assert_eq!(next(&mut pair.client).await, UpstreamMessage::Binary(bytes));
    // UTF-8 코드 포인트가 continuation 경계를 가로질러도 원본 텍스트는 유지된다.
    let text = format!(
        "{}🙂{}",
        "a".repeat(65535),
        "b".repeat(40 * PARSE_LIMIT - 65539)
    );
    pair.client
        .send(Message::Text(text.clone().into()))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        Message::Text(text.clone().into())
    );
    pair.peer
        .send(Message::Text(text.clone().into()))
        .await
        .unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(text.into()));
    tokio::time::timeout(Duration::from_secs(3), async {
        while pair.budget.used() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn upstream_ping_is_answered_before_blocked_forty_mib_write_finishes() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let bytes = bytes::Bytes::from(vec![0x5a; 40 * PARSE_LIMIT]);
    let input = bytes.clone();
    let upload = async {
        pair.client.send(Message::Binary(input)).await.unwrap();
    };
    let check = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while pair.budget.used() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // 수신을 멈춰 큰 쓰기를 막은 상태에서도 upstream 읽기는 예산을 기다리지 않는다.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pair.budget.used(), bytes.len());
        pair.peer
            .send(Message::Ping(bytes::Bytes::from_static(b"during-upload")))
            .await
            .unwrap();
        let first = next(&mut pair.peer).await;
        assert_eq!(
            first,
            Message::Pong(bytes::Bytes::from_static(b"during-upload"))
        );
        assert_eq!(next(&mut pair.peer).await, Message::Binary(bytes));
    };
    tokio::join!(upload, check);
    assert_eq!(
        next(&mut pair.client).await,
        Message::Ping(bytes::Bytes::from_static(b"during-upload"))
    );
}

#[tokio::test]
async fn client_ping_is_answered_before_blocked_forty_mib_write_finishes() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let bytes = bytes::Bytes::from(vec![0x6b; 40 * PARSE_LIMIT]);
    let input = bytes.clone();
    let upload = async {
        pair.peer.send(Message::Binary(input)).await.unwrap();
    };
    let check = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while pair.budget.used() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pair.budget.used(), bytes.len());
        pair.client
            .send(Message::Ping(bytes::Bytes::from_static(b"during-download")))
            .await
            .unwrap();
        assert_eq!(
            next(&mut pair.client).await,
            Message::Pong(bytes::Bytes::from_static(b"during-download"))
        );
        assert_eq!(next(&mut pair.client).await, Message::Binary(bytes));
    };
    tokio::join!(upload, check);
    assert_eq!(
        next(&mut pair.peer).await,
        Message::Ping(bytes::Bytes::from_static(b"during-download"))
    );
}

#[tokio::test]
async fn quota_events_are_observed_and_relayed_without_transcript() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let event = r#"{"type":"codex.rate_limits","rate_limits":{"primary":{"used_percent":42,"window_minutes":300,"reset_after_seconds":30}},"plan_type":"plus"}"#;
    pair.peer.send(Message::Text(event.into())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Text(event.into()));
    pair.obs.flush().unwrap();
    let quota: Value =
        serde_json::from_slice(&std::fs::read(pair.home.path().join("state/quota.json")).unwrap())
            .unwrap();
    assert_eq!(
        quota["accounts"]["fake-account"]["source"],
        "codex.rate_limits"
    );
    assert_eq!(
        quota["accounts"]["fake-account"]["windows"][0]["used_pct"],
        42.0
    );
    assert_eq!(
        records(&pair)
            .iter()
            .filter(|row| row.get("req").is_some())
            .count(),
        0
    );
}

#[tokio::test]
async fn upstream_ping_resets_read_timeout_then_timeout_finalizes_active_request() {
    assert_eq!(UPSTREAM_READ_TIMEOUT, Duration::from_secs(600));
    let mut pair = pair_with_read_timeout(
        Duration::from_secs(10),
        false,
        PARSE_LIMIT,
        Duration::from_millis(300),
    )
    .await;
    pair.client
        .send(Message::Text(r#"{"type":"response.create"}"#.into()))
        .await
        .unwrap();
    next(&mut pair.peer).await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    pair.peer
        .send(Message::Ping(bytes::Bytes::from_static(b"keepalive")))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        Message::Pong(bytes::Bytes::from_static(b"keepalive"))
    );
    assert_eq!(
        next(&mut pair.client).await,
        Message::Ping(bytes::Bytes::from_static(b"keepalive"))
    );
    // 연결 시작 기준으로 300 ms를 넘겨도 마지막 upstream ping 기준 300 ms 전에는 닫히지 않는다.
    assert!(
        tokio::time::timeout(Duration::from_millis(180), pair.client.next())
            .await
            .is_err()
    );
    assert!(
        matches!(next(&mut pair.client).await, Message::Close(Some(frame)) if frame.code == 1001.into())
    );
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["outcome"], "upstream_error");
    let connection = records(&pair);
    assert!(connection.iter().any(|row| row["event"] == "ws_open"));
    assert!(connection.iter().any(|row| row["event"] == "ws_close"
        && row["close_code"] == 1001
        && row["reason"] == "upstream_read_timeout"));
}

#[tokio::test]
async fn exhausted_budget_pauses_then_resumes_reading() {
    let mut pair = pair(Duration::from_secs(60), false, 1).await;
    pair.client
        .send(Message::Frame(Frame::message(
            vec![1; 8],
            OpCode::Data(Data::Binary),
            false,
        )))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let reservation = pair.budget.reserve_message(1);
    // 이미 시작한 읽기 하나는 예산 초과 상태에서도 끝낼 수 있다.
    pair.client
        .send(Message::Frame(Frame::message(
            vec![1; 8],
            OpCode::Data(Data::Continue),
            true,
        )))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        UpstreamMessage::Binary(vec![1; 16].into())
    );
    pair.client
        .send(UpstreamMessage::Binary(vec![7; 1024].into()))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), pair.peer.next())
            .await
            .is_err()
    );
    drop(reservation);
    assert_eq!(
        next(&mut pair.peer).await,
        UpstreamMessage::Binary(vec![7; 1024].into())
    );
}

#[tokio::test]
async fn pings_have_local_pongs_and_forwarded_payloads() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    pair.client
        .send(UpstreamMessage::Ping(bytes::Bytes::from_static(
            b"client-ping",
        )))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.client).await,
        UpstreamMessage::Pong(bytes::Bytes::from_static(b"client-ping"))
    );
    assert_eq!(
        next(&mut pair.peer).await,
        UpstreamMessage::Ping(bytes::Bytes::from_static(b"client-ping"))
    );
    // 상대의 자동 pong을 먼저 flush하여 다음 ping의 순서를 고정한다.
    pair.peer.flush().await.unwrap();
    assert_eq!(
        next(&mut pair.client).await,
        UpstreamMessage::Pong(bytes::Bytes::from_static(b"client-ping"))
    );
    pair.peer
        .send(UpstreamMessage::Ping(bytes::Bytes::from_static(
            b"upstream-ping",
        )))
        .await
        .unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        UpstreamMessage::Pong(bytes::Bytes::from_static(b"upstream-ping"))
    );
    assert_eq!(
        next(&mut pair.client).await,
        UpstreamMessage::Ping(bytes::Bytes::from_static(b"upstream-ping"))
    );
}

#[tokio::test]
async fn idle_and_phase0_close_use_normal_code() {
    let mut idle = pair(Duration::from_millis(80), false, PARSE_LIMIT).await;
    assert!(
        matches!(next(&mut idle.client).await, UpstreamMessage::Close(Some(frame)) if frame.code == 1000.into())
    );
    assert!(
        matches!(next(&mut idle.peer).await, UpstreamMessage::Close(Some(frame)) if frame.code == 1000.into())
    );
    let mut phase0 = pair(Duration::from_secs(60), true, PARSE_LIMIT).await;
    phase0
        .client
        .send(UpstreamMessage::Text(
            r#"{"type":"response.create"}"#.into(),
        ))
        .await
        .unwrap();
    next(&mut phase0.peer).await;
    phase0
        .peer
        .send(UpstreamMessage::Text(
            r#"{"type":"response.completed"}"#.into(),
        ))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut phase0.client).await,
        UpstreamMessage::Text(_)
    ));
    assert!(
        matches!(next(&mut phase0.client).await, UpstreamMessage::Close(Some(frame)) if frame.code == 1000.into())
    );
    assert_eq!(requests(&phase0, 1).await[0]["outcome"], "ok");
}

#[tokio::test]
async fn close_code_and_reason_are_mirrored_both_ways() {
    for upstream_first in [false, true] {
        let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
        let close = UpstreamMessage::Close(Some(UpstreamClose {
            code: 1001.into(),
            reason: "fake-close".into(),
        }));
        if upstream_first {
            pair.peer.send(close.clone()).await.unwrap();
            assert_eq!(next(&mut pair.client).await, close);
        } else {
            pair.client.send(close.clone()).await.unwrap();
            assert_eq!(next(&mut pair.peer).await, close);
        }
    }
}

#[tokio::test]
async fn c6_row_13a_only_response_events_commit_the_current_request() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".sandbox/pump-tests");
    std::fs::create_dir_all(&root).unwrap();
    let home = qb_testkit::fixture::tempdir_in(root).unwrap();
    let context = Context {
        launch_pin: None,
        runtime: None,
        relay: None,
        drain_signal: None,
        credentials: None,
        budget: InflightBudget::new(PARSE_LIMIT),
        memory_guard: Arc::new(crate::guard::MemoryGuard::new(u64::MAX)),
        observability: Arc::new(Observability::new(home.path(), None).unwrap()),
        account: "fixture".into(),
        session: Session::default(),
        headers: HeaderMap::new(),
        upstream_url: String::new(),
        idle_close: Duration::from_secs(60),
        close_after_response: false,
        capture_ticket: None,
        connection: "fixture".into(),
    };
    let mut current = CurrentCompletion::new(&context).await.unwrap();
    for event in [
        None,
        Some(serde_json::json!({"type":"metadata"})),
        Some(serde_json::json!({"type":"codex.rate_limits"})),
    ] {
        current.upstream(event.as_ref());
        assert!(!current.committed);
    }
    current.upstream(Some(&serde_json::json!({"type":"response.created"})));
    assert!(current.committed);
}

#[test]
fn health_broadcast_filters_unrelated_accounts_before_idle_eligibility_load() {
    for kind in ["account_changed", "quota_updated"] {
        assert!(!event_affects_account(
            &serde_json::json!({"event":kind,"data":{"id":"other-account"}}),
            "pinned-account"
        ));
        assert!(event_affects_account(
            &serde_json::json!({"event":kind,"data":{"id":"pinned-account"}}),
            "pinned-account"
        ));
    }
    assert!(!event_affects_account(
        &serde_json::json!({"event":"account_changed","data":{}}),
        "pinned-account"
    ));
}

#[test]
fn auth_retry_marker_expires_before_natural_access_token_expiry() {
    let now = std::time::Instant::now();
    let marker = crate::relay::websocket::RetriedToken {
        relay: std::sync::Weak::new(),
        account: "synthetic-account".into(),
        digest: [7; 32],
        expires_at: now + crate::relay::websocket::RETRY_MARKER_TTL,
    };
    assert!(marker.matches(&[7; 32], now + Duration::from_secs(119)));
    assert!(!marker.matches(&[7; 32], now + Duration::from_secs(120)));
    assert!(!marker.matches(&[7; 32], now + Duration::from_secs(3600)));
    assert!(!marker.matches(&[8; 32], now));
}

#[tokio::test]
async fn takeover_drain_closes_idle_socket_with_1001() {
    let mut pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    pair.drain.take().unwrap().send(()).unwrap();
    assert!(
        matches!(next(&mut pair.client).await, Message::Close(Some(frame)) if frame.code == 1001.into())
    );
    assert!(
        matches!(next(&mut pair.peer).await, Message::Close(Some(frame)) if frame.code == 1001.into())
    );
    assert!(records(&pair).iter().any(|row| row["event"] == "ws_close"
        && row["close_code"] == 1001
        && row["reason"] == "takeover_drain"));
}

#[tokio::test]
async fn takeover_drain_delivers_current_response_before_1001() {
    for close_after_response in [false, true] {
        let mut pair = pair(Duration::from_secs(60), close_after_response, PARSE_LIMIT).await;
        let create = Message::Text(r#"{"type":"response.create"}"#.into());
        pair.client.send(create.clone()).await.unwrap();
        assert_eq!(next(&mut pair.peer).await, create);
        let created = Message::Text(
            r#"{"type":"response.created","response":{"id":"synthetic-response"}}"#.into(),
        );
        pair.peer.send(created.clone()).await.unwrap();
        assert_eq!(next(&mut pair.client).await, created);
        pair.drain.take().unwrap().send(()).unwrap();
        // Keep the current response open until its terminal event.
        assert!(
            tokio::time::timeout(Duration::from_millis(80), pair.client.next())
                .await
                .is_err()
        );
        // New turns cannot prolong the old core's drain.
        pair.client.send(create).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(80), pair.peer.next())
                .await
                .is_err()
        );
        for text in [
            r#"{"type":"response.output_text.delta","response_id":"synthetic-response","delta":"fixture"}"#,
            r#"{"type":"response.completed","response":{"id":"synthetic-response"}}"#,
        ] {
            let message = Message::Text(text.into());
            pair.peer.send(message.clone()).await.unwrap();
            assert_eq!(next(&mut pair.client).await, message);
        }
        assert!(
            matches!(next(&mut pair.client).await, Message::Close(Some(frame)) if frame.code == 1001.into())
        );
        assert!(
            matches!(next(&mut pair.peer).await, Message::Close(Some(frame)) if frame.code == 1001.into())
        );
        let rows = requests(&pair, 1).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["outcome"], "ok");
    }
}

fn pending_pace_leg() -> Arc<PhysicalLeg> {
    let witness = Leg::new("test");
    let (sent, ticket) = witness.start(None, None).unwrap();
    ticket.flush();
    let leg = Arc::new(PhysicalLeg {
        witness,
        relay: None,
        speed: None,
        sent: std::sync::Mutex::new(Some(PhysicalSent {
            requested_tier: Some("priority"),
            request: None,
            sent,
            response_id: None,
            snapshot: DispatchSnapshot {
                account: "test".into(),
                key: None,
                model: None,
                pin: None,
                owner: None,
                deadline: None,
            },
        })),
    });
    leg.observe_created(
        &serde_json::json!({"type":"response.created","response":{"id":"sent"}}),
        &BTreeMap::new(),
    );
    leg
}

#[test]
fn pace_ws_terminal_requires_a_matching_id_and_retires_the_send_once() {
    use serde_json::json;
    for terminal in [
        json!({"type":"error"}),
        json!({"type":"response.completed","response":{"service_tier":"priority"}}),
        json!({"type":"response.completed","response":{"id":"other","service_tier":"priority"}}),
        json!({"type":"response.completed","response_id":"other","response":{"id":"sent"}}),
    ] {
        let leg = pending_pace_leg();
        leg.terminal(&terminal, &BTreeMap::new());
        assert!(leg.sent.lock().unwrap().is_some(), "{terminal}");
        assert!(leg.witness.quota_candidate().is_some());
    }
    for terminal in [
        json!({"type":"response.completed","response":{"id":"sent","service_tier":"priority"}}),
        json!({"type":"response.done","response":{"id":"sent","status":"completed","service_tier":"default"}}),
        json!({"type":"response.completed","response":{"id":"sent","status":"incomplete","service_tier":"priority"}}),
        json!({"type":"response.completed","response":{"id":"sent","error":{},"service_tier":"priority"}}),
        json!({"type":"response.completed","response":{"id":"sent"}}),
        json!({"type":"response.failed","response_id":"sent"}),
        json!({"type":"response.cancelled","response_id":"sent"}),
        json!({"type":"response.canceled","response":{"id":"sent"}}),
        json!({"type":"response.incomplete","response":{"id":"sent"}}),
    ] {
        let leg = pending_pace_leg();
        leg.terminal(&terminal, &BTreeMap::new());
        assert!(leg.sent.lock().unwrap().is_none(), "{terminal}");
        assert!(leg.witness.quota_candidate().is_none());
        let (sent, ticket) = leg.witness.start(None, None).unwrap();
        ticket.flush();
        leg.terminal(&terminal, &BTreeMap::new());
        assert!(leg.witness.quota_candidate().is_some());
        leg.witness.retire(&sent);
    }
}

#[tokio::test]
async fn pace_ws_overlap_or_cancel_invalidates_quota_proof_without_losing_the_frame() {
    for cancel in [false, true] {
        let leg = pending_pace_leg();
        let dispatch =
            (!cancel).then(|| leg.sent.lock().unwrap().as_ref().unwrap().snapshot.copy());
        let message = Message::text(if cancel {
            r#"{"type":"response.cancel"}"#
        } else {
            r#"{"type":"response.create"}"#
        });
        let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let sink = Box::pin(futures_util::sink::unfold(
            tx,
            |tx, frame: Message| async move {
                tx.send(frame).unwrap();
                Ok::<_, std::io::Error>(tx)
            },
        ));
        let budget = InflightBudget::new(256);
        let (_, success, _) = write_physical(
            sink,
            message.clone(),
            budget.reserve_message(message.len()),
            Delivered {
                bytes: message.len(),
                request: None,
                terminal: None,
                completed: false,
            },
            leg.clone(),
            dispatch,
        )
        .await;
        assert!(success);
        assert_eq!(frames.try_recv().unwrap(), message);
        assert!(leg.witness.quota_candidate().is_none());
        assert_eq!(budget.used(), 0);
    }
}

#[tokio::test]
async fn speed_ws_refuses_without_copy_budget_and_does_not_send_original() {
    let original = Message::text(r#"{"type":"response.create","service_tier":"priority"}"#);
    let mut pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        2 * original.len() + 63,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    pair.relay.as_ref().unwrap().store.set_codex_speed_for_test(
        "fake-account",
        "standard",
        chrono::Utc::now().timestamp() + 600,
    );
    pair.client.send(original).await.unwrap();
    let error = next(&mut pair.client).await;
    let event: Value = serde_json::from_slice(&error.into_data()).unwrap();
    assert_eq!(event["error"]["code"], "codex_speed_override_failed");
    assert!(matches!(next(&mut pair.peer).await, Message::Close(_)));
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["attempts"], 0);
    assert_eq!(rows[0]["outcome"], "codex_speed_override_failed");
}

#[tokio::test]
async fn speed_ws_rechecks_after_copy_and_backpressure_before_first_frame() {
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let store = &pair.relay.as_ref().unwrap().store;
    let original = Message::text(r#"{"type":"response.create","service_tier":"flex"}"#);
    let until = chrono::Utc::now().timestamp() + 600;
    for (mode, expires, allowed) in [
        ("clear", until, true),
        ("fast", chrono::Utc::now().timestamp(), true),
        ("standard", until, false),
    ] {
        store.set_codex_speed_for_test("fake-account", "fast", until);
        let (release, blocked) = tokio::sync::oneshot::channel::<()>();
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut sink = Box::pin(futures_util::sink::unfold(
            (Some(blocked), sent),
            |(blocked, sent), message: Message| async move {
                if let Some(wait) = blocked {
                    wait.await.unwrap();
                } else {
                    sent.send(message).unwrap();
                }
                Ok::<_, std::io::Error>((None, sent))
            },
        ));
        // 첫 항목이 끝날 때까지 다음 항목의 poll_ready를 보류한다.
        sink.feed(Message::text("hold")).await.unwrap();
        let budget = InflightBudget::new(2 * original.len() + 64);
        let mut writer = write_physical(
            sink,
            original.clone(),
            budget.reserve_message(original.len()),
            Delivered {
                bytes: original.len(),
                request: Some(0),
                terminal: None,
                completed: false,
            },
            Arc::new(PhysicalLeg {
                witness: Leg::new("fake-account"),
                sent: std::sync::Mutex::new(None),
                relay: None,
                speed: Some(SpeedSource {
                    store: store.clone(),
                    budget: budget.clone(),
                }),
            }),
            Some(DispatchSnapshot {
                account: "fake-account".into(),
                key: None,
                model: None,
                pin: None,
                owner: None,
                deadline: None,
            }),
        );
        assert!(futures_util::poll!(writer.as_mut()).is_pending());
        assert_eq!(budget.used(), 2 * original.len() + 64);
        store.set_codex_speed_for_test("fake-account", mode, expires);
        release.send(()).unwrap();
        let (_, success, delivered) = writer.await;
        assert_eq!(success, allowed);
        assert_eq!(budget.used(), 0);
        if allowed {
            assert_eq!(received.try_recv().unwrap(), original);
        } else {
            assert_eq!(delivered.terminal, Some(SPEED_FAILED));
            assert!(received.try_recv().is_err());
        }
    }
}

#[tokio::test]
async fn speed_ws_rechecks_live_override_on_each_retry_from_cli_bytes() {
    let mut pair = pair_with_rate_options(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
        Some((60, 3)),
    )
    .await;
    let relay = pair.relay.as_ref().unwrap();
    let until = chrono::Utc::now().timestamp() + 600;
    let original =
        r#"{ "type":"response.create","input":[{"service_tier":"nested"}],"service_tier":"flex" }"#;
    let rate =
        Message::text(r#"{"type":"error","status":429,"error":{"code":"rate_limit_exceeded"}}"#);
    relay
        .store
        .set_codex_speed_for_test("fake-account", "fast", until);
    pair.client.send(Message::text(original)).await.unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        Message::text(original.replace("flex", "priority"))
    );

    relay
        .store
        .set_codex_speed_for_test("fake-account", "standard", until);
    pair.peer.send(rate.clone()).await.unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        Message::text(original.replace(r#","service_tier":"flex""#, ""))
    );

    relay
        .store
        .set_codex_speed_for_test("fake-account", "fast", chrono::Utc::now().timestamp());
    pair.peer.send(rate).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, Message::text(original));
}

#[tokio::test]
async fn speed_ws_only_changes_assigned_account_creates_and_preserves_binary_frames() {
    let mut pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let relay = pair.relay.as_ref().unwrap();
    let until = chrono::Utc::now().timestamp() + 600;
    let create = Message::binary(br#"{"type":"response.create"}"#.to_vec());
    relay
        .store
        .set_codex_speed_for_test("other-account", "fast", until);
    pair.client.send(create.clone()).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, create);
    relay
        .store
        .set_codex_speed_for_test("fake-account", "fast", until);
    let opaque = Message::text(r#"{"type":"response.cancel","service_tier":"untouched"}"#);
    pair.client.send(opaque.clone()).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, opaque);
    pair.client.send(create).await.unwrap();
    assert_eq!(
        next(&mut pair.peer).await,
        Message::binary(br#"{"type":"response.create","service_tier":"priority"}"#.to_vec())
    );

    let mut headers = HeaderMap::new();
    let hint = "x-codex-routing-hint";
    headers.insert(hint, "model=m;tier=flex".parse().unwrap());
    let mut forwarded = headers.clone();
    super::super::adjust_speed_hint(relay, "fake-account", &headers, &mut forwarded);
    assert_eq!(forwarded[hint], "model=m;tier=priority");
    headers.insert("x-codex-guardian", "reviewer".parse().unwrap());
    let mut forwarded = headers.clone();
    super::super::adjust_speed_hint(relay, "fake-account", &headers, &mut forwarded);
    assert_eq!(forwarded[hint], "model=m;tier=flex");
}

// No runtime is attached to these protocol pairs: they exercise pump policy,
// not exponential backoff, and catch the removed fixed one-second sleep.
#[tokio::test]
async fn r1_ws_configured_retry_caps_one_and_above_three() {
    for cap in [1, 5] {
        let mut pair = pair_with_rate_options(
            Duration::from_secs(60),
            false,
            PARSE_LIMIT,
            UPSTREAM_READ_TIMEOUT,
            true,
            Some((60, cap)),
        )
        .await;
        let create = Message::Text(r#"{"type":"response.create","model":"fixture"}"#.into());
        pair.client.send(create.clone()).await.unwrap();
        assert_eq!(next(&mut pair.peer).await, create);
        let started = std::time::Instant::now();
        for _ in 0..cap {
            pair.peer
                .send(Message::Text(
                    r#"{"type":"error","status":429,"error":{"code":"rate_limit_exceeded"}}"#
                        .into(),
                ))
                .await
                .unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(750), pair.peer.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap(),
                create
            );
        }
        assert!(started.elapsed() < Duration::from_secs(u64::from(cap)));
        pair.peer
            .send(Message::Text(
                r#"{"type":"error","status":429,"error":{"code":"rate_limit_exceeded"}}"#.into(),
            ))
            .await
            .unwrap();
        assert!(
            matches!(next(&mut pair.client).await, Message::Close(Some(frame)) if frame.code == 1012.into())
        );
        let rows = requests(&pair, 1).await;
        assert_eq!(rows[0]["attempts"], cap + 1);
        assert_eq!(rows[0]["rate_retries"], cap);
        assert_eq!(rows[0]["rate_wait_ms"], 0);
        assert_eq!(rows[0]["outcome"], "rate_hold_relayed_429");
    }
}

#[tokio::test]
async fn r1_ws_cancelled_open_wait_and_redial_share_deadline_and_wait_metadata() {
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let runtime = &pair.relay.as_ref().unwrap().accounts;
    runtime.observe_429("fake-account", Some(Duration::from_secs(60)));
    let rate = Arc::new(RateBudget::with_limits(Duration::from_millis(160), 5));
    let deadline = rate.deadline;
    let mut open = Box::pin(rate.admit(Some(runtime), "fake-account"));
    tokio::select! {
        _ = &mut open => panic!("rate wait was bypassed"),
        _ = tokio::time::sleep(Duration::from_millis(80)) => {}
    }
    drop(open); // the upstream closes while the open-socket wait is pending
    tokio::time::timeout(Duration::from_millis(30), async {
        while runtime.pacing_snapshot("fake-account").waiting != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let redial_started = std::time::Instant::now();
    tokio::time::timeout(
        Duration::from_millis(140),
        rate.admit(Some(runtime), "fake-account"),
    )
    .await
    .unwrap();
    assert_eq!(rate.deadline, deadline);
    assert!(redial_started.elapsed() < Duration::from_millis(140));
    rate.sent();
    assert!(!rate.can_retry(), "the forced send must be final");
    let state = rate.state.lock().unwrap();
    assert_eq!(state.retries, 1, "cancelled wait was not an attempt");
    assert!(state.waited >= Duration::from_millis(140));
    assert!(state.forced);
}

#[test]
fn r1_create_initial_dispatch_is_not_a_retry_and_forcing_is_terminal() {
    let rate = RateBudget::with_limits(Duration::ZERO, 5);
    assert!(!rate.initial_sent());
    rate.initial_dispatch();
    assert!(rate.initial_sent());
    assert!(!rate.can_retry());
    assert_eq!(rate.state.lock().unwrap().retries, 0);
}

#[tokio::test]
async fn r1_create_unsent_completion_keeps_guard_but_ledgers_zero_attempts() {
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let relay = pair.relay.as_ref().unwrap();
    let context = Context {
        launch_pin: None,
        runtime: Some(relay.accounts.clone()),
        relay: Some(relay.clone()),
        drain_signal: None,
        credentials: None,
        budget: pair.budget.clone(),
        memory_guard: pair.memory_guard.clone(),
        observability: pair.obs.clone(),
        account: "fake-account".into(),
        session: Session::default(),
        headers: HeaderMap::new(),
        upstream_url: String::new(),
        idle_close: Duration::from_secs(60),
        close_after_response: false,
        capture_ticket: None,
        connection: "queued-fixture".into(),
    };
    let active = CurrentCompletion::new(&context).await.unwrap();
    assert_eq!(relay.accounts.inflight_count("fake-account"), 1);
    let rate = active.rate.clone();
    let wait = RateWait::new(rate.clone());
    rate.state.lock().unwrap().waiting_since =
        Some(std::time::Instant::now() - Duration::from_millis(30));
    let mut queued = BTreeMap::from([(0, active)]);
    assert_eq!(
        response_completion(
            &mut queued,
            Some(&serde_json::json!({"type":"response.created","response":{"id":"unsolicited"}}))
        ),
        None
    );
    assert_eq!(
        response_completion(
            &mut queued,
            Some(&serde_json::json!({"type":"error","status":429}))
        ),
        None
    );
    let active = queued.remove(&0).unwrap();
    // The fallback must also work if the completion drops before its wait.
    active.finish("client_drop");
    drop(wait);
    assert_eq!(relay.accounts.inflight_count("fake-account"), 0);
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["attempts"], 0);
    assert_eq!(rows[0]["attempt_details"], serde_json::json!([]));
    assert_eq!(rows[0]["rate_retries"], 0);
    assert!(rows[0]["rate_wait_ms"].as_u64().unwrap() >= 30);
}

#[test]
fn r1_ws_retry_advice_is_a_sidecopy() {
    let event = serde_json::json!({"type":"error","status":429,"error":{"code":"slow_down"},"headers":{"ReTrY-AfTeR":"7"}});
    let original = event.clone();
    assert!(ws_rate_advice(&event));
    assert_eq!(ws_retry_after(&event), Some(Duration::from_secs(7)));
    assert_eq!(event, original);
}

#[tokio::test]
async fn r1_ws_completion_outlives_context_and_snapshots_both_wait_drop_orders() {
    for explicit_finish in [false, true] {
        for wait_dropped_first in [false, true] {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".sandbox/pump-tests");
            std::fs::create_dir_all(&root).unwrap();
            let home = qb_testkit::fixture::tempdir_in(root).unwrap();
            let obs = Arc::new(Observability::new(home.path(), None).unwrap());
            let context = Context {
                launch_pin: None,
                runtime: None,
                relay: None,
                drain_signal: None,
                credentials: None,
                budget: InflightBudget::new(PARSE_LIMIT),
                memory_guard: Arc::new(crate::guard::MemoryGuard::new(u64::MAX)),
                observability: obs.clone(),
                account: "fixture".into(),
                session: Session::default(),
                headers: HeaderMap::new(),
                upstream_url: String::new(),
                idle_close: Duration::from_secs(60),
                close_after_response: false,
                capture_ticket: None,
                connection: "fixture".into(),
            };
            let active = CurrentCompletion::new(&context).await.unwrap();
            let rate = active.rate.clone();
            rate.sent(); // one actual resend, followed by an unsent wait
            let wait = RateWait::new(rate.clone());
            rate.state.lock().unwrap().waiting_since =
                Some(std::time::Instant::now() - Duration::from_millis(25));
            drop(context);
            if wait_dropped_first {
                drop(wait);
                if explicit_finish {
                    active.finish("ok");
                } else {
                    drop(active);
                }
            } else {
                if explicit_finish {
                    active.finish("ok");
                } else {
                    drop(active);
                }
                drop(wait);
            }
            obs.flush().unwrap();
            let mut rows = Vec::<Value>::new();
            for entry in std::fs::read_dir(home.path().join("ledger")).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    for line in std::fs::read_to_string(path).unwrap().lines() {
                        let row: Value = serde_json::from_str(line).unwrap();
                        if row.get("req").is_some() {
                            rows.push(row);
                        }
                    }
                }
            }
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["attempts"], 2);
            assert_eq!(
                rows[0]["rate_retries"], 1,
                "pending wait must not become an attempt"
            );
            assert!(rows[0]["rate_wait_ms"].as_u64().unwrap() >= 25);
            assert_eq!(
                rows[0]["outcome"],
                if explicit_finish {
                    "rate_hold_ok"
                } else {
                    "client_drop"
                }
            );
        }
    }
}

fn n5b_inspection_context(pair: &Pair) -> Context {
    Context {
        launch_pin: None,
        runtime: None,
        relay: pair.relay.clone(),
        drain_signal: None,
        credentials: None,
        budget: pair.budget.clone(),
        memory_guard: pair.memory_guard.clone(),
        observability: pair.obs.clone(),
        account: "fake-account".into(),
        session: Session::default(),
        headers: HeaderMap::new(),
        upstream_url: String::new(),
        idle_close: Duration::from_secs(60),
        close_after_response: false,
        capture_ticket: None,
        connection: "synthetic-inspection".into(),
    }
}

#[cfg(feature = "testkit")]
#[tokio::test]
async fn n5b_create_revalidation_keeps_expired_original_deadline() {
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let context = Arc::new(n5b_inspection_context(&pair));
    let relay = context.relay.as_ref().unwrap();
    let (arrived, release) = pause_create_dispatch(relay);
    // The managed revalidation entry must honor the supplied original bound,
    // even with an unreleased native test gate and a fresh Context clock.
    let original = Instant::now() - Duration::from_millis(1);
    let result = tokio::time::timeout(Duration::from_millis(250), async {
        let (arrived, result) = tokio::join!(
            arrived,
            admit_create(context.clone(), Some("synthetic-model".into()), original)
        );
        arrived.unwrap();
        result
    })
    .await
    .expect("managed create revalidation must not renew an expired create deadline");
    assert!(matches!(result, Err(DataLaunchError::Unavailable)));
    assert!(release.is_closed());
    assert_eq!(pair.budget.used(), 0);
    assert_eq!(relay.bindings.pending_count("fake-account"), 0);
}

#[tokio::test]
async fn n5b_initial_admission_preserves_forced_expiry_classification() {
    let pair = pair(Duration::from_secs(60), false, PARSE_LIMIT).await;
    let context = Arc::new(n5b_inspection_context(&pair));
    for forced in [false, true] {
        let rate = Arc::new(RateBudget::with_limits(Duration::from_secs(30), 3));
        rate.state.lock().unwrap().forced = forced;
        rate.commit(); // Native admit returns false; eligible(None runtime) remains true.
        let pending = PendingInitial {
            request: 0,
            message: Message::text("synthetic"),
            reservation: pair.budget.reserve_message(9),
            rate,
            create: CreateLifetime::new(Instant::now() + Duration::from_secs(30)),
        };
        assert_eq!(
            admit_initial(context.clone(), &pending, None, false).await,
            InitialAdmission::Rejected { expired: forced }
        );
        drop(pending);
    }
    // A ready native admission retains the same rate deadline and send counters.
    let rate = Arc::new(RateBudget::with_limits(Duration::from_secs(30), 3));
    let deadline = rate.deadline;
    let pending = PendingInitial {
        request: 1,
        message: Message::text("synthetic"),
        reservation: pair.budget.reserve_message(9),
        rate: rate.clone(),
        create: CreateLifetime::new(Instant::now() + Duration::from_secs(30)),
    };
    assert_eq!(
        admit_initial(context, &pending, Some("synthetic-model".into()), false).await,
        InitialAdmission::Ready
    );
    assert_eq!(rate.deadline, deadline);
    assert!(!rate.initial_sent());
    assert_eq!(rate.state.lock().unwrap().retries, 0);
    drop(pending);
    assert_eq!(pair.budget.used(), 0);
}

#[tokio::test]
async fn n5b_initial_admission_forced_but_ineligible_does_not_report_rate_expiry() {
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let mut context = n5b_inspection_context(&pair);
    context.runtime = Some(pair.relay.as_ref().unwrap().accounts.clone());
    // The pair intentionally has a binding but no native account in its store.
    assert!(
        !context
            .runtime
            .as_ref()
            .unwrap()
            .eligible("fake-account", None)
            .await
    );
    let rate = Arc::new(RateBudget::with_limits(Duration::ZERO, 3));
    rate.state.lock().unwrap().forced = true;
    rate.commit();
    let pending = PendingInitial {
        request: 0,
        message: Message::text("synthetic"),
        reservation: pair.budget.reserve_message(9),
        rate,
        create: CreateLifetime::new(Instant::now() + Duration::from_secs(30)),
    };
    assert_eq!(
        admit_initial(Arc::new(context), &pending, None, false).await,
        InitialAdmission::Rejected { expired: false }
    );
    drop(pending);
    assert_eq!(pair.budget.used(), 0);
}

#[test]
fn n5b_create_guard_is_not_kept_alive_by_detached_operation() {
    let create = CreateLifetime::new(Instant::now() + Duration::from_secs(30));
    let detached_operation = create.operation.clone();
    let pending_future_owner = create.clone();
    drop(create);
    assert!(detached_operation.can_reply());
    assert!(detached_operation.check().is_ok());
    drop(pending_future_owner);
    assert!(!detached_operation.can_reply());
    assert!(detached_operation.check().is_err());
    assert!(detached_operation.admit().is_err());
}

#[test]
fn n5b_create_expiry_is_not_rate_or_metadata_admission() {
    let create = CreateLifetime::new(Instant::now() - Duration::from_millis(1));
    let metadata = IssueOperation::new(Instant::now() + Duration::from_secs(30));
    let _metadata_caller = metadata.caller_guard();
    metadata.admit().unwrap();
    let rate = RateBudget::with_limits(Duration::ZERO, 3);
    assert!(
        rate.can_send(),
        "native rate expiry may still allow its one forced send"
    );
    assert!(
        !create.admit_first_write(),
        "neither metadata nor rate expiry grants expired create admission"
    );
    assert!(!rate.initial_sent());
}

#[tokio::test]
async fn n5b_initial_write_keeps_caller_through_backpressure_then_drop() {
    let (entered, arrived) = tokio::sync::oneshot::channel::<()>();
    let (_release, blocked) = tokio::sync::oneshot::channel::<()>();
    let sink = Box::pin(futures_util::sink::unfold(
        (Some(entered), Some(blocked)),
        |(entered, blocked), _: Message| async move {
            let _ = entered.unwrap().send(());
            let _ = blocked.unwrap().await;
            Ok::<_, std::io::Error>((None, None))
        },
    ));
    let budget = InflightBudget::new(32);
    let create = CreateLifetime::new(Instant::now() + Duration::from_secs(30));
    let operation = create.operation.clone();
    assert!(create.admit_first_write());
    let mut writer = write_initial(
        sink,
        Message::text("synthetic"),
        budget.reserve_message(9),
        Delivered {
            bytes: 9,
            request: Some(0),
            terminal: None,
            completed: false,
        },
        create,
        Arc::new(PhysicalLeg {
            witness: Leg::new("sample-source"),
            sent: std::sync::Mutex::new(None),
            relay: None,
            speed: None,
        }),
        DispatchSnapshot {
            account: "sample-source".into(),
            key: None,
            model: None,
            pin: None,
            owner: None,
            deadline: None,
        },
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::select! {
            arrived = arrived => arrived.unwrap(),
            _ = &mut writer => panic!("initial write completed before native sink release"),
        }
    })
    .await
    .unwrap();
    assert!(
        operation.can_reply(),
        "physical Pending write must retain its original caller"
    );
    assert_eq!(budget.used(), 9);
    drop(writer);
    assert!(
        !operation.can_reply(),
        "cancelled physical write must drop its caller owner"
    );
    assert_eq!(budget.used(), 0);
}

// These one-shot controls are scoped to one actual pump task, not a global
// writer override. They retain operation identity only, never its CallerGuard.
tokio::task_local! {
    static PUMP_TIMER_PROBE: Arc<PumpTimerProbe>;
}

type CreateTimerSnapshot = (std::sync::Weak<CreateLifetime>, Instant);
type InitialFlushObservation = (std::sync::Weak<CreateLifetime>, IssueOperation);

// A gate in the retained final-admission future lets the native read-budget
// branch settle before this test releases a write. The snapshot comes from the
// real outer select, after that branch is disabled by client_admitted == true.
struct PumpTimerProbe {
    before_write: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    snapshot: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<CreateTimerSnapshot>>>,
    flush: std::sync::Mutex<Option<InitialFlushGate>>,
    timer: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<bool>>>,
}

struct InitialFlushGate {
    arrived: Option<tokio::sync::oneshot::Sender<InitialFlushObservation>>,
    release: tokio::sync::oneshot::Receiver<()>,
}

struct PumpTimerControl {
    probe: Arc<PumpTimerProbe>,
    at_snapshot: tokio::sync::oneshot::Receiver<CreateTimerSnapshot>,
    start_write: tokio::sync::oneshot::Sender<()>,
    at_flush: tokio::sync::oneshot::Receiver<InitialFlushObservation>,
    at_timer: tokio::sync::oneshot::Receiver<bool>,
    release: tokio::sync::oneshot::Sender<()>,
}

impl PumpTimerControl {
    fn new() -> Self {
        let (start_write, before_write) = tokio::sync::oneshot::channel();
        let (snapshot, at_snapshot) = tokio::sync::oneshot::channel();
        let (arrived, at_flush) = tokio::sync::oneshot::channel();
        let (release, blocked) = tokio::sync::oneshot::channel();
        let (timer, at_timer) = tokio::sync::oneshot::channel();
        Self {
            probe: Arc::new(PumpTimerProbe {
                before_write: std::sync::Mutex::new(Some(before_write)),
                snapshot: std::sync::Mutex::new(Some(snapshot)),
                flush: std::sync::Mutex::new(Some(InitialFlushGate {
                    arrived: Some(arrived),
                    release: blocked,
                })),
                timer: std::sync::Mutex::new(Some(timer)),
            }),
            at_snapshot,
            start_write,
            at_flush,
            at_timer,
            release,
        }
    }
}

pub(super) fn observe_outer_create_snapshot(
    pending: Option<&CreateTimerSnapshot>,
    stable_read_admission: bool,
) {
    if !stable_read_admission {
        return;
    }
    let Some((create, deadline)) = pending else {
        return;
    };
    let _ = PUMP_TIMER_PROBE.try_with(|probe| {
        if let Some(snapshot) = probe.snapshot.lock().unwrap().take() {
            let _ = snapshot.send((create.clone(), *deadline));
        }
    });
}

pub(super) async fn wait_outer_timer_write_gate() {
    let gate = PUMP_TIMER_PROBE
        .try_with(|probe| probe.before_write.lock().unwrap().take())
        .ok()
        .flatten();
    if let Some(gate) = gate {
        let _ = gate.await;
    }
}

pub(super) fn observe_outer_create_timer(still_pending: bool) {
    let _ = PUMP_TIMER_PROBE.try_with(|probe| {
        if let Some(timer) = probe.timer.lock().unwrap().take() {
            let _ = timer.send(still_pending);
        }
    });
}

// The native writer still calls start_send on its real upstream sink. Only the
// first poll_flush is held Pending, so the OUTER select must keep polling its
// captured deadline while the admitted native write has not completed.
pub(super) struct TimerWriteSink<S> {
    inner: S,
    gate: Option<InitialFlushGate>,
    operation: Option<InitialFlushObservation>,
}

impl<S> TimerWriteSink<S> {
    pub(super) fn new(inner: S, create: &Arc<CreateLifetime>) -> Self {
        let gate = PUMP_TIMER_PROBE
            .try_with(|probe| probe.flush.lock().unwrap().take())
            .ok()
            .flatten();
        let operation = gate
            .as_ref()
            .map(|_| (Arc::downgrade(create), create.operation.clone()));
        Self {
            inner,
            gate,
            operation,
        }
    }

    pub(super) fn into_inner(self) -> S {
        self.inner
    }
}

impl<S: Sink<Message> + Unpin> Sink<Message> for TimerWriteSink<S> {
    type Error = S::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_ready(cx)
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        Pin::new(&mut self.get_mut().inner).start_send(item)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        if let Some(gate) = &mut this.gate {
            if let Some(arrived) = gate.arrived.take() {
                let _ = arrived.send(this.operation.take().expect("first flush owns operation"));
            }
            if Pin::new(&mut gate.release).poll(cx).is_pending() {
                return Poll::Pending;
            }
            this.gate = None;
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}

#[tokio::test]
async fn n5b_outer_timer_does_not_cancel_admitted_initial_flush() {
    let control = PumpTimerControl::new();
    let mut pair = pair_with_pump_timer_probe(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        false,
        None,
        PumpOptions {
            timer: Some(control.probe.clone()),
            ..Default::default()
        },
    )
    .await;
    let create =
        Message::text(r#"{"type":"response.create","model":"synthetic-model","input":[]}"#);
    pair.client.send(create.clone()).await.unwrap();
    // Reading the create resets client_admitted. Its already-ready budget
    // branch can otherwise win after start_send, rebuilding the select without
    // any pending create. Hold final admission until that native branch has run
    // and the REAL outer select captured this exact pending create's deadline.
    let (captured_create, captured_deadline) =
        tokio::time::timeout(Duration::from_secs(5), control.at_snapshot)
            .await
            .expect("outer select must capture pending create after read admission settles")
            .expect("pending create snapshot was dropped");
    assert!(Instant::now() < captured_deadline);
    control
        .start_write
        .send(())
        .expect("final write admission remains held until the real snapshot");
    let (written_create, operation) =
        tokio::time::timeout(Duration::from_secs(5), control.at_flush)
            .await
            .expect("actual pump must reach admitted native sink flush")
            .expect("native initial flush observation was dropped");
    assert!(
        captured_create.ptr_eq(&written_create),
        "captured admission timer belongs to the admitted native write"
    );
    assert_eq!(captured_deadline, operation.deadline());
    assert!(Instant::now() < operation.deadline());
    assert!(pair.budget.used() >= create.len());

    // Socket setup and the first native start_send have occurred. Advance
    // only this current-thread runtime through the ORIGINAL create deadline.
    tokio::time::pause();
    let until_deadline = operation
        .deadline()
        .saturating_duration_since(Instant::now());
    tokio::time::advance(until_deadline + Duration::from_millis(1)).await;
    let still_pending = tokio::time::timeout(Duration::from_secs(1), control.at_timer)
        .await
        .expect("outer create timer must fire while admitted sink is Pending")
        .expect("outer create timer observation was dropped");
    let completion_allowed = operation.check().is_ok();
    // Resume before any further real socket IO; paused-time auto-advance must
    // not turn a normal socket round trip into an unrelated idle/read timeout.
    tokio::time::resume();
    assert!(!still_pending, "admitted create no longer awaits admission");
    assert!(
        completion_allowed,
        "admitted operation permits completion after expiry"
    );
    assert!(pair.budget.used() >= create.len());
    control
        .release
        .send(())
        .expect("admitted native flush remains owned");
    assert_eq!(next(&mut pair.peer).await, create);

    let created = Message::text(
        r#"{"type":"response.created","response":{"id":"synthetic-timer-response"}}"#,
    );
    pair.peer.send(created.clone()).await.unwrap();
    assert_eq!(
        next(&mut pair.client).await,
        created,
        "admitted create must survive the outer pending-deadline timer",
    );
    let completed = Message::text(
        r#"{"type":"response.completed","response":{"id":"synthetic-timer-response"}}"#,
    );
    pair.peer.send(completed.clone()).await.unwrap();
    assert_eq!(next(&mut pair.client).await, completed);
    let rows = requests(&pair, 1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["outcome"], "ok");
    assert!(
        !records(&pair)
            .iter()
            .any(|row| row["event"] == "ws_close" && row["reason"] == "request_timeout")
    );
    pair.client.close(None).await.unwrap();
    assert!(matches!(next(&mut pair.peer).await, Message::Close(_)));
}

fn save_pace_ws_account(relay: &crate::relay::RelayState, reserve_7d: u8) -> String {
    use crate::accounts::{Identity, Provider, Tokens};
    let mut a = crate::accounts::health::tests::fixture();
    a.provider = Provider::Codex;
    a.identity = Identity::Codex {
        user_id: None,
        account_id: "synthetic-ws".into(),
        email: "ws@example.invalid".into(),
    };
    a.id = a.identity.id();
    a.allow_credits = false;
    a.drain = false;
    a.reserve_5h = 0;
    a.reserve_7d = reserve_7d;
    a.token_meta.expires_at = Some(chrono::Utc::now() + chrono::Duration::days(1));
    relay
        .store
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
        .id
}

async fn pace_ws_fixture(reserve_7d: u8) -> (Pair, String) {
    use crate::accounts::Provider;
    let pair = pair_with_tracking(
        Duration::from_secs(60),
        false,
        PARSE_LIMIT,
        UPSTREAM_READ_TIMEOUT,
        true,
    )
    .await;
    let relay = pair.relay.as_ref().unwrap();
    let id = save_pace_ws_account(relay, reserve_7d);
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
    let now = chrono::Utc::now();
    for i in 0..4 {
        relay.observability.dashboard().observe_usage_forecast(
            &id,
            "7d",
            38. + i as f64,
            Some(now + chrono::Duration::hours(2)),
            now - chrono::Duration::minutes(40 - i * 10),
        );
    }
    relay
        .observability
        .observe_headers_snapshot(&id, Provider::Codex, &headers)
        .unwrap();
    (pair, id)
}

#[tokio::test]
async fn pace_ws_balance_keeps_raising_after_generic_tiers_and_interruptions() {
    use crate::config::{CodexPace, CodexPaceMode};
    use serde_json::json;

    let (pair, id) = pace_ws_fixture(0).await;
    let relay = pair.relay.as_ref().unwrap();
    let plan = CodexPace {
        mode: CodexPaceMode::Balance,
        until: chrono::Utc::now().timestamp() + 600,
        accounts: vec![id.clone()],
        ..Default::default()
    };
    let revision = relay.live_settings(None).unwrap().revision;
    let patch = serde_json::from_value(json!({"revision":revision, "codex_pace":plan})).unwrap();
    relay.live_settings(Some(&patch)).unwrap();
    relay.store.load(&id).unwrap();
    let mut context = n5b_inspection_context(&pair);
    context.account.clone_from(&id);
    let model = "gpt-6.3-astra";
    let original = Message::text(r#"{"type":"response.create","model":"gpt-6.3-astra"}"#);
    let fast = Message::text(
        r#"{"type":"response.create","model":"gpt-6.3-astra","service_tier":"priority"}"#,
    );
    let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
    let mut sink = Box::pin(futures_util::sink::unfold(
        tx,
        |tx, frame: Message| async move {
            tx.send(frame).unwrap();
            Ok::<_, std::io::Error>(tx)
        },
    ));
    // 같은 관측으로 연속 전송한다. 응답 취소나 연결 종료 뒤에도 계획을 다시 적용할 필요가 없다.
    for terminal in [
        json!({"type":"response.completed","response":{"id":"sent","service_tier":"default"}}),
        json!({"type":"response.done","response":{"id":"sent","status":"completed","service_tier":"auto"}}),
        json!({"type":"response.cancelled","response_id":"sent"}),
        json!({"type":"response.incomplete","response_id":"sent"}),
        Value::Null,
        json!({"type":"response.completed","response":{"id":"sent","service_tier":"priority"}}),
    ] {
        let leg = PhysicalLeg::new(&context);
        let (writer, success, _) = write_physical(
            sink,
            original.clone(),
            context.budget.reserve_message(original.len()),
            Delivered {
                bytes: original.len(),
                request: None,
                terminal: None,
                completed: false,
            },
            leg.clone(),
            Some(DispatchSnapshot::new(&context, None, Some(model.into()))),
        )
        .await;
        sink = writer;
        assert!(success);
        assert_eq!(frames.try_recv().unwrap(), fast);
        assert_eq!(context.budget.used(), 0);
        leg.observe_created(
            &json!({"type":"response.created","response":{"id":"sent"}}),
            &BTreeMap::new(),
        );
        if !terminal.is_null() {
            leg.terminal(&terminal, &BTreeMap::new());
        }
        drop(leg);
    }
}

#[tokio::test]
async fn pace_ws_rechecks_reserve_after_sink_wait_even_for_reviewer() {
    use crate::config::{CodexPace, CodexPaceMode};
    use crate::{account_runtime::HealthSignal, accounts::HealthReason};
    let model = "gpt-6.3-astra";
    let original = Message::text(r#"{"type":"response.create","model":"gpt-6.3-astra"}"#);
    // 주간 잔량 58%다. 고정 60%에서는 계획으로만 전송할 수 있고, 10%에서는
    // 주간 예약 자체가 통과하므로 5시간 한도를 따로 확인하지 않으면 시험이 실패한다.
    for (reviewer, change, floor) in [
        (true, "keep", 60),
        (true, "stop", 60),
        (false, "restore_policy", 60),
        (false, "model_403", 60),
        (true, "catalog_denial", 60),
        (false, "short_limit", 10),
        (true, "credit_guard", 10),
        (true, "below_guard", 10),
    ] {
        let (pair, id) = pace_ws_fixture(floor).await;
        let relay = pair.relay.as_ref().unwrap();
        let apply = |plan: CodexPace| {
            let revision = relay.live_settings(None).unwrap().revision;
            let patch = serde_json::from_value(serde_json::json!({
                "revision":revision, "codex_pace":plan
            }))
            .unwrap();
            relay.live_settings(Some(&patch)).unwrap();
        };
        assert_eq!(
            relay.dispatch_data_allowed(None, &id, Some(model)).await,
            floor < 58,
            "{change}"
        );
        let plan = CodexPace {
            mode: CodexPaceMode::Boost,
            until: chrono::Utc::now().timestamp() + 600,
            use_reserve: true,
            accounts: vec![id.clone()],
            ..Default::default()
        };
        apply(plan.clone());
        assert!(relay.dispatch_data_allowed(None, &id, Some(model)).await);
        let mut context = n5b_inspection_context(&pair);
        context.account.clone_from(&id);
        if reviewer {
            context
                .headers
                .insert("x-codex-guardian", "reviewer".parse().unwrap());
        }
        let leg = PhysicalLeg::new(&context);
        assert_eq!(leg.speed.is_none(), reviewer);
        let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let (release, blocked) = tokio::sync::oneshot::channel::<()>();
        let mut sink = Box::pin(futures_util::sink::unfold(
            (Some(blocked), tx),
            |(blocked, tx), frame: Message| async move {
                if let Some(blocked) = blocked {
                    blocked.await.unwrap();
                } else {
                    tx.send(frame).unwrap();
                }
                Ok::<_, std::io::Error>((None, tx))
            },
        ));
        sink.feed(Message::text("hold")).await.unwrap();
        let mut writer = write_physical(
            sink,
            original.clone(),
            context.budget.reserve_message(original.len()),
            Delivered {
                bytes: original.len(),
                request: Some(1),
                terminal: None,
                completed: false,
            },
            leg.clone(),
            Some(DispatchSnapshot::new(&context, None, Some(model.into()))),
        );
        assert!(futures_util::poll!(writer.as_mut()).is_pending());
        match change {
            "stop" => apply(CodexPace::default()),
            "restore_policy" => apply(CodexPace {
                use_reserve: false,
                ..plan
            }),
            "model_403" => {
                relay
                    .accounts
                    .transition(
                        &id,
                        HealthSignal::Cooling {
                            reason: HealthReason::Permission,
                            until: chrono::Utc::now() + chrono::Duration::hours(1),
                            scope: format!("model:{model}"),
                        },
                    )
                    .await
                    .unwrap();
                assert!(relay.reserve_dispatch_allowed(&id, Some("gpt-6.2-astra")));
            }
            "catalog_denial" => {
                relay.catalogs.deny_model(&id, model).unwrap();
                assert!(relay.reserve_dispatch_allowed(&id, Some("gpt-6.2-astra")));
            }
            "short_limit" | "credit_guard" | "below_guard" => {
                let used = match change {
                    "short_limit" => "100",
                    "credit_guard" => "99",
                    _ => "98",
                };
                let mut headers = HeaderMap::new();
                for (key, value) in [
                    ("x-codex-primary-used-percent", used),
                    ("x-codex-primary-window-minutes", "300"),
                    ("x-codex-primary-reset-after-seconds", "1800"),
                ] {
                    headers.insert(key, value.parse().unwrap());
                }
                if change != "short_limit" {
                    headers.insert("x-codex-credits-has-credits", "true".parse().unwrap());
                    headers.insert("x-codex-credits-balance", "55".parse().unwrap());
                }
                relay
                    .observability
                    .observe_headers_snapshot(&id, Codex, &headers)
                    .unwrap();
            }
            "keep" => {}
            _ => unreachable!(),
        }
        release.send(()).unwrap();
        let (_, sent, result) = writer.await;
        let allowed = matches!(change, "keep" | "below_guard");
        assert_eq!(sent, allowed, "{change}");
        if !allowed {
            assert_eq!(result.terminal, Some(DISPATCH_REVOKED));
            assert_eq!(result.bytes, 0);
            assert!(frames.try_recv().is_err());
            assert!(leg.sent.lock().unwrap().is_none());
        } else {
            assert_eq!(frames.try_recv().unwrap(), original);
        }
        assert_eq!(context.budget.used(), 0);
    }
}

#[tokio::test]
async fn pace_ws_live_boost_rewrites_only_approved_account_and_uses_original_after_release() {
    use crate::config::{CodexPace, CodexPaceMode};
    let (pair, id) = pace_ws_fixture(0).await;
    let relay = pair.relay.as_ref().unwrap();
    let original = Message::text(r#"{"type":"response.create","model":"gpt-6.3-astra"}"#);
    let budget = InflightBudget::new(4096);
    for scenario in [
        "boost",
        "retry-other",
        "mixed",
        "off",
        "global",
        "account",
        "resume_manual",
        "resume_global",
        "add_manual",
    ] {
        if matches!(scenario, "global" | "account") {
            relay.store.set_codex_speed_for_test(
                &id,
                "standard",
                chrono::Utc::now().timestamp() + 900,
            );
        }
        let enabled = scenario != "off";
        let plan = if enabled {
            CodexPace {
                mode: if scenario == "mixed" {
                    CodexPaceMode::Balance
                } else {
                    CodexPaceMode::Boost
                },
                until: chrono::Utc::now().timestamp() + 600,
                slow_fast: false,
                account_first: !matches!(scenario, "global" | "resume_manual"),
                after_goal: false,
                use_reserve: false,
                accounts: vec![id.clone()],
            }
        } else {
            CodexPace::default()
        };
        let revision = relay.live_settings(None).unwrap().revision;
        let patch =
            serde_json::from_value(serde_json::json!({"revision":revision,"codex_pace":plan}))
                .unwrap();
        if scenario != "retry-other" {
            relay.live_settings(Some(&patch)).unwrap();
        }
        relay.store.load(&id).unwrap();
        let original = if matches!(scenario, "account" | "resume_manual" | "add_manual") {
            Message::text(
                r#"{"type":"response.create","model":"gpt-6.3-astra","service_tier":"priority"}"#,
            )
        } else {
            original.clone()
        };
        let destination = if scenario == "retry-other" {
            "cx-abc123"
        } else {
            id.as_str()
        };
        let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let (release, blocked) = tokio::sync::oneshot::channel::<()>();
        let mut sink = Box::pin(futures_util::sink::unfold(
            (Some(blocked), tx),
            |(blocked, tx), frame: Message| async move {
                if let Some(blocked) = blocked {
                    blocked.await.unwrap();
                } else {
                    tx.send(frame).unwrap();
                }
                Ok::<_, std::io::Error>((None, tx))
            },
        ));
        sink.feed(Message::text("hold")).await.unwrap();
        let mut writer = write_physical(
            sink,
            original.clone(),
            budget.reserve_message(original.len()),
            Delivered {
                bytes: original.len(),
                request: None,
                terminal: None,
                completed: false,
            },
            Arc::new(PhysicalLeg {
                witness: Leg::new(destination),
                sent: Default::default(),
                relay: Some(relay.clone()),
                speed: Some(SpeedSource {
                    store: relay.store.clone(),
                    budget: budget.clone(),
                }),
            }),
            Some(DispatchSnapshot {
                account: destination.into(),
                key: None,
                model: Some("gpt-6.3-astra".into()),
                pin: None,
                owner: None,
                deadline: None,
            }),
        );
        assert!(futures_util::poll!(writer.as_mut()).is_pending());
        if scenario == "mixed" {
            // HTTP 전송 뒤에도 목표에 크게 못 미치므로 대기하던 WS도 가속한다.
            use crate::relay::tier_http::{Encoding, dispatch, prepare};
            assert!(budget.used() > original.len());
            let proposal = relay
                .pace_proposal(&id, Some("gpt-6.3-astra"))
                .await
                .unwrap();
            let (raw, ready) = prepare(
                reqwest::Body::from("{}"),
                Encoding::Plain,
                proposal.tier,
                relay.budget.clone(),
            )
            .await;
            let tier = relay.commit_pace(&id, &proposal, ready.as_ref().unwrap().original);
            let sent = dispatch(raw, ready, tier, &mut axum::http::HeaderMap::new()).unwrap();
            let bytes = axum::body::to_bytes(axum::body::Body::new(sent), 4096)
                .await
                .unwrap();
            assert_eq!(bytes, r#"{"service_tier":"priority"}"#);
        }
        if scenario == "resume_manual" {
            relay.store.initialize_codex_pace(&CodexPace::default());
        }
        if matches!(scenario, "resume_global" | "add_manual") {
            let revision = relay.live_settings(None).unwrap().revision;
            let speed = (scenario == "add_manual").then(|| {
                serde_json::json!({
                    "mode":"standard","until":chrono::Utc::now().timestamp()+900
                })
            });
            let patch = serde_json::from_value(serde_json::json!({
                "revision":revision, "codex_speed":{(id.clone()):speed}
            }))
            .unwrap();
            relay.live_settings(Some(&patch)).unwrap();
        }
        release.send(()).unwrap();
        let (_, sent, _) = writer.await;
        assert!(sent);
        let wire = frames.try_recv().unwrap();
        if matches!(scenario, "account" | "resume_manual" | "add_manual") {
            assert_eq!(
                wire,
                Message::text(r#"{"type":"response.create","model":"gpt-6.3-astra"}"#)
            );
        } else if matches!(scenario, "boost" | "mixed" | "global" | "resume_global") {
            assert_eq!(
                wire,
                Message::text(
                    r#"{"type":"response.create","model":"gpt-6.3-astra","service_tier":"priority"}"#
                )
            );
        } else {
            assert_eq!(wire, original);
        }
        assert_eq!(budget.used(), 0);
    }
}

async fn waiting_pair(ua: &'static str, read_ms: u64) -> Pair {
    let mut pair = pair_with_pump_timer_probe(
        Duration::from_secs(10),
        false,
        PARSE_LIMIT,
        Duration::from_millis(read_ms),
        false,
        None,
        PumpOptions {
            short_wait_ua: Some(ua),
            ..Default::default()
        },
    )
    .await;
    let create = Message::text(r#"{"type":"response.create","model":"synthetic-model"}"#);
    pair.client.send(create.clone()).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, create);
    pair
}

async fn relay_event(pair: &mut Pair, kind: &str) -> usize {
    let msg = Message::text(
        serde_json::json!({"type":kind, "response":{"id":"resp_synthetic"}}).to_string(),
    );
    pair.peer.send(msg.clone()).await.unwrap();
    assert_eq!(next(&mut pair.client).await, msg);
    msg.len()
}

#[tokio::test]
async fn quiet_codex_response_waits_without_replaying_or_charging_notice_bytes() {
    assert_eq!(wait::INTERVAL, Duration::from_secs(240));
    let mut pair = waiting_pair("codex_exec/0.179.0", 5000).await;
    let quiet = Duration::from_millis(160);
    assert!(
        tokio::time::timeout(quiet, pair.client.next())
            .await
            .is_err()
    );
    let mut bytes = relay_event(&mut pair, "response.created").await;
    for _ in 0..4 {
        assert_eq!(next(&mut pair.client).await, Message::text(wait::NOTICE));
    }
    bytes += relay_event(&mut pair, "response.output_text.delta").await;
    assert_eq!(next(&mut pair.client).await, Message::text(wait::NOTICE));
    bytes += relay_event(&mut pair, "response.completed").await;
    assert!(
        tokio::time::timeout(quiet, pair.client.next())
            .await
            .is_err()
    );
    assert!(tokio::time::timeout(quiet, pair.peer.next()).await.is_err());
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["attempts"], 1);
    assert_eq!(rows[0]["outcome"], "ok");
    assert_eq!(rows[0]["bytes_out"], bytes);
}

#[tokio::test]
async fn waiting_does_not_renew_upstream_deadline() {
    let mut pair = waiting_pair("codex-tui/0.179.0", 550).await;
    // 실제 소켓을 쓰되 운영체제 스케줄링 지연을 응답 기한에 더하지 않는다.
    // yield_now로 I/O를 처리하는 동안 가상 시계의 자동 전진을 막는다.
    tokio::time::pause();
    let wall = std::time::Instant::now();
    tokio::select! {
        () = async {
            relay_event(&mut pair, "response.created").await;
            for _ in 0..5 {
                tokio::time::advance(Duration::from_millis(105)).await;
                assert_eq!(next(&mut pair.client).await, Message::text(wait::NOTICE));
            }
            // 525 ms에 마지막 알림이 전송돼도 최초 550 ms 기한에서 닫혀야 한다.
            tokio::time::advance(Duration::from_millis(27)).await;
            assert!(matches!(
                next(&mut pair.client).await,
                Message::Close(Some(frame)) if frame.code == 1001.into()
            ));
        } => {}
        () = async {
            loop {
                assert!(wall.elapsed() < Duration::from_secs(10), "socket did not make progress");
                tokio::task::yield_now().await;
            }
        } => unreachable!(),
    }
    tokio::time::resume();
    assert_eq!(requests(&pair, 1).await[0]["outcome"], "upstream_error");
    assert!(
        records(&pair)
            .iter()
            .any(|row| row["reason"] == "upstream_read_timeout")
    );
}

#[tokio::test]
async fn quiet_other_clients_remain_transparent() {
    let mut pair = waiting_pair("other/0.179.0", 5000).await;
    relay_event(&mut pair, "response.created").await;
    assert!(
        tokio::time::timeout(Duration::from_millis(280), pair.client.next())
            .await
            .is_err()
    );
    relay_event(&mut pair, "response.completed").await;
    assert_eq!(requests(&pair, 1).await[0]["outcome"], "ok");
}

#[tokio::test]
async fn waiting_deadline_does_not_cross_turns_or_hide_cancel() {
    let mut pair = waiting_pair("codex_exec/0.179.0", 5000).await;
    relay_event(&mut pair, "response.created").await;
    let create = Message::text(r#"{"type":"response.create","model":"synthetic-model"}"#);
    pair.client.send(create.clone()).await.unwrap();
    assert_eq!(next(&mut pair.peer).await, create);
    assert!(
        tokio::time::timeout(Duration::from_millis(260), pair.client.next())
            .await
            .is_err()
    );
    pair.client.close(None).await.unwrap();
    let rows = requests(&pair, 2).await;
    assert!(
        rows.iter()
            .all(|r| r["outcome"] == "client_drop" && r["attempts"] == 1)
    );
}

#[tokio::test]
async fn waiting_sample_reports_read_and_flush_without_identifiers() {
    let pair = pair(Duration::from_secs(100), false, PARSE_LIMIT).await;
    let first = Instant::now() - Duration::from_secs(40);
    let mut sample = wait::Wait::new(&pair.obs, first);
    sample.read(first, "response.created");
    sample.written(first + Duration::from_millis(1), wait::INTERVAL);
    sample.read(
        first + Duration::from_secs(35),
        "response.output_text.delta",
    );
    sample.written(first + Duration::from_millis(35008), wait::INTERVAL);
    drop(sample);
    let rows = records(&pair);
    let row = rows.iter().find(|r| r["event"] == "ws_timing").unwrap();
    assert_eq!(row["flushed"], 2);
    assert_eq!(row["response_events"], 2);
    assert_eq!(row["max_read_gap_ms"], 35000);
    assert_eq!(row["first_output_ms"], 35000);
    assert_eq!(row["max_read_to_flush_ms"], 8);
    assert_eq!(row["wait_notices"], 0);
    assert_eq!(row.as_object().unwrap().len(), 11);
    for k in ["account", "session", "req", "connection", "body"] {
        assert!(row.get(k).is_none());
    }
}

#[tokio::test]
async fn upstream_ping_keeps_the_leg_alive_across_the_third_wait_notice() {
    let mut pair = waiting_pair("codex_exec/0.179.0", 550).await;
    relay_event(&mut pair, "response.created").await;
    for _ in 0..3 {
        assert_eq!(next(&mut pair.client).await, Message::text(wait::NOTICE));
    }
    let ping = bytes::Bytes::from_static(b"server");
    pair.peer.send(Message::Ping(ping.clone())).await.unwrap();
    assert_eq!(next(&mut pair.client).await, Message::Ping(ping.clone()));
    assert_eq!(next(&mut pair.peer).await, Message::Pong(ping));
    // 최초 응답부터 600ms가 지나도 서버 Ping 덕분에 550ms 읽기 기한 안이다.
    for _ in 0..3 {
        assert_eq!(next(&mut pair.client).await, Message::text(wait::NOTICE));
    }
    relay_event(&mut pair, "response.completed").await;
    let rows = requests(&pair, 1).await;
    assert_eq!(rows[0]["outcome"], "ok");
    assert_eq!(rows[0]["attempts"], 1);
}

#[tokio::test]
async fn waiting_has_a_fixed_horizon_even_if_ping_never_stops() {
    let pair = pair(Duration::from_secs(10), false, PARSE_LIMIT).await;
    let start = Instant::now();
    let mut state = wait::Wait::new(&pair.obs, start);
    state.read(start, "response.created");
    state.written(start, wait::INTERVAL);
    for n in 1..=14 {
        let at = start + Duration::from_secs(240 * n);
        assert_eq!(state.deadline(), Some(at));
        state.notified(at, wait::INTERVAL);
    }
    assert_eq!(wait::HORIZON, Duration::from_secs(3600));
    assert_eq!(state.deadline(), None);
}
