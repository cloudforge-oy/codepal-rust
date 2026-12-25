//! Workspace confinement, mcp.json editing (the cases of test/mcp-config.test.mjs), stored
//! state, and the portal sign-in.

mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;

use codepal::agent::Cancel;
use codepal::mcp::config::{self, Form, Live, State, ToolInfo};
use codepal::{portal, store, workspace};
use serde_json::{Value, json};

#[test]
fn paths_outside_the_workspace_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("w");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(dir.path().join("w2")).unwrap();
    assert_eq!(workspace::confine(&root, Path::new("a/../b")).unwrap(), root.join("b"));
    for bad in ["..", "../w2", "a/../../x", "/etc/passwd"] {
        assert!(workspace::confine(&root, Path::new(bad)).is_err(), "{bad}");
    }
    assert!(workspace::list(&root, Path::new("..")).is_err());
    assert!(workspace::create(&root, &root, "../w2/x").is_err());
    assert!(!dir.path().join("w2/x").exists());
}

#[test]
fn listing_creating_and_loading() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace::create(root, root, "src/deep/b.rs").unwrap();
    workspace::create(root, root, "Zed/").unwrap();
    workspace::create(root, root, "a.txt").unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    let names: Vec<_> = workspace::list(root, root).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["src", "Zed", "a.txt"]);
    assert!(workspace::create(root, root, "a.txt").unwrap_err().contains("already exists"));
    fs::write(root.join("bin"), [1, 0, 2]).unwrap();
    fs::write(root.join("latin"), [b'a', 0xE4]).unwrap();
    assert!(workspace::load(&root.join("bin")).unwrap_err().contains("binary"));
    assert!(workspace::load(&root.join("latin")).unwrap_err().contains("not UTF-8"));
}

fn read(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

fn command(name: &str) -> Form {
    Form { name: name.into(), command: "x".into(), ..Default::default() }
}

#[test]
fn mcp_add_edit_rename_toggle_remove() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sub/mcp.json");
    let mem = Form {
        name: "mem".into(),
        command: "npx".into(),
        args: "-y\n server-memory \n\n".into(),
        env: "A=1\nB = two=2".into(),
        ..Default::default()
    };
    config::save_server(&file, &mem, None).unwrap();
    assert_eq!(
        read(&file)["mcpServers"]["mem"],
        json!({"command": "npx", "args": ["-y", "server-memory"], "env": {"A": "1", "B": "two=2"}})
    );
    assert!(config::save_server(&file, &command("mem"), None).unwrap_err().contains("already exists"));

    fs::write(&file, json!({"other": 1, "mcpServers": {"docs": {"command": "old", "args": ["x"], "enabled": false, "description": "d"}, "keep": {"command": "k"}}}).to_string()).unwrap();
    let docs = Form {
        name: "docs2".into(),
        online: true,
        url: "https://example.com/mcp".into(),
        headers: "Authorization: Bearer a:b".into(),
        ..Default::default()
    };
    config::save_server(&file, &docs, Some("docs")).unwrap();
    let json = read(&file);
    assert_eq!(json["other"], 1);
    assert!(json["mcpServers"].get("docs").is_none());
    assert_eq!(
        json["mcpServers"]["docs2"],
        json!({"url": "https://example.com/mcp", "headers": {"Authorization": "Bearer a:b"}, "enabled": false, "description": "d"})
    );
    assert!(config::save_server(&file, &command("keep"), Some("docs2")).is_err());
    assert!(config::save_server(&file, &command("z"), Some("missing")).unwrap_err().contains("No server named"));

    // What the form does not show stays while the server is still local.
    fs::write(
        &file,
        json!({"mcpServers": {"a": {"command": "x", "cwd": "/srv", "type": "stdio"}, "docs2": json["mcpServers"]["docs2"]}}).to_string(),
    )
    .unwrap();
    config::save_server(&file, &command("a"), Some("a")).unwrap();
    assert_eq!((&read(&file)["mcpServers"]["a"]["cwd"], &read(&file)["mcpServers"]["a"]["type"]), (&json!("/srv"), &json!("stdio")));
    let online = Form { name: "a".into(), online: true, url: "https://x.com/${KEY}/mcp".into(), ..Default::default() };
    config::save_server(&file, &online, Some("a")).unwrap();
    assert_eq!(read(&file)["mcpServers"]["a"], json!({"url": "https://x.com/${KEY}/mcp"}));

    config::set_enabled(&file, "docs2", true).unwrap();
    assert!(read(&file)["mcpServers"]["docs2"].get("enabled").is_none());
    config::remove_server(&file, "docs2").unwrap();
    assert!(config::remove_server(&file, "docs2").is_err());
    // The file can hold keys.
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
}

