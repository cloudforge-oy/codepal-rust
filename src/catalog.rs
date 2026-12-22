//! The model catalog and account balance from the cloudcode.one portal.

use std::time::Duration;

use serde::Deserialize;

use crate::agent::gateway;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub blurb: Option<String>,
    /// USD per 1M tokens.
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cached_input: Option<f64>,
    #[serde(default)]
    pub free: bool,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub context_window: Option<u64>,
}

impl Model {
    /// Conservative: the conversation is compacted relative to this.
    pub fn context(&self) -> u64 {
        self.context_window.unwrap_or(128_000)
    }

    pub fn cost(&self, u: &gateway::Usage) -> f64 {
        // The catalog has no price for cache writes: they count as input, as do reads without one.
        let input = (u.input + u.cache_write) as f64 * self.input + u.cache_read as f64 * self.cached_input.unwrap_or(self.input);
        (input + u.output as f64 * self.output) / 1e6
    }

    pub fn price(&self) -> String {
        if self.free {
            return "Free".into();
        }
        let cached = self.cached_input.map(|c| format!(" · ${c}/M cached")).unwrap_or_default();
        format!("${}/M in · ${}/M out{cached}", self.input, self.output)
    }
}

/// Snapshot of https://cloudcode.one/models.json (2026-11-06), used until a fetch succeeds.
pub fn bundled() -> Vec<Model> {
    let m = |id: &str, blurb: &str, input, output, cached_input, free, vision| Model {
        id: id.into(),
        blurb: Some(blurb.into()),
        input,
        output,
        cached_input,
        free,
        vision,
        context_window: None,
    };
    vec![
        m("deepseek-v4-pro", "Main coding model · 1M context", 1.705, 5.115, Some(0.0568), false, false),
        m("deepseek-v4.1-flash", "Fast subagents · haiku tier · 1M context", 0.27, 1.08, Some(0.0054), false, false),
        m("glm-5v-turbo", "Vision", 2.4, 8.0, Some(0.48), false, true),
        m("glm-5.3", "Flagship coding agent · 1M context", 1.26, 3.96, Some(0.234), false, false),
        m("glm-5.3-flash", "Vision + reasoning · 1M context", 0.165, 0.55, Some(0.033), false, true),
        m("glm-4.7-flash", "Fast · free tier", 0.0, 0.0, None, true, false),
    ]
}

pub fn portal_base() -> String {
    std::env::var("CLOUDCODE_PORTAL_URL").unwrap_or_else(|_| "https://cloudcode.one".into()).trim_end_matches('/').to_owned()
}

pub(crate) fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .user_agent(concat!("CodePal/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn fetch(portal: &str) -> Result<Vec<Model>, String> {
    #[derive(Deserialize)]
    struct Catalog {
        models: Vec<Model>,
    }
    let mut res = http().get(format!("{portal}/models.json")).call().map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status().as_u16()));
    }
    let c: Catalog = res.body_mut().read_json().map_err(|e| e.to_string())?;
    if c.models.is_empty() { Err("the catalog is empty".into()) } else { Ok(c.models) }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Balance {
    Amount(f64),
    /// The key was rotated or revoked.
    Unauthorized,
    Unknown,
}

pub fn balance(portal: &str, key: &str) -> Balance {
    let Ok(mut res) = http().get(format!("{portal}/api/balance")).header("authorization", format!("Bearer {key}")).call() else {
        return Balance::Unknown;
    };
    match res.status().as_u16() {
        401 | 403 => Balance::Unauthorized,
        200..300 => {
            let v: serde_json::Value = res.body_mut().read_json().unwrap_or_default();
            v["balance"].as_f64().map_or(Balance::Unknown, Balance::Amount)
        }
        _ => Balance::Unknown,
    }
}
