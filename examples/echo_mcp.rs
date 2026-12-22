//! Minimal stdio MCP server for the tests. Tools: `echo {text}` (no annotations, so CodePal
//! asks first) and `peek {}` (readOnlyHint). Appends each call to $ECHO_MCP_LOG and writes its
//! process id to $ECHO_MCP_PID, to prove what reached it and that it was stopped.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    if let Ok(path) = std::env::var("ECHO_MCP_PID") {
        std::fs::write(path, std::process::id().to_string()).unwrap();
    }
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = req.get("id") else { continue };
        let result = match req["method"].as_str().unwrap_or("") {
            "initialize" => {
                json!({ "protocolVersion": req["params"]["protocolVersion"], "capabilities": { "tools": {} }, "serverInfo": { "name": "echo", "version": "1" } })
            }
            "tools/list" => json!({ "tools": [
                { "name": "echo", "description": "Echo the given text back.", "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } },
                { "name": "peek", "description": "Read-only probe.", "inputSchema": { "type": "object", "properties": {} }, "annotations": { "readOnlyHint": true } },
            ]}),
            "tools/call" => {
                let p = &req["params"];
                if let Ok(log) = std::env::var("ECHO_MCP_LOG") {
                    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
                    writeln!(f, "{p}").unwrap();
                }
                let text = match p["name"].as_str() {
                    Some("echo") => format!("echo: {}", p["arguments"]["text"].as_str().unwrap_or("")),
                    _ => format!("peek ok, key {}", if std::env::var_os("CLOUDCODE_TOKEN").is_some() { "visible" } else { "hidden" }),
                };
                json!({ "content": [{ "type": "text", "text": text }] })
            }
            _ => Value::Null,
        };
        println!("{}", json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
}
