//! CodePal's look: the cloudcode.one portal's neutral palette, Instrument Sans and the
//! indigo-to-violet brand gradient. Icons are Lucide's (ISC).

use rune::{Color, El, Icon, TextStyle, Tx, el, icon, oklch, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};

use super::App;

pub static FONTS: &[&[u8]] = &[
    include_bytes!("../../assets/instrument-sans-latin-400-normal.woff2"),
    include_bytes!("../../assets/instrument-sans-latin-500-normal.woff2"),
    include_bytes!("../../assets/instrument-sans-latin-600-normal.woff2"),
];

macro_rules! icons {
    ($($name:ident = $id:literal $body:literal;)*) => {$(
        pub static $name: Icon = Icon { name: concat!("codepal-", $id), view: 24.0, body: concat!(
            r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#, $body, "</g>") };
    )*};
}

icons! {
    PANEL_LEFT = "panel-left" r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/>"#;
    PANEL_RIGHT = "panel-right" r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/>"#;
    PLUG = "plug" r#"<path d="M12 22v-5"/><path d="M9 8V2"/><path d="M15 8V2"/><path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"/>"#;
    KEY = "key" r#"<circle cx="7.5" cy="15.5" r="4.5"/><path d="m10.7 12.3 8.1-8.1"/><path d="m17 4 3 3"/><path d="m14 7 3 3"/>"#;
    SUN = "sun" r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/>"#;
    MOON = "moon" r#"<path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/>"#;
    NEW_FILE = "new-file" r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M9 15h6"/><path d="M12 18v-6"/>"#;
    FILE = "file" r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>"#;
    FOLDER = "folder" r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#;
    REFRESH = "refresh" r#"<path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/>"#;
    PLUS = "plus" r#"<path d="M5 12h14"/><path d="M12 5v14"/>"#;
    CLOSE = "close" r#"<path d="M18 6 6 18"/><path d="m6 6 12 12"/>"#;
    IMAGE = "image" r#"<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>"#;
    SEND = "send" r#"<path d="m5 12 7-7 7 7"/><path d="M12 19V5"/>"#;
    CODE = "code" r#"<path d="m16 18 6-6-6-6"/><path d="m8 6-6 6 6 6"/>"#;
    RECORD = "record" r#"<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="3.5" fill="currentColor"/>"#;
    STOP = "stop" r#"<circle cx="12" cy="12" r="10"/><rect x="9" y="9" width="6" height="6" rx="1" fill="currentColor"/>"#;
    WARNING = "warning" r#"<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/>"#;
    DIFF = "diff" r#"<path d="M8 3 4 7l4 4"/><path d="M4 7h16"/><path d="m16 21 4-4-4-4"/><path d="M20 17H4"/>"#;
}

static LOGO: Icon = Icon {
    name: "codepal-logo",
    view: 64.0,
    body: r##"<path d="M52 34c6 0 10-4 10-10s-4-10-10-10c0-8-6-14-14-14-6 0-11 3.5-13 8.5C23.5 7 21.5 6 19 6c-5 0-9 4-9 9-.5 0-1-.05-1.5 0C3.5 15.5 0 19.5 0 24.5 0 30 4 34 9 34h43z" transform="translate(1 14)" fill="currentColor"/><g transform="translate(1 14)" fill="none" stroke="#4338ca" stroke-width="3.5" stroke-linecap="round" stroke-linejoin="round"><path d="m18 14 6 5-6 5"/><path d="M29 25h9"/></g>"##,
};

pub fn kit(dark: bool) -> Kit {
    let mut k = Kit::neutral(dark);
    let g = |l: f32| oklch(l, 0.0, 0.0);
    let pick = |light: f32, d: f32| g(if dark { d } else { light });
    let c = &mut k.c;
    (c.page, c.bg_base) = (pick(1.0, 0.145), pick(1.0, 0.145));
    c.bg_deep = pick(0.985, 0.175);
    (c.layer_01, c.layer_02, c.layer_03) = (pick(0.97, 0.205), pick(0.97, 0.269), pick(0.922, 0.32));
    (c.text_base, c.text_strong) = (pick(0.145, 0.985), pick(0.145, 0.985));
    (c.text_muted, c.text_weak) = (pick(0.51, 0.708), pick(0.51, 0.708));
    (c.border_base, c.border_weak, c.border_muted) = (pick(0.922, 0.269), pick(0.922, 0.269), pick(0.922, 0.269));
    let brand = if dark { Color::srgb(0x818cf8) } else { Color::srgb(0x6366f1) };
    (c.text_accent, c.icon_accent, c.border_focus) = (brand, brand, brand);
    (c.warning.fg, c.warning.icon) =
        if dark { (Color::srgb(0xfbbf24), Color::srgb(0xfbbf24)) } else { (Color::srgb(0xb45309), Color::srgb(0xb45309)) };
    (c.success.fg, c.success.icon) =
        if dark { (Color::srgb(0x34d399), Color::srgb(0x34d399)) } else { (Color::srgb(0x059669), Color::srgb(0x059669)) };
    k
}

pub fn brand(k: &Kit) -> Color {
    k.c.text_accent
}

pub fn sidebar(k: &Kit) -> Color {
    k.c.bg_deep
}

pub fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).mono()
}

pub fn gradient(e: El) -> El {
    e.linear_gradient(135.0, [(0.0, Color::srgb(0x1e3a8a)), (0.5, Color::srgb(0x4338ca)), (1.0, Color::srgb(0x7c3aed))])
}

pub fn logo(size: f32) -> El {
    gradient(row().size(size, size).radius(if size > 40.0 { 10.0 } else { 8.0 }).center())
        .child(icon(&LOGO, size * 0.65).color(Color::WHITE))
}

pub fn wordmark(k: &Kit, size: f32) -> El {
    text("CODEPAL").font(TextStyle::new(size, 600.0).tracking(size * 0.05)).color(k.c.text_base)
}

pub fn icon_button(k: &Kit, i: &'static Icon, label: &str, f: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    IconButton::new(i)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Regular)
        .label(label)
        .help(label)
        .on_press(f)
        .build(k)
        .key(label)
}

/// A small bordered button in the code font.
pub fn chip(k: &Kit, label: impl Into<String>, color: Color, f: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    let label: String = label.into();
    row()
        .key(label.clone())
        .role("button")
        .h(22.0)
        .px(8.0)
        .radius(6.0)
        .items_center()
        .fill(k.c.bg_base)
        .hover_fill(k.c.layer_02)
        .border(1.0, k.c.border_base)
        .focusable(true)
        .child(text(label).font(mono(10.5)).color(color))
        .on_press(f)
}

pub fn pane_header(k: &Kit, title: &str, sub: Option<&str>) -> El {
    let title = text(title.to_owned()).font(TextStyle::new(11.0, 600.0).tracking(0.66)).color(k.c.text_muted).truncate();
    let mut names = row().grow(1.0).min_w(0.0).gap(6.0).items_center().child(title);
    if let Some(s) = sub {
        names = names.child(text(s.to_owned()).font(TextStyle::new(11.0, 400.0)).color(k.c.text_faint));
    }
    row().w_full().h(34.0).pl(12.0).pr(6.0).gap(2.0).items_center().child(names)
}

pub fn line(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_base)
}
