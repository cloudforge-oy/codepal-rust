//! The browser tool against a real Chrome or Edge (headless) and pages served here. Without an
//! installed browser these tests fail: they are what shows that the tool works.

mod common;

use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use codepal::agent::Cancel;
use codepal::browser::{Browser, Options, Ui, test_file};
use serde_json::json;

const PAGE: &str = r##"<!doctype html><title>Test page</title><style>.pad{height:1500px}#cover{position:fixed}</style>
<h1 id=h>Hello</h1>
<p>Some <b>bold</b> text</p>
<button onclick="h.textContent='Clicked'">Press me</button>
<input aria-label="Your name" oninput="t.textContent='typed:'+value">
<p id=t>typed:</p>
<label><input type=checkbox onchange="c.textContent=checked"> Agree</label><p id=c></p>
<select aria-label=Pick onchange="s.textContent='picked:'+value"><option value=a>First<option value=b>Second</select><p id=s></p>
<input type=password aria-label=Password><button onclick="document.querySelector('[aria-label=Password]').type='text'">Show</button>
<select multiple aria-label=Many><option>x<option>y<option>z</select>
<input type=file aria-label=File onchange="f.textContent='got '+files[0].name"><p id=f></p>
<button onclick="d.textContent='answer:'+prompt('Who?')">Ask</button><p id=d></p>
<button disabled>Off</button>
<a href="/two">Next page</a> <a href="/two" target=_blank>New tab</a>
<div onclick="v.textContent='div clicked'">Plain div</div><p id=v></p>
<div draggable=true id=from ondragstart="event.dataTransfer.setData('text','x')">Drag me</div>
<div id=to ondragover="event.preventDefault()" ondrop="event.preventDefault();this.textContent='dropped '+(event.dataTransfer.files[0]?.name??event.dataTransfer.getData('text'))" role=region aria-label=Target>Drop here</div>
<div role=application aria-label=Wheel onwheel="this.textContent='wheel'" onmousemove="m.textContent='mouse '+event.clientX">Pad</div><p id=m></p>
<button onclick="fetch('/slow').then(r=>r.text()).then(x=>l.textContent=x)">Load</button><p id=l></p>
<button onclick="setTimeout(()=>k.textContent='key:'+(window.key||''),0)">Keys</button><p id=k></p>
<iframe src="/frame" title=near></iframe><iframe src="http://localhost:PORT/frame" title=far></iframe>
<div class=pad></div><button onclick="this.textContent='Reached'">Far down</button>
<script>addEventListener('keydown',e=>{window.key=(e.ctrlKey?'C-':'')+(e.shiftKey?'S-':'')+e.key});
console.log('hi',1);console.error('bad');fetch('/missing')</script>"##;
const FRAME: &str = "<!doctype html><title>f</title><p>Framed</p><button onclick=\"this.textContent='Inner done'\">Inner</button>";
const TWO: &str = "<!doctype html><title>Second</title><h1>Page two</h1><a href=\"/\">Back home</a>";

/// The address of a server that knows the pages.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let head = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| common::read_request(&s).0)).unwrap_or_default();
                let path = head.first().and_then(|l| l.split(' ').nth(1)).unwrap_or("").to_owned();
                let (status, body) = match path.as_str() {
                    "/" => ("200 OK", PAGE.replace("PORT", &port.to_string())),
                    "/frame" => ("200 OK", FRAME.into()),
                    "/two" => ("200 OK", TWO.into()),
                    "/slow" => {
                        std::thread::sleep(Duration::from_millis(600));
                        ("200 OK", "loaded".into())
                    }
                    _ => ("404 Not Found", "no".into()),
                };
                let length = body.len();
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
                );
            });
        }
    });
    format!("http://127.0.0.1:{port}/")
}

struct Page {
    browser: Browser,
    dir: tempfile::TempDir,
    url: String,
    offers: Mutex<usize>,
    cancel: Cancel,
}

