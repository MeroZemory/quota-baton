//! Anthropic Messages cost guard. Source: https://platform.claude.com/docs/en/about-claude/pricing
//! (checked 2026-12-18). Rates are thousandths of a micro-dollar per token.
use serde_json::{Map, Value};

#[derive(Clone, Copy)]
struct Price {
    input: u64,
    five: u64,
    hour: u64,
    read: u64,
    output: u64,
}

fn price(model: &str, input: u64) -> Option<Price> {
    let (input, five, hour, read, output) = match model {
        "claude-opus-5-5" => (4000, 5000, 8000, 200, 20000),
        "claude-sonnet-5-5" => (2000, 2500, 4000, 100, 10000),
        "claude-fable-5-2" => (8000, 10000, 16000, 200, 40000),
        "claude-haiku-5-5" if input <= 100_000 => (100, 125, 200, 10, 500),
        "claude-haiku-5-5" => (500, 625, 1000, 50, 2500),
        "claude-opus-5"
        | "claude-opus-4-8"
        | "claude-opus-4-7"
        | "claude-opus-4-6"
        | "claude-opus-4-5"
        | "claude-opus-4-5-20251101" => (5000, 6250, 10000, 500, 25000),
        "claude-sonnet-5" => (2000, 2500, 4000, 200, 10000),
        "claude-sonnet-4-6" => (3000, 3750, 6000, 300, 15000),
        "claude-haiku-4-5" | "claude-haiku-4-5-20251001" => (1000, 1250, 2000, 100, 5000),
        _ => return None,
    };
    Some(Price {
        input,
        five,
        hour,
        read,
        output,
    })
}

pub struct Plan {
    pub model: String,
    pub count_body: Vec<u8>,
    pub stream: bool,
    uses_cache: bool,
    max_tokens: u64,
    global: bool,
}

fn fields(obj: &Map<String, Value>, allowed: &[&str]) -> bool {
    obj.keys().all(|key| allowed.contains(&key.as_str()))
}

fn optional_choice(obj: &Map<String, Value>, key: &str, allowed: &[&str]) -> bool {
    obj.get(key)
        .is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| allowed.contains(&s)))
}

// Validate protocol blocks, without mistaking arbitrary tool arguments and
// schemas for API parameters. Server tools and externally loaded content are
// never eligible. The free count endpoint validates the remaining schema.
fn local_content(value: &Value) -> bool {
    if value.is_string() {
        return true;
    }
    value.as_array().is_some_and(|blocks| {
        blocks
            .iter()
            .all(|block| match block.get("type").and_then(Value::as_str) {
                Some("text" | "tool_use" | "thinking" | "redacted_thinking" | "tool_reference") => {
                    true
                }
                Some("tool_result") => block.get("content").is_none_or(local_content),
                Some("image" | "document") => {
                    block.pointer("/source/type").and_then(Value::as_str) == Some("base64")
                }
                _ => false,
            })
    })
}