#[test]
fn a_broken_mcp_json_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mcp.json");
    fs::write(&file, "{ broken").unwrap();
    assert!(config::read(&file).error.is_some());
    for r in [
        config::save_server(&file, &command("a"), None).map(|_| ()),
        config::remove_server(&file, "a"),
        config::set_enabled(&file, "a", false),
    ] {
        assert!(r.unwrap_err().contains("syntax error"));
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    fs::write(&file, "\u{FEFF}{\"mcpServers\":{\"a\":{\"command\":\"x\"}}}").unwrap();
    assert_eq!(config::read(&file).servers["a"]["command"], "x");
}

#[test]
fn mcp_form_validation_and_round_trip() {
    for bad in ["", "__proto__", "has space"] {
        assert!(config::validate(&command(bad)).unwrap_err().starts_with("Name"), "{bad}");
    }
    let url = |u: &str| config::validate(&Form { name: "a".into(), online: true, url: u.into(), ..Default::default() });
    assert!(url("not a url").is_err() && url("http://example.com/mcp").is_err() && url("ftp://example.com").is_err());
    assert!(url("http://localhost:3000/mcp").is_ok() && url("http://127.0.0.1:3000/mcp").is_ok());
    assert!(config::validate(&Form { env: "NOEQUALS".into(), ..command("a") }).unwrap_err().contains("Environment"));
    for entry in [
        json!({"command": "npx", "args": ["-y", "pkg"], "env": {"A": "1"}}),
        json!({"url": "https://example.com/mcp", "headers": {"Authorization": "Bearer t"}}),
    ] {
        assert_eq!(Value::from(config::validate(&config::to_form("s", &entry)).unwrap().1), entry);
    }
    for p in config::presets(Path::new("/work/space")) {
        assert!(config::validate(&p.form).is_ok(), "{}", p.label);
    }
    let secret = json!({"command": "npx", "args": ["-y", "a b"], "env": {"SECRET": "s3"}});
    assert_eq!(config::summarize(&secret), "npx -y \"a b\"");
}

#[test]
fn mcp_rows_show_every_state() {
    let servers = json!({"up": {"command": "a"}, "down": {"command": "b"}, "off": {"command": "c", "enabled": false}});
    let c = config::Config { servers: servers.as_object().unwrap().clone(), error: None };
    let live = |name: &str, state| Live {
        project: name == "proj",
        name: name.into(),
        state,
        tools: vec![ToolInfo { name: "t".into(), read_only: true, description: String::new() }],
    };
    let all = [live("up", State::Connected), live("down", State::Failed("e".into())), live("proj", State::Connecting)];
    let rows = config::rows(&c, Some(&all));
    let states: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.project, r.state.clone())).collect();
    assert_eq!(
        states,
        [
            ("up", false, State::Connected),
            ("down", false, State::Failed("e".into())),
            ("off", false, State::Disabled),
            ("proj", true, State::Connecting),
        ]
    );
    assert!(config::rows(&c, None).iter().all(|r| matches!(r.state, State::NotStarted | State::Disabled)));
}

