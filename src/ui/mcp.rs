//! The MCP servers dialog: each server's state, and a form for what mcp.json most often holds.

use std::collections::BTreeSet;
use std::path::Path;

use rune::{El, TextEdit, TextStyle, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Kit, RadioGroup, RadioItem, TextArea, TextInput};

use super::theme::{self, chip, mono};
use super::{App, Confirm};
use crate::mcp::config::{self, Config, Form, Live, Row, State};
use crate::{store, workspace};

/// The form's fields, by index.
const NAME: usize = 0;
const COMMAND: usize = 1;
const ARGS: usize = 2;
const ENV: usize = 3;
const URL: usize = 4;
const HEADERS: usize = 5;

pub struct Editing {
    /// The server being changed; `None` adds one.
    previous: Option<String>,
    online: bool,
    fields: [TextEdit; 6],
    error: Option<String>,
}

impl Editing {
    pub fn new(form: Form, previous: Option<String>) -> Editing {
        let fields = [form.name, form.command, form.args, form.env, form.url, form.headers].map(TextEdit::new);
        Editing { previous, online: form.online, fields, error: None }
    }

    fn form(&self) -> Form {
        let [name, command, args, env, url, headers] = [NAME, COMMAND, ARGS, ENV, URL, HEADERS].map(|i| self.fields[i].text.clone());
        Form { name, online: self.online, command, args, env, url, headers }
    }
}

#[derive(Default)]
pub struct Panel {
    pub open: bool,
    pub config: Config,
    /// What the running conversation's servers do, and its config problems.
    pub live: Option<(Vec<Live>, Vec<String>)>,
    /// The config changed after the conversation began.
    pub changed: bool,
    pub error: Option<String>,
    pub editing: Option<Editing>,
    /// Servers whose tools are listed.
    pub unfolded: BTreeSet<String>,
}

impl Panel {
    pub fn reload(&mut self, file: &Path) {
        self.config = config::read(file);
    }
}

fn submit(s: &mut App) {
    let file = s.mcp_file();
    let Some(e) = &mut s.mcp.editing else { return };
    match config::save_server(&file, &e.form(), e.previous.as_deref()) {
        Ok(_) => {
            s.mcp.editing = None;
            s.mcp_edit(|_| Ok(()));
        }
        Err(m) => e.error = Some(m),
    }
}

fn close(s: &mut App) {
    // The first Escape leaves the form.
    if s.mcp.editing.take().is_none() {
        s.mcp.open = false;
    }
}

fn edit_json(s: &mut App, tx: &mut rune::Tx) {
    let file = s.mcp_file();
    if !file.exists()
        && let Err(e) = store::write_atomic(&file, config::EMPTY)
    {
        s.mcp.error = Some(format!("{}: {e}", file.display()));
        return;
    }
    s.mcp.open = false;
    s.mcp.editing = None;
    s.open_file(&file, None, tx);
}

fn small(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).lh((size * 1.45).round())
}

