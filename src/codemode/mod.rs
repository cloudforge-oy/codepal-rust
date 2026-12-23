//! The `codemode` tool: the model writes JavaScript that calls the other tools, in parallel or one
//! after another, and only what the script outputs reaches the model. The script runs in QuickJS
//! with no access to files, network or timers; each tool call goes through the same approvals as a
//! direct one. Texts and layout follow pi's (MIT). pi's `models` global is not included: CodePal
//! does not turn it on.

pub mod declare;
pub mod search;

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine;
use rquickjs::{CatchResultExt, CaughtError, Context, Ctx, Function, Object, Persistent, Runtime, Value as Js};
use serde_json::{Value, json};

use crate::agent::Cancel;
use crate::agent::tools::{MAX_IMAGE_BYTES, ToolOutput, image_mime};
use crate::agent::truncate::format_size;
use crate::platform;

pub const NAME: &str = "codemode";
pub const RULE: &str = "Use codemode to batch independent tool calls (Promise.allSettled), chain them, or filter large output, instead of many separate calls.";
const DESCRIPTION: &str = r#"Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level `await` and `return` work. No Node, file system, network, or timers.
- `await tools.<name>({ ...args })` resolves to a string, or an object if the tool's declaration says so, and rejects with an Error on failure. A tool whose declaration returns an object resolves on failure too when it returned that object; check its fields. Calls still running when the script ends are cancelled.
- Optional first line: `// @options: {"max_output_tokens": 10000, "timeout_ms": 60000}`

Globals:
- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.
- `store(key, value)` and `load(key)` keep JSON values across codemode calls.
- `ALL_TOOLS`, `await searchTools(query, { limit?, namespace? })`, `await describeTool(name)`, `await describeNamespace(name)`: find unlisted tools, such as MCP tools."#;

const OPTIONS: &str = "// @options:";
const MEMORY: usize = 256 * 1024 * 1024;
const STACK: usize = 512 * 1024;
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
const MAX_ITEMS: usize = 100_000;
const MAX_VALUE: usize = 262_144;
const MAX_STORE: usize = 1_048_576;
/// Tool calls running at once; more wait.
const PARALLEL: usize = 8;

pub fn definition() -> Value {
    json!({
        "name": NAME,
        "description": DESCRIPTION,
        "input_schema": { "type": "object", "required": ["code"], "properties": {
            "code": { "type": "string", "description": "Raw JavaScript source." },
        }},
    })
}

/// A tool as scripts see it.
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// TypeScript type of what a call resolves to.
    pub output: String,
    /// Index into [`Kit::namespaces`].
    pub namespace: Option<usize>,
}

/// An MCP server.
pub struct Namespace {
    pub name: String,
    pub description: String,
    pub instructions: String,
}

#[derive(Default)]
pub struct Kit {
    pub tools: Vec<Tool>,
    pub namespaces: Vec<Namespace>,
}

/// Values scripts keep with `store()`, as JSON.
pub type Store = BTreeMap<String, String>;
/// Runs one tool for a script: its value, or an error text.
pub type Execute<'a> = &'a (dyn Fn(&str, Value, &Cancel) -> Result<Value, String> + Sync);

