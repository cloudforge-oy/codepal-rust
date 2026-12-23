//! Skills (https://agentskills.io): folders with a SKILL.md that tell the model how to do one kind
//! of task. The model sees names and descriptions and reads the file when a task matches;
//! `/skill:name` in a message puts it in directly. Folders, rules and texts follow pi's (MIT).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::platform;

const MAX_FILE: u64 = 1_000_000;
/// Deeper than any real skill folder.
const MAX_DEPTH: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub file: PathBuf,
    /// `disable-model-invocation`: only for `/skill:name`.
    pub hidden: bool,
}

impl Skill {
    pub fn dir(&self) -> &Path {
        self.file.parent().unwrap_or(&self.file)
    }
}

/// The YAML between the opening and closing `---`, and the text after it.
fn split(text: &str) -> (&str, &str) {
    let text = text.trim_start_matches('\u{FEFF}');
    let Some(rest) = text.strip_prefix("---").and_then(|r| r.strip_prefix("\r\n").or(r.strip_prefix('\n'))) else { return ("", text) };
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (&rest[..at], &rest[at + line.len()..]);
        }
        at += line.len();
    }
    ("", text)
}

fn read(file: &Path) -> Option<String> {
    let meta = std::fs::metadata(file).ok()?;
    if meta.is_file() && meta.len() <= MAX_FILE { std::fs::read_to_string(file).ok() } else { None }
}

/// `None` for a file that is not a skill: no description, or front matter that is not YAML.
fn load_file(file: &Path) -> Option<Skill> {
    let text = read(file)?;
    let meta: serde_yaml_ng::Value = serde_yaml_ng::from_str(split(&text).0).ok()?;
    let field = |k: &str| meta.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    let folder = file.parent()?.file_name()?.to_string_lossy().into_owned();
    Some(Skill {
        name: field("name").unwrap_or(folder),
        description: field("description")?,
        file: file.to_owned(),
        hidden: meta.get("disable-model-invocation").and_then(|v| v.as_bool()) == Some(true),
    })
}

/// The skill files under a skills folder: a folder with a SKILL.md is one skill and not searched
/// further; .md files directly in the skills folder count too.
fn files(dir: &Path, depth: usize, seen: &mut HashSet<PathBuf>, ignored: &mut Vec<Gitignore>, out: &mut Vec<PathBuf>) {
    // Links can lead back up.
    if !std::fs::canonicalize(dir).is_ok_and(|real| seen.insert(real)) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    let mut rules = GitignoreBuilder::new(dir);
    for name in [".gitignore", ".ignore", ".fdignore"] {
        rules.add(dir.join(name));
    }
    ignored.push(rules.build().unwrap_or_else(|_| Gitignore::empty()));
    // The innermost folder with a matching rule decides.
    let skipped = |path: &Path, is_dir: bool| {
        let found = ignored.iter().rev().map(|g| g.matched(path, is_dir)).find(|m| !m.is_none());
        found.is_some_and(|m| m.is_ignore())
    };
    let own = dir.join("SKILL.md");
    if own.is_file() && !skipped(&own, false) {
        out.push(own);
    } else {
        let mut dirs = Vec::new();
        for path in entries {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let is_dir = path.is_dir();
            if name.starts_with('.') || name == "node_modules" || skipped(&path, is_dir) {
                continue;
            }
            if is_dir {
                dirs.push(path);
            } else if depth == 0 && name.ends_with(".md") {
                out.push(path);
            }
        }
        for d in dirs.into_iter().filter(|_| depth < MAX_DEPTH) {
            files(&d, depth + 1, seen, ignored, out);
        }
    }
    ignored.pop();
}

fn skill_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    files(dir, 0, &mut HashSet::new(), &mut Vec::new(), &mut out);
    out
}

