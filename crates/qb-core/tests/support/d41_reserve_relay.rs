//! D41 follow-up (review 2026-12-18): the reserve incident and the PC-wake
//! shape through the real HTTP relay, account store, persisted quota state and
//! usage poller. Synthetic accounts, tokens and upstreams only.
use super::*;

const SESSION: &str = "synthetic-d41-relay";

async fn usage_upstream() -> ScriptedUpstream {
    tokio::time::timeout(DEADLINE, ScriptedUpstream::start())
        .await
        .unwrap()
        .unwrap()
}

/// A complete wham poll at `used` percent on 5h, far resets, read now.
fn wham(used: u32) -> ScriptedResponse {
    let now = Utc::now().timestamp();
    ScriptedResponse::json(
        StatusCode::OK,
        json!({"rate_limit": {
            "primary_window": {"used_percent": used, "limit_window_seconds": 18000,
                "reset_at": now + 3 * 3600},
            "secondary_window": {"used_percent": 10, "limit_window_seconds": 604800,
                "reset_at": now + 3 * 86400}
        }})
        .to_string(),
    )
}

async fn reserve(h: &Harness, id: &str, reserve_5h: u8) {
    h.admin(
        reqwest::Method::PATCH,
        &format!("/admin/v1/accounts/{id}"),
        Some(json!({"reserve_5h": reserve_5h})),
    )
    .await;
    assert_eq!(h.store.load(id).unwrap().reserve_5h, reserve_5h);
}

fn session_key() -> String {
    format!("codex:{SESSION}")
}

/// Review M1: QB comes back after a 40-minute sleep. The persisted quota state
/// holds an old reading for the bound account, whose 5h reserve is enabled; the
/// other account is eligible. The first request refreshes usage before any
/// move: a fresh reading above the reserve keeps the group where it is; only a
/// failed refresh moves it.
#[tokio::test]
async fn d41_after_a_sleep_the_bound_account_is_refreshed_before_any_move() {
    for poll_succeeds in [true, false] {
        let usage = usage_upstream().await;
        let h = Harness::with_limits_and_config(Provider::Codex, 60, 30, 60, |config| {
            config.upstream.codex_usage_base = usage.url.clone();
        })
        .await;
        let source = h
            .turn("/v1/responses", &[("session-id", SESSION)], RAW)
            .await;
        let other = h.ids().into_iter().find(|id| id != &source).unwrap();
        reserve(&h, &source, 30).await;
        let usage_url = usage.url.clone();
        let source_id = source.clone();
        let h = h
            .restart_with_config(
                |home| {
                    let path = home.join("state/quota.json");
                    let mut quota: Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    let slept = json!((Utc::now() - ChronoDuration::minutes(40)).to_rfc3339());
                    let account = &mut quota["accounts"][&source_id];
                    account["observed_at"] = slept.clone();
                    for window in account["windows"].as_array_mut().unwrap() {
                        window["observed_at"] = slept.clone();
                    }
                    fs::write(path, serde_json::to_vec(&quota).unwrap()).unwrap();
                },
                |config| config.upstream.codex_usage_base = usage_url,
            )
            .await;
        // The pre-poll reads every active Codex account once.
        for _ in 0..2 {
            usage.state.push(if poll_succeeds {
                wham(40)
            } else {
                ScriptedResponse::json(StatusCode::INTERNAL_SERVER_ERROR, "{}")
            });
        }
        let served = h
            .turn("/v1/responses", &[("session-id", SESSION)], RAW)
            .await;
        let expected = if poll_succeeds { &source } else { &other };
        assert_eq!(&served, expected, "poll_succeeds={poll_succeeds}");
        assert_eq!(
            h.state.bindings.current(Some(&session_key())).as_ref(),
            Some(expected),
            "poll_succeeds={poll_succeeds}"
        );
        assert!(
            !usage.state.requests().is_empty(),
            "the bound account was not refreshed before the decision"
        );
    }
}

/// Review should-fix 2, the incident shape end to end: a group moved onto an
/// account less than 30 minutes ago; that account crosses its 5h reserve while
/// the other is eligible, so the next request is served on the other account.
/// When every account is reserve-blocked the answer is a 429 with retry-after,
/// never the row 15 400.
#[tokio::test]
async fn d41_incident_moves_back_then_answers_429_when_all_are_blocked() {
    let poller = usage_upstream().await;
    let h = Harness::with_limits_and_config(Provider::Codex, 60, 30, 60, |config| {
        config.upstream.codex_usage_base = poller.url.clone();
    })
    .await;
    let first = h
        .turn("/v1/responses", &[("session-id", SESSION)], RAW)
        .await;
    let second = h.ids().into_iter().find(|id| id != &first).unwrap();
    // Move the group onto `second` now, then make `first` eligible again.
    h.pause(&first).await;
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", SESSION)], RAW)
            .await,
        second
    );
    h.admin(
        reqwest::Method::POST,
        &format!("/admin/v1/accounts/{first}/resume"),
        None,
    )
    .await;
    // `second` crosses its 30 % reserve (75 % used), with a far reset.
    reserve(&h, &second, 30).await;
    h.state
        .accounts
        .observe_headers(&second, Provider::Codex, &usage(Provider::Codex, 75))
        .await;
    assert_eq!(
        h.turn("/v1/responses", &[("session-id", SESSION)], RAW)
            .await,
        first,
        "a reserve-blocked account must hand the group back within the ping-pong window"
    );
    assert_eq!(
        h.state.bindings.current(Some(&session_key())).as_ref(),
        Some(&first)
    );
    // Now `first` crosses too. Refresh polls fail, so the evidence stays.
    reserve(&h, &first, 30).await;
    h.state
        .accounts
        .observe_headers(&first, Provider::Codex, &usage(Provider::Codex, 80))
        .await;
    for _ in 0..4 {
        poller.state.push(ScriptedResponse::json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
        ));
    }
    let attempts = h.fake.state.requests().len();
    let response = h
        .client
        .post(format!("http://{}/v1/responses", h.servers.data_addr))
        .bearer_auth("synthetic-client")
        .header("content-type", "application/json")
        .header("session-id", SESSION)
        .body(RAW)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: i64 = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(retry >= 1, "retry-after {retry}");
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["type"], "usage_limit_reached", "{body}");
    assert!(body.to_string().contains("reserve_5h"), "{body}");
    assert_eq!(
        h.fake.state.requests().len(),
        attempts,
        "a reserve block is answered without an upstream attempt"
    );
}
