//! Exact-text replacement with a fuzzy fallback, a port of pi's edit-diff.js (MIT): every edit
//! is matched against the original file; when an exact match fails, matching ignores trailing
//! whitespace and typographic quotes, dashes and spaces, and untouched lines keep their bytes.

use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub old: String,
    pub new: String,
}

struct Match {
    index: usize,
    start: usize,
    len: usize,
    new: String,
}

#[derive(Debug, PartialEq)]
pub struct Applied {
    pub content: String,
    /// 1-based, in the new file.
    pub first_changed_line: usize,
}

fn to_lf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn normalize_fuzzy(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let trimmed = nfkc.split('\n').map(str::trim_end).collect::<Vec<_>>().join("\n");
    trimmed
        .chars()
        .map(|c| match c {
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}

/// (start, len, was fuzzy); positions refer to the fuzzy-normalized text in the fuzzy case.
fn find(content: &str, old: &str) -> Option<(usize, usize, bool)> {
    if let Some(i) = content.find(old) {
        return Some((i, old.len(), false));
    }
    let old = normalize_fuzzy(old);
    if old.is_empty() {
        return None;
    }
    normalize_fuzzy(content).find(&old).map(|i| (i, old.len(), true))
}

fn replace(content: &str, matches: &[Match], offset: usize) -> String {
    let mut out = content.to_owned();
    for m in matches.iter().rev() {
        let at = m.start - offset;
        out.replace_range(at..at + m.len, &m.new);
    }
    out
}

/// Rewrites only the lines the matches touch from `base`; every other line is copied from
/// `original`. Both have the same number of lines.
fn overlay(original: &str, base: &str, matches: Vec<Match>) -> Result<String, String> {
    let originals: Vec<&str> = original.split_inclusive('\n').collect();
    let mut spans = Vec::new();
    let mut at = 0;
    for line in base.split_inclusive('\n') {
        spans.push(at..at + line.len());
        at += line.len();
    }
    if originals.len() != spans.len() {
        return Err("Cannot preserve unchanged lines because the base content has a different line count.".into());
    }
    let mut groups: Vec<(usize, usize, Vec<Match>)> = Vec::new();
    for m in matches {
        let outside = || "Replacement range is outside the base content.".to_owned();
        let first = spans.iter().position(|s| s.contains(&m.start)).ok_or_else(outside)?;
        let last = (first..spans.len()).find(|&i| spans[i].end >= m.start + m.len).ok_or_else(outside)?;
        match groups.last_mut() {
            Some(g) if first < g.1 => {
                g.1 = g.1.max(last + 1);
                g.2.push(m);
            }
            _ => groups.push((first, last + 1, vec![m])),
        }
    }
    let mut out = String::new();
    let mut line = 0;
    for (first, end, matches) in groups {
        out.extend(originals[line..first].iter().copied());
        let (from, to) = (spans[first].start, spans[end - 1].end);
        out.push_str(&replace(&base[from..to], &matches, from));
        line = end;
    }
    out.extend(originals[line..].iter().copied());
    Ok(out)
}

/// Applies `edits` to a file's text, keeping its BOM and line endings.
pub fn apply(raw: &str, edits: &[Edit], path: &str) -> Result<Applied, String> {
    if edits.is_empty() {
        return Err("Edit tool input is invalid. edits must contain at least one replacement.".into());
    }
    let single = edits.len() == 1;
    let (bom, text) = match raw.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", raw),
    };
    let crlf = text.find('\n').is_some_and(|i| i > 0 && text.as_bytes()[i - 1] == b'\r');
    let content = to_lf(text);
    let edits: Vec<Edit> = edits.iter().map(|e| Edit { old: to_lf(&e.old), new: to_lf(&e.new) }).collect();
    if let Some(i) = edits.iter().position(|e| e.old.is_empty()) {
        return Err(if single {
            format!("oldText must not be empty in {path}.")
        } else {
            format!("edits[{i}].oldText must not be empty in {path}.")
        });
    }

    let fuzzy = edits.iter().any(|e| find(&content, &e.old).is_some_and(|m| m.2));
    let base = if fuzzy { normalize_fuzzy(&content) } else { content.clone() };
    let counting = normalize_fuzzy(&base);
    let mut matches = Vec::new();
    for (i, e) in edits.iter().enumerate() {
        let Some((start, len, _)) = find(&base, &e.old) else {
            return Err(if single {
                format!("Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines.")
            } else {
                format!("Could not find edits[{i}] in {path}. The oldText must match exactly including all whitespace and newlines.")
            });
        };
        let needle = normalize_fuzzy(&e.old);
        // An all-whitespace oldText normalizes to nothing: count it as written.
        let n = if needle.is_empty() { base.matches(&e.old).count() } else { counting.matches(&needle).count() };
        if n > 1 {
            return Err(if single {
                format!(
                    "Found {n} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
                )
            } else {
                format!(
                    "Found {n} occurrences of edits[{i}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
                )
            });
        }
        matches.push(Match { index: i, start, len, new: e.new.clone() });
    }
    matches.sort_by_key(|m| m.start);
    for pair in matches.windows(2) {
        if pair[0].start + pair[0].len > pair[1].start {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                pair[0].index, pair[1].index
            ));
        }
    }
    let updated = if fuzzy { overlay(&content, &base, matches)? } else { replace(&base, &matches, 0) };
    if updated == content {
        return Err(format!("No changes made to {path}. The replacement produced identical content."));
    }
    let first_changed_line = first_changed_line(&content, &updated);
    let ended = restore_line_ends(text, &updated, crlf);
    Ok(Applied { content: format!("{bom}{ended}"), first_changed_line })
}

