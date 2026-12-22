//! Fetches the API key from the cloudcode.one portal: PKCE with a loopback callback. The
//! consent page opens in the system browser and hands a one-time code to a localhost port.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::agent::Cancel;

/// Codes expire after five minutes.
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, PartialEq)]
pub struct Error {
    /// access_denied, no_active_key, timeout, cancelled, state_mismatch, network_error, …
    pub code: String,
    pub message: String,
}

impl Error {
    fn new(code: &str, message: impl Into<String>) -> Error {
        Error { code: code.into(), message: message.into() }
    }

    /// What the connect dialog says.
    pub fn text(&self) -> String {
        match self.code.as_str() {
            "access_denied" => "The request was denied in the browser. Try again when you're ready.".into(),
            "no_active_key" => "No active API key on your account — subscribe or buy credits on the dashboard, then retry.".into(),
            "timeout" => "Timed out waiting for approval (codes expire after 5 minutes). Try again.".into(),
            "network_error" => "Couldn't reach the portal — check your connection and try again.".into(),
            _ if self.message.is_empty() => "Something went wrong — try again.".into(),
            _ => self.message.clone(),
        }
    }
}

fn random(n: usize) -> Result<String, Error> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).map_err(|e| Error::new("server_error", e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn fetch_key(portal: &str, open_browser: impl FnOnce(&str), cancel: &Cancel) -> Result<String, Error> {
    let io = |e: std::io::Error| Error::new("server_error", e.to_string());
    let verifier = random(32)?;
    let state = random(16)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(io)?;
    listener.set_nonblocking(true).map_err(io)?;
    let redirect = format!("http://127.0.0.1:{}/callback", listener.local_addr().map_err(io)?.port());
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code_challenge", &challenge)
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .finish();
    open_browser(&format!("{portal}/device/authorize?{query}"));

    let started = Instant::now();
    let params = loop {
        if cancel.is_cancelled() {
            return Err(Error::new("cancelled", "Cancelled"));
        }
        if started.elapsed() > TIMEOUT {
            return Err(Error::new("timeout", ""));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(params) = callback(stream) {
                    break params;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(io(e)),
        }
    };
    let get = |key: &str| params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    if get("state") != Some(&state) {
        return Err(Error::new("state_mismatch", "State mismatch — sign-in aborted"));
    }
    if let Some(e) = get("error") {
        return Err(Error::new(e, e));
    }
    let agent: ureq::Agent =
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(30))).build().into();
    let mut res = agent
        .post(format!("{portal}/api/device/exchange"))
        .send_json(json!({ "code": get("code"), "code_verifier": verifier }))
        .map_err(|e| Error::new("network_error", format!("Could not reach the portal: {e}")))?;
    let status = res.status();
    let body: Value = res.body_mut().read_json().unwrap_or_default();
    if !status.is_success() {
        let code = body["error"].as_str().map_or_else(|| format!("http_{}", status.as_u16()), str::to_owned);
        return Err(Error::new(&code, format!("The portal refused the sign-in ({code})")));
    }
    let key = body["key"].as_str().filter(|k| !k.is_empty());
    key.map(str::to_owned).ok_or_else(|| Error::new("server_error", "The portal's answer had no key"))
}

/// Answers one browser request; the query when it was for `/callback`.
fn callback(stream: TcpStream) -> Option<Vec<(String, String)>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut line = String::new();
    BufReader::new((&stream).take(16 * 1024)).read_line(&mut line).ok()?;
    let target = line.split(' ').nth(1)?;
    let url = url::Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let ok = url.path() == "/callback";
    let (status, body) = if ok { ("200 OK", "<h3>You can close this tab and return to CodePal.</h3>") } else { ("404 Not Found", "") };
    let _ = write!(
        &stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    ok.then(|| url.query_pairs().into_owned().collect())
}
