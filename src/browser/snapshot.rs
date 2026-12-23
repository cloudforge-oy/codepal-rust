//! A page as text: Chrome's accessibility tree in the layout Playwright's snapshots have, with a
//! ref (`e3`) on every element the model can act on.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

/// One line of a snapshot and what is under it.
#[derive(Debug, Default, Clone)]
pub struct Node {
    pub role: String,
    pub name: String,
    pub states: Vec<String>,
    /// DOM node behind it, unique within its session.
    pub dom: Option<u64>,
    pub value: String,
    pub url: String,
    pub clickable: bool,
    /// `e3`; given by the caller of [`build`].
    pub reference: String,
    pub children: Vec<Node>,
}

const TEXT: &str = "text";

fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Chrome's internal role names as ARIA ones; `None` for wrappers that say nothing themselves.
fn role(chrome: &str) -> Option<String> {
    Some(match chrome {
        "RootWebArea"
        | "none"
        | "presentation"
        | "LabelText"
        | "MenuListPopup"
        | "strong"
        | "emphasis"
        | "mark"
        | "superscript"
        | "subscript"
        | "insertion"
        | "deletion"
        | "code"
        | "Ruby"
        | "Abbr"
        | "time"
        | "Legend"
        | "Figcaption"
        | "Pre"
        | "Section"
        | "DescriptionList"
        | "DescriptionListDetail"
        | "DescriptionListTerm"
        | "DisclosureTriangleGrouped"
        | "generic" => return None,
        "image" | "SvgRoot" => "img".into(),
        "DisclosureTriangle" => "button".into(),
        "Details" => "group".into(),
        "LayoutTable" => "table".into(),
        "LayoutTableRow" => "row".into(),
        "LayoutTableCell" | "gridcell" => "cell".into(),
        "RootPresentational" => return None,
        "Date" | "DateTime" | "InputTime" | "ColorWell" => "textbox".into(),
        "ComboBoxGrouping" | "ComboBoxMenuButton" | "ComboBoxSelect" | "TextFieldWithComboBox" => "combobox".into(),
        "EmbeddedObject" | "PluginObject" => "object".into(),
        r => {
            let mut c = r.chars();
            let first = c.next()?.to_lowercase();
            first.chain(c).collect()
        }
    })
}

