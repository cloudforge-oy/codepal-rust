//! A real stdio MCP server (examples/echo_mcp.rs) through a session: the counterpart of the
//! Electron app's test/mcp-smoke.ts.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use codepal::agent::{Event, WhileBusy};
use codepal::mcp::config::State;
use common::*;
use serde_json::{Value, json};

fn server(state: &Path, name: &str) -> Value {
    let exe = std::env::current_exe().unwrap();
    let command = exe.ancestors().nth(2).unwrap().join("examples/echo_mcp").with_extension(std::env::consts::EXE_EXTENSION);
    assert!(command.exists(), "{} is built by `cargo test`", command.display());
    json!({ "command": command, "env": { "ECHO_MCP_LOG": state.join(format!("{name}.log")), "ECHO_MCP_PID": state.join(format!("{name}.pid")) } })
}

fn write(path: PathBuf, servers: Value) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, json!({ "mcpServers": servers }).to_string()).unwrap();
    path
}

fn gone(pid_file: &Path) -> bool {
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let pid = pid.trim();
    let running = || {
        if cfg!(windows) {
            let out = std::process::Command::new("tasklist").args(["/NH", "/FI", &format!("PID eq {pid}")]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains(pid)
        } else {
            std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
        }
    };
    let until = Instant::now() + Duration::from_secs(3);
    while running() {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn own_servers() {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, state) = (dir.path().join("project"), dir.path());
    let own = write(
        dir.path().join("mcp.json"),
        json!({
            "echo": server(state, "echo"),
            "broken": { "command": "/no/such/server" },
            "off": { "command": "/no/such/server", "enabled": false },
        }),
    );
    write(cwd.join(".pi/mcp.json"), json!({ "proj": server(state, "proj") }));
    let gateway = MockGateway::new(vec![
        calls(&[
            ("mcp__echo__echo", json!({"text": "hello"})),
            ("mcp__echo__peek", json!({})),
            ("mcp__echo__echo", json!({"text": "blocked"})),
        ]),
        text("done"),
    ]);
    let host = Arc::new(Recorder::default());
    let s = session(&gateway, &cwd, own, &host, 200_000);
    s.wait_for_mcp();
    let (live, errors) = s.mcp_status();
    assert!(errors.is_empty());
    assert_eq!(live.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["echo", "broken"]);
    assert_eq!(live[0].state, State::Connected);
    assert_eq!(live[0].tools.iter().map(|t| (t.name.as_str(), t.read_only)).collect::<Vec<_>>(), [("echo", false), ("peek", true)]);
    assert!(matches!(&live[1].state, State::Failed(m) if m.contains("could not start")));
    host.wait("the notice", |e| {
        e.iter().any(|e| matches!(e, Event::Notice(m) if m.contains("broken: failed") && m.contains("Open MCP servers")))
    });

    s.send("Go.".into(), vec![], WhileBusy::Steer);
    host.settled(1);
    assert_eq!((host.asked("mcp__echo__echo"), host.asked("mcp__echo__peek")), (2, 0));
    let ends = host.ends();
    assert_eq!((ends[0].1, ends[0].2.as_str()), (false, "echo: hello"));
    assert_eq!((ends[1].1, ends[1].2.as_str()), (false, "peek ok, key hidden"));
    assert!(ends[2].1, "the denied call fails");
    let log = std::fs::read_to_string(state.join("echo.log")).unwrap();
    assert!(log.contains("hello") && !log.contains("blocked"), "a denied call never reaches the server");
    assert!(!state.join("proj.pid").exists(), "an untrusted project's server never starts");
    s.close();
    assert!(gone(&state.join("echo.pid")), "closing stops the server");
}

#[test]
fn a_trusted_projects_servers_always_ask() {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, state) = (dir.path().join("project"), dir.path());
    let own = write(dir.path().join("mcp.json"), json!({ "echo": server(state, "own"), "extra": server(state, "extra") }));
    write(cwd.join(".pi/mcp.json"), json!({ "proj": server(state, "proj"), "echo": server(state, "echo"), "extra": { "enabled": false } }));
    let gateway = MockGateway::new(vec![calls(&[("mcp__proj__peek", json!({})), ("mcp__echo__peek", json!({}))]), text("done")]);
    let host = Arc::new(Recorder { trust: true, ..Default::default() });
    let s = session(&gateway, &cwd, own, &host, 200_000);
    s.send("Go.".into(), vec![], WhileBusy::Steer);
    host.settled(1);
    assert_eq!((host.asked("mcp__proj__peek"), host.asked("mcp__echo__peek")), (1, 1));
    assert!(host.ends().iter().all(|e| !e.1 && e.2.starts_with("peek ok")));
    assert!(!state.join("own.pid").exists() && !state.join("extra.pid").exists());
    s.close();
    assert!(gone(&state.join("proj.pid")) && gone(&state.join("echo.pid")));
}

/// By default only scripts reach a server's tools; each of their calls still asks.
#[test]
fn scripts_call_servers_through_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, state) = (dir.path().join("project"), dir.path());
    std::fs::create_dir(&cwd).unwrap();
    let mut direct = server(state, "direct");
    direct["exposure"] = "direct".into();
    direct["toolExposure"] = json!({ "peek": "hidden" });
    let mut echo = server(state, "echo");
    echo["description"] = "Repeats what it hears".into();
    let own = write(dir.path().join("mcp.json"), json!({ "echo": echo, "direct": direct }));
    let code = "const [a, b] = await Promise.all([tools.mcp__echo__echo({text: 'one'}), tools.mcp__echo__peek({})]);
