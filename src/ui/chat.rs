//! The conversation: streamed replies, tool cards, approvals, and the composer.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rune::{ClipboardContent, El, FileDialogOptions, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, memo, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Markdown, Select, SelectAppearance, SelectOption, Spinner, TextArea};
use serde_json::Value;

use super::App;
use super::theme::{self, chip, icon_button, mono};
use crate::agent::gateway::Usage;
use crate::agent::{Decision, Event, FileChange, WhileBusy, edit, tools};
use crate::workspace;
use crate::{browser, codemode};

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum ToolState {
    Running,
    Done,
    Failed,
}

pub struct ToolCard {
    id: String,
    name: String,
    summary: String,
    input: String,
    output: String,
    state: ToolState,
    ms: u64,
    file: Option<FileChange>,
}

pub struct Approval {
    tool: String,
    input: Value,
    path: Option<PathBuf>,
    what: String,
    body: String,
    /// Taken when answered.
    reply: Option<Sender<Decision>>,
    outcome: String,
}

pub enum Block {
    User { text: String, images: usize, context: Option<String> },
    Text { text: String, done: bool },
    Thinking { text: String, done: bool },
    Tool(Box<ToolCard>),
    Approval(Box<Approval>),
    System(String),
    Error(String),
}

pub struct Entry {
    pub block: Block,
    /// Thinking and tool details start folded.
    pub open: bool,
    /// Counts changes, so that a finished block is not built again.
    rev: u64,
}

impl Entry {
    pub fn new(block: Block) -> Entry {
        Entry { block, open: false, rev: 0 }
    }
}

pub struct Image {
    pub name: String,
    pub mime: &'static str,
    pub base64: String,
}

/// Recording the user's own steps in the browser.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Recorder {
    #[default]
    Off,
    /// Opening the browser, or fetching the steps.
    Busy,
    On,
}

pub struct Chat {
    pub entries: Vec<Entry>,
    /// Counts conversations, to tell their blocks apart.
    epoch: u64,
    pub composer: TextEdit,
    pub images: Vec<Image>,
    /// Send the open file or selection along.
    pub context_on: bool,
    /// Tools approved for the rest of the conversation.
    pub always: BTreeSet<String>,
    pub busy: bool,
    pub status: String,
    pub queued: usize,
    pub usage: Usage,
    pub cost: f64,
    pub recording: Recorder,
    /// How many recordings have been opened; numbers their tabs.
    pub recordings: usize,
}

impl Default for Chat {
    fn default() -> Self {
        Chat {
            entries: Vec::new(),
            epoch: 0,
            composer: TextEdit::new(""),
            images: Vec::new(),
            context_on: true,
            always: BTreeSet::new(),
            busy: false,
            status: String::new(),
            queued: 0,
            usage: Usage::default(),
            cost: 0.0,
            recording: Recorder::Off,
            recordings: 0,
        }
    }
}

/// Gateway wording varies, but each of these means the key needs replacing, not retrying.
pub fn is_auth_error(message: &str) -> bool {
    let m = message.to_lowercase();
    let invalid = m.find("invalid").map(|i| m[i..].chars().take(40).collect::<String>());
    m.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "401")
        || m.contains("authentication error")
        || m.contains("unauthorized")
        || invalid.is_some_and(|t| t.contains("api key") || t.contains("token"))
}

fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match joined.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &joined[..i]),
        None => joined,
    }
}

/// `text` cut to what a card can usefully show.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n… ({} more bytes)", &text[..i], text.len() - i),
        None => text.to_owned(),
    }
}

