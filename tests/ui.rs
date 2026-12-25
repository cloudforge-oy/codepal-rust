//! The window, driven headless: real input, the real session, a scripted gateway.

mod common;

use std::time::{Duration, Instant};

use codepal::ui::{self, App, view};
use common::*;
use rune::{Env, Key, KeyEvent, Runtime};
use serde_json::json;

struct Window {
    rt: Runtime<App>,
    dir: tempfile::TempDir,
    gateway: MockGateway,
}

fn window(answers: Vec<Answer>) -> Window {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "one\ntwo\n").unwrap();
    let gateway = MockGateway::new(answers);
    let mut app = App::new(dir.path().join(".data"), Some(dir.path().to_owned()), false);
    app.gateway = gateway.base.clone();
    app.portal = "http://127.0.0.1:9".into(); // nothing listens: no balance, no real network
    app.home = dir.path().join(".home");
    app.set_key(Some("sk-test".into()));
    let mut rt = Runtime::new(app, view::view, (1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.016);
    Window { rt, dir, gateway }
}

impl Window {
    fn wait(&mut self, what: &str, f: impl Fn(&App) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            self.rt.update(|s, tx| {
                ui::poll(s, 0.0, tx);
            });
            self.rt.frame(0.016);
            if f(&self.rt.state) {
                return;
            }
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send(&mut self, text: &str) {
        self.rt.click("composer");
        self.rt.frame(0.016);
        self.rt.paste(text);
        self.rt.frame(0.016);
        self.rt.key(KeyEvent::from(Key::Enter));
        self.rt.frame(0.016);
        assert!(self.rt.state.chat.busy, "Enter sends the message");
    }

    fn press(&mut self, label: &str) {
        self.rt.click_by_role("button", label);
        self.rt.frame(0.016);
    }

    fn shows(&self, label: &str) -> bool {
        self.rt.find_by_role("button", label).is_ok()
    }

    fn file(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(name)).ok()
    }
}

fn edit() -> Answer {
    calls(&[("edit", json!({"path": "note.txt", "edits": [{"oldText": "two", "newText": "2"}]}))])
}

#[test]
fn an_edit_waits_for_yes_then_updates_the_open_file() {
    let mut w = window(vec![edit(), text("done")]);
    let note = codepal::platform::canonicalize(&w.dir.path().join("note.txt")).unwrap();
    w.rt.update(|s, tx| s.open_file(&note, None, tx));
    w.rt.frame(0.016);
    w.send("Change it.");
    w.wait("the approval card", |s| s.chat.entries.iter().any(|e| matches!(e.block, ui::chat::Block::Approval(_))));
    assert_eq!(w.file("note.txt").unwrap(), "one\ntwo\n", "nothing is written before the answer");

    w.press("Review diff");
    assert_eq!(w.rt.state.editor.active().unwrap().title, "note.txt (proposed)");
    w.press("Yes");
    w.wait("the end", |s| !s.chat.busy);
    assert_eq!(w.file("note.txt").unwrap(), "one\n2\n");
    assert_eq!(w.rt.state.editor.text_of(&note), Some("one\n2\n"));
    assert!(w.rt.state.explorer.changed.contains(&note));
    // The open file went along with the message.
    assert!(w.gateway.bodies()[0].to_string().contains("Open file: note.txt"));
}

#[test]
fn no_denies_and_always_stops_asking() {
    let mut w = window(vec![
        edit(),
        text("ok"),
        edit(),
        text("ok"),
        calls(&[("edit", json!({"path": "note.txt", "edits": [{"oldText": "one", "newText": "1"}]}))]),
        text("ok"),
    ]);
    let card = |s: &App| s.chat.busy && matches!(s.chat.entries.last().map(|e| &e.block), Some(ui::chat::Block::Approval(_)));
    w.send("First.");
    w.wait("a card", card);
    w.press("No");
    w.wait("the end", |s| !s.chat.busy);
    assert_eq!(w.file("note.txt").unwrap(), "one\ntwo\n");

    w.send("Second.");
    w.wait("a card", card);
    w.press("Yes, don’t ask again for edit");
    w.wait("the end", |s| !s.chat.busy);
    assert_eq!(w.file("note.txt").unwrap(), "one\n2\n");

    w.send("Third.");
    w.wait("the end", |s| !s.chat.busy);
    assert_eq!(w.file("note.txt").unwrap(), "1\n2\n", "no third question");
}

