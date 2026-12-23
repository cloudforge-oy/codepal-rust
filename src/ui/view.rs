//! The window: top bar, three panes, status bar, and the dialogs over them.

use rune::{Cx, El, TextStyle, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Kit, SplitPane, root};

use super::theme::{self, chip, icon_button};
use super::{App, Confirm, chat, connect, editor, explorer, mcp};
use crate::workspace::tildify;

const MIN_EXPLORER: f32 = 160.0;
const MIN_EDITOR: f32 = 280.0;
const MIN_CHAT: f32 = 320.0;

fn top_bar(s: &App, k: &Kit, dark: bool) -> El {
    let toggle = |shown: bool, e: El| if shown { e } else { e.opacity(0.45) };
    let left = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(10.0)
        .items_center()
        .child(theme::logo(26.0))
        .child(theme::wordmark(k, 12.5))
        .child(chip(k, tildify(&s.root), k.c.text_muted, |s, tx| s.pick_folder(tx)).key("folder").help("Open folder… (Ctrl+O)"));
    row()
        .key("top-bar")
        .w_full()
        .h(40.0)
        .px(10.0)
        .gap(4.0)
        .items_center()
        .child(left)
        .child(toggle(
            s.saved.show_explorer,
            icon_button(k, &theme::PANEL_LEFT, "Toggle explorer", |s, _| s.saved.show_explorer = !s.saved.show_explorer),
        ))
        .child(toggle(s.saved.show_chat, icon_button(k, &theme::PANEL_RIGHT, "Toggle chat", |s, _| s.saved.show_chat = !s.saved.show_chat)))
        .child(icon_button(k, &theme::PLUG, "MCP servers", |s, _| s.open_mcp()))
        .child(icon_button(k, &theme::KEY, "API key / connection", |s, _| s.connect.open = true))
        .child(icon_button(k, if dark { &theme::MOON } else { &theme::SUN }, "Toggle light/dark theme", move |s, _| {
            s.saved.dark = Some(!dark)
        }))
}

fn status_bar(s: &App, k: &Kit) -> El {
    let item = |t: String| text(t).font(TextStyle::new(11.0, 400.0)).color(k.c.text_muted);
    let mut usage = Vec::new();
    let (u, count) = (&s.chat.usage, |n: u64| if n >= 10_000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() });
    if u.input + u.output > 0 {
        usage.push(format!("↑{} ↓{}", count(u.input), count(u.output)));
        if s.chat.cost > 0.0 {
            usage.push(format!("${:.4}", s.chat.cost));
        }
    }
    usage.extend(s.balance.map(|b| format!("${b:.2} balance")));
    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(22.0)
        .px(10.0)
        .gap(14.0)
        .items_center()
        .fill(theme::sidebar(k))
        .child(item(tildify(&s.root)).truncate().grow(1.0).min_w(0.0))
        .child(item(usage.join(" · ")));
    if let Some((cursor, language)) = s.editor.status() {
        bar = bar.child(item(cursor)).child(item(language.to_owned()));
    }
    bar
}

fn workbench(s: &App, k: &Kit, width: f32, layer: &mut Vec<El>) -> El {
    let (explorer_on, chat_on) = (s.saved.show_explorer, s.saved.show_chat);
    let left = if explorer_on { s.saved.explorer_width.clamp(MIN_EXPLORER, (width * 0.4).max(MIN_EXPLORER)) } else { 0.0 };
    let rest = (width - left).max(1.0);
    let mut main = editor::view(s, k);
    if chat_on {
        let chat_w = s.saved.chat_width.clamp(MIN_CHAT, (rest - MIN_EDITOR).max(MIN_CHAT));
        main = SplitPane::horizontal(1.0 - chat_w / rest, main, chat::view(s, k, layer))
            .key("split-chat")
            .label("Chat width")
            .min_sizes(MIN_EDITOR, MIN_CHAT)
            .divider_color(k.c.border_base)
            .on_change(move |s: &mut App, r| s.saved.chat_width = (1.0 - r) * rest)
            .build(k);
    }
    if explorer_on {
        main = SplitPane::horizontal(left / width.max(1.0), explorer::view(s, k), main)
            .key("split-explorer")
            .label("Explorer width")
            .min_sizes(MIN_EXPLORER, MIN_EDITOR)
            .divider_color(k.c.border_base)
            .on_change(move |s: &mut App, r| s.saved.explorer_width = r * width)
            .build(k);
    }
    row().key("workbench").w_full().grow(1.0).min_h(0.0).child(main.grow(1.0).min_w(0.0))
}

