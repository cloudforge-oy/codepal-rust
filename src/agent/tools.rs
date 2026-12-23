//! The built-in tools: read, bash, edit and write. Names, schemas, descriptions and result
//! texts follow pi's (MIT), which the gateway's models are used to.

use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};

use super::cancel::Cancel;
use super::edit::{self, Edit};
use super::truncate::{self, Limit, MAX_BYTES, format_size};
use crate::platform;

pub(crate) const MAX_IMAGE_BYTES: usize = 4_500_000;
const UPDATE_EVERY: Duration = Duration::from_millis(100);
/// After the shell exits, how long the pipe may stay quiet before we stop reading: a detached
/// child (`server &`) can hold it open forever.
const DRAIN: Duration = Duration::from_millis(100);
/// A background job that keeps printing does not hold the call open longer than this.
const MAX_DRAIN: Duration = Duration::from_secs(1);
const MAX_FILE: u64 = 50_000_000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    /// (mime type, base64)
    pub images: Vec<(String, String)>,
    pub is_error: bool,
    /// First changed line of an edited file, 1-based.
    pub line: Option<usize>,
    /// What a codemode script gets, where that is more than the text.
    pub value: Option<Value>,
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> Self {
        ToolOutput { text: text.into(), ..Default::default() }
    }
    pub fn err(text: impl Into<String>) -> Self {
        ToolOutput { text: text.into(), is_error: true, ..Default::default() }
    }
}

pub fn definitions() -> Vec<Value> {
    let kb = MAX_BYTES / 1024;
    let lines = truncate::MAX_LINES;
    vec![
        json!({
            "name": "read",
            "description": format!("Read the contents of a file. Supports text files and images (jpg, png, gif, webp). Images are sent as attachments. For text files, output is truncated to {lines} lines or {kb}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete."),
            "input_schema": { "type": "object", "required": ["path"], "properties": {
                "path": { "type": "string", "description": "Path to the file to read (relative or absolute)" },
                "offset": { "type": "number", "description": "Line number to start reading from (1-indexed)" },
                "limit": { "type": "number", "description": "Maximum number of lines to read" },
            }},
        }),
        json!({
            "name": "bash",
            "description": format!("Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last {lines} lines or {kb}KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds."),
            "input_schema": { "type": "object", "required": ["command"], "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "timeout": { "type": "number", "description": "Timeout in seconds (optional, no default timeout)" },
            }},
        }),
        json!({
            "name": "edit",
            "description": "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
            "input_schema": { "type": "object", "required": ["path", "edits"], "properties": {
                "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                "edits": { "type": "array", "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally.", "items": {
                    "type": "object", "required": ["oldText", "newText"], "properties": {
                        "oldText": { "type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call." },
                        "newText": { "type": "string", "description": "Replacement text for this targeted edit." },
                    }}},
            }},
        }),
        json!({
            "name": "write",
            "description": "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
            "input_schema": { "type": "object", "required": ["path", "content"], "properties": {
                "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
                "content": { "type": "string", "description": "Content to write to the file" },
            }},
        }),
    ]
}

/// Removes `.` and `..` without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// The file a tool means by `path`: models echo "@" mentions and use "~"; the rest is relative
/// to the workspace.
pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let p = path.trim();
    let p = p.strip_prefix('@').unwrap_or(p);
    let abs = if p == "~" {
        platform::home()
    } else if let Some(rest) = p.strip_prefix("~/") {
        platform::home().join(rest)
    } else {
        cwd.join(p)
    };
    normalize(&abs)
}

/// The edits of an `edit` call. Some models send them as a JSON string, as one object, or as
/// top-level oldText/newText.
pub fn parse_edits(input: &Value) -> Vec<Edit> {
    let one = |v: &Value| Some(Edit { old: v.get("oldText")?.as_str()?.to_owned(), new: v.get("newText")?.as_str()?.to_owned() });
    let parsed = input.get("edits").and_then(Value::as_str).and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut edits = match parsed.as_ref().or(input.get("edits")) {
        // One malformed entry makes the whole call invalid, rather than being skipped.
        Some(Value::Array(items)) => items.iter().map(one).collect::<Option<Vec<_>>>().unwrap_or_default(),
        Some(v) => one(v).into_iter().collect(),
        None => Vec::new(),
    };
    edits.extend(one(input));
    edits
}

