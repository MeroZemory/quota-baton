//! Tool-call count of one provider reply for the ledger (C12). Only the number
//! leaves this module, never a name, argument, ID or item type.
use serde_json::Value;

/// Items the model emitted to have a tool run, by the client or by the
/// provider. Results of such calls are separate items and are not counted.
fn counts(kind: &str) -> Option<bool> {
    match kind {
        // Claude content blocks.
        "tool_use" | "server_tool_use" | "mcp_tool_use" => Some(true),
        "text"
        | "thinking"
        | "redacted_thinking"
        | "web_search_tool_result"
        | "web_fetch_tool_result"
        | "code_execution_tool_result"
        | "bash_code_execution_tool_result"
        | "text_editor_code_execution_tool_result"
        | "tool_search_tool_result"
        | "advisor_tool_result"
        | "mcp_tool_result"
        | "mcp_tool_listing"
        | "container_upload"
        | "fallback" => Some(false),
        // Codex Responses output items.
        "function_call"
        | "custom_tool_call"
        | "local_shell_call"
        | "shell_call"
        | "apply_patch_call"
        | "tool_search_call"
        | "web_search_call"
        | "file_search_call"
        | "computer_call"
        | "code_interpreter_call"
        | "image_generation_call"
        | "mcp_call"
        | "clock_call"
        | "video_read_call"
        | "video_metadata_call"
        | "program" => Some(true),
        "message"
        | "agent_message"
        | "reasoning"
        | "reasoning_deadline"
        | "current_time_reminder"
        | "compaction_summary"
        | "context_compaction"
        | "configuration_update"
        | "additional_tools"
        | "mcp_list_tools"
        | "mcp_approval_request"
        | "mcp_approval_response"
        | "function_call_output"
        | "custom_tool_call_output"
        | "local_shell_call_output"
        | "shell_call_output"
        | "apply_patch_call_output"
        | "tool_search_output"
        | "computer_call_output"
        | "clock_call_output"
        | "video_read_call_output"
        | "video_metadata_call_output"
        | "program_output" => Some(false),
        // Both providers.
        "compaction" => Some(false),
        _ => None,
    }
}

/// Running count over the events of one reply. It is known only from the
/// reply's start event and only while every event and item type is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::relay) struct ReplyTools {
    count: Option<u32>,
}

impl ReplyTools {
    pub(in crate::relay) const fn new() -> Self {
        Self { count: None }
    }

    pub(in crate::relay) fn event(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("message_start" | "response.created") => self.count = Some(0),
            Some("content_block_start") => self.item(&event["content_block"]),
            Some("response.output_item.done") => self.item(&event["item"]),
            Some(_) => {}
            None => self.unreadable(),
        }
    }

    /// An event that was not parsed may have been a tool call.
    pub(in crate::relay) fn unreadable(&mut self) {
        self.count = None;
    }

    pub(in crate::relay) fn count(self) -> Option<u32> {
        self.count
    }

    fn item(&mut self, item: &Value) {
        self.count = self.count.and_then(|count| {
            let one = counts(item["type"].as_str()?)?;
            count.checked_add(u32::from(one))
        });
    }

    /// A whole non-streamed reply. Other JSON bodies have no tool count.
    pub(in crate::relay) fn of_body(body: &Value) -> Option<u32> {
        let items = if body["type"] == "message" {
            &body["content"]
        } else if body["object"] == "response" && body["status"] == "completed" {
            &body["output"]
        } else {
            return None;
        };
        let mut tools = Self { count: Some(0) };
        for item in items.as_array()? {
            tools.item(item);
        }
        tools.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stream(events: &[Value]) -> Option<u32> {
        let mut tools = ReplyTools::new();
        for event in events {
            tools.event(event);
        }
        tools.count()
    }

    fn block(kind: &str) -> Value {
        json!({"type":"content_block_start","index":0,"content_block":{"type":kind}})
    }

    fn done(kind: &str) -> Value {
        json!({"type":"response.output_item.done","item":{"type":kind}})
    }

    #[test]
    fn client_and_provider_tools_count_once_and_results_do_not() {
        let start = json!({"type":"message_start","message":{}});
        assert_eq!(stream(&[start.clone(), block("text")]), Some(0));
        assert_eq!(
            stream(&[
                start.clone(),
                block("thinking"),
                block("tool_use"),
                block("server_tool_use"),
                block("web_search_tool_result"),
                block("mcp_tool_use"),
                block("mcp_tool_result"),
            ]),
            Some(3)
        );
        let created = json!({"type":"response.created","response":{}});
        assert_eq!(stream(&[created.clone(), done("message")]), Some(0));
        assert_eq!(
            stream(&[
                created,
                done("reasoning"),
                // The added event of the same item must not count it twice.
                json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
                done("function_call"),
                done("custom_tool_call"),
                done("web_search_call"),
                done("compaction"),
            ]),
            Some(3)
        );
    }

    #[test]
    fn unknown_or_missing_evidence_has_no_count() {
        let start = json!({"type":"message_start"});
        assert_eq!(stream(&[block("tool_use")]), None, "no start event");
        for gap in [
            block("future_block"),
            json!({"type":"content_block_start"}),
            json!({"unnamed":true}),
        ] {
            assert_eq!(stream(&[start.clone(), gap, block("tool_use")]), None);
        }
        // A new reply on the same stream starts from its own zero.
        assert_eq!(stream(&[block("future_block"), start]), Some(0));
    }

    #[test]
    fn whole_bodies_count_only_for_a_finished_reply() {
        let claude = json!({"type":"message","content":[{"type":"text"},{"type":"tool_use"}]});
        assert_eq!(ReplyTools::of_body(&claude), Some(1));
        let codex = json!({"object":"response","status":"completed","output":[]});
        assert_eq!(ReplyTools::of_body(&codex), Some(0));
        for body in [
            json!({"type":"message","content":[{"type":"future_block"}]}),
            json!({"object":"response","status":"incomplete","output":[]}),
            json!({"object":"response.compaction","output":[]}),
            json!({"input_tokens":10}),
        ] {
            assert_eq!(ReplyTools::of_body(&body), None);
        }
    }
}
