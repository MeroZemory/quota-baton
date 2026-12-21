//! Separate, explicitly metered Claude reserve. No paid key enters OAuth
//! bindings, refresh, selection or health. Each new turn tries subscriptions first.
use super::*;
use crate::paid::{PaidVault, pricing};
use axum::http::request::Parts;
use std::io;

const PRODUCTION: &str = "https://api.anthropic.com";
const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_OBSERVATION: usize = 8 * 1024 * 1024;

pub(super) fn permitted(
    state: &RelayState,
    parts: &Parts,
    session: &session::Session,
    c: &Completion,
    ordinary: bool,
) -> bool {
    cfg!(windows)
        && ordinary
        && c.subscription_exhausted
        && !c.policy_blocked
        && !state.is_draining()
        && state.anthropic_base == PRODUCTION
        && parts.method == Method::POST
        && parts.uri.path() == "/v1/messages"
        && parts
            .extensions
            .get::<crate::boxes::BoxAuthority>()
            .is_none()
        && !parts.headers.contains_key("content-encoding")
        // The loopback client token is the authority. These protocol
        // markers additionally exclude accidental non-Claude Code callers.
        && parts.headers.get("x-app").is_some_and(|v|v=="cli")
        && parts.headers.get("user-agent").is_some_and(|v|v.as_bytes().starts_with(b"claude-cli/"))
        && parts.headers.contains_key("x-claude-code-session-id")
        && session
            .key
            .as_deref()
            .is_some_and(|k| k.starts_with("claude:") && k.len() > 7 && k.len() <= 1024)
        && state
            .pins
            .get(Provider::Claude, session.key.as_deref())
            .is_none()
        && state
            .bindings
            .routing_plan(session.key.as_deref())
            .settings
            .mode
            != crate::routing::Mode::Strict
        && state.store.home().join("api-keys/state.json").is_file()
}

fn api_headers(input: &HeaderMap, key: &str) -> Option<HeaderMap> {
    let mut h = HeaderMap::new();
    for name in [
        "anthropic-version",
        "anthropic-beta",
        "user-agent",
        "x-app",
        "x-claude-code-session-id",
        "x-claude-code-agent-id",
        "x-claude-code-parent-agent-id",
    ] {
        for v in input.get_all(name) {
            if name == "anthropic-beta"
                && v.as_bytes()
                    .split(|b| *b == b',')
                    .any(|b| b.trim_ascii().starts_with(b"oauth-"))
            {
                return None;
            }
            h.append(name, v.clone());
        }
    }
    h.entry("anthropic-version")
        .or_insert(HeaderValue::from_static("2023-06-01"));
    h.insert("content-type", HeaderValue::from_static("application/json"));
    let mut value = HeaderValue::from_str(key).ok()?;
    value.set_sensitive(true);
    h.insert("x-api-key", value);
    Some(h)
}