/// Runs a built-in tool. `None`: no such tool.
pub fn run(name: &str, input: &Value, cwd: &Path, cancel: &Cancel, on_update: &mut dyn FnMut(&str)) -> Option<ToolOutput> {
    let result = match name {
        "read" => read(input, cwd),
        "bash" => bash(input, cwd, cancel, on_update),
        "edit" => edit_file(input, cwd),
        "write" => write(input, cwd),
        _ => return None,
    };
    Some(result.unwrap_or_else(ToolOutput::err))
}

fn arg<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input.get(key).and_then(Value::as_str).ok_or_else(|| format!("Invalid arguments: \"{key}\" must be a string."))
}

pub(crate) fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Opening a named pipe or a device could wait forever, and nothing could cancel it.
fn regular(abs: &Path, path: &str) -> Result<(), String> {
    // /proc/self is CodePal itself, whose environment can hold the gateway key.
    if platform::canonicalize(abs).is_ok_and(|p| p.starts_with("/proc") || p.starts_with("/sys")) {
        return Err(format!("{path} is a system file; it can't be used here."));
    }
    match fs::metadata(abs) {
        Ok(m) if m.len() > MAX_FILE => Err(format!("{path} is {}, too large for this tool. Use bash.", format_size(m.len() as usize))),
        Ok(m) if !m.is_file() => Err(format!("{path} is not a regular file.")),
        _ => Ok(()),
    }
}

fn read(input: &Value, cwd: &Path) -> Result<ToolOutput, String> {
    let path = arg(input, "path")?;
    let abs = resolve(cwd, path);
    regular(&abs, path)?;
    let bytes = fs::read(abs).map_err(|e| format!("Could not read {path}: {e}"))?;
    if let Some(mime) = image_mime(&bytes) {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Ok(ToolOutput::ok(format!(
                "Read image file [{mime}]\nThe image is {}, too large to attach.",
                format_size(bytes.len())
            )));
        }
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(ToolOutput { images: vec![(mime.into(), data)], ..ToolOutput::ok(format!("Read image file [{mime}]")) });
    }
    let number = |key: &str| input.get(key).and_then(Value::as_f64).map(|n| n.max(0.0) as usize);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.split('\n').collect();
    let start = number("offset").unwrap_or(1).max(1) - 1;
    if start >= lines.len() {
        return Err(format!("Offset {} is beyond end of file ({} lines total)", start + 1, lines.len()));
    }
    let end = number("limit").map_or(lines.len(), |n| start.saturating_add(n).min(lines.len()));
    let t = truncate::head(&lines[start..end].join("\n"));
    let (first, total) = (start + 1, lines.len());
    let text = match t.by {
        Some(_) if t.partial_line => format!(
            "[Line {first} is {}, exceeds {} limit. Use bash: sed -n '{first}p' {path} | head -c {MAX_BYTES}]",
            format_size(lines[start].len()),
            format_size(MAX_BYTES)
        ),
        Some(by) => {
            let last = start + t.lines;
            let limit = if by == Limit::Bytes { format!(" ({} limit)", format_size(MAX_BYTES)) } else { String::new() };
            format!("{}\n\n[Showing lines {first}-{last} of {total}{limit}. Use offset={} to continue.]", t.content, last + 1)
        }
        None if end < total => format!("{}\n\n[{} more lines in file. Use offset={} to continue.]", t.content, total - end, end + 1),
        None => t.content,
    };
    Ok(ToolOutput::ok(text))
}

fn write(input: &Value, cwd: &Path) -> Result<ToolOutput, String> {
    let (path, content) = (arg(input, "path")?, arg(input, "content")?);
    let abs = resolve(cwd, path);
    let failed = |e: std::io::Error| format!("Could not write {path}: {e}");
    if let Some(dir) = abs.parent() {
        fs::create_dir_all(dir).map_err(failed)?;
    }
    regular(&abs, path)?;
    let before = match fs::read_to_string(&abs) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        // `read` shows such a file with its odd bytes replaced; writing that back would damage it.
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            return Err(format!("Could not write {path}: the existing file is not UTF-8 text."));
        }
        Err(e) => return Err(failed(e)),
    };
    fs::write(&abs, content).map_err(failed)?;
    Ok(ToolOutput { line: Some(edit::first_changed_line(&before, content)), ..ToolOutput::ok(format!("Successfully wrote to {path}")) })
}

