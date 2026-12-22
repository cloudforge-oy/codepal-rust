//! What survives a restart: window state, the portal key (in the desktop's secret service) and
//! trusted folders. Separate from the Electron app's data, so both can be installed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Saved {
    pub workspace: Option<PathBuf>,
    pub model: Option<String>,
    /// `None` follows the system.
    pub dark: Option<bool>,
    pub explorer_width: f32,
    pub chat_width: f32,
    pub show_explorer: bool,
    pub show_chat: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { workspace: None, model: None, dark: None, explorer_width: 240.0, chat_width: 440.0, show_explorer: true, show_chat: true }
    }
}

/// `$XDG_CONFIG_HOME/codepal-rust`, or `$CODEPAL_DATA_DIR`.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CODEPAL_DATA_DIR") {
        return dir.into();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    config.unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".config")).join("codepal-rust")
}

pub fn mcp_config_path(dir: &Path) -> PathBuf {
    dir.join("mcp.json")
}

pub fn load(dir: &Path) -> Saved {
    fs::read_to_string(dir.join("state.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save(dir: &Path, state: &Saved) {
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = write_atomic(&dir.join("state.json"), &json);
    }
}

/// Writes a private sibling file and renames it over `path`, so a crash never leaves half a
/// file. The files here can hold API keys.
pub fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    file.write_all(content.as_bytes())?;
    fs::rename(&tmp, path)
}

pub fn initial_workspace(arg: Option<PathBuf>, saved: &Saved) -> PathBuf {
    arg.and_then(|a| fs::canonicalize(a).ok())
        .into_iter()
        .chain(saved.workspace.clone())
        .find(|p| p.is_dir())
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_else(|| PathBuf::from("/")))
}

// ---------------------------------------------------------------- trusted folders
type Trust = BTreeMap<PathBuf, (bool, String)>;

fn trust_path(dir: &Path) -> PathBuf {
    dir.join("trust.json")
}

/// The folder's own server list, by content: an answer covers only what was there when it was given.
fn fingerprint(folder: &Path) -> String {
    let text = fs::read(folder.join(".pi/mcp.json")).unwrap_or_default();
    Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn trusted(dir: &Path, folder: &Path) -> Option<bool> {
    let map: Trust = serde_json::from_str(&fs::read_to_string(trust_path(dir)).ok()?).ok()?;
    map.get(folder).filter(|(_, print)| *print == fingerprint(folder)).map(|t| t.0)
}

pub fn remember_trust(dir: &Path, folder: &Path, trust: bool) {
    let read = fs::read_to_string(trust_path(dir)).ok();
    let mut map: Trust = read.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    map.insert(folder.to_owned(), (trust, fingerprint(folder)));
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = write_atomic(&trust_path(dir), &json);
    }
}

// ---------------------------------------------------------------- key
fn entry() -> Option<keyring::Entry> {
    keyring::Entry::new("codepal-rust", "cloudcode.one").ok()
}

/// Blocks while the keyring is locked: call it off the UI thread.
pub fn load_key() -> Option<String> {
    entry()?.get_password().ok()
}

/// False when there is no secret service; the key then lasts for this run only.
pub fn store_key(key: &str) -> bool {
    entry().is_some_and(|e| e.set_password(key).is_ok())
}

pub fn forget_key() {
    if let Some(e) = entry() {
        let _ = e.delete_credential();
    }
}
