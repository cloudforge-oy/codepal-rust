//! CodePal's mcp.json: read, validate, edit, and merge with a session's live status for the MCP
//! panel. The file has the `mcpServers` shape other MCP clients use:
//!   { "mcpServers": { "<name>": { "command", "args", "env", "cwd" } | { "url", "headers" },
//!                     … plus "enabled", "description", "timeout" } }
//! The form only manages the connection fields; anything else in an entry is kept.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::store::write_atomic;

pub const EMPTY: &str = "{\n  \"mcpServers\": {}\n}\n";
/// What the form shows, and so replaces.
const FORM_KEYS: [&str; 5] = ["command", "args", "env", "url", "headers"];
/// Kept while a server stays local or online; wrong once it changes.
const KIND_KEYS: [&str; 3] = ["cwd", "type", "transport"];

pub type Servers = Map<String, Value>;

#[derive(Debug, Default, PartialEq)]
pub struct Config {
    pub servers: Servers,
    pub error: Option<String>,
}

fn parse(text: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str(text.trim_start_matches('\u{FEFF}')) {
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err("expected an object with an \"mcpServers\" object".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Never fails: a missing file is an empty config, a broken one carries its error.
pub fn read(file: &Path) -> Config {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(e) => return Config { error: Some(e.to_string()), ..Default::default() },
    };
    let servers = parse(&text).and_then(|mut o| match o.remove("mcpServers") {
        None => Ok(Map::new()),
        Some(Value::Object(s)) => Ok(s),
        Some(_) => Err("expected an object with an \"mcpServers\" object".into()),
    });
    match servers {
        Ok(servers) => Config { servers, error: None },
        Err(e) => Config { error: Some(e), ..Default::default() },
    }
}

/// Read-modify-write. A file that does not parse is refused, so the form never overwrites a
/// hand edit with a typo in it.
fn update(file: &Path, change: impl FnOnce(&mut Servers) -> Result<(), String>) -> Result<(), String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EMPTY.into(),
        Err(e) => return Err(format!("mcp.json can't be read: {e}")),
    };
    let mut root = parse(&text).map_err(|e| format!("mcp.json has a syntax error ({e}). Fix it with \"Edit mcp.json\" first."))?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("mcp.json is not an object with \"mcpServers\". Fix it with \"Edit mcp.json\" first.")?;
    change(servers)?;
    let json = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    write_atomic(file, &(json + "\n")).map_err(|e| format!("mcp.json can't be saved: {e}"))
}

/// What the add/edit form holds: lists as one item per line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Form {
    pub name: String,
    pub online: bool,
    pub command: String,
    pub args: String,
    pub env: String,
    pub url: String,
    pub headers: String,
}

fn parse_pairs(text: &str, sep: char, what: &str, shape: &str) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.split_once(sep) {
            Some((k, v)) if !k.trim().is_empty() => out.insert(k.trim().into(), v.trim().into()),
            _ => return Err(format!("{what}: \"{line}\" is not {shape}")),
        };
    }
    Ok(out)
}

/// Form input as (name, connection fields), or a message for the user.
pub fn validate(form: &Form) -> Result<(String, Map<String, Value>), String> {
    let name = form.name.trim();
    let valid = name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err("Name: 1–40 letters, digits, '-' or '_', starting with a letter or digit.".into());
    }
    let mut out = Map::new();
    if form.online {
        let url = url::Url::parse(form.url.trim()).map_err(|_| "URL: not a valid address.")?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if url.scheme() != "https" && !(url.scheme() == "http" && local) {
            return Err("URL: must start with https:// (plain http:// only for a server on this computer).".into());
        }
        // As typed: parsing would escape a ${NAME}.
        out.insert("url".into(), form.url.trim().into());
        let headers = parse_pairs(&form.headers, ':', "Headers", "Name: value")?;
        if !headers.is_empty() {
            out.insert("headers".into(), headers.into());
        }
    } else {
        let command = form.command.trim();
        if command.is_empty() {
            return Err("Command: required (for example npx).".into());
        }
        out.insert("command".into(), command.into());
        let args: Vec<&str> = form.args.lines().map(str::trim).filter(|a| !a.is_empty()).collect();
        if !args.is_empty() {
            out.insert("args".into(), args.into());
        }
        let env = parse_pairs(&form.env, '=', "Environment", "NAME=value")?;
        if !env.is_empty() {
            out.insert("env".into(), env.into());
        }
    }
    Ok((name.to_owned(), out))
}