/// Every line of `text` after a `-` or `+`.
fn marked(sign: char, text: &str) -> String {
    text.lines().map(|l| format!("{sign} {l}\n")).collect()
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// The arguments of a browser command.
fn browser_args(input: &Value) -> Vec<String> {
    let plain = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    match &input["args"] {
        Value::Null => Vec::new(),
        Value::Array(items) => items.iter().map(plain).collect(),
        v => vec![plain(v)],
    }
}

/// The first lines of a result without Markdown's marks, for a card's one line.
fn preview(text: &str) -> String {
    let lines = text.lines().take(40).filter(|l| !l.starts_with("```") && !l.starts_with("### "));
    let plain = lines.map(|l| l.trim_start().trim_start_matches("- "));
    one_line(&plain.collect::<Vec<_>>().join("\n"), 130)
}

fn summary(root: &Path, name: &str, args: &Value) -> String {
    if name == browser::NAME {
        let command = args["command"].as_str().unwrap_or("").to_owned();
        return one_line(&std::iter::once(command).chain(browser_args(args)).collect::<Vec<_>>().join(" "), 200);
    }
    if let (codemode::NAME, Some(code)) = (name, args["code"].as_str()) {
        return one_line(code, 200);
    }
    if name == "bash" {
        return one_line(args["command"].as_str().unwrap_or(""), 200);
    }
    let Some(path) = args["path"].as_str() else {
        return match args {
            Value::String(s) => one_line(s, 200),
            v => one_line(&v.to_string(), 200),
        };
    };
    let shown = workspace::relative(root, &tools::resolve(root, path));
    match (name, args["offset"].as_u64()) {
        ("read", Some(line)) => format!("{shown}:{line}"),
        ("edit", _) => {
            let n = tools::parse_edits(args).len();
            format!("{shown} · {n} edit{}", if n == 1 { "" } else { "s" })
        }
        _ => shown,
    }
}

impl Chat {
    pub fn reset(&mut self) {
        // The model and what is being typed outlive a conversation.
        let composer = std::mem::take(&mut self.composer);
        *self = Chat { epoch: self.epoch + 1, composer, recordings: self.recordings, ..Default::default() };
    }

    fn push(&mut self, block: Block) {
        self.entries.push(Entry::new(block));
    }

    pub fn notice(&mut self, m: String) {
        self.push(Block::System(m));
    }

    pub fn error(&mut self, m: String) {
        self.push(Block::Error(m));
    }

    /// The last entry that `f` accepts, marked as changed.
    fn change<T>(&mut self, mut f: impl FnMut(&mut Block) -> Option<T>) -> Option<T> {
        self.entries.iter_mut().rev().find_map(|e| {
            let out = f(&mut e.block);
            e.rev += u64::from(out.is_some());
            out
        })
    }

    fn append(&mut self, thinking: bool, delta: &str) {
        let last = self.change(|b| match b {
            Block::Text { text, done: false } if !thinking => {
                text.push_str(delta);
                Some(())
            }
            Block::Thinking { text, done: false } if thinking => {
                text.push_str(delta);
                Some(())
            }
            _ => None,
        });
        if last.is_none() {
            let text = delta.to_owned();
            self.push(if thinking { Block::Thinking { text, done: false } } else { Block::Text { text, done: false } });
        }
    }

    /// Closes the open block. An empty `full` keeps what was streamed.
    fn finish(&mut self, thinking: bool, full: &str) {
        self.change(|b| {
            let (text, done) = match b {
                Block::Text { text, done } if !thinking && !*done => (text, done),
                Block::Thinking { text, done } if thinking && !*done => (text, done),
                _ => return None,
            };
            if !full.is_empty() {
                full.clone_into(text);
            }
            *done = true;
            Some(())
        });
        self.entries.retain(
            |e| !matches!(&e.block, Block::Text { text, done: true } | Block::Thinking { text, done: true } if text.trim().is_empty()),
        );
    }

    pub fn event(&mut self, e: Event) {
        match e {
            Event::TextStart => self.append(false, ""),
            Event::TextDelta(d) => self.append(false, &d),
            Event::TextEnd(t) => self.finish(false, &t),
            Event::ThinkingStart => self.append(true, ""),
            Event::ThinkingDelta(d) => self.append(true, &d),
            Event::ThinkingEnd(t) => self.finish(true, &t),
            Event::Status(s) => self.status = s,
            Event::ToolStart { .. } | Event::McpChanged => {} // the App adds the card: it knows the folder
            Event::ToolUpdate { id, text } => {
                self.change(|b| match b {
                    Block::Tool(c) if c.id == id => {
                        c.output.clone_from(&text);
                        Some(())
                    }
                    _ => None,
                });
            }
            Event::ToolEnd { id, is_error, text, ms, file, .. } => {
                self.status = "Working…".into();
                self.change(|b| match b {
                    // The newest card with the id: gateways may reuse ids between replies.
                    Block::Tool(c) if c.id == id => {
                        c.output.clone_from(&text);
                        c.state = if is_error { ToolState::Failed } else { ToolState::Done };
                        (c.ms, c.file) = (ms, file.clone());
                        Some(())
                    }
                    _ => None,
                });
            }
            Event::Usage { tokens, cost } => {
                self.usage.input += tokens.context() - tokens.output;
                self.usage.output += tokens.output;
                self.cost += cost;
            }
            Event::Notice(m) => self.notice(m),
            Event::Error(m) => self.error(m),
            Event::Queue(n) => self.queued = n,
            Event::Settled { aborted } => {
                self.finish(false, "");
                self.finish(true, "");
                for e in &mut self.entries {
                    if let Block::Approval(a) = &mut e.block
                        && a.reply.take().is_some()
                    {
                        a.outcome = "– Cancelled".into();
                        e.rev += 1;
                    }
                }
                if aborted {
                    self.notice("Interrupted".into());
                }
                (self.busy, self.queued) = (false, 0);
            }
        }
    }

    pub fn tool_started(&mut self, root: &Path, id: String, name: String, args: &Value) {
        let card = ToolCard {
            summary: summary(root, &name, args),
            input: match (name.as_str(), args["code"].as_str(), args.as_str()) {
                (codemode::NAME, Some(code), _) => clip(code, 20_000),
                (_, _, Some(raw)) => clip(raw, 20_000),
                _ => clip(&pretty(args), 20_000),
            },
            id,
            name,
            output: String::new(),
            state: ToolState::Running,
            ms: 0,
            file: None,
        };
        self.push(Block::Tool(Box::new(card)));
    }

    /// Shows an approval card, or answers at once for a tool that is always allowed.
    pub fn ask(&mut self, root: &Path, tool: String, input: Value, reply: Sender<Decision>) {
        if self.always.contains(&tool) {
            let _ = reply.send(Decision::Approve);
            return;
        }
        let path = input["path"].as_str().map(|p| tools::resolve(root, p)).filter(|_| matches!(tool.as_str(), "edit" | "write"));
        let shown = path.as_deref().map(|p| workspace::relative(root, p));
        let (what, body) = match (tool.as_str(), shown) {
            ("write", Some(p)) => (
                format!("write wants to {} {p}", if path.as_ref().is_some_and(|p| p.exists()) { "write" } else { "create" }),
                input["content"].as_str().unwrap_or("").to_owned(),
            ),
            ("edit", Some(p)) => {
                let edits = tools::parse_edits(&input);
                let lines = edits.iter().map(|e| format!("{}{}", marked('-', &e.old), marked('+', &e.new)).trim_end().to_owned());
                (format!("edit wants to change {p}"), lines.collect::<Vec<_>>().join("\n\n"))
            }
            ("read", _) => ("read wants to open a file outside this folder:".into(), input["path"].as_str().unwrap_or("").to_owned()),
            ("bash", _) => ("bash wants to run:".into(), input["command"].as_str().map_or_else(|| pretty(&input), str::to_owned)),
            _ if input["command"].is_string() && tool.starts_with("browser ") => {
                let args = browser_args(&input);
                let what = format!("The browser wants to {}:", input["command"].as_str().unwrap_or(""));
                (what, if args.is_empty() { "(no arguments)".into() } else { args.join("\n") })
            }
            _ => (format!("{tool} wants to run:"), pretty(&input)),
        };
        let body = if body.is_empty() { "(empty)".into() } else { body };
        self.push(Block::Approval(Box::new(Approval { tool, input, path, what, body, reply: Some(reply), outcome: String::new() })));
    }

    fn resolve(&mut self, i: usize, approve: bool, always: bool) {
        let Some(e) = self.entries.get_mut(i) else { return };
        let Block::Approval(a) = &mut e.block else { return };
        let Some(reply) = a.reply.take() else { return };
        let _ = reply.send(if approve { Decision::Approve } else { Decision::Deny("Denied by the user".into()) });
        a.outcome = match (approve, always) {
            (true, true) => format!("✓ Approved {} — always this conversation", a.tool),
            (true, false) => format!("✓ Approved {}", a.tool),
            _ => format!("✗ Denied {}", a.tool),
        };
        e.rev += 1;
        if always {
            self.always.insert(a.tool.clone());
        }
    }
}

// ---------------------------------------------------------------- actions
/// Sends the composer's text. While the agent works it steers, or queues with `follow_up`.
pub fn submit(s: &mut App, follow_up: bool, tx: &mut Tx) {
    let typed = s.chat.composer.text.trim().to_owned();
    if typed.is_empty() && s.chat.images.is_empty() {
        return;
    }
    let context = s.context().filter(|_| s.chat.context_on);
    let Some(session) = s.session() else { return };
    let images = std::mem::take(&mut s.chat.images);
    s.chat.composer = TextEdit::new("");
    s.chat.push(Block::User { text: typed.clone(), images: images.len(), context: context.as_ref().map(|c| c.label()) });
    let prompt = typed + &context.map(|c| c.block()).unwrap_or_default();
    let images = images.into_iter().map(|i| (i.mime.to_owned(), i.base64)).collect();
    if session.send(prompt, images, if follow_up { WhileBusy::FollowUp } else { WhileBusy::Steer }) {
        let how = if follow_up { "Queued as a follow-up" } else { "Sent as steering — CodePal reads it after the current step" };
        s.chat.notice(how.into());
    } else {
        s.chat.status = "Working…".into();
    }
    s.chat.busy = true;
    tx.focus("composer", false);
    tx.scroll_to_bottom("chat");
}

fn attach(s: &mut App, name: String, bytes: &[u8]) {
    match tools::image_mime(bytes) {
        None => s.chat.error(format!("{name} is not a PNG, JPEG, GIF or WebP image")),
        Some(_) if bytes.len() > tools::MAX_IMAGE_BYTES => {
            s.chat.error(format!("{name} is larger than 4.5 MB, which the model does not accept"))
        }
        Some(mime) => s.chat.images.push(Image { name, mime, base64: STANDARD.encode(bytes) }),
    }
}

fn attach_files(s: &mut App, paths: &[PathBuf]) {
    for p in paths {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match std::fs::metadata(p)
            .and_then(|m| if m.len() > 50_000_000 { Ok(vec![0; tools::MAX_IMAGE_BYTES + 1]) } else { std::fs::read(p) })
        {
            Ok(bytes) => attach(s, name, &bytes),
            Err(e) => s.chat.error(format!("{name}: {e}")),
        }
    }
}

/// Pasted pictures and image files become attachments; other pastes stay text.
fn paste(s: &mut App, c: &ClipboardContent, _: &mut Tx) -> bool {
    if let Some(i) = c.image() {
        attach(s, "pasted image".into(), i.png());
        return true;
    }
    let images =
        |p: &&PathBuf| p.extension().is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    let files: Vec<PathBuf> = c.files().iter().filter(images).cloned().collect();
    attach_files(s, &files);
    !files.is_empty()
}

fn review(s: &mut App, i: usize) {
    let Some(Entry { block: Block::Approval(a), .. }) = s.chat.entries.get(i) else { return };
    let Some(path) = a.path.clone() else { return };
    let current = match std::fs::metadata(&path) {
        Err(_) => String::new(), // a new file
        Ok(_) => match workspace::load(&path) {
            Ok(l) => l.content,
            Err(e) => return s.chat.error(e),
        },
    };
    let after = if a.tool == "write" {
        a.input["content"].as_str().unwrap_or("").to_owned()
    } else {
        // The edit tool's own engine, so the diff is what would be written.
        match edit::apply(&current, &tools::parse_edits(&a.input), &path.to_string_lossy()) {
            Ok(applied) => applied.content,
            Err(e) => return s.chat.error(format!("This edit would fail: {e}")),
        }
    };
    s.editor.open_diff(&s.root, &path, &current, &after, "proposed");
}

// ---------------------------------------------------------------- blocks
fn small(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).lh((size * 1.45).round())
}

