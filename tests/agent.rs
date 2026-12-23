//! The agent loop against a scripted gateway.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use codepal::agent::{Event, Session, WhileBusy};
use common::*;
use serde_json::json;

struct Setup {
    dir: tempfile::TempDir,
    gateway: MockGateway,
    host: Arc<Recorder>,
    session: Session,
}

fn setup_with(answers: Vec<Answer>, host: Recorder, window: u64) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let gateway = MockGateway::new(answers);
    let host = Arc::new(host);
    let session = session(&gateway, dir.path(), dir.path().join("none.json"), &host, window);
    Setup { dir, gateway, host, session }
}

fn setup(answers: Vec<Answer>) -> Setup {
    setup_with(answers, Recorder::default(), 200_000)
}

fn go(s: &Setup) {
    assert!(!s.session.send("Go.".into(), vec![], WhileBusy::Steer));
}

#[test]
fn tools_run_through_the_gate_and_results_go_back() {
    let s = setup(vec![
        calls(&[
            ("write", json!({"path": "note.txt", "content": "hello\n"})),
            ("bash", json!({"command": "echo blocked > blocked.txt"})),
            ("read", json!({"path": "note.txt"})),
        ]),
        calls(&[("edit", json!({"path": "note.txt", "edits": [{"oldText": "hello", "newText": "bye"}]})), ("nope", json!({}))]),
        text("all done"),
    ]);
    go(&s);
    s.host.settled(1);

    assert_eq!(std::fs::read_to_string(s.dir.path().join("note.txt")).unwrap(), "bye\n");
    assert!(!s.dir.path().join("blocked.txt").exists(), "a denied command must not run");
    assert_eq!((s.host.asked("write"), s.host.asked("bash"), s.host.asked("edit"), s.host.asked("read")), (1, 1, 1, 0));
    let ends = s.host.ends();
    let errors: Vec<_> = ends.iter().map(|e| (e.0.as_str(), e.1)).collect();
    assert_eq!(errors, [("write", false), ("bash", true), ("read", false), ("edit", false), ("nope", true)]);

    let events = s.host.events.lock().unwrap();
    let change = events.iter().find_map(|e| match e {
        Event::ToolEnd { name, file: Some(f), .. } if name == "edit" => Some(f.clone()),
        _ => None,
    });
    let change = change.unwrap();
    assert_eq!((change.before.as_deref(), change.after.as_deref(), change.line), (Some("hello\n"), Some("bye\n"), Some(1)));
    assert!(events.contains(&Event::TextEnd("all done".into())));
    assert_eq!(events.last(), Some(&Event::Settled { aborted: false }));

    // What the gateway saw.
    let requests = s.gateway.requests.lock().unwrap();
    assert!(requests[0].0[0].starts_with("POST /v1/messages "));
    assert!(requests[0].0.iter().any(|h| h.eq_ignore_ascii_case("x-api-key: sk-test")));
    let second = &requests[1].1["messages"];
    assert_eq!(second[1]["content"][0], json!({"type": "thinking", "thinking": "hm", "signature": "sig"}), "thinking is replayed verbatim");
    let results = second[2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(
        (&results[1]["tool_use_id"], &results[1]["is_error"], &results[1]["content"][0]["text"]),
        (&json!("call-2"), &json!(true), &json!("Denied by test"))
    );
    assert_eq!(results[2]["content"][0]["text"], "hello\n");
}

#[test]
fn passing_failures_are_retried_and_lasting_ones_are_not() {
    let s = setup(vec![Answer::Status(529, "Overloaded"), Answer::Drop(text_events("half", 1)[..3].to_vec()), text("ok")]);
    go(&s);
    s.host.settled(1);
    {
        let events = s.host.events.lock().unwrap();
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Notice(m) if m.starts_with("Retrying"))).count(), 2);
        assert!(events.contains(&Event::TextEnd("ok".into())));
        assert!(!events.iter().any(|e| matches!(e, Event::Error(_))));
    }
    let s = setup(vec![Answer::Status(401, "Invalid proxy server token passed"), text("never")]);
    go(&s);
    s.host.settled(1);
    assert_eq!(s.gateway.bodies().len(), 1);
    assert!(s.host.events.lock().unwrap().contains(&Event::Error("401 Invalid proxy server token passed".into())));
}

