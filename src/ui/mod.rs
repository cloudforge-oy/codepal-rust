//! The desktop app: a three-pane workbench (explorer, editor, chat) on Rune.
//!
//! State lives in [`App`] on the UI thread. Agent sessions, the portal and the keyring run on
//! other threads and report through [`Msg`]s, which [`poll`] applies.

pub mod chat;
pub mod connect;
pub mod demo;
pub mod editor;
pub mod explorer;
pub mod mcp;
pub mod theme;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{CloseResponse, FileDialogOptions, Key as KeyName, KeyEvent, Tx, Waker};
use serde_json::Value;

use crate::agent::gateway::{Gateway, Key, normalize_base};
use crate::agent::{Cancel, Config, Decision, Event, Host, Session};
use crate::browser::{self, Recording};
use crate::catalog::{self, Balance, Model};
use crate::mcp::config::Live;
use crate::store::{self, Saved};

/// What other threads tell the UI. Those of a conversation carry its number, so that events of
/// one that was replaced are dropped.
pub enum Msg {
    Agent(u64, Event),
    Approval {
        conversation: u64,
        tool: String,
        input: Value,
        reply: Sender<Decision>,
    },
    Trust {
        conversation: u64,
        folder: PathBuf,
        reply: Sender<bool>,
    },
    /// There is no browser: may Chromium be downloaded?
    Download {
        conversation: u64,
        reply: Sender<bool>,
    },
    /// The browser opened for recording, or why it did not.
    Recording(u64, Result<(), String>),
    Recorded(u64, Result<Recording, String>),
    Models(Vec<Model>),
    Balance(Balance),
    KeyLoaded(Option<String>),
    OpenUrl(String),
    /// The fetched key, and whether the keyring kept it.
    Portal(Result<(String, bool), crate::portal::Error>),
}

/// Sends messages to the UI thread and wakes it.
#[derive(Clone)]
pub struct Port {
    tx: Sender<Msg>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Port {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        if let Some(w) = &*self.waker.lock().unwrap_or_else(|e| e.into_inner()) {
            w();
        }
    }
}

struct Bridge {
    port: Port,
    conversation: u64,
    data: PathBuf,
}

/// Waits for the UI's answer, or `None` once `cancel` is set or the question was dropped.
fn answer<T>(rx: &Receiver<T>, cancel: &Cancel) -> Option<T> {
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Timeout) if !cancel.is_cancelled() => {}
            Err(_) => return None,
        }
    }
}

impl Host for Bridge {
    fn event(&self, event: Event) {
        self.port.send(Msg::Agent(self.conversation, event));
    }

    fn approve(&self, tool: &str, input: &Value, cancel: &Cancel) -> Decision {
        let (reply, rx) = channel();
        self.port.send(Msg::Approval { conversation: self.conversation, tool: tool.into(), input: input.clone(), reply });
        answer(&rx, cancel).unwrap_or_else(|| Decision::Deny("Cancelled".into()))
    }

    fn trust_project(&self, folder: &Path, cancel: &Cancel) -> bool {
        store::trusted(&self.data, folder).unwrap_or_else(|| {
            let (reply, rx) = channel();
            self.port.send(Msg::Trust { conversation: self.conversation, folder: folder.into(), reply });
            answer(&rx, cancel).unwrap_or(false)
        })
    }

    fn download_browser(&self, cancel: &Cancel) -> bool {
        let (reply, rx) = channel();
        self.port.send(Msg::Download { conversation: self.conversation, reply });
        answer(&rx, cancel).unwrap_or(false)
    }
}

/// A question that must be answered before something is lost.
#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    CloseTab(u64),
    OpenFolder(PathBuf),
    Quit,
    RemoveServer(String),
}

