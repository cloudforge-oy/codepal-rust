//! File access for the explorer and the editor, confined to the folder the user opened.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::agent::tools::normalize;

const HIDDEN: [&str; 3] = [".git", ".DS_Store", "Thumbs.db"];
pub const MAX_OPEN_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
}

/// `path` as an absolute path inside `root`, or an error. Lexical, as in the Electron app: a
/// symlink the user keeps in the folder may lead out of it.
pub fn confine(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let abs = normalize(&root.join(path));
    if abs.starts_with(root) { Ok(abs) } else { Err(format!("Outside the workspace: {}", abs.display())) }
}

/// Folders first, then by name without case.
pub fn list(root: &Path, dir: &Path) -> Result<Vec<Entry>, String> {
    let abs = confine(root, dir)?;
    let mut out: Vec<Entry> = fs::read_dir(&abs)
        .map_err(|e| format!("{}: {e}", abs.display()))?
        .flatten()
        .filter_map(|d| {
            let name = d.file_name().to_string_lossy().into_owned();
            (!HIDDEN.contains(&name.as_str())).then(|| Entry { dir: d.path().is_dir(), path: d.path(), name })
        })
        .collect();
    out.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase(), e.name.clone()));
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub content: String,
    pub mtime: Option<SystemTime>,
}

pub fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Reads a text file for the editor. `path` must have passed [`confine`] (or be the app's own).
pub fn load(path: &Path) -> Result<Loaded, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // Before opening: opening a named pipe waits for a writer.
    if fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(format!("{name} is not a regular file — not opened"));
    }
    let mut file = fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{name}: {e}"))?;
    if meta.len() > MAX_OPEN_BYTES {
        return Err(format!("{name} is too large ({:.1} MB) — not opened", meta.len() as f64 / 1_048_576.0));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| format!("{name}: {e}"))?;
    if bytes.contains(&0) {
        return Err(format!("{name} is a binary file — not opened"));
    }
    // Saving a lossy conversion back would corrupt the file.
    let content = String::from_utf8(bytes).map_err(|_| format!("{name} is not UTF-8 text — not opened"))?;
    Ok(Loaded { content, mtime: meta.modified().ok() })
}

pub fn save(path: &Path, content: &str) -> Result<Option<SystemTime>, String> {
    fs::write(path, content).map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    Ok(mtime(path))
}

/// Creates an empty file, or a folder when `name` ends in `/`.
pub fn create(root: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let abs = confine(root, &dir.join(name))?;
    let shown = abs.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| match e.kind() {
        ErrorKind::AlreadyExists => format!("{shown} already exists"),
        _ => format!("Could not create {shown}: {e}"),
    };
    if name.ends_with('/') {
        if abs.exists() {
            return Err(format!("{shown} already exists"));
        }
        fs::create_dir_all(&abs).map_err(failed)?;
    } else {
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        fs::File::create_new(&abs).map_err(failed)?;
    }
    Ok(abs)
}

/// `path` relative to `root` when inside it, otherwise unchanged.
pub fn relative(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(p) if p.as_os_str().is_empty() => ".".into(),
        Ok(p) => p.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

/// `~` for the home folder.
pub fn tildify(path: &Path) -> String {
    match std::env::home_dir().and_then(|h| path.strip_prefix(h).ok().map(Path::to_owned)) {
        Some(p) if p.as_os_str().is_empty() => "~".into(),
        Some(p) => format!("~/{}", p.display()),
        None => path.display().to_string(),
    }
}