/// Skill folders the opened project brings: its own, and `.agents/skills` up to the repository's
/// root. `~/.agents/skills` is the user's, whatever folder is open.
fn project_dirs(cwd: &Path, home: &Path) -> Vec<PathBuf> {
    let repo = cwd.ancestors().find(|d| d.join(".git").exists());
    let up = cwd.ancestors().take_while(|d| repo.is_none_or(|r| d.starts_with(r)));
    let users = home.join(".agents/skills");
    std::iter::once(cwd.join(".pi/skills")).chain(up.map(|d| d.join(".agents/skills")).filter(|d| *d != users)).collect()
}

/// The skill files a project brings along. They steer the agent, so they need the user's trust.
pub fn project_files(cwd: &Path, home: &Path) -> Vec<PathBuf> {
    project_dirs(cwd, home).iter().flat_map(|d| skill_files(d)).collect()
}

/// Those files and everything beside a SKILL.md: scripts and references steer the agent as well.
/// `None` when there are too many to look at, as when a link leads out to the whole disk.
pub fn project_contents(cwd: &Path, home: &Path) -> Option<Vec<PathBuf>> {
    const MAX: usize = 10_000;
    let mut seen = 0;
    let mut out = Vec::new();
    for file in project_files(cwd, home) {
        if file.file_name().is_some_and(|n| n == "SKILL.md") {
            let dir = file.parent().unwrap_or(&file);
            let all = ignore::WalkBuilder::new(dir).standard_filters(false).follow_links(true).sort_by_file_path(Path::cmp).build();
            // The walk itself ends links that lead back up, with an error.
            for entry in all {
                seen += 1;
                if seen > MAX {
                    return None;
                }
                out.extend(entry.ok().map(|e| e.into_path()).filter(|p| p.is_file()));
            }
        } else {
            out.push(file);
        }
    }
    Some(out)
}