enum Item {
    Text(String),
    Console(String),
    Image(&'static str, String),
}

struct Call {
    id: u32,
    name: String,
    args: Value,
}

/// What the script's functions write to.
#[derive(Default)]
struct State {
    items: Vec<Item>,
    size: usize,
    calls: VecDeque<Call>,
    /// Name and state of every call, for the report of a failed script.
    log: Vec<(String, &'static str)>,
    store: Store,
    /// Success and value, or failure and message.
    done: Option<(bool, Option<String>)>,
    overflow: bool,
}

struct Options {
    max_tokens: usize,
    timeout: Option<Duration>,
}

fn parse(source: &str) -> Result<(&str, Options), String> {
    let mut options = Options { max_tokens: 10_000, timeout: None };
    if source.trim().is_empty() {
        return Err("Expected JavaScript source text (non-empty). Provide JS only, optionally with a first line `// @options: {\"max_output_tokens\": 1000}`.".into());
    }
    if let Some(n) = source.lines().skip(1).position(|l| l.trim_start().starts_with(OPTIONS)) {
        return Err(format!("The {OPTIONS} line must be the first line of the input; found one on line {}", n + 2));
    }
    let (first, code) = source.split_once('\n').unwrap_or((source, ""));
    let Some(line) = first.trim().strip_prefix(OPTIONS) else { return Ok((source, options)) };
    if code.trim().is_empty() {
        return Err("The @options line must be followed by JavaScript source on subsequent lines".into());
    }
    let wrong = |why: &str| format!("@options must be a JSON object with supported fields `max_output_tokens` and `timeout_ms`: {why}");
    let fields: serde_json::Map<String, Value> = serde_json::from_str(line.trim()).map_err(|e| wrong(&e.to_string()))?;
    for (k, v) in fields {
        match (k.as_str(), v.as_u64()) {
            ("max_output_tokens", Some(n)) => options.max_tokens = n.min(1_000_000) as usize,
            ("timeout_ms", Some(n @ 1..=2_147_483_647)) => options.timeout = Some(Duration::from_millis(n)),
            _ => return Err(wrong(&format!("got `{k}: {v}`"))),
        }
    }
    Ok((code, options))
}

/// Runs a script. Blocks until it ends, fails, times out or is cancelled.
pub fn run(source: &str, kit: &Kit, store: &mut Store, execute: Execute, cancel: &Cancel) -> ToolOutput {
    let started = Instant::now();
    let (code, options) = match parse(source) {
        Ok(p) => p,
        Err(e) => return ToolOutput::err(e),
    };
    let state = Rc::new(RefCell::new(State { store: store.clone(), ..Default::default() }));
    let cancel = cancel.child();
    let deadline = options.timeout.map(|t| started + t);
    let failure = evaluate(code, kit, &state, execute, &cancel, deadline).err();
    cancel.cancel(); // calls the script did not wait for
    let mut state = state.borrow_mut();
    let done = state.done.take();
    let error = failure.or(match &done {
        Some((true, _)) => None,
        Some((false, m)) => Some(m.clone().unwrap_or_default()),
        None => Some("Script sandbox failed: the script did not finish".into()),
    });
    if error.is_none() {
        store.clone_from(&state.store);
        if let Some((_, Some(value))) = done {
            state.items.push(Item::Text(value));
        }
    }
    report(&state, error, &options, started.elapsed())
}

fn report(state: &State, error: Option<String>, options: &Options, time: Duration) -> ToolOutput {
    let mut out = ToolOutput { is_error: error.is_some(), ..Default::default() };
    let total = state.items.iter().filter(|i| matches!(i, Item::Text(_))).count();
    let (mut parts, mut console, mut n) = (Vec::new(), Vec::new(), 0);
    for item in &state.items {
        match item {
            Item::Text(t) if total > 1 => {
                n += 1;
                parts.push(format!("==> text {n}/{total} <==\n{t}"));
            }
            Item::Text(t) => parts.push(t.clone()),
            Item::Console(t) => console.push(t.as_str()),
            Item::Image(..) => {}
        }
    }
    if !console.is_empty() {
        parts.push(format!("<console_output>\n{}\n</console_output>", console.join("\n")));
    }
    if let Some(e) = &error {
        let calls: Vec<String> = state.log.iter().map(|(name, status)| format!("{name} ({status})")).collect();
        let made = if calls.is_empty() {
            "No tool calls were made.".into()
        } else {
            format!("Tool calls made before the failure (they are not undone): {}", calls.join(", "))
        };
        parts.push(format!("Script error:\n{e}\n\n{made}"));
    }
    let mut text = shorten(parts.join("\n"), options.max_tokens * 4);
    for item in &state.items {
        let Item::Image(mime, data) = item else { continue };
        if out.images.iter().any(|i| i.1 == *data) {
            continue;
        }
        text.push_str(&format!("\n{}", save_image(mime, data)));
        out.images.push(((*mime).into(), data.clone()));
    }
    let header = if error.is_some() { "Script failed" } else { "Script completed" };
    out.text = format!("{header}\nWall time {:.1} seconds\nOutput:\n{text}", time.as_secs_f64());
    out
}

/// Keeps the start and end of a long output, and all of it in a file.
fn shorten(text: String, budget: usize) -> String {
    if text.len() <= budget {
        return text;
    }
    let at = |mut i: usize| {
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (head, tail) = (at(budget / 2), at(text.len() - budget / 2));
    let saved = platform::temp_file("codepal-codemode", "txt").and_then(|(mut f, path)| f.write_all(text.as_bytes()).map(|()| path));
    let note = match saved {
        Ok(path) => format!("[Full output: {} (read with offset/limit)]", path.display()),
        Err(e) => format!("[Could not save the full output: {e}]"),
    };
    format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: {}\n\n{}…{} tokens truncated…{}\n\n{note}",
        text.len().div_ceil(4),
        text.lines().count(),
        &text[..head],
        (tail - head).div_ceil(4),
        &text[tail..]
    )
}

/// The model sees the picture but can't write it anywhere; the file lets it copy or move it.
fn save_image(mime: &str, data: &str) -> String {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default();
    let kind = format!("{mime}, {}", format_size(bytes.len()));
    let extension = mime.trim_start_matches("image/").replace("jpeg", "jpg");
    match platform::temp_file("codepal-codemode", &extension).and_then(|(mut f, path)| f.write_all(&bytes).map(|()| path)) {
        Ok(path) => format!("[Image saved to {} ({kind})]", path.display()),
        Err(e) => format!("[Image ({kind}) could not be saved: {e}]"),
    }
}

fn evaluate(
    code: &str,
    kit: &Kit,
    state: &Rc<RefCell<State>>,
    execute: Execute,
    cancel: &Cancel,
    deadline: Option<Instant>,
) -> Result<(), String> {
    let sandbox = |e: rquickjs::Error| format!("Script sandbox failed: {e}");
    let runtime = Runtime::new().map_err(sandbox)?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(STACK);
    let stop = {
        let cancel = cancel.clone();
        move || cancel.is_cancelled() || deadline.is_some_and(|d| Instant::now() > d)
    };
    let (s, state_) = (stop.clone(), state.clone());
    runtime.set_interrupt_handler(Some(Box::new(move || s() || state_.try_borrow().is_ok_and(|s| s.overflow))));
    let context = Context::full(&runtime).map_err(sandbox)?;
    let why = || {
        if state.borrow().overflow {
            Some(format!(
                "Script failed: its output passed {MAX_OUTPUT} characters or {MAX_ITEMS} items. Write large data to a file with a tool instead."
            ))
        } else if cancel.is_cancelled() {
            Some("Script aborted: Interrupted by the user".to_owned())
        } else if deadline.is_some_and(|d| Instant::now() > d) {
            Some("Script timed out: the script's `timeout_ms` passed".to_owned())
        } else {
            None
        }
    };

    let settle = context.with(|ctx| start(&ctx, code, kit, state).catch(&ctx).map_err(|e| why().unwrap_or_else(|| thrown(e))))?;
    let (tx, rx) = mpsc::channel::<(u32, usize, Result<Value, String>)>();
    let mut running = 0usize;
    std::thread::scope(|scope| {
        let result = loop {
            // Promise callbacks run here, and may make more calls.
            while !stop() && context.with(|ctx| ctx.drain_jobs()).is_err() {}
            if let Some(e) = why() {
                break Err(e);
            }
            if state.borrow().done.is_some() {
                break Ok(());
            }
            while running < PARALLEL {
                let Some(call) = state.borrow_mut().calls.pop_front() else { break };
                let entry = {
                    let mut s = state.borrow_mut();
                    s.log.push((call.name.clone(), "cancelled"));
                    s.log.len() - 1
                };
                let (tx, cancel) = (tx.clone(), cancel.clone());
                scope.spawn(move || {
                    let work = std::panic::AssertUnwindSafe(|| execute(&call.name, call.args, &cancel));
                    let result = std::panic::catch_unwind(work).unwrap_or_else(|_| Err("The tool hit an internal error".into()));
                    let _ = tx.send((call.id, entry, result));
                });
                running += 1;
            }
            if running == 0 {
                break Err(
                    "Script failed: it waits for a promise that can never settle (no tool call is pending, and there are no timers)".into(),
                );
            }
            let Ok((id, entry, result)) = rx.recv_timeout(Duration::from_millis(20)) else { continue };
            running -= 1;
            state.borrow_mut().log[entry].1 = if result.is_ok() { "ok" } else { "error" };
            let settled = context.with(|ctx| {
                let settle = settle.clone().restore(&ctx)?;
                let (ok, text) = result.map_or_else(|e| (false, e), |v| (true, v.to_string()));
                settle.call::<_, ()>((id, ok, text))
            });
            if let Err(e) = settled {
                break Err(why().unwrap_or_else(|| sandbox(e)));
            }
        };
        cancel.cancel(); // the scope waits for its threads
        result
    })
}

fn thrown(error: CaughtError) -> String {
    match error {
        CaughtError::Exception(e) => {
            let name: String = e.get("name").unwrap_or_else(|_| "Error".into());
            format!("{name}: {}\n{}", e.message().unwrap_or_default(), e.stack().unwrap_or_default()).trim().to_owned()
        }
        other => other.to_string(),
    }
}

type Settle = Persistent<Function<'static>>;

fn start<'js>(ctx: &Ctx<'js>, code: &str, kit: &Kit, state: &Rc<RefCell<State>>) -> rquickjs::Result<Settle> {
    let prelude: Function = ctx.eval(include_str!("prelude.js"))?;
    let samples: Vec<Value> = kit
        .tools
        .iter()
        .map(|t| json!({ "name": declare::identifier(&t.name), "raw": t.name, "description": declare::sample(&t.name, &t.description, &t.schema, &t.output) }))
        .collect();
    let names: BTreeMap<String, String> = kit.tools.iter().map(|t| (declare::identifier(&t.name), t.name.clone())).collect();

    let host = Object::new(ctx.clone())?;
    let s = state.clone();
    host.set(
        "call",
        Function::new(ctx.clone(), move |id: u32, _kind: String, name: String, args: String| {
            let name = names.get(&name).cloned().unwrap_or(name);
            let args = serde_json::from_str(&args).unwrap_or_default();
            s.borrow_mut().calls.push_back(Call { id, name, args });
        })?,
    )?;
    let s = state.clone();
    host.set(
        "out",
        Function::new(ctx.clone(), move |kind: String, text: String| -> Option<String> {
            let mut s = s.borrow_mut();
            s.size += text.len();
            s.overflow |= s.size > MAX_OUTPUT || s.items.len() >= MAX_ITEMS;
            if s.overflow {
                return None;
            }
            let item = match kind.as_str() {
                "text" => Item::Text(text),
                "console" => Item::Console(text),
                _ => {
                    let bytes = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok();
                    let Some(mime) = bytes.as_deref().and_then(image_mime) else {
                        return Some("image() accepts base64 PNG, JPEG, GIF and WebP images".into());
                    };
                    if bytes.is_some_and(|b| b.len() > MAX_IMAGE_BYTES) {
                        return Some(format!("image(): larger than {}", format_size(MAX_IMAGE_BYTES)));
                    }
                    Item::Image(mime, text.trim().to_owned())
                }
            };
            s.items.push(item);
            None
        })?,
    )?;
    let s = state.clone();
    host.set(
        "store",
        Function::new(ctx.clone(), move |key: String, value: Option<String>| -> Option<String> {
            let store = &mut s.borrow_mut().store;
            let Some(value) = value else {
                store.remove(&key);
                return None;
            };
            if value.len() > MAX_VALUE {
                return Some(format!("store(): the value is larger than {MAX_VALUE} characters of JSON"));
            }
            let others: usize = store.iter().filter(|(k, _)| **k != key).map(|(k, v)| k.len() + v.len()).sum();
            if others + key.len() + value.len() > MAX_STORE {
                return Some(format!("store(): all values together are larger than {MAX_STORE} characters of JSON"));
            }
            store.insert(key, value);
            None
        })?,
    )?;
    let s = state.clone();
    host.set("done", Function::new(ctx.clone(), move |ok: bool, text: Option<String>| s.borrow_mut().done = Some((ok, text)))?)?;

    let namespaces: Vec<(String, Value)> = kit
        .namespaces
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let tools: Vec<String> = kit.tools.iter().filter(|t| t.namespace == Some(i)).map(|t| declare::identifier(&t.name)).collect();
            let mut v = json!({ "name": n.name, "tools": tools });
            for (k, text) in [("description", &n.description), ("instructions", &n.instructions)] {
                if !text.is_empty() {
                    v[k] = text.as_str().into();
                }
            }
            (n.name.clone(), v)
        })
        .collect();
    // Named with or without the "mcp__", and with "-" or "_".
    let same = |a: &str, b: &str| {
        let plain = |s: &str| declare::identifier(s.strip_prefix("mcp__").unwrap_or(s));
        plain(a) == plain(b)
    };
    let documents: Vec<(Option<String>, search::Document, Value)> = kit
        .tools
        .iter()
        .zip(&samples)
        .map(|(t, sample)| {
            let ns = t.namespace.and_then(|i| kit.namespaces.get(i));
            let mut text = format!("{} ", t.description);
            search::schema_text(&t.schema, &mut text);
            let namespace = ns.map(|n| format!("{} {} {}", n.name, n.description, n.instructions)).unwrap_or_default();
            let entry = json!({ "name": sample["name"], "description": sample["description"] });
            (ns.map(|n| n.name.clone()), search::Document { name: t.name.clone(), text, namespace }, entry)
        })
        .collect();
    host.set(
        "search",
        Function::new(ctx.clone(), move |query: String, limit: f64, namespace: Option<String>| -> String {
            let inside = |ns: &Option<String>| namespace.as_deref().is_none_or(|want| ns.as_deref().is_some_and(|n| same(n, want)));
            let (docs, entries): (Vec<_>, Vec<_>) = documents
                .iter()
                .filter(|d| inside(&d.0))
                .map(|(_, d, e)| (search::Document { name: d.name.clone(), text: d.text.clone(), namespace: d.namespace.clone() }, e))
                .unzip();
            Value::from(search::rank(&query, &docs, limit as usize).into_iter().map(|i| entries[i].clone()).collect::<Vec<_>>()).to_string()
        })?,
    )?;
    host.set(
        "namespace",
        Function::new(ctx.clone(), move |name: String| -> String {
            namespaces.iter().find(|(n, _)| same(n, &name)).map_or(Value::Null, |n| n.1.clone()).to_string()
        })?,
    )?;

    let tools: Js = ctx.json_parse(Value::from(samples).to_string())?;
    let entries: Vec<Vec<String>> = state.borrow().store.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect();
    let stored: Js = ctx.eval::<Function, _>("(entries) => new Map(entries)")?.call((entries,))?;
    let api: Object = prelude.call((host, tools, stored))?;
    // The newline ends a comment on the script's last line.
    let script: Function = ctx.eval(format!("(async () => {{{code}\n}})"))?;
    api.get::<_, Function>("run")?.call::<_, ()>((script,))?;
    Ok(Persistent::save(ctx, api.get::<_, Function>("settle")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kit() -> Kit {
        let tool = |name: &str, about: &str, namespace| Tool {
            name: name.into(),
            description: about.into(),
            schema: json!({"type": "object", "properties": {"n": {"type": "number"}}}),
            output: "string".into(),
            namespace,
        };
        Kit {
            tools: vec![tool("slow", "Waits", None), tool("mcp__my_srv__add", "Adds numbers", Some(0))],
            namespaces: vec![Namespace { name: "mcp__my_srv".into(), description: "Sums".into(), instructions: String::new() }],
        }
    }

    fn execute(name: &str, args: Value, cancel: &Cancel) -> Result<Value, String> {
        let until = Instant::now() + Duration::from_millis(args["ms"].as_u64().unwrap_or(0));
        while Instant::now() < until {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if args["fail"] == true { Err(format!("{name} failed")) } else { Ok(json!({ "name": name, "args": args })) }
    }

    fn script(code: &str) -> ToolOutput {
        run(code, &kit(), &mut Store::new(), &execute, &Cancel::default())
    }

    fn output(code: &str) -> String {
        let out = script(code);
        assert!(!out.is_error, "{}", out.text);
        out.text.split_once("Output:\n").unwrap().1.to_owned()
    }

    #[test]
    fn values_and_console() {
        assert_eq!(output("return 1 + 1"), "2");
        assert_eq!(output("return {a: 'é'} // note"), r#"{"a":"é"}"#);
        assert_eq!(
            output("text('a'); console.log('x', {b: 1}); return 'c'"),
            "==> text 1/2 <==\na\n==> text 2/2 <==\nc\n<console_output>\nx {\"b\":1}\n</console_output>"
        );
        assert_eq!(output("text('a'); exit(); text('b')"), "a");
        assert_eq!(output("// @options: {\"timeout_ms\": 5000}\nreturn 3"), "3");
    }

    #[test]
    fn calls_run_in_parallel_and_can_fail() {
        let started = Instant::now();
        let text = output("const r = await Promise.all([1,2,3,4,5].map(n => tools.slow({n, ms: 300}))); return r.map(x => x.args.n)");
        assert_eq!(text, "[1,2,3,4,5]");
        assert!(started.elapsed() < Duration::from_millis(1200), "{:?}", started.elapsed());
        assert_eq!(output("try { await tools.slow({fail: true}) } catch (e) { return e.message }"), "slow failed");
        assert_eq!(output("return (await tools.mcp__my_srv__add({n: 1})).name"), "mcp__my_srv__add");
        assert_eq!(output("const all = await Promise.all(Array.from({length: 50}, (_, n) => tools.slow({n}))); return all.length"), "50");
        let started = Instant::now();
        assert_eq!(output("tools.slow({ms: 20000}); return 'left it'"), "left it");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn discovery() {
        assert_eq!(output("return (await searchTools('add number')).map(t => t.name)"), r#"["mcp__my_srv__add"]"#);
        assert_eq!(output("return (await searchTools('waits', {namespace: 'my-srv'})).length"), "0");
        assert_eq!(
            output("return await describeNamespace('my-srv')"),
            r#"{"name":"mcp__my_srv","tools":["mcp__my_srv__add"],"description":"Sums"}"#
        );
        assert_eq!(output("return typeof await describeNamespace('nope')"), "undefined");
        assert!(output("return await describeTool('slow')").contains("slow(args: { n?: number; }): Promise<string>;"));
        assert_eq!(output("return ALL_TOOLS.length"), "2");
    }

    #[test]
    fn failures() {
        let failed = |code: &str, with: &str| {
            let out = script(code);
            assert!(out.is_error && out.text.contains(with), "{code}: {}", out.text);
        };
        failed("text('kept'); await tools.slow({}); null.x", "kept\nScript error:\nTypeError");
        failed("await tools.slow({}); throw new Error('no')", "(they are not undone): slow (ok)");
        failed("return (", "SyntaxError");
        failed("await new Promise(() => {})", "never settle");
        failed("await tools.nope()", "not a function");
        failed("// @options: {\"timeout_ms\": 100}\nwhile (true) {}", "timed out");
        failed("// @options: {\"timeout_ms\": 100}\nawait tools.slow({ms: 20000})", "timed out");
        failed("// @options: {\"timeout_ms\": 100}\nwhile (true) await 0", "timed out");
        failed("const a = []; while (true) a.push('x'.repeat(1e6) + a.length)", "memory");
        failed("while (true) text('x'.repeat(1e6))", "its output passed");
        failed("  ", "non-empty");
        failed("1\n// @options: {}", "first line");
        failed("// @options: {\"x\": 1}\n1", "supported fields");
        // Nothing of the computer is reachable.
        assert_eq!(
            output("return [typeof require, typeof process, typeof fetch, typeof std, typeof os, typeof setTimeout].join()"),
            ["undefined"; 6].join(",")
        );
    }

    #[test]
    fn store_survives_only_success() {
        let mut store = Store::new();
        let mut run = |code: &str| run(code, &kit(), &mut store, &execute, &Cancel::default()).text;
        run("store('a', {n: 1}); store('b', 2)");
        assert!(run("store('b', undefined); return [load('a').n, load('b') ?? null]").ends_with("[1,null]"));
        run("store('a', 9); throw 1");
        assert!(run("return load('a').n").ends_with('1'));
        assert!(run("store('big', 'x'.repeat(300000))").contains("larger than"));
    }

    #[test]
    fn long_output_and_images() {
        let out = output("// @options: {\"max_output_tokens\": 100}\nreturn 'ä'.repeat(5000)");
        let path = out.split("[Full output: ").nth(1).unwrap().split(" (read").next().unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap().chars().count(), 5000);
        std::fs::remove_file(path).unwrap();
        let png = base64::engine::general_purpose::STANDARD.encode([0x89, b'P', b'N', b'G', 1, 2, 3]);
        let out = script(&format!("image('data:image/png;base64,{png}'); image({{type: 'image', data: '{png}'}})"));
        assert_eq!(out.images, [("image/png".to_owned(), png)]);
        let path = out.text.split("saved to ").nth(1).unwrap().split(" (").next().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(script("image('data:image/png;base64,AAAA')").text.contains("accepts base64 PNG"));
    }

    #[test]
    fn cancelling() {
        let cancel = Cancel::default();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.cancel();
        });
        let started = Instant::now();
        let out = run("await tools.slow({ms: 20000})", &kit(), &mut Store::new(), &execute, &cancel);
        assert!(out.text.contains("Script aborted") && started.elapsed() < Duration::from_secs(2), "{}", out.text);
    }
}
