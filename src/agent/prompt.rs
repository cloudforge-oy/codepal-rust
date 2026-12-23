//! The system prompt: pi's rules for the four tools (MIT), CodePal's own paragraph, and the
//! project's AGENTS.md / CLAUDE.md files.

use std::path::Path;

use crate::codemode;
use crate::skills::{self, Skill};

const BASE: &str = "You are CodePal, a coding agent inside a desktop app that pairs this chat with a code editor. \
Help users inspect files, run commands, and modify code. \
The user's workspace is the current working directory; files you create or change open \
in their editor, so keep edits focused. A user message may end with an <editor-context> \
block naming the file they have open and any text they selected — treat it as what \
\"this file\" or \"this code\" refers to. Be direct and concise.

<tools>
- read: Read file contents
- bash: Execute bash commands (ls, grep, find, etc.)
- edit: Make precise file edits with exact text replacement, including multiple disjoint edits in one call
- write: Create or overwrite files{tools}

Additional tools may be available.
</tools>

<rules>
- Use bash for file operations like ls, rg, find
- Use read to examine files instead of cat or sed.
- Use edit for targeted changes. Batch changes to one file in a single call.
- Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.
- Use write only for new files or complete rewrites.
{rules}- Be concise in your responses
- Show file paths clearly when working with files
</rules>";

const CONTEXT_FILES: [&str; 3] = ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"];
const MAX_CONTEXT_FILE: u64 = 256 * 1024;

/// One context file per folder, from the file system root down to `cwd`.
fn context(cwd: &Path) -> Vec<(String, String)> {
    let mut found: Vec<_> = cwd
        .ancestors()
        .filter_map(|dir| {
            CONTEXT_FILES.iter().find_map(|name| {
                let path = dir.join(name);
                let meta = std::fs::metadata(&path).ok()?;
                if !meta.is_file() || meta.len() > MAX_CONTEXT_FILE {
                    return None;
                }
                let text = std::fs::read_to_string(&path).ok()?;
                Some((path.display().to_string(), text.trim_start_matches('\u{FEFF}').to_owned()))
            })
        })
        .collect();
    found.reverse();
    found
}

pub struct Parts<'a> {
    pub cwd: &'a Path,
    pub skills: &'a [Skill],
    pub browser: bool,
    pub codemode: bool,
    /// MCP servers whose tools only scripts can call: name and one line about it.
    pub servers: &'a [(String, String)],
}

/// The servers in at most `MAX_SERVERS` characters, their descriptions cut first.
fn servers(list: &[(String, String)]) -> String {
    const MAX_SERVERS: usize = 4096;
    let mut out = String::new();
    for (i, (name, about)) in list.iter().enumerate() {
        let about: String = about.chars().take(250).collect();
        let line = if about.is_empty() { format!("\n- {name} (codemode)") } else { format!("\n- {name} (codemode): {about}") };
        if out.len() + line.len() > MAX_SERVERS {
            out.push_str(&format!("\n- … {} more; find their tools with searchTools()", list.len() - i));
            break;
        }
        out.push_str(&line);
    }
    out
}

pub fn system(p: &Parts) -> String {
    let mut tools = String::new();
    if p.browser {
        tools.push_str("\n- browser: Browse web pages: open, snapshot, click, fill, screenshot");
    }
    let mut rules = String::new();
    if p.codemode {
        tools.push_str("\n- codemode: Run JavaScript that calls other tools");
        rules = format!("- {}\n", codemode::RULE);
    }
    let mut out = BASE.replace("{tools}", &tools).replace("{rules}", &rules);
    let files = context(p.cwd);
    if !files.is_empty() {
        out.push_str("\n\n<project_context>\nProject-specific instructions and guidelines:");
        for (path, text) in files {
            out.push_str(&format!("\n\n<project_instructions path=\"{path}\">\n{text}\n</project_instructions>"));
        }
        out.push_str("\n</project_context>");
    }
    out.push_str(&skills::prompt(p.skills));
    if !p.servers.is_empty() {
        let list = servers(p.servers);
        out.push_str(&format!(
            "\n\n<mcp_servers>\nMCP servers whose tools are not declared to you. Call the tools of `codemode` servers from codemode scripts.{list}\n</mcp_servers>"
        ));
    }
    out.push_str(&format!("\n\n<cwd>\n{}\n</cwd>", p.cwd.display()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_files_from_the_outside_in() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("a/b");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "OUTER").unwrap();
        std::fs::write(inner.join("CLAUDE.md"), "INNER").unwrap();
        std::fs::write(inner.join("AGENTS.md"), "PREFERRED").unwrap();
        let servers = [("mcp__a".to_owned(), "Sums".to_owned()), ("mcp__b".to_owned(), String::new())];
        let parts = Parts { cwd: &inner, skills: &[], browser: false, codemode: false, servers: &[] };
        let s = system(&parts);
        assert!(!s.contains("codemode") && !s.contains("- browser") && !s.contains('{'));
        let full = system(&Parts { browser: true, codemode: true, servers: &servers, ..parts });
        assert!(
            full.contains("- codemode: ")
                && full.contains("- browser: ")
                && full.contains("- mcp__a (codemode): Sums\n- mcp__b (codemode)\n")
        );
        assert!(s.find("OUTER").unwrap() < s.find("PREFERRED").unwrap());
        assert!(!s.contains("INNER"));
    }
}