fn server(s: &App, k: &Kit, r: &Row) -> El {
    let (label, color) = match &r.state {
        State::Connected => (format!("Connected · {} tool{}", r.tools.len(), if r.tools.len() == 1 { "" } else { "s" }), k.c.success.icon),
        State::Failed(_) => ("Failed".into(), k.c.danger.icon),
        State::NeedsAuth => ("Needs sign-in — not supported yet".into(), k.c.warning.icon),
        State::Disabled => ("Disabled".into(), k.c.text_faint),
        State::Connecting => ("Connecting…".into(), theme::brand(k)),
        State::NotStarted if s.has_session() => ("Starts with the next conversation".into(), k.c.text_faint),
        State::NotStarted => ("Starts with your next message".into(), k.c.text_faint),
    };
    let tag = |t: &'static str| {
        let label = text(t).font(small(10.5)).color(k.c.text_muted);
        row().px(5.0).radius(4.0).border(1.0, k.c.border_base).child(label)
    };
    let mut head = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(el().size(8.0, 8.0).radius(4.0).fill(color))
        .child(text(r.name.clone()).font(TextStyle::new(13.0, 600.0)).color(k.c.text_base))
        .child(text(label).font(small(12.0)).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0));
    if r.project {
        head = head.child(tag("from this project"));
    } else {
        let (a, b, c, enabled) = (r.name.clone(), r.name.clone(), r.name.clone(), r.enabled);
        head = head
            .child(chip(k, if enabled { "Disable" } else { "Enable" }, k.c.text_muted, move |s, _| {
                s.mcp_edit(|f| config::set_enabled(f, &a, !enabled));
            }))
            .child(chip(k, "Edit", k.c.text_muted, move |s, _| {
                if let Some(entry) = s.mcp.config.servers.get(&b) {
                    s.mcp.editing = Some(Editing::new(config::to_form(&b, entry), Some(b.clone())));
                }
            }))
            .child(chip(k, "Remove", k.c.danger.fg, move |s, _| s.confirm = Some(Confirm::RemoveServer(c.clone()))));
    }
    let mut card =
        col().key(format!("server-{}", r.name)).w_full().padding(10.0).gap(5.0).radius(8.0).border(1.0, k.c.border_base).child(head);
    if !r.summary.is_empty() {
        card = card.child(text(r.summary.clone()).font(mono(11.0)).color(k.c.text_muted).wrap_anywhere().w_full());
    }
    if let State::Failed(m) = &r.state {
        card = card.child(text(m.clone()).font(small(12.0)).color(k.c.danger.fg).wrap_anywhere().selectable(true).w_full());
    }
    if !r.tools.is_empty() {
        let open = s.mcp.unfolded.contains(&r.name);
        let name = r.name.clone();
        card = card.child(row().child(chip(k, if open { "Hide tools" } else { "Show tools" }, k.c.text_muted, move |s, _| {
            if !s.mcp.unfolded.remove(&name) {
                s.mcp.unfolded.insert(name.clone());
            }
        })));
        for t in r.tools.iter().filter(|_| open) {
            let mut line = row().w_full().gap(6.0).items_center().child(text(t.name.clone()).font(mono(11.5)).color(k.c.text_base));
            if t.read_only {
                line = line.child(tag("read-only"));
            }
            card =
                card.child(line.child(text(t.description.clone()).font(small(11.5)).color(k.c.text_muted).truncate().grow(1.0).min_w(0.0)));
        }
    }
    card
}

fn field(k: &Kit, e: &Editing, i: usize, label: &str, hint: &str, placeholder: &str, rows: usize) -> El {
    let edit = &e.fields[i];
    // Naming the bound here makes the closure generic over the borrow.
    fn lens(i: usize) -> impl for<'a> Fn(&'a mut App) -> Option<&'a mut TextEdit> {
        move |s| s.mcp.editing.as_mut().map(|e| &mut e.fields[i])
    }
    let input = if rows > 1 {
        TextArea::new(edit)
            .label(label)
            .placeholder(placeholder)
            .rows(rows)
            .return_inserts_newline(true)
            .spellcheck(false)
            .width(None)
            .on_edit_opt(lens(i))
            .build(k)
    } else {
        TextInput::new(edit)
            .label(label)
            .placeholder(placeholder)
            .spellcheck(false)
            .width(None)
            .on_edit_opt(lens(i))
            .on_submit(|s: &mut App, _| submit(s))
            .build(k)
    };
    let mut out = col()
        .key(format!("field-{i}"))
        .w_full()
        .gap(3.0)
        .child(text(label.to_owned()).font(TextStyle::new(12.0, 500.0)).color(k.c.text_base))
        .child(input);
    if !hint.is_empty() {
        out = out.child(text(hint.to_owned()).font(small(11.0)).color(k.c.text_muted));
    }
    out
}