impl Page {
    fn new(change: impl FnOnce(&mut Options)) -> Page {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("note.txt"), "a note").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "x").unwrap();
        let mut options = Options::new(&work, &dir.path().join("data"));
        options.headed = std::env::var_os("CODEPAL_TEST_HEADED").is_some();
        change(&mut options);
        Page { browser: Browser::new(options), dir, url: serve(), offers: Mutex::default(), cancel: Cancel::default() }
    }

    fn call(&self, command: &str, args: &[&str]) -> codepal::agent::tools::ToolOutput {
        let offer = || {
            *self.offers.lock().unwrap() += 1;
            false
        };
        let ui = Ui { download: Box::new(offer), progress: Box::new(|_| {}) };
        self.browser.run(&json!({ "command": command, "args": args }), &self.cancel, &ui)
    }

    #[track_caller]
    fn ok(&self, command: &str, args: &[&str]) -> String {
        let out = self.call(command, args);
        assert!(!out.is_error, "{command} {args:?}: {}", out.text);
        out.text
    }

    #[track_caller]
    fn err(&self, command: &str, args: &[&str], part: &str) {
        let out = self.call(command, args);
        assert!(out.is_error && out.text.contains(part), "{command} {args:?}: {}", out.text);
    }

    /// The ref on the snapshot's line that contains `what`.
    #[track_caller]
    fn find(&self, what: &str) -> String {
        let snap = self.ok("snapshot", &[]);
        let line = snap.lines().find(|l| l.contains(what)).unwrap_or_else(|| panic!("no {what} in {snap}"));
        let at = line.find("[ref=").unwrap_or_else(|| panic!("no ref: {line}")) + 5;
        line[at..].split(']').next().unwrap().to_owned()
    }

    /// Runs a command on the element, then expects the page to show `then`.
    #[track_caller]
    fn act(&self, command: &str, what: &str, more: &[&str], then: &str) -> String {
        let r = self.find(what);
        let out = self.ok(command, &[&[r.as_str()], more].concat());
        self.shows(then);
        out
    }

    #[track_caller]
    fn shows(&self, what: &str) {
        let snap = self.ok("snapshot", &[]);
        assert!(snap.contains(what), "no {what} in {snap}");
    }

    fn sessions(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("data/browser")).map_or(0, Iterator::count)
    }
}