#[test]
fn stopping_a_stream_returns_at_once_and_the_conversation_goes_on() {
    let s = setup(vec![Answer::Hang(text_events("partial words", 1)[..4].to_vec()), text("fine")]);
    go(&s);
    s.host.wait("text", |e| e.iter().filter(|e| matches!(e, Event::TextDelta(_))).count() == 2);
    let t = Instant::now();
    s.session.abort();
    s.host.settled(1);
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(s.host.events.lock().unwrap().last(), Some(&Event::Settled { aborted: true }));
    go(&s);
    s.host.settled(2);
    let m = &s.gateway.bodies()[1]["messages"];
    assert_eq!((m[1]["content"][0]["text"].as_str(), m[2]["role"].as_str()), (Some("partial words"), Some("user")));
}

#[test]
fn stopping_at_an_approval_answers_every_call() {
    let list = [("bash", json!({"command": "touch a"})), ("bash", json!({"command": "touch b"}))];
    let s = setup_with(vec![calls(&list), text("fine")], Recorder { silent: true, ..Default::default() }, 200_000);
    go(&s);
    let until = Instant::now() + Duration::from_secs(10);
    while s.host.asked("bash") == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    s.session.abort();
    s.host.settled(1);
    assert_eq!(s.host.asked("bash"), 1, "the second call is not asked about");
    assert!(!s.dir.path().join("a").exists() && !s.dir.path().join("b").exists());
    go(&s);
    s.host.settled(2);
    let content = s.gateway.bodies()[1]["messages"][2]["content"].as_array().unwrap().clone();
    let kinds: Vec<_> = content.iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["tool_result", "tool_result", "text"]);
}

#[test]
fn queued_messages_arrive_at_the_right_time() {
    let s = setup(vec![calls(&[("bash", json!({"command": "sleep 0.5"}))]), text("steered"), text("followed")]);
    go(&s);
    s.host.wait("the tool", |e| e.iter().any(|e| matches!(e, Event::ToolStart { .. })));
    assert!(s.session.send("later".into(), vec![], WhileBusy::FollowUp));
    assert!(s.session.send("now".into(), vec![("image/png".into(), "AAAA".into())], WhileBusy::Steer));
    s.host.settled(1);
    let b = s.gateway.bodies();
    assert_eq!(b.len(), 3);
    let steer = b[1]["messages"][2]["content"].as_array().unwrap();
    assert_eq!(
        (steer[0]["type"].as_str(), steer[1]["text"].as_str(), steer[2]["type"].as_str()),
        (Some("tool_result"), Some("now"), Some("image"))
    );
    assert_eq!(b[2]["messages"][4]["content"][0]["text"], "later");
    assert!(!s.session.is_busy());
}

#[test]
fn cut_off_arguments_are_reported_to_the_model() {
    let mut events = text_events("", 1)[..1].to_vec();
    events.extend([
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "x", "name": "write", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"path\": \"a.txt\", \"content\": \"abc"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
    ]);
    let s = setup(vec![Answer::Sse(events), text("ok")]);
    go(&s);
    s.host.settled(1);
    assert_eq!(s.host.asked("write"), 0);
    assert!(!s.dir.path().join("a.txt").exists());
    assert!(s.host.ends()[0].2.contains("cut off"));
}

#[test]
fn a_long_conversation_is_compacted() {
    // Window 36k: replies that report 10k tokens in use leave less than the reserve (32k).
    let long = "word ".repeat(9000);
    let s = setup_with(
        vec![Answer::Sse(text_events(&long, 100)), Answer::Sse(text_events("two", 10_000)), text("THE SUMMARY"), text("three")],
        Recorder::default(),
        36_000,
    );
    for n in 1..=3 {
        go(&s);
        s.host.settled(n);
    }
    let b = s.gateway.bodies();
    assert_eq!(b.len(), 4);
    assert!(b[2]["messages"][0]["content"][0]["text"].as_str().unwrap().contains("[Assistant]: word word"));
    let last = b[3]["messages"].to_string();
    assert!(last.contains("THE SUMMARY") && !last.contains("word word"));
}

#[test]
fn overflow_compacts_and_tries_again() {
    let long = "word ".repeat(9000);
    let s =
        setup(vec![Answer::Sse(text_events(&long, 100)), Answer::Status(400, "prompt is too long: 1 > 0"), text("SUM"), text("recovered")]);
    go(&s);
    s.host.settled(1);
    s.session.send("x ".repeat(90_000), vec![], WhileBusy::Steer);
    s.host.settled(2);
    let events = s.host.events.lock().unwrap();
    assert!(events.contains(&Event::TextEnd("recovered".into())), "{:?}", events.iter().rev().take(5).collect::<Vec<_>>());
}