/// DOM nodes that react to a click although their role does not say so: with a listener, or a
/// hand cursor that is not merely inherited. From `DOMSnapshot.captureSnapshot` with `cursor`.
pub fn clickable(capture: &Value) -> HashSet<u64> {
    let mut out = HashSet::new();
    let strings = &capture["strings"];
    for doc in capture["documents"].as_array().into_iter().flatten() {
        let (nodes, layout) = (&doc["nodes"], &doc["layout"]);
        let dom = |i: u64| nodes["backendNodeId"][i as usize].as_u64();
        let hands: HashSet<u64> = layout["nodeIndex"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(layout["styles"].as_array().into_iter().flatten())
            .filter(|(_, style)| style[0].as_u64().is_some_and(|s| strings[s as usize] == "pointer"))
            .filter_map(|(i, _)| i.as_u64())
            .collect();
        let element = |i: u64| nodes["nodeType"][i as usize] == 1;
        for &i in hands.iter().filter(|&&i| element(i)) {
            let inherited = nodes["parentIndex"][i as usize].as_u64().is_some_and(|p| hands.contains(&p));
            out.extend(if inherited { None } else { dom(i) });
        }
        for i in nodes["isClickable"]["index"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            // A listener on the whole page says nothing about one element.
            let whole = nodes["nodeName"][i as usize]
                .as_u64()
                .is_some_and(|s| matches!(strings[s as usize].as_str(), Some("BODY" | "HTML" | "#document")));
            out.extend(if whole || !element(i) { None } else { dom(i) });
        }
    }
    out
}

/// Builds the lines for one frame. `frame` gives the content of the iframe behind a DOM node.
pub fn build(nodes: &[Value], clickable: &HashSet<u64>, frame: &mut dyn FnMut(u64) -> Vec<Node>) -> Vec<Node> {
    let by_id: HashMap<&str, &Value> = nodes.iter().filter_map(|n| Some((n["nodeId"].as_str()?, n))).collect();
    let Some(root) = nodes.iter().find(|n| n.get("parentId").is_none()) else { return Vec::new() };
    let mut out = Vec::new();
    visit(root, &by_id, clickable, frame, &mut out, 0);
    join_text(&mut out);
    out
}

fn visit(
    n: &Value,
    by_id: &HashMap<&str, &Value>,
    clickable: &HashSet<u64>,
    frame: &mut dyn FnMut(u64) -> Vec<Node>,
    out: &mut Vec<Node>,
    depth: usize,
) {
    if depth > 400 {
        return;
    }
    let chrome = n["role"]["value"].as_str().unwrap_or("");
    let name = n["name"]["value"].as_str().unwrap_or("");
    let ignored = n["ignored"] == true;
    match chrome {
        "InlineTextBox" | "ListMarker" => return,
        "LineBreak" => return out.push(Node { role: TEXT.into(), name: " ".into(), ..Default::default() }),
        "StaticText" if !ignored => return out.push(Node { role: TEXT.into(), name: name.into(), ..Default::default() }),
        _ => {}
    }
    let dom = n["backendDOMNodeId"].as_u64();
    let hand = dom.is_some_and(|d| clickable.contains(&d));
    let shown = if ignored { None } else { role(chrome) };
    let mut children = Vec::new();
    for child in n["childIds"].as_array().into_iter().flatten().filter_map(|id| by_id.get(id.as_str()?)) {
        visit(child, by_id, clickable, frame, &mut children, depth + 1);
    }
    let label = clean(name);
    let shown = match shown {
        Some(r) => r,
        // Wrappers stay when they can be clicked, or carry a label of their own.
        None if hand && !ignored && chrome != "RootWebArea" => "generic".into(),
        None if !ignored && !label.is_empty() && matches!(chrome, "generic" | "Section") => "generic".into(),
        None => {
            // Blocks end a run of text; inline wrappers do not.
            let block = !matches!(
                chrome,
                "strong"
                    | "emphasis"
                    | "mark"
                    | "superscript"
                    | "subscript"
                    | "insertion"
                    | "deletion"
                    | "code"
                    | "Abbr"
                    | "time"
                    | "none"
                    | ""
            );
            let gap = || Node { role: TEXT.into(), name: " ".into(), ..Default::default() };
            if block && !ignored {
                out.push(gap());
            }
            out.append(&mut children);
            if block && !ignored {
                out.push(gap());
            }
            return;
        }
    };
    if shown == "iframe" {
        children = dom.map(&mut *frame).unwrap_or_default();
    }
    join_text(&mut children);
    let mut node = Node { role: shown, name: label, dom, clickable: hand, children, ..Default::default() };
    for p in n["properties"].as_array().into_iter().flatten() {
        let v = &p["value"]["value"];
        let on = v == &Value::Bool(true) || v == "true";
        match p["name"].as_str().unwrap_or("") {
            s @ ("checked" | "pressed") if v == "mixed" => node.states.push(format!("{s}=mixed")),
            s @ ("checked" | "pressed" | "selected" | "expanded" | "disabled") if on => node.states.push(s.into()),
            "focused" if on => node.states.push("active".into()),
            "invalid" if v.as_str().is_some_and(|v| v != "false") => node.states.push("invalid".into()),
            "level" => node.states.push(format!("level={v}")),
            "url" if node.role == "link" => node.url = v.as_str().unwrap_or("").chars().take(500).collect(),
            _ => {}
        }
    }
    if matches!(node.role.as_str(), "textbox" | "searchbox" | "spinbutton" | "slider" | "progressbar" | "combobox" | "meter") {
        node.value =
            clean(&n["value"]["value"].as_str().map_or_else(|| n["value"]["value"].to_string().replace("null", ""), str::to_owned));
        if node.role != "combobox" {
            node.children.retain(|c| c.role != TEXT);
        }
    }
    // The name of a button or link usually is the text inside it.
    if node.children.len() == 1 && node.children[0].role == TEXT && node.children[0].name == node.name {
        node.children.clear();
    }
    if node.role == "img" && node.name.is_empty() && !hand && node.children.is_empty() {
        return; // decoration
    }
    out.push(node);
}

/// Joins neighbouring pieces of text and drops blank ones.
fn join_text(nodes: &mut Vec<Node>) {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes.drain(..) {
        match out.last_mut() {
            Some(last) if last.role == TEXT && n.role == TEXT => last.name.push_str(&n.name),
            _ => out.push(n),
        }
    }
    for n in out.iter_mut().filter(|n| n.role == TEXT) {
        n.name = clean(&n.name);
    }
    out.retain(|n| n.role != TEXT || !n.name.is_empty());
    *nodes = out;
}

/// Text that would read as something else in the snapshot's YAML-like layout is quoted.
fn scalar(text: &str) -> String {
    let plain = !text.contains(['"', '\n', '`'])
        && !text.contains(": ")
        && !text.contains(" #")
        && !text.ends_with(':')
        && !text.starts_with(['-', '[', '{', '\'', '&', '*', '!', '|', '>', '%', '@', '#']);
    if plain { text.into() } else { Value::from(text).to_string() }
}

pub fn render(nodes: &[Node], indent: usize, out: &mut Vec<String>) {
    let pad = "  ".repeat(indent);
    for n in nodes {
        if n.role == TEXT {
            out.push(format!("{pad}- text: {}", scalar(&n.name)));
            continue;
        }
        let mut line = format!("{pad}- {}", n.role);
        if !n.name.is_empty() {
            line.push_str(&format!(" {}", Value::from(n.name.chars().take(1000).collect::<String>())));
        }
        for s in &n.states {
            line.push_str(&format!(" [{s}]"));
        }
        if !n.reference.is_empty() {
            line.push_str(&format!(" [ref={}]", n.reference));
        }
        // Said only where the role does not say it.
        const USED: [&str; 11] =
            ["button", "link", "textbox", "searchbox", "spinbutton", "combobox", "listbox", "checkbox", "radio", "slider", "option"];
        if n.clickable && !USED.contains(&n.role.as_str()) {
            line.push_str(" [cursor=pointer]");
        }
        // A single text goes on the element's own line.
        let text = match n.children.as_slice() {
            [only] if only.role == TEXT && n.value.is_empty() && n.url.is_empty() => Some(&only.name),
            _ => Some(&n.value).filter(|v| !v.is_empty() && n.children.is_empty()),
        };
        if let Some(text) = text {
            out.push(format!("{line}: {}", scalar(text)));
            continue;
        }
        if n.children.is_empty() && n.url.is_empty() {
            out.push(line);
            continue;
        }
        out.push(line + ":");
        if !n.url.is_empty() {
            out.push(format!("{pad}  - /url: {}", scalar(&n.url)));
        }
        render(&n.children, indent + 1, out);
    }
}

/// The element with this ref and what is under it.
pub fn subtree(nodes: &[Node], reference: &str) -> Option<Node> {
    nodes.iter().find_map(|n| if n.reference == reference { Some(n.clone()) } else { subtree(&n.children, reference) })
}

/// Lines that contain the text (or match `/a pattern/`), with the elements around them.
pub fn find(lines: &[String], text: &str) -> Result<String, String> {
    const AROUND: usize = 3;
    const MAX: usize = 50;
    let pattern = match text.strip_prefix('/').and_then(|t| t.rsplit_once('/')).filter(|(p, _)| !p.is_empty()) {
        Some((p, flags)) if flags.chars().all(|c| "gimsu".contains(c)) => {
            regex::RegexBuilder::new(p).case_insensitive(flags.contains('i')).build().map_err(|e| format!("Not a valid pattern: {e}"))?
        }
        _ => regex::RegexBuilder::new(&regex::escape(text)).case_insensitive(true).build().map_err(|e| e.to_string())?,
    };
    let hits: Vec<usize> = (0..lines.len()).filter(|&i| pattern.is_match(&lines[i])).collect();
    if hits.is_empty() {
        return Ok(format!("No matches found for {}.", Value::from(text)));
    }
    let depth = |i: usize| lines[i].len() - lines[i].trim_start().len();
    let mut keep: Vec<usize> = Vec::new();
    for &hit in hits.iter().take(MAX) {
        keep.extend(hit.saturating_sub(AROUND)..=(hit + AROUND).min(lines.len() - 1));
        let mut above = depth(hit);
        for i in (0..hit).rev() {
            if above == 0 {
                break;
            }
            if depth(i) < above {
                above = depth(i);
                keep.push(i);
            }
        }
    }
    keep.sort_unstable();
    keep.dedup();
    let mut out = format!("Found {} match{} for {}:\n", hits.len(), if hits.len() == 1 { "" } else { "es" }, Value::from(text));
    let mut last = 0;
    for i in keep {
        if i > last + 1 {
            out.push_str("\n…");
        }
        out.push_str(&format!("\n{}", lines[i]));
        last = i;
    }
    if hits.len() > MAX {
        out.push_str(&format!("\n\n[Only the first {MAX} matches are shown]"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ax(id: u64, role: &str, name: &str, children: &[u64]) -> Value {
        let mut v = json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "role": {"value": role}, "name": {"value": name}, "properties": [],
            "childIds": children.iter().map(u64::to_string).collect::<Vec<_>>()});
        if id != 1 {
            v["parentId"] = "x".into();
        }
        v
    }

    #[test]
    fn tree_to_lines() {
        let mut link = ax(9, "link", "two", &[10]);
        link["properties"] = json!([{"name": "url", "value": {"value": "http://h/x"}}]);
        let mut input = ax(11, "textbox", "Your name", &[]);
        input["value"] = json!({"value": "x"});
        input["properties"] = json!([{"name": "focused", "value": {"value": true}}, {"name": "invalid", "value": {"value": "false"}}]);
        let nodes = [
            ax(1, "RootWebArea", "T", &[2, 5, 9, 11, 12, 14]),
            ax(2, "paragraph", "", &[3, 4, 15]),
            ax(3, "StaticText", "Some ", &[]),
            ax(4, "strong", "", &[16]),
            ax(16, "StaticText", "bold", &[]),
            ax(15, "StaticText", " text: yes", &[]),
            ax(5, "generic", "", &[6, 7]),
            ax(6, "button", "Go \"now\"", &[8]),
            ax(7, "generic", "", &[17]),
            ax(17, "StaticText", "menu", &[]),
            ax(8, "StaticText", "Go \"now\"", &[]),
            link,
            ax(10, "StaticText", "two", &[]),
            input,
            ax(12, "Iframe", "", &[]),
            ax(14, "image", "", &[]),
        ];
        let inner = Node { role: "button".into(), name: "Inner".into(), dom: Some(99), ..Default::default() };
        fn mark(nodes: &mut [Node], n: &mut usize) {
            for node in nodes {
                if node.role != TEXT {
                    *n += 1;
                    node.reference = format!("e{n}");
                }
                mark(&mut node.children, n);
            }
        }
        let mut tree = build(&nodes, &HashSet::from([7]), &mut |_| vec![inner.clone()]);
        mark(&mut tree, &mut 0);
        let mut lines = Vec::new();
        render(&tree, 0, &mut lines);
        assert_eq!(
            lines.join("\n"),
            r#"- paragraph [ref=e1]: "Some bold text: yes"
- button "Go \"now\"" [ref=e2]
- generic [ref=e3] [cursor=pointer]: menu
- link "two" [ref=e4]:
  - /url: http://h/x
- textbox "Your name" [active] [ref=e5]: x
- iframe [ref=e6]:
  - button "Inner" [ref=e7]"#
        );
        assert_eq!(subtree(&tree, "e7").unwrap().name, "Inner");
        let found = find(&lines, "inner").unwrap();
        assert!(
            found.starts_with("Found 1 match for \"inner\":\n\n…\n  - /url") && found.contains("- iframe [ref=e6]:\n  - button"),
            "{found}"
        );
        assert_eq!(find(&lines, "nope").unwrap(), "No matches found for \"nope\".");
        assert!(find(&lines, "/^- (link|button)/").unwrap().starts_with("Found 2 matches"));
        assert!(find(&lines, "/(/").is_err());
    }

    #[test]
    fn hand_cursors() {
        let capture = json!({"strings": ["pointer", "auto", "DIV", "BODY"], "documents": [{
            "nodes": {"backendNodeId": [10, 11, 12, 13], "nodeType": [1, 1, 1, 1], "nodeName": [3, 2, 2, 2], "parentIndex": [-1, 0, 1, 0], "isClickable": {"index": [0, 3]}},
            "layout": {"nodeIndex": [0, 1, 2, 3], "styles": [[1], [0], [0], [1]]},
        }]});
        assert_eq!(clickable(&capture), HashSet::from([11, 13]));
    }
}