#[test]
fn the_whole_tour() {
    let p = Page::new(|_| {});
    p.err("snapshot", &[], "not open");
    p.err("open", &["file:///etc/passwd"], "protocol is blocked");
    p.err("run-code", &["1"], "Unknown or unavailable");
    assert_eq!(p.sessions(), 0, "looking and refusals start nothing");

    let out = p.ok("open", &[&p.url]);
    assert!(out.contains(&format!("- Page URL: {}\n- Page Title: Test page", p.url)), "{out}");
    let snap = p.ok("snapshot", &[]);
    for line in [
        "- heading \"Hello\" [level=1] [ref=",
        "- button \"Press me\" [ref=",
        "- textbox \"Your name\" [ref=",
        "- checkbox \"Agree\" [ref=",
        "- option \"First\" [selected]",
        "- button \"Off\" [disabled] [ref=",
        "- link \"Next page\" [ref=",
        "  - /url: ",
        "- iframe",
        "]: Some bold text",
    ] {
        assert!(snap.contains(line), "no {line} in {snap}");
    }
    assert_eq!(snap.matches("button \"Inner\"").count(), 2, "both frames: {snap}");

    let out = p.act("click", "\"Press me\"", &[], "heading \"Clicked\"");
    assert!(out.contains("await page.getByRole('button', { name: 'Press me' }).click();"), "{out}");
    p.act("click", "\"Far down\"", &[], "button \"Reached\"");
    p.act("click", "Plain div", &[], "div clicked");
    p.act("click", "\"Load\"", &[], "loaded");
    p.act("fill", "\"Your name\"", &["Tatu"], "typed:Tatu");
    p.act("fill", "\"Your name\"", &["-5"], "typed:-5");
    p.ok("type", &["ä9"]);
    p.shows("typed:-5ä9");
    p.ok("press", &["Backspace"]);
    p.shows("typed:-5ä");
    p.act("fill", "\"Your name\"", &[""], "]: \"typed:\"");
    p.act("check", "\"Agree\"", &[], "\"Agree\" [active] [checked]");
    p.act("uncheck", "\"Agree\"", &[], "false");
    p.act("select", "\"Pick\"", &["Second"], "picked:b");
    p.ok("press", &["Control+Shift+K"]);
    p.act("click", "\"Keys\"", &[], "key:C-S-K");
    p.act("hover", "\"Wheel\"", &[], "mouse ");
    p.ok("mousewheel", &["0", "30"]);
    p.shows("wheel");

    p.err("fill", &[&p.find("\"Agree\""), "x"], "can't be filled");
    p.err("select", &[&p.find("\"Agree\""), "x"], "not a <select>");
    p.err("select", &[&p.find("\"Pick\""), "Third"], "Options: First, Second");
    p.err("click", &["e9999"], "not found in the current page snapshot");
    p.err("click", &[], "needs the ref");
    p.err("press", &["Nope"], "Unknown key");
    p.err("dialog-accept", &[], "no dialog");
    p.err("upload", &["note.txt"], "file chooser");
    let began = Instant::now();
    p.err("click", &[&p.find("\"Off\"")], "it is disabled");
    assert!(began.elapsed() < Duration::from_secs(8));

    // Frames: one in the page's process, one of another site.
    let snap = p.ok("snapshot", &[]);
    let inner: Vec<&str> =
        snap.lines().filter(|l| l.contains("\"Inner\"")).map(|l| l.split("[ref=").nth(1).unwrap().split(']').next().unwrap()).collect();
    for r in &inner {
        p.ok("click", &[r]);
    }
    let snap = p.ok("snapshot", &[]);
    assert_eq!(snap.matches("button \"Inner done\"").count(), 2, "{snap}");

    // Dialogs hold the page until answered.
    let out = p.ok("click", &[&p.find("\"Ask\"")]);
    assert!(out.contains("### Modal state\n- [prompt dialog with message \"Who?\"]"), "{out}");
    p.err("snapshot", &[], "dialog");
    p.ok("dialog-accept", &["me"]);
    p.shows("answer:me");

    // Files, only from the open folder.
    let out = p.ok("click", &[&p.find("\"File\"")]);
    assert!(out.contains("[File chooser]"), "{out}");
    p.err("upload", &["../secret.txt"], "outside");
    p.ok("upload", &["note.txt"]);
    p.shows("got note.txt");
    p.ok("drag", &[&p.find("Drag me"), &p.find("\"Target\"")]);
    p.shows("dropped x");
    p.err("drop", &[&p.find("\"Target\""), "../secret.txt"], "outside");
    p.ok("drop", &[&p.find("\"Target\""), "note.txt"]);
    p.shows("dropped note.txt");

    // Looking.
    let found = p.ok("find", &["clicked"]);
    assert!(found.starts_with("### Result\nFound ") && found.contains("heading \"Clicked\""), "{found}");
    assert!(p.ok("find", &["nothing here"]).contains("No matches found"));
    assert!(p.ok("generate-locator", &[&p.find("\"Your name\"")]).contains("getByRole('textbox', { name: 'Your name' })"));
    let console = p.ok("console", &[]);
    assert!(console.contains("[LOG] hi 1 @ ") && console.contains("[ERROR] bad @ "), "{console}");
    assert!(!p.ok("console", &["error"]).contains("hi 1"));
    let requests = p.ok("requests", &[]);
    let line = requests.lines().find(|l| l.contains("/missing")).unwrap();
    assert!(line.contains("=> [404]"), "{requests}");
    let request = p.ok("request", &[line.split('.').next().unwrap()]);
    assert!(request.contains("status:    [404]") && request.contains("Response body\nno"), "{request}");
    assert_eq!(p.ok("eval", &["document.title"]).lines().nth(1), Some("\"Test page\""));
    assert_eq!(p.ok("eval", &["() => ({a: [1]})"]).replace([' ', '\n'], ""), "###Result{\"a\":[1]}");
    assert!(p.ok("eval", &["el => el.type", &p.find("\"Password\"")]).contains("\"password\""));
    p.err("eval", &["nope.x"], "ReferenceError: nope is not defined");
    p.err("eval", &["(window.runs = (window.runs || 0) + 1, JSON.parse('<'))"], "SyntaxError");
    assert_eq!(p.ok("eval", &["runs"]).lines().nth(1), Some("1"), "a script that fails is not run again");
    assert_eq!(p.ok("eval", &["let a = 2; a + 1"]).lines().nth(1), Some("3"));
    p.err("eval", &["codepal.locator"], "ReferenceError");

    p.ok("resize", &["900", "600"]);
    let shot = p.call("screenshot", &[]);
    let (mime, data) = &shot.images[0];
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    let size = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    // A visible window has a scrollbar.
    let width: u32 = p.ok("eval", &["document.documentElement.clientWidth"]).lines().nth(1).unwrap().parse().unwrap();
    assert!((880..=900).contains(&width));
    assert_eq!((mime.as_str(), size(16), size(20)), ("image/png", width, 600));
    let small = p.call("screenshot", &[&p.find("\"Press me\"")]);
    assert!(!small.is_error && small.images[0].1.len() < data.len());
    let pdf = p.ok("pdf", &[]);
    let path = pdf.split("pdf: ").nth(1).unwrap().split(" (").next().unwrap();
    assert!(std::fs::read(path).unwrap().starts_with(b"%PDF"));

    // Pages and tabs.
    let old = p.find("\"Press me\"");
    let out = p.ok("click", &[&p.find("\"Next page\"")]);
    assert!(out.contains("Page Title: Second"), "{out}");
    p.err("click", &[&old], "not found in the current page snapshot");
    assert!(p.ok("go-back", &[]).contains("Test page"));
    assert!(p.ok("go-forward", &[]).contains("Second"));
    p.err("go-forward", &[], "no page to go forward");
    p.ok("reload", &[]);
    p.ok("goto", &[&p.url]);
    let out = p.ok("click", &[&p.find("\"New tab\"")]);
    assert!(out.contains("### Open tabs\n- 0: (current) [Test page]") && out.contains("- 1: [Second]"), "{out}");
    assert!(p.ok("tab-select", &["1"]).contains("- 1: (current) [Second]"));
    p.shows("Page two");
    p.ok("tab-new", &[&format!("{}frame", p.url)]);
    p.shows("Framed");
    p.ok("tab-close", &[]);
    p.err("tab-select", &["7"], "no tab 7");
    p.err("goto", &["http://127.0.0.1:9/"], "net::ERR_");

    assert_eq!(p.sessions(), 1);
    assert_eq!(p.ok("close", &[]), "Browser closed.");
    assert_eq!(p.sessions(), 0, "the profile is gone");
    p.err("snapshot", &[], "not open");
    let left: Vec<_> = std::fs::read_dir(p.dir.path().join("work")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["note.txt"], "nothing is written into the open folder");
    assert_eq!(*p.offers.lock().unwrap(), 0);
}

