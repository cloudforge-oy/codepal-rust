//! A scripted gateway and a host that records what the app would show.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use codepal::agent::gateway::{Gateway, Key};
use codepal::agent::{Cancel, Config, Decision, Event, Host, Session};
use codepal::catalog::Model;
use serde_json::{Value, json};

pub enum Answer {
    Sse(Vec<Value>),
    /// Sends the events, then keeps the connection open without finishing the message.
    Hang(Vec<Value>),
    /// Sends the events and drops the connection.
    Drop(Vec<Value>),
    Status(u16, &'static str),
}

/// Header lines and the JSON body.
pub type Request = (Vec<String>, Value);

/// How long to wait for something that should happen. Chrome's first start alone has taken 14 s on
/// a slow machine.
pub const SLOW: Duration = Duration::from_secs(60);

pub struct MockGateway {
    pub base: String,
    pub requests: Arc<Mutex<Vec<Request>>>,
}

impl MockGateway {
    /// Answers requests in order; the last answer's end is followed by 500s.
    pub fn new(answers: Vec<Answer>) -> MockGateway {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        std::thread::spawn(move || {
            let mut answers = answers.into_iter();
            for stream in listener.incoming().flatten() {
                let request = read_request(&stream);
                log.lock().unwrap().push(request);
                let answer = answers.next().unwrap_or(Answer::Status(500, "script ended"));
                std::thread::spawn(move || respond(stream, answer));
            }
        });
        MockGateway { base, requests }
    }

    pub fn bodies(&self) -> Vec<Value> {
        self.requests.lock().unwrap().iter().map(|r| r.1.clone()).collect()
    }
}

pub fn read_request(stream: &TcpStream) -> (Vec<String>, Value) {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        head.push(line.trim().to_owned());
    }
    let header = |name: &str| head.iter().find_map(|h| h.to_lowercase().strip_prefix(name).map(|v| v.trim().to_owned()));
    let mut body = Vec::new();
    if let Some(n) = header("content-length:") {
        body.resize(n.parse().unwrap(), 0);
        reader.read_exact(&mut body).unwrap();
    } else if header("transfer-encoding:").is_some() {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size).unwrap();
            let n = usize::from_str_radix(size.trim(), 16).unwrap();
            let mut chunk = vec![0; n + 2];
            reader.read_exact(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }
    (head, serde_json::from_slice(&body).unwrap_or_default())
}

fn respond(mut s: TcpStream, answer: Answer) {
    let sse = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let mut send = |events: Vec<Value>| {
        let _ = s.write_all(sse.as_bytes());
        for e in events {
            let _ = write!(s, "event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or(""));
        }
        let _ = s.flush();
    };
    match answer {
        Answer::Sse(mut events) => {
            events.push(json!({"type": "message_stop"}));
            send(events);
        }
        Answer::Drop(events) => send(events),
        Answer::Hang(events) => {
            send(events);
            std::thread::sleep(Duration::from_secs(20));
        }
        Answer::Status(code, message) => {
            let body = json!({"error": {"message": message}}).to_string();
            let _ = write!(
                s,
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    }
}

fn start(input: u64) -> Value {
    json!({"type": "message_start", "message": {"usage": {"input_tokens": input, "output_tokens": 0}}})
}

pub fn text_events(text: &str, input: u64) -> Vec<Value> {
    let (a, b) = text.split_at(text.len() / 2);
    vec![
        start(input),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": a}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": b}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
    ]
}

pub fn text(t: &str) -> Answer {
    Answer::Sse(text_events(t, 100))
}

/// A reply that thinks (signed), then makes these calls.
pub fn calls(list: &[(&str, Value)]) -> Answer {
    let mut events = vec![
        start(50),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hm"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
        json!({"type": "content_block_stop", "index": 0}),
    ];
    for (i, (name, input)) in list.iter().enumerate() {
        let index = i + 1;
        let args = input.to_string();
        let (a, b) = args.split_at(args.len() / 2);
        events.extend([
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": format!("call-{index}"), "name": name, "input": {}}}),
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": a}}),
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": b}}),
            json!({"type": "content_block_stop", "index": index}),
        ]);
    }
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 9}}));
    Answer::Sse(events)
}

/// Denies calls whose input mentions "blocked"; approves the rest.
#[derive(Default)]
pub struct Recorder {
    pub events: Mutex<Vec<Event>>,
    pub approvals: Mutex<Vec<String>>,
    pub trust: bool,
    /// The answer to "download a browser?", and how often it was asked.
    pub download: bool,
    pub offers: Mutex<usize>,
    /// Never answers; waits for the cancel.
    pub silent: bool,
    pub changed: Condvar,
}

impl Host for Recorder {
    fn event(&self, event: Event) {
        self.events.lock().unwrap().push(event);
        self.changed.notify_all();
    }
    fn approve(&self, tool: &str, input: &Value, cancel: &Cancel) -> Decision {
        self.approvals.lock().unwrap().push(format!("{tool} {input}"));
        self.changed.notify_all();
        while self.silent && !cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        if input.to_string().contains("blocked") { Decision::Deny("Denied by test".into()) } else { Decision::Approve }
    }
    fn trust_project(&self, _: &Path, _: &Cancel) -> bool {
        self.trust
    }
    fn download_browser(&self, _: &Cancel) -> bool {
        *self.offers.lock().unwrap() += 1;
        self.download
    }
}

impl Recorder {
    /// Waits until `f` holds for the events so far.
    pub fn wait(&self, what: &str, f: impl Fn(&[Event]) -> bool) {
        let until = Instant::now() + SLOW;
        let mut events = self.events.lock().unwrap();
        while !f(&events) {
            assert!(Instant::now() < until, "timed out waiting for {what}: {events:#?}");
            events = self.changed.wait_timeout(events, Duration::from_millis(100)).unwrap().0;
        }
    }
    pub fn settled(&self, times: usize) {
        self.wait("settled", |e| e.iter().filter(|e| matches!(e, Event::Settled { .. })).count() >= times);
    }
    pub fn ends(&self) -> Vec<(String, bool, String)> {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { name, is_error, text, .. } => Some((name.clone(), *is_error, text.clone())),
                _ => None,
            })
            .collect()
    }
    pub fn asked(&self, tool: &str) -> usize {
        self.approvals.lock().unwrap().iter().filter(|a| a.starts_with(tool)).count()
    }
}

pub fn model(window: u64) -> Model {
    Model {
        id: "test".into(),
        blurb: None,
        input: 1.0,
        output: 2.0,
        cached_input: None,
        free: false,
        vision: true,
        context_window: Some(window),
    }
}

pub fn session(gateway: &MockGateway, cwd: &Path, mcp: PathBuf, host: &Arc<Recorder>, window: u64) -> Session {
    session_with(gateway, cwd, mcp, host, window, |_| {})
}

pub fn session_with(
    gateway: &MockGateway,
    cwd: &Path,
    mcp: PathBuf,
    host: &Arc<Recorder>,
    window: u64,
    change: impl FnOnce(&mut Config),
) -> Session {
    let mut config = Config {
        cwd: cwd.to_owned(),
        home: mcp.with_file_name("home"),
        mcp_config: mcp,
        browser: None,
        gateway: Gateway::new(&gateway.base, Key::new(Some("sk-test".into()))),
        models: vec![model(window)],
        model: "test".into(),
        retry_delay: Duration::from_millis(20),
    };
    change(&mut config);
    Session::new(config, host.clone())
}
