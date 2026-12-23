//! D41/B': requests that cannot be served because of a C7.5 reserve get the
//! row 14 answer (429 with retry-after), never the row 15 400.
use super::*;
use crate::accounts::Tokens;

struct Fixture {
    runtime: Arc<AccountRuntime>,
    _home: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/d41-reserve-answer-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = Arc::new(AccountStore::acquire(home.path()).unwrap());
        let obs = Arc::new(Observability::new(home.path(), None).unwrap());
        Self {
            runtime: AccountRuntime::new(store, obs, 0.0),
            _home: home,
        }
    }

    /// One active account with a 30% reserve on `weekly` (7d) or 5h, whose
    /// protected window was read `age` ago at `used` percent.
    fn account(
        &self,
        provider: Provider,
        name: &str,
        weekly: bool,
        used: f64,
        age: Duration,
        reset: DateTime<Utc>,
    ) -> Account {
        self.account_with(provider, name, weekly, 30, used, age, reset)
    }

    #[allow(clippy::too_many_arguments)]
    fn account_with(
        &self,
        provider: Provider,
        name: &str,
        weekly: bool,
        floor: u8,
        used: f64,
        age: Duration,
        reset: DateTime<Utc>,
    ) -> Account {
        let mut account = crate::accounts::health::tests::fixture();
        if provider == Provider::Claude {
            account.provider = Provider::Claude;
            account.identity = crate::accounts::Identity::Claude {
                account_uuid: format!("synthetic-{name}"),
                organization_uuid: None,
                email: account.email.clone(),
            };
        } else if let crate::accounts::Identity::Codex { account_id, .. } = &mut account.identity {
            *account_id = format!("synthetic-{name}");
        }
        account.id = account.identity.id();
        if weekly {
            account.reserve_7d = floor;
        } else {
            account.reserve_5h = floor;
        }
        let account = self
            .runtime
            .store
            .save(
                &account,
                &Tokens {
                    access_token: "synthetic-access".into(),
                    refresh_token: "synthetic-refresh".into(),
                    id_token: None,
                },
                None,
            )
            .unwrap();
        let (short, long) = if provider == Provider::Claude {
            ("5h", "7d")
        } else {
            ("primary", "secondary")
        };
        let now = Utc::now();
        let at = now - age;
        let (protected, other) = if weekly { (long, short) } else { (short, long) };
        self.runtime
            .obs
            .observe_poll(
                &account.id,
                json!({"observed_at": at, "source": "poll", "windows": [
                    {"name": protected, "used_pct": used, "observed_at": at, "reset_at": reset},
                    {"name": other, "used_pct": 10, "observed_at": at,
                     "reset_at": now + Duration::days(3)}
                ]}),
                true,
            )
            .unwrap();
        account
    }
}

async fn answer(response: Response) -> (StatusCode, i64, Value) {
    let status = response.status();
    let retry = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    (status, retry, serde_json::from_slice(&body).unwrap())
}

/// Brief test 3 (5h and 7d, Claude and Codex): every active account blocked
/// by its reserve gets the synthesized row 14 shape with the earliest reset,
/// a message naming the reserve, and never a replayed genuine 429 body.
#[tokio::test]
async fn d41_all_reserve_blocked_answers_row_14_with_the_earliest_reset() {
    for provider in [Provider::Claude, Provider::Codex] {
        for weekly in [false, true] {
            let f = Fixture::new();
            let now = Utc::now();
            let soon = now + Duration::hours(2);
            let first = f.account(provider, "first", weekly, 75.0, Duration::seconds(5), soon);
            f.account(
                provider,
                "second",
                weekly,
                90.0,
                Duration::seconds(5),
                now + Duration::hours(4),
            );
            // A stale genuine limit body must never be replayed for a reserve.
            f.runtime.cache_limit(
                &first.id,
                StatusCode::TOO_MANY_REQUESTS,
                &HeaderMap::new(),
                br#"{"error":{"type":"usage_limit_reached","message":"genuine"}}"#,
            );
            for websocket in [false, true] {
                let (status, retry, body) =
                    answer(f.runtime.unavailable_known(provider, websocket, None).await).await;
                let label = format!("{provider:?} weekly={weekly} ws={websocket}");
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{label}");
                assert!((7190..=7200).contains(&retry), "{label}: {retry}");
                let text = body.to_string();
                assert!(
                    !text.contains("genuine") && !text.contains("invalid_request_error"),
                    "{label}"
                );
                let setting = if weekly { "reserve_7d" } else { "reserve_5h" };
                assert!(
                    text.contains(setting) && text.contains(&first.id),
                    "{label}: {text}"
                );
                if provider == Provider::Codex {
                    assert_eq!(body["error"]["type"], "usage_limit_reached", "{label}");
                    assert_eq!(body["error"]["resets_at"], soon.timestamp(), "{label}");
                } else {
                    assert_eq!(body["error"]["type"], "rate_limit_error", "{label}");
                }
            }
        }
    }
}