#[test]
fn over_a_port_as_on_windows() {
    let p = Page::new(|o| o.socket = true);
    p.ok("goto", &[&p.url]);
    p.act("click", "\"Press me\"", &[], "heading \"Clicked\"");
    assert!(!p.call("screenshot", &[]).images.is_empty());
    p.browser.close();
    assert_eq!(p.sessions(), 0);
}

#[test]
fn a_recording_becomes_a_playwright_test() {
    let p = Page::new(|_| {});
    assert!(p.browser.record_stop().is_err());
    let ui = Ui { download: Box::new(|| false), progress: Box::new(|_| {}) };
    p.browser.record_start(&p.cancel, &ui).unwrap();
    p.ok("goto", &[&p.url]);
    p.ok("click", &[&p.find("\"Press me\"")]);
    p.ok("fill", &[&p.find("\"Your name\""), "Tatu"]);
    p.ok("press", &["Enter"]);
    p.ok("fill", &[&p.find("\"Password\""), "hunter2"]);
    p.ok("check", &[&p.find("\"Agree\"")]);
    p.ok("select", &[&p.find("\"Pick\""), "b"]);
    p.ok("click", &[&p.find("\"New tab\"")]);
    p.ok("tab-select", &["1"]);
    p.ok("click", &[&p.find("\"Back home\"")]);
    p.err("close", &[], "The user is recording");
    let r = p.browser.record_stop().unwrap();
    let expected = format!(
        "await page.goto('{}');
await page.getByRole('button', {{ name: 'Press me' }}).click();
await page.getByRole('textbox', {{ name: 'Your name' }}).fill('Tatu');
await page.getByRole('textbox', {{ name: 'Your name' }}).press('Enter');
await page.getByLabel('Password').fill(process.env.TEST_PASSWORD ?? '');
await page.getByRole('checkbox', {{ name: 'Agree' }}).check();
await page.getByRole('combobox', {{ name: 'Pick' }}).selectOption('b');
const page1Promise = page.waitForEvent('popup');
await page.getByRole('link', {{ name: 'New tab' }}).click();
const page1 = await page1Promise;
await page1.getByRole('link', {{ name: 'Back home' }}).click();",
        p.url
    );
    assert_eq!(r.code, expected);
    assert!(test_file(&r, "2026-01-01").contains(&format!("on 2026-01-01. Page at the end: {}.\ntest(", p.url)));
    p.browser.close();
}

