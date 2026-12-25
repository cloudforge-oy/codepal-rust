//! Tabs over workspace files, in step with the agent's changes, and diff tabs.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use rune::{El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::diff::{DiffState, DiffView, FileDiff};
use rune_kit::syntax::lang_for_path;
use rune_kit::{CodeEditor, Kit};

use super::App;
use super::theme::{self, chip};
use crate::agent::FileChange;
use crate::workspace;

pub const KEY: &str = "editor";
/// Longer selections are cut before they go to the model.
const MAX_CONTEXT_CHARS: usize = 12_000;

#[allow(clippy::large_enum_variant)] // a handful of tabs, and most are files
pub enum Kind {
    File {
        edit: TextEdit,
        /// The text on disk as of the last load or save, with `\n` line ends.
        saved: String,
        crlf: bool,
        mtime: Option<SystemTime>,
        dirty: bool,
        /// Changed on disk while there were unsaved edits.
        conflict: bool,
        deleted: bool,
    },
    Diff(Box<DiffState>),
    /// Text that is in no file: a recording. It can be read and copied, not edited.
    Text(TextEdit),
}

pub struct Tab {
    pub id: u64,
    pub path: PathBuf,
    pub title: String,
    pub kind: Kind,
    /// CodePal's own mcp.json. It can hold keys, so the chat never offers it as context.
    pub private: bool,
    /// How far down the text is scrolled, so that the tab comes back as it was left. `None` after
    /// the caret was moved to a line: then that line is shown.
    scroll: Rc<Cell<Option<f32>>>,
}

#[derive(Default)]
pub struct Editor {
    pub tabs: Vec<Tab>,
    pub active: Option<u64>,
    last_id: u64,
}

/// What the chat sends along: the open file and the selected lines.
#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    pub file: String,
    /// First and last line, and the text.
    pub selection: Option<(usize, usize, String)>,
    language: &'static str,
}

impl Context {
    pub fn label(&self) -> String {
        match &self.selection {
            Some((a, b, _)) => format!("{}:{a}-{b}", self.file),
            None => self.file.clone(),
        }
    }

    /// The block the system prompt describes.
    pub fn block(&self) -> String {
        let mut out = format!("\n\n<editor-context>\nOpen file: {}", self.file);
        if let Some((a, b, text)) = &self.selection {
            let cut = text.char_indices().nth(MAX_CONTEXT_CHARS).map(|(i, _)| i);
            let note = if cut.is_some() { "\n… (selection truncated)" } else { "" };
            let shown = &text[..cut.unwrap_or(text.len())];
            out.push_str(&format!("\nSelected lines {a}-{b}:\n```{}\n{shown}{note}\n```", self.language));
        }
        out + "\n</editor-context>"
    }
}

/// `\n` line ends for the editor, and whether to put `\r\n` back when saving. A file that mixes
/// both keeps its bytes.
fn split_line_ends(text: String) -> (String, bool) {
    let crlf = text.matches("\r\n").count();
    if crlf > 0 && crlf == text.matches('\n').count() { (text.replace("\r\n", "\n"), true) } else { (text, false) }
}

fn line_start(text: &str, line: usize) -> usize {
    if line <= 1 { 0 } else { text.match_indices('\n').nth(line - 2).map_or(text.len(), |(i, _)| i + 1) }
}

impl Tab {
    fn is_file(&self) -> bool {
        matches!(self.kind, Kind::File { .. })
    }

    /// Replaces the text as one undoable step, so that Ctrl+Z reverts the agent.
    fn replace(&mut self, text: String, at: Option<SystemTime>) {
        if let Kind::File { edit, saved, crlf, mtime, dirty, conflict, deleted } = &mut self.kind {
            let (text, ends) = split_line_ends(text);
            if edit.text != text {
                let caret = edit.focus.min(text.len());
                let caret = (0..=caret).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
                edit.replace_text_recorded(text.clone());
                edit.set_caret(caret);
            }
            (*saved, *crlf, *mtime) = (text, ends, at);
            (*dirty, *conflict, *deleted) = (false, false, false);
        }
    }

    fn set_line(&mut self, line: usize) {
        if let Kind::File { edit, .. } = &mut self.kind {
            edit.set_caret(line_start(&edit.text, line));
            self.scroll.set(None);
        }
    }
}