/// Preformatted text in a box that scrolls when it is long.
fn output(k: &Kit, key: &str, body: &str, max_h: f32) -> El {
    let body = text(clip(body, 60_000)).font(mono(12.0)).color(k.c.text_base).wrap_anywhere().selectable(true).w_full();
    col()
        .key(key.to_owned())
        .w_full()
        .max_h(max_h)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .scroll(ScrollSpec::default())
        .child(body)
}

fn tool_card(k: &Kit, i: usize, c: &ToolCard, open: bool) -> El {
    let dot = match c.state {
        ToolState::Running => Spinner::new().size(10.0).color(theme::brand(k)).build(k),
        ToolState::Done => el().size(8.0, 8.0).radius(4.0).fill(k.c.success.icon),
        ToolState::Failed => el().size(8.0, 8.0).radius(4.0).fill(k.c.danger.icon),
    };
    let head = row()
        .key("head")
        .role("button")
        .label(format!("{} {}", c.name, c.summary))
        .w_full()
        .gap(7.0)
        .items_center()
        .focusable(true)
        .child(row().w(10.0).center().child(dot))
        .child(text(c.name.clone()).font(TextStyle::new(12.0, 600.0).mono()).color(k.c.text_base))
        .child(text(c.summary.clone()).font(mono(12.0)).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0))
        .on_press(move |s: &mut App| {
            if let Some(e) = s.chat.entries.get_mut(i) {
                e.open = !e.open;
            }
        });
    let mut card = col().w_full().gap(3.0).child(head);
    if c.state != ToolState::Running || !c.output.is_empty() {
        let last = c.output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
        let shown = match c.state {
            ToolState::Running => one_line(last, 140),
            ToolState::Failed if c.name == browser::NAME => format!("Error: {}", preview(&c.output)),
            ToolState::Failed => format!("Error: {}", one_line(&c.output, 130)),
            ToolState::Done if c.output.trim().is_empty() => "done".into(),
            ToolState::Done if c.name == browser::NAME => preview(&c.output),
            ToolState::Done => one_line(&c.output, 130),
        };
        let mono = |t: String| text(t).font(mono(12.0)).color(k.c.text_muted);
        let mut line = row().w_full().pl(17.0).gap(8.0).child(mono(format!("⎿ {shown}")).truncate().shrink().min_w(0.0));
        if c.ms >= 50 {
            line = line.child(mono(format!("({:.1}s)", c.ms as f64 / 1000.0)));
        }
        card = card.child(line);
    }
    if let Some(f) = &c.file {
        let (path, line) = (f.path.clone(), f.line);
        let mut actions = row().pl(17.0).pt(3.0).gap(6.0).child(chip(k, "Open", k.c.text_muted, move |s, tx| s.open_file(&path, line, tx)));
        if let (Some(before), Some(after)) = (f.before.clone(), f.after.clone()) {
            let path = f.path.clone();
            actions = actions.child(chip(k, "Diff", k.c.text_muted, move |s, _| {
                s.editor.open_diff(&s.root.clone(), &path, &before, &after, "changes");
            }));
        }
        card = card.child(actions);
    }
    if open {
        let label = |t: &'static str| text(t).font(small(10.5)).color(k.c.text_muted);
        let detail = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(4.0)
            .child(label("INPUT"))
            .child(output(k, "input", &c.input, 240.0))
            .child(label("OUTPUT"))
            .child(output(k, "output", if c.output.is_empty() { "(none)" } else { &c.output }, 240.0));
        card = card.child(row().w_full().pl(17.0).pt(4.0).gap(10.0).child(el().w(2.0).fill(k.c.border_base)).child(detail));
    }
    card
}