#[test]
fn a_recording_survives_a_closed_window_and_keeps_shown_passwords_out() {
    let p = Page::new(|_| {});
    let ui = Ui { download: Box::new(|| false), progress: Box::new(|_| {}) };
    p.browser.record_start(&p.cancel, &ui).unwrap();
    p.ok("goto", &[&p.url]);
    p.ok("select", &[&p.find("\"Many\""), "x", "z"]);
    let field = p.find("\"Password\"");
    p.ok("fill", &[&field, "hunter2"]);
    p.ok("click", &[&p.find("\"Show\"")]);
    p.ok("fill", &[&field, "hunter3"]);
    p.ok("tab-close", &[]); // as when the user closes the window
    p.err("snapshot", &[], "not open");
    let code = p.browser.record_stop().unwrap().code;
    assert!(code.contains(".selectOption(['x', 'z'])") && code.contains("name: 'Show'"), "{code}");
    assert!(code.matches("TEST_PASSWORD").count() == 2 && !code.contains("hunter"), "{code}");
    assert!(p.browser.record_stop().is_err());
    assert_eq!(p.sessions(), 0);
}

#[test]
fn without_a_browser_the_download_is_offered() {
    let p = Page::new(|o| o.programs = Some(vec![]));
    p.err("open", &[&p.url], "No browser available");
    assert_eq!(*p.offers.lock().unwrap(), 1);
    let p = Page::new(|o| o.programs = Some(vec![Path::new("/nope/chrome").into()]));
    p.err("open", &[&p.url], "Could not start the browser");
    assert_eq!(p.sessions(), 0);
}

#[test]
fn stopping_interrupts_a_waiting_command() {
    let p = Page::new(|_| {});
    p.ok("open", &[&p.url]);
    let r = p.find("\"Off\"");
    let began = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            p.cancel.cancel();
        });
        assert!(p.call("click", &[&r]).is_error);
    });
    assert!(began.elapsed() < Duration::from_secs(2));
    p.browser.close();
    assert_eq!(p.sessions(), 0);
}

/// Downloads about 170 MB: `cargo test --test browser -- --ignored`.
#[test]
#[ignore = "downloads Chromium"]
fn chromium_is_downloaded_and_used() {
    let p = Page::new(|o| o.programs = Some(vec![]));
    let lines = Mutex::new(Vec::new());
    let ui = Ui { download: Box::new(|| true), progress: Box::new(|l| lines.lock().unwrap().push(l.to_owned())) };
    let out = p.browser.run(&json!({"command": "open", "args": [p.url]}), &p.cancel, &ui);
    assert!(!out.is_error, "{}", out.text);
    println!("{:?}", lines.lock().unwrap());
    p.act("click", "\"Press me\"", &[], "heading \"Clicked\"");
    p.browser.close();
    // The second time it is there already.
    p.ok("open", &[&p.url]);
    p.browser.close();
    let left: Vec<_> = std::fs::read_dir(p.dir.path().join("data/browser")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["chromium"]);
}
