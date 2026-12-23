//! Live smoke test against the cloudcode.one gateway.
//!
//!     CLOUDCODE_TOKEN=sk-... cargo run --example smoke [model]
//!
//! One session in a throwaway folder: the model creates a file with the write tool (approved
//! here) and reads it back. Without a token it expects the gateway's 401, which proves that the
//! URL and the headers are right.

use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codepal::agent::gateway::{Gateway, Key, normalize_base};
use codepal::agent::{Cancel, Config, Decision, Event, Host, Session, WhileBusy};
use codepal::catalog;
use serde_json::Value;

struct Terminal(Mutex<Sender<Event>>, Mutex<Vec<String>>);

impl Host for Terminal {
    fn event(&self, event: Event) {
        let _ = self.0.lock().unwrap().send(event);
    }
    fn approve(&self, tool: &str, input: &Value, _: &Cancel) -> Decision {
        println!("  approval? {tool} {input} -> yes");
        self.1.lock().unwrap().push(tool.into());
        Decision::Approve
    }
    fn trust_project(&self, _: &Path, _: &Cancel) -> bool {
        false
    }
    fn download_browser(&self, _: &codepal::agent::Cancel) -> bool {
        false
    }
}

fn main() {
    let token = std::env::var("CLOUDCODE_TOKEN").ok().filter(|t| !t.trim().is_empty());
    let live = token.is_some();
    let model = std::env::args().nth(1).or_else(|| std::env::var("CLOUDCODE_MODEL").ok()).unwrap_or_else(|| "glm-4.7-flash".into());
    let models = catalog::fetch(&catalog::portal_base()).expect("the portal's model list");
    let work = std::env::temp_dir().join(format!("codepal-smoke-{}", std::process::id()));
    std::fs::create_dir(&work).unwrap();
    println!("model {model} · cwd {} · {}", work.display(), if live { "live token" } else { "no token (expecting 401)" });

    let (tx, rx) = channel();
    let host = Arc::new(Terminal(Mutex::new(tx), Mutex::default()));
    let base = std::env::var("CLOUDCODE_BASE_URL").unwrap_or_else(|_| "https://api.cloudcode.one".into());
    let config = Config {
        home: codepal::platform::home(),
        browser: None,
        cwd: work.clone(),
        mcp_config: work.join("none.json"),
        gateway: Gateway::new(&normalize_base(&base), Key::new(Some(token.unwrap_or_else(|| "sk-invalid-smoke-test".into())))),
        models,
        model,
        retry_delay: Duration::from_secs(2),
    };
    let session = Session::new(config, host.clone());
    let prompt = "Use the write tool to create hello.txt containing exactly the line `hi from codepal`, then use the read tool to read it back, then answer DONE.";
    session.send(prompt.into(), vec![], WhileBusy::Steer);

    let (mut errors, mut text, mut usage, mut file) = (Vec::new(), false, false, None);
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())).expect("timed out after 3 minutes") {
            Event::TextEnd(t) if !t.is_empty() => {
                text = true;
                println!("{t}");
            }
            Event::ToolStart { name, args, .. } => println!("  tool {name}({args})"),
            Event::ToolEnd { name, is_error, text, file: f, .. } => {
                println!("  tool {name} done{}: {}", if is_error { " (error)" } else { "" }, text.replace('\n', " "));
                file = f.or(file);
            }
            Event::Usage { tokens, cost } => {
                usage = true;
                println!("  usage ↑{} ↓{} ${cost:.5}", tokens.context() - tokens.output, tokens.output);
            }
            Event::Error(m) => {
                println!("  error: {m}");
                errors.push(m);
            }
            Event::Settled { .. } => break,
            _ => {}
        }
    }
    session.close();
    let written = std::fs::read_to_string(work.join("hello.txt")).unwrap_or_default();
    let checks = if live {
        vec![
            ("streamed text", text),
            ("write went through the approval gate", host.1.lock().unwrap().iter().any(|t| t == "write")),
            ("hello.txt was written", written.trim() == "hi from codepal"),
            ("the change came with its text", file.is_some_and(|f| f.after.is_some())),
            ("usage arrived", usage),
            ("no errors", errors.is_empty()),
        ]
    } else {
        vec![("the gateway answered 401", errors.iter().any(|e| codepal::ui::chat::is_auth_error(e)))]
    };
    let _ = std::fs::remove_dir_all(&work); // made above
    for (what, ok) in &checks {
        println!("{} {what}", if *ok { "✓" } else { "✗" });
    }
    std::process::exit(i32::from(checks.iter().any(|c| !c.1)));
}