/// Adds a server, or replaces the connection of `previous` (renaming it if the name changed) and
/// keeps its other settings.
pub fn save_server(file: &Path, form: &Form, previous: Option<&str>) -> Result<String, String> {
    let (name, connection) = validate(form)?;
    update(file, |servers| {
        if previous != Some(name.as_str()) && servers.contains_key(&name) {
            return Err(format!("A server named \"{name}\" already exists."));
        }
        let kept = match previous {
            None => Map::new(),
            Some(p) => match servers.get(p) {
                None => return Err(format!("No server named \"{p}\".")),
                Some(v) => v.as_object().cloned().unwrap_or_default(),
            },
        };
        let mut entry = connection;
        let same_kind = kept.contains_key("url") == form.online;
        let keep = |k: &str| !FORM_KEYS.contains(&k) && (same_kind || !KIND_KEYS.contains(&k));
        entry.extend(kept.into_iter().filter(|(k, _)| keep(k)));
        if let Some(p) = previous.filter(|p| *p != name) {
            servers.shift_remove(p);
        }
        servers.insert(name.clone(), entry.into());
        Ok(())
    })?;
    Ok(name)
}

pub fn remove_server(file: &Path, name: &str) -> Result<(), String> {
    update(file, |s| s.shift_remove(name).map(|_| ()).ok_or_else(|| format!("No server named \"{name}\".")))
}

/// A missing "enabled" means enabled, so enabling removes the key.
pub fn set_enabled(file: &Path, name: &str, enabled: bool) -> Result<(), String> {
    update(file, |s| {
        let entry = s.get_mut(name).and_then(Value::as_object_mut).ok_or_else(|| format!("No server named \"{name}\"."))?;
        if enabled {
            entry.shift_remove("enabled");
        } else {
            entry.insert("enabled".into(), false.into());
        }
        Ok(())
    })
}

pub fn to_form(name: &str, entry: &Value) -> Form {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let pairs = |key: &str, sep: &str| {
        let lines = entry[key].as_object().into_iter().flatten().map(|(k, v)| format!("{k}{sep}{}", text(v)));
        lines.collect::<Vec<_>>().join("\n")
    };
    Form {
        name: name.into(),
        online: is_url(entry),
        command: entry["command"].as_str().unwrap_or("").into(),
        args: entry["args"].as_array().into_iter().flatten().map(text).collect::<Vec<_>>().join("\n"),
        env: pairs("env", "="),
        url: entry["url"].as_str().unwrap_or("").into(),
        headers: pairs("headers", ": "),
    }
}

fn is_url(entry: &Value) -> bool {
    entry["url"].as_str().is_some_and(|u| !u.is_empty())
}

pub fn is_enabled(entry: &Value) -> bool {
    entry["enabled"].as_bool() != Some(false)
}

/// How a server is started or reached. Env and header values stay out: they often hold keys.
pub fn summarize(entry: &Value) -> String {
    if is_url(entry) {
        return entry["url"].as_str().unwrap_or("").into();
    }
    let args = entry["args"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let quote = |a: &str| if a.contains(char::is_whitespace) { format!("{a:?}") } else { a.to_owned() };
    entry["command"].as_str().into_iter().chain(args).map(quote).collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Connected,
    Failed(String),
    NeedsAuth,
    Disabled,
    Connecting,
    /// Servers start with a conversation.
    NotStarted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    pub read_only: bool,
    pub description: String,
}

/// One server as a running session sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub name: String,
    /// From the project's .pi/mcp.json.
    pub project: bool,
    pub state: State,
    pub tools: Vec<ToolInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    /// Defined by the project's .pi/mcp.json, so not editable here.
    pub project: bool,
    pub summary: String,
    pub enabled: bool,
    pub state: State,
    pub tools: Vec<ToolInfo>,
}

/// CodePal's configured servers, then those only the session knows (a trusted project's).
pub fn rows(config: &Config, live: Option<&[Live]>) -> Vec<Row> {
    let find = |name: &str| live.into_iter().flatten().find(|l| l.name == name);
    let replaced = |name: &str| find(name).is_some_and(|l| l.project);
    let own = config.servers.iter().filter(|(name, _)| !replaced(name)).map(|(name, entry)| {
        let (enabled, l) = (is_enabled(entry), find(name));
        let state = match (enabled, l, live) {
            (false, ..) => State::Disabled,
            (_, Some(l), _) => l.state.clone(),
            (_, None, Some(_)) => State::NotStarted, // added after the conversation began
            (_, None, None) => State::NotStarted,
        };
        let tools = l.map(|l| l.tools.clone()).unwrap_or_default();
        Row { name: name.clone(), project: false, summary: summarize(entry), enabled, state, tools }
    });
    let project = live.into_iter().flatten().filter(|l| l.project || !config.servers.contains_key(&l.name)).map(|l| Row {
        name: l.name.clone(),
        project: true,
        summary: String::new(),
        enabled: true,
        state: l.state.clone(),
        tools: l.tools.clone(),
    });
    own.chain(project).collect()
}

