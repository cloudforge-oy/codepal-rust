//! The cloudcode.one gateway: Anthropic Messages API over HTTP, streamed as server-sent events.

use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cancel::Cancel;

/// No byte for this long means the stream is dead.
const STALL: Duration = Duration::from_secs(300);

/// The gateway key, shared so that a reconnect applies to the next request.
#[derive(Clone, Default)]
pub struct Key(Arc<RwLock<Option<String>>>);

impl Key {
    pub fn new(key: Option<String>) -> Key {
        Key(Arc::new(RwLock::new(key.filter(|k| !k.trim().is_empty()))))
    }
    pub fn set(&self, key: Option<String>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = key;
    }
    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Never prints the key.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.get().is_some() { "Key(set)" } else { "Key(none)" })
    }
}

/// `CLOUDCODE_BASE_URL` may end in `/v1` (Harness's form) or not.
pub fn normalize_base(url: &str) -> String {
    let url = url.trim_end_matches('/');
    url.strip_suffix("/v1").unwrap_or(url).to_owned()
}

#[derive(Debug, PartialEq)]
pub enum Delta<'a> {
    TextStart,
    Text(&'a str),
    TextEnd(&'a str),
    ThinkingStart,
    Thinking(&'a str),
    ThinkingEnd(&'a str),
    ToolStart,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn context(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn update(&mut self, v: &Value) {
        let set = |field: &mut u64, key: &str| {
            if let Some(n) = v.get(key).and_then(Value::as_u64) {
                *field = n;
            }
        };
        set(&mut self.input, "input_tokens");
        set(&mut self.output, "output_tokens");
        set(&mut self.cache_read, "cache_read_input_tokens");
        set(&mut self.cache_write, "cache_creation_input_tokens");
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// `Err` holds the raw text of arguments that are not a JSON object (cut off, usually).
    pub input: Result<Value, String>,
}

#[derive(Debug, Default)]
pub struct Reply {
    /// Content blocks to replay on later turns.
    pub content: Vec<Value>,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub stop_reason: Option<String>,
    /// How the stream ended early, if it did; the fields above then hold what arrived.
    pub failure: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Cancelled,
    Error { message: String, retryable: bool, overflow: bool },
}

impl Failure {
    fn new(message: impl Into<String>, transient: bool) -> Failure {
        let message = message.into();
        let low = message.to_lowercase();
        let has = |list: &[&str]| list.iter().any(|p| low.contains(p));
        let overflow = has(&[
            "prompt is too long",
            "context length",
            "context limit",
            "context_length",
            "context window",
            "maximum context",
            "input is too long",
            "too many tokens",
            "exceeds the context",
            "request_too_large",
        ]);
        // Used-up quota arrives as 429 too, and waiting two seconds does not refill it.
        let exhausted = has(&["insufficient", "quota", "billing", "budget", "usage limit", "\"1308\"", "balance", "credit"]);
        let retryable = !overflow
            && !exhausted
            && (transient
                || has(&["overloaded", "rate limit", "rate_limit", "too many requests", "unavailable", "server error", "internal error"]));
        Failure::Error { message, retryable, overflow }
    }
}

pub fn agent(connect: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(connect))
        .user_agent(concat!("CodePal/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

#[derive(Clone)]
pub struct Gateway {
    pub base: String,
    pub key: Key,
    http: ureq::Agent,
}

pub struct Request<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub tools: &'a [Value],
    pub messages: &'a [Value],
    pub max_tokens: u32,
}

/// The request body, with prompt-cache breakpoints on the system prompt, the last tool and the
/// last message.
pub fn body(r: &Request) -> Value {
    let cache = json!({"type": "ephemeral"});
    let mut messages = r.messages.to_vec();
    if let Some(block) = messages.last_mut().and_then(|m| m["content"].as_array_mut()).and_then(|c| c.last_mut()) {
        block["cache_control"] = cache.clone();
    }
    let mut out = json!({ "model": r.model, "max_tokens": r.max_tokens, "stream": true });
    if !r.system.is_empty() {
        out["system"] = json!([{ "type": "text", "text": r.system, "cache_control": cache }]);
    }
    if !r.tools.is_empty() {
        let mut tools = r.tools.to_vec();
        if let Some(last) = tools.last_mut() {
            last["cache_control"] = cache;
        }
        out["tools"] = tools.into();
    }
    out["messages"] = messages.into();
    out
}

enum Feed {
    Event(Value),
    Fail(Failure),
}

impl Gateway {
    pub fn new(base: &str, key: Key) -> Gateway {
        Gateway { base: normalize_base(base), key, http: agent(Duration::from_secs(30)) }
    }

    /// Streams one reply. The socket is read on its own thread, so a cancel returns at once;
    /// that thread ends with the connection.
    pub fn stream(&self, r: &Request, cancel: &Cancel, on: &mut dyn FnMut(Delta)) -> Reply {
        let (tx, rx) = mpsc::sync_channel::<Feed>(256);
        let (http, url, key, body) = (self.http.clone(), format!("{}/v1/messages", self.base), self.key.get().unwrap_or_default(), body(r));
        std::thread::spawn(move || {
            let result = http
                .post(&url)
                .header("x-api-key", &key)
                .header("authorization", &format!("Bearer {key}"))
                .header("anthropic-version", "2023-06-01")
                .header("accept", "text/event-stream")
                .send_json(&body);
            let failure = match result {
                Err(e) => Some(Failure::new(format!("Could not reach the gateway: {e}"), true)),
                Ok(mut res) if !res.status().is_success() => {
                    let status = res.status().as_u16();
                    let mut text = String::new();
                    let _ = res.body_mut().as_reader().take(64 * 1024).read_to_string(&mut text);
                    Some(Failure::new(format!("{status} {}", error_message(&text)), matches!(status, 408 | 409 | 429 | 500..=599)))
                }
                Ok(res) => read_events(res.into_body().into_reader(), &tx),
            };
            if let Some(f) = failure {
                let _ = tx.send(Feed::Fail(f));
            }
        });

        let mut acc = Accumulator::default();
        let mut last = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return acc.finish(Some(Failure::Cancelled));
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Feed::Event(e)) => {
                    last = Instant::now();
                    match acc.event(&e, on) {
                        Ok(false) => {}
                        Ok(true) => return acc.finish(None),
                        Err(f) => return acc.finish(Some(f)),
                    }
                }
                Ok(Feed::Fail(f)) => return acc.finish(Some(f)),
                Err(RecvTimeoutError::Timeout) if last.elapsed() < STALL => {}
                Err(RecvTimeoutError::Timeout) => return acc.finish(Some(Failure::new("The gateway stopped responding", true))),
                Err(RecvTimeoutError::Disconnected) => {
                    return acc.finish(Some(Failure::new("The gateway closed the stream before the reply was complete", true)));
                }
            }
        }
    }
}

fn error_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let found = [&v["error"]["message"], &v["message"], &v["detail"], &v["error"]].into_iter().find_map(Value::as_str);
    let text = found.unwrap_or(body).trim();
    if text.is_empty() { "(no error message)".into() } else { text.chars().take(600).collect() }
}

/// Parses SSE: `data:` lines up to a blank line are one event.
pub fn read_sse(reader: impl Read, mut on: impl FnMut(&str) -> bool) -> std::io::Result<()> {
    let mut reader = BufReader::new(reader);
    let (mut line, mut data) = (Vec::new(), String::new());
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        if text.is_empty() {
            if !data.is_empty() && !on(&data) {
                return Ok(());
            }
            data.clear();
            if n == 0 {
                return Ok(());
            }
        } else if let Some(rest) = text.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
}

fn read_events(reader: impl Read, tx: &mpsc::SyncSender<Feed>) -> Option<Failure> {
    read_sse(reader, |data| match serde_json::from_str(data) {
        Ok(v) => tx.send(Feed::Event(v)).is_ok(),
        Err(_) => true, // "[DONE]" and the like
    })
    .err()
    .map(|e| Failure::new(format!("The connection to the gateway broke: {e}"), true))
}

/// Builds a reply from stream events.
#[derive(Default)]
struct Accumulator {
    /// By the stream's block index: (block, partial tool arguments, closed).
    blocks: Vec<(u64, Value, String, bool)>,
    usage: Usage,
    stop_reason: Option<String>,
}

impl Accumulator {
    /// `Ok(true)`: the message is complete.
    fn event(&mut self, e: &Value, on: &mut dyn FnMut(Delta)) -> Result<bool, Failure> {
        let index = e["index"].as_u64().unwrap_or(0);
        match e["type"].as_str().unwrap_or("") {
            "message_start" => self.usage.update(&e["message"]["usage"]),
            "content_block_start" => {
                let block = e["content_block"].clone();
                match block["type"].as_str() {
                    Some("text") => on(Delta::TextStart),
                    Some("thinking") => on(Delta::ThinkingStart),
                    Some("tool_use") => on(Delta::ToolStart),
                    _ => {}
                }
                // Some gateways put the first piece in the start event.
                if let Some(t) = block["text"].as_str().filter(|t| !t.is_empty()) {
                    on(Delta::Text(t));
                }
                self.blocks.push((index, block, String::new(), false));
            }
            "content_block_delta" => {
                let Some((_, block, args, _)) = self.blocks.iter_mut().rev().find(|b| b.0 == index) else { return Ok(false) };
                let d = &e["delta"];
                let mut append = |field: &str| -> Option<String> {
                    let piece = d[field].as_str()?;
                    let whole = format!("{}{piece}", block[field].as_str().unwrap_or(""));
                    block[field] = whole.into();
                    Some(piece.to_owned())
                };
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = append("text") {
                            on(Delta::Text(&t));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = append("thinking") {
                            on(Delta::Thinking(&t));
                        }
                    }
                    "signature_delta" => {
                        append("signature");
                    }
                    "input_json_delta" => args.push_str(d["partial_json"].as_str().unwrap_or("")),
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(b) = self.blocks.iter_mut().rev().find(|b| b.0 == index && !b.3) {
                    b.3 = true;
                    match b.1["type"].as_str() {
                        Some("text") => on(Delta::TextEnd(b.1["text"].as_str().unwrap_or(""))),
                        Some("thinking") => on(Delta::ThinkingEnd(b.1["thinking"].as_str().unwrap_or(""))),
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                self.usage.update(&e["usage"]);
                if let Some(s) = e["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(s.to_owned());
                }
            }
            "message_stop" => return Ok(true),
            "error" => {
                let kind = e["error"]["type"].as_str().unwrap_or("");
                let message = e["error"]["message"].as_str().unwrap_or("The gateway reported an error");
                return Err(Failure::new(message, matches!(kind, "overloaded_error" | "api_error" | "rate_limit_error")));
            }
            _ => {}
        }
        Ok(false)
    }

    fn finish(self, failure: Option<Failure>) -> Reply {
        let mut reply = Reply { usage: self.usage, stop_reason: self.stop_reason, failure, ..Default::default() };
        for (_, mut block, args, closed) in self.blocks {
            match block["type"].as_str().unwrap_or("") {
                "text" if block["text"].as_str().is_none_or(|t| t.trim().is_empty()) => {}
                "text" | "redacted_thinking" => reply.content.push(block),
                // Unsigned thinking is rejected when replayed, so it is left out.
                "thinking" if block["signature"].as_str().is_some_and(|s| !s.is_empty()) => reply.content.push(block),
                // A call whose reply broke off never ran: without a result it must not be replayed.
                "tool_use" if reply.failure.is_none() => {
                    let input = if args.trim().is_empty() {
                        Ok(if block["input"].is_object() { block["input"].clone() } else { json!({}) })
                    } else {
                        serde_json::from_str::<Value>(&args).ok().filter(|v| v.is_object() && closed).ok_or(args)
                    };
                    block["input"] = input.clone().unwrap_or_else(|_| json!({}));
                    reply.calls.push(ToolCall {
                        id: block["id"].as_str().unwrap_or("").to_owned(),
                        name: block["name"].as_str().unwrap_or("").to_owned(),
                        input,
                    });
                    reply.content.push(block);
                }
                _ => {}
            }
        }
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_forms() {
        for u in ["https://x.y", "https://x.y/", "https://x.y/v1", "https://x.y/v1/"] {
            assert_eq!(normalize_base(u), "https://x.y");
        }
    }

    #[test]
    fn sse_events() {
        let mut seen = Vec::new();
        read_sse("event: a\r\ndata: 1\r\n\r\n: ping\n\ndata: 2\ndata:3\n\ndata: tail".as_bytes(), |d| {
            seen.push(d.to_owned());
            true
        })
        .unwrap();
        assert_eq!(seen, ["1", "2\n3", "tail"]);
    }

    #[test]
    fn failures_are_classified() {
        let kind = |m: &str, t| match Failure::new(m, t) {
            Failure::Error { retryable, overflow, .. } => (retryable, overflow),
            Failure::Cancelled => unreachable!(),
        };
        assert_eq!(kind("529 Overloaded", true), (true, false));
        assert_eq!(kind("429 insufficient balance", true), (false, false));
        assert_eq!(kind("400 prompt is too long: 9 tokens", false), (false, true));
        assert_eq!(kind("401 Invalid proxy server token passed", false), (false, false));
    }

    #[test]
    fn truncated_tool_arguments_are_kept_as_an_error() {
        let mut a = Accumulator::default();
        for e in [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t", "name": "write", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"path\": \"a"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
        ] {
            a.event(&e, &mut |_| {}).unwrap();
        }
        let r = a.finish(None);
        assert!(r.calls[0].input.is_err());
        assert_eq!(r.content[0]["input"], json!({}));
    }

    #[test]
    fn the_key_is_not_printed() {
        assert_eq!(format!("{:?}", Key::new(Some("sk-secret".into()))), "Key(set)");
    }
}