impl Editor {
    pub fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active;
        self.tabs.iter_mut().find(|t| Some(t.id) == id)
    }

    fn file_mut(&mut self, path: &Path) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.is_file() && t.path == path)
    }

    pub fn is_dirty(&self, id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == id && matches!(t.kind, Kind::File { dirty: true, .. }))
    }

    pub fn any_dirty(&self) -> bool {
        self.tabs.iter().any(|t| self.is_dirty(t.id))
    }

    fn push(&mut self, root: &Path, path: &Path, title: String, kind: Kind) -> u64 {
        self.last_id += 1;
        let private = kind_is_file(&kind) && !path.starts_with(root);
        self.tabs.push(Tab { id: self.last_id, path: path.to_owned(), title, kind, private, scroll: Rc::default() });
        self.retitle(root);
        self.last_id
    }

    /// Two open files of one name show their folders.
    fn retitle(&mut self, root: &Path) {
        let names: Vec<_> = self.tabs.iter().filter(|t| t.is_file()).map(|t| t.path.file_name().map(ToOwned::to_owned)).collect();
        for t in self.tabs.iter_mut().filter(|t| t.is_file()) {
            let name = t.path.file_name().map(ToOwned::to_owned);
            let same = names.iter().filter(|n| **n == name).count();
            t.title = if same > 1 { workspace::relative(root, &t.path) } else { name.unwrap_or_default().to_string_lossy().into_owned() };
        }
    }

    pub fn open(&mut self, root: &Path, path: &Path, line: Option<usize>) -> Result<(), String> {
        let id = match self.file_mut(path) {
            Some(t) => t.id,
            None => {
                let loaded = workspace::load(path)?;
                let (text, crlf) = split_line_ends(loaded.content);
                let mut edit = TextEdit::new(text.clone());
                edit.set_caret(0);
                let kind = Kind::File { edit, saved: text, crlf, mtime: loaded.mtime, dirty: false, conflict: false, deleted: false };
                self.push(root, path, String::new(), kind)
            }
        };
        self.active = Some(id);
        if let (Some(line), Some(t)) = (line, self.active_mut()) {
            t.set_line(line);
        }
        Ok(())
    }

    pub fn open_text(&mut self, title: &str, text: String) {
        let mut edit = TextEdit::new(text);
        edit.set_caret(0);
        let id = self.push(Path::new(""), Path::new(title), title.into(), Kind::Text(edit));
        self.active = Some(id);
    }

    pub fn open_diff(&mut self, root: &Path, path: &Path, before: &str, after: &str, note: &str) {
        let shown = workspace::relative(root, path);
        let state = DiffState::new(vec![FileDiff::from_texts(shown, before, after)]);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let id = self.push(root, path, format!("{name} ({note})"), Kind::Diff(Box::new(state)));
        self.active = Some(id);
    }

    /// Shows the line the caret was moved to, if it was, in a tab that is already on screen.
    pub fn reveal(&self, tx: &mut Tx) {
        if let Some(t) = self.active().filter(|t| t.scroll.get().is_none()) {
            tx.scroll_center_unless_visible_in(page_key(t.id), "active-line");
        }
    }

    /// The text of an open file, unsaved edits included.
    pub fn text_of(&self, path: &Path) -> Option<&str> {
        self.tabs.iter().filter(|t| t.path == path).find_map(|t| match &t.kind {
            Kind::File { edit, .. } => Some(edit.text.as_str()),
            _ => None,
        })
    }

    pub fn save(&mut self) -> Result<(), String> {
        let Some(tab) = self.active_mut() else { return Ok(()) };
        let private = tab.private;
        if let Kind::File { edit, saved, crlf, mtime, dirty, conflict, deleted } = &mut tab.kind {
            let text = if *crlf { edit.text.replace('\n', "\r\n") } else { edit.text.clone() };
            *mtime = if private {
                crate::store::write_atomic(&tab.path, &text).map_err(|e| format!("Could not save {}: {e}", tab.path.display()))?;
                workspace::mtime(&tab.path)
            } else {
                workspace::save(&tab.path, &text)?
            };
            saved.clone_from(&edit.text);
            (*dirty, *conflict, *deleted) = (false, false, false);
        }
        Ok(())
    }

    /// Closes a tab, unsaved edits included: ask first.
    pub fn close(&mut self, id: u64) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.tabs.remove(i);
        if self.active == Some(id) {
            self.active = self.tabs.get(i.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
        }
    }

    /// The agent wrote a file: update its tab, flag one with unsaved edits, or open it.
    pub fn agent_changed(&mut self, root: &Path, change: &FileChange) {
        let on_disk = workspace::mtime(&change.path);
        let active = self.active;
        let Some(tab) = self.file_mut(&change.path) else {
            // Someone typing keeps the tab they are in.
            let typing = self.active().is_some_and(|t| matches!(&t.kind, Kind::File { edit, .. } if edit.focused));
            if self.open(root, &change.path, change.line).is_ok() && typing {
                self.active = active;
            }
            return;
        };
        if let Kind::File { dirty: true, conflict, mtime, .. } = &mut tab.kind {
            (*conflict, *mtime) = (true, on_disk);
            return;
        }
        let text = change.after.clone().or_else(|| workspace::load(&change.path).ok().map(|l| l.content));
        if let Some(text) = text {
            tab.replace(text, on_disk);
            if let Some(line) = change.line {
                tab.set_line(line);
            }
        }
    }

    /// Compares open files with the disk.
    pub fn revalidate(&mut self) {
        for tab in &mut self.tabs {
            let now = workspace::mtime(&tab.path);
            let Kind::File { mtime, dirty, conflict, deleted, .. } = &mut tab.kind else { continue };
            *deleted = now.is_none();
            if now.is_none() || now == *mtime {
                continue;
            }
            if *dirty {
                (*conflict, *mtime) = (true, now);
            } else if let Ok(l) = workspace::load(&tab.path) {
                tab.replace(l.content, l.mtime);
            }
        }
    }

    fn reload(&mut self) -> Result<(), String> {
        let Some(tab) = self.active_mut() else { return Ok(()) };
        let l = workspace::load(&tab.path)?;
        tab.replace(l.content, l.mtime);
        Ok(())
    }

    pub fn context(&self, root: &Path) -> Option<Context> {
        let tab = self.active().filter(|t| !t.private)?;
        let (edit, file) = match &tab.kind {
            Kind::File { edit, .. } => (edit, workspace::relative(root, &tab.path)),
            Kind::Text(edit) => (edit, format!("{} (not saved)", tab.title)),
            Kind::Diff(_) => return None,
        };
        let (a, b) = edit.range();
        let selection = (a != b).then(|| {
            // A selection that ends at a line's start does not include that line.
            let last = if edit.text[a..b].ends_with('\n') { b - 1 } else { b };
            (line_col(&edit.text, a).0, line_col(&edit.text, last).0, edit.text[a..b].to_owned())
        });
        let language = lang_for_path(&tab.path.to_string_lossy()).unwrap_or("");
        Some(Context { file, selection, language })
    }

    /// Caret position and language for the status bar.
    pub fn status(&self) -> Option<(String, &'static str)> {
        let tab = self.active()?;
        let lang = lang_for_path(&tab.path.to_string_lossy()).unwrap_or("plain text");
        match &tab.kind {
            Kind::File { edit, .. } | Kind::Text(edit) => {
                let (line, col) = line_col(&edit.text, edit.focus);
                Some((format!("Ln {line}, Col {col}"), lang))
            }
            Kind::Diff(_) => Some((String::new(), lang)),
        }
    }
}

