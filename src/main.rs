// No console window beside the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

use codepal::store;
use codepal::ui::{self, App, demo, theme, view};
use rune::AppSpec;

fn main() {
    let has = |flag: &str| std::env::args().any(|a| a == flag || a.starts_with(&format!("{flag}=")));
    // Snapshots and scenes must neither read the user's key nor reach the network.
    let offline = has("--scene") || has("--snap") || has("--tree");
    let folder = rune::extra_args().first().map(PathBuf::from);
    let app = App::new(store::data_dir(), folder, offline);
    let spec = AppSpec {
        min_size: Some((720.0, 420.0)),
        scenes: demo::SCENES,
        fonts: theme::FONTS,
        families: ("Instrument Sans, Inter", "ui-monospace, monospace"),
        setup: Some(ui::setup),
        poll: Some(ui::poll),
        ..AppSpec::without_init(app.title(), (1280.0, 800.0), view::view)
    };
    spec.with_state(app).app_id("codepal-rust").on_key_capture(ui::on_key).on_focus(ui::on_focus).on_close_request(ui::on_close).run();
}