fn question(k: &Kit, layer: &mut Vec<El>, key: &str, title: &str, message: String, close: fn(&mut App), buttons: Vec<El>) {
    let body = col().w_full().px(16.0).pb(8.0).child(text(message).font(k.ty.body).color(k.c.text_muted).wrap_anywhere().w_full());
    let footer = buttons.into_iter().fold(row().gap(8.0), El::child);
    Dialog::alert(key, title).open(true).width(420.0).fit().on_close(close).child(body).footer(footer).build(k, layer);
}

fn questions(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let button = |label: &str, variant| Button::new(label).variant(variant).control_size(ControlSize::Large);
    if let Some(c) = &s.confirm {
        let (title, message, yes) = match c {
            Confirm::CloseTab(id) => {
                let name = s.editor.tabs.iter().find(|t| t.id == *id).map_or("This file", |t| &t.title);
                ("Unsaved changes", format!("{name} has unsaved changes. Close it anyway?"), "Discard changes")
            }
            Confirm::OpenFolder(_) => {
                ("Unsaved changes", "Some files have unsaved changes. Open another folder and discard them?".into(), "Discard changes")
            }
            Confirm::Quit => ("Unsaved changes", "Some files have unsaved changes. Quit and discard them?".into(), "Discard and quit"),
            Confirm::RemoveServer(n) => ("Remove server", format!("Remove the MCP server \"{n}\" from CodePal?"), "Remove"),
        };
        let buttons = vec![
            button(yes, ButtonVariant::Danger).on_press(App::confirmed).build(k).key("confirm"),
            button("Cancel", ButtonVariant::Outline).on_press(|s: &mut App| s.confirm = None).build(k).key("cancel"),
        ];
        question(k, layer, "confirm-dialog", title, message, |s| s.confirm = None, buttons);
    } else if let Some((folder, _)) = &s.trust {
        let message = format!(
            "{} brings its own MCP servers (.pi/mcp.json) or skills (.pi/skills, .agents/skills). Servers run programs, and skills tell the agent what to do, as chosen by whoever wrote the project. Only trust folders whose authors you trust. CodePal remembers your answer.",
            tildify(folder)
        );
        let buttons = vec![
            button("Don’t trust", ButtonVariant::Outline).on_press(|s: &mut App| s.answer_trust(Some(false))).build(k).key("distrust"),
            button("Trust and start", ButtonVariant::Contrast).on_press(|s: &mut App| s.answer_trust(Some(true))).build(k).key("trust"),
        ];
        question(k, layer, "trust-dialog", "Trust this folder?", message, |s| s.answer_trust(None), buttons);
    } else if s.download.is_some() {
        let message = "The browser tools need Chrome or Microsoft Edge, and neither is installed. CodePal can download Chrome for Testing (about 210 MB) from Google and keep it in its own folder.";
        let buttons = vec![
            button("Not now", ButtonVariant::Outline).on_press(|s: &mut App| s.answer_download(false)).build(k).key("not-now"),
            button("Download", ButtonVariant::Contrast).on_press(|s: &mut App| s.answer_download(true)).build(k).key("download"),
        ];
        question(k, layer, "download-dialog", "Download a browser?", message.into(), |s| s.answer_download(false), buttons);
    }
}

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let dark = s.saved.dark.unwrap_or_else(|| cx.system_dark());
    let k = &theme::kit(dark);
    let mut layer = Vec::new();
    let mut body = col().w_full().h_full().fill(k.c.bg_base).child(top_bar(s, k, dark)).child(theme::line(k));
    if let Some(b) = connect::banner(s, k) {
        body = body.child(b);
    }
    body = body.child(workbench(s, k, cx.window_width(), &mut layer)).child(theme::line(k)).child(status_bar(s, k));
    if s.mcp.open {
        mcp::dialog(s, k, &mut layer);
    }
    if s.connect.open {
        connect::dialog(s, k, &mut layer);
    }
    questions(s, k, &mut layer);
    root(body, layer)
}
