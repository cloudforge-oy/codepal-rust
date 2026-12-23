//! The connection to Chrome: the DevTools protocol over a pipe (or a local WebSocket on Windows),
//! and what its events say about the open tabs.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

use super::record::{Action, Step};
use crate::agent::Cancel;

/// Name of the JavaScript world CodePal's helpers live in; pages can't see it.
pub const WORLD: &str = "codepal";
pub const HELPERS: &str = include_str!("page.js");
const BINDING: &str = "codepalRecord";
const MAX_CONSOLE: usize = 500;
const MAX_REQUESTS: usize = 1000;
const MAX_STEPS: usize = 5000;
const MAX_MESSAGE: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Cancelled,
    TimedOut(String),
    /// Chrome ended or the user closed it.
    Closed,
    /// The page shows a dialog, and does nothing else until it is answered.
    Dialog,
    Protocol(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("Interrupted by the user"),
            Error::TimedOut(what) => write!(f, "Timed out: {what}"),
            Error::Closed => f.write_str("The browser is not open. Start with command \"open\" and a URL."),
            Error::Dialog => f.write_str("The page shows a dialog. Answer it with dialog-accept or dialog-dismiss."),
            Error::Protocol(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Dialog {
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Chooser {
    pub session: String,
    pub node: u64,
    pub multiple: bool,
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// error, warning, info, log, debug
    pub level: String,
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Its number for the `request` command, from 1.
    pub number: usize,
    pub id: String,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub headers: Value,
    pub body: Option<String>,
    pub response: Value,
    pub failure: Option<String>,
    pub started: f64,
    pub ended: Option<f64>,
}

#[derive(Debug, Default)]
pub struct Tab {
    /// Also the id of its main frame.
    pub target: String,
    pub session: String,
    pub url: String,
    /// Changes with every new document.
    pub document: u64,
    /// Counts navigations, also those inside a document.
    pub navigations: u64,
    /// Set up: its events arrive.
    pub ready: bool,
    pub loading: bool,
    pub dom_ready: bool,
    pub dialog: Option<Dialog>,
    pub chooser: Option<Chooser>,
    pub console: VecDeque<Entry>,
    pub requests: VecDeque<Request>,
    pub request_count: usize,
    /// Requests the page itself is waiting for.
    pub busy: HashSet<String>,
    pub drag: Option<Value>,
    /// The page (not the user) asked for the navigation now under way.
    own_navigation: bool,
}

#[derive(Default)]
pub struct State {
    replies: HashMap<u64, Result<Value, String>>,
    waiting: HashSet<u64>,
    /// The last set-up command of each new session.
    setting_up: HashMap<u64, String>,
    pub closed: bool,
    pub tabs: Vec<Tab>,
    /// Target of the tab the commands work on.
    pub current: String,
    /// Session to the tab's target it belongs to, for iframes in their own process too.
    owners: HashMap<String, String>,
    /// Frames with a process, and so a session, of their own.
    pub frames: HashMap<String, String>,
    /// CodePal's world in each frame: (session, frame) to context id.
    pub worlds: HashMap<(String, String), u64>,
    pub recording: Option<Vec<Step>>,
}

impl State {
    pub fn tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.target == self.current)
    }
    fn of_session(&mut self, session: &str) -> Option<&mut Tab> {
        let target = self.owners.get(session)?;
        self.tabs.iter_mut().find(|t| t.target == *target)
    }
    fn record(&mut self, tab: &str, action: Action) {
        if let Some(steps) = self.recording.as_mut().filter(|s| s.len() < MAX_STEPS) {
            Step { tab: tab.into(), action }.add_to(steps);
        }
    }

    /// Applies an event; returns commands to send in answer to it.
    fn event(&mut self, session: &str, method: &str, p: &Value) -> Vec<(String, &'static str, Value)> {
        let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
        match method {
            "Target.attachedToTarget" => return self.attached(session, p),
            "Target.detachedFromTarget" => {
                let gone = text(&p["sessionId"]);
                self.worlds.retain(|k, _| k.0 != gone);
                self.frames.retain(|_, s| *s != gone);
                if self.tabs.iter().any(|t| t.session == gone) {
                    self.tabs.retain(|t| t.session != gone);
                    if self.tab().is_none() {
                        self.current = self.tabs.last().map(|t| t.target.clone()).unwrap_or_default();
                    }
                }
                self.owners.remove(&gone);
                return Vec::new();
            }
            "Runtime.executionContextCreated" => {
                let c = &p["context"];
                if c["name"] == WORLD {
                    let frame = text(&c["auxData"]["frameId"]);
                    self.worlds.insert((session.into(), frame), c["id"].as_u64().unwrap_or(0));
                }
                return Vec::new();
            }
            "Runtime.executionContextDestroyed" => {
                let id = p["executionContextId"].as_u64();
                self.worlds.retain(|k, v| k.0 != session || Some(*v) != id);
                return Vec::new();
            }
            "Runtime.executionContextsCleared" => {
                self.worlds.retain(|k, _| k.0 != session);
                return Vec::new();
            }
            _ => {}
        }
        let recording = self.recording.is_some();
        let Some(tab) = self.of_session(session) else { return Vec::new() };
        let main = p["frameId"] == tab.target.as_str() && session == tab.session;
        let mut step = None;
        match method {
            "Page.frameRequestedNavigation" if main && p["disposition"] == "currentTab" => tab.own_navigation = true,
            "Page.frameStartedNavigating" if main => {
                let own = std::mem::take(&mut tab.own_navigation);
                match p["navigationType"].as_str() {
                    Some("differentDocument") if !own => step = Some(Action::Goto(text(&p["url"]))),
                    Some("reload" | "reloadBypassingCache") if !own => step = Some(Action::Reload),
                    Some("historyDifferentDocument" | "historySameDocument") if !own => step = Some(Action::History(text(&p["url"]))),
                    _ => {}
                }
            }
            "Page.frameStartedLoading" if main => (tab.loading, tab.dom_ready) = (true, false),
            "Page.frameStoppedLoading" if main => (tab.loading, tab.dom_ready) = (false, true),
            "Page.domContentEventFired" if session == tab.session => tab.dom_ready = true,
            "Page.frameNavigated" if p["frame"]["id"] == tab.target.as_str() => {
                tab.url = text(&p["frame"]["url"]) + p["frame"]["urlFragment"].as_str().unwrap_or("");
                tab.document += 1;
                tab.navigations += 1;
                (tab.dialog, tab.chooser) = (None, None);
                tab.busy.clear();
            }
            "Page.navigatedWithinDocument" if main => {
                tab.url = text(&p["url"]);
                tab.navigations += 1;
            }
            "Page.javascriptDialogOpening" => {
                tab.dialog = Some(Dialog { kind: text(&p["type"]), message: text(&p["message"]) });
            }
            "Page.javascriptDialogClosed" => tab.dialog = None,
            "Page.fileChooserOpened" => {
                let multiple = p["mode"] == "selectMultiple";
                let node = p["backendNodeId"].as_u64();
                tab.chooser = node.map(|node| Chooser { session: session.into(), node, multiple });
            }
            "Page.downloadWillBegin" => {
                tab.log("warning", format!("Download blocked: {}", text(&p["suggestedFilename"])), &p["url"], &Value::Null)
            }
            "Input.dragIntercepted" => tab.drag = Some(p["data"].clone()),
            "Runtime.consoleAPICalled" => {
                let level = match p["type"].as_str().unwrap_or("log") {
                    "assert" => "error",
                    l @ ("error" | "warning" | "info" | "debug") => l,
                    _ => "log",
                };
                let args = p["args"].as_array().into_iter().flatten().map(|a| match &a["value"] {
                    Value::String(s) => s.clone(),
                    Value::Null => {
                        a["unserializableValue"].as_str().or(a["description"].as_str()).or(a["type"].as_str()).unwrap_or("").into()
                    }
                    v => v.to_string(),
                });
                let top = &p["stackTrace"]["callFrames"][0];
                tab.log(level, args.collect::<Vec<_>>().join(" "), &top["url"], &top["lineNumber"]);
            }
            "Runtime.exceptionThrown" => {
                let e = &p["exceptionDetails"];
                let message = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("");
                tab.log("error", message.lines().next().unwrap_or("").into(), &e["url"], &e["lineNumber"]);
            }
            "Log.entryAdded" => {
                let e = &p["entry"];
                let level = if e["level"] == "verbose" { "debug" } else { e["level"].as_str().unwrap_or("info") };
                tab.log(level, text(&e["text"]), &e["url"], &e["lineNumber"]);
            }
            "Network.requestWillBeSent" => tab.requested(p, session),
            "Network.responseReceived" => {
                if let Some(r) = tab.request(p) {
                    r.kind = text(&p["type"]);
                    r.response = p["response"].clone();
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                tab.busy.remove(p["requestId"].as_str().unwrap_or(""));
                if let Some(r) = tab.request(p) {
                    r.ended = p["timestamp"].as_f64();
                    r.failure = p["errorText"].as_str().map(str::to_owned);
                }
            }
            "Runtime.bindingCalled" if recording && p["name"] == BINDING => {
                step = serde_json::from_str(p["payload"].as_str().unwrap_or("")).ok().and_then(|v| Action::from_page(&v));
            }
            _ => {}
        }
        if let (Some(action), true) = (step, recording) {
            let target = tab.target.clone();
            self.record(&target, action);
        }
        Vec::new()
    }

    fn attached(&mut self, parent: &str, p: &Value) -> Vec<(String, &'static str, Value)> {
        let info = &p["targetInfo"];
        let (session, target) = (p["sessionId"].as_str().unwrap_or("").to_owned(), info["targetId"].as_str().unwrap_or("").to_owned());
        let mut commands: Vec<(&'static str, Value)> = Vec::new();
        match info["type"].as_str() {
            Some("page") => {
                self.owners.insert(session.clone(), target.clone());
                let url = info["url"].as_str().unwrap_or("").to_owned();
                // Opened by a page, or by the user.
                let opener = info["openerId"].as_str().filter(|o| self.tabs.iter().any(|t| t.target == *o)).map(str::to_owned);
                // What a page opens a tab with follows from the click that did it.
                let own_navigation = opener.is_some();
                self.tabs.push(Tab { target: target.clone(), session: session.clone(), url, own_navigation, ..Default::default() });
                if self.tabs.len() == 1 {
                    self.current.clone_from(&target);
                }
                self.record(&target, Action::NewTab { opener });
                commands.push(("Log.enable", json!({})));
            }
            Some("iframe") => {
                if let Some(owner) = self.owners.get(parent).cloned() {
                    self.owners.insert(session.clone(), owner);
                    self.frames.insert(target, session.clone());
                }
            }
            _ => return vec![(session, "Runtime.runIfWaitingForDebugger", json!({}))],
        }
        commands.extend([
            ("Page.enable", json!({})),
            ("Network.enable", json!({ "maxPostDataSize": 65_536 })),
            ("Runtime.enable", json!({})),
            ("Runtime.addBinding", json!({ "name": BINDING, "executionContextName": WORLD })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": HELPERS, "worldName": WORLD })),
            ("Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })),
            ("Runtime.runIfWaitingForDebugger", json!({})),
        ]);
        commands.into_iter().map(|(m, p)| (session.clone(), m, p)).collect()
    }
}

impl Tab {
    fn log(&mut self, level: &str, text: String, url: &Value, line: &Value) {
        if self.console.len() >= MAX_CONSOLE {
            self.console.pop_front();
        }
        let text = text.chars().take(2000).collect();
        let at = match (url.as_str(), line.as_u64()) {
            (Some(u), Some(l)) if !u.is_empty() => format!("{u}:{}", l + 1),
            (Some(u), None) => u.into(),
            _ => String::new(),
        };
        self.console.push_back(Entry { level: level.into(), text, at });
    }

    fn request(&mut self, p: &Value) -> Option<&mut Request> {
        self.requests.iter_mut().rev().find(|r| p["requestId"] == r.id.as_str())
    }

    fn requested(&mut self, p: &Value, session: &str) {
        let (id, r) = (p["requestId"].as_str().unwrap_or("").to_owned(), &p["request"]);
        let kind = p["type"].as_str().unwrap_or("").to_owned();
        let document = kind == "Document" && p["frameId"] == self.target.as_str() && session == self.session;
        // A redirect comes as a second request with the same id.
        if let Some(before) = self.request(p) {
            before.response = p["redirectResponse"].clone();
            before.ended = p["timestamp"].as_f64();
        } else if document {
            // Lists are "since the page loaded".
            self.requests.clear();
            self.console.clear();
            self.request_count = 0;
        }
        if matches!(kind.as_str(), "XHR" | "Fetch") {
            self.busy.insert(id.clone());
        }
        if self.requests.len() >= MAX_REQUESTS {
            self.requests.pop_front();
        }
        self.request_count += 1;
        self.requests.push_back(Request {
            number: self.request_count,
            id,
            kind,
            method: r["method"].as_str().unwrap_or("").into(),
            url: r["url"].as_str().unwrap_or("").into(),
            headers: r["headers"].clone(),
            body: r["postData"].as_str().map(str::to_owned),
            started: p["timestamp"].as_f64().unwrap_or(0.0),
            ..Default::default()
        });
    }
}

// ---------------------------------------------------------------- transport
pub type Transport = (Send_, Receive);
type Send_ = Box<dyn FnMut(&str) -> std::io::Result<()> + Send>;
type Receive = Box<dyn FnMut() -> Option<Vec<u8>> + Send>;

/// JSON messages, each ended by a zero byte.
pub fn pipe(mut to: impl Write + Send + 'static, from: impl Read + Send + 'static) -> Transport {
    let mut from = BufReader::new(from);
    let send = move |text: &str| {
        to.write_all(text.as_bytes())?;
        to.write_all(b"\0")?;
        to.flush()
    };
    let receive = move || {
        let mut message = Vec::new();
        from.read_until(0, &mut message).ok().filter(|n| *n > 0)?;
        message.pop();
        Some(message)
    };
    (Box::new(send), Box::new(receive))
}

pub fn socket(port: u16, path: &str) -> Result<Transport, String> {
    let error = |e: &dyn std::fmt::Display| format!("Could not connect to the browser: {e}");
    let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| error(&e))?;
    let (reading, writing) = (stream.try_clone().map_err(|e| error(&e))?, stream.try_clone().map_err(|e| error(&e))?);
    tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream).map_err(|e| error(&e))?;
    // Two ends of one connection: Chrome sends nothing on its own that would need an answer from the reader.
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let mut writer = WebSocket::from_raw_socket(writing, Role::Client, Some(config));
    let mut reader = WebSocket::from_raw_socket(reading, Role::Client, Some(config));
    let send = move |text: &str| writer.send(Message::text(text)).map_err(std::io::Error::other);
    let receive = move || loop {
        match reader.read().ok()? {
            Message::Text(t) => return Some(t.as_bytes().to_vec()),
            Message::Close(_) => return None,
            _ => {}
        }
    };
    Ok((Box::new(send), Box::new(receive)))
}

struct Shared {
    send: Mutex<Send_>,
    state: Mutex<State>,
    changed: Condvar,
    next: AtomicU64,
}

#[derive(Clone)]
pub struct Connection(Arc<Shared>);

impl Connection {
    pub fn new((send, mut receive): (Send_, Receive)) -> Connection {
        let c = Connection(Arc::new(Shared {
            send: Mutex::new(send),
            state: Mutex::default(),
            changed: Condvar::new(),
            next: AtomicU64::new(1),
        }));
        let reader = c.clone();
        std::thread::spawn(move || {
            while let Some(bytes) = receive() {
                let Ok(message) = serde_json::from_slice::<Value>(&bytes) else { continue };
                reader.received(message);
            }
            reader.state().closed = true;
            reader.0.changed.notify_all();
        });
        c
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn received(&self, mut m: Value) {
        let mut state = self.state();
        let mut commands = Vec::new();
        if let Some(id) = m["id"].as_u64() {
            if let Some(session) = state.setting_up.remove(&id)
                && let Some(tab) = state.tabs.iter_mut().find(|t| t.session == session)
            {
                tab.ready = true;
            }
            // Nobody waits for the answers to other commands sent from here.
            if state.waiting.remove(&id) {
                let reply = match m["error"]["message"].as_str() {
                    Some(e) => Err(e.to_owned()),
                    None => Ok(m["result"].take()),
                };
                state.replies.insert(id, reply);
            }
        } else {
            let method = m["method"].as_str().unwrap_or("");
            commands = state.event(m["sessionId"].as_str().unwrap_or(""), method, &m["params"]);
        }
        drop(state);
        self.0.changed.notify_all();
        for (session, method, params) in commands {
            let id = self.0.next.fetch_add(1, Ordering::Relaxed);
            if method == "Runtime.runIfWaitingForDebugger" {
                self.state().setting_up.insert(id, session.clone());
            }
            let _ = self.send(id, &session, method, params);
        }
    }

    fn send(&self, id: u64, session: &str, method: &str, params: Value) -> Result<(), Error> {
        let mut message = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            message["sessionId"] = session.into();
        }
        (self.0.send.lock().unwrap_or_else(|e| e.into_inner()))(&message.to_string()).map_err(|_| Error::Closed)
    }

    /// Sends a command and waits for its answer. A command to a tab that shows a dialog fails, also
    /// when the dialog opens meanwhile.
    pub fn call(&self, session: &str, method: &str, params: Value, timeout: Duration, cancel: &Cancel) -> Result<Value, Error> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        self.state().waiting.insert(id);
        let sent = self.send(id, session, method, params);
        let until = Instant::now() + timeout;
        let mut state = self.state();
        let result = loop {
            if let Some(reply) = state.replies.remove(&id) {
                return reply.map_err(Error::Protocol);
            }
            if sent.is_err() || state.closed || (!session.is_empty() && !state.owners.contains_key(session)) {
                break Error::Closed;
            }
            if method != "Page.handleJavaScriptDialog" && state.of_session(session).is_some_and(|t| t.dialog.is_some()) {
                break Error::Dialog;
            }
            if cancel.is_cancelled() {
                break Error::Cancelled;
            }
            if Instant::now() > until {
                break Error::TimedOut(method.into());
            }
            state = self.0.changed.wait_timeout(state, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        };
        state.waiting.remove(&id);
        Err(result)
    }

    /// Waits until `f` gives a value or the time is over.
    pub fn wait<T>(&self, timeout: Duration, cancel: &Cancel, mut f: impl FnMut(&mut State) -> Option<T>) -> Option<T> {
        let until = Instant::now() + timeout;
        let mut state = self.state();
        loop {
            if let Some(v) = f(&mut state) {
                return Some(v);
            }
            if state.closed || cancel.is_cancelled() || Instant::now() > until {
                return None;
            }
            state = self.0.changed.wait_timeout(state, Duration::from_millis(20)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}
