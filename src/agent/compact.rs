//! Keeps a long conversation inside the model's context window: older messages are replaced by
//! a summary the model writes. The summary format is pi's (MIT).

use serde_json::{Value, json};

/// Room kept free for the next reply, at its largest.
pub const RESERVE: u64 = 32_768;
/// Recent messages kept as they are, in tokens.
const KEEP_RECENT: usize = 20_000;

pub const SYSTEM: &str = "You are a context summarization assistant. Read the conversation between a user and an AI coding agent and produce a structured summary in the exact format specified. Do NOT continue the conversation. Do NOT respond to any questions in it. ONLY output the summary.";

const PROMPT: &str = "The conversation above is to be summarized. If it starts with an earlier summary, preserve its information and update it. Create a structured context checkpoint that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by the user, or \"(none)\"]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue, or \"(none)\"]

Keep each section concise. Preserve exact file paths, function names, and error messages.";

/// About four bytes per token; an image counts as a fixed 1200.
fn tokens(v: &Value) -> usize {
    match v {
        Value::Object(o) if o.get("type").is_some_and(|t| t == "image") => 1200,
        Value::Object(o) => o.values().map(tokens).sum(),
        Value::Array(a) => a.iter().map(tokens).sum(),
        Value::String(s) => s.len().div_ceil(4),
        _ => 1,
    }
}

pub fn estimate(messages: &[Value]) -> usize {
    messages.iter().map(tokens).sum()
}

fn has_tool_result(m: &Value) -> bool {
    m["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"))
}

/// Where the kept part begins. A tool result must stay with its call, so the cut never falls
/// before a message that holds one. `None`: nothing to gain.
pub fn cut_point(messages: &[Value], keep: usize) -> Option<usize> {
    let mut kept = 0;
    let mut cut = None;
    for i in (1..messages.len()).rev() {
        kept += tokens(&messages[i]);
        // The newest messages stay however large they are.
        if kept > keep && cut.is_some() {
            break;
        }
        if !has_tool_result(&messages[i]) {
            cut = Some(i);
        }
    }
    cut.filter(|&c| c > 1 || !is_summary(&messages[0]))
}

pub fn default_cut(messages: &[Value], window: u64) -> Option<usize> {
    cut_point(messages, KEEP_RECENT.min(window as usize / 4))
}

fn is_summary(m: &Value) -> bool {
    m["content"][0]["text"].as_str().is_some_and(|t| t.starts_with(SUMMARY_START))
}

/// The messages as plain text, long tool results shortened.
fn serialize(messages: &[Value]) -> String {
    let clip = |s: &str| match s.char_indices().nth(2000) {
        Some((i, _)) => format!("{}… [{} more bytes]", &s[..i], s.len() - i),
        None => s.to_owned(),
    };
    let mut out = Vec::new();
    for m in messages {
        let who = if m["role"] == "assistant" { "Assistant" } else { "User" };
        for b in m["content"].as_array().into_iter().flatten() {
            match b["type"].as_str().unwrap_or("") {
                "text" => out.push(format!("[{who}]: {}", b["text"].as_str().unwrap_or(""))),
                "tool_use" => {
                    out.push(format!("[Assistant tool call]: {}({})", b["name"].as_str().unwrap_or(""), clip(&b["input"].to_string())))
                }
                "tool_result" => {
                    let parts = b["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str());
                    out.push(format!("[Tool result]: {}", clip(&parts.collect::<Vec<_>>().join("\n"))));
                }
                "image" => out.push(format!("[{who}]: (image)")),
                _ => {}
            }
        }
    }
    out.join("\n\n")
}

pub fn request(old: &[Value]) -> Vec<Value> {
    let text = format!("<conversation>\n{}\n</conversation>\n\n{PROMPT}", serialize(old));
    vec![json!({ "role": "user", "content": [{ "type": "text", "text": text }] })]
}

const SUMMARY_START: &str = "The conversation history before this point was compacted into the following summary:";

/// The conversation with everything before `cut` replaced by `summary`.
pub fn replace(messages: &[Value], cut: usize, summary: &str) -> Vec<Value> {
    let block = json!({ "type": "text", "text": format!("{SUMMARY_START}\n\n<summary>\n{summary}\n</summary>") });
    let mut rest = messages[cut..].to_vec();
    match rest.first_mut().filter(|m| m["role"] == "user").and_then(|m| m["content"].as_array_mut()) {
        Some(content) => content.insert(0, block),
        None => rest.insert(0, json!({ "role": "user", "content": [block] })),
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(role: &str, t: &str) -> Value {
        json!({"role": role, "content": [{"type": "text", "text": t}]})
    }

    #[test]
    fn never_cuts_between_a_call_and_its_result() {
        let messages = vec![
            text("user", "go"),
            json!({"role": "assistant", "content": [{"type": "tool_use", "id": "1", "name": "read", "input": {}}]}),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "1", "content": [{"type": "text", "text": "x".repeat(400)}]}]}),
            text("assistant", "done"),
        ];
        assert_eq!(cut_point(&messages, 1), Some(3));
        assert_eq!(cut_point(&messages, 500), Some(1));
        let kept = replace(&messages, 1, "S");
        assert_eq!((kept.len(), &kept[0]["role"], &kept[1]["role"]), (4, &json!("user"), &json!("assistant")));
    }

    #[test]
    fn summary_joins_a_leading_user_message_and_is_not_resummarized_alone() {
        let messages = vec![text("user", "a"), text("assistant", "b"), text("user", "c")];
        let kept = replace(&messages, 2, "S");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["content"][1]["text"], "c");
        assert_eq!(cut_point(&[kept[0].clone(), text("assistant", "d")], 1000), None);
    }
}