async fn read_small(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > 65536 {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}
fn blocked(c: &mut Completion, msg: &str) -> Response {
    c.outcome(429, "paid_unavailable");
    hold_response(msg)
}
fn hold_response(msg: &str) -> Response {
    let mut r = native_error(
        StatusCode::TOO_MANY_REQUESTS,
        Provider::Claude,
        "rate_limit_error",
        msg,
    );
    r.headers_mut()
        .insert("x-should-retry", HeaderValue::from_static("false"));
    r
}
async fn no_account(
    state: &RelayState,
    session: &session::Session,
    c: &mut Completion,
) -> Response {
    let mut r = state
        .unavailable(c, Provider::Claude, false, session.model.as_deref())
        .await;
    c.outcome(r.status().as_u16(), "no_account");
    crate::account_runtime::ClaudeRefusal::log(&mut r);
    r
}

async fn still_exhausted(state: &RelayState, session: &session::Session, model: &str) -> bool {
    let key = session.key.as_deref();
    let Ok(candidates) = state
        .candidates(Provider::Claude, key, Some(model), &BTreeSet::new())
        .await
    else {
        return false;
    };
    // A preview may also report None on a snapshot failure. A healthy,
    // non-reserved subscription vetoes payment independently of that result.
    let now = chrono::Utc::now();
    !candidates.iter().any(|c| {
        c.account.eligible(Some(model)) && c.account.reserve_eligible_at(c.quota.as_ref(), now)
    }) && !state.is_draining()
        && state.pins.get(Provider::Claude, key).is_none()
        && state.bindings.routing_plan(key).settings.mode != crate::routing::Mode::Strict
        && matches!(
            state.bindings.preview(
                Provider::Claude,
                key,
                session.parent.as_deref(),
                Some(model),
                &candidates,
                None,
                0
            ),
            crate::bindings::PreviewDecision::None
        )
}

// Keep only a fixed category. Arbitrary server text can echo tool names,
// prompt excerpts or Claude Code's x-anthropic-billing-header.
fn rejection_kind(status: StatusCode, raw: &[u8]) -> &'static str {
    let parsed: serde_json::Value = serde_json::from_slice(raw).unwrap_or_default();
    let error = &parsed["error"];
    let kind = error["type"].as_str().unwrap_or_default();
    let code = error["code"].as_str().unwrap_or_default();
    let msg = error["message"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if status.as_u16() == 402
        || matches!(
            kind,
            "billing_error" | "insufficient_credits" | "payment_required"
        )
        || matches!(
            code,
            "billing_error"
                | "insufficient_credits"
                | "insufficient_quota"
                | "credit_balance_too_low"
        )
        || [
            "your credit balance is too low",
            "credit balance is too low",
            "credit balance too low",
            "insufficient credit balance",
            "your organization has reached its spend limit",
            "your organization has reached its monthly spend limit",
            "you have exceeded your monthly spend limit",
        ]
        .iter()
        .any(|s| msg.starts_with(s))
    {
        "paid_billing"
    } else if matches!(status.as_u16(), 401 | 403)
        || matches!(kind, "authentication_error" | "permission_error")
    {
        "paid_auth"
    } else if status == StatusCode::BAD_REQUEST
        && msg.contains("signature")
        && msg.contains("thinking")
    {
        "paid_signature"
    } else if status == StatusCode::PAYLOAD_TOO_LARGE
        || msg.contains("prompt is too long")
        || msg.contains("context window")
    {
        "paid_context"
    } else {
        "paid_rejected"
    }
}

// Token counting is a separate, unbilled validation request. Do not make
// the CLI refresh its subscription credentials on an API-key refusal.
fn count_rejection(status: StatusCode, raw: &[u8]) -> (&'static str, &'static str) {
    match rejection_kind(status, raw) {
        "paid_billing" => (
            "paid_count_billing",
            "API 결제 상태와 조직 지출 한도를 확인하세요.",
        ),
        "paid_auth" => ("paid_count_auth", "API 키와 모델 접근 권한을 확인하세요."),
        "paid_signature" => (
            "paid_count_signature",
            "이전 대화의 추론 서명을 확인할 수 없습니다.",
        ),
        "paid_context" => (
            "paid_count_context",
            "대화가 모델의 문맥 한도를 초과했습니다.",
        ),
        _ if status == StatusCode::TOO_MANY_REQUESTS => (
            "paid_count_rate",
            "토큰 계산 요청이 일시적인 사용량 제한에 걸렸습니다.",
        ),
        _ if status.is_server_error() => (
            "paid_count_service",
            "토큰 계산 서비스에 일시적인 오류가 발생했습니다.",
        ),
        _ => ("paid_count_rejected", "모델과 요청 형식을 확인하세요."),
    }
}

pub(super) async fn dispatch(
    state: &Arc<RelayState>,
    parts: &Parts,
    session: &session::Session,
    mut c: Completion,
    retained: Option<&upload::RetainedHandle>,
) -> Response {
    let vault = PaidVault::new(state.store.home());
    let db = vault.clone();
    let candidate = match crate::boxes::spawn_blocking(move || db.candidate()).await {
        Ok(Ok(Some(key))) => key,
        Ok(Ok(None)) => {
            let check = vault.clone();
            if let Ok(Ok(keys)) = crate::boxes::spawn_blocking(move || check.list()).await {
                if keys.iter().any(|k| k.in_flight) {
                    return blocked(
                        &mut c,
                        "quota-baton: 다른 유료 요청의 정산이 끝난 뒤 다시 시도하세요.",
                    );
                }
                if keys.iter().any(|k| k.enabled && k.quarantined) {
                    return blocked(
                        &mut c,
                        "quota-baton: Claude API 자동 사용이 차단됐습니다. 트레이의 API 키 설정에서 결제 상태와 차단 사유를 확인하세요. 구독 예약분은 유지됩니다.",
                    );
                }
                if keys.iter().any(|k| k.enabled) {
                    return blocked(
                        &mut c,
                        "quota-baton: Claude API 한도나 사용 기간을 확인하세요. 유료 요청을 보내지 않았습니다.",
                    );
                }
            }
            return no_account(state, session, &mut c).await;
        }
        _ => {
            return blocked(
                &mut c,
                "quota-baton: Claude API 키 저장소를 열 수 없어 유료 요청을 보내지 않았습니다.",
            );
        }
    };
    let Some(handle) = retained else {
        return no_account(state, session, &mut c).await;
    };
    let Some(copy) = handle.complete().await else {
        return no_account(state, session, &mut c).await;
    };
    let Some(_memory) = state.budget.try_reserve(MAX_BODY * 2) else {
        return no_account(state, session, &mut c).await;
    };
    let Ok(Some((body, mut plan))) = crate::boxes::spawn_blocking(move || {
        let body = copy.for_inspection(MAX_BODY)?;
        let plan = pricing::inspect(&body)?;
        Some((body, plan))
    })
    .await
    else {
        return blocked(
            &mut c,
            "quota-baton: API 비용을 확인할 수 없는 요청입니다. 구독이 돌아올 때까지 기다려 주세요.",
        );
    };
    if session.model.as_ref().is_some_and(|m| m != &plan.model)
        || !still_exhausted(state, session, &plan.model).await
    {
        return no_account(state, session, &mut c).await;
    }
    let Some(headers) = api_headers(&parts.headers, candidate.secret()) else {
        return no_account(state, session, &mut c).await;
    };
    let count = state
        .client
        .post(format!("{PRODUCTION}/v1/messages/count_tokens"))
        .headers(headers.clone())
        .body(std::mem::take(&mut plan.count_body))
        .timeout(Duration::from_secs(20))
        .send()
        .await;
    let Ok(count) = count else {
        return blocked(
            &mut c,
            "quota-baton: API 입력 토큰 수를 확인하지 못했습니다.",
        );
    };
    if !count.status().is_success() {
        let status = count.status();
        let raw = read_small(count).await.unwrap_or_default();
        let (outcome, reason) = count_rejection(status, &raw);
        let message = format!(
            "quota-baton: API 입력 토큰을 확인하지 못해 유료 요청을 보내지 않았습니다. {reason}"
        );
        if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
            return failure(
                &mut c,
                StatusCode::BAD_REQUEST,
                Provider::Claude,
                outcome,
                &message,
            );
        }
        c.outcome(429, outcome);
        return hold_response(&message);
    }
    let estimate = read_small(count)
        .await
        .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
        .and_then(|v| v.get("input_tokens")?.as_u64())
        .and_then(|n| plan.reserve(n));
    let Some(estimate) = estimate else {
        return blocked(&mut c, "quota-baton: API 비용을 계산할 수 없습니다.");
    };
    if !still_exhausted(state, session, &plan.model).await {
        return no_account(state, session, &mut c).await;
    }
    let Some(root) = session
        .key
        .as_deref()
        .and_then(|k| k.split(":agent:").next())
        .map(String::from)
    else {
        return no_account(state, session, &mut c).await;
    };
    let id = candidate.key_id().to_owned();
    let Ok(Ok(Some(permit))) =
        crate::boxes::spawn_blocking(move || vault.reserve(&id, &root, estimate)).await
    else {
        return blocked(
            &mut c,
            "quota-baton: API 한도 또는 동시 사용 제한으로 요청을 보내지 않았습니다.",
        );
    };
    if state.is_draining()
        || permit.secret() != candidate.secret()
        || !still_exhausted(state, session, &plan.model).await
        || state
            .bindings
            .routing_plan(session.key.as_deref())
            .settings
            .mode
            == crate::routing::Mode::Strict
    {
        let _ = crate::boxes::spawn_blocking(move || permit.finish(Some(0), false)).await;
        return no_account(state, session, &mut c).await;
    }
    c.end_attempt();
    c.runtime = None;
    c.failed_access = None;
    c.record.account = None;
    c.record.model = Some(plan.model.clone());
    c.record.after_move = false;
    c.outcome(0, "paid_pending");
    let url = if parts.uri.query() == Some("beta=true") {
        "https://api.anthropic.com/v1/messages?beta=true"
    } else {
        "https://api.anthropic.com/v1/messages"
    };
    let Ok((permit, guard)) = crate::boxes::spawn_blocking(move || {
        let guard = permit.dispatch_guard();
        (permit, guard)
    })
    .await
    else {
        return no_account(state, session, &mut c).await;
    };
    let Ok(guard) = guard else {
        let _ = crate::boxes::spawn_blocking(move || permit.finish(Some(0), false)).await;
        return no_account(state, session, &mut c).await;
    };
    // Start dispatch under the vault lock. Never hold it across a network wait.
    let mut send = std::pin::pin!(state.client.post(url).headers(headers).body(body).send());
    let mut guard = Some(guard);
    let reply = std::future::poll_fn(|cx| {
        let result = std::future::Future::poll(send.as_mut(), cx);
        drop(guard.take());
        result
    })
    .await;
    let Ok(mut upstream) = reply else {
        let _ = crate::boxes::spawn_blocking(move || permit.finish(None, true)).await;
        return failure(
            &mut c,
            StatusCode::BAD_GATEWAY,
            Provider::Claude,
            "paid_uncertain",
            "quota-baton: API 전송 결과를 확인할 수 없어 자동 사용을 중지했습니다.",
        );
    };
    let status = upstream.status();
    if !status.is_success() {
        let raw = read_small(upstream).await.unwrap_or_default();
        let rejection = rejection_kind(status, &raw);
        let billing = matches!(rejection, "paid_billing" | "paid_auth");
        let amount = matches!(status.as_u16(), 400..=404 | 413 | 422 | 429).then_some(0);
        let _ = crate::boxes::spawn_blocking(move || {
            permit.finish(amount, billing || amount.is_none())
        })
        .await;
        c.outcome(
            status.as_u16(),
            if amount.is_none() {
                "paid_uncertain"
            } else {
                rejection
            },
        );
        return native_error(
            status,
            Provider::Claude,
            if status == 429 {
                "rate_limit_error"
            } else {
                "api_error"
            },
            match rejection {
                "paid_billing" => {
                    "quota-baton: Claude API가 결제 문제로 요청을 거절했습니다. 잔액과 조직 지출 한도를 확인하세요. 자동 사용이 차단됐습니다."
                }
                "paid_auth" => {
                    "quota-baton: Claude API 키 인증 또는 권한 오류로 자동 사용이 차단됐습니다."
                }
                "paid_signature" => {
                    "quota-baton: Claude API에서 이전 대화의 서명을 확인하지 못했습니다. 새 대화에서 핵심 맥락을 전달해 주세요."
                }
                "paid_context" => {
                    "quota-baton: Claude API 요청이 모델의 문맥 한도를 초과했습니다. 대화를 줄여 다시 시도하세요."
                }
                _ if amount.is_none() => {
                    "quota-baton: Claude API 비용을 확인할 수 없어 자동 사용을 중지했습니다."
                }
                _ => {
                    "quota-baton: Claude API가 요청을 거절했습니다. 다른 키로 재시도하지 않았습니다."
                }
            },
        );
    }
    c.record.ttfb_ms = c.elapsed_ms();
    c.outcome(status.as_u16(), "paid_incomplete");
    let mut response = Response::builder().status(status);
    for name in ["content-type", "request-id", "cache-control", "retry-after"] {
        if let Some(value) = upstream.headers().get(name) {
            response = response.header(name, value);
        }
    }
    response = response.header("x-qb-billing", "api-key");
    // The CLI can close as soon as it reads message_stop. Complete the
    // metering independently, with bounded buffering and back pressure.
    let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(4);
    crate::boxes::spawn(async move {
        let mut seen = Vec::new();
        let mut overflow = false;
        let mut disconnected = false;
        loop {
            let next = if disconnected {
                match tokio::time::timeout(Duration::from_secs(3), upstream.chunk()).await {
                    Ok(chunk) => chunk,
                    Err(_) => break,
                }
            } else {
                upstream.chunk().await
            };
            match next {
                Ok(Some(chunk)) => {
                    c.record.bytes_out = c.record.bytes_out.saturating_add(chunk.len() as u64);
                    if seen.len().saturating_add(chunk.len()) <= MAX_OBSERVATION && !overflow {
                        seen.extend_from_slice(&chunk)
                    } else {
                        overflow = true;
                    }
                    if !disconnected && tx.send(Ok(chunk)).await.is_err() {
                        disconnected = true;
                        if !seen.windows(12).any(|s| s == b"message_stop") {
                            overflow = true;
                            break;
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    let _ = tx
                        .send(Err(io::Error::other("Claude API response interrupted")))
                        .await;
                    overflow = true;
                    break;
                }
            }
        }
        let result = crate::boxes::spawn_blocking(move || {
            let actual = if overflow { None } else { plan.settle(&seen) };
            let uncertain = actual.is_none_or(|n| n > estimate);
            permit.finish(actual, uncertain).is_ok() && !uncertain
        })
        .await;
        c.finish(if matches!(result, Ok(true)) {
            "paid_ok"
        } else {
            "paid_uncertain"
        });
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    response
        .body(axum::body::Body::from_stream(stream))
        .expect("validated upstream headers")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paid_billing_rejection_requires_specific_provider_evidence() {
        let classify = |kind: &str, msg: &str| {
            rejection_kind(
                StatusCode::BAD_REQUEST,
                &serde_json::to_vec(&serde_json::json!({"error":{"type":kind,"message":msg}}))
                    .unwrap(),
            )
        };
        assert_eq!(
            classify(
                "invalid_request_error",
                "tool billing_credit failed validation"
            ),
            "paid_rejected"
        );
        assert_eq!(
            classify("invalid_request_error", "bad x-anthropic-billing-header"),
            "paid_rejected"
        );
        assert_eq!(
            classify("billing_error", "payment required"),
            "paid_billing"
        );
        assert_eq!(
            classify(
                "invalid_request_error",
                "Your credit balance is too low to access the API"
            ),
            "paid_billing"
        );
        assert_eq!(
            classify("invalid_request_error", "invalid thinking signature"),
            "paid_signature"
        );
    }

    #[test]
    fn paid_preflight_distinguishes_denials_without_echoing_private_fields() {
        let private = br#"{"error":{"message":"private billing_header"}}"#;
        for (status, expected) in [
            (400, "paid_count_rejected"),
            (401, "paid_count_auth"),
            (402, "paid_count_billing"),
            (403, "paid_count_auth"),
            (413, "paid_count_context"),
            (429, "paid_count_rate"),
            (503, "paid_count_service"),
        ] {
            let (tag, text) = count_rejection(StatusCode::from_u16(status).unwrap(), private);
            assert_eq!(tag, expected);
            assert!(!text.contains("private"));
        }
        assert_eq!(
            count_rejection(
                StatusCode::BAD_REQUEST,
                br#"{"error":{"message":"Credit balance too low"}}"#
            )
            .0,
            "paid_count_billing"
        );
        let response = hold_response("blocked");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(!response.headers().contains_key("retry-after"));
        assert_eq!(response.headers()["x-should-retry"], "false");
    }

    #[test]
    fn paid_headers_never_inherit_authority_or_workspace() {
        let mut h = HeaderMap::new();
        for k in [
            "x-api-key",
            "authorization",
            "anthropic-workspace-id",
            "x-qb-root-session",
            "anthropic-organization-id",
            "cookie",
        ] {
            h.insert(k, HeaderValue::from_static("synthetic-client"));
        }
        let result = api_headers(&h, "synthetic-paid").unwrap();
        assert!(result["x-api-key"].is_sensitive());
        assert_eq!(result["x-api-key"], "synthetic-paid");
        assert!(!result.values().any(|v| v == "synthetic-client"));
        h.insert(
            "anthropic-beta",
            HeaderValue::from_static("b, oauth-2025-04-20"),
        );
        assert!(api_headers(&h, "synthetic-paid").is_none());
    }
}
