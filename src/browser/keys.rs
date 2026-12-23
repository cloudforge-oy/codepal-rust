//! Keys as Chrome's input events describe them (a US keyboard).

use serde_json::{Value, json};

pub const ALT: u32 = 1;
pub const CONTROL: u32 = 2;
pub const META: u32 = 4;
pub const SHIFT: u32 = 8;

pub struct Key {
    key: String,
    code: String,
    vk: u32,
    text: Option<String>,
    pub modifier: u32,
}

const NAMED: [(&str, u32, Option<&str>); 22] = [
    ("Enter", 13, Some("\r")),
    ("Tab", 9, None),
    ("Escape", 27, None),
    ("Backspace", 8, None),
    ("Delete", 46, None),
    ("Insert", 45, None),
    ("ArrowLeft", 37, None),
    ("ArrowUp", 38, None),
    ("ArrowRight", 39, None),
    ("ArrowDown", 40, None),
    ("Home", 36, None),
    ("End", 35, None),
    ("PageUp", 33, None),
    ("PageDown", 34, None),
    ("CapsLock", 20, None),
    ("ContextMenu", 93, None),
    ("Shift", 16, None),
    ("Control", 17, None),
    ("Alt", 18, None),
    ("Meta", 91, None),
    ("PrintScreen", 44, None),
    ("Pause", 19, None),
];
/// Character with and without Shift, its code and key number.
const SIGNS: [(char, char, &str, u32); 21] = [
    ('0', ')', "Digit0", 48),
    ('1', '!', "Digit1", 49),
    ('2', '@', "Digit2", 50),
    ('3', '#', "Digit3", 51),
    ('4', '$', "Digit4", 52),
    ('5', '%', "Digit5", 53),
    ('6', '^', "Digit6", 54),
    ('7', '&', "Digit7", 55),
    ('8', '*', "Digit8", 56),
    ('9', '(', "Digit9", 57),
    ('`', '~', "Backquote", 192),
    ('-', '_', "Minus", 189),
    ('=', '+', "Equal", 187),
    ('[', '{', "BracketLeft", 219),
    (']', '}', "BracketRight", 221),
    ('\\', '|', "Backslash", 220),
    (';', ':', "Semicolon", 186),
    ('\'', '"', "Quote", 222),
    (',', '<', "Comma", 188),
    ('.', '>', "Period", 190),
    ('/', '?', "Slash", 191),
];

/// One key by name ("Enter", "arrowleft") or character.
pub fn key(name: &str) -> Option<Key> {
    let name = match name {
        " " => "Space",
        "\n" => "Enter",
        "\t" => "Tab",
        n if n.eq_ignore_ascii_case("ControlOrMeta") => {
            if cfg!(target_os = "macos") {
                "Meta"
            } else {
                "Control"
            }
        }
        n => n,
    };
    let make = |key: &str, code: &str, vk, text: Option<&str>| {
        let modifier = match key {
            "Shift" => SHIFT,
            "Control" => CONTROL,
            "Alt" => ALT,
            "Meta" => META,
            _ => 0,
        };
        Some(Key { key: key.into(), code: code.into(), vk, text: text.map(str::to_owned), modifier })
    };
    if let Some((n, vk, text)) = NAMED.iter().find(|k| k.0.eq_ignore_ascii_case(name)) {
        let code = if matches!(*n, "Shift" | "Control" | "Alt" | "Meta") { format!("{n}Left") } else { (*n).into() };
        return make(n, &code, *vk, *text);
    }
    if name.eq_ignore_ascii_case("Space") {
        return make(" ", "Space", 32, Some(" "));
    }
    if let Some(n) = name.strip_prefix(['F', 'f']).and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
        return make(&format!("F{n}"), &format!("F{n}"), 111 + n, None);
    }
    let mut chars = name.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    if c.is_ascii_alphabetic() {
        let upper = c.to_ascii_uppercase();
        return make(name, &format!("Key{upper}"), upper as u32, Some(name));
    }
    match SIGNS.iter().find(|s| s.0 == c || s.1 == c) {
        Some(s) => make(name, s.2, s.3, Some(name)),
        None => make(name, "", 0, Some(name)),
    }
}

/// "Control+Shift+A" as the modifiers and the key; "+" itself is a key.
pub fn chord(text: &str) -> Option<Vec<Key>> {
    let mut names: Vec<&str> = text.split('+').collect();
    if text == "+" || text.ends_with("++") {
        names.truncate(names.len() - 2);
        names.push("+");
    }
    let keys: Vec<Key> = names.into_iter().map(key).collect::<Option<_>>()?;
    let (_, held) = keys.split_last()?;
    held.iter().all(|k| k.modifier != 0).then_some(keys)
}

impl Key {
    pub fn down(&self, modifiers: u32) -> Value {
        // With Control, Alt or Meta held a key is a command, not a letter.
        let text = self.text.as_deref().filter(|_| modifiers & (CONTROL | ALT | META) == 0);
        let mut v = json!({
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "modifiers": modifiers | self.modifier,
        });
        if let Some(t) = text {
            v["text"] = t.into();
        }
        v
    }

    pub fn up(&self, modifiers: u32) -> Value {
        json!({ "type": "keyUp", "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "modifiers": modifiers & !self.modifier })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_chords() {
        assert_eq!(key("arrowleft").unwrap().vk, 37);
        assert_eq!(key("f12").unwrap().code, "F12");
        assert_eq!(key("a").unwrap().down(0)["text"], "a");
        assert_eq!(key("?").unwrap().code, "Slash");
        assert_eq!(key("ä").unwrap().down(0)["text"], "ä");
        assert!(key("Nope").is_none() && key("").is_none());
        let chord_ = chord("Control+Shift+A").unwrap();
        assert_eq!(chord_.len(), 3);
        assert_eq!(chord_[2].down(CONTROL | SHIFT)["type"], "rawKeyDown");
        assert_eq!(chord("+").unwrap()[0].key, "+");
        assert_eq!(chord("Control++").unwrap().len(), 2);
        assert!(chord("a+b").is_none());
    }
}