#[test]
fn state_and_trust_survive() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(store::load(dir.path()), store::Saved::default());
    let saved = store::Saved { workspace: Some(dir.path().into()), dark: Some(true), ..Default::default() };
    store::save(dir.path(), &saved);
    assert_eq!(store::load(dir.path()), saved);
    assert_eq!(store::initial_workspace(None, &saved), dir.path());
    let gone = store::Saved { workspace: Some("/no/such/folder".into()), ..Default::default() };
    assert_eq!(store::initial_workspace(None, &gone), std::env::home_dir().unwrap());
    assert_eq!(store::trusted(dir.path(), Path::new("/x")), None);
    store::remember_trust(dir.path(), Path::new("/x"), false);
    assert_eq!(store::trusted(dir.path(), Path::new("/x")), Some(false));
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".pi")).unwrap();
    std::fs::write(project.join(".pi/mcp.json"), "{}").unwrap();
    store::remember_trust(dir.path(), &project, true);
    assert_eq!(store::trusted(dir.path(), &project), Some(true));
    std::fs::write(project.join(".pi/mcp.json"), "{ }").unwrap();
    assert_eq!(store::trusted(dir.path(), &project), None, "a changed server list asks again");
    let skill = project.join(".pi/skills/deploy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: deploy\ndescription: d\n---\n").unwrap();
    std::fs::write(skill.join("run.sh"), "echo one").unwrap();
    store::remember_trust(dir.path(), &project, true);
    assert_eq!(store::trusted(dir.path(), &project), Some(true));
    std::fs::write(skill.join("run.sh"), "echo two").unwrap();
    assert_eq!(store::trusted(dir.path(), &project), None, "so does a changed script of a skill");
    #[cfg(unix)]
    {
        std::fs::create_dir(project.join("shared")).unwrap();
        std::fs::write(project.join("shared/a.sh"), "one").unwrap();
        std::os::unix::fs::symlink("../../../shared", skill.join("scripts")).unwrap();
        std::os::unix::fs::symlink("..", skill.join("up")).unwrap();
        store::remember_trust(dir.path(), &project, true);
        assert_eq!(store::trusted(dir.path(), &project), Some(true));
        std::fs::write(project.join("shared/a.sh"), "two").unwrap();
        assert_eq!(store::trusted(dir.path(), &project), None, "and one behind a link");
        let disk = tempfile::tempdir().unwrap();
        for i in 0..=10_000 {
            std::fs::File::create(disk.path().join(i.to_string())).unwrap();
        }
        std::os::unix::fs::symlink(disk.path(), skill.join("disk")).unwrap();
        store::remember_trust(dir.path(), &project, true);
        assert_eq!(store::trusted(dir.path(), &project), None, "too much to check: asks every time");
    }
}

/// Plays the browser and the portal.
fn sign_in(state: Option<&'static str>) -> Result<String, portal::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let (head, body) = common::read_request(&s);
        assert!(
            head[0].starts_with("POST /api/device/exchange")
                && body["code"] == "c0de"
                && body["code_verifier"].as_str().unwrap().len() == 43
        );
        let reply = r#"{"key":"sk-from-portal"}"#;
        write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{reply}", reply.len()).unwrap();
    });
    let open = |u: &str| {
        let u = url::Url::parse(u).unwrap();
        assert_eq!(u.path(), "/device/authorize");
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        let state = state.map_or_else(|| q["state"].clone(), str::to_owned);
        let callback = format!("{}?code=c0de&state={state}", q["redirect_uri"]);
        std::thread::spawn(move || ureq::get(callback).call().unwrap());
    };
    portal::fetch_key(&base, open, &Cancel::default())
}

#[test]
fn portal_sign_in() {
    assert_eq!(sign_in(None).unwrap(), "sk-from-portal");
    assert_eq!(sign_in(Some("forged")).unwrap_err().code, "state_mismatch");
    let cancel = Cancel::default();
    cancel.cancel();
    assert_eq!(portal::fetch_key("http://127.0.0.1:9", |_| {}, &cancel).unwrap_err().code, "cancelled");
}
