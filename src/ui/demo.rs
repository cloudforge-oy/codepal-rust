//! Named states for snapshots (`--scene`): what the window looks like mid-work, without a
//! gateway. They read the folder given on the command line and change nothing.

use std::sync::mpsc::channel;

use rune::TextEdit;
use serde_json::json;

use super::chat::Block;
use super::{App, Confirm};
use crate::agent::gateway::Usage;
use crate::agent::{Event, FileChange};
use crate::mcp::config::{Live, State, ToolInfo};

type Scene = (&'static str, fn(&mut App));

pub const SCENES: &[Scene] = &[
    ("empty", |_| {}),
    ("main", main),
    ("approval", approval),
    ("diff", diff),
    ("mcp", mcp),
    ("mcp-form", mcp_form),
    ("connect", connect),
    ("confirm", |s| {
        main(s);
        s.confirm = Some(Confirm::Quit);
    }),
    ("trust", |s| {
        main(s);
        s.trust = Some((s.root.clone(), channel().0));
    }),
];

const FILE: &str = "src/greet.rs";
const OLD: &str = "    format!(\"Hello, {name}!\")\n";
const NEW: &str = "    let name = if name.trim().is_empty() { \"world\" } else { name.trim() };\n    format!(\"Hello, {name}!\")\n";

fn user(s: &mut App, text: &str, context: Option<&str>) {
    s.chat.entries.push(super::chat::Entry::new(Block::User { text: text.into(), images: 0, context: context.map(Into::into) }));
}

fn tool(s: &mut App, id: &str, name: &str, args: serde_json::Value, end: Option<(&str, bool, u64, Option<FileChange>)>) {
    s.agent_event(Event::ToolStart { id: id.into(), name: name.into(), args });
    if let Some((text, is_error, ms, file)) = end {
        s.chat.event(Event::ToolEnd { id: id.into(), name: name.into(), is_error, text: text.into(), ms, file });
    }
}

fn change(s: &App) -> FileChange {
    let path = s.root.join(FILE);
    let after = std::fs::read_to_string(&path).unwrap_or_default();
    FileChange { path, before: Some(after.replace(NEW, OLD)), after: Some(after), line: Some(4) }
}

fn main(s: &mut App) {
    let file = s.root.join(FILE);
    let _ = s.editor.open(&s.root, &file, Some(4));
    s.explorer.mark_changed(&s.root.clone(), &file);
    s.explorer.select(&file);
    user(s, "Greet an empty name as \"world\", and add a test.", Some(FILE));
    s.chat.event(Event::ThinkingEnd(String::new()));
    s.chat.event(Event::ThinkingDelta("The function formats the name as is.".into()));
    s.chat.event(Event::ThinkingEnd(String::new()));
    tool(s, "1", "read", json!({"path": FILE}), Some(("//! Greetings.\n\npub fn greet(name: &str) -> String {", false, 1, None)));
    let file = change(s);
    tool(
        s,
        "2",
        "edit",
        json!({"path": FILE, "edits": [{"oldText": OLD, "newText": NEW}]}),
        Some(("Successfully replaced 1 block(s) in src/greet.rs.", false, 2, Some(file))),
    );
    tool(
        s,
        "3",
        "bash",
        json!({"command": "cargo test --quiet"}),
        Some(("running 2 tests\n..\ntest result: ok. 2 passed; 0 failed", false, 1840, None)),
    );
    s.chat.event(Event::TextEnd(String::new()));
    s.chat.event(Event::TextDelta(
        "`greet` now falls back to **world** when the name is empty or only spaces:\n\n```rust\nassert_eq!(greet(\"  \"), \"Hello, world!\");\n```\n\n- Names are trimmed first.\n- Both tests pass.".into(),
    ));
    s.chat.event(Event::TextEnd(String::new()));
    s.chat.usage = Usage { input: 18_240, output: 512, ..Default::default() };
    s.chat.cost = 0.0337;
    s.balance = Some(18.42);
}

fn approval(s: &mut App) {
    main(s);
    s.chat.entries.truncate(3);
    let input = json!({"path": FILE, "edits": [{"oldText": OLD, "newText": NEW}]});
    // The scene keeps no one waiting for the answer.
    s.chat.ask(&s.root, "edit".into(), input, channel().0);
    s.chat.busy = true;
    s.chat.queued = 1;
    s.chat.status = "Working…".into();
}

fn diff(s: &mut App) {
    main(s);
    let c = change(s);
    s.editor.open_diff(&s.root, &c.path, c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or(""), "changes");
}

fn mcp(s: &mut App) {
    main(s);
    s.mcp.open = true;
    let servers = json!({
        "context7": {"url": "https://mcp.context7.com/mcp"},
        "filesystem": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/me/notes"]},
        "github": {"url": "https://api.githubcopilot.com/mcp/", "enabled": false},
        "memory": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-memory"]},
    });
    s.mcp.config.servers = servers.as_object().cloned().unwrap_or_default();
    let tool = |name: &str, read_only, description: &str| ToolInfo { name: name.into(), read_only, description: description.into() };
    let live = |name: &str, state, tools| Live { name: name.into(), project: name == "linter", state, tools };
    s.mcp.live = Some((
        vec![
            live(
                "context7",
                State::Connected,
                vec![
                    tool("resolve-library-id", true, "Find a library's id"),
                    tool("get-library-docs", true, "Documentation for a library"),
                ],
            ),
            live("filesystem", State::Failed("could not start npx: No such file or directory (os error 2)".into()), vec![]),
            live("memory", State::Connecting, vec![]),
            live("linter", State::Connected, vec![tool("lint", false, "Run the project's linter")]),
        ],
        vec![],
    ));
    s.mcp.unfolded.insert("context7".into());
}

fn mcp_form(s: &mut App) {
    mcp(s);
    let form = crate::mcp::config::presets(&s.root).swap_remove(0).form;
    s.mcp.editing = Some(super::mcp::Editing::new(form, None));
}

fn connect(s: &mut App) {
    s.connect.has_key = false;
    s.connect.open = true;
    s.connect.token = TextEdit::new("");
}
