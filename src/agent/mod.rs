//! The coding agent: a conversation with a gateway model that can use tools. Replaces the pi
//! agent CodePal's Electron version embeds.

pub mod cancel;
pub mod compact;
pub mod edit;
pub mod gateway;
pub mod prompt;
pub mod session;
pub mod tools;
pub mod truncate;

pub use cancel::Cancel;
pub use session::{Config, Decision, Host, Session, WhileBusy};

use std::path::PathBuf;

use serde_json::Value;

/// A file before and after a tool changed it.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    /// Empty for a new file; `None` when it is too large or not text.
    pub before: Option<String>,
    pub after: Option<String>,
    pub line: Option<usize>,
}

/// What the chat shows, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    TextStart,
    TextDelta(String),
    TextEnd(String),
    ThinkingStart,
    ThinkingDelta(String),
    ThinkingEnd(String),
    Status(String),
    ToolStart {
        id: String,
        name: String,
        args: Value,
    },
    /// The whole output so far.
    ToolUpdate {
        id: String,
        text: String,
    },
    ToolEnd {
        id: String,
        name: String,
        is_error: bool,
        text: String,
        ms: u64,
        file: Option<FileChange>,
    },
    Usage {
        tokens: gateway::Usage,
        cost: f64,
    },
    Error(String),
    Notice(String),
    /// An MCP server connected or failed; see `Session::mcp_status`.
    McpChanged,
    /// Messages waiting for the running turn.
    Queue(usize),
    Settled {
        aborted: bool,
    },
}