/// D41/B'(3): only stale evidence blocks. The answer is a short retry inside
/// the 5-60 s band, also as the terminal WebSocket upgrade answer.
#[tokio::test]
async fn d41_stale_only_reserve_answers_a_short_retry() {
    for provider in [Provider::Claude, Provider::Codex] {
        let f = Fixture::new();
        let now = Utc::now();
        f.account(
            provider,
            "stale",
            false,
            10.0,
            Duration::minutes(20),
            now + Duration::hours(3),
        );
        for websocket in [false, true] {
            let (status, retry, body) =
                answer(f.runtime.unavailable_known(provider, websocket, None).await).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert!((5..=60).contains(&retry), "{retry}");
            if provider == Provider::Codex {
                let resets = body["error"]["resets_at"].as_i64().unwrap();
                assert!((resets - Utc::now().timestamp() - retry).abs() <= 2);
            }
        }
    }
}

/// D41/B'(1): another account is eligible but the move off the reserve-blocked
/// source is refused. The answer is row 14 shaped and retries at the earlier
/// of the reserve reset and the guard's end, always positive.
#[tokio::test]
async fn d41_refused_move_off_a_reserve_answers_row_14_at_the_earlier_deadline() {
    for provider in [Provider::Claude, Provider::Codex] {
        let f = Fixture::new();
        let now = Utc::now();
        let source = f.account(
            provider,
            "source",
            false,
            75.0,
            Duration::seconds(5),
            now + Duration::hours(2),
        );
        for (guard, low, high) in [
            (Duration::minutes(10), 590, 600),
            (Duration::hours(5), 7190, 7200),
            (Duration::seconds(-30), 1, 1),
        ] {
            let response = f
                .runtime
                .reserve_guard_response(
                    provider,
                    false,
                    None,
                    Some(&source.id),
                    now + guard,
                    &BTreeMap::new(),
                )
                .await
                .expect("reserve-blocked source answers");
            let (status, retry, body) = answer(response).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert!((low..=high).contains(&retry), "{retry}");
            assert!(body.to_string().contains("reserve_5h"));
        }
        // A source that is not reserve-blocked keeps the generic guard answer.
        let other = f.account(
            provider,
            "fine",
            false,
            10.0,
            Duration::seconds(5),
            now + Duration::hours(2),
        );
        assert!(
            f.runtime
                .reserve_guard_response(
                    provider,
                    false,
                    None,
                    Some(&other.id),
                    now,
                    &BTreeMap::new()
                )
                .await
                .is_none()
        );
    }
}

/// Review should-fix 3: a 100 % reserve never ends by itself. With nothing
/// else eligible the account is unusable for routing: the row 15 terminal 400,
/// never a 429 that the client would retry forever.
#[tokio::test]
async fn d41_full_reserve_answers_row_15_not_a_retry_loop() {
    for provider in [Provider::Claude, Provider::Codex] {
        for weekly in [false, true] {
            let f = Fixture::new();
            let now = Utc::now();
            f.account_with(
                provider,
                "full",
                weekly,
                100,
                10.0,
                Duration::seconds(5),
                now + Duration::hours(2),
            );
            for websocket in [false, true] {
                let label = format!("{provider:?} weekly={weekly} ws={websocket}");
                let response = f.runtime.unavailable_known(provider, websocket, None).await;
                assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{label}");
                assert!(response.headers().get("retry-after").is_none(), "{label}");
            }
        }
    }
}

