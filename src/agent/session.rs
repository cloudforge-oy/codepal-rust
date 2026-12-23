//! One conversation: the loop of model replies and tool calls, the approval gate, queued
//! messages, retries, compaction, and the MCP servers that live as long as it does.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::gateway::{Delta, Failure, Gateway, Reply, Request, ToolCall};
use super::tools::{self, ToolOutput};
use super::{Cancel, Event, FileChange, compact, prompt};
use crate::browser::{self, Browser};
use crate::catalog::Model;
use crate::codemode;
use crate::mcp::client::{self, Client};
use crate::mcp::config::{self, Exposure, Live, Server, State, ToolInfo};
use crate::skills::{self, Skill};

/// Smaller limits cut large write/edit calls off mid-JSON with the weaker models.
const MAX_TOKENS: u32 = 32_768;
const _: () = assert!(compact::RESERVE >= MAX_TOKENS as u64);
const MAX_RETRIES: u32 = 3;
const NO_BROWSER: &str = "The browser is not available in this conversation.";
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
    /// Whether to use the MCP servers and skills the folder brings along. Blocks likewise.
    fn trust_project(&self, folder: &Path, cancel: &Cancel) -> bool;
    /// Whether to download Chromium: the agent wants a browser and there is none. Blocks likewise.
    fn download_browser(&self, cancel: &Cancel) -> bool;
}

pub struct Config {
    pub cwd: PathBuf,
    /// CodePal's own mcp.json.
    pub mcp_config: PathBuf,
    /// The user's home folder, whose `.agents/skills` apply everywhere.
    pub home: PathBuf,
    /// `None`: the agent gets no browser.
    pub browser: Option<browser::Options>,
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
    skills: Vec<Skill>,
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
    browser: Option<Browser>,
    /// Held while the user is asked: scripts can make several calls at once.
    asking: Mutex<()>,
    /// What codemode scripts keep between calls.
    store: Mutex<codemode::Store>,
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
            browser: config.browser.clone().map(Browser::new),
            config,
            host,
            messages: Mutex::default(),
            run: Mutex::default(),
            idle: Condvar::new(),
            mcp: Mutex::default(),
            mcp_ready: Condvar::new(),
            asking: Mutex::default(),
            store: Mutex::default(),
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

    /// Records what the user does in the conversation's browser, opening it if needed. Blocks.
    pub fn record_start(&self) -> Result<(), String> {
        let inner = &self.inner;
        inner.browser.as_ref().ok_or(NO_BROWSER)?.record_start(&inner.closing, &inner.browser_ui(&inner.closing))
    }

    pub fn record_stop(&self) -> Result<browser::Recording, String> {
        self.inner.browser.as_ref().ok_or(NO_BROWSER)?.record_stop()
    }

    /// Stops the run, the MCP servers and the browser. Blocks for a few seconds at most.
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
            if let Some(b) = &self.inner.browser {
                b.close();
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
    /// `mcp__server`
    namespace: String,
    /// What the server is for: from its settings, or its own first line.
    about: String,
    exposure: Exposure,
}

/// What this turn can use beyond the built-in tools.
struct Kit {
    mcp: Vec<McpTool>,
    skills: Vec<Skill>,
}

impl Kit {
    /// Codemode is there when some tool can only be reached through it.
    fn codemode(&self) -> bool {
        self.mcp.iter().any(|t| t.exposure == Exposure::Codemode)
    }
}

impl Inner {
    /// CodePal's own folder.
    fn data(&self) -> &Path {
        self.config.mcp_config.parent().unwrap_or(&self.config.mcp_config)
    }

