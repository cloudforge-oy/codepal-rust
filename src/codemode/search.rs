//! Ranks tools for `searchTools()`: BM25 over descriptions, with name matches weighing more.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

const K1: f64 = 1.2;
const B: f64 = 0.75;
const NAME: f64 = 3.0;
const NAMESPACE: f64 = 0.5;
const STOP: [&str; 20] =
    ["a", "an", "and", "are", "as", "at", "by", "for", "from", "in", "is", "it", "of", "on", "or", "that", "the", "this", "to", "with"];

pub struct Document {
    pub name: String,
    pub text: String,
    pub namespace: String,
}

/// Lowercase words, camelCase and snake_case split, plural and verb endings cut.
fn terms(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && lower) {
            words.push(String::new());
        }
        if c.is_alphanumeric() {
            words.last_mut().unwrap_or(&mut String::new()).extend(c.to_lowercase());
        }
        lower = c.is_lowercase() || c.is_ascii_digit();
    }
    words.retain(|w| !w.is_empty() && !STOP.contains(&w.as_str()));
    words.into_iter().map(stem).collect()
}

fn stem(word: String) -> String {
    for (end, with) in [("ies", "y"), ("ing", ""), ("ed", ""), ("es", ""), ("s", "")] {
        if let Some(base) = word.strip_suffix(end).filter(|b| b.len() >= 3 && !(end == "s" && b.ends_with('s'))) {
            return format!("{base}{with}").trim_end_matches('e').to_owned();
        }
    }
    if word.len() > 3 { word.trim_end_matches('e').to_owned() } else { word }
}

/// Descriptions and property names in a schema.
pub fn schema_text(schema: &Value, out: &mut String) {
    match schema {
        Value::Object(o) => {
            for (k, v) in o {
                if k == "description" {
                    out.push_str(v.as_str().unwrap_or(""));
                    out.push(' ');
                } else if k == "properties" {
                    out.extend(v.as_object().into_iter().flatten().map(|(name, _)| format!("{name} ")));
                }
                schema_text(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| schema_text(v, out)),
        _ => {}
    }
}

/// Indexes of the best matches, best first.
pub fn rank(query: &str, documents: &[Document], limit: usize) -> Vec<usize> {
    let wanted: HashSet<String> = terms(query).into_iter().collect();
    let sets: Vec<_> = documents
        .iter()
        .map(|d| {
            let mut counts: HashMap<String, f64> = HashMap::new();
            for t in terms(&d.text) {
                *counts.entry(t).or_default() += 1.0;
            }
            let set = |t: &str| terms(t).into_iter().collect::<HashSet<_>>();
            (set(&d.name), set(d.name.rsplit("__").next().unwrap_or("")), set(&d.namespace), counts.values().sum::<f64>(), counts)
        })
        .collect();
    let average = (sets.iter().map(|s| s.3).sum::<f64>() / sets.len().max(1) as f64).max(1.0);
    let idf: HashMap<&String, f64> = wanted
        .iter()
        .map(|t| {
            let n = sets.iter().filter(|s| s.0.contains(t) || s.2.contains(t) || s.4.contains_key(t)).count() as f64;
            (t, (1.0 + (sets.len() as f64 - n + 0.5) / (n + 0.5)).ln())
        })
        .collect();
    let bonus: f64 = idf.values().sum();
    let query = super::declare::identifier(&query.trim().to_lowercase());
    let mut found: Vec<(bool, usize, f64, usize)> = Vec::new();
    for (i, (name, local, namespace, length, counts)) in sets.iter().enumerate() {
        let norm = K1 * (1.0 - B + B * length / average);
        let (mut score, mut covered) = (0.0, 0);
        for t in &wanted {
            let count = counts.get(t).copied().unwrap_or(0.0);
            let weight =
                f64::from(name.contains(t)) * NAME + f64::from(namespace.contains(t)) * NAMESPACE + count * (K1 + 1.0) / (count + norm);
            covered += usize::from(weight > 0.0);
            score += idf[t] * weight;
        }
        if covered == 0 {
            continue;
        }
        if !local.is_empty() && local.is_subset(&wanted) {
            score += bonus;
        }
        let full = super::declare::identifier(&documents[i].name.to_lowercase());
        found.push((full == query || full.ends_with(&format!("__{query}")), covered, score, i));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.total_cmp(&a.2)).then(a.3.cmp(&b.3)));
    found.into_iter().take(limit).map(|f| f.3).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        let doc = |name: &str, text: &str| Document { name: name.into(), text: text.into(), namespace: "github".into() };
        let docs = [
            doc("mcp__gh__list_issues", "List issues in a repository"),
            doc("mcp__gh__create_issue", "Opens a new issue with a title and a body"),
            doc("mcp__gh__window", "A window"),
            doc("mcp__gh__capture", "Takes a screenshot of a window"),
        ];
        assert_eq!(rank("creating an issue", &docs, 8)[0], 1);
        assert_eq!(rank("screenshot window", &docs, 8)[0], 3, "covering more of the query wins");
        assert_eq!(rank("list-issues", &docs, 1), [0]);
        assert_eq!(rank("the", &docs, 8), Vec::<usize>::new());
        assert_eq!(rank("listIssues", &docs, 8)[0], 0);
    }
}