/// D44 T8: a genuine cached upstream 429 is replayed byte for byte, plus
/// `retry-after`; quota-baton never adds its in-client explanation to it.
#[tokio::test]
async fn d44_genuine_replay_is_unchanged() {
    let f = Fixture::new();
    let now = Utc::now();
    let account = f.account(
        Provider::Codex,
        "genuine",
        false,
        10.0,
        Duration::seconds(5),
        now + Duration::hours(3),
    );
    let until = now + Duration::hours(1);
    f.runtime
        .store
        .update_metadata(&account.id, |a| {
            a.health = Health::Cooling {
                reason: HealthReason::Quota,
                until,
                scope: "account".into(),
            };
        })
        .unwrap();
    let body = br#"{"error":{"type":"usage_limit_reached","message":"genuine upstream body"}}"#;
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-codex-primary-used-percent",
        HeaderValue::from_static("100"),
    );
    f.runtime
        .cache_limit(&account.id, StatusCode::TOO_MANY_REQUESTS, &headers, body);
    let response = f
        .runtime
        .unavailable_known(Provider::Codex, false, None)
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().get("x-codex-promo-message").is_none());
    assert_eq!(response.headers()["x-codex-primary-used-percent"], "100");
    assert!(response.headers().get("retry-after").is_some());
    let names: Vec<_> = response
        .headers()
        .keys()
        .map(|name| name.as_str().to_owned())
        .collect();
    for name in &names {
        assert!(
            headers.contains_key(name.as_str()) || name == "retry-after",
            "unexpected header {name}"
        );
    }
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(&bytes[..], &body[..]);
    // The same account over WebSocket is synthesized and explains itself.
    let response = f
        .runtime
        .unavailable_known(Provider::Codex, true, None)
        .await;
    let line = unavailable_message::codex_render(response.headers());
    assert!(line.contains("reached its usage limit"), "{line}");
    assert!(line.contains(&account.id), "{line}");
}

/// D44 T13: Claude answers never carry the Codex header; Codex reserve
/// answers (row 14 and move guard) always do.
#[tokio::test]
async fn d44_promo_is_codex_only_on_reserve_answers() {
    for provider in [Provider::Claude, Provider::Codex] {
        let f = Fixture::new();
        let now = Utc::now();
        let source = f.account(
            provider,
            "source",
            true,
            75.0,
            Duration::seconds(5),
            now + Duration::days(2),
        );
        for websocket in [false, true] {
            let row14 = f.runtime.unavailable_known(provider, websocket, None).await;
            let guard = f
                .runtime
                .reserve_guard_response(
                    provider,
                    websocket,
                    None,
                    Some(&source.id),
                    now + Duration::minutes(10),
                    &BTreeMap::new(),
                )
                .await
                .unwrap();
            for (kind, response) in [("row14", row14), ("guard", guard)] {
                let label = format!("{provider:?} ws={websocket} {kind}");
                assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "{label}");
                if provider == Provider::Claude {
                    assert!(
                        response.headers().get("x-codex-promo-message").is_none(),
                        "{label}"
                    );
                    continue;
                }
                let line = unavailable_message::codex_render(response.headers());
                assert!(line.contains(&source.id), "{label}: {line}");
                assert!(
                    line.contains("25% of its weekly quota left"),
                    "{label}: {line}"
                );
                assert!(line.contains("30% you reserved"), "{label}: {line}");
                if kind == "guard" {
                    assert!(line.contains("move protection"), "{label}: {line}");
                } else {
                    assert!(line.contains("no other Codex account"), "{label}: {line}");
                }
                let body = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let text = String::from_utf8_lossy(&body);
                assert!(
                    text.contains(
                        "Keep unused amount under Accounts in the quota-baton app (or reserve_"
                    ),
                    "{label}: {text}"
                );
            }
        }
    }
}