/// The scrolling part of a file's tab.
fn page_key(id: u64) -> String {
    format!("file-{id}")
}

fn kind_is_file(kind: &Kind) -> bool {
    matches!(kind, Kind::File { .. })
}

fn line_col(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    (before.bytes().filter(|b| *b == b'\n').count() + 1, before[start..].chars().count() + 1)
}

fn edit_of(s: &mut App) -> Option<&mut TextEdit> {
    match &mut s.editor.active_mut()?.kind {
        Kind::File { edit, .. } | Kind::Text(edit) => Some(edit),
        Kind::Diff(_) => None,
    }
}

// ---------------------------------------------------------------- view
fn tab(k: &Kit, t: &Tab, active: bool) -> El {
    let id = t.id;
    let (dirty, deleted) = match &t.kind {
        Kind::File { dirty, deleted, .. } => (*dirty, *deleted),
        _ => (false, false),
    };
    let color = if active { k.c.text_base } else { k.c.text_muted };
    let mut label = text(t.title.clone()).font(TextStyle::new(12.5, 400.0)).color(color).truncate();
    if deleted {
        label = label.strike(0, t.title.len(), None);
    }
    let mut body = row().h_full().max_w(220.0).pl(12.0).pr(6.0).gap(6.0).items_center();
    if !t.is_file() {
        let mark = if matches!(t.kind, Kind::Diff(_)) { &theme::DIFF } else { &theme::RECORD };
        body = body.child(icon(mark, 12.0).color(theme::brand(k)));
    }
    let close = row()
        .key("close")
        .role("button")
        .label(format!("Close {}", t.title))
        .size(18.0, 18.0)
        .radius(6.0)
        .center()
        .hover_fill(k.c.layer_02)
        .child(if dirty { el().size(7.0, 7.0).radius(3.5).fill(color) } else { icon(&theme::CLOSE, 12.0).color(k.c.text_muted) })
        .on_press(move |s: &mut App| s.close_tab(id));
    let bar = el().w_full().h(2.0);
    let bar = if active { theme::gradient(bar) } else { bar };
    let mut tab = col()
        .key(format!("tab-{id}"))
        .role("tab")
        .label(t.title.clone())
        .h_full()
        .help(if matches!(t.kind, Kind::Text(_)) { format!("{} (not saved)", t.title) } else { t.path.display().to_string() })
        .child(bar)
        .child(body.grow(1.0).child(label).child(close))
        .on_press(move |s: &mut App, tx: &mut rune::Tx| {
            s.editor.active = Some(id);
            if let Some(path) = s.editor.active().filter(|t| t.is_file()).map(|t| t.path.clone()) {
                s.explorer.select(&path);
                tx.focus_when_shown(KEY, false);
            }
        })
        .on_middle_press(move |s: &mut App| s.close_tab(id));
    if active {
        tab = tab.fill(k.c.bg_base);
    }
    row().h_full().child(tab).child(el().w(1.0).h_full().fill(k.c.border_base))
}