pub struct App {
    pub data: PathBuf,
    /// Scenes and snapshots: no keyring, no network, nothing saved.
    pub offline: bool,
    pub saved: Saved,
    pub root: PathBuf,
    pub explorer: explorer::Explorer,
    pub editor: editor::Editor,
    pub chat: chat::Chat,
    pub connect: connect::Connect,
    pub mcp: mcp::Panel,
    pub confirm: Option<Confirm>,
    pub trust: Option<(PathBuf, Sender<bool>)>,
    /// Asks whether to download Chromium.
    pub download: Option<Sender<bool>>,
    /// Whose `.agents/skills` apply.
    pub home: PathBuf,
    /// How to start the agent's browser, when not in the usual way.
    pub browser: Option<browser::Options>,
    pub models: Vec<Model>,
    pub model_menu: rune_kit::SelectState,
    pub balance: Option<f64>,
    /// `CLOUDCODE_MODEL`, until another is picked. Not saved.
    model_override: Option<String>,
    /// The gateway and the portal that keys, prices and balances come from.
    pub gateway: String,
    pub portal: String,
    key: Key,
    session: Option<Arc<Session>>,
    conversation: u64,
    quitting: bool,
    port: Port,
    inbox: Receiver<Msg>,
}

impl App {
    pub fn new(data: PathBuf, folder: Option<PathBuf>, offline: bool) -> App {
        let saved = if offline { Saved::default() } else { store::load(&data) };
        let root = store::initial_workspace(folder, &saved);
        let (tx, inbox) = channel();
        let env_key = std::env::var("CLOUDCODE_TOKEN").ok().filter(|k| !offline && !k.trim().is_empty());
        let mut app = App {
            explorer: explorer::Explorer::default(),
            editor: editor::Editor::default(),
            chat: chat::Chat::default(),
            connect: connect::Connect { has_key: offline || env_key.is_some(), from_env: env_key.is_some(), ..Default::default() },
            mcp: mcp::Panel::default(),
            confirm: None,
            trust: None,
            download: None,
            home: crate::platform::home(),
            browser: None,
            models: catalog::bundled(),
            model_menu: Default::default(),
            balance: None,
            model_override: std::env::var("CLOUDCODE_MODEL").ok().filter(|_| !offline),
            gateway: std::env::var("CLOUDCODE_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE.into()),
            portal: catalog::portal_base(),
            key: Key::new(env_key),
            session: None,
            conversation: 0,
            quitting: false,
            port: Port { tx, waker: Arc::default() },
            inbox,
            data,
            offline,
            saved,
            root,
        };
        app.explorer.set_root(&app.root);
        app
    }

    /// The open file or selection for the chat, unless it is one of CodePal's own files: mcp.json
    /// can hold keys, and may lie inside the folder when that is the home folder.
    pub fn context(&self) -> Option<editor::Context> {
        let own = crate::platform::canonicalize(&self.data).unwrap_or_else(|_| self.data.clone());
        let tab = self.editor.active()?;
        if tab.path.starts_with(&self.data) || tab.path.starts_with(own) { None } else { self.editor.context(&self.root) }
    }

    /// Runs `f` on another thread and sends what it returns.
    fn background(&self, f: impl FnOnce(&Port) -> Option<Msg> + Send + 'static) {
        if self.offline {
            return;
        }
        let port = self.port.clone();
        std::thread::spawn(move || {
            if let Some(msg) = f(&port) {
                port.send(msg);
            }
        });
    }

    fn start(&mut self) {
        if self.offline {
            return;
        }
        let portal = self.portal.clone();
        self.background(move |_| catalog::fetch(&portal).ok().map(Msg::Models));
        if self.connect.has_key {
            self.refresh_balance();
        } else {
            self.background(|_| Some(Msg::KeyLoaded(store::load_key())));
        }
    }

    pub fn refresh_balance(&mut self) {
        let Some(key) = self.key.get() else {
            self.balance = None;
            return;
        };
        let portal = self.portal.clone();
        self.background(move |_| Some(Msg::Balance(catalog::balance(&portal, &key))));
    }

    /// The chosen model if the catalog still has it, or the catalog's first.
    pub fn model(&self) -> &str {
        let wanted = self.model_override.as_deref().or(self.saved.model.as_deref()).filter(|w| self.models.iter().any(|m| m.id == *w));
        wanted.or(self.models.first().map(|m| m.id.as_str())).unwrap_or_default()
    }

    pub fn set_model(&mut self, id: &str) {
        self.model_override = None;
        self.saved.model = Some(id.to_owned());
        if let Some(s) = &self.session {
            s.set_model(id);
        }
    }

    // ------------------------------------------------------------ conversation
    pub fn mcp_file(&self) -> PathBuf {
        store::mcp_config_path(&self.data)
    }

    /// The running conversation's session; starting one starts its MCP servers.
    pub fn session(&mut self) -> Option<Arc<Session>> {
        if self.offline {
            return None;
        }
        if self.session.is_none() {
            let config = Config {
                cwd: self.root.clone(),
                mcp_config: self.mcp_file(),
                home: self.home.clone(),
                browser: Some(self.browser.clone().unwrap_or_else(|| browser::Options::new(&self.root, &self.data))),
                gateway: Gateway::new(&normalize_base(&self.gateway), self.key.clone()),
                models: self.models.clone(),
                model: self.model().to_owned(),
                retry_delay: Duration::from_secs(2),
            };
            let host = Bridge { port: self.port.clone(), conversation: self.conversation, data: self.data.clone() };
            self.session = Some(Arc::new(Session::new(config, Arc::new(host))));
            self.mcp.changed = false;
        }
        self.session.clone()
    }

    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }

