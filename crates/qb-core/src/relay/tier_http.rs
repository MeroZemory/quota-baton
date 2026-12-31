//! 계정 선택이 끝난 뒤 그 시도에 쓸 요청만 바꾼다. 보관본과 인계 본문은 항상 원문이다.
use std::{io::Read, sync::Arc};

use axum::{
    body::Body,
    http::{HeaderMap, Method},
};
use bytes::Bytes;
use futures_util::{StreamExt, stream};

use super::{Provider, speed};
use crate::guard::{InflightBudget, Reservation};

const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Encoding {
    Plain,
    Zstd,
    Unsupported,
}

pub(super) fn encoding(
    provider: Provider,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Option<Encoding> {
    if provider != Provider::Codex
        || method != Method::POST
        || path != "/v1/responses"
        || speed::is_reviewer(headers)
    {
        return None;
    }
    let mut encodings = headers.get_all("content-encoding").iter();
    let first = encodings
        .next()
        .map(|v| v.as_bytes().trim_ascii())
        .unwrap_or(b"identity");
    if encodings.next().is_some() {
        return Some(Encoding::Unsupported);
    }
    if first.eq_ignore_ascii_case(b"identity") {
        Some(Encoding::Plain)
    } else if first.eq_ignore_ascii_case(b"zstd") {
        Some(Encoding::Zstd)
    } else {
        Some(Encoding::Unsupported)
    }
}

// 요청 본문을 넘긴 뒤에도 실제 전송 버퍼가 해제될 때까지 공유 예산을 유지한다.
#[derive(Default)]
struct Buffer {
    data: Vec<u8>,
    reservations: Vec<Reservation>,
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Buffer {
    fn append(&mut self, chunk: &[u8], budget: &Arc<InflightBudget>) -> Option<()> {
        let needed = self.data.len().checked_add(chunk.len())?;
        if needed > MAX_BYTES {
            return None;
        }
        if needed > self.data.capacity() {
            let target = needed
                .max(self.data.capacity().saturating_mul(2))
                .clamp(4096, MAX_BYTES);
            let reservation = budget.try_reserve(target - self.data.capacity())?;
            self.data.try_reserve_exact(target - self.data.len()).ok()?;
            self.reservations.push(reservation);
        }
        self.data.extend_from_slice(chunk);
        Some(())
    }
}

pub(super) struct Prepared {
    pub(super) original: super::pace::Original,
    tier: &'static str,
    wire: Bytes,
    alternate: Option<(&'static str, Bytes)>,
}

// 업로드와 마찬가지로 재전송은 계정과 시한을 다시 확인하는 릴레이에서만 한다.
fn send_once(bytes: Bytes) -> reqwest::Body {
    reqwest::Body::wrap_stream(stream::once(std::future::ready(Ok::<_, std::io::Error>(
        bytes,
    ))))
}

// 만료 또는 해제 시에만 원문으로 복귀한다. 설정이 남아 있으면 일치하는 준비본이 필요하다.
pub(super) fn dispatch(
    original: reqwest::Body,
    prepared: Option<Prepared>,
    tier: Option<&str>,
    headers: &mut HeaderMap,
) -> Result<reqwest::Body, ()> {
    let Some(tier) = tier else {
        return Ok(original);
    };
    let ready = prepared.ok_or(())?;
    let wire = if ready.tier == tier {
        ready.wire
    } else {
        ready.alternate.filter(|(t, _)| *t == tier).ok_or(())?.1
    };
    headers.insert("content-length", wire.len().into());
    speed::adjust_hint(headers, tier);
    Ok(send_once(wire))
}

fn rewrite(
    original: &[u8],
    encoding: Encoding,
    tier: &'static str,
    budget: &Arc<InflightBudget>,
) -> Option<Prepared> {
    let mut decoded = Buffer::default();
    let json = match encoding {
        Encoding::Unsupported => return None,
        Encoding::Plain => original,
        Encoding::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::new(original).ok()?;
            decoder.window_log_max(23).ok()?;
            let mut chunk = [0u8; 32 * 1024];
            loop {
                let n = decoder.read(&mut chunk).ok()?;
                if n == 0 {
                    break;
                }
                decoded.append(&chunk[..n], budget)?;
            }
            decoded.as_ref()
        }
    };
    let work = budget.try_reserve(json.len() * 3 + 4096)?;
    let changed = speed::rewrite(json, tier)?;
    let data = match encoding {
        Encoding::Unsupported => return None,
        Encoding::Plain => changed,
        Encoding::Zstd => zstd::stream::encode_all(&changed[..], 1).ok()?,
    };
    drop(work);
    let reservation = budget.try_reserve(data.capacity())?;
    Some(Prepared {
        alternate: None,
        original: super::pace::original(json),
        tier,
        wire: Bytes::from_owner(Buffer {
            data,
            reservations: vec![reservation],
        }),
    })
}

impl Prepared {
    pub(super) fn supports(&self, tier: &str) -> bool {
        self.tier == tier || self.alternate.as_ref().is_some_and(|(t, _)| *t == tier)
    }
}

#[cfg(test)]
pub(super) async fn prepare(
    body: reqwest::Body,
    encoding: Encoding,
    tier: &'static str,
    budget: Arc<InflightBudget>,
) -> (reqwest::Body, Option<Prepared>) {
    prepare_for_dispatch(body, encoding, tier, budget, false).await
}

pub(super) async fn prepare_for_dispatch(
    body: reqwest::Body,
    encoding: Encoding,
    tier: &'static str,
    budget: Arc<InflightBudget>,
    overlap: bool,
) -> (reqwest::Body, Option<Prepared>) {
    if matches!(encoding, Encoding::Unsupported) {
        return (body, None);
    }
    // 먼저 전송 큐를 비운다. 보관 작업 완료부터 기다리면 큐가 찬 채로 교착된다.
    let mut input = Body::new(body).into_data_stream();
    let mut original = Buffer::default();
    while let Some(item) = input.next().await {
        if let Ok(chunk) = &item
            && original.append(chunk, &budget).is_some()
        {
            continue;
        }
        // 최종 검사에서 설정이 만료·해제됐을 때 쓸 수 있도록 원문 스트림을 복구한다.
        let prefix = Bytes::from_owner(original);
        let rest = stream::iter([Ok(prefix), item]).chain(input);
        return (reqwest::Body::wrap_stream(rest), None);
    }
    let original = Bytes::from_owner(original);
    let copy = original.clone();
    let prepared = crate::boxes::spawn_blocking(move || {
        let mut ready = rewrite(&copy, encoding, tier, &budget)?;
        // 전송 대기 중 먼저 끝나는 정책이 달라져도 다시 읽거나 전송하지 않는다.
        if overlap {
            let other = if tier == "priority" {
                "default"
            } else {
                "priority"
            };
            ready.alternate = rewrite(&copy, encoding, other, &budget).map(|p| (other, p.wire));
        }
        Some(ready)
    })
    .await
    .ok()
    .flatten();
    (send_once(original), prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::upload;
    use std::{io, sync::atomic::AtomicU64, time::Duration};

    async fn collect(body: reqwest::Body) -> Bytes {
        axum::body::to_bytes(Body::new(body), MAX_BYTES)
            .await
            .unwrap()
    }

    #[test]
    fn speed_http_only_codex_create_without_reviewer() {
        let mut headers = HeaderMap::new();
        let path = "/v1/responses";
        assert!(encoding(Provider::Codex, &Method::POST, path, &headers).is_some());
        assert!(encoding(Provider::Claude, &Method::POST, path, &headers).is_none());
        assert!(encoding(Provider::Codex, &Method::GET, path, &headers).is_none());
        assert!(
            encoding(
                Provider::Codex,
                &Method::POST,
                "/v1/responses/compact",
                &headers
            )
            .is_none()
        );
        headers.insert("content-encoding", "br".parse().unwrap());
        assert!(matches!(
            encoding(Provider::Codex, &Method::POST, path, &headers),
            Some(Encoding::Unsupported)
        ));
        headers.insert("content-encoding", "zstd".parse().unwrap());
        assert!(matches!(
            encoding(Provider::Codex, &Method::POST, path, &headers),
            Some(Encoding::Zstd)
        ));
        headers.insert("x-codex-guardian", "reviewer".parse().unwrap());
        assert!(encoding(Provider::Codex, &Method::POST, path, &headers).is_none());
    }

    #[tokio::test]
    async fn speed_http_large_tee_retry_uses_original_without_stall() {
        let json = format!(
            r#"{{"input":"{}","service_tier":"flex"}}"#,
            "x".repeat(2 * 1024 * 1024)
        );
        let chunks = json
            .as_bytes()
            .chunks(64 * 1024)
            .map(|chunk| Ok::<_, io::Error>(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        let budget = InflightBudget::new(32 * 1024 * 1024);
        let upload = upload::read(
            Body::from_stream(stream::iter(chunks)),
            MAX_BYTES,
            Arc::new(AtomicU64::new(0)),
            budget.clone(),
            false,
        )
        .await
        .unwrap();
        let (original, prepared) = tokio::time::timeout(
            Duration::from_secs(10),
            prepare(upload.body, Encoding::Plain, "priority", budget.clone()),
        )
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("content-length", json.len().into());
        headers.insert("x-codex-routing-hint", "model=m;tier=flex".parse().unwrap());
        let fast = dispatch(original, prepared, Some("priority"), &mut headers).unwrap();
        let fast = collect(fast).await;
        assert_eq!(fast, json.replace("flex", "priority").as_bytes());
        assert_eq!(headers["content-length"], fast.len().to_string());
        assert_eq!(headers["x-codex-routing-hint"], "model=m;tier=priority");
        let handle = upload.retained.unwrap();
        let retry = handle.retry_body().await.unwrap();
        let (retry, prepared) = prepare(retry, Encoding::Plain, "default", budget.clone()).await;
        let standard = dispatch(retry, prepared, Some("default"), &mut headers).unwrap();
        assert_eq!(
            collect(standard).await,
            json.replace(r#","service_tier":"flex""#, "").as_bytes()
        );
        assert_eq!(headers["x-codex-routing-hint"], "model=m");
        assert_eq!(
            collect(handle.retry_body().await.unwrap()).await,
            json.as_bytes()
        );
        drop(handle);
        // 수신자가 전송 바이트를 보유하는 동안에는 해당 메모리도 예산에 남아야 한다.
        assert_eq!(budget.used(), fast.len());
        drop(fast);
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn speed_http_priority_can_change_before_send() {
        for (first, last) in [("priority", "default"), ("default", "priority")] {
            for encoding in [Encoding::Plain, Encoding::Zstd] {
                let budget = InflightBudget::new(1024 * 1024);
                let cli = br#"{"model":"m","service_tier":"flex"}"#;
                let wire = if matches!(encoding, Encoding::Plain) {
                    cli.to_vec()
                } else {
                    zstd::stream::encode_all(&cli[..], 1).unwrap()
                };
                let (raw, prepared) =
                    prepare_for_dispatch(wire.into(), encoding, first, budget.clone(), true).await;
                let sent =
                    collect(dispatch(raw, prepared, Some(last), &mut HeaderMap::new()).unwrap())
                        .await;
                let decoded = if matches!(encoding, Encoding::Plain) {
                    sent.to_vec()
                } else {
                    zstd::stream::decode_all(&sent[..]).unwrap()
                };
                let json = serde_json::from_slice::<serde_json::Value>(&decoded).unwrap();
                assert_eq!(json["model"], "m");
                assert_eq!(
                    json.get("service_tier"),
                    (last == "priority").then_some(&serde_json::json!("priority"))
                );
                drop(sent);
                assert_eq!(budget.used(), 0);
            }
        }
    }

    #[tokio::test]
    async fn speed_http_zstd_preserves_wire_on_expiry_and_invalid_data() {
        let budget = InflightBudget::new(32 * 1024 * 1024);
        let wire = zstd::stream::encode_all(&br#"{"model":"m"}"#[..], 1).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "zstd".parse().unwrap());
        let (original, prepared) = prepare(
            wire.clone().into(),
            Encoding::Zstd,
            "priority",
            budget.clone(),
        )
        .await;
        assert!(prepared.is_some());
        assert_eq!(
            collect(dispatch(original, prepared, None, &mut headers).unwrap()).await,
            wire
        );
        let (original, prepared) =
            prepare(wire.into(), Encoding::Zstd, "priority", budget.clone()).await;
        let changed =
            collect(dispatch(original, prepared, Some("priority"), &mut headers).unwrap()).await;
        assert_eq!(headers["content-encoding"], "zstd");
        assert_eq!(
            zstd::stream::decode_all(&changed[..]).unwrap(),
            br#"{"model":"m","service_tier":"priority"}"#
        );
        let (original, invalid) =
            prepare("invalid".into(), Encoding::Zstd, "priority", budget).await;
        assert!(dispatch(original, invalid, Some("priority"), &mut headers).is_err());
    }

    #[tokio::test]
    async fn speed_http_budget_exhaustion_rejoins_all_chunks() {
        let budget = InflightBudget::new(4096);
        let chunks = vec![
            Bytes::from_static(b"head"),
            Bytes::from(vec![7; 5000]),
            Bytes::from_static(b"tail"),
        ];
        let expected = chunks.concat();
        let body =
            reqwest::Body::wrap_stream(stream::iter(chunks.into_iter().map(Ok::<_, io::Error>)));
        let (original, prepared) = prepare(body, Encoding::Plain, "priority", budget.clone()).await;
        let mut headers = HeaderMap::new();
        assert!(prepared.is_none());
        assert!(dispatch("{}".into(), None, Some("priority"), &mut headers).is_err());
        assert_eq!(
            collect(dispatch(original, prepared, None, &mut headers).unwrap()).await,
            expected
        );
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn speed_http_active_override_requires_matching_preparation() {
        let budget = InflightBudget::new(1024 * 1024);
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-codex-routing-hint",
            "model=m;tier=priority".parse().unwrap(),
        );
        let (body, ready) = prepare("{}".into(), Encoding::Plain, "priority", budget.clone()).await;
        assert!(dispatch(body, ready, Some("default"), &mut headers).is_err());
        let pending = reqwest::Body::wrap_stream(stream::pending::<Result<Bytes, io::Error>>());
        let (body, ready) = tokio::time::timeout(
            Duration::from_secs(1),
            prepare(pending, Encoding::Unsupported, "priority", budget.clone()),
        )
        .await
        .unwrap();
        assert!(dispatch(body, ready, Some("priority"), &mut headers).is_err());
        let (body, ready) = prepare("{}".into(), Encoding::Plain, "default", budget).await;
        assert_eq!(
            collect(dispatch(body, ready, Some("default"), &mut headers).unwrap()).await,
            "{}"
        );
        assert_eq!(headers["x-codex-routing-hint"], "model=m");
    }
}
