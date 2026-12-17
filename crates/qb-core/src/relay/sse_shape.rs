//! 응답 본문 모양 판정. commit 전 보류 단계(`hold`)와 응답 관측기(`response`)가
//! 같은 규칙을 쓰도록 한곳에 둔다. 판정은 관측용이며 전달 바이트를 바꾸지 않는다(C4).

use axum::http::HeaderMap;

/// 스트림 맨 앞의 UTF-8 BOM. WHATWG SSE 파서처럼 스트림 처음의 BOM 하나만 무시한다.
pub(super) const BOM: &[u8] = b"\xEF\xBB\xBF";

/// 타입 없는 identity 본문은 이 크기 안에서 첫 줄로 SSE 여부를 정한다. 검사는
/// 조각을 덧붙인 뒤에 하므로 실제로 모이는 양은 이 값에 조각 하나를 더한 만큼이다.
pub(super) const SNIFF_LIMIT: usize = 1024;

const SSE_FIELDS: [&[u8]; 5] = [b"event:", b"data:", b":", b"id:", b"retry:"];

/// 단일 유효 content coding. `identity` 항목은 변환이 없으므로 지운다. 그래서
/// `identity`가 여러 줄이면 identity이고, `identity, gzip`은 gzip이다. 실제
/// 인코딩이 둘 이상이거나 헤더 값이 문자열이 아니면 지원하지 않는다(None).
pub(super) fn effective_encoding(headers: &HeaderMap) -> Option<String> {
    let mut codings = Vec::new();
    for value in headers.get_all("content-encoding") {
        for token in value.to_str().ok()?.split(',') {
            let token = token.trim();
            if !token.is_empty() && !token.eq_ignore_ascii_case("identity") {
                codings.push(token.to_ascii_lowercase());
            }
        }
    }
    match codings.len() {
        0 => Some("identity".into()),
        1 => codings.pop(),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Media {
    /// `text/event-stream`.
    Sse,
    /// content-type이 없거나 비었거나 `application/octet-stream`.
    Untyped,
    Other,
}

pub(super) fn media(headers: &HeaderMap) -> Media {
    let Some(value) = headers.get("content-type") else {
        return Media::Untyped;
    };
    let Ok(value) = value.to_str() else {
        return Media::Other;
    };
    let kind = value.split(';').next().unwrap_or_default().trim();
    if kind.eq_ignore_ascii_case("text/event-stream") {
        Media::Sse
    } else if kind.is_empty() || kind.eq_ignore_ascii_case("application/octet-stream") {
        Media::Untyped
    } else {
        Media::Other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sniff {
    /// 첫 줄이 아직 끝나지 않았고 SSE 필드가 될 수 있다.
    Pending,
    Sse,
    NotSse,
}

/// 타입 없는 identity 본문의 앞부분(`held`)으로 SSE 여부를 정한다. 맨 앞 BOM 하나와
/// 앞쪽 빈 줄을 건너뛴 첫 줄이 `event:`, `data:`, `:`, `id:`, `retry:`로 시작하면 SSE다.
pub(super) fn sniff(held: &[u8]) -> Sniff {
    if held.len() < BOM.len() && BOM.starts_with(held) {
        return Sniff::Pending;
    }
    let body = held.strip_prefix(BOM).unwrap_or(held);
    let start = body
        .iter()
        .position(|b| !matches!(b, b'\r' | b'\n'))
        .unwrap_or(body.len());
    let rest = &body[start..];
    match rest.iter().position(|b| matches!(b, b'\r' | b'\n')) {
        Some(end) => verdict(SSE_FIELDS.iter().any(|f| rest[..end].starts_with(f))),
        None if held.len() >= SNIFF_LIMIT => {
            verdict(SSE_FIELDS.iter().any(|f| rest.starts_with(f)))
        }
        // 줄 끝이 아직 오지 않았다. 지금까지의 바이트가 어떤 필드의 앞부분이거나
        // 이미 필드로 시작하면 기다리고, 그럴 수 없으면 바로 SSE가 아니다.
        None if SSE_FIELDS
            .iter()
            .any(|f| f.starts_with(rest) || rest.starts_with(f)) =>
        {
            Sniff::Pending
        }
        None => Sniff::NotSse,
    }
}

fn verdict(sse: bool) -> Sniff {
    if sse { Sniff::Sse } else { Sniff::NotSse }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_encoding_drops_identity_tokens_and_rejects_stacks() {
        for (values, expected) in [
            (vec![], Some("identity")),
            (vec!["identity"], Some("identity")),
            (vec!["identity", "identity"], Some("identity")),
            (vec!["identity, gzip"], Some("gzip")),
            (vec!["GZIP"], Some("gzip")),
            (vec!["gzip", "identity"], Some("gzip")),
            (vec!["gzip, br"], None),
            (vec!["gzip", "gzip"], None),
        ] {
            let mut headers = HeaderMap::new();
            for value in &values {
                headers.append("content-encoding", value.parse().unwrap());
            }
            assert_eq!(
                effective_encoding(&headers).as_deref(),
                expected,
                "{values:?}"
            );
        }
    }

    #[test]
    fn media_kind() {
        for (value, expected) in [
            (None, Media::Untyped),
            (Some(""), Media::Untyped),
            (Some("application/octet-stream"), Media::Untyped),
            (Some("text/event-stream; charset=utf-8"), Media::Sse),
            (Some("TEXT/EVENT-STREAM"), Media::Sse),
            (Some("application/json"), Media::Other),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(value) = value {
                headers.insert("content-type", value.parse().unwrap());
            }
            assert_eq!(media(&headers), expected, "{value:?}");
        }
    }

    #[test]
    fn sniff_decides_from_the_first_line_only() {
        for (bytes, expected) in [
            (b"".as_slice(), Sniff::Pending),
            (b"\n\n", Sniff::Pending),
            (b"d", Sniff::Pending),
            (b"data: {\"type\":", Sniff::Pending),
            (b"data: {}\n", Sniff::Sse),
            (b"\r\n\r\nevent: x\r\n", Sniff::Sse),
            (b": keepalive\n", Sniff::Sse),
            (b"id: 1\n", Sniff::Sse),
            (b"retry: 5\n", Sniff::Sse),
            (b"{", Sniff::NotSse),
            (b"{\"error\":{}}", Sniff::NotSse),
            (b"dat\n", Sniff::NotSse),
            (b"\xEF", Sniff::Pending),
            (b"\xEF\xBB\xBFdata: {}\n", Sniff::Sse),
            (b"\xEF\xBB\xBF{", Sniff::NotSse),
            // BOM은 스트림 맨 앞에서만 벗긴다.
            (b"\n\xEF\xBB\xBFdata: {}\n", Sniff::NotSse),
        ] {
            assert_eq!(
                sniff(bytes),
                expected,
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
        let mut long = b"data: ".to_vec();
        long.resize(SNIFF_LIMIT + 10, b'x');
        assert_eq!(sniff(&long), Sniff::Sse);
        let mut long = b"x".to_vec();
        long.resize(SNIFF_LIMIT + 10, b'x');
        assert_eq!(sniff(&long), Sniff::NotSse);
    }
}