    pub fn stop(&self) {
        if let Some(s) = &self.session {
            s.abort();
        }
    }

    pub fn new_conversation(&mut self, tx: &mut Tx) {
        self.conversation += 1;
        self.trust = None;
        self.download = None;
        if let Some(s) = self.session.take() {
            std::thread::spawn(move || s.close()); // waits for its servers to exit
        }
        self.chat.reset();
        self.explorer.changed.clear();
        self.mcp.live = None;
        self.mcp.changed = false;
        tx.focus_when_shown("composer", false);
    }

    /// Starts recording the user's own steps in the browser, or stops and shows them as code.
    pub fn toggle_recording(&mut self) {
        let starting = match self.chat.recording {
            chat::Recorder::Off => true,
            chat::Recorder::On => false,
            chat::Recorder::Busy => return,
        };
        let Some(session) = self.session() else { return };
        self.chat.recording = chat::Recorder::Busy;
        let id = self.conversation;
        self.background(move |_| {
            Some(if starting { Msg::Recording(id, session.record_start()) } else { Msg::Recorded(id, session.record_stop()) })
        });
    }

    fn recorded(&mut self, result: Result<Recording, String>) {
        self.chat.recording = chat::Recorder::Off;
        match result {
            Ok(r) => {
                self.chat.recordings += 1;
                let title = format!("recording-{}.spec.ts", self.chat.recordings);
                self.editor.open_text(&title, browser::test_file(&r, &crate::platform::today()));
            }
            Err(e) => self.chat.error(format!("Recording: {e}")),
        }
    }

    // ------------------------------------------------------------ files
    pub fn open_file(&mut self, path: &Path, line: Option<usize>, tx: &mut Tx) {
        match self.editor.open(&self.root, path, line) {
            Ok(()) => {
                self.explorer.select(path);
                tx.focus_when_shown(editor::KEY, false);
                self.editor.reveal(tx);
            }
            Err(e) => self.chat.error(e),
        }
    }

    pub fn save_file(&mut self) {
        if let Err(e) = self.editor.save() {
            self.chat.error(e);
        } else if self.editor.active().is_some_and(|t| t.path == self.mcp_file()) {
            self.mcp.changed = true;
            self.mcp.reload(&self.mcp_file());
        }
    }

    pub fn close_tab(&mut self, id: u64) {
        if self.editor.is_dirty(id) {
            self.confirm = Some(Confirm::CloseTab(id));
        } else {
            self.editor.close(id);
        }
    }

    pub fn pick_folder(&mut self, tx: &mut Tx) {
        let options = FileDialogOptions { title: "Open folder".into(), directory: Some(self.root.clone()), ..Default::default() };
        tx.open_folder(options, |s: &mut App, answer, tx| match answer {
            Ok(Some(dir)) if s.editor.any_dirty() => s.confirm = Some(Confirm::OpenFolder(dir)),
            Ok(Some(dir)) => s.open_folder(dir, tx),
            Ok(None) => {}
            Err(e) => s.chat.error(format!("The folder dialog did not open: {e}")),
        });
    }

    fn open_folder(&mut self, dir: PathBuf, tx: &mut Tx) {
        self.root = crate::platform::canonicalize(&dir).unwrap_or(dir);
        self.saved.workspace = Some(self.root.clone());
        self.persist();
        self.editor = editor::Editor::default();
        self.new_conversation(tx);
        self.explorer = explorer::Explorer::default();
        self.explorer.set_root(&self.root);
        tx.set_title(self.title());
    }

