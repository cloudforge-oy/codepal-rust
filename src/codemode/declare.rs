//! JSON Schemas as TypeScript, which is how scripts' tools are described to the model.

use serde_json::Value;

const MAX_INPUT: usize = 16_000;
const MAX_REFS: usize = 32;
const TAGS: [&str; 11] = [
    "minimum",
    "exclusiveMinimum",
    "maximum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];

/// The name with everything a JavaScript identifier can't hold replaced.
pub fn identifier(name: &str) -> String {
    let mut id: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '$' { c } else { '_' }).collect();
    if id.starts_with(|c: char| c.is_ascii_digit()) || id.is_empty() {
        id.insert(0, '_');
    }
    id
}

/// A tool's description followed by its declaration.
pub fn sample(name: &str, description: &str, input: &Value, output: &str) -> String {
    let mut args = Types { root: input, refs: 0, open: Vec::new() }.of(input, 0);
    if args.len() > MAX_INPUT {
        args = "unknown".into();
    }
    format!(
        "{}\n\ncodemode tool declaration:\n```ts\ndeclare const tools: {{ {}(args: {args}): Promise<{output}>; }};\n```",
        description.trim(),
        identifier(name)
    )
}

/// The type of a whole schema.
pub fn of(schema: &Value) -> String {
    Types { root: schema, refs: 0, open: Vec::new() }.of(schema, 0)
}

struct Types<'a> {
    root: &'a Value,
    refs: usize,
    /// References being expanded, to stop at recursive ones.
    open: Vec<&'a str>,
}

impl<'a> Types<'a> {
    fn any(&mut self, items: &'a [Value], sep: &str, depth: usize) -> String {
        let mut types: Vec<String> = Vec::new();
        for t in items.iter().map(|i| self.of(i, depth)) {
            if !types.contains(&t) {
                types.push(t);
            }
        }
        // `unknown | T` is unknown; `unknown & T` is T.
        if sep == " & " {
            types.retain(|t| t != "unknown");
        } else if types.iter().any(|t| t == "unknown") {
            return "unknown".into();
        }
        match types.len() {
            0 => "unknown".into(),
            1 => types.remove(0),
            _ => types
                .iter()
                .map(|t| if sep == " & " && t.contains(" | ") { format!("({t})") } else { t.clone() })
                .collect::<Vec<_>>()
                .join(sep),
        }
    }

    fn of(&mut self, schema: &'a Value, depth: usize) -> String {
        if schema == &Value::Bool(false) {
            return "never".into();
        }
        if depth > 24 || !schema.is_object() {
            return "unknown".into();
        }
        if let Some(r) = schema["$ref"].as_str() {
            let target = r.strip_prefix('#').and_then(|p| self.root.pointer(p));
            self.refs += 1;
            let Some(target) = target.filter(|_| self.refs <= MAX_REFS && !self.open.contains(&r)) else { return "unknown".into() };
            self.open.push(r);
            let t = self.of(target, depth + 1);
            self.open.pop();
            return t;
        }
        if let Some(c) = schema.get("const") {
            return c.to_string();
        }
        if let Some(values) = schema["enum"].as_array() {
            return values.iter().map(Value::to_string).collect::<Vec<_>>().join(" | ");
        }
        if let Some(items) = schema["anyOf"].as_array().or(schema["oneOf"].as_array()) {
            return self.any(items, " | ", depth + 1);
        }
        if let Some(items) = schema["allOf"].as_array() {
            return self.any(items, " & ", depth + 1);
        }
        let one = |s: &mut Self, t: &str| match t {
            "string" | "boolean" | "null" => t.to_owned(),
            "number" | "integer" => "number".into(),
            "array" => format!("Array<{}>", schema.get("items").map_or("unknown".into(), |i| s.of(i, depth + 1))),
            "object" => s.object(schema, depth),
            _ => "unknown".into(),
        };
        match &schema["type"] {
            Value::String(t) => one(self, t),
            Value::Array(types) => types.iter().filter_map(Value::as_str).map(|t| one(self, t)).collect::<Vec<_>>().join(" | "),
            _ if schema["properties"].is_object() => self.object(schema, depth),
            _ => "unknown".into(),
        }
    }

    fn object(&mut self, schema: &'a Value, depth: usize) -> String {
        let Some(props) = schema["properties"].as_object().filter(|p| !p.is_empty()) else {
            let values = schema.get("additionalProperties").filter(|a| a.is_object());
            return values.map_or("Record<string, unknown>".into(), |v| format!("Record<string, {}>", self.of(v, depth + 1)));
        };
        let required = |name: &str| schema["required"].as_array().is_some_and(|r| r.iter().any(|n| n == name));
        let members: Vec<(String, String)> = props
            .iter()
            .map(|(name, p)| {
                let key = if identifier(name) == *name { name.clone() } else { Value::from(name.as_str()).to_string() };
                let member = format!("{key}{}: {};", if required(name) { "" } else { "?" }, self.of(p, depth + 1));
                let mut notes: Vec<String> =
                    p["description"].as_str().map(|d| d.split_whitespace().collect::<Vec<_>>().join(" ")).into_iter().collect();
                notes.extend((p["type"] == "integer").then(|| "@integer".into()));
                let tags = TAGS.iter().chain(&["default"]).filter_map(|t| Some(format!("@{t} {}", p.get(t)?)));
                notes.extend(tags.filter(|t| t.len() <= 80));
                (member, notes.join(" "))
            })
            .collect();
        if members.iter().all(|m| m.1.is_empty()) {
            return format!("{{ {} }}", members.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(" "));
        }
        let pad = "  ".repeat(depth + 1);
        let lines: String = members
            .iter()
            .map(|(m, note)| if note.is_empty() { format!("{pad}{m}\n") } else { format!("{pad}// {note}\n{pad}{m}\n") })
            .collect();
        format!("{{\n{lines}{}}}", "  ".repeat(depth))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn types() {
        assert_eq!(identifier("mcp__dev-radius__2.x"), "mcp__dev_radius__2_x");
        assert_eq!(
            of(
                &json!({"type": "object", "required": ["a"], "properties": {"a": {"type": "string"}, "b-c": {"type": ["integer", "null"]}}})
            ),
            r#"{ a: string; "b-c"?: number | null; }"#
        );
        assert_eq!(of(&json!({"anyOf": [{"const": 1}, {"enum": ["x", "y"]}]})), r#"1 | "x" | "y""#);
        assert_eq!(of(&json!({"type": "object", "additionalProperties": {"type": "number"}})), "Record<string, number>");
        let tree = json!({"$ref": "#/$defs/n", "$defs": {"n": {"type": "object", "properties": {"kids": {"type": "array", "items": {"$ref": "#/$defs/n"}}}}}});
        assert_eq!(of(&tree), "{ kids?: Array<unknown>; }");
        let noted = of(&json!({"type": "object", "properties": {"n": {"type": "integer", "minimum": 1, "description": "How\nmany"}}}));
        assert_eq!(noted, "{\n  // How many @integer @minimum 1\n  n?: number;\n}");
    }
}