fn form(s: &App, k: &Kit, e: &Editing) -> El {
    let mut out = col().key("mcp-form").w_full().px(16.0).pt(2.0).pb(16.0).gap(10.0);
    if e.previous.is_none() {
        let mut presets =
            row().w_full().flex_wrap().gap(6.0).items_center().child(text("Start from:").font(small(12.0)).color(k.c.text_muted));
        for p in config::presets(&s.root) {
            let form = p.form.clone();
            presets = presets.child(
                chip(k, p.label, k.c.text_muted, move |s, _| s.mcp.editing = Some(Editing::new(form.clone(), None))).help(p.description),
            );
        }
        out = out.child(presets);
    }
    let kind = |online| {
        move |s: &mut App| {
            if let Some(e) = &mut s.mcp.editing {
                e.online = online;
            }
        }
    };
    let kinds = RadioGroup::new()
        .label("How CodePal reaches the server")
        .hide_label()
        .horizontal()
        .gap(16.0)
        .item(RadioItem::new("Runs on this computer", !e.online).on_select(kind(false)))
        .item(RadioItem::new("Online (URL)", e.online).on_select(kind(true)));
    out = out.child(field(k, e, NAME, "Name", "", "for example filesystem", 1)).child(kinds.build(k));
    out = if e.online {
        out.child(field(k, e, URL, "URL", "", "https://example.com/mcp", 1)).child(field(
            k,
            e,
            HEADERS,
            "Headers",
            "Name: value, one per line (optional)",
            "Authorization: Bearer …",
            2,
        ))
    } else {
        out.child(field(k, e, COMMAND, "Command", "", "npx", 1))
            .child(field(k, e, ARGS, "Arguments", "One per line", "-y", 3))
            .child(field(k, e, ENV, "Environment", "NAME=value, one per line (optional)", "", 2))
    };
    let note = "Values here are saved as plain text in CodePal's mcp.json. To keep a key out of the file, write ${NAME} and set the environment variable NAME instead. Servers that need a sign-in in the browser are not supported yet.";
    out = out.child(text(note).font(small(11.5)).color(k.c.text_muted).wrap().w_full());
    if let Some(m) = &e.error {
        out = out.child(text(m.clone()).font(small(12.5)).color(k.c.danger.fg).wrap().w_full());
    }
    out
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let p = &s.mcp;
    let button = |label: &str, variant| Button::new(label).variant(variant).control_size(ControlSize::Large);
    let title;
    let (body, footer) = if let Some(e) = &p.editing {
        title = e.previous.as_ref().map_or_else(|| "Add server".to_owned(), |n| format!("Edit {n}"));
        let actions = row()
            .gap(8.0)
            .child(button("Save", ButtonVariant::Contrast).on_press(submit).build(k).key("save"))
            .child(button("Cancel", ButtonVariant::Ghost).on_press(|s: &mut App| s.mcp.editing = None).build(k).key("cancel"));
        (form(s, k, e), actions)
    } else {
        title = "MCP servers".to_owned();
        let intro = "MCP servers give the agent extra tools. They start with a conversation; changes apply to the next one. Tool calls ask for your approval, except read-only tools of servers you added here.";
        let mut body = col()
            .key("mcp-list")
            .w_full()
            .px(16.0)
            .pt(2.0)
            .pb(16.0)
            .gap(10.0)
            .child(text(intro).font(small(12.5)).color(k.c.text_muted).wrap().w_full());
        let mut notes: Vec<String> = p.error.iter().cloned().collect();
        notes.extend(p.config.error.iter().map(|e| format!("mcp.json can't be read: {e}. Fix it with \"Edit mcp.json\".")));
        notes.extend(p.live.iter().flat_map(|l| &l.1).map(|e| format!("Config: {e}")));
        if p.changed && s.has_session() {
            notes.push("Changes apply to the next conversation (+ in the chat starts one).".into());
        }
        if !notes.is_empty() {
            let warn = k.c.warning.fg;
            let note = text(notes.join("\n")).font(small(12.5)).color(warn).wrap_anywhere().w_full();
            body = body.child(col().w_full().px(10.0).py(7.0).radius(8.0).fill(warn.alpha(0.12)).child(note));
        }
        let rows = config::rows(&p.config, s.mcp_live());
        if rows.is_empty() {
            body = body.child(text("No MCP servers yet. Add one, or start from a preset.").font(small(12.5)).color(k.c.text_muted));
        }
        for r in &rows {
            body = body.child(server(s, k, r));
        }
        body = body.child(text(workspace::tildify(&s.mcp_file())).font(mono(10.5)).color(k.c.text_muted).wrap_anywhere());
        let mut actions = row().gap(8.0).child(
            button("Add server", ButtonVariant::Contrast)
                .on_press(|s: &mut App| s.mcp.editing = Some(Editing::new(Form::default(), None)))
                .build(k)
                .key("add"),
        );
        if !s.has_session() && p.live.is_none() && rows.iter().any(|r| r.enabled) {
            let connect = |s: &mut App| {
                s.session();
            };
            actions = actions.child(button("Connect now", ButtonVariant::Outline).on_press(connect).build(k).key("connect"));
        }
        (body, actions.child(button("Edit mcp.json", ButtonVariant::Outline).on_press(edit_json).build(k).key("json")))
    };
    Dialog::new("mcp-dialog", title)
        .open(p.open)
        .width(620.0)
        .height(560.0)
        .body_scrollable(true)
        .on_close(close)
        .child(body)
        .footer(footer)
        .build(k, layer);
}