fn notice(k: &Kit, t: &Tab) -> Option<El> {
    let Kind::File { conflict, deleted, .. } = &t.kind else { return None };
    let message = match (deleted, conflict) {
        (true, _) => format!("{} was deleted on disk. Saving will recreate it.", t.title),
        (_, true) => format!("{} changed on disk while you had unsaved edits.", t.title),
        _ => return None,
    };
    let warn = k.c.warning.fg;
    let mut bar = row()
        .key("notice")
        .w_full()
        .px(12.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .fill(warn.alpha(0.12))
        .child(text(message).font(TextStyle::new(12.5, 400.0)).color(warn).wrap().grow(1.0).min_w(0.0));
    if !deleted {
        bar = bar
            .child(chip(k, "Reload from disk", k.c.text_muted, |s, _| {
                if let Err(e) = s.editor.reload() {
                    s.chat.error(e);
                }
            }))
            .child(chip(k, "Keep mine", k.c.text_muted, |s, _| {
                if let Some(Tab { kind: Kind::File { conflict, .. }, .. }) = s.editor.active_mut() {
                    *conflict = false;
                }
            }));
    }
    Some(bar)
}

fn empty(k: &Kit) -> El {
    let key = |t: &'static str| {
        let cap = text(t).font(theme::mono(10.5)).color(k.c.text_base);
        row().px(5.0).py(1.0).radius(4.0).fill(k.c.layer_01).border(1.0, k.c.border_base).child(cap)
    };
    let hint = |t: &'static str| text(t).font(TextStyle::new(12.0, 400.0)).color(k.c.text_muted);
    let shortcut = |c: &'static str, what: &'static str| row().gap(5.0).items_center().child(key("Ctrl")).child(key(c)).child(hint(what));
    col()
        .key("editor-empty")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(8.0)
        .child(theme::logo(64.0))
        .child(theme::wordmark(k, 17.0))
        .child(hint("Open a file from the explorer, or ask CodePal to build something."))
        .child(
            col()
                .mt(14.0)
                .gap(6.0)
                .child(shortcut("S", "save"))
                .child(shortcut("L", "ask about the selection"))
                .child(shortcut("W", "close tab")),
        )
}

fn diff_of(s: &App) -> Option<&DiffState> {
    match &s.editor.active()?.kind {
        Kind::Diff(d) => Some(d),
        _ => None,
    }
}