fn approval(k: &Kit, i: usize, a: &Approval) -> El {
    if a.reply.is_none() {
        return text(a.outcome.clone()).font(mono(12.0)).color(k.c.text_muted).wrap();
    }
    let button = |label: String, variant| Button::new(label).variant(variant).control_size(ControlSize::Large);
    let mut buttons = row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .child(
            button("Yes".into(), ButtonVariant::Contrast).on_press(move |s: &mut App| s.chat.resolve(i, true, false)).build(k).key("yes"),
        )
        .child(
            button(format!("Yes, don’t ask again for {}", a.tool), ButtonVariant::Outline)
                .on_press(move |s: &mut App| s.chat.resolve(i, true, true))
                .build(k)
                .key("always"),
        )
        .child(button("No".into(), ButtonVariant::Outline).on_press(move |s: &mut App| s.chat.resolve(i, false, false)).build(k).key("no"));
    if a.path.is_some() {
        buttons = buttons
            .child(button("Review diff".into(), ButtonVariant::Outline).on_press(move |s: &mut App| review(s, i)).build(k).key("review"));
    }
    let title = row()
        .gap(7.0)
        .items_center()
        .child(icon(&theme::WARNING, 14.0).color(k.c.warning.icon))
        .child(text("Permission required").font(TextStyle::new(13.5, 600.0)).color(k.c.text_base));
    col()
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.warning.icon.alpha(0.5))
        .shadow(4.0, 12.0, rune::Color::BLACK.alpha(0.12))
        .child(title)
        .child(text(a.what.clone()).font(mono(12.0)).color(k.c.text_muted).wrap_anywhere())
        .child(output(k, "body", &a.body, 180.0))
        .child(buttons)
}