#[cfg(unix)] // links need rights on Windows
#[test]
fn reading_outside_the_folder_asks() {
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("id_key");
    std::fs::write(&secret, "secret").unwrap();
    let s = setup(vec![
        calls(&[("read", json!({"path": secret})), ("read", json!({"path": "link"})), ("read", json!({"path": "in.txt"}))]),
        text("done"),
    ]);
    std::fs::write(s.dir.path().join("in.txt"), "fine").unwrap();
    std::os::unix::fs::symlink(&secret, s.dir.path().join("link")).unwrap();
    go(&s);
    s.host.settled(1);
    assert_eq!(s.host.asked("read"), 2);
}

#[test]
fn a_model_without_vision_gets_no_images() {
    let s = setup(vec![text("ok")]);
    s.session.set_models(vec![codepal::catalog::Model { vision: false, ..model(200_000) }]);
    s.session.send("Look.".into(), vec![("image/png".into(), "AAAA".into())], WhileBusy::Steer);
    s.host.settled(1);
    let body = s.gateway.bodies()[0].to_string();
    assert!(!body.contains("AAAA") && body.contains("cannot see images"));
}

fn skill(dir: &std::path::Path, name: &str) {
    let dir = dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\ndescription: Knows {name}\n---\nThe steps of {name}.\n")).unwrap();
}

#[test]
fn skills_are_listed_read_without_asking_and_expanded() {
    for trust in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        skill(&cwd.join(".pi/skills"), "theirs");
        skill(&dir.path().join("skills"), "mine");
        let file = dir.path().join("skills/mine/SKILL.md");
        let gateway = MockGateway::new(vec![calls(&[("read", json!({"path": file}))]), text("done"), text("done")]);
        let host = Arc::new(Recorder { trust, ..Default::default() });
        let s = session(&gateway, &cwd, dir.path().join("mcp.json"), &host, 200_000);
        s.send("Go.".into(), vec![], WhileBusy::Steer);
        host.settled(1);
        assert_eq!(host.asked("read"), 0, "a skill lies outside the folder but is part of CodePal");
        assert!(host.ends()[0].2.contains("The steps of mine."));
        let system = gateway.bodies()[0]["system"].to_string();
        assert!(system.contains("Knows mine"));
        assert_eq!(system.contains("Knows theirs"), trust, "a project's skills need trust");
        s.send("/skill:mine now".into(), vec![], WhileBusy::Steer);
        host.settled(2);
        let sent = gateway.bodies()[2]["messages"].as_array().unwrap().last().unwrap().to_string();
        assert!(sent.contains("The steps of mine.") && sent.contains("now"), "{sent}");
        s.close();
    }
}

/// The browser itself is tested in tests/browser.rs; this is its place in the session.
#[test]
fn the_browser_asks_by_command_and_shows_the_model_its_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let page = "data:text/html,<title>T</title><button>Go</button>";
    let gateway = MockGateway::new(vec![
        calls(&[
            ("browser", json!({"command": "snapshot"})),
            ("browser", json!({"command": "open", "args": [page]})),
            ("browser", json!({"command": "screenshot"})),
            ("browser", json!({"command": "eval", "args": ["document.title='blocked'"]})),
            ("browser", json!({"command": "eval", "args": ["document.title"]})),
        ]),
        text("done"),
    ]);
    let host = Arc::new(Recorder::default());
    let s = session_with(&gateway, dir.path(), dir.path().join("mcp.json"), &host, 200_000, |c| {
        let mut options = codepal::browser::Options::new(&c.cwd, &dir.path().join("data"));
        options.headed = false;
        c.browser = Some(options);
    });
    s.send("Go.".into(), vec![], WhileBusy::Steer);
    host.settled(1);
    assert_eq!((host.asked("browser open "), host.asked("browser eval "), host.asked("browser")), (1, 2, 3), "looking is free");
    let errors: Vec<bool> = host.ends().iter().map(|e| e.1).collect();
    assert_eq!(errors, [true, false, false, true, false], "{:?}", host.ends());
    assert!(host.ends()[4].2.contains("\"T\""), "the denied script did not run");
    let bodies = gateway.bodies();
    assert!(bodies[0]["tools"].to_string().contains("\"browser\""));
    let shot = &bodies[1]["messages"][2]["content"][2]["content"][1];
    assert_eq!((&shot["type"], &shot["source"]["media_type"]), (&json!("image"), &json!("image/png")));
    s.close();
    assert_eq!(std::fs::read_dir(dir.path().join("data/browser")).unwrap().count(), 0, "closing ends the browser");
}
