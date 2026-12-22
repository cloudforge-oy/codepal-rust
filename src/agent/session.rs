//! One conversation: the loop of model replies and tool calls, the approval gate, queued
//! messages, retries, compaction, and the MCP servers that live as long as it does.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::gateway::{Delta, Failure, Gateway, Reply, Request, ToolCall};
use super::tools::{self, ToolOutput};
use super::{Cancel, Event, FileChange, compact, prompt};
use crate::catalog::Model;
use crate::mcp::client::{self, Client};
use crate::mcp::config::{self, Live, Server, State, ToolInfo};

/// Smaller limits cut large write/edit calls off mid-JSON with the weaker models.
const MAX_TOKENS: u32 = 32_768;
const _: () = assert!(compact::RESERVE >= MAX_TOKENS as u64);
const MAX_RETRIES: u32 = 3;
const MAX_SNAPSHOT: u64 = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Approve,
    Deny(String),
}

/// The app around a session. Called from the session's threads.
pub trait Host: Send + Sync + 'static {
    fn event(&self, event: Event);
    /// Asks the user about a tool call. Blocks until they answer or `cancel` is set.
    fn approve(&self, tool: &str, input: &Value, cancel: &Cancel) -> Decision;
    /// Whether to start the MCP servers the folder brings along. Blocks likewise.
    fn trust_project(&self, folder: &Path, cancel: &Cancel) -> bool;
}

pub struct Config {
    pub cwd: PathBuf,
    /// CodePal's own mcp.json.
    pub mcp_config: PathBuf,
    pub gateway: Gateway,
    pub models: Vec<Model>,
    pub model: String,
    /// First retry delay; it doubles each time.
    pub retry_delay: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WhileBusy {
    /// Read after the current tool calls.
    Steer,
    /// Read when the run would end.
    FollowUp,
}

struct Message {
    text: String,
    /// (mime type, base64)
    images: Vec<(String, String)>,
}

impl Message {
    fn blocks(self) -> impl Iterator<Item = Value> {
        let text = Some(self.text).filter(|t| !t.is_empty()).map(|t| json!({ "type": "text", "text": t }));
        text.into_iter().chain(self.images.into_iter().map(|(mime, data)| image(&mime, &data)))
    }
}

fn image(mime: &str, data: &str) -> Value {
    json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } })
}

#[derive(Default)]
struct Run {
    /// Set while a turn runs.
    cancel: Option<Cancel>,
    steer: VecDeque<Message>,
    follow_up: VecDeque<Message>,
}

struct McpServer {
    server: Server,
    state: State,
    client: Option<Arc<Client>>,
}

#[derive(Default)]
struct Mcp {
    servers: Vec<McpServer>,
    errors: Vec<String>,
    /// Every server has connected or failed.
    ready: bool,
}

struct Inner {
    config: Config,
    host: Arc<dyn Host>,
    model: Mutex<String>,
    models: Mutex<Vec<Model>>,
    messages: Mutex<Vec<Value>>,
    run: Mutex<Run>,
    idle: Condvar,
    mcp: Mutex<Mcp>,
    mcp_ready: Condvar,
    closing: Cancel,
}

pub struct Session {
    inner: Arc<Inner>,
    connecting: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    /// Starts a conversation; its MCP servers connect in the background.
    pub fn new(config: Config, host: Arc<dyn Host>) -> Session {
        let inner = Arc::new(Inner {
            model: Mutex::new(config.model.clone()),
            models: Mutex::new(config.models.clone()),
            config,
            host,
            messages: Mutex::default(),
            run: Mutex::default(),
            idle: Condvar::new(),
            mcp: Mutex::default(),
            mcp_ready: Condvar::new(),
            closing: Cancel::default(),
        });
        let i = inner.clone();
        let connecting = std::thread::spawn(move || i.connect_mcp());
        Session { inner, connecting: Mutex::new(Some(connecting)) }
    }