/// A server a session should start.
#[derive(Debug, Clone, PartialEq)]
pub struct Server {
    pub name: String,
    pub entry: Value,
    /// From the project: its read-only hints are not trusted.
    pub project: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Exposure {
    /// Declared to the model like a built-in tool.
    Direct,
    /// Only for codemode scripts, which find it by searching. The default: a server's many tools
    /// then cost nothing until they are used.
    Codemode,
    Hidden,
}

impl Server {
    /// `toolExposure` (by name, or a pattern with `*`) over `exposure`.
    pub fn exposure(&self, tool: &str) -> Exposure {
        let overrides = self.entry["toolExposure"].as_object();
        let pattern = || overrides?.iter().find(|(k, _)| k.contains('*') && matches(k, tool)).map(|(_, v)| v);
        let value = overrides.and_then(|o| o.get(tool)).or_else(pattern).unwrap_or(&self.entry["exposure"]);
        match value.as_str() {
            Some("direct") => Exposure::Direct,
            Some("hidden") => Exposure::Hidden,
            _ => Exposure::Codemode,
        }
    }
}

/// `*` stands for any characters.
fn matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((start, rest)) => {
            name.strip_prefix(start).is_some_and(|n| (0..=n.len()).filter(|&i| n.is_char_boundary(i)).any(|i| matches(rest, &n[i..])))
        }
    }
}

/// The user's servers and, for a trusted folder, those of its `.pi/mcp.json`. A project entry
/// without a command or URL only overrides "enabled" and how tools are exposed; one with them replaces the user's server.
pub fn session_servers(own: &Path, project: Option<&Path>) -> (Vec<Server>, Vec<String>) {
    let mut errors = Vec::new();
    let mut read_file = |path: &Path| {
        let c = read(path);
        errors.extend(c.error.map(|e| format!("{}: {e}", path.display())));
        c.servers
    };
    let mut out: Vec<Server> = read_file(own).into_iter().map(|(name, entry)| Server { name, entry, project: false }).collect();
    for (name, entry) in project.map(&mut read_file).unwrap_or_default() {
        let defines = ["command", "url", "type"].iter().any(|k| entry.get(k).is_some());
        match (out.iter_mut().find(|s| s.name == name), defines) {
            (Some(s), true) => *s = Server { name, entry, project: true },
            (Some(s), false) => {
                for k in ["enabled", "exposure", "toolExposure"] {
                    if let (Some(v), Some(o)) = (entry.get(k), s.entry.as_object_mut()) {
                        o.insert(k.into(), v.clone());
                    }
                }
            }
            (None, true) => out.push(Server { name, entry, project: true }),
            (None, false) => errors.push(format!("server \"{name}\" needs \"command\" or \"url\"")),
        }
    }
    out.retain(|s| is_enabled(&s.entry));
    (out, errors)
}

pub struct Preset {
    pub label: &'static str,
    pub description: &'static str,
    pub form: Form,
}

/// Ready-made servers for the form; the user reviews and saves them.
pub fn presets(workspace: &Path) -> Vec<Preset> {
    let npx = |name: &str, args: String| Form { name: name.into(), command: "npx".into(), args, ..Default::default() };
    let online = |name: &str, url: &str, headers: &str| Form {
        name: name.into(),
        online: true,
        url: url.into(),
        headers: headers.into(),
        ..Default::default()
    };
    vec![
        Preset {
            label: "Filesystem",
            description: "Read, search and edit files in a folder you choose. Needs Node.js.",
            form: npx("filesystem", format!("-y\n@modelcontextprotocol/server-filesystem\n{}", workspace.display())),
        },
        Preset {
            label: "Memory",
            description: "A small knowledge graph the agent can store facts in across conversations. Needs Node.js.",
            form: npx("memory", "-y\n@modelcontextprotocol/server-memory".into()),
        },
        Preset {
            label: "Sequential thinking",
            description: "Lets the agent work through a problem step by step. Needs Node.js.",
            form: npx("sequential-thinking", "-y\n@modelcontextprotocol/server-sequential-thinking".into()),
        },
        Preset {
            label: "Context7 (library docs)",
            description: "Up-to-date documentation and code examples for libraries. Runs online, no install.",
            form: online("context7", "https://mcp.context7.com/mcp", ""),
        },
        Preset {
            label: "GitHub",
            description: "Issues, pull requests and repositories. Needs a GitHub personal access token.",
            form: online("github", "https://api.githubcopilot.com/mcp/", "Authorization: Bearer <your GitHub token>"),
        },
    ]
}