    // ------------------------------------------------------------ MCP
    fn connect_mcp(&self) {
        let project = self.config.cwd.join(".pi").join("mcp.json");
        // The user's own folder of settings is not a project's.
        let own_file = project == self.config.mcp_config;
        let skills = |trusted| skills::load(&self.config.cwd, &self.config.home, self.data(), trusted);
        let asks = (project.is_file() && !own_file) || !skills::project_files(&self.config.cwd, &self.config.home).is_empty();
        let trusted = asks && self.host.trust_project(&self.config.cwd, &self.closing);
        let (servers, errors) = config::session_servers(&self.config.mcp_config, (trusted && !own_file).then_some(project.as_path()));
        {
            let mut mcp = lock(&self.mcp);
            mcp.errors = errors.clone();
            mcp.skills = skills(trusted);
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
            let about = s.server.entry["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).unwrap_or(&c.instructions);
            for tool in &c.tools {
                let exposure = s.server.exposure(&tool.name);
                if exposure == Exposure::Hidden {
                    continue;
                }
                out.push(McpTool {
                    name: client::tool_name(&s.server.name, &tool.name, |n| out.iter().any(|t| t.name == n)),
                    // The hint is the server's own claim: believed only for servers the user added.
                    trusted_read_only: tool.read_only && !s.server.project,
                    tool: tool.clone(),
                    client: c.clone(),
                    namespace: client::namespace(&s.server.name),
                    about: about.lines().next().unwrap_or("").trim().to_owned(),
                    exposure,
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
        taken.into_iter().for_each(|m| self.push_message(m));
        self.host.event(Event::Queue(left));
        true
    }

    /// Ends a stopped or failed run. Messages still queued stay in the conversation, so the
    /// next request includes them.
    fn stop(&self) {
        let mut run = std::mem::take(&mut *lock(&self.run));
        run.steer.drain(..).chain(run.follow_up.drain(..)).for_each(|m| self.push_message(m));
    }

    /// Adds what the user wrote, with a `/skill:name` replaced by the skill's text.
    fn push_message(&self, mut message: Message) {
        message.text = skills::expand(&message.text, &lock(&self.mcp).skills);
        self.push_user(message.blocks());
    }

    /// The tools the model is told of.
    fn definitions(&self, kit: &Kit) -> Vec<Value> {
        let mut out = tools::definitions();
        out.extend(self.browser.as_ref().map(|_| browser::definition()));
        let direct = kit.mcp.iter().filter(|t| t.exposure == Exposure::Direct);
        out.extend(direct.map(|t| json!({ "name": t.name, "description": t.tool.description, "input_schema": t.tool.schema })));
        if kit.codemode() {
            for t in &mut out {
                let name = t["name"].as_str().unwrap_or("");
                let resolves = if name.starts_with("mcp__") { "{ content, structuredContent?, isError? }" } else { script_output(name) };
                let id = codemode::declare::identifier(name);
                let about = t["description"].as_str().unwrap_or("");
                t["description"] = format!("{about}\n\nCodemode: `tools.{id}(args)` resolves to `{resolves}`.").into();
            }
            out.push(codemode::definition());
        }
        out
    }

    fn turn(&self, message: Message, cancel: &Cancel) {
        self.wait_for_mcp(cancel);
        let kit = Kit { mcp: self.mcp_tools(), skills: lock(&self.mcp).skills.clone() };
        self.push_message(message);
        let definitions = self.definitions(&kit);
        let mut servers: Vec<(String, String)> =
            kit.mcp.iter().filter(|t| t.exposure == Exposure::Codemode).map(|t| (t.namespace.clone(), t.about.clone())).collect();
        servers.dedup();
        let system = prompt::system(&prompt::Parts {
            cwd: &self.config.cwd,
            skills: &kit.skills,
            browser: self.browser.is_some(),
            codemode: kit.codemode(),
            servers: &servers,
        });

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
                let results: Vec<Value> = reply.calls.iter().map(|c| self.call(c, &kit, cancel)).collect();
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
    /// Whether `read` may go ahead without asking: inside a skill or the open folder, links followed, and
    /// never elsewhere in CodePal's own folder, whose mcp.json can hold keys.
    fn reads_freely(&self, input: &Value, skills: &[Skill]) -> bool {
        let real = |p: &Path| crate::platform::canonicalize(p).ok();
        let Some(cwd) = real(&self.config.cwd) else { return false };
        // A file that does not exist gives an error either way.
        let Some(file) = input["path"].as_str().and_then(|p| real(&tools::resolve(&cwd, p))) else { return true };
        let own = real(self.data()).filter(|own| !cwd.starts_with(own));
        skills::owns(skills, &file) || (file.starts_with(&cwd) && !own.is_some_and(|own| file.starts_with(own)))
    }

    /// Runs one call of the model's and returns its result block.
    fn call(&self, call: &ToolCall, kit: &Kit, cancel: &Cancel) -> Value {
        let shown = call.input.clone().unwrap_or_else(Value::String);
        let output = if cancel.is_cancelled() || call.input.is_err() {
            self.host.event(Event::ToolStart { id: call.id.clone(), name: call.name.clone(), args: shown.clone() });
            let output = match &call.input {
                Err(raw) if !cancel.is_cancelled() => {
                    let cut =
                        "The arguments are not a complete JSON object; the reply was probably cut off. Try again with a smaller call.";
                    ToolOutput::err(format!("{cut} Received {} bytes.", raw.len()))
                }
                _ => ToolOutput::err("Interrupted by the user"),
            };
            self.tool_end(&call.id, &call.name, &output, 0, None);
            output
        } else {
            self.perform(&call.id, &call.name, &shown, kit, cancel, true)
        };
        let mut content = vec![json!({ "type": "text", "text": if output.text.is_empty() { "(no output)" } else { &output.text } })];
        content.extend(output.images.iter().map(|(mime, data)| image(mime, data)));
        json!({ "type": "tool_result", "tool_use_id": call.id, "content": content, "is_error": output.is_error })
    }

    fn tool_end(&self, id: &str, name: &str, output: &ToolOutput, ms: u64, file: Option<FileChange>) {
        let text = output.text.clone() + &"\n[image]".repeat(output.images.len());
        self.host.event(Event::ToolEnd { id: id.into(), name: name.into(), is_error: output.is_error, text, ms, file });
    }

    /// Runs a tool, asking first where the gate says so. Scripts' calls come here too; `card` says
    /// whether the chat shows this one.
    fn perform(&self, id: &str, name: &str, input: &Value, kit: &Kit, cancel: &Cancel, card: bool) -> ToolOutput {
        let server = kit.mcp.iter().find(|t| t.name == name);
        let browser = self.browser.as_ref().filter(|_| name == browser::NAME);
        let script = name == codemode::NAME && kit.codemode();
        // Everything asks unless it is known to only read. A script's calls ask one by one.
        let free = script
            || (name == "read" && self.reads_freely(input, &kit.skills))
            || (browser.is_some() && !browser::needs_approval(input))
            || server.is_some_and(|t| t.trusted_read_only);
        // What a script changes or runs is shown, also when the user allowed it for good.
        let card = card || !free;
        let known = server.is_some() || browser.is_some() || matches!(name, "read" | "bash" | "edit" | "write");
        let decision = if free || !known {
            Decision::Approve
        } else {
            // "Don't ask again" for the browser covers one command.
            let gate = match browser {
                Some(_) => format!("{name} {}", input["command"].as_str().unwrap_or("?")),
                None => name.to_owned(),
            };
            let _one_at_a_time = lock(&self.asking);
            self.host.approve(&gate, input, cancel)
        };
        if card {
            self.host.event(Event::ToolStart { id: id.into(), name: name.into(), args: input.clone() });
        }
        let mut file = None;
        let mut ms = 0;
        let output = match decision {
            _ if cancel.is_cancelled() => ToolOutput::err("Interrupted by the user"),
            Decision::Deny(reason) => ToolOutput::err(reason),
            Decision::Approve => {
                self.host.event(Event::Status(format!("Running {name}…")));
                let began = Instant::now();
                let path =
                    matches!(name, "edit" | "write").then(|| input["path"].as_str().map(|p| tools::resolve(&self.config.cwd, p))).flatten();
                let before = path.as_deref().and_then(snapshot);
                let out = if let Some(t) = server {
                    t.client.call(&t.tool.name, input, cancel)
                } else if let Some(b) = browser {
                    b.run(input, cancel, &self.browser_ui(cancel))
                } else if script {
                    self.script(id, input, kit, cancel)
                } else {
                    let mut update = |text: &str| {
                        if card {
                            self.host.event(Event::ToolUpdate { id: id.into(), text: text.into() });
                        }
                    };
                    tools::run(name, input, &self.config.cwd, cancel, &mut update)
                        .unwrap_or_else(|| ToolOutput::err(format!("Tool {name} not found")))
                };
                ms = began.elapsed().as_millis() as u64;
                file = path.filter(|_| !out.is_error).map(|path| FileChange { after: snapshot(&path), before, line: out.line, path });
                out
            }
        };
        if card {
            self.tool_end(id, name, &output, ms, file);
        }
        output
    }

    /// Runs a codemode script. Of its calls the chat shows those that ask, not those that only look.
    fn script(&self, id: &str, input: &Value, kit: &Kit, cancel: &Cancel) -> ToolOutput {
        let Some(code) = input["code"].as_str() else { return ToolOutput::err("Invalid arguments: \"code\" must be a string.") };
        let calls = AtomicUsize::new(0);
        let execute = |name: &str, args: Value, cancel: &Cancel| {
            let id = format!("{id}/{}", calls.fetch_add(1, Ordering::Relaxed) + 1);
            let out = self.perform(&id, name, &args, kit, cancel, false);
            match (out.value, out.images.into_iter().next()) {
                (Some(value), _) => Ok(value),
                _ if out.is_error => Err(out.text),
                (None, Some((mime, data))) => Ok(json!({ "type": "image", "data": data, "mimeType": mime, "note": out.text })),
                (None, None) => Ok(out.text.into()),
            }
        };
        let mut store = lock(&self.store).clone();
        let out = codemode::run(code, &self.script_kit(kit), &mut store, &execute, cancel);
        *lock(&self.store) = store;
        out
    }

    /// The tools a script can call, as it sees them.
    fn script_kit(&self, kit: &Kit) -> codemode::Kit {
        let mut out = codemode::Kit::default();
        let built_in = tools::definitions().into_iter().chain(self.browser.as_ref().map(|_| browser::definition()));
        out.tools.extend(built_in.map(|t| {
            let name = t["name"].as_str().unwrap_or("").to_owned();
            codemode::Tool {
                description: t["description"].as_str().unwrap_or("").into(),
                schema: t["input_schema"].clone(),
                output: script_output(&name).into(),
                namespace: None,
                name,
            }
        }));
        for t in &kit.mcp {
            let namespace = out.namespaces.iter().position(|n| n.name == t.namespace).unwrap_or_else(|| {
                let (description, instructions) = (t.about.clone(), t.client.instructions.clone());
                out.namespaces.push(codemode::Namespace { name: t.namespace.clone(), description, instructions });
                out.namespaces.len() - 1
            });
            let structured = t.tool.output.as_ref().map_or("unknown".into(), codemode::declare::of);
            out.tools.push(codemode::Tool {
                name: t.name.clone(),
                description: t.tool.description.clone(),
                schema: t.tool.schema.clone(),
                output: format!("{{ content: Array<unknown>; structuredContent?: {structured}; isError?: boolean; }}"),
                namespace: Some(namespace),
            });
        }
        out
    }

    // ------------------------------------------------------------ browser
    fn browser_ui<'a>(&'a self, cancel: &'a Cancel) -> browser::Ui<'a> {
        browser::Ui {
            download: Box::new(move || {
                let _one_at_a_time = lock(&self.asking);
                self.host.download_browser(cancel)
            }),
            progress: Box::new(|line| self.host.event(Event::Status(line.into()))),
        }
    }
}

/// What a script's call of a built-in tool resolves to.
fn script_output(tool: &str) -> &'static str {
    match tool {
        "bash" => "{ output: string; truncated: boolean; full_output_path?: string; exit_code: number; wall_time_seconds: number; }",
        "read" | "browser" => "string | { type: \"image\"; data: string; mimeType: string; note: string; }",
        _ => "string",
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