#[test]
fn a_new_conversation_cancels_the_waiting_question() {
    let mut w = window(vec![edit(), text("ok")]);
    w.send("Change it.");
    w.wait("a card", |s| s.chat.entries.len() > 1);
    w.press("New conversation");
    std::thread::sleep(Duration::from_millis(300));
    w.wait("an empty chat", |s| s.chat.entries.is_empty() && !s.chat.busy);
    assert_eq!(w.file("note.txt").unwrap(), "one\ntwo\n");
}

#[test]
fn a_rejected_key_shows_the_banner() {
    let mut w = window(vec![Answer::Status(401, "Authentication Error, invalid key")]);
    w.send("Hello.");
    w.wait("the error", |s| s.connect.rejected && !s.chat.busy);
    w.rt.click("banner");
    w.rt.frame(0.016);
    assert!(w.rt.state.connect.open);
    assert!(w.shows("Reconnect with cloudcode.one"));
}

#[test]
fn typing_edits_the_file_and_ctrl_s_saves_it() {
    let mut w = window(vec![]);
    let note = codepal::platform::canonicalize(&w.dir.path().join("note.txt")).unwrap();
    w.rt.update(|s, tx| s.open_file(&note, Some(2), tx));
    for _ in 0..3 {
        w.rt.frame(0.016);
    }
    w.rt.paste("zero ");
    w.rt.frame(0.016);
    assert!(w.rt.state.editor.any_dirty());
    assert_eq!(w.file("note.txt").unwrap(), "one\ntwo\n");
    let ctrl = |c| KeyEvent::from(Key::Command(c));
    w.rt.update(|s, tx| assert!(ui::on_key(s, &ctrl('w'), tx)));
    w.rt.frame(0.016);
    assert!(w.rt.state.confirm.is_some(), "closing asks first");
    w.press("Cancel");
    w.rt.update(|s, tx| assert!(ui::on_key(s, &ctrl('s'), tx)));
    assert_eq!(w.file("note.txt").unwrap(), "one\nzero two\n");
    assert!(!w.rt.state.editor.any_dirty());
}

#[test]
fn codepals_own_files_are_never_context() {
    // The data folder is inside the open folder here, as it is when that is the home folder.
    let mut w = window(vec![]);
    let file = w.rt.state.mcp_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}").unwrap();
    let file = codepal::platform::canonicalize(&file).unwrap();
    w.rt.update(|s, tx| s.open_file(&file, None, tx));
    assert!(w.rt.state.editor.active().is_some() && w.rt.state.context().is_none());
}

#[test]
fn a_recording_opens_as_a_tab_that_can_go_along() {
    let mut w = window(vec![]);
    let root = w.rt.state.root.clone();
    let mut options = codepal::browser::Options::new(&root, &w.rt.state.data);
    options.headed = false;
    w.rt.state.browser = Some(options);
    w.rt.frame(0.016);
    w.press("Record your clicks in the browser as Playwright code");
    w.wait("the browser", |s| s.chat.recording == ui::chat::Recorder::On);
    w.press("Stop recording");
    w.wait("the recording", |s| s.chat.recording == ui::chat::Recorder::Off);
    let tab = w.rt.state.editor.active().expect("a tab with the recording");
    assert_eq!(tab.title, "recording-1.spec.ts");
    let ui::editor::Kind::Text(edit) = &tab.kind else { panic!("not a text tab") };
    assert!(edit.text.starts_with("import { test, expect } from \"@playwright/test\";"), "{}", edit.text);
    let context = w.rt.state.context().unwrap();
    assert_eq!(context.file, "recording-1.spec.ts (not saved)");
    // Neither typing nor saving changes anything.
    let before = edit.text.clone();
    w.rt.click(ui::editor::KEY);
    w.rt.frame(0.016);
    w.rt.paste("zzz");
    w.rt.frame(0.016);
    w.rt.update(|s, tx| assert!(ui::on_key(s, &KeyEvent::from(Key::Command('s')), tx)));
    let ui::editor::Kind::Text(edit) = &w.rt.state.editor.active().unwrap().kind else { panic!() };
    assert_eq!(edit.text, before);
    assert!(!w.rt.state.editor.any_dirty() && w.file("recording-1.spec.ts").is_none());
    w.press("New conversation");
}