fn block(k: &Kit, i: usize, e: &Entry) -> El {
    match &e.block {
        Block::User { text: t, images, context } => {
            let mut bubble = col().w_full().px(12.0).py(7.0).gap(6.0).radius(10.0).fill(k.c.layer_01).border(1.0, k.c.border_base);
            if !t.is_empty() {
                bubble = bubble.child(text(t.clone()).font(small(13.5)).color(k.c.text_base).wrap_anywhere().selectable(true));
            }
            let mut tags = row().w_full().flex_wrap().gap(6.0);
            let tag = |i, t: String| {
                row()
                    .max_w_full()
                    .gap(5.0)
                    .px(6.0)
                    .py(1.0)
                    .radius(6.0)
                    .items_center()
                    .fill(k.c.bg_base)
                    .border(1.0, k.c.border_base)
                    .child(icon(i, 11.0).color(theme::brand(k)))
                    .child(text(t).font(mono(11.0)).color(k.c.text_muted).truncate())
            };
            if *images > 0 {
                tags = tags.child(tag(&theme::IMAGE, format!("{images} image{}", if *images == 1 { "" } else { "s" })));
            }
            if let Some(c) = context {
                tags = tags.child(tag(&theme::CODE, c.clone()));
            }
            if *images > 0 || context.is_some() { bubble.child(tags) } else { bubble }
        }
        // Web links open in the browser; a reply can't make the app open anything else.
        Block::Text { text: t, .. } => Markdown::new(t.clone())
            .on_link_tx(|_: &mut App, url, tx| {
                if url.starts_with("https://") || url.starts_with("http://") {
                    let _ = tx.open_url(url);
                }
            })
            .build(k)
            .w_full(),
        Block::Thinking { text: t, done } => {
            let head = row()
                .key("head")
                .role("button")
                .gap(7.0)
                .items_center()
                .focusable(true)
                .child(el().size(6.0, 6.0).radius(3.0).fill(theme::brand(k)))
                .child(text(if *done { "Thought for a moment" } else { "Thinking…" }).font(small(12.5).italic()).color(k.c.text_muted))
                .on_press(move |s: &mut App| {
                    if let Some(e) = s.chat.entries.get_mut(i) {
                        e.open = !e.open;
                    }
                });
            let block = col().w_full().gap(4.0).child(head);
            if !e.open {
                return block;
            }
            let body =
                text(t.clone()).font(small(12.5).italic()).color(k.c.text_muted).wrap_anywhere().selectable(true).grow(1.0).min_w(0.0);
            block.child(row().w_full().pl(2.0).gap(12.0).child(el().w(2.0).fill(k.c.border_base)).child(body))
        }
        Block::Tool(c) => tool_card(k, i, c, e.open),
        Block::Approval(a) => approval(k, i, a),
        Block::System(m) => text(m.clone()).font(small(12.0).italic()).color(k.c.text_muted).wrap_anywhere().selectable(true).w_full(),
        Block::Error(m) => text(m.clone()).font(mono(12.0)).color(k.c.danger.fg).wrap_anywhere().selectable(true).w_full(),
    }
}

