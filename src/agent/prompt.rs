//! The system prompt: pi's rules for the four tools (MIT), CodePal's own paragraph, and the
//! project's AGENTS.md / CLAUDE.md files.

use std::path::Path;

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
- write: Create or overwrite files

Additional tools may be available.
</tools>

<rules>
- Use bash for file operations like ls, rg, find
- Use read to examine files instead of cat or sed.
- Use edit for targeted changes. Batch changes to one file in a single call.
- Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.
- Use write only for new files or complete rewrites.
- Be concise in your responses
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

pub fn system(cwd: &Path) -> String {
    let mut out = BASE.to_owned();
    let files = context(cwd);
    if !files.is_empty() {
        out.push_str("\n\n<project_context>\nProject-specific instructions and guidelines:");
        for (path, text) in files {
            out.push_str(&format!("\n\n<project_instructions path=\"{path}\">\n{text}\n</project_instructions>"));
        }
        out.push_str("\n</project_context>");
    }
    out.push_str(&format!("\n\n<cwd>\n{}\n</cwd>", cwd.display()));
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
        let s = system(&inner);
        assert!(s.find("OUTER").unwrap() < s.find("PREFERRED").unwrap());
        assert!(!s.contains("INNER"));
    }
}