#[test]
fn without_a_browser_the_download_is_a_question() {
    let mut w = window(vec![calls(&[("browser", json!({"command": "open", "args": ["example.com"]}))]), text("ok")]);
    let mut options = codepal::browser::Options::new(&w.rt.state.root, &w.rt.state.data);
    options.programs = Some(vec![]);
    w.rt.state.browser = Some(options);
    w.send("Open it.");
    w.wait("a card", |s| s.chat.entries.len() > 1);
    w.press("Yes");
    w.wait("the question", |s| s.download.is_some());
    w.press("Not now");
    w.wait("the end", |s| !s.chat.busy);
    assert!(w.rt.state.download.is_none());
}

fn long(word: &str) -> String {
    (1..=300).map(|i| format!("{word} {i}\n")).collect()
}

impl Window {
    /// Long enough for a scroll to come to rest.
    fn rest(&mut self) {
        for _ in 0..90 {
            self.rt.frame(0.016);
        }
    }

    /// The wheel over the middle of the editor; negative moves down the file.
    fn wheel(&mut self, dy: f32) {
        self.rt.wheel_xy(600.0, 400.0, 0.0, dy);
        self.rest();
    }

    /// How far down the open file is scrolled, and how far it can be.
    fn scrolled(&self) -> (f64, f64) {
        let key = format!("file-{}", self.rt.state.editor.active.unwrap());
        (self.rt.scroll_offset_f64(&key).unwrap().1, self.rt.scroll_max_f64(&key).unwrap().1)
    }

    fn open(&mut self, name: &str, line: Option<usize>) {
        let file = codepal::platform::canonicalize(&self.dir.path().join(name)).unwrap();
        self.rt.update(|s, tx| s.open_file(&file, line, tx));
        self.rest();
    }

    fn line(&self) -> String {
        self.rt.state.editor.status().unwrap().0
    }
}

#[test]
fn a_long_file_scrolls() {
    let mut w = window(vec![]);
    std::fs::write(w.dir.path().join("long.txt"), long("line")).unwrap();
    w.open("long.txt", None);
    let (top, end) = w.scrolled();
    assert!(top == 0.0 && end > 1000.0, "opens at the top: {top} of {end}");
    w.wheel(-400.0);
    assert_eq!(w.scrolled().0, 400.0);
    w.wheel(-99_999.0);
    assert_eq!(w.scrolled().0, end, "to the last line");
    w.wheel(99_999.0);
    assert_eq!(w.scrolled().0, 0.0, "and back");

    // The caret stays in view.
    w.rt.pointer_down(600.0, 400.0);
    w.rt.pointer_up(600.0, 400.0);
    for _ in 0..60 {
        w.rt.key(KeyEvent::from(Key::Down));
        w.rt.frame(0.016);
    }
    w.rest();
    assert!(w.scrolled().0 > 300.0, "{:?}", w.scrolled());

    // Typing goes back to it.
    w.wheel(-99_999.0);
    w.rt.paste("typed");
    w.rest();
    assert!(w.scrolled().0 < end - 1000.0, "{:?}", w.scrolled());

    w.open("long.txt", Some(250));
    assert_eq!(w.line(), "Ln 250, Col 1");
    let at = w.scrolled().0;
    assert!(at > 3000.0 && at < end, "line 250 is shown: {at} of {end}");

    w.open("note.txt", None);
    assert_eq!(w.scrolled(), (0.0, 0.0), "a short file has nothing to scroll");
}