    /// Starts a run, or queues the message for the one in progress. True when it was queued.
    pub fn send(&self, text: String, images: Vec<(String, String)>, busy: WhileBusy) -> bool {
        let message = Message { text, images };
        let mut run = lock(&self.inner.run);
        if run.cancel.is_some() {
            match busy {
                WhileBusy::Steer => run.steer.push_back(message),
                WhileBusy::FollowUp => run.follow_up.push_back(message),
            }
            let n = run.steer.len() + run.follow_up.len();
            drop(run);
            self.inner.host.event(Event::Queue(n));
            return true;
        }
        let cancel = Cancel::default();
        run.cancel = Some(cancel.clone());
        drop(run);
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            // A panic must not leave the chat waiting forever.
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.turn(message, &cancel)));
            if done.is_err() {
                inner.host.event(Event::Error("CodePal hit an internal error in this turn".into()));
                *lock(&inner.run) = Run::default();
            }
            inner.idle.notify_all();
            inner.host.event(Event::Settled { aborted: cancel.is_cancelled() });
        });
        false
    }

    /// Stops the run; the conversation goes on with the next message.
    pub fn abort(&self) {
        if let Some(c) = &lock(&self.inner.run).cancel {
            c.cancel();
        }
    }

    pub fn is_busy(&self) -> bool {
        lock(&self.inner.run).cancel.is_some()
    }

    pub fn set_model(&self, id: &str) {
        *lock(&self.inner.model) = id.to_owned();
    }

    /// Takes a newer catalog: prices and limits of the models.
    pub fn set_models(&self, models: Vec<Model>) {
        *lock(&self.inner.models) = models;
    }

    /// Each MCP server's state, and problems with the config files.
    pub fn mcp_status(&self) -> (Vec<Live>, Vec<String>) {
        let mcp = lock(&self.inner.mcp);
        let live = mcp.servers.iter().map(|s| Live {
            name: s.server.name.clone(),
            project: s.server.project,
            state: s.state.clone(),
            tools: s
                .client
                .iter()
                .flat_map(|c| &c.tools)
                .map(|t| ToolInfo {
                    name: t.name.clone(),
                    read_only: t.read_only,
                    description: t.description.lines().next().unwrap_or("").to_owned(),
                })
                .collect(),
        });
        (live.collect(), mcp.errors.clone())
    }

    /// Blocks until every MCP server has connected or failed.
    pub fn wait_for_mcp(&self) {
        self.inner.wait_for_mcp(&Cancel::default());
    }

    /// Stops the run and the MCP servers. Blocks for a few seconds at most.
    pub fn close(&self) {
        self.inner.closing.cancel();
        self.abort();
        let until = Instant::now() + Duration::from_secs(5);
        let mut run = lock(&self.inner.run);
        while run.cancel.is_some() && Instant::now() < until {
            run = self.inner.idle.wait_timeout(run, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(run);
        if let Some(t) = lock(&self.connecting).take() {
            let _ = t.join();
        }
        let clients: Vec<_> = lock(&self.inner.mcp).servers.iter_mut().filter_map(|s| s.client.take()).collect();
        std::thread::scope(|scope| {
            for c in &clients {
                scope.spawn(|| c.shutdown());
            }
        });
    }
}

/// A server tool as this turn's model sees it.
struct McpTool {
    /// `mcp__server__tool`
    name: String,
    tool: client::Tool,
    client: Arc<Client>,
    trusted_read_only: bool,
}

impl Inner {
    // ------------------------------------------------------------ MCP
    fn connect_mcp(&self) {
        let project = self.config.cwd.join(".pi").join("mcp.json");
        // The user's own folder of settings is not a project's.
        let asks = project.is_file() && project != self.config.mcp_config;
        let trusted = asks && self.host.trust_project(&self.config.cwd, &self.closing);
        let (servers, errors) = config::session_servers(&self.config.mcp_config, trusted.then_some(project.as_path()));
        {
            let mut mcp = lock(&self.mcp);
            mcp.errors = errors.clone();
            mcp.servers = servers.iter().map(|s| McpServer { server: s.clone(), state: State::Connecting, client: None }).collect();
        }
        if !servers.is_empty() {
            self.host.event(Event::McpChanged);
        }
        std::thread::scope(|scope| {
            for (i, server) in servers.iter().enumerate() {
                scope.spawn(move || {
                    let result = Client::connect(server, &self.config.cwd, &self.closing);
                    let mut mcp = lock(&self.mcp);
                    let entry = &mut mcp.servers[i];
                    match result {
                        Ok(c) => (entry.state, entry.client) = (State::Connected, Some(Arc::new(c))),
                        Err(client::Error::NeedsAuth) => entry.state = State::NeedsAuth,
                        Err(client::Error::Other(m)) => entry.state = State::Failed(m),
                    }
                    drop(mcp);
                    self.host.event(Event::McpChanged);
                });
            }
        });
        let mut mcp = lock(&self.mcp);
        let mut problems: Vec<String> = mcp
            .servers
            .iter()
            .filter_map(|s| match &s.state {
                State::NeedsAuth => Some(format!("{}: needs sign-in, which is not supported yet", s.server.name)),
                State::Failed(m) => Some(format!("{}: failed: {m}", s.server.name)),
                _ => None,
            })
            .collect();
        problems.extend(errors.iter().map(|e| format!("config: {e}")));
        mcp.ready = true;
        drop(mcp);
        self.mcp_ready.notify_all();
        if !problems.is_empty() && !self.closing.is_cancelled() {
            let list = problems.join("\n");
            self.host.event(Event::Notice(format!(
                "MCP servers need attention:\n{list}\nOpen MCP servers (plug icon in the top bar) for details."
            )));
        }
    }

    fn wait_for_mcp(&self, cancel: &Cancel) {
        let mut mcp = lock(&self.mcp);
        if !mcp.ready {
            self.host.event(Event::Status("Connecting MCP servers…".into()));
        }
        while !mcp.ready && !cancel.is_cancelled() {
            mcp = self.mcp_ready.wait_timeout(mcp, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn mcp_tools(&self) -> Vec<McpTool> {
        let mut out: Vec<McpTool> = Vec::new();
        for s in &lock(&self.mcp).servers {
            let Some(c) = &s.client else { continue };
            for tool in &c.tools {
                out.push(McpTool {
                    name: client::tool_name(&s.server.name, &tool.name, |n| out.iter().any(|t| t.name == n)),
                    // The hint is the server's own claim: believed only for servers the user added.
                    trusted_read_only: tool.read_only && !s.server.project,
                    tool: tool.clone(),
                    client: c.clone(),
                });
            }
        }
        out
    }

    // ------------------------------------------------------------ conversation
    /// Adds blocks to the user's side, joining a user message that is still unanswered.
    fn push_user(&self, blocks: impl IntoIterator<Item = Value>) {
        let blocks: Vec<Value> = blocks.into_iter().collect();
        if blocks.is_empty() {
            return;
        }
        let mut messages = lock(&self.messages);
        match messages.last_mut().filter(|m| m["role"] == "user").and_then(|m| m["content"].as_array_mut()) {
            Some(content) => content.extend(blocks),
            None => messages.push(json!({ "role": "user", "content": blocks })),
        }
    }

    fn model(&self) -> Model {
        let id = lock(&self.model).clone();
        let known = lock(&self.models).iter().find(|m| m.id == id).cloned();
        known.unwrap_or(Model {
            id,
            blurb: None,
            input: 0.0,
            output: 0.0,
            cached_input: None,
            free: false,
            vision: true, // unknown: let the gateway decide
            context_window: None,
        })
    }

    /// Moves queued messages into the conversation. Steering messages all at once; follow-ups
    /// one at a time, and only when the run would otherwise end. False: nothing was waiting,
    /// and (when `ending`) the run is now over.
    fn take_queued(&self, ending: bool) -> bool {
        let mut run = lock(&self.run);
        let mut taken: Vec<Message> = run.steer.drain(..).collect();
        if ending && taken.is_empty() {
            taken.extend(run.follow_up.pop_front());
        }
        if taken.is_empty() {
            if ending {
                run.cancel = None;
            }
            return false;
        }
        let left = run.follow_up.len();
        drop(run);
        self.push_user(taken.into_iter().flat_map(Message::blocks));
        self.host.event(Event::Queue(left));
        true
    }

    /// Ends a stopped or failed run. Messages still queued stay in the conversation, so the
    /// next request includes them.
    fn stop(&self) {
        let mut run = std::mem::take(&mut *lock(&self.run));
        self.push_user(run.steer.drain(..).chain(run.follow_up.drain(..)).flat_map(Message::blocks));
    }

    fn turn(&self, message: Message, cancel: &Cancel) {
        self.push_user(message.blocks());
        self.wait_for_mcp(cancel);
        let mcp = self.mcp_tools();
        let mut definitions = tools::definitions();
        definitions.extend(mcp.iter().map(|t| json!({ "name": t.name, "description": t.tool.description, "input_schema": t.tool.schema })));
        let system = prompt::system(&self.config.cwd);

        let mut compacted_for_overflow = false;
        loop {
            if cancel.is_cancelled() {
                return self.stop();
            }
            let model = self.model();
            let mut messages = lock(&self.messages).clone();
            if !model.vision {
                messages.iter_mut().for_each(without_images);
            }
            let request = Request { model: &model.id, system: &system, tools: &definitions, messages: &messages, max_tokens: MAX_TOKENS };
            let reply = self.ask(&request, cancel);
            if reply.usage.context() > 0 {
                self.host.event(Event::Usage { tokens: reply.usage, cost: model.cost(&reply.usage) });
            }
            match reply.failure {
                None => {}
                Some(Failure::Cancelled) => {
                    // Keep what was said, unless only thinking arrived.
                    if reply.content.iter().any(|b| b["type"] == "text") {
                        lock(&self.messages).push(json!({ "role": "assistant", "content": reply.content }));
                    }
                    return self.stop();
                }
                Some(Failure::Error { overflow: true, .. }) if !compacted_for_overflow => {
                    compacted_for_overflow = true;
                    if self.compact(&model, cancel) {
                        continue;
                    }
                    if !cancel.is_cancelled() {
                        self.host.event(Event::Error("The conversation no longer fits the model. Start a new one with +.".into()));
                    }
                    return self.stop();
                }
                Some(Failure::Error { message, .. }) => {
                    self.host.event(Event::Error(message));
                    return self.stop();
                }
            }

            if !reply.content.is_empty() {
                lock(&self.messages).push(json!({ "role": "assistant", "content": reply.content }));
            }
            let truncated = reply.stop_reason.as_deref() == Some("max_tokens");
            if reply.calls.is_empty() {
                if truncated {
                    self.host.event(Event::Notice("The reply was cut off at the model's output limit.".into()));
                } else if reply.content.is_empty() {
                    self.host.event(Event::Notice("The model sent an empty reply.".into()));
                }
            } else {
                // Every call needs a result, also after a stop: the gateway rejects a
                // conversation with an unanswered call.
                let results: Vec<Value> = reply.calls.iter().map(|c| self.call(c, &mcp, cancel)).collect();
                self.push_user(results);
                if cancel.is_cancelled() {
                    return self.stop();
                }
            }
            if reply.usage.context() + compact::RESERVE > model.context() && !self.compact(&model, cancel) && cancel.is_cancelled() {
                return self.stop();
            }
            let steered = self.take_queued(reply.calls.is_empty());
            if reply.calls.is_empty() && !steered {
                return;
            }
        }
    }

    /// One reply, with retries for passing failures.
    fn ask(&self, request: &Request, cancel: &Cancel) -> Reply {
        let mut attempt = 0;
        loop {
            self.host.event(Event::Status("Working…".into()));
            let mut open = None;
            let reply = self.config.gateway.stream(request, cancel, &mut |d| {
                self.host.event(match d {
                    Delta::TextStart => Event::TextStart,
                    Delta::Text(t) => Event::TextDelta(t.into()),
                    Delta::TextEnd(t) => Event::TextEnd(t.into()),
                    Delta::ThinkingStart => Event::ThinkingStart,
                    Delta::Thinking(t) => Event::ThinkingDelta(t.into()),
                    Delta::ThinkingEnd(t) => Event::ThinkingEnd(t.into()),
                    Delta::ToolStart => Event::Status("Preparing a tool call…".into()),
                });
                match d {
                    Delta::TextStart | Delta::ThinkingStart => open = Some(()),
                    Delta::TextEnd(_) | Delta::ThinkingEnd(_) => open = None,
                    _ => {}
                }
            });
            if open.is_some() {
                // Broken off mid-block: an empty end keeps what the chat already shows.
                self.host.event(Event::ThinkingEnd(String::new()));
                self.host.event(Event::TextEnd(String::new()));
            }
            let Some(Failure::Error { message, retryable: true, .. }) = &reply.failure else { return reply };
            if attempt >= MAX_RETRIES {
                return reply;
            }
            let delay = self.config.retry_delay * 2u32.pow(attempt);
            attempt += 1;
            self.host.event(Event::Notice(format!("Retrying (attempt {attempt}/{MAX_RETRIES}) in {}s — {message}", delay.as_secs())));
            let until = Instant::now() + delay;
            while Instant::now() < until {
                if cancel.is_cancelled() {
                    return Reply { failure: Some(Failure::Cancelled), ..Default::default() };
                }
                std::thread::sleep(Duration::from_millis(20).min(delay));
            }
        }
    }

    /// Replaces older messages with a summary. False when there was nothing to replace or it
    /// failed; the conversation is then unchanged.
    fn compact(&self, model: &Model, cancel: &Cancel) -> bool {
        let messages = lock(&self.messages).clone();
        let Some(cut) = compact::default_cut(&messages, model.context()) else { return false };
        self.host.event(Event::Notice("Compacting the conversation to fit the context window…".into()));
        let old = compact::request(&messages[..cut]);
        let request = Request { model: &model.id, system: compact::SYSTEM, tools: &[], messages: &old, max_tokens: 8192 };
        let reply = self.config.gateway.stream(&request, cancel, &mut |_| {});
        if reply.usage.context() > 0 {
            self.host.event(Event::Usage { tokens: reply.usage, cost: model.cost(&reply.usage) });
        }
        let summary: String = reply.content.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
        let problem = match reply.failure {
            Some(Failure::Cancelled) => return false,
            Some(Failure::Error { message, .. }) => Some(message),
            None if reply.stop_reason.as_deref() == Some("max_tokens") => Some("the summary was cut off".into()),
            None if summary.trim().is_empty() => Some("the summary was empty".into()),
            None => None,
        };
        if let Some(p) = problem {
            self.host.event(Event::Error(format!("Compaction failed: {p}")));
            return false;
        }
        *lock(&self.messages) = compact::replace(&messages, cut, &summary);
        self.host.event(Event::Notice("Conversation compacted".into()));
        true
    }

    // ------------------------------------------------------------ tools
    /// Whether `read` may go ahead without asking: only inside the open folder, links followed, and
    /// never in CodePal's own folder, whose mcp.json can hold keys.
    fn reads_freely(&self, input: &Value) -> bool {
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let Some(cwd) = real(&self.config.cwd) else { return false };
        // A file that does not exist gives an error either way.
        let Some(file) = input["path"].as_str().and_then(|p| real(&tools::resolve(&cwd, p))) else { return true };
        let own = self.config.mcp_config.parent().and_then(real).filter(|own| !cwd.starts_with(own));
        file.starts_with(&cwd) && !own.is_some_and(|own| file.starts_with(own))
    }

    /// Runs one call, asking first where the gate says so, and returns its result block.
    fn call(&self, call: &ToolCall, mcp: &[McpTool], cancel: &Cancel) -> Value {
        let shown = call.input.clone().unwrap_or_else(Value::String);
        let server = mcp.iter().find(|t| t.name == call.name);
        let start = || self.host.event(Event::ToolStart { id: call.id.clone(), name: call.name.clone(), args: shown.clone() });
        let mut file = None;
        let mut ms = 0;
        let output = if cancel.is_cancelled() {
            start();
            ToolOutput::err("Interrupted by the user")
        } else if let Err(raw) = &call.input {
            start();
            let cut = "The arguments are not a complete JSON object; the reply was probably cut off. Try again with a smaller call.";
            ToolOutput::err(format!("{cut} Received {} bytes.", raw.len()))
        } else {
            // Everything asks unless it is known to only read.
            let free = (call.name == "read" && self.reads_freely(&shown)) || server.is_some_and(|t| t.trusted_read_only);
            let known = server.is_some() || matches!(call.name.as_str(), "read" | "bash" | "edit" | "write");
            let decision = if free || !known { Decision::Approve } else { self.host.approve(&call.name, &shown, cancel) };
            start();
            match decision {
                _ if cancel.is_cancelled() => ToolOutput::err("Interrupted by the user"),
                Decision::Deny(reason) => ToolOutput::err(reason),
                Decision::Approve => {
                    self.host.event(Event::Status(format!("Running {}…", call.name)));
                    let began = Instant::now();
                    let path = matches!(call.name.as_str(), "edit" | "write")
                        .then(|| shown["path"].as_str().map(|p| tools::resolve(&self.config.cwd, p)))
                        .flatten();
                    let before = path.as_deref().and_then(snapshot);
                    let out = match server {
                        Some(t) => t.client.call(&t.tool.name, &shown, cancel),
                        None => tools::run(&call.name, &shown, &self.config.cwd, cancel, &mut |text| {
                            self.host.event(Event::ToolUpdate { id: call.id.clone(), text: text.into() });
                        })
                        .unwrap_or_else(|| ToolOutput::err(format!("Tool {} not found", call.name))),
                    };
                    ms = began.elapsed().as_millis() as u64;
                    file = path.filter(|_| !out.is_error).map(|path| FileChange { after: snapshot(&path), before, line: out.line, path });
                    out
                }
            }
        };
        let mut content = vec![json!({ "type": "text", "text": if output.text.is_empty() { "(no output)" } else { &output.text } })];
        content.extend(output.images.iter().map(|(mime, data)| image(mime, data)));
        let mut text = output.text;
        for _ in &output.images {
            text.push_str("\n[image]");
        }
        self.host.event(Event::ToolEnd { id: call.id.clone(), name: call.name.clone(), is_error: output.is_error, text, ms, file });
        json!({ "type": "tool_result", "tool_use_id": call.id, "content": content, "is_error": output.is_error })
    }
}

/// Replaces images, also those in tool results, for a model that would refuse them.
fn without_images(v: &mut Value) {
    if v["type"] == "image" {
        *v = json!({ "type": "text", "text": "[image left out: this model cannot see images]" });
    } else if let Some(content) = v.get_mut("content").and_then(Value::as_array_mut) {
        content.iter_mut().for_each(without_images);
    }
}

/// A file's text for the diff: empty when it does not exist, `None` when it can't be shown.
fn snapshot(path: &Path) -> Option<String> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_SNAPSHOT => std::fs::read_to_string(path).ok().filter(|t| !t.contains('\0')),
        Ok(_) => None,
        Err(e) => (e.kind() == std::io::ErrorKind::NotFound).then(String::new),
    }
}