fn edit_file(input: &Value, cwd: &Path) -> Result<ToolOutput, String> {
    let path = arg(input, "path")?;
    let edits = parse_edits(input);
    let abs = resolve(cwd, path);
    regular(&abs, path)?;
    let raw = fs::read_to_string(&abs).map_err(|e| match e.kind() {
        // Rewriting it through a lossy conversion would corrupt every other byte.
        ErrorKind::InvalidData => format!("Could not edit file: {path}. It is not UTF-8 text."),
        _ => format!("Could not edit file: {path}. {e}."),
    })?;
    let done = edit::apply(&raw, &edits, path)?;
    fs::write(&abs, done.content).map_err(|e| format!("Could not write {path}: {e}"))?;
    Ok(ToolOutput {
        line: Some(done.first_changed_line),
        ..ToolOutput::ok(format!("Successfully replaced {} block(s) in {path}.", edits.len()))
    })
}

fn bash(input: &Value, cwd: &Path, cancel: &Cancel, on_update: &mut dyn FnMut(&str)) -> Result<ToolOutput, String> {
    let command = arg(input, "command")?;
    let timeout = match input.get("timeout").filter(|t| !t.is_null()) {
        None => None,
        Some(t) => match t.as_f64() {
            Some(s) if s > 0.0 && s < 2_147_483.0 => Some(s),
            _ => return Err("Invalid timeout: must be a positive number of seconds".into()),
        },
    };
    if !cwd.is_dir() {
        return Err(format!("Working directory does not exist: {}\nCannot execute bash commands.", cwd.display()));
    }
    // One pipe for both streams keeps their order.
    let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let mut child = platform::own_tree(&mut Command::new(platform::bash()?))
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .env_remove("CLOUDCODE_TOKEN") // the gateway key is the app's, not the model's
        .stdin(Stdio::null())
        .stdout(writer.try_clone().map_err(|e| e.to_string())?)
        .stderr(writer)
        .spawn()
        .map_err(|e| format!("Could not start bash: {e}"))?;
    let pid = child.id();

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    enum End {
        Exit(i32),
        Aborted,
        TimedOut,
    }
    let started = Instant::now();
    let mut out = OutputBuffer::default();
    let mut last_update = Instant::now();
    let mut dirty = false;
    let mut quiet_since = Instant::now();
    let mut exited: Option<i32> = None;
    let mut exited_at = Instant::now();
    let end = loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(chunk) => {
                out.push(&chunk);
                dirty = true;
                quiet_since = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if exited.is_some() => break End::Exit(exited.unwrap_or(1)),
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(10)),
        }
        if exited.is_none()
            && let Some(status) = child.try_wait().map_err(|e| e.to_string())?
        {
            exited = Some(platform::exit_code(status));
            (quiet_since, exited_at) = (Instant::now(), Instant::now());
        }
        if let Some(code) = exited
            && (quiet_since.elapsed() > DRAIN || exited_at.elapsed() > MAX_DRAIN)
        {
            break End::Exit(code);
        }
        let end = if cancel.is_cancelled() {
            Some(End::Aborted)
        } else if timeout.is_some_and(|t| started.elapsed().as_secs_f64() > t) {
            Some(End::TimedOut)
        } else {
            None
        };
        if let Some(end) = end {
            platform::kill_tree(pid, true);
            let _ = child.wait();
            while let Ok(chunk) = rx.recv_timeout(Duration::from_millis(20)) {
                out.push(&chunk);
            }
            break end;
        }
        if dirty && last_update.elapsed() > UPDATE_EVERY {
            on_update(&out.shown().content);
            last_update = Instant::now();
            dirty = false;
        }
    };

    let (output, truncated) = out.for_script();
    let mut value = json!({ "output": output, "truncated": truncated, "wall_time_seconds": started.elapsed().as_secs_f64() });
    if let (true, Some((_, path))) = (truncated, &out.file) {
        value["full_output_path"] = path.display().to_string().into();
    }
    if let End::Exit(code) = end {
        value["exit_code"] = code.into();
    }
    let text = out.finish();
    let with = |status: String| if text.is_empty() { status } else { format!("{text}\n\n{status}") };
    let mut result = match end {
        End::Exit(0) if text.is_empty() => ToolOutput::ok("(no output)"),
        End::Exit(0) => ToolOutput::ok(text),
        End::Exit(code) => ToolOutput::err(with(format!("Command exited with code {code}"))),
        End::Aborted => ToolOutput::err(with("Command aborted".into())),
        End::TimedOut => ToolOutput::err(with(format!("Command timed out after {} seconds", timeout.unwrap_or_default()))),
    };
    result.value = matches!(end, End::Exit(_)).then_some(value);
    Ok(result)
}

/// Command output: the tail in memory, everything in a temp file once it outgrows the limits.
#[derive(Default)]
struct OutputBuffer {
    tail: Vec<u8>,
    /// Newlines dropped from the front of `tail`.
    dropped_lines: usize,
    file: Option<(fs::File, PathBuf)>,
}

