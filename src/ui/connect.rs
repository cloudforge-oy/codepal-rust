//! The connection to cloudcode.one: the portal's sign-in, or a pasted token.

use rune::{El, TextEdit, TextStyle, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Kit, Spinner, TextInput};

use super::{App, Msg, theme};
use crate::agent::Cancel;
use crate::{portal, store};

pub struct Connect {
    pub open: bool,
    pub has_key: bool,
    /// The key came from `CLOUDCODE_TOKEN`.
    pub from_env: bool,
    pub rejected: bool,
    /// Set while the browser is asked.
    pub busy: Option<Cancel>,
    pub error: Option<String>,
    pub needs_dashboard: bool,
    pub token: TextEdit,
}

impl Default for Connect {
    fn default() -> Self {
        Connect {
            open: false,
            has_key: false,
            from_env: false,
            rejected: false,
            busy: None,
            error: None,
            needs_dashboard: false,
            token: TextEdit::new(""),
        }
    }
}

fn start(s: &mut App) {
    if s.connect.busy.is_some() || s.offline {
        return;
    }
    let cancel = Cancel::default();
    s.connect.busy = Some(cancel.clone());
    (s.connect.error, s.connect.needs_dashboard) = (None, false);
    let portal = s.portal.clone();
    s.background(move |port| {
        let result = portal::fetch_key(&portal, |url| port.send(Msg::OpenUrl(url.into())), &cancel);
        Some(Msg::Portal(result.map(|key| {
            let kept = store::store_key(&key);
            (key, kept)
        })))
    });
}

fn stop(s: &mut App) {
    if let Some(c) = &s.connect.busy {
        c.cancel();
    }
}

fn close(s: &mut App) {
    stop(s);
    s.connect.open = false;
    s.connect.error = None;
    s.connect.token = TextEdit::new("");
}

fn save(s: &mut App) {
    let token = s.connect.token.text.trim().to_owned();
    if !token.is_empty() {
        s.set_key(Some(token));
        close(s);
    }
}

fn forget(s: &mut App) {
    if s.connect.from_env {
        s.chat.notice("Key cleared for this run — CLOUDCODE_TOKEN is set in your environment, so it returns on the next launch.".into());
    }
    s.set_key(None);
    s.background(|_| {
        store::forget_key();
        None
    });
}

pub fn banner(s: &App, k: &Kit) -> Option<El> {
    let (message, color) = match (s.connect.has_key, s.connect.rejected) {
        (true, false) => return None,
        (false, _) => ("Not connected to cloudcode.one — requests to the gateway will fail. Click here to connect.", k.c.warning.fg),
        (true, true) => {
            ("Your cloudcode.one key was rejected — it may have been rotated or revoked. Click here to reconnect.", k.c.danger.fg)
        }
    };
    let line = text(message).font(TextStyle::new(12.5, 400.0)).color(color).wrap();
    Some(
        row()
            .key("banner")
            .role("button")
            .w_full()
            .px(14.0)
            .py(5.0)
            .fill(color.alpha(0.12))
            .child(line)
            .on_press(|s: &mut App| s.connect.open = true),
    )
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let c = &s.connect;
    let small =
        |t: String, size: f32, color| text(t).font(TextStyle::new(size, 400.0).lh((size * 1.45).round())).color(color).wrap().w_full();
    let about = match (c.has_key, c.rejected) {
        (false, _) => "No gateway key was found. Approve CodePal in the cloudcode.one portal to fetch your API key automatically.",
        (_, true) => {
            "The stored key was rejected — if it was rotated or revoked, reconnect to fetch a fresh one, or forget it and paste a new one."
        }
        _ => "CodePal has a key for cloudcode.one. Reconnect to replace it with a fresh one, or forget it to disconnect.",
    };
    let connect = if c.has_key { "Reconnect with cloudcode.one" } else { "Connect with cloudcode.one" };
    let button = |label: &str, variant| Button::new(label).variant(variant).control_size(ControlSize::Large);
    let mut body = col()
        .w_full()
        .px(16.0)
        .pt(2.0)
        .pb(16.0)
        .gap(10.0)
        .child(small(about.into(), 13.0, k.c.text_muted))
        .child(button(connect, ButtonVariant::Contrast).disabled(c.busy.is_some()).on_press(start).build(k).key("connect").w_full());
    if c.has_key {
        body = body.child(button("Forget stored key", ButtonVariant::Outline).on_press(forget).build(k).key("forget").w_full());
    }
    if c.busy.is_some() {
        let waiting = text("Waiting for approval in your browser…").font(TextStyle::new(12.5, 400.0)).color(k.c.text_muted).grow(1.0);
        let cancel = button("Cancel", ButtonVariant::Ghost).on_press(stop).build(k).key("cancel");
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(Spinner::new().size(12.0).color(theme::brand(k)).build(k))
                .child(waiting)
                .child(cancel),
        );
    }
    if let Some(e) = &c.error {
        body = body.child(small(e.clone(), 12.5, k.c.danger.fg));
    }
    if c.needs_dashboard {
        let open = |s: &mut App, tx: &mut rune::Tx| {
            let _ = tx.open_url(&format!("{}/dashboard", s.portal));
        };
        body = body.child(button("Open dashboard", ButtonVariant::Outline).on_press(open).build(k).key("dashboard"));
    }
    let rule = || el().grow(1.0).h(1.0).fill(k.c.border_base);
    let or = text("OR PASTE A TOKEN MANUALLY").font(TextStyle::new(11.0, 400.0)).color(k.c.text_muted);
    let token = TextInput::new(&c.token)
        .secure()
        .label("cloudcode.one gateway token")
        .placeholder("sk-…")
        .width(None)
        .on_edit(|s: &mut App| &mut s.connect.token)
        .on_submit(|s: &mut App, _| save(s))
        .build(k)
        .key("token");
    let note = "Keys fetched from the portal are stored in your desktop's keyring. Pasted tokens are kept in memory for this run only — never written to disk.";
    body = body
        .child(row().w_full().my(6.0).gap(10.0).items_center().child(rule()).child(or).child(rule()))
        .child(token)
        .child(
            row()
                .gap(8.0)
                .child(button("Save", ButtonVariant::Neutral).on_press(save).build(k).key("save"))
                .child(button("Not now", ButtonVariant::Ghost).on_press(close).build(k).key("skip")),
        )
        .child(small(note.into(), 11.5, k.c.text_muted));
    Dialog::new("connect-dialog", "Connect to CLOUDCODE.ONE").open(c.open).width(440.0).fit().on_close(close).child(body).build(k, layer);
}