// ---------------------------------------------------------------- panel
fn composer(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.chat;
    let mut boxed = col()
        .key("composer-box")
        .w_full()
        .px(9.0)
        .pt(7.0)
        .pb(5.0)
        .gap(4.0)
        .radius(10.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_strong.alpha(0.5));
    if !c.images.is_empty() {
        let mut strip = row().w_full().flex_wrap().gap(6.0);
        for (i, image) in c.images.iter().enumerate() {
            let label = format!("{} × ", image.name);
            strip = strip.child(
                chip(k, label, k.c.text_muted, move |s, _| {
                    s.chat.images.remove(i);
                })
                .key(format!("image-{i}"))
                .help("Remove this image"),
            );
        }
        boxed = boxed.child(strip);
    }
    if let Some(context) = s.context() {
        let on = c.context_on;
        let help = if on {
            "Sent with your message — click to leave it out"
        } else {
            "Not sent — click to include the open file or selection"
        };
        let label = context.label();
        let mut name = text(label.clone()).font(mono(11.0)).color(k.c.text_base).truncate();
        if !on {
            name = name.strike(0, label.len(), None);
        }
        let chip = row()
            .key("context")
            .role("button")
            .label(help)
            .help(help)
            .max_w_full()
            .h(22.0)
            .px(8.0)
            .gap(5.0)
            .radius(6.0)
            .items_center()
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_base)
            .opacity(if on { 1.0 } else { 0.5 })
            .child(icon(&theme::CODE, 11.0).color(theme::brand(k)))
            .child(name)
            .on_press(|s: &mut App| s.chat.context_on = !s.chat.context_on);
        boxed = boxed.child(row().w_full().child(chip));
    }
    let input = TextArea::new(&c.composer)
        .label("Message")
        .placeholder(if c.busy { "Steer CodePal while it works…" } else { "Ask CodePal to do something…" })
        .plain()
        .auto_grow(1, 9)
        .width(None)
        .on_edit(|s: &mut App| &mut s.chat.composer)
        .on_submit(|s: &mut App, tx| submit(s, false, tx))
        .on_key_preview(|s: &mut App, ev, tx| {
            let follow_up = ev.key == rune::Key::Enter && ev.mods.alt && s.chat.busy;
            if follow_up {
                submit(s, true, tx);
            }
            follow_up
        })
        .on_input_paste(paste)
        .build(k)
        .key("composer");
    let options: Vec<SelectOption> = s
        .models
        .iter()
        .map(|m| {
            let label = if m.free { format!("{} · free", m.id) } else { m.id.clone() };
            SelectOption::new(m.id.clone(), label)
        })
        .collect();
    let current = s.models.iter().find(|m| m.id == s.model());
    let price = current.map(|m| [m.blurb.clone().unwrap_or_default(), m.price()].join("\n")).unwrap_or_default();
    let model = Select::options("model", &options)
        .label("Model")
        .current(Some(s.model()))
        .appearance(SelectAppearance::Inline)
        .open_state(&s.model_menu, |s: &mut App| &mut s.model_menu)
        .on_choose(|s: &mut App, id, _| s.set_model(id))
        .build(k, layer)
        .help(price);
    let send = theme::gradient(row().key("send").role("button").label("Send").size(26.0, 26.0).radius(8.0).center())
        .hover_brightness(1.2)
        .child(icon(&theme::SEND, 15.0).color(rune::Color::WHITE))
        .on_press(|s: &mut App, tx: &mut Tx| submit(s, false, tx));
    let hint = if c.busy { "⏎ steer · alt+⏎ follow-up" } else { "⏎ send · shift+⏎ newline" };
    let bottom = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(icon_button(k, &theme::IMAGE, "Attach images", |_, tx| {
            let filters = vec![("Images".to_owned(), ["png", "jpg", "jpeg", "gif", "webp"].map(String::from).to_vec())];
            tx.open_files(FileDialogOptions { title: "Attach images".into(), filters, ..Default::default() }, |s: &mut App, answer, _| {
                match answer {
                    Ok(paths) => attach_files(s, &paths.unwrap_or_default()),
                    Err(e) => s.chat.error(format!("The file dialog did not open: {e}")),
                }
            });
        }))
        .child(model)
        .child(row().grow(1.0).min_w(0.0).justify_end().child(text(hint).font(small(10.5)).color(k.c.text_muted).truncate()))
        .child(send);
    boxed.child(input).child(bottom)
}