#[derive(Clone, Default)]
struct WarnLog(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WarnLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Review M1 (C6.5): an account cooling for auth, not for quota, is a plain
/// row 14 hold. Codex is not told it reached a usage limit, and the refusal
/// is logged as `answer=hold cause=auth`, not `answer=limit cause=quota`.
#[tokio::test]
async fn d44_auth_cooling_is_a_hold_without_a_usage_limit_promo() {
    let f = Fixture::new();
    let now = Utc::now();
    let account = f.account(
        Provider::Codex,
        "auth-cooling",
        false,
        10.0,
        Duration::seconds(5),
        now + Duration::hours(3),
    );
    f.runtime
        .store
        .update_metadata(&account.id, |a| {
            a.health = Health::Cooling {
                reason: HealthReason::Auth,
                until: now + Duration::minutes(5),
                scope: "account".into(),
            };
        })
        .unwrap();
    for websocket in [false, true] {
        let log = WarnLog::default();
        let sink = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || sink.clone())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let mut response = f
            .runtime
            .unavailable_known(Provider::Codex, websocket, None)
            .await;
        unavailable_message::RefusalLog::log_codex(&mut response, websocket);
        drop(guard);
        let label = format!("ws={websocket}");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "{label}");
        assert!(
            response.headers().get("x-codex-promo-message").is_none(),
            "{label}: auth cooling must not claim a usage limit"
        );
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text
            .lines()
            .filter(|line| line.contains("Quota Baton refused request"))
            .collect();
        assert_eq!(lines.len(), 1, "{label}: {text}");
        let line = lines[0];
        let has = |key: &str, value: &str| {
            line.contains(&format!("{key}={value}")) || line.contains(&format!("{key}=\"{value}\""))
        };
        assert!(has("answer", "hold"), "{label}: {line}");
        assert!(has("cause", "auth"), "{label}: {line}");
        assert!(!has("cause", "quota"), "{label}: {line}");
        assert!(line.contains("promo=false"), "{label}: {line}");
        assert!(line.contains(&account.id), "{label}: {line}");
    }
}

/// Review R1 (row 14, design 3.5): auth cooling still counts for the earliest
/// retry time. With auth cooling for 5 minutes and a genuine quota cooling
/// for 3 days, the answer retries at the 5-minute mark and, because that
/// account is not at a usage limit, carries no usage-limit promo.
#[tokio::test]
async fn d44_auth_cooling_keeps_the_earliest_retry_without_a_limit_promo() {
    let f = Fixture::new();
    let now = Utc::now();
    let soon = now + Duration::minutes(5);
    let late = now + Duration::days(3);
    for (name, reason, until) in [
        ("auth-soon", HealthReason::Auth, soon),
        ("quota-late", HealthReason::Quota, late),
    ] {
        let account = f.account(
            Provider::Codex,
            name,
            false,
            10.0,
            Duration::seconds(5),
            now + Duration::hours(3),
        );
        f.runtime
            .store
            .update_metadata(&account.id, |a| {
                a.health = Health::Cooling {
                    reason,
                    until,
                    scope: "account".into(),
                };
            })
            .unwrap();
    }
    for websocket in [false, true] {
        let label = format!("ws={websocket}");
        let response = f
            .runtime
            .unavailable_known(Provider::Codex, websocket, None)
            .await;
        assert!(
            response.headers().get("x-codex-promo-message").is_none(),
            "{label}"
        );
        let (status, retry, body) = answer(response).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{label}");
        assert!((1..=300).contains(&retry), "{label}: retry-after {retry}");
        assert_eq!(
            body["error"]["resets_at"].as_i64(),
            Some(soon.timestamp()),
            "{label}: {body}"
        );
    }
}
