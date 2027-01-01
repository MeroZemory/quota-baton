//! The page's requests against a loopback stand-in for the core. No provider,
//! no real profile, no window.
use super::*;
use crate::client::r18_account_fixture::{account, measuring_forecast};
use crate::dashboard_fixtures;
use axum::{Router, body::Bytes, extract::State, http::Uri, response::IntoResponse};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const TOKEN: &str = "synthetic-admin-token-of-the-app-tests";

#[derive(Default)]
struct Recorder {
    changed: AtomicUsize,
    closed: AtomicBool,
    dirty: AtomicBool,
    opened: Mutex<Vec<String>>,
    tray: Mutex<Vec<TrayRequest>>,
    no_tray: AtomicBool,
}
impl Shell for Recorder {
    fn settings_changed(&self, _: bool) {
        self.changed.fetch_add(1, Ordering::SeqCst);
    }
    fn open_tray(&self, request: TrayRequest) -> bool {
        locked(&self.tray).push(request);
        !self.no_tray.load(Ordering::SeqCst)
    }
    fn open_url(&self, url: &str) -> bool {
        locked(&self.opened).push(url.to_owned());
        true
    }
    fn unsaved(&self, dirty: bool) {
        self.dirty.store(dirty, Ordering::SeqCst);
    }
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;
type Replies = Arc<Mutex<BTreeMap<String, (u16, Value)>>>;

struct Core {
    _root: tempfile::TempDir,
    log: Log,
    replies: Replies,
    shell: Arc<Recorder>,
    host: Host,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Core {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn settings(revision: &str) -> Value {
    json!({"revision": revision, "theme": "dark", "language": "ko", "limit_layout": "side",
        "limit_text": "above", "burst_new_sessions": 4, "spread_threshold": 3,
        "gate_weekly_pct": 97.0, "gate_weekly_pct_max": 100.0, "accounts": {}, "runtime": null})
}

fn accounts_json() -> Value {
    let make = |id: &str, provider: &str| account(id, provider, measuring_forecast());
    let mut limited = make("cx-00000a", "codex");
    limited["windows"] = json!([
        {"name": "5h", "used_pct": 80.0, "reset_at": null, "observed_at": null, "status": null}
    ]);
    json!([
        make("cl-00000a", "claude"),
        limited,
        make("cx-00000b", "codex")
    ])
}

impl Core {
    async fn start() -> Self {
        async fn answer(
            State((log, replies)): State<(Log, Replies)>,
            method: axum::http::Method,
            uri: Uri,
            headers: axum::http::HeaderMap,
            body: Bytes,
        ) -> axum::response::Response {
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
            let key = format!("{method} {uri}");
            if method != axum::http::Method::GET {
                let sent = serde_json::from_slice(&body).unwrap_or(Value::Null);
                locked(&log).push((key.clone(), sent));
            }
            let reply = locked(&replies).get(&key).cloned();
            let (status, value) = reply.unwrap_or((404, json!({"error": {"message": "secret"}})));
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                axum::Json(value),
            )
                .into_response()
        }
        let log = Log::default();
        let replies = Replies::default();
        let app = Router::new()
            .fallback(answer)
            .with_state((log.clone(), replies.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        // Key storage refuses a home that other users of the PC can read.
        let home = root.path().join("home");
        qb_core::create_private_directory_new(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!("[server]\nadmin_port = {port}\n[ui]\nlanguage = \"en\"\n[tray]\ntheme = \"light\"\n"),
        )
        .unwrap();
        std::fs::write(home.join("admin.token"), TOKEN).unwrap();
        let shell = Arc::new(Recorder::default());
        let host = Host::new(home, Some(Route::account("cx-00000a")), shell.clone());
        let core = Self {
            _root: root,
            log,
            replies,
            shell,
            host,
            server,
        };
        core.on("GET /admin/v1/settings", 200, settings("r1"));
        core.on(
            "GET /admin/v1/state",
            200,
            json!({"pools": {}, "warnings": [], "draining": false, "capabilities": null,
                "accounts": accounts_json(), "inflight": {"requests": 0, "bytes": 0},
                "memory": {"private_bytes": 0}, "bindings": {"count": 0}, "data_port": 1, "version": "synthetic"}),
        );
        core.on(
            "GET /admin/v1/sessions?range=all",
            200,
            json!({"move_cost": null, "now": Utc::now(), "active_window_secs": 60,
                "sessions": [], "truncated": false}),
        );
        core.on(
            "GET /admin/v1/reset-credits/automation",
            200,
            json!({"revision": 7, "accounts": [], "events": [], "warning": null, "blocked_until": null}),
        );
        core.on(
            "GET /admin/v1/usage-history?hours=48",
            200,
            json!({"accounts": [], "truncated": false}),
        );
        core
    }
    fn on(&self, request: &str, status: u16, body: Value) {
        locked(&self.replies).insert(request.into(), (status, body));
    }
    async fn ask(&self, body: Value) -> Value {
        self.host.api(body.to_string().into_bytes()).await
    }
    /// Changes the stand-in core received since the last call.
    fn sent(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *locked(&self.log))
    }
}

fn error(reply: &Value) -> &str {
    assert_eq!(reply["ok"], false, "{reply}");
    reply["error"].as_str().unwrap()
}

#[test]
fn routes_name_a_screen_and_plain_ids_only() {
    for route in [
        Route::dashboard(),
        Route::account("cl-00000a"),
        Route::key("key-1"),
        Route::add_key(),
        Route::conversation("0123456789ab"),
        Route::relogin("cx-00000a"),
        Route::Usage {},
        Route::Settings {
            section: Some(Section::Placement),
        },
        Route::Settings {
            section: Some(Section::Pace),
        },
    ] {
        assert_eq!(Route::parse(&route.to_string()), Some(route));
    }
    for text in [
        "",
        "accounts",
        r#"{"page":"admin"}"#,
        r#"{"page":"accounts","account":"../x"}"#,
        r#"{"page":"accounts","account":"a","key":"b"}"#,
        r#"{"page":"accounts","url":"https://example.invalid"}"#,
        r#"{"page":"conversations","conversation":"a b"}"#,
        r#"{"page":"accounts","add":"relogin"}"#,
        r#"{"page":"accounts","add":"key","provider":"claude"}"#,
        r#"{"page":"accounts","account":"cx-00000a","add":"key"}"#,
        r#"{"page":"accounts","account":"cx-00000a","key":"ck-00000a"}"#,
    ] {
        assert_eq!(Route::parse(text), None, "{text}");
    }
    assert_eq!(
        Route::parse(&format!("{{\"page\":\"usage\"}}{}", " ".repeat(512))),
        None
    );
}

#[test]
fn requests_with_anything_unexpected_are_refused() {
    let ok = |v: Value| ops::decode(v.to_string().as_bytes()).is_ok();
    assert!(ok(json!({"op": "read"})));
    assert!(ok(
        json!({"op": "read", "args": {}, "revision": "r", "paid_revision": null})
    ));
    assert!(ok(
        json!({"op": "display", "args": {"theme": "dark"}, "revision": "r"})
    ));
    for bad in [
        json!([]),
        json!({"op": "shell"}),
        json!({"op": "read", "extra": 1}),
        json!({"op": "read", "args": {"path": "x"}}),
        json!({"op": "display"}),
        json!({"op": "display", "args": {"theme": "dark", "admin_token": "x"}}),
        json!({"op": "account", "args": {"id": "a", "operation": "explode"}}),
        json!({"op": "login_start", "args": {"provider": "codex", "method": "browser", "url": "https://x"}}),
        json!({"op": "open_file", "args": {"which": "C:/Windows"}}),
    ] {
        assert!(!ok(bad.clone()), "{bad}");
    }
}

#[tokio::test]
async fn connect_gives_the_state_and_the_route_once_without_the_token() {
    let core = Core::start().await;
    core.host
        .client()
        .unwrap()
        .snapshot()
        .await
        .expect("the stand-in state has the core's shape");
    let reply = core.ask(json!({"op": "connect"})).await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply.get("lost"), None);
    assert_eq!(
        reply["route"],
        json!({"page": "accounts", "account": "cx-00000a"})
    );
    let state = &reply["state"];
    assert_eq!(state["revision"], "r1");
    assert_eq!(state["language"], "ko");
    assert_eq!(state["version"], qb_core::BUILD_VERSION);
    assert_eq!(state["core_version"], "synthetic");
    assert_eq!(state["settings"]["limit_layout"], "side");
    let ids: Vec<_> = state["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["cl-00000a", "cx-00000a", "cx-00000b"]);
    assert_eq!(state["accounts"][1]["windows"][0]["remaining_pct"], 20);
    assert_eq!(
        state["accounts"][1]["name"]["email"],
        "cx-00000a@example.invalid"
    );
    assert!(state["data_at"].is_string());
    assert!(!reply.to_string().contains(TOKEN));
    assert_eq!(core.ask(json!({"op": "route"})).await["route"], Value::Null);
    core.host.go(Route::settings());
    assert_eq!(
        core.ask(json!({"op": "route"})).await["route"]["page"],
        "settings"
    );
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn pace_reserve_keeps_editor_values_and_projects_effective_windows() {
    let core = Core::start().await;
    let mut source = locked(&core.replies)["GET /admin/v1/state"].1.clone();
    let row = &mut source["accounts"][1];
    row["reserve_5h"] = json!(40);
    row["reserve_7d"] = json!(100);
    row["reserve_status"] = json!({
        "pace_uses_reserve":true,"pace_reserve_until":4_000_000_000_i64,"inflight":0
    });
    row["windows"] = json!([
        {"name":"5h","used_pct":80.0,"reset_at":null,"observed_at":null,"status":null},
        {"name":"7d","used_pct":20.0,"reset_at":null,"observed_at":null,"status":null}
    ]);
    core.on("GET /admin/v1/state", 200, source);
    let reply = core.ask(json!({"op":"connect"})).await;
    assert!(reply["state"]["data_at"].is_string(), "{reply}");
    let row = &reply["state"]["accounts"][1];
    assert_eq!(row["pace_uses_reserve"], true);
    assert_eq!(row["pace_reserve_until"], 4_000_000_000_i64);
    assert_eq!(row["reserve_5h"], 40);
    assert_eq!(row["reserve_7d"], 100);
    assert_eq!(row["windows"][0]["reserve_pct"], 0);
    assert_eq!(row["windows"][1]["reserve_pct"], 100);
}

#[tokio::test]
async fn expired_reserve_permission_does_not_hide_saved_floor() {
    let core = Core::start().await;
    let mut source = locked(&core.replies)["GET /admin/v1/state"].1.clone();
    let row = &mut source["accounts"][1];
    row["reserve_7d"] = json!(40);
    row["reserve_status"] = json!({
        "pace_uses_reserve":true,"pace_reserve_until":1,"inflight":0
    });
    row["windows"] = json!([
        {"name":"7d","used_pct":80.0,"reset_at":null,"observed_at":null,"status":null}
    ]);
    core.on("GET /admin/v1/state", 200, source);
    let reply = core.ask(json!({"op":"connect"})).await;
    assert!(reply["state"]["data_at"].is_string(), "{reply}");
    let row = &reply["state"]["accounts"][1];
    assert_eq!(row["pace_uses_reserve"], false);
    assert!(row["pace_reserve_until"].is_null());
    assert_eq!(row["windows"][0]["reserve_pct"], 40);
}

#[tokio::test]
async fn reserve_decisions_survive_admin_and_presentation_without_rounding_or_cross_window_leak() {
    let core = Core::start().await;
    let mut accounts = accounts_json();
    let row = &mut accounts[1];
    row["reserve_5h"] = json!(30);
    row["reserve_7d"] = json!(15);
    row["reserve_blocked"] = json!(true);
    row["pool_eligible"] = json!(false);
    row["active_sessions"] = json!(7);
    row["windows"] = json!([
        {"name":"1440m","used_pct":72.0,"reset_at":null,"observed_at":null,"status":null},
        {"name":"7d","used_pct":99.6,"reset_at":null,"observed_at":null,"status":null}
    ]);
    row["reserve_status"] = json!({
        "short":{"flexible":true,"cause":"crossed","new_allowed":true,"assigned_allowed":true},
        "weekly":{"flexible":false,"cause":"crossed","new_allowed":false,"assigned_allowed":false},
        "inflight":2
    });
    let mut state = locked(&core.replies)["GET /admin/v1/state"].1.clone();
    state["accounts"] = accounts;
    core.on("GET /admin/v1/state", 200, state);
    let reply = core.ask(json!({"op":"connect"})).await;
    assert_eq!(reply["ok"], true);
    let accounts = &reply["state"]["accounts"];
    let a = &accounts[1];
    assert!(accounts[0]["reserve_status"].is_null());
    assert_eq!(a["reserve_status"]["inflight"], 2);
    assert_eq!(a["reserve_status"]["new_allowed"], false);
    assert_eq!(a["reserve_status"]["assigned_allowed"], false);
    assert_eq!(a["reserve_status"]["short"]["new_allowed"], true);
    assert_eq!(a["windows"][0]["reserve_field"], "5h");
    assert_eq!(a["windows"][0]["limited"], Value::Null);
    assert_eq!(a["windows"][1]["limited"], "reserve");
    assert_eq!(a["windows"][1]["below_one_pct"], true);
    assert_eq!(a["state"], "reserve");
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn a_missing_core_still_opens_in_the_saved_language_and_theme() {
    let core = Core::start().await;
    std::fs::remove_file(core.host.home.join("admin.token")).unwrap();
    let reply = core.ask(json!({"op": "connect"})).await;
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["lost"], "core_unavailable");
    assert_eq!(reply["state"]["language"], "en");
    assert_eq!(reply["state"]["theme"], "light");
    assert_eq!(reply["state"]["data_at"], Value::Null);
    assert_eq!(
        error(&core.ask(json!({"op": "read"})).await),
        "core_unavailable"
    );
}

#[tokio::test]
async fn settings_are_saved_with_the_pages_revision_and_the_tray_is_told() {
    let core = Core::start().await;
    core.on("PATCH /admin/v1/settings", 200, json!({}));
    let reply = core
        .ask(json!({"op": "placement", "revision": "r1", "args": {"spread_threshold": 5}}))
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["state"]["revision"], "r1");
    assert_eq!(
        core.sent(),
        [(
            "PATCH /admin/v1/settings".into(),
            json!({"revision": "r1", "spread_threshold": 5})
        )]
    );
    assert_eq!(core.shell.changed.load(Ordering::SeqCst), 1);
    // Without a revision nothing is sent.
    let bare = core
        .ask(json!({"op": "placement", "args": {"spread_threshold": 5}}))
        .await;
    assert_eq!(error(&bare), "invalid");
    assert!(core.sent().is_empty());
    core.on(
        "PATCH /admin/v1/settings",
        409,
        json!({"error": {"message": "secret"}}),
    );
    let stale = core
        .ask(json!({"op": "display", "revision": "old", "args": {"theme": "dark"}}))
        .await;
    assert_eq!(error(&stale), "conflict");
    assert!(!stale.to_string().contains("secret"));
    assert_eq!(core.shell.changed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reserves_and_switches_check_the_account_and_the_revision_first() {
    let core = Core::start().await;
    core.on("PATCH /admin/v1/accounts/cx-00000a", 200, json!({}));
    let reserve = |id: &str, revision: &str, five: u32| json!({"op": "reserve", "revision": revision, "args": {"id": id, "reserve_5h": five, "reserve_7d": 15}});
    assert_eq!(
        error(&core.ask(reserve("cx-00000a", "old", 30)).await),
        "conflict"
    );
    assert_eq!(
        error(&core.ask(reserve("cx-ffffff", "r1", 30)).await),
        "account_not_found"
    );
    assert_eq!(
        error(&core.ask(reserve("../settings", "r1", 30)).await),
        "invalid"
    );
    assert_eq!(
        error(&core.ask(reserve("cx-00000a", "r1", 101)).await),
        "invalid"
    );
    assert!(core.sent().is_empty());
    assert_eq!(core.ask(reserve("cx-00000a", "r1", 30)).await["ok"], true);
    assert_eq!(
        core.sent()[0].1,
        json!({"revision": "r1", "reserve_5h": 30, "reserve_7d": 15})
    );
    let disable = json!({"op": "account", "revision": "old", "args": {"id": "cx-00000a", "operation": "disable"}});
    assert_eq!(error(&core.ask(disable).await), "conflict");
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn paid_use_needs_consent_and_turning_it_off_never_does() {
    let core = Core::start().await;
    core.on("PATCH /admin/v1/accounts/cx-00000a", 200, json!({}));
    let on = |accept: bool| json!({"op": "account", "revision": "r1", "args": {"id": "cx-00000a", "operation": "credits_on", "accept_paid": accept}});
    assert_eq!(error(&core.ask(on(false)).await), "consent_required");
    let delete = json!({"op": "account_delete", "args": {"id": "cx-00000a", "confirm": false}});
    assert_eq!(error(&core.ask(delete).await), "consent_required");
    assert!(core.sent().is_empty());
    core.ask(on(true)).await;
    assert_eq!(
        core.sent()[0].1,
        json!({"revision": "r1", "allow_credits": true})
    );
    core.ask(json!({"op": "account", "revision": "very-old", "args": {"id": "cx-00000a", "operation": "credits_off"}}))
        .await;
    assert_eq!(core.sent()[0].1["allow_credits"], false);
}

#[tokio::test]
async fn an_unusable_answer_to_a_change_is_unknown_and_never_repeated() {
    let core = Core::start().await;
    // The stand-in accepts the change, then the connection dies before an answer.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = silent.accept().unwrap();
        let mut byte = [0; 1024];
        let _ = std::io::Read::read(&mut stream, &mut byte);
    });
    let client = AdminClient::new(port, TOKEN).unwrap();
    let request = ops::decode(
        json!({"op": "display", "revision": "r1", "args": {"theme": "dark"}})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let failure = ops::settings(&client, &request.op, Some("r1"))
        .await
        .unwrap_err();
    worker.join().unwrap();
    assert!(failure.unknown);
    assert_eq!(failure.json()["error"], "unknown_result");
    drop(core);
}

fn inventory(count: u64) -> Value {
    let now = Utc::now().to_rfc3339();
    let grants: Vec<_> = (0..count)
        .map(|i| json!({"id": format!("grant-{i}"), "expires_at": {"type": "at", "at": Utc::now() + chrono::Duration::days(3)},
            "status": "available", "reset_type": "codex_rate_limits"}))
        .collect();
    json!({"state": "fresh", "observed_at": now, "available_count": count, "grants": grants,
        "refusal": if count == 0 { json!("no_credits") } else { Value::Null }})
}

#[tokio::test]
async fn one_reset_credit_needs_its_preview_the_phrase_and_goes_out_once() {
    let core = Core::start().await;
    let path = "/admin/v1/accounts/cx-00000a/reset-credits";
    let stock = inventory(1);
    core.on(&format!("POST {path}/refresh"), 200, stock.clone());
    core.on(
        &format!("POST {path}/preview"),
        200,
        json!({"account": "cx-00000a", "label": "", "email": "a@example.invalid",
            "preview_token": "the-cores-own-token", "expires_at": Utc::now() + chrono::Duration::seconds(60),
            "grant": stock["grants"][0], "inventory": stock, "effect": "eligible_codex_limits"}),
    );
    core.on(
        &format!("POST {path}/commit"),
        200,
        json!({"account": "cx-00000a", "outcome": "reset", "inventory": inventory(0), "refresh_failed": false}),
    );
    let using = |token: &str, phrase: &str| json!({"op": "reset_use", "args": {"id": "cx-00000a", "preview_token": token, "phrase": phrase}});
    assert_eq!(
        error(&core.ask(using("1", "동의합니다")).await),
        "preview_expired"
    );
    let shown = core
        .ask(json!({"op": "reset_preview", "args": {"id": "cx-00000a"}}))
        .await;
    assert_eq!(shown["ok"], true, "{shown}");
    assert!(!shown.to_string().contains("the-cores-own-token"));
    let token = shown["preview"]["token"].as_str().unwrap().to_owned();
    core.sent();
    assert_eq!(error(&core.ask(using(&token, "네")).await), "phrase");
    assert_eq!(
        error(&core.ask(using("999", "동의합니다")).await),
        "preview_expired"
    );
    assert!(core.sent().is_empty());
    let used = core.ask(using(&token, "동의합니다")).await;
    assert_eq!(used["ok"], true, "{used}");
    assert_eq!(used["result"]["outcome"], "reset");
    let sent = core.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].1,
        json!({"preview_token": "the-cores-own-token", "confirm": true})
    );
    assert_eq!(
        error(&core.ask(using(&token, "동의합니다")).await),
        "preview_expired"
    );
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn an_unknown_reset_result_blocks_the_next_use() {
    let core = Core::start().await;
    let path = "/admin/v1/accounts/cx-00000a/reset-credits";
    let stock = inventory(1);
    core.on(&format!("POST {path}/refresh"), 200, stock.clone());
    core.on(
        &format!("POST {path}/preview"),
        200,
        json!({"account": "cx-00000a", "label": "", "email": "a@example.invalid",
            "preview_token": "t", "expires_at": Utc::now() + chrono::Duration::seconds(60),
            "grant": stock["grants"][0], "inventory": stock, "effect": "eligible_codex_limits"}),
    );
    core.on(&format!("POST {path}/commit"), 500, json!({}));
    let shown = core
        .ask(json!({"op": "reset_preview", "args": {"id": "cx-00000a"}}))
        .await;
    let token = shown["preview"]["token"].clone();
    let use_it = json!({"op": "reset_use", "args": {"id": "cx-00000a", "preview_token": token, "phrase": "I agree"}});
    let reply = core.ask(use_it.clone()).await;
    assert_eq!(error(&reply), "reset_unknown");
    assert_eq!(reply["state"]["accounts"][1]["reset"]["unknown"], true);
    core.sent();
    assert_eq!(error(&core.ask(use_it).await), "reset_unknown");
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn automatic_resets_need_the_phrase_to_start_and_nothing_to_stop() {
    let core = Core::start().await;
    core.on(
        "POST /admin/v1/reset-credits/automation",
        200,
        json!({"revision": 8, "accounts": [], "events": [], "warning": null, "blocked_until": null}),
    );
    let enable = |phrase: Value| json!({"op": "reset_auto", "args": {"action": "enable", "id": "cx-00000a", "binding": "b", "auto_revision": 7, "phrase": phrase}});
    assert_eq!(error(&core.ask(enable(Value::Null)).await), "phrase");
    assert!(core.sent().is_empty());
    assert_eq!(core.ask(enable(json!("동의합니다"))).await["ok"], true);
    assert_eq!(core.sent()[0].1["revision"], 7);
    assert_eq!(
        core.ask(json!({"op": "reset_auto", "args": {"action": "stop_all"}}))
            .await["ok"],
        true
    );
    assert_eq!(
        core.sent()[0].1,
        json!({"revision": 7, "action": {"type": "stop_all"}})
    );
}

#[tokio::test]
async fn a_key_is_stored_without_echo_and_not_enabled_without_consent() {
    let core = Core::start().await;
    let secret = format!("sk-ant-api03-{}", "a".repeat(95));
    let state = core.ask(json!({"op": "read"})).await;
    let revision = state["state"]["paid_revision"].clone();
    assert!(revision.is_string(), "{state}");
    let add = |enable: bool, revision: &Value| {
        json!({"op": "key_add", "paid_revision": revision, "args": {"label": "work", "secret": secret,
            "caps": {"daily": 1000000, "total": null, "expires_at": null}, "enable": enable, "accept_paid": false}})
    };
    assert_eq!(
        error(&core.ask(add(true, &revision)).await),
        "consent_required"
    );
    let saved = core.ask(add(false, &revision)).await;
    assert_eq!(saved["ok"], true, "{saved}");
    assert!(!saved.to_string().contains(&secret));
    let key = &saved["state"]["keys"][0];
    assert_eq!(
        (&key["label"], &key["enabled"]),
        (&json!("work"), &json!(false))
    );
    let again = core.ask(add(false, &saved["state"]["paid_revision"])).await;
    assert_eq!(error(&again), "duplicate");
    assert!(
        core.sent().is_empty(),
        "keys never pass through the core's API"
    );
}

#[tokio::test]
async fn only_a_trusted_sign_in_address_of_this_window_is_opened() {
    let core = Core::start().await;
    core.on(
        "POST /admin/v1/login/start",
        200,
        json!({"login_id": "login-1", "auth_url": "https://evil.example.invalid/authorize"}),
    );
    let reply = core
        .ask(json!({"op": "login_start", "args": {"provider": "claude", "method": "browser"}}))
        .await;
    assert_ne!(reply["ok"], true, "{reply}");
    let open = core
        .ask(json!({"op": "login_open", "args": {"id": "login-1"}}))
        .await;
    assert_eq!(error(&open), "expired");
    assert!(locked(&core.shell.opened).is_empty());
}

#[tokio::test]
async fn the_pages_other_requests_reach_the_shell_only() {
    let core = Core::start().await;
    core.ask(json!({"op": "ui", "args": {"dirty": true}})).await;
    assert!(core.shell.dirty.load(Ordering::SeqCst) && !core.shell.closed.load(Ordering::SeqCst));
    core.ask(json!({"op": "open_file", "args": {"which": "logs"}}))
        .await;
    core.ask(json!({"op": "open_tray", "args": {"which": "takeover"}}))
        .await;
    assert_eq!(
        *locked(&core.shell.tray),
        [TrayRequest::OpenLogs, TrayRequest::Takeover]
    );
    core.shell.no_tray.store(true, Ordering::SeqCst);
    let gone = core
        .ask(json!({"op": "open_file", "args": {"which": "config"}}))
        .await;
    assert_eq!(error(&gone), "tray_unavailable");
    core.ask(json!({"op": "ui", "args": {"close": true}})).await;
    assert!(core.shell.closed.load(Ordering::SeqCst));
    let huge = core.host.api(vec![b' '; LIMIT + 1]).await;
    assert_eq!(error(&huge), "too_large");
}

fn fixture_state(language: UiLanguage) -> Value {
    let settings: LiveSettings = serde_json::from_value(settings("r1")).unwrap();
    // The projection already holds words, so it is made in the language too.
    i18n::with_language(language, || {
        let snapshot = dashboard_fixtures::snapshot();
        view::state(&view::Inputs {
            snapshot: &snapshot,
            clock: &dashboard_fixtures::clock(),
            settings: &settings,
            reset_auto: None,
            reset_unknown: &BTreeMap::new(),
            paid_revision: None,
            keys: &[],
            move_guard: None,
        })
    })
}

#[test]
fn the_state_covers_every_account_and_conversation_of_the_dashboard() {
    let state = fixture_state(UiLanguage::Ko);
    let accounts = state["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 7);
    let by = |id: &str| accounts.iter().find(|a| a["id"] == id).unwrap();
    assert_eq!(by("cl-login")["state"], "relogin");
    assert_eq!(by("cl-login")["can"]["relogin"], true);
    assert_eq!(by("cl-quota")["windows"][0]["limited"], "quota");
    assert_eq!(by("cx-disabled")["state"], "disabled");
    assert_eq!(by("cx-a")["windows"][0]["remaining_pct"], 56);
    assert_eq!(by("cx-a")["windows"][0]["scope"], "account");
    assert_eq!(state["conversations"].as_array().unwrap().len(), 12);
    let clock = dashboard_fixtures::clock();
    let snapshot = dashboard_fixtures::snapshot();
    let activity = i18n::with_language(UiLanguage::En, || view::activity(&snapshot, &clock, 1));
    assert_eq!(activity["rows"].as_array().unwrap().len(), 17);
    let history = view::history(&snapshot, &clock);
    let series = history["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["account"] == "cx-a")
        .unwrap();
    assert_eq!(series["windows"].as_array().unwrap().len(), 2);
    assert!(
        !series["windows"][0]["points"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // English must not leave Korean words behind.
    let english = fixture_state(UiLanguage::En).to_string();
    assert!(
        !english
            .chars()
            .any(|c| ('\u{ac00}'..='\u{d7a3}').contains(&c)),
        "{english}"
    );
}

/// Acceptance 5: what stays visible when a name is shortened to its shortest form.
#[test]
fn look_alike_accounts_stay_distinguishable_when_shortened() {
    let emails = [
        json!("jordan@one.example.invalid"),
        json!("jordan@two.example.invalid"),
        json!("same@workspace.example.invalid"),
        json!("same@workspace.example.invalid"),
        json!("alexandria.long.name.one@example.invalid"),
        json!("alexandria.long.name.two@example.invalid"),
        json!("Morgan@one.example.invalid"),
        json!("morgan@two.example.invalid"),
        json!("홍길동회사계정하나@example.invalid"),
        json!("홍길동회사계정둘@example.invalid"),
        Value::Null,
        Value::Null,
    ];
    for provider in ["claude", "codex"] {
        let prefix = if provider == "claude" { "cl" } else { "cx" };
        let list: Vec<_> = emails
            .iter()
            .enumerate()
            .map(|(i, email)| {
                let mut a = account(&format!("{prefix}-{i:06x}"), provider, measuring_forecast());
                a["email"] = email.clone();
                if email.is_null() {
                    a["label"] = json!("Jordan's Organization");
                }
                a
            })
            .collect();
        let raw = json!({"accounts": list}).to_string();
        let tray = v2::project(&raw, SystemTime::now()).unwrap();
        let rows = crate::dashboard_model::account_rows(&tray);
        assert_eq!(rows.len(), emails.len());
        let shortest: std::collections::BTreeSet<_> = rows
            .iter()
            .map(|r| {
                let main: String = r.name_parts.main.chars().take(v2::NAME_PREFIX).collect();
                (main.to_lowercase(), r.name_parts.tag.clone())
            })
            .collect();
        assert_eq!(shortest.len(), emails.len(), "{shortest:?}");
    }
}

#[tokio::test]
async fn consumption_passes_through_and_an_older_core_has_none() {
    let core = Core::start().await;
    let ask = |range: &str| json!({"op": "consumption", "args": {"range": range}});
    let reply = core.ask(ask("7d")).await;
    assert_eq!((&reply["ok"], &reply["data"]), (&json!(true), &Value::Null));
    let sums = json!({"from": "2026-12-17T00:00:00+09:00", "to": "2026-12-24T00:00:00+09:00", "step": "day",
        "metrics": ["tokens", "requests", "tools"], "rows": [], "incomplete": false});
    core.on("GET /admin/v1/consumption?range=7d", 200, sums.clone());
    assert_eq!(core.ask(ask("7d")).await["data"], sums);
    core.sent();
    assert_eq!(error(&core.ask(ask("90d")).await), "invalid");
    assert!(core.sent().is_empty());
}

#[tokio::test]
async fn account_speed_patches_one_codex_id_and_preserves_the_revision() {
    let core = Core::start().await;
    core.on("PATCH /admin/v1/settings", 200, json!({}));
    for speed in [
        json!({"mode":"fast","until":4_000_000_000_i64}),
        json!({"mode":"standard","until":4_000_000_000_i64}),
        Value::Null,
    ] {
        let result = core.ask(json!({"op":"account_speed","revision":"r1","args":{"id":"cx-00000b","speed":speed}})).await;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            core.sent(),
            [(
                "PATCH /admin/v1/settings".into(),
                json!({"revision":"r1","codex_speed":{"cx-00000b":speed}})
            )]
        );
    }
    for id in ["cl-00000a", "cx-ffffff"] {
        let rejected = core
            .ask(json!({"op":"account_speed","revision":"r1","args":{"id":id,"speed":null}}))
            .await;
        assert_ne!(rejected["ok"], true);
        assert!(core.sent().is_empty());
    }
}

#[tokio::test]
async fn pending_reset_keeps_amount_through_the_tray_and_app_boundary() {
    let core = Core::start().await;
    let mut source = locked(&core.replies)["GET /admin/v1/state"].1.clone();
    let account = &mut source["accounts"][1];
    account["windows"] = json!([{
        "name":"7d","used_pct":80.,"status":null,"reset_at":null,
        "observed_at":null,"reset_pending":true
    }]);
    core.on("GET /admin/v1/state", 200, source);
    let view = core.ask(json!({"op":"connect"})).await;
    assert_eq!(view["ok"], true);
    let w = &view["state"]["accounts"][1]["windows"][0];
    assert_eq!(w["remaining_pct"], 20);
    assert_eq!(w["reset_pending"], true);
    assert_eq!(w["stale"], true);
    for field in ["observed_at", "forecast", "pace", "pace_pct"] {
        assert!(w[field].is_null(), "{field}");
    }
}

#[tokio::test]
async fn codex_pace_is_one_revisioned_setting_and_does_not_touch_manual_speed() {
    let core = Core::start().await;
    core.on("PATCH /admin/v1/settings", 200, json!({}));
    let request = |pace: &Value| json!({"op":"codex_pace","revision":"r1","args":pace});
    for pace in [
        json!({"mode":"balance","until":4_000_000_000_i64,"slow_fast":true,"accounts":["cx-00000a","cx-00000b"]}),
        json!({"mode":"balance","until":4_000_000_000_i64,"slow_fast":false,"account_first":true,"accounts":["cx-00000b"]}),
        json!({"mode":"boost","until":4_000_000_000_i64,"slow_fast":false,"accounts":["cx-00000b"]}),
        json!({"mode":"off","until":0,"slow_fast":false,"accounts":[]}),
    ] {
        let result = core.ask(request(&pace)).await;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            core.sent(),
            [(
                "PATCH /admin/v1/settings".into(),
                json!({"revision":"r1","codex_pace":pace})
            )]
        );
    }
    let opt_in = json!({"mode":"boost","until":4_000_000_000_i64,"slow_fast":false,"accounts":["cx-00000b"],"use_reserve":true});
    assert_eq!(error(&core.ask(request(&opt_in)).await), "invalid");
    assert!(core.sent().is_empty());
    for id in ["cl-00000a", "cx-ffffff"] {
        let pace =
            json!({"mode":"boost","until":4_000_000_000_i64,"slow_fast":false,"accounts":[id]});
        let reply = core.ask(request(&pace)).await;
        assert_eq!(error(&reply), "account_not_found");
    }
    let off = json!({"mode":"off","until":0,"slow_fast":false,"accounts":[]});
    let bare = core.ask(json!({"op":"codex_pace","args":off})).await;
    assert_eq!(error(&bare), "invalid");
    let mut extra = request(&off);
    extra["args"]["codex_speed"] = json!({});
    assert_eq!(error(&core.ask(extra).await), "invalid");
    assert!(core.sent().is_empty());
    let mut prefs = settings("r1");
    prefs["runtime"] = json!({"burst_new_sessions":4,"spread_threshold":3,"gate_weekly_pct":97.0,
        "account_spread_thresholds":{},"pace_reserve_supported":true});
    core.on("GET /admin/v1/settings", 200, prefs);
    let reply = core.ask(request(&opt_in)).await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        core.sent(),
        [(
            "PATCH /admin/v1/settings".into(),
            json!({"revision":"r1","codex_pace":opt_in})
        )]
    );
}

#[tokio::test]
async fn codex_pace_separates_saved_runtime_and_last_decision_and_respects_private_names() {
    let core = Core::start().await;
    let mut prefs = settings("r1");
    let off = json!({"mode":"off","until":0,"slow_fast":false,"accounts":[]});
    prefs["runtime"] = json!({"burst_new_sessions":4,"spread_threshold":3,"gate_weekly_pct":97.0,
        "account_spread_thresholds":{"cl-00000a":3,"cx-00000a":3,"cx-00000b":3}});
    core.on("GET /admin/v1/settings", 200, prefs.clone());
    let old = core.ask(json!({"op":"connect"})).await;
    assert_eq!(old["ok"], true);
    assert!(old["state"]["settings"]["codex_pace"].is_null());
    assert!(old["state"]["runtime"]["codex_pace"].is_null());

    let mut source = locked(&core.replies)["GET /admin/v1/state"].1.clone();
    source["accounts"][1]["private_name"] = json!("c***a***");
    core.on("GET /admin/v1/state", 200, source);
    prefs["private_names"] = json!(true);
    prefs["codex_speed"] = json!({});
    prefs["codex_pace"] = json!({"mode":"balance","until":4_000_000_000_i64,
        "slow_fast":true,"accounts":["cx-00000a"]});
    prefs["runtime"]["codex_pace"] = off.clone();
    prefs["runtime"]["codex_pace_status"] = json!({
        "cl-00000a":"standard","cx-00000a":"keep_fast","cx-00000b":"private detail"
    });
    prefs["runtime"]["codex_pace_deadlines"] = json!({
        "cl-00000a":456,"cx-00000a":3_999_999_999_i64,"cx-00000b":0
    });
    core.on("GET /admin/v1/settings", 200, prefs.clone());
    let read = core.ask(json!({"op":"read"})).await;
    let state = &read["state"];
    assert_eq!(state["settings"]["codex_pace"], prefs["codex_pace"]);
    assert_eq!(state["runtime"]["codex_pace"], off);
    assert_eq!(state["runtime_mismatch"], true);
    assert!(state["accounts"][0]["pace_status"].is_null());
    assert!(state["accounts"][0]["pace_deadline"].is_null());
    assert_eq!(state["accounts"][1]["pace_deadline"], 3_999_999_999_i64);
    assert_eq!(state["accounts"][2]["pace_deadline"], 0);
    assert_eq!(state["accounts"][1]["pace_status"], "keep_fast");
    assert_eq!(state["accounts"][1]["name"]["main"], "c***a***");
    assert!(state["accounts"][2]["pace_status"].is_null());
    assert!(!state.to_string().contains("cx-00000a@example.invalid"));
    prefs["runtime"]["pace_reserve_supported"] = json!(true);
    prefs["codex_pace"]["use_reserve"] = json!(true);
    core.on("GET /admin/v1/settings", 200, prefs.clone());
    let supported = core.ask(json!({"op":"read"})).await;
    assert_eq!(
        supported["state"]["settings"]["codex_pace"]["use_reserve"],
        true
    );
    assert_eq!(
        supported["state"]["runtime"]["codex_pace"]["use_reserve"],
        false
    );
    prefs["codex_pace"]["until"] = json!(1);
    prefs["runtime"]["codex_pace_deadlines"] = json!({});
    prefs["runtime"]["codex_pace_status"] = json!({"cx-00000a":"no_slow"});
    core.on("GET /admin/v1/settings", 200, prefs);
    let expired = core.ask(json!({"op":"read"})).await;
    assert_eq!(expired["state"]["runtime_mismatch"], false);
    assert!(expired["state"]["accounts"][1]["pace_deadline"].is_null());
    assert_eq!(expired["state"]["accounts"][1]["pace_status"], "no_slow");
}
