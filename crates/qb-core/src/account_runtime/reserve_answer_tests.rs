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
