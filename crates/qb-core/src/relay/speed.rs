//! Codex CLI sends Fast as priority and omits service_tier for standard.
//! Edit only that member. In particular, tool arguments, opaque identifiers,
//! large numbers, escapes and the retained bytes for retries must survive.
use axum::http::HeaderMap;
use serde::de::{DeserializeOwned, IgnoredAny};

pub(super) fn is_reviewer(headers: &HeaderMap) -> bool {
    headers
        .get("x-codex-guardian")
        .is_some_and(|v| v == "reviewer")
}

fn skip_space(input: &[u8], pos: &mut usize) -> Option<u8> {
    while let Some(&ch) = input.get(*pos) {
        if !matches!(ch, b' ' | b'\r' | b'\n' | b'\t') {
            return Some(ch);
        }
        *pos += 1;
    }
    None
}

fn read<T: DeserializeOwned>(input: &[u8], pos: &mut usize) -> Option<T> {
    let mut items = serde_json::Deserializer::from_slice(&input[*pos..]).into_iter::<T>();
    let item = items.next()?.ok()?;
    *pos += items.byte_offset();
    Some(item)
}

pub(super) fn rewrite(input: &[u8], tier: &str) -> Option<Vec<u8>> {
    let mut pos = 0;
    if skip_space(input, &mut pos)? != b'{' {
        return None;
    }
    pos += 1;
    let mut previous_comma = None;
    let mut member = None;
    let mut ch = skip_space(input, &mut pos)?;
    let empty = ch == b'}';
    if !empty {
        loop {
            let key_start = pos;
            let key: String = read(input, &mut pos)?;
            if skip_space(input, &mut pos)? != b':' {
                return None;
            }
            pos += 1;
            skip_space(input, &mut pos)?;
            let start = pos;
            read::<IgnoredAny>(input, &mut pos)?;
            let end = pos;
            ch = skip_space(input, &mut pos)?;
            if key == "service_tier" {
                if member.is_some() {
                    return None;
                }
                let remove = match previous_comma {
                    Some(comma) => comma..end,
                    None if ch == b',' => key_start..pos + 1,
                    None => key_start..end,
                };
                member = Some((start..end, remove));
            }
            match ch {
                b'}' => break,
                b',' => {
                    previous_comma = Some(pos);
                    pos += 1;
                    skip_space(input, &mut pos)?;
                }
                _ => return None,
            }
        }
    }
    let close = pos;
    pos += 1;
    if skip_space(input, &mut pos).is_some() {
        return None;
    }
    let (range, replacement): (_, &[u8]) = match (tier, member) {
        ("priority", Some((value, _))) => (value, br#""priority""#),
        ("priority", None) if empty => (close..close, br#""service_tier":"priority""#),
        ("priority", None) => (close..close, br#","service_tier":"priority""#),
        ("default", Some((_, remove))) => (remove, b""),
        ("default", None) => return Some(input.to_vec()),
        _ => return None,
    };
    let mut output = Vec::with_capacity(input.len() - range.len() + replacement.len());
    output.extend_from_slice(&input[..range.start]);
    output.extend_from_slice(replacement);
    output.extend_from_slice(&input[range.end..]);
    Some(output)
}

// Keep the model hint, but never forward a conflicting tier. Don't add
// headers on transports that did not send a routing hint.
pub(super) fn adjust_hint(headers: &mut HeaderMap, tier: &str) {
    const KEY: &str = "x-codex-routing-hint";
    let Some(old) = headers.remove(KEY) else {
        return;
    };
    let Ok(hint) = old.to_str() else { return };
    let mut parts = hint
        .split(';')
        .filter(|part| !part.starts_with("tier="))
        .collect::<Vec<_>>();
    if tier == "priority" {
        parts.push("tier=priority");
    }
    if !parts.is_empty()
        && let Ok(value) = parts.join(";").parse()
    {
        headers.insert(KEY, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_edit_preserves_nested_payload_and_precise_numbers() {
        let body = br#" { "input":[{"service_tier":true,"data":"},\"x","id":987654321987654321987654321}], "service\u005ftier": "flex" , "flag":false } "#;
        let result = rewrite(body, "priority").unwrap();
        assert_eq!(
            String::from_utf8(result).unwrap(),
            String::from_utf8_lossy(body).replace("flex", "priority")
        );
        let plain = rewrite(body, "default").unwrap();
        assert_eq!(plain, br#" { "input":[{"service_tier":true,"data":"},\"x","id":987654321987654321987654321}] , "flag":false } "#);
    }

    #[test]
    fn speed_edit_all_member_positions_and_invalid_input() {
        for input in [
            r#" {"service_tier":"priority"} "#,
            r#" {"service_tier": "priority", "n":2} "#,
            r#" {"n":2,"service_tier":null} "#,
            r#" {"n":2, "service_tier":false,"m":3} "#,
        ] {
            let mut expected: serde_json::Value = serde_json::from_str(input).unwrap();
            expected.as_object_mut().unwrap().remove("service_tier");
            let output = rewrite(input.as_bytes(), "default").unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output).unwrap(),
                expected
            );
            assert_eq!(rewrite(&output, "default").unwrap(), output);
            let fast = rewrite(&output, "priority").unwrap();
            expected["service_tier"] = "priority".into();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&fast).unwrap(),
                expected
            );
        }
        for input in [
            "",
            "[]",
            "{",
            r#"{"a":3,}"#,
            "{}{}",
            r#"{"service_tier":0,"service_tier":1}"#,
        ] {
            assert!(rewrite(input.as_bytes(), "priority").is_none());
        }
    }

    #[test]
    fn speed_hint_matches_the_wire() {
        let mut headers = HeaderMap::new();
        let key = "x-codex-routing-hint";
        adjust_hint(&mut headers, "priority");
        assert!(headers.is_empty());
        headers.insert(key, "model=m;tier=flex".parse().unwrap());
        adjust_hint(&mut headers, "priority");
        assert_eq!(headers[key], "model=m;tier=priority");
        adjust_hint(&mut headers, "default");
        assert_eq!(headers[key], "model=m");
    }
}