/// Gives `updated` the line ends of `original`. In a file that mixes them, the lines before and
/// after the changed part keep their own, and that part takes the file's first kind.
fn restore_line_ends(original: &str, updated: &str, crlf: bool) -> String {
    let old: Vec<&str> = original.split_inclusive('\n').collect();
    let new: Vec<&str> = updated.split_inclusive('\n').collect();
    let same = |(a, b): &(&&str, &&str)| to_lf(a) == **b;
    let first = old.iter().zip(&new).take_while(same).count();
    let room = old.len().min(new.len()) - first;
    let last = old.iter().rev().zip(new.iter().rev()).take(room).take_while(same).count();
    let middle = new[first..new.len() - last].concat();
    let middle = if crlf { middle.replace('\n', "\r\n") } else { middle };
    format!("{}{middle}{}", old[..first].concat(), old[old.len() - last..].concat())
}

/// 1-based line in `new` where it first differs from `old`.
pub fn first_changed_line(old: &str, new: &str) -> usize {
    let same = old.lines().zip(new.lines()).take_while(|(a, b)| a == b).count();
    (same + 1).min(new.lines().count().max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(old: &str, new: &str) -> Edit {
        Edit { old: old.into(), new: new.into() }
    }

    #[test]
    fn several_edits_match_the_original() {
        let r = apply("one\ntwo\nthree\n", &[e("three", "3"), e("one", "two two")], "f").unwrap();
        assert_eq!(r.content, "two two\ntwo\n3\n");
        assert_eq!(r.first_changed_line, 1);
    }

    #[test]
    fn mixed_line_ends_stay_around_the_change() {
        let r = apply("a\nb\r\nc\r\nd\ne\r\n", &[e("c", "C")], "f").unwrap();
        assert_eq!(r.content, "a\nb\r\nC\nd\ne\r\n");
    }

    #[test]
    fn keeps_bom_and_crlf() {
        let r = apply("\u{FEFF}a\r\nb\r\n", &[e("a\nb", "a\nc")], "f").unwrap();
        assert_eq!(r.content, "\u{FEFF}a\r\nc\r\n");
        assert_eq!(r.first_changed_line, 2);
    }

    #[test]
    fn fuzzy_match_leaves_other_lines_alone() {
        let r = apply("keep “this”  \nsay “hi”  \nend\t\n", &[e("say \"hi\"", "say bye")], "f").unwrap();
        assert_eq!(r.content, "keep “this”  \nsay bye\nend\t\n");
    }

    #[test]
    fn errors_name_the_problem() {
        let err = |edits: &[Edit]| apply("x x\nabcd\n", edits, "f").unwrap_err();
        assert!(err(&[e("nope", "y")]).contains("Could not find the exact text"));
        assert!(err(&[e("x", "y")]).contains("Found 2 occurrences"));
        assert!(err(&[e("", "y")]).contains("must not be empty"));
        assert!(err(&[e("abc", "1"), e("bcd", "2")]).contains("overlap"));
        assert!(err(&[e("abcd", "abcd")]).contains("No changes made"));
        assert!(err(&[]).contains("at least one"));
    }

    #[test]
    fn whitespace_only_old_text() {
        assert_eq!(apply("a\n\n\nb", &[e("\n\n\n", "\n")], "f").unwrap().content, "a\nb");
    }
}