    pub fn title(&self) -> String {
        let name = self.root.file_name().map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned());
        format!("{name} — CodePal")
    }

    /// After a command ran or the window came back: anything on disk may have changed.
    pub fn refresh_files(&mut self) {
        self.explorer.refresh(&self.root);
        self.editor.revalidate();
    }

    pub fn persist(&self) {
        if !self.offline {
            store::save(&self.data, &self.saved);
        }
    }

    pub fn confirmed(&mut self, tx: &mut Tx) {
        match self.confirm.take() {
            Some(Confirm::CloseTab(id)) => self.editor.close(id),
            Some(Confirm::OpenFolder(dir)) => self.open_folder(dir, tx),
            Some(Confirm::RemoveServer(name)) => self.mcp_edit(|file| crate::mcp::config::remove_server(file, &name)),
            Some(Confirm::Quit) => {
                self.quit();
                tx.quit();
            }
            None => {}
        }
    }

    fn quit(&mut self) {
        self.quitting = true;
        self.persist();
        if let Some(s) = self.session.take() {
            s.close();
        }
    }

    pub fn answer_trust(&mut self, trust: Option<bool>) {
        if let Some((folder, reply)) = self.trust.take() {
            if let Some(t) = trust {
                store::remember_trust(&self.data, &folder, t);
            }
            let _ = reply.send(trust == Some(true));
        }
    }

    pub fn answer_download(&mut self, yes: bool) {
        if let Some(reply) = self.download.take() {
            let _ = reply.send(yes);
        }
    }

    fn modal_open(&self) -> bool {
        self.confirm.is_some() || self.trust.is_some() || self.download.is_some() || self.connect.open || self.mcp.open
    }

    // ------------------------------------------------------------ messages
    pub fn apply(&mut self, msg: Msg, tx: &mut Tx) {
        match msg {
            Msg::Agent(c, e) if c == self.conversation => {
                let wrote = matches!(&e, Event::ToolEnd { file: Some(_), .. });
                self.agent_event(e);
                if wrote {
                    self.editor.reveal(tx);
                }
            }
            Msg::Approval { conversation, tool, input, reply } if conversation == self.conversation => {
                self.saved.show_chat |= !self.chat.always.contains(&tool);
                self.chat.ask(&self.root, tool, input, reply);
            }
            Msg::Trust { conversation, folder, reply } if conversation == self.conversation => self.trust = Some((folder, reply)),
            Msg::Download { conversation, reply } if conversation == self.conversation => self.download = Some(reply),
            Msg::Recording(c, result) if c == self.conversation => match result {
                Ok(()) => {
                    self.chat.recording = chat::Recorder::On;
                    self.chat.notice(
                        "Recording: use the browser window (type an address, click, fill in). Press the record button again to stop."
                            .into(),
                    );
                }
                Err(e) => {
                    self.chat.recording = chat::Recorder::Off;
                    self.chat.error(format!("Recording: {e}"));
                }
            },
            Msg::Recorded(c, result) if c == self.conversation => self.recorded(result),
            // Of a closed conversation.
            Msg::Agent(..) | Msg::Approval { .. } | Msg::Trust { .. } | Msg::Download { .. } | Msg::Recording(..) | Msg::Recorded(..) => {}
            Msg::Models(m) => {
                self.models = m;
                // A conversation may have begun with the bundled list, and must use what the picker shows.
                if let Some(s) = &self.session {
                    s.set_models(self.models.clone());
                    s.set_model(self.model());
                }
            }
            Msg::Balance(b) => {
                self.balance = if let Balance::Amount(a) = b { Some(a) } else { None };
                match b {
                    Balance::Unauthorized => self.connect.rejected = true,
                    Balance::Amount(_) => self.connect.rejected = false,
                    Balance::Unknown => {}
                }
            }
            // The user may have pasted one while the keyring was being unlocked.
            Msg::KeyLoaded(_) if self.connect.has_key => {}
            Msg::KeyLoaded(Some(k)) => {
                self.set_key(Some(k));
                self.connect.open = false;
            }
            Msg::KeyLoaded(None) => self.connect.open = true,
            Msg::OpenUrl(url) => {
                if tx.open_url_redacted(&url).is_err() {
                    self.connect.error = Some("No browser could be opened. Paste a token below instead.".into());
                }
            }
            Msg::Portal(result) => {
                self.connect.busy = None;
                match result {
                    Ok((key, kept)) => {
                        self.set_key(Some(key));
                        self.connect.open = false;
                        if !kept {
                            self.chat.notice("No keyring is available, so the key lasts until CodePal closes.".into());
                        }
                    }
                    Err(e) if e.code == "cancelled" => {}
                    Err(e) => {
                        self.connect.needs_dashboard = e.code == "no_active_key";
                        self.connect.error = Some(e.text());
                    }
                }
            }
        }
    }

    pub fn set_key(&mut self, key: Option<String>) {
        self.connect.has_key = key.is_some();
        self.connect.rejected = false;
        self.key.set(key);
        self.refresh_balance();
    }

    fn agent_event(&mut self, e: Event) {
        match &e {
            Event::ToolEnd { name, file, is_error, .. } => {
                if let Some(f) = file {
                    if f.path.starts_with(&self.root) {
                        self.editor.agent_changed(&self.root, f);
                        self.explorer.mark_changed(&self.root, &f.path);
                    }
                } else if name != "read" && !(*is_error && name == "edit") {
                    self.refresh_files();
                }
            }
            Event::ToolStart { id, name, args } => {
                self.chat.tool_started(&self.root, id.clone(), name.clone(), args);
                self.chat.status = format!("Running {name}…");
            }
            Event::Usage { .. } => self.refresh_balance(),
            Event::Error(m) if chat::is_auth_error(m) => self.connect.rejected = self.connect.has_key,
            Event::McpChanged => self.mcp.live = self.session.as_ref().map(|s| s.mcp_status()),
            Event::Settled { .. } => {
                self.trust = None;
                // Recording may be what asks.
                if self.chat.recording != chat::Recorder::Busy {
                    self.download = None;
                }
            }
            _ => {}
        }
        self.chat.event(e);
    }

    /// Changes mcp.json and shows the result.
    pub fn mcp_edit(&mut self, change: impl FnOnce(&Path) -> Result<(), String>) {
        let file = self.mcp_file();
        match change(&file) {
            Ok(()) => {
                self.mcp.changed = true;
                self.editor.revalidate(); // mcp.json may be open
            }
            Err(e) => self.mcp.error = Some(e),
        }
        self.mcp.reload(&file);
    }

    pub fn open_mcp(&mut self) {
        self.mcp.open = true;
        self.mcp.error = None;
        self.mcp.live = self.session.as_ref().map(|s| s.mcp_status());
        self.mcp.reload(&self.mcp_file());
    }

    pub fn mcp_live(&self) -> Option<&[Live]> {
        self.mcp.live.as_ref().map(|l| l.0.as_slice())
    }
}