pub fn view(s: &App, k: &Kit) -> El {
    let pane = col().key("editor-area").w_full().h_full().min_h(0.0).min_w(0.0).fill(k.c.bg_base);
    let Some(active) = s.editor.active() else { return pane.child(empty(k)) };
    let mut tabs = row().key("tabs").role("tablist").w_full().h(34.0).scroll_x().fill(theme::sidebar(k));
    for t in &s.editor.tabs {
        tabs = tabs.child(tab(k, t, t.id == active.id));
    }
    let mut pane = pane.child(tabs).child(theme::line(k));
    if let Some(n) = notice(k, active) {
        pane = pane.child(n);
    }
    match &active.kind {
        Kind::File { edit, .. } | Kind::Text(edit) => {
            // The gutter takes this layer; like Monaco's, it should match the page.
            let mut flat = k.clone();
            flat.c.layer_01 = k.c.bg_base;
            let code = CodeEditor::new(edit)
                .label(active.title.clone())
                .language_opt(lang_for_path(&active.path.to_string_lossy()).map(str::to_owned))
                .on_edit_opt(edit_of)
                .read_only(!active.is_file())
                .on_change(|s: &mut App, _| {
                    if let Some(Tab { kind: Kind::File { edit, saved, dirty, .. }, .. }) = s.editor.active_mut() {
                        *dirty = edit.text != *saved;
                    }
                })
                .on_input_selection(|_: &mut App, _| {}) // the context chip follows the selection
                .spellcheck(false)
                .scroll_bar(true)
                .plain()
                .build(&flat)
                .key(KEY);
            // The code editor scrolls up and down by itself only at a fixed height; here the pane does.
            let (key, scroll) = (page_key(active.id), active.scroll.clone());
            let left_at = scroll.get();
            let page = col()
                .key(key.clone())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |p| scroll.set(Some(p.offset[1])))
                .on_mount_any(move |tx| {
                    match left_at {
                        Some(y) => tx.scroll_to_instant(key.clone(), 0.0, y),
                        None => tx.scroll_center_unless_visible_in_instant(key.clone(), "active-line"),
                    }
                    tx.live_only();
                });
            pane.child(k.scroll_bar(page.child(code.grow(1.0).shrink_by(0.0))))
        }
        Kind::Diff(_) => {
            // The view only asks while a diff tab is active.
            let diff = DiffView::new(
                |s: &App| diff_of(s).expect("a diff tab is active"),
                |s: &mut App| match s.editor.active_mut().map(|t| &mut t.kind) {
                    Some(Kind::Diff(d)) => d,
                    _ => unreachable!("a diff tab is active"),
                },
            );
            pane.child(col().key(format!("diff-{}", active.id)).w_full().grow(1.0).min_h(0.0).child(diff.build(s, k).grow(1.0).min_h(0.0)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(content: &str) -> (tempfile::TempDir, PathBuf, Editor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, content).unwrap();
        let mut e = Editor::default();
        e.open(dir.path(), &path, None).unwrap();
        (dir, path, e)
    }

    fn edit(e: &mut Editor) -> &mut TextEdit {
        match &mut e.active_mut().unwrap().kind {
            Kind::File { edit, dirty, .. } => {
                *dirty = true;
                edit
            }
            _ => panic!(),
        }
    }

    #[test]
    fn saving_keeps_line_ends() {
        for content in ["a\r\nb\r\n", "a\nb", "a\r\nb\nc\r\n", "\u{FEFF}x\ttab\n"] {
            let (_dir, path, mut e) = open(content);
            e.save().unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }
    }

    #[test]
    fn agent_changes_are_undoable_and_never_overwrite_edits() {
        let (dir, path, mut e) = open("one\ntwo\n");
        let change = |after: &str| {
            std::fs::write(&path, after).unwrap();
            FileChange { path: path.clone(), before: None, after: Some(after.into()), line: Some(2) }
        };
        e.agent_changed(dir.path(), &change("one\n2\n"));
        assert_eq!(e.text_of(&path), Some("one\n2\n"));
        assert_eq!(e.status().unwrap().0, "Ln 2, Col 1");
        assert!(!e.any_dirty());
        edit(&mut e).insert("mine ");
        e.agent_changed(dir.path(), &change("theirs\n"));
        assert_eq!(e.text_of(&path), Some("one\nmine 2\n"));
        assert!(matches!(e.active().unwrap().kind, Kind::File { conflict: true, .. }));
        e.reload().unwrap();
        assert_eq!(e.text_of(&path), Some("theirs\n"));
    }

    #[test]
    fn disk_changes_are_noticed() {
        let (_dir, path, mut e) = open("a");
        std::fs::remove_file(&path).unwrap();
        e.revalidate();
        assert!(matches!(e.active().unwrap().kind, Kind::File { deleted: true, .. }));
        e.save().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a");
    }

    #[test]
    fn context_names_the_selected_lines_and_never_private_files() {
        let (dir, _, mut e) = open("one\ntwo\nthree\n");
        edit(&mut e).set_selection(4, 8);
        let c = e.context(dir.path()).unwrap();
        assert_eq!(c.label(), "a.rs:2-2");
        assert!(c.block().contains("Selected lines 2-2:\n```rust\ntwo\n"));
        // CodePal's mcp.json is outside the folder and can hold keys.
        let other = tempfile::tempdir().unwrap();
        let mcp = other.path().join("mcp.json");
        std::fs::write(&mcp, "{}").unwrap();
        e.open(dir.path(), &mcp, None).unwrap();
        assert_eq!(e.context(dir.path()), None);
    }
}