impl OutputBuffer {
    const KEEP: usize = 4 * MAX_BYTES;

    fn push(&mut self, chunk: &[u8]) {
        if let Some((f, _)) = &mut self.file {
            let _ = f.write_all(chunk);
        }
        self.tail.extend_from_slice(chunk);
        let over = self.tail.len() > MAX_BYTES || self.tail.iter().filter(|&&b| b == b'\n').count() > truncate::MAX_LINES;
        if self.file.is_none() && over {
            self.file = platform::temp_file("codepal-bash", "log").ok();
            if let Some((f, _)) = &mut self.file {
                let _ = f.write_all(&self.tail);
            }
        }
        if self.tail.len() > 2 * Self::KEEP {
            let mut cut = self.tail.len() - Self::KEEP;
            // Cut after a newline where there is one, so line numbers stay right.
            if let Some(i) = self.tail[cut..].iter().position(|&b| b == b'\n') {
                cut += i + 1;
            }
            self.dropped_lines += self.tail[..cut].iter().filter(|&&b| b == b'\n').count();
            self.tail.drain(..cut);
        }
    }

    /// All output up to 1 MiB, or its first and last halves; and whether something is missing.
    fn for_script(&self) -> (String, bool) {
        const HALF: u64 = 512 * 1024;
        let whole = || (String::from_utf8_lossy(&self.tail).into_owned(), self.dropped_lines > 0);
        let Some((_, path)) = &self.file else { return whole() };
        let part = |from: u64, limit: u64| -> std::io::Result<Vec<u8>> {
            let mut file = fs::File::open(path)?;
            file.seek(SeekFrom::Start(from))?;
            let mut bytes = Vec::new();
            file.take(limit).read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let Ok(size) = fs::metadata(path).map(|m| m.len()) else { return whole() };
        if size <= 2 * HALF {
            return part(0, 2 * HALF).map_or_else(|_| whole(), |b| (String::from_utf8_lossy(&b).into_owned(), false));
        }
        let (Ok(head), Ok(tail)) = (part(0, HALF), part(size - HALF, HALF)) else { return whole() };
        let (head, tail) = (String::from_utf8_lossy(&head), String::from_utf8_lossy(&tail));
        (format!("{head}\n[... {} left out ...]\n{tail}", format_size((size - 2 * HALF) as usize)), true)
    }

    fn shown(&self) -> truncate::Truncated {
        truncate::tail(&String::from_utf8_lossy(&self.tail))
    }

    fn finish(&self) -> String {
        let t = self.shown();
        if t.by.is_none() && self.dropped_lines == 0 {
            return t.content.trim_end_matches('\n').to_owned();
        }
        let total = t.total_lines + self.dropped_lines;
        let full = self.file.as_ref().map(|(_, p)| format!(" Full output: {}", p.display())).unwrap_or_default();
        let note = if t.partial_line {
            format!("[Showing last {} of line {total}.{full}]", format_size(t.content.len()))
        } else {
            let limit = if t.by == Some(Limit::Bytes) { format!(" ({} limit)", format_size(MAX_BYTES)) } else { String::new() };
            format!("[Showing lines {}-{total} of {total}{limit}.{full}]", total - t.lines + 1)
        };
        format!("{}\n\n{note}", t.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, input: Value, cwd: &Path) -> ToolOutput {
        run(name, &input, cwd, &Cancel::default(), &mut |_| {}).unwrap()
    }

    #[test]
    fn resolve_paths() {
        let cwd = Path::new("/w/s");
        assert_eq!(resolve(cwd, "@src/../a.rs"), Path::new("/w/s/a.rs"));
        assert_eq!(resolve(cwd, " /etc/x "), Path::new("/etc/x"));
        assert_eq!(resolve(cwd, "~/x"), std::env::home_dir().unwrap().join("x"));
    }

    #[test]
    fn write_read_edit() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert!(!call("write", json!({"path": "a/b.txt", "content": "one\ntwo\nthree"}), p).is_error);
        assert_eq!(call("read", json!({"path": "a/b.txt"}), p).text, "one\ntwo\nthree");
        assert!(call("read", json!({"path": "a/b.txt", "offset": 2, "limit": 1}), p).text.starts_with("two\n\n[1 more lines"));
        assert!(call("read", json!({"path": "a/b.txt", "offset": 9}), p).is_error);
        let r = call("edit", json!({"path": "a/b.txt", "edits": [{"oldText": "two", "newText": "2"}]}), p);
        assert_eq!((r.is_error, r.line), (false, Some(2)));
        // As a JSON string, which some models send.
        assert!(!call("edit", json!({"path": "a/b.txt", "edits": "[{\"oldText\":\"2\",\"newText\":\"II\"}]"}), p).is_error);
        assert_eq!(fs::read_to_string(p.join("a/b.txt")).unwrap(), "one\nII\nthree");
        assert!(call("write", json!({"path": "x"}), p).is_error);
    }

    #[test]
    fn edit_refuses_binary_and_malformed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("b"), [b'a', 0xFF, b'b']).unwrap();
        assert!(call("edit", json!({"path": "b", "edits": [{"oldText": "a", "newText": "c"}]}), dir.path()).text.contains("not UTF-8"));
        assert!(call("write", json!({"path": "b", "content": "x"}), dir.path()).text.contains("not UTF-8"));
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), [b'a', 0xFF, b'b']);
        fs::write(dir.path().join("t"), "a b").unwrap();
        let r = call("edit", json!({"path": "t", "edits": [{"oldText": "a", "newText": "c"}, {"oldText": "b"}]}), dir.path());
        assert!(r.is_error && fs::read_to_string(dir.path().join("t")).unwrap() == "a b");
    }

    #[cfg(unix)] // Windows has no pipes among its files
    #[test]
    fn a_named_pipe_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("p");
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        for (tool, input) in [("read", json!({"path": "p"})), ("write", json!({"path": "p", "content": "x"}))] {
            assert!(call(tool, input, dir.path()).text.contains("not a regular file"));
        }
        assert!(crate::workspace::load(&pipe).is_err());
    }

    #[test]
    fn a_chatty_background_job_does_not_hold_the_call() {
        let t = Instant::now();
        let r = call("bash", json!({"command": "(for i in $(seq 100); do echo x; sleep 0.05; done) & echo started"}), Path::new("/"));
        assert!(r.text.starts_with("started") || r.text.starts_with('x'));
        assert!(t.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn the_apps_environment_is_out_of_reach() {
        for path in ["/proc/self/environ", "/dev/zero"] {
            assert!(call("read", json!({"path": path}), Path::new("/")).is_error, "{path}");
        }
    }

    #[test]
    fn read_image() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("i"), [0x89, b'P', b'N', b'G', 1]).unwrap();
        assert_eq!(call("read", json!({"path": "i"}), dir.path()).images[0].0, "image/png");
    }

    #[test]
    fn bash_output_and_status() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(call("bash", json!({"command": "echo a; echo b >&2; echo c"}), p).text, "a\nb\nc");
        assert_eq!(call("bash", json!({"command": "true"}), p).text, "(no output)");
        let r = call("bash", json!({"command": "echo x; exit 3"}), p);
        assert!(r.is_error && r.text == "x\n\nCommand exited with code 3");
    }

    #[test]
    fn bash_truncates_to_a_file() {
        let r = call("bash", json!({"command": "seq 1 300000"}), Path::new("/"));
        let v = r.value.unwrap();
        let output = v["output"].as_str().unwrap();
        assert!(v["truncated"] == true && output.starts_with("1\n2\n") && output.ends_with("\n300000\n") && output.len() < 1_100_000);
        let r = call("bash", json!({"command": "seq 1 100000"}), Path::new("/"));
        assert!(r.value.unwrap()["output"].as_str().unwrap().starts_with("1\n2\n"));
        assert!(r.text.contains("[Showing lines 98001-100000 of 100000."), "{}", &r.text[r.text.len() - 200..]);
        let file = r.text.split("Full output: ").nth(1).unwrap().trim_end_matches(']');
        assert_eq!(fs::read_to_string(file).unwrap().lines().count(), 100_000);
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn bash_timeout_kills_the_group_and_background_jobs_do_not_hang() {
        let t = Instant::now();
        let r = call("bash", json!({"command": "echo hi; sleep 30 | cat", "timeout": 0.3}), Path::new("/"));
        assert!(r.is_error && r.text.starts_with("hi") && r.text.contains("timed out after 0.3"), "{}", r.text);
        let r = call("bash", json!({"command": "sleep 3 & echo started"}), Path::new("/"));
        assert_eq!(r.text, "started");
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn bash_cancel() {
        let cancel = Cancel::default();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c.cancel();
        });
        let r = run("bash", &json!({"command": "sleep 30"}), Path::new("/"), &cancel, &mut |_| {}).unwrap();
        assert!(r.is_error && r.text == "Command aborted");
    }
}