#[test]
fn a_tab_comes_back_as_it_was_left() {
    let mut w = window(vec![]);
    std::fs::write(w.dir.path().join("long.txt"), long("line")).unwrap();
    let tab = |w: &mut Window, title: &str| {
        w.rt.click_by_role("tab", title);
        w.rest();
    };
    w.open("long.txt", None);
    w.wheel(-2000.0);
    w.open("note.txt", None);
    tab(&mut w, "long.txt");
    assert_eq!(w.scrolled().0, 2000.0, "where it was scrolled to, not where the caret is");
    assert_eq!(w.line(), "Ln 1, Col 1");

    // The agent changes the file behind the other tab.
    tab(&mut w, "note.txt");
    let path = codepal::platform::canonicalize(&w.dir.path().join("long.txt")).unwrap();
    let after = long("line").replace("line 280\n", "new\n");
    std::fs::write(&path, &after).unwrap();
    w.rt.update(|s, _| {
        let change = codepal::agent::FileChange { path: path.clone(), before: None, after: Some(after.clone()), line: Some(280) };
        s.editor.agent_changed(&s.root.clone(), &change);
    });
    tab(&mut w, "long.txt");
    assert_eq!(w.line(), "Ln 280, Col 1");
    assert!(w.scrolled().0 > 4000.0, "the changed line is shown: {:?}", w.scrolled());

    // Closing a tab shows the next one where it was.
    w.wheel(1000.0);
    let at = w.scrolled().0;
    tab(&mut w, "note.txt");
    w.press("Close note.txt");
    w.rest();
    assert_eq!(w.scrolled().0, at);
}

#[test]
fn a_long_diff_scrolls() {
    let mut w = window(vec![]);
    w.rt.update(|s, _| {
        let root = s.root.clone();
        s.editor.open_diff(&root, &root.join("long.txt"), &long("line"), &long("other"), "proposed");
    });
    w.rest();
    w.wheel(-400.0);
    assert_eq!(w.rt.scroll_offset_f64("code").unwrap().1, 400.0);
}

#[test]
fn the_line_the_agent_changed_comes_into_view() {
    let edit = |n: u32| calls(&[("edit", json!({"path": "long.txt", "edits": [{"oldText": format!("line {n}\n"), "newText": "new\n"}]}))]);
    let mut w = window(vec![edit(200), text("done"), edit(280), text("done")]);
    std::fs::write(w.dir.path().join("long.txt"), long("line")).unwrap();
    let mut before = 0.0;
    // The first edit opens the file, the second finds it open.
    for line in [200, 280] {
        w.send("Change it.");
        w.wait("the approval card", |s| s.chat.busy && s.chat.entries.iter().any(|e| matches!(e.block, ui::chat::Block::Approval(_))));
        w.press("Yes");
        w.wait("the end", |s| !s.chat.busy);
        w.rest();
        assert_eq!(w.line(), format!("Ln {line}, Col 1"));
        assert!(w.scrolled().0 > before + 500.0, "line {line} is shown: {:?}", w.scrolled());
        before = w.scrolled().0;
    }
}

#[test]
fn unsaved_edits_keep_the_view_when_the_agent_changes_the_file() {
    let edit = calls(&[("edit", json!({"path": "long.txt", "edits": [{"oldText": "line 280\n", "newText": "new\n"}]}))]);
    let mut w = window(vec![edit, text("done")]);
    std::fs::write(w.dir.path().join("long.txt"), long("line")).unwrap();
    w.open("long.txt", None);
    w.rt.paste("mine ");
    w.rt.frame(0.016);
    w.wheel(-2000.0);
    assert_eq!(w.scrolled().0, 2000.0, "right after typing");
    w.send("Change it.");
    w.wait("the approval card", |s| s.chat.entries.iter().any(|e| matches!(e.block, ui::chat::Block::Approval(_))));
    w.press("Yes");
    w.wait("the end", |s| !s.chat.busy);
    w.rest();
    assert!(w.shows("Keep mine"), "both changed the file");
    assert_eq!((w.scrolled().0, w.line().as_str()), (2000.0, "Ln 1, Col 6"));
}