text(a); text(b);
try { await tools.mcp__echo__echo({text: 'blocked'}) } catch (e) { text('refused: ' + e.message) }
await tools.write({path: 'made.txt', content: 'by a script'});
text((await tools.bash({command: 'cat made.txt; exit 3'})).exit_code)";
    let gateway = MockGateway::new(vec![calls(&[("codemode", json!({ "code": code }))]), text("done")]);
    let host = Arc::new(Recorder::default());
    let s = session(&gateway, &cwd, own, &host, 200_000);
    s.send("Go.".into(), vec![], WhileBusy::Steer);
    host.settled(1);

    let request = &gateway.bodies()[0];
    let names: Vec<&str> = request["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["read", "bash", "edit", "write", "mcp__direct__echo", "codemode"]);
    let system = request["system"].to_string();
    assert!(system.contains("mcp__echo (codemode): Repeats what it hears"), "{system}");
    let ends = host.ends();
    let (name, failed, output) = ends.last().unwrap();
    assert_eq!((name.as_str(), *failed), ("codemode", false), "{output}");
    for part in ["echo: one", "peek ok", "refused: Denied by test", "3"] {
        assert!(output.contains(part), "no {part} in {output}");
    }
    let asked = |tool| host.asked(tool);
    assert_eq!((asked("codemode"), asked("mcp__echo__echo"), asked("mcp__echo__peek"), asked("write"), asked("bash")), (0, 2, 0, 1, 1));
    // The file a script writes shows up in the chat and the editor like any other.
    let write = host.events.lock().unwrap().iter().any(|e| matches!(e, Event::ToolEnd { name, file: Some(_), .. } if name == "write"));
    assert!(write);
    assert!(ends.iter().any(|e| e.0 == "bash"), "a script's commands are shown");
    let log = std::fs::read_to_string(state.join("echo.log")).unwrap();
    assert!(log.contains("one") && !log.contains("blocked"));
    s.close();
}

/// Streamable HTTP, from a server that insists on the session id and on the handshake's order.
#[test]
fn an_online_server() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut ready = false;
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (head, body) = read_request(&stream);
            let has = |h: &str| head.iter().any(|l| l.to_lowercase().contains(h));
            let method = body["method"].as_str().unwrap_or("");
            let reply = |result: serde_json::Value| json!({"jsonrpc": "2.0", "id": body["id"], "result": result}).to_string();
            let known = has("mcp-session-id: s1") && has("x-key: k");
            let (status, kind, text) = match method {
                "initialize" => ("200 OK", "application/json", reply(json!({"protocolVersion": "2025-06-18", "capabilities": {}}))),
                "notifications/initialized" if known => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    ready = true;
                    ("202 Accepted", "text/plain", String::new())
                }
                "tools/list" if known && ready => {
                    let list = reply(json!({"tools": [{"name": "add", "inputSchema": {"type": "object"}}]}));
                    ("200 OK", "text/event-stream", format!("event: message\ndata: {list}\n\n"))
                }
                "tools/call" if known => ("200 OK", "application/json", reply(json!({"content": [{"type": "text", "text": "3"}]}))),
                _ => ("400 Bad Request", "text/plain", String::new()),
            };
            use std::io::Write;
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let own = write(dir.path().join("mcp.json"), json!({ "sums": {"url": url, "headers": {"X-Key": "k"}} }));
    let gateway = MockGateway::new(vec![calls(&[("mcp__sums__add", json!({"a": 1}))]), text("done")]);
    let host = Arc::new(Recorder::default());
    let s = session(&gateway, dir.path(), own, &host, 200_000);
    s.wait_for_mcp();
    assert_eq!(s.mcp_status().0[0].state, State::Connected);
    s.send("Go.".into(), vec![], WhileBusy::Steer);
    host.settled(1);
    assert_eq!((host.asked("mcp__sums__add"), host.ends()[0].2.as_str()), (1, "3"));
    s.close();
}
