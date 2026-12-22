//! The folder tree; folders are read when they open.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rune::{El, TextEdit, col, row, text};
use rune_kit::{Kit, TextInput, Tree, TreeItem, TreeModel};

use super::App;
use super::theme::{self, icon_button};
use crate::workspace::{self, Entry};

pub struct Explorer {
    pub tree: TreeModel<Entry>,
    expanded: BTreeSet<PathBuf>,
    /// Files the agent touched in this conversation.
    pub changed: BTreeSet<PathBuf>,
    /// Where "New file" goes.
    dir: PathBuf,
    new_file: Option<TextEdit>,
    pub error: Option<String>,
}

impl Default for Explorer {
    fn default() -> Self {
        Explorer {
            tree: TreeModel::new(),
            expanded: BTreeSet::new(),
            changed: BTreeSet::new(),
            dir: PathBuf::new(),
            new_file: None,
            error: None,
        }
    }
}

fn id(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Explorer {
    pub fn set_root(&mut self, root: &Path) {
        self.dir = root.to_owned();
        self.refresh(root);
    }

    pub fn refresh(&mut self, root: &Path) {
        let cursor = self.tree.cursor().map(str::to_owned);
        self.tree = TreeModel::new();
        self.error = None;
        self.fill(root, root, None);
        if let Some(c) = cursor.filter(|c| self.tree.contains(c)) {
            self.tree.select(&c);
        }
    }

    fn fill(&mut self, root: &Path, dir: &Path, parent: Option<&str>) {
        let entries = match workspace::list(root, dir) {
            Ok(e) => e,
            Err(e) => {
                if parent.is_none() {
                    self.error = Some(e);
                }
                return;
            }
        };
        for entry in entries {
            let (key, path, is_dir) = (id(&entry.path), entry.path.clone(), entry.dir);
            if is_dir {
                self.tree.insert_branch(parent, key.clone(), entry);
                let open = self.expanded.contains(&path);
                self.tree.set_expanded(&key, open);
                if open {
                    self.fill(root, &path, Some(&key));
                }
            } else {
                self.tree.insert(parent, key, entry);
            }
        }
    }

    fn toggle(&mut self, root: &Path, path: &str, open: bool) {
        let dir = PathBuf::from(path);
        self.dir.clone_from(&dir);
        if open {
            self.expanded.insert(dir);
        } else {
            self.expanded.remove(&dir);
        }
        self.refresh(root);
    }

    pub fn select(&mut self, path: &Path) {
        if self.tree.contains(&id(path)) {
            self.tree.select(&id(path));
        }
    }

    pub fn mark_changed(&mut self, root: &Path, path: &Path) {
        self.changed.insert(path.to_owned());
        self.expanded.extend(path.ancestors().skip(1).take_while(|p| *p != root).map(Path::to_owned));
        self.refresh(root);
    }

    pub fn start_new_file(&mut self, root: &Path) {
        if !self.dir.starts_with(root) || !self.dir.is_dir() {
            self.dir = root.to_owned();
        }
        self.new_file = Some(TextEdit::new(""));
    }
}

fn create(s: &mut App, tx: &mut rune::Tx) {
    let Some(edit) = s.explorer.new_file.take() else { return };
    let name = edit.text.trim();
    if name.is_empty() {
        return;
    }
    match workspace::create(&s.root, &s.explorer.dir, name) {
        Ok(path) => {
            let root = s.root.clone();
            s.explorer.expanded.extend(path.ancestors().skip(1).take_while(|p| *p != root).map(Path::to_owned));
            s.explorer.refresh(&root);
            if path.is_file() {
                s.open_file(&path, None, tx);
            }
        }
        Err(e) => s.chat.error(e),
    }
}

pub fn view(s: &App, k: &Kit) -> El {
    let title = s.root.file_name().map_or_else(|| "/".into(), |n| n.to_string_lossy().to_uppercase());
    let head = theme::pane_header(k, &title, None)
        .child(icon_button(k, &theme::NEW_FILE, "New file", |s: &mut App, tx| {
            s.explorer.start_new_file(&s.root.clone());
            tx.focus_when_shown("new-file-name", false);
        }))
        .child(icon_button(k, &theme::REFRESH, "Refresh", |s: &mut App, _| s.refresh_files()));
    let mut pane = col().key("explorer").w_full().h_full().min_h(0.0).fill(theme::sidebar(k)).child(head);
    if let Some(edit) = &s.explorer.new_file {
        let dir = s.explorer.dir.file_name().unwrap_or_default().to_string_lossy();
        let input = TextInput::new(edit)
            .label("New file name")
            .placeholder(format!("New file in {dir}/ — e.g. src/app.ts"))
            .on_edit_opt(|s: &mut App| s.explorer.new_file.as_mut())
            .on_submit(create)
            .on_key_preview(|s: &mut App, ev, _| {
                let escape = ev.key == rune::Key::Escape;
                if escape {
                    s.explorer.new_file = None;
                }
                escape
            })
            .width(None)
            .build(k)
            .key("new-file-name");
        pane = pane.child(row().w_full().px(8.0).mb(4.0).child(input));
    }
    if let Some(e) = &s.explorer.error {
        return pane.child(text(e.clone()).font(k.ty.small).color(k.c.danger.fg).wrap().px(14.0));
    }
    if s.explorer.tree.is_empty() {
        return pane.child(text("This folder is empty.").font(k.ty.small).color(k.c.text_muted).px(14.0).py(8.0));
    }
    let (changed, brand) = (s.explorer.changed.clone(), theme::brand(k));
    let tree = Tree::new(|s: &App| &s.explorer.tree, |s: &mut App| &mut s.explorer.tree, |e: &Entry| &e.name)
        .name("Files")
        .row(move |e, r| {
            let icon = match (e.dir, r.expanded == Some(true)) {
                (true, _) => &theme::FOLDER,
                (false, _) => &theme::FILE,
            };
            let item = TreeItem::new(e.name.clone()).icon(icon);
            if changed.contains(&e.path) { item.label_color(brand).dot(brand) } else { item }
        })
        .open_on_click(true)
        .on_open(|s: &mut App, id, tx| {
            let path = PathBuf::from(id);
            if path.is_dir() {
                return;
            }
            if let Some(parent) = path.parent() {
                s.explorer.dir = parent.to_owned();
            }
            s.open_file(&path, None, tx);
        })
        .on_toggle(|s: &mut App, id, open, _| {
            let root = s.root.clone();
            s.explorer.toggle(&root, id, open);
        })
        .scroll_bar(true)
        .build(s, k)
        .grow(1.0)
        .min_h(0.0);
    pane.child(col().w_full().grow(1.0).min_h(0.0).px(4.0).child(tree))
}