const DEFAULT_BASE: &str = "https://api.cloudcode.one";

// ---------------------------------------------------------------- hooks
pub fn setup(s: &mut App, waker: Waker) {
    *s.port.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    s.start();
}

pub fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(msg) = s.inbox.try_recv() {
        s.apply(msg, tx);
        changed = true;
    }
    changed
}

pub fn on_focus(s: &mut App, focused: bool, _: &mut Tx) {
    if focused && !s.offline {
        s.refresh_files();
    }
}

pub fn on_close(s: &mut App, _: &mut Tx) -> CloseResponse {
    if !s.quitting && s.editor.any_dirty() {
        s.confirm = Some(Confirm::Quit);
        return CloseResponse::Defer;
    }
    s.quit();
    CloseResponse::Close
}

/// Window-wide shortcuts, before the focused control sees the key.
pub fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let KeyName::Command(c) = ev.key else { return false };
    if ev.mods.alt || s.modal_open() {
        return false;
    }
    match (c, ev.mods.shift) {
        ('s', false) => s.save_file(),
        ('w', false) => {
            if let Some(id) = s.editor.active {
                s.close_tab(id);
            }
        }
        ('o', false) => s.pick_folder(tx),
        ('b', false) => s.saved.show_explorer = !s.saved.show_explorer,
        ('j', false) => s.saved.show_chat = !s.saved.show_chat,
        ('n', true) => s.new_conversation(tx),
        ('l', false) => {
            s.saved.show_chat = true;
            s.chat.context_on = true;
            tx.focus_when_shown("composer", false);
        }
        _ => return false,
    }
    true
}
