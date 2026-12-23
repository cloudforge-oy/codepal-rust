//! What the user does in the browser, as a Playwright test.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Goto(String),
    Reload,
    /// Back or forward, by the address it led to.
    History(String),
    NewTab {
        opener: Option<String>,
    },
    /// Something on an element: a locator, and the rest of the call.
    Element {
        frame: Option<String>,
        locator: String,
        call: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub tab: String,
    pub action: Action,
}

pub struct Recording {
    pub code: String,
    /// The page it ended on.
    pub url: Option<String>,
}

/// A JavaScript string literal.
pub fn quote(text: &str) -> String {
    let mut out = String::from("'");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out + "'"
}

impl Action {
    /// From page.js, which runs apart from the page's own scripts.
    pub fn from_page(v: &Value) -> Option<Action> {
        let locator = v["locator"].as_str()?.to_owned();
        let value = v["value"].as_str().unwrap_or("");
        let call = match v["action"].as_str()? {
            // The recording ends up in a file; a password should not.
            "fill" if v["secret"] == true => "fill(process.env.TEST_PASSWORD ?? '')".into(),
            "selectOption" if v["value"].is_array() => {
                let values: Vec<String> = v["value"].as_array()?.iter().filter_map(Value::as_str).map(quote).collect();
                format!("selectOption([{}])", values.join(", "))
            }
            name @ ("fill" | "selectOption" | "press") => format!("{name}({})", quote(value)),
            name @ ("click" | "dblclick" | "check" | "uncheck") => format!("{name}()"),
            "setInputFiles" => {
                let files: Vec<String> = v["files"].as_array()?.iter().filter_map(Value::as_str).map(quote).collect();
                format!("setInputFiles([{}])", files.join(", "))
            }
            _ => return None,
        };
        Some(Action::Element { frame: v["frame"].as_str().map(str::to_owned), locator, call })
    }
}

impl Step {
    /// Appends the step; typing replaces the previous state of the same field, and a double click
    /// the two clicks it began with.
    pub fn add_to(self, steps: &mut Vec<Step>) {
        let same = |s: &Step, kind: &str| match (&s.action, &self.action) {
            (Action::Element { frame: f1, locator: l1, call }, Action::Element { frame: f2, locator: l2, .. }) => {
                s.tab == self.tab && f1 == f2 && l1 == l2 && call.starts_with(kind)
            }
            _ => false,
        };
        if let Action::Element { call, .. } = &self.action {
            if call.starts_with("fill(") {
                steps.pop_if(|s| same(s, "fill("));
            } else if call == "dblclick()" {
                for _ in 0..2 {
                    steps.pop_if(|s| same(s, "click("));
                }
            }
        }
        steps.push(self);
    }
}

/// The steps as code. `first` is the tab the recording began in, showing `start`.
pub fn code(steps: &[Step], first: &str, start: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut tabs = vec![first];
    if !matches!(start, "" | "about:blank") && !matches!(steps.first(), Some(Step { tab, action: Action::Goto(_) }) if tab == first) {
        lines.push(format!("await page.goto({});", quote(start)));
    }
    let variable = |i: usize| if i == 0 { "page".into() } else { format!("page{i}") };
    for step in steps {
        if let Action::NewTab { opener } = &step.action {
            if tabs.contains(&step.tab.as_str()) {
                continue;
            }
            tabs.push(&step.tab);
            let new = variable(tabs.len() - 1);
            match opener.as_ref().and_then(|o| tabs.iter().position(|t| t == o)) {
                // The click that opened it is the line before.
                Some(from) if lines.last().is_some_and(|l| l.contains("click()")) => {
                    let at = lines.len() - 1;
                    lines.insert(at, format!("const {new}Promise = {}.waitForEvent('popup');", variable(from)));
                    lines.push(format!("const {new} = await {new}Promise;"));
                }
                _ => lines.push(format!("const {new} = await page.context().newPage();")),
            }
            continue;
        }
        let i = tabs.iter().position(|t| *t == step.tab).unwrap_or_else(|| {
            tabs.push(&step.tab);
            lines.push(format!("const {} = await page.context().newPage();", variable(tabs.len() - 1)));
            tabs.len() - 1
        });
        let page = variable(i);
        lines.push(match &step.action {
            Action::Goto(url) if matches!(url.as_str(), "" | "about:blank") || url.starts_with("chrome") => continue,
            Action::Goto(url) => format!("await {page}.goto({});", quote(url)),
            Action::Reload => format!("await {page}.reload();"),
            Action::History(url) => format!("await {page}.goto({}); // back or forward", quote(url)),
            Action::Element { frame: Some(url), locator, call } => {
                format!("await {page}.frame({{ url: {} }})!.{locator}.{call};", quote(url))
            }
            Action::Element { frame: None, locator, call } => format!("await {page}.{locator}.{call};"),
            Action::NewTab { .. } => continue,
        });
    }
    lines.join("\n")
}

/// The recording as a test file.
pub fn test_file(r: &Recording, day: &str) -> String {
    let steps = if r.code.is_empty() { "  // No steps were recorded.".into() } else { format!("  {}", r.code.replace('\n', "\n  ")) };
    let at = r.url.as_ref().map(|u| format!(". Page at the end: {}", u.replace(['\n', '\r'], ""))).unwrap_or_default();
    format!(
        "import {{ test, expect }} from \"@playwright/test\";\n\n// Recorded with CodePal on {day}{at}.\ntest(\"recorded steps\", async ({{ page }}) => {{\n{steps}\n}});\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn steps_become_code() {
        let mut steps = Vec::new();
        let mut add = |tab: &str, v: Value| {
            let action = Action::from_page(&v).unwrap();
            Step { tab: tab.into(), action }.add_to(&mut steps);
        };
        add("a", json!({"action": "fill", "locator": "getByLabel('Name')", "value": "T"}));
        add("a", json!({"action": "fill", "locator": "getByLabel('Name')", "value": "Ta'\n"}));
        add("a", json!({"action": "fill", "locator": "getByLabel('Password')", "value": "hunter2", "secret": true}));
        for action in ["click", "click", "dblclick", "click"] {
            add("a", json!({"action": action, "locator": "getByRole('button')"}));
        }
        steps.push(Step { tab: "b".into(), action: Action::NewTab { opener: Some("a".into()) } });
        steps.push(Step { tab: "b".into(), action: Action::Goto("https://x.test/".into()) });
        steps.push(Step {
            tab: "b".into(),
            action: Action::Element { frame: Some("https://f/".into()), locator: "locator('p')".into(), call: "click()".into() },
        });
        let expected = "await page.goto('http://start/');
await page.getByLabel('Name').fill('Ta\\'\\n');
await page.getByLabel('Password').fill(process.env.TEST_PASSWORD ?? '');
await page.getByRole('button').dblclick();
const page1Promise = page.waitForEvent('popup');
await page.getByRole('button').click();
const page1 = await page1Promise;
await page1.goto('https://x.test/');
await page1.frame({ url: 'https://f/' })!.locator('p').click();";
        assert_eq!(code(&steps, "a", "http://start/"), expected);
        let file = test_file(&Recording { code: "a;\nb;".into(), url: Some("u\nv".into()) }, "2026-01-02");
        assert!(file.contains("  a;\n  b;\n});") && file.contains("on 2026-01-02. Page at the end: uv."));
        assert!(Action::from_page(&json!({"action": "evil", "locator": "x"})).is_none());
    }
}
