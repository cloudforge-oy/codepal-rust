//! Output limits for tool results, matching pi's: 2000 lines or 50 KB, whichever is hit first.

pub const MAX_LINES: usize = 2000;
pub const MAX_BYTES: usize = 50 * 1024;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Limit {
    Lines,
    Bytes,
}

#[derive(Debug)]
pub struct Truncated {
    pub content: String,
    /// `None` when everything fit.
    pub by: Option<Limit>,
    pub lines: usize,
    pub total_lines: usize,
    /// Head: the first line alone is over the byte limit, so `content` is empty.
    /// Tail: `content` is only the end of the last line.
    pub partial_line: bool,
}

pub fn format_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes}B"),
        1024..1_048_576 => format!("{:.1}KB", bytes as f64 / 1024.0),
        _ => format!("{:.1}MB", bytes as f64 / 1_048_576.0),
    }
}

fn split(content: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = content.split('\n').collect();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// Keeps the first lines (file reads). Never returns a partial line.
pub fn head(content: &str) -> Truncated {
    let lines = split(content);
    let total = lines.len();
    if total <= MAX_LINES && content.len() <= MAX_BYTES {
        return Truncated { content: content.to_owned(), by: None, lines: total, total_lines: total, partial_line: false };
    }
    let (mut bytes, mut kept, mut by) = (0, 0, Limit::Lines);
    for line in lines.iter().take(MAX_LINES) {
        let cost = line.len() + usize::from(kept > 0);
        if bytes + cost > MAX_BYTES {
            by = Limit::Bytes;
            break;
        }
        bytes += cost;
        kept += 1;
    }
    Truncated { content: lines[..kept].join("\n"), by: Some(by), lines: kept, total_lines: total, partial_line: kept == 0 }
}

/// Keeps the last lines (command output).
pub fn tail(content: &str) -> Truncated {
    let lines = split(content);
    let total = lines.len();
    if total <= MAX_LINES && content.len() <= MAX_BYTES {
        return Truncated { content: content.to_owned(), by: None, lines: total, total_lines: total, partial_line: false };
    }
    let (mut bytes, mut kept, mut by) = (0, 0, Limit::Lines);
    for line in lines.iter().rev().take(MAX_LINES) {
        let cost = line.len() + usize::from(kept > 0);
        if bytes + cost > MAX_BYTES {
            by = Limit::Bytes;
            break;
        }
        bytes += cost;
        kept += 1;
    }
    if kept == 0 {
        let last = lines[total - 1];
        let mut start = last.len() - MAX_BYTES;
        while !last.is_char_boundary(start) {
            start += 1;
        }
        return Truncated { content: last[start..].to_owned(), by: Some(Limit::Bytes), lines: 1, total_lines: total, partial_line: true };
    }
    Truncated { content: lines[total - kept..].join("\n"), by: Some(by), lines: kept, total_lines: total, partial_line: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(head("a\nb\n").content, "a\nb\n");
        assert!(tail("a\nb").by.is_none());
    }

    #[test]
    fn line_limit_keeps_the_right_end() {
        let text = (1..=3000).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let (h, t) = (head(&text), tail(&text));
        assert_eq!((h.lines, h.by), (2000, Some(Limit::Lines)));
        assert!(h.content.starts_with("1\n") && h.content.ends_with("\n2000"));
        assert!(t.content.starts_with("1001\n") && t.content.ends_with("\n3000"));
    }

    #[test]
    fn one_huge_multibyte_line() {
        let text = "ä".repeat(MAX_BYTES);
        assert!(head(&text).partial_line && head(&text).content.is_empty());
        let t = tail(&text);
        assert!(t.partial_line && t.content.len() <= MAX_BYTES && t.content.chars().all(|c| c == 'ä'));
    }
}