pub fn inspect(body: &[u8]) -> Option<Plan> {
    let doc = crate::json_unique::from_slice(body).ok()?;
    let obj = doc.as_object()?;
    // Only inputs accepted by count_tokens, plus known Messages-only settings.
    const COUNT: &[&str] = &[
        "model",
        "messages",
        "system",
        "tools",
        "tool_choice",
        "thinking",
        "cache_control",
        "output_config",
        "speed",
    ];
    const OTHER: &[&str] = &[
        "max_tokens",
        "stream",
        "metadata",
        "temperature",
        "top_p",
        "top_k",
        "stop_sequences",
        "service_tier",
        "inference_geo",
        "diagnostics",
        "context_management",
    ];
    if !obj
        .keys()
        .all(|k| COUNT.contains(&k.as_str()) || OTHER.contains(&k.as_str()))
    {
        return None;
    }
    let model = obj.get("model")?.as_str()?.to_owned();
    price(&model, 0)?;
    let max_tokens = obj.get("max_tokens")?.as_u64()?;
    if max_tokens == 0
        || !optional_choice(obj, "speed", &["standard"])
        || !optional_choice(obj, "service_tier", &["standard_only"])
        || !optional_choice(obj, "inference_geo", &["global"])
    {
        return None;
    }
    // Context editing only removes history, so count the original prompt. Do
    // not enable compaction, which can perform an additional billed generation.
    // https://platform.claude.com/docs/en/build-with-claude/context-editing
    if let Some(context) = obj.get("context_management").filter(|v| !v.is_null())
        && (!fields(context.as_object()?, &["edits"])
            || !context.get("edits")?.as_array()?.iter().all(|edit| {
                matches!(
                    edit.get("type").and_then(Value::as_str),
                    Some("clear_tool_uses_20250919" | "clear_thinking_20251015")
                )
            }))
    {
        return None;
    }
    let stream = match obj.get("stream") {
        None => false,
        Some(v) => v.as_bool()?,
    };
    for message in obj.get("messages")?.as_array()? {
        if !fields(message.as_object()?, &["role", "content", "output_config"])
            || !local_content(message.get("content")?)
        {
            return None;
        }
    }
    if obj.get("system").is_some_and(|s| !local_content(s)) {
        return None;
    }
    if let Some(tools) = obj.get("tools") {
        for tool in tools.as_array()? {
            let tool = tool.as_object()?;
            if !fields(
                tool,
                &[
                    "type",
                    "name",
                    "description",
                    "input_schema",
                    "cache_control",
                    "strict",
                    "defer_loading",
                    "allowed_callers",
                    "input_examples",
                ],
            ) || !optional_choice(tool, "type", &["custom"])
                || !tool.get("input_schema").is_some_and(Value::is_object)
                || tool.get("allowed_callers").is_some_and(|v| {
                    !v.as_array()
                        .is_some_and(|a| a.iter().all(|v| v.as_str() == Some("direct")))
                })
            {
                return None;
            }
        }
    }
    let count: Map<String, Value> = obj
        .iter()
        .filter(|(k, _)| COUNT.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Some(Plan {
        uses_cache: body.windows(15).any(|w| w == br#""cache_control""#),
        model,
        max_tokens,
        stream,
        global: obj.get("inference_geo").and_then(Value::as_str) == Some("global"),
        count_body: serde_json::to_vec(&count).ok()?,
    })
}

#[derive(Default)]
struct Usage {
    cache_writes_seen: bool,
    cache_reads_seen: bool,
    input: Option<u64>,
    output: Option<u64>,
    writes: u64,
    reads: u64,
    split: Option<(u64, u64)>,
    global: Option<bool>,
}

impl Usage {
    fn merge(&mut self, value: &Value) -> Option<()> {
        let obj = value.as_object()?;
        if !fields(
            obj,
            &[
                "input_tokens",
                "output_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "cache_creation",
                "output_tokens_details",
                "server_tool_use",
                "service_tier",
                "speed",
                "inference_geo",
            ],
        ) || !optional_choice(obj, "speed", &["standard"])
            || !optional_choice(obj, "service_tier", &["standard"])
            || !optional_choice(obj, "inference_geo", &["global", "us"])
        {
            return None;
        }
        if let Some(server) = obj.get("server_tool_use").filter(|v| !v.is_null())
            && (!fields(
                server.as_object()?,
                &["web_search_requests", "web_fetch_requests"],
            ) || !server.as_object()?.values().all(|v| v.as_u64() == Some(0)))
        {
            return None;
        }
        self.cache_reads_seen |= obj
            .get("cache_read_input_tokens")
            .is_some_and(Value::is_u64);
        self.cache_writes_seen |= obj
            .get("cache_creation_input_tokens")
            .is_some_and(Value::is_u64);
        for (key, target) in [
            ("input_tokens", &mut self.input),
            ("output_tokens", &mut self.output),
        ] {
            if let Some(v) = obj.get(key).filter(|v| !v.is_null()) {
                let n = v.as_u64()?;
                if target.is_some_and(|old| n < old) {
                    return None;
                }
                *target = Some(n);
            }
        }
        for (key, target) in [
            ("cache_creation_input_tokens", &mut self.writes),
            ("cache_read_input_tokens", &mut self.reads),
        ] {
            if let Some(v) = obj.get(key).filter(|v| !v.is_null()) {
                let n = v.as_u64()?;
                if n < *target {
                    return None;
                }
                *target = n;
            }
        }
        if let Some(split) = obj.get("cache_creation").filter(|v| !v.is_null()) {
            if !fields(
                split.as_object()?,
                &["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"],
            ) {
                return None;
            }
            self.split = Some((
                split.get("ephemeral_5m_input_tokens")?.as_u64()?,
                split.get("ephemeral_1h_input_tokens")?.as_u64()?,
            ));
        }
        if let Some(geo) = obj.get("inference_geo").and_then(Value::as_str) {
            let global = geo == "global";
            if self.global.is_some_and(|previous| previous != global) {
                return None;
            }
            self.global = Some(global);
        }
        Some(())
    }
}

// u128 keeps all intermediate products exact, and the result rounds UP to a
// whole micro-dollar. For omitted geo on modern models the workspace can use US.
fn charge(cost: u128, global: bool) -> Option<u64> {
    let micro = if global {
        cost.div_ceil(1000)
    } else {
        (cost * 11).div_ceil(10_000)
    };
    micro.try_into().ok()
}

impl Plan {
    pub fn reserve(&self, input_tokens: u64) -> Option<u64> {
        // Provider count is a close estimate, not a contractual upper bound.
        // Reserve 10% plus 1024 tokens, all at 1h write price, and full max_tokens.
        let input = input_tokens
            .checked_add(input_tokens.div_ceil(10))?
            .checked_add(1024)?;
        let p = price(&self.model, input)?;
        charge(
            u128::from(input) * u128::from(p.hour)
                + u128::from(self.max_tokens) * u128::from(p.output),
            self.global,
        )
    }

    fn usage_cost(&self, usage: Usage) -> Option<u64> {
        if self.uses_cache && !(usage.cache_reads_seen && usage.cache_writes_seen) {
            return None;
        }
        let total = usage
            .input?
            .checked_add(usage.writes)?
            .checked_add(usage.reads)?;
        let p = price(&self.model, total)?;
        let output = usage.output?;
        // A missing/inconsistent TTL breakdown never earns a cheaper write rate.
        if let Some((five, hour)) = usage.split
            && five.checked_add(hour)? > usage.writes
        {
            return None;
        }
        let (five, hour) = usage
            .split
            .filter(|(five, hour)| five.checked_add(*hour) == Some(usage.writes))
            .unwrap_or((0, usage.writes));
        charge(
            u128::from(usage.input?) * u128::from(p.input)
                + u128::from(five) * u128::from(p.five)
                + u128::from(hour) * u128::from(p.hour)
                + u128::from(usage.reads) * u128::from(p.read)
                + u128::from(output) * u128::from(p.output),
            usage.global.unwrap_or(self.global),
        )
    }

    fn start(&self, message: &Value, usage: &mut Usage) -> Option<()> {
        if message.get("type").and_then(Value::as_str) != Some("message")
            || message.get("model")?.as_str()? != self.model
        {
            return None;
        }
        usage.merge(message.get("usage")?)
    }

    /// None means that the reservation must be retained: truncated, errored or
    /// otherwise unpriced response. Only complete responses settle downward.
    pub fn settle(&self, response: &[u8]) -> Option<u64> {
        let mut usage = Usage::default();
        if !self.stream {
            let message = crate::json_unique::from_slice(response).ok()?;
            self.start(&message, &mut usage)?;
            message.get("stop_reason")?.as_str()?;
            return self.usage_cost(usage);
        }
        let text = std::str::from_utf8(response).ok()?;
        let (mut started, mut delta, mut stopped) = (false, false, false);
        let mut event = None;
        let mut data = String::new();
        for line in text.split_inclusive('\n') {
            let line = line.strip_suffix('\n')?.trim_end_matches('\r');
            if line.is_empty() {
                if data.is_empty() {
                    event = None;
                    continue;
                }
                let value = crate::json_unique::from_slice(data.as_bytes()).ok()?;
                let kind = value.get("type")?.as_str()?;
                if event.is_some_and(|event| event != kind) || stopped {
                    return None;
                }
                match kind {
                    "ping" => {}
                    "message_start" if !started => {
                        self.start(value.get("message")?, &mut usage)?;
                        started = true;
                    }
                    "message_delta" if started => {
                        let incoming = value.get("usage")?;
                        incoming.get("output_tokens")?.as_u64()?;
                        usage.merge(incoming)?;
                        delta = true;
                    }
                    "message_stop" if delta => stopped = true,
                    "content_block_start" if started && !delta => {
                        let kind = value.pointer("/content_block/type")?.as_str()?;
                        if !matches!(kind, "text" | "thinking" | "redacted_thinking" | "tool_use") {
                            return None;
                        }
                    }
                    "content_block_delta" | "content_block_stop" if started && !delta => {}
                    _ => return None,
                }
                event = None;
                data.clear();
            } else if let Some(value) = line.strip_prefix("data:") {
                data.push_str(value.trim_start());
                data.push('\n');
            } else if let Some(value) = line.strip_prefix("event:") {
                if event.replace(value.trim()).is_some() {
                    return None;
                }
            } else if !line.starts_with(':') {
                return None;
            }
        }
        if !stopped || !data.is_empty() || event.is_some() {
            return None;
        }
        self.usage_cost(usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan(model: &str, stream: bool) -> Plan {
        inspect(
            &serde_json::to_vec(&json!({
                "model": model, "max_tokens": 1000, "messages": [
                    {"role": "user", "content": "hello"}
                ], "stream": stream, "inference_geo": "global"
            }))
            .unwrap(),
        )
        .unwrap()
    }

    fn response(model: &str, usage: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "type": "message", "model": model, "stop_reason": "end_turn", "usage": usage,
            "content": []
        }))
        .unwrap()
    }

    #[test]
    fn inspect_counts_normal_local_tools_and_rejects_unpriced_requests() {
        let mut body = json!({
            "model": "claude-opus-5-5", "max_tokens": 123,
            "messages": [{"role": "assistant", "content": [
                {"type": "tool_use", "name": "Read", "id": "x", "input": {"type":"arbitrary"}}
            ]}, {"role":"user", "content": [{"type":"tool_result","tool_use_id":"x","content":"file"}]}],
            "tools": [{"name":"Read","description":"Read a file","input_schema":{"type":"object"}}],
            "system": [{"type":"text","text":"system","cache_control":{"type":"ephemeral","ttl":"1h"}}],
            "thinking": {"type":"adaptive"}, "output_config":{"effort":"high"},
            "stream": true, "metadata":{"user_id":"abc"}
        });
        let p = inspect(&serde_json::to_vec(&body).unwrap()).unwrap();
        let count: Value = serde_json::from_slice(&p.count_body).unwrap();
        assert_eq!(count["tools"], body["tools"]);
        assert_eq!(count["thinking"], body["thinking"]);
        assert_eq!(count["output_config"], body["output_config"]);
        assert!(count.get("metadata").is_none());
        assert!(count.get("stream").is_none());
        assert!(count.get("max_tokens").is_none());
        for (key, value) in [
            ("speed", json!("fast")),
            ("model", json!("claude-unknown")),
            ("inference_geo", json!("us")),
            ("service_tier", json!("auto")),
            ("max_tokens", json!(0)),
            ("container", json!("skill-container")),
            ("mcp_servers", json!([])),
            (
                "tools",
                json!([{"type":"web_search_20250305","name":"web_search"}]),
            ),
            (
                "messages",
                json!([{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://example.invalid"}}]}]),
            ),
        ] {
            let previous = body.as_object_mut().unwrap().insert(key.into(), value);
            assert!(
                inspect(&serde_json::to_vec(&body).unwrap()).is_none(),
                "{key}"
            );
            match previous {
                Some(previous) => {
                    body[key] = previous;
                }
                None => {
                    body.as_object_mut().unwrap().remove(key);
                }
            }
        }
        assert!(
            inspect(
                br#"{"model":"claude-opus-5-5","max_tokens":8,"messages":[],"max_tokens":100}"#
            )
            .is_none()
        );
    }

    #[test]
    fn reserves_margin_full_output_and_worst_cache_rate() {
        let p = plan("claude-opus-5-5", false);
        assert_eq!(p.reserve(100_000), Some(908_192));
        assert_eq!(p.reserve(u64::MAX), None);
        let haiku = plan("claude-haiku-5-5", false);
        // Margin crosses the 100k threshold; every token uses the high rate.
        assert_eq!(haiku.reserve(91_000), Some(103_624));
        let p = inspect(br#"{"model":"claude-opus-5-5","max_tokens":1000,"messages":[{"role":"user","content":"hi"}]}"#).unwrap();
        assert_eq!(p.reserve(100_000), Some(999_012));
    }

    #[test]
    fn settlement_prices_cache_split_and_rounds_up() {
        for (model, expected) in [
            ("claude-opus-5-5", 6200),
            ("claude-sonnet-5-5", 3100),
            ("claude-fable-5-2", 12_200),
            ("claude-haiku-5-5", 160),
        ] {
            let usage = json!({
                "input_tokens":100, "output_tokens":100, "cache_read_input_tokens":1000,
                "cache_creation_input_tokens":600,
                "cache_creation":{"ephemeral_5m_input_tokens":400,"ephemeral_1h_input_tokens":200}
            });
            let p = plan(model, false);
            assert_eq!(p.settle(&response(model, usage)), Some(expected), "{model}");
        }
        let model = "claude-haiku-5-5";
        let p = plan(model, false);
        assert_eq!(
            p.settle(&response(
                model,
                json!({"input_tokens":1,"output_tokens":1})
            )),
            Some(1)
        );
        let p = plan("claude-opus-5-5", false);
        assert_eq!(
            p.settle(&response(
                &p.model,
                json!({
                    "input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":100
                })
            )),
            Some(824)
        );
        assert_eq!(
            p.settle(&response(
                model,
                json!({"input_tokens":1,"output_tokens":1})
            )),
            None
        );
        assert_eq!(
            p.settle(&response(
                &p.model,
                json!({"input_tokens":1,"output_tokens":1,"speed":"fast"})
            )),
            None
        );
    }

    #[test]
    fn sse_requires_matching_complete_terminal_turn() {
        let p = plan("claude-opus-5-5", true);
        let sse = concat!(
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":",
            "{\"type\":\"message\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":1,\"cache_read_input_tokens\":500}}}\r\n\r\n",
            "event: message_delta\r\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":10}}\r\n\r\n",
            "event: message_stop\r\ndata: {\"type\":\"message_stop\"}\r\n\r\n"
        );
        assert_eq!(p.settle(sse.as_bytes()), Some(700));
        let truncated = sse.split("event: message_stop").next().unwrap();
        assert_eq!(p.settle(truncated.as_bytes()), None);
        let error = format!("{truncated}event: error\ndata: {{\"type\":\"error\"}}\n\n");
        assert_eq!(p.settle(error.as_bytes()), None);
        assert_eq!(p.settle(sse.trim_end().as_bytes()), None);
    }
}