pub fn view(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.chat;
    let record = match c.recording {
        Recorder::Busy => row().size(24.0, 24.0).center().child(Spinner::new().size(12.0).color(theme::brand(k)).build(k)),
        Recorder::On => row()
            .key("record")
            .role("button")
            .label("Stop recording")
            .help("Stop recording")
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .focusable(true)
            .hover_fill(k.c.layer_02)
            .child(icon(&theme::STOP, 15.0).color(k.c.danger.icon))
            .on_press(|s: &mut App| s.toggle_recording()),
        Recorder::Off => {
            icon_button(k, &theme::RECORD, "Record your clicks in the browser as Playwright code", |s, _| s.toggle_recording())
        }
    };
    let head =
        theme::pane_header(k, "CHAT", Some("agent"))
            .child(record)
            .child(icon_button(k, &theme::PLUS, "New conversation", |s, tx| s.new_conversation(tx)));
    let list = if c.entries.is_empty() {
        let hint = |t: String, f| text(t).font(f).color(k.c.text_muted).wrap_anywhere();
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(10.0)
            .px(16.0)
            .child(hint("Agent sessions via cloudcode.one".into(), small(12.5)))
            .child(hint(workspace::tildify(&s.root), mono(11.0)))
    } else {
        let mut blocks = col().w_full().px(14.0).py(8.0).gap(12.0);
        for (i, e) in c.entries.iter().enumerate() {
            let id = format!("block-{}-{i}", c.epoch);
            blocks = blocks.child(memo(id, (k.dark, e.rev, e.open), || block(k, i, e)));
        }
        col().key("chat").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::stick_bottom()).child(blocks)
    };
    let mut foot = col().w_full().px(12.0).pt(4.0).pb(12.0).gap(6.0);
    if c.busy {
        let mut status = row()
            .key("status")
            .w_full()
            .px(4.0)
            .gap(8.0)
            .items_center()
            .child(Spinner::new().size(12.0).color(theme::brand(k)).build(k))
            .child(text(c.status.clone()).font(small(12.0)).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0));
        if c.queued > 0 {
            status = status.child(text(format!("{} queued", c.queued)).font(small(11.0)).color(k.c.text_muted));
        }
        foot = foot.child(status.child(chip(k, "Stop", k.c.danger.fg, |s, _| s.stop())));
    }
    col().key("chat-pane").w_full().h_full().min_h(0.0).fill(k.c.bg_base).child(head).child(list).child(foot.child(composer(s, k, layer)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auth_errors() {
        for m in ["401 nope", "Authentication Error, x", "Invalid proxy server token passed", "invalid x-api key"] {
            assert!(is_auth_error(m), "{m}");
        }
        for m in ["500 oops", "invalid request: too many messages in the conversation, max token count is 5", "14012 bytes"] {
            assert!(!is_auth_error(m), "{m}");
        }
    }

    #[test]
    fn a_broken_stream_keeps_its_text_and_the_retry_starts_a_new_block() {
        let mut c = Chat::default();
        for e in [
            Event::TextStart,
            Event::TextDelta("half".into()),
            Event::TextEnd(String::new()),
            Event::TextStart,
            Event::TextEnd("whole".into()),
            Event::ThinkingStart,
            Event::ThinkingEnd(String::new()),
        ] {
            c.event(e);
        }
        let texts: Vec<_> = c
            .entries
            .iter()
            .map(|e| match &e.block {
                Block::Text { text, done } => (text.as_str(), *done),
                _ => panic!(),
            })
            .collect();
        assert_eq!(texts, [("half", true), ("whole", true)]);
    }

    #[test]
    fn an_edit_card_shows_every_change() {
        let mut c = Chat::default();
        let (old, new) = (format!("{}a", "x".repeat(200)), format!("{}b\n    y", "x".repeat(200)));
        c.ask(
            Path::new("/w"),
            "edit".into(),
            json!({"path": "f", "edits": [{"oldText": old, "newText": new}]}),
            std::sync::mpsc::channel().0,
        );
        let Block::Approval(a) = &c.entries[0].block else { panic!() };
        assert_eq!(a.body, format!("- {old}\n+ {}b\n+     y", "x".repeat(200)));
    }

    #[test]
    fn approvals_answer_once() {
        let mut c = Chat::default();
        let root = Path::new("/w");
        let ask = |c: &mut Chat| {
            let (tx, rx) = std::sync::mpsc::channel();
            c.ask(root, "bash".into(), json!({"command": "ls"}), tx);
            rx
        };
        let rx = ask(&mut c);
        c.resolve(0, false, false);
        c.resolve(0, true, true);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Decision::Deny("Denied by the user".into())]);
        assert!(c.always.is_empty());
        let rx = ask(&mut c);
        c.event(Event::Settled { aborted: true });
        assert!(rx.recv().is_err(), "a cancelled question is dropped");
        let rx = ask(&mut c);
        c.resolve(3, true, true);
        assert_eq!(rx.recv(), Ok(Decision::Approve));
        assert_eq!(ask(&mut c).recv(), Ok(Decision::Approve), "the next one needs no card");
        c.reset();
        assert!(c.always.is_empty());
    }
}