/// All skills; of two with one name the first counts, the project's before the user's.
pub fn load(cwd: &Path, home: &Path, data: &Path, trusted: bool) -> Vec<Skill> {
    let project = if trusted { project_files(cwd, home) } else { Vec::new() };
    let users = [data.join("skills"), home.join(".agents/skills")];
    let mut out: Vec<Skill> = Vec::new();
    for skill in project.into_iter().chain(users.iter().flat_map(|d| skill_files(d))).filter_map(|f| load_file(&f)) {
        if !out.iter().any(|s| s.name == skill.name) {
            out.push(skill);
        }
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// The system prompt's list of skills; empty without any.
pub fn prompt(skills: &[Skill]) -> String {
    let items: String = skills
        .iter()
        .filter(|s| !s.hidden)
        .map(|s| {
            let (name, about, file) = (escape(&s.name), escape(&s.description), escape(&s.file.display().to_string()));
            format!(
                "  <skill>\n    <name>{name}</name>\n    <description>{about}</description>\n    <location>{file}</location>\n  </skill>\n"
            )
        })
        .collect();
    if items.is_empty() {
        return items;
    }
    format!(
        "\n\nThe following skills provide specialized instructions for specific tasks.\n\
         Use the read tool to load a skill's file when the task matches its description.\n\
         Resolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool calls.\n\n\
         <available_skills>\n{items}</available_skills>"
    )
}

/// `/skill:name request` becomes the skill's text followed by the request. Anything else, also an
/// unknown name, stays as it is.
pub fn expand(text: &str, skills: &[Skill]) -> String {
    let Some(rest) = text.strip_prefix("/skill:") else { return text.to_owned() };
    let (name, request) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let found = skills.iter().find(|s| s.name == name).and_then(|s| Some((s, read(&s.file)?)));
    let Some((skill, content)) = found else { return text.to_owned() };
    let block = format!(
        "<skill name=\"{}\" location=\"{}\">\nReferences are relative to {}.\n\n{}\n</skill>",
        skill.name,
        skill.file.display(),
        skill.dir().display(),
        split(&content).1.trim()
    );
    let request = request.trim();
    if request.is_empty() { block } else { format!("{block}\n\n{request}") }
}

/// Whether `file` belongs to a skill, links followed: the model may read those without asking.
pub fn owns(skills: &[Skill], file: &Path) -> bool {
    skills.iter().any(|s| match s.file.file_name() {
        // A lone .md file is a skill by itself; its folder holds other things.
        Some(name) if name == "SKILL.md" => platform::canonicalize(s.dir()).is_ok_and(|d| file.starts_with(d)),
        _ => platform::canonicalize(&s.file).is_ok_and(|f| file == f),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn folders_names_and_trust() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, data) = (tmp.path().join("home"), tmp.path().join("data"));
        let (repo, cwd) = (tmp.path().join("repo"), tmp.path().join("repo/sub"));
        let md = |name: &str, about: &str| format!("---\nname: {name}\ndescription: >\n  {about}\n  more\n---\nBody of {name}\n");
        add(home.join(".agents/skills/deep/pdf/SKILL.md"), &md("pdf", "Reads <PDF>"));
        add(home.join(".agents/skills/deep/pdf/nested/SKILL.md"), &md("nested", "inside another skill"));
        add(home.join(".agents/skills/shared/SKILL.md"), &md("shared", "the user's"));
        add(home.join(".agents/skills/none/SKILL.md"), "---\nname: none\n---\nno description");
        add(home.join(".agents/skills/broken/SKILL.md"), "---\n: [\n---\n");
        add(home.join(".agents/skills/skip/SKILL.md"), &md("skip", "ignored"));
        add(home.join(".agents/skills/.gitignore"), "skip/\n");
        add(data.join("skills/lone.md"), "---\nname: lone\ndescription: one file\ndisable-model-invocation: true\n---\nLone body");
        add(data.join("skills/README.md"), "# not a skill");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        add(repo.join(".agents/skills/shared/SKILL.md"), &md("shared", "the project's"));
        add(cwd.join(".pi/skills/unnamed/SKILL.md"), "---\r\ndescription: takes the folder's name\r\n---\r\nx");
        std::fs::create_dir_all(home.join(".git")).unwrap();
        add(tmp.path().join(".agents/skills/outside/SKILL.md"), &md("outside", "above the repository"));

        let names = |trusted| load(&cwd, &home, &data, trusted).into_iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names(false), ["lone", "pdf", "shared"]);
        assert_eq!(names(true), ["unnamed", "shared", "lone", "pdf"]);
        assert_eq!(project_files(&cwd, &home).len(), 2);
        add(cwd.join(".pi/skills/unnamed/scripts/run.sh"), "echo");
        assert_eq!(project_contents(&cwd, &home).unwrap().len(), 3, "a skill's scripts count for trust");
        #[cfg(unix)]
        for i in 0..9 {
            std::os::unix::fs::symlink(".", cwd.join(format!(".pi/skills/loop{i}"))).unwrap();
        }
        assert_eq!(project_files(&cwd, &home).len(), 2, "links in circles end");
        assert_eq!(project_files(&home, &home), Vec::<PathBuf>::new(), "the user's own skills are not a project's");

        let skills = load(&cwd, &home, &data, true);
        assert!(skills[1].description.starts_with("the project's"));
        let p = prompt(&skills);
        assert!(p.contains("Reads &lt;PDF&gt; more") && !p.contains("lone"), "{p}");
        assert_eq!(prompt(&[]), "");
        let e = expand("/skill:lone do it", &skills);
        assert!(e.contains("\n\nLone body\n</skill>\n\ndo it") && !e.contains("description:"), "{e}");
        assert_eq!(expand("/skill:nope x", &skills), "/skill:nope x");

        let real = |p: PathBuf| platform::canonicalize(&p).unwrap();
        assert!(owns(&skills, &real(home.join(".agents/skills/deep/pdf/nested/SKILL.md"))));
        assert!(owns(&skills, &real(data.join("skills/lone.md"))) && !owns(&skills, &real(data.join("skills/README.md"))));
    }
}
