//! Which tools `tools/list` shows. Every definition takes room in the model's
//! context on each turn, so by default only the ones most work needs are
//! listed and [`MORE`] reaches the others. This is about context, not about
//! permissions: `tools/call` answers for every tool.

use std::str::FromStr;

use serde_json::{Value, json};

use super::tools::{MORE, TOOLS, exists};

/// What most work with an app needs, from starting it to reading its logs.
const CORE: &[&str] = &[
    "vink_status",
    "vink_up",
    "vink_run",
    "vink_launch",
    "vink_stop",
    "vink_logs",
    "vink_windows",
    "vink_screenshot",
    "vink_observe",
    "vink_act",
    "vink_health",
    MORE,
];

/// The tools that are listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    names: Vec<&'static str>,
}

impl Default for Listing {
    fn default() -> Self {
        Self {
            names: CORE.to_vec(),
        }
    }
}

/// `ocr` and `vink_ocr` are the same tool.
pub fn full_name(name: &str) -> String {
    let name = name.trim();
    if name.starts_with("vink_") {
        name.to_string()
    } else {
        format!("vink_{name}")
    }
}

/// What to answer for a tool that does not exist.
pub fn unknown(name: &str) -> anyhow::Error {
    let near = TOOLS
        .iter()
        .map(|t| (strsim::osa_distance(name, t.name), t.name))
        .filter(|(distance, _)| *distance <= 3)
        .min();
    match near {
        Some((_, near)) => anyhow::anyhow!("Unknown tool `{name}` (did you mean `{near}`?)"),
        None => anyhow::anyhow!("Unknown tool `{name}`"),
    }
}

impl FromStr for Listing {
    type Err = anyhow::Error;

    fn from_str(list: &str) -> Result<Self, Self::Err> {
        let mut wanted = Vec::new();
        for item in list.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            match item {
                "core" => wanted.extend(CORE.iter().map(|n| n.to_string())),
                // With everything listed there is nothing more to reach.
                "all" => wanted.extend(
                    TOOLS
                        .iter()
                        .filter(|t| t.name != MORE)
                        .map(|t| t.name.to_string()),
                ),
                name => {
                    let name = full_name(name);
                    if !exists(&name) {
                        return Err(unknown(&name));
                    }
                    wanted.push(name);
                }
            }
        }
        if wanted.is_empty() {
            anyhow::bail!("name at least one tool, or use core or all");
        }
        Ok(Self {
            // In the order of the registry, each one once.
            names: TOOLS
                .iter()
                .map(|t| t.name)
                .filter(|name| wanted.iter().any(|w| w == name))
                .collect(),
        })
    }
}

impl Listing {
    fn has(&self, name: &str) -> bool {
        self.names.contains(&name)
    }

    /// The definitions for `tools/list`. The one of [`MORE`] names the tools
    /// that are left out, so that a model knows what it can ask for.
    pub fn definitions(&self) -> Vec<Value> {
        let left_out: Vec<&str> = TOOLS
            .iter()
            .map(|t| t.name)
            .filter(|name| !self.has(name))
            .map(|name| name.trim_start_matches("vink_"))
            .collect();
        TOOLS
            .iter()
            .filter(|t| self.has(t.name))
            .map(|t| {
                let mut definition = t.definition();
                if t.name == MORE && !left_out.is_empty() {
                    definition["description"] = json!(format!(
                        "{} Not listed (all start with vink_): {}.",
                        t.description,
                        left_out.join(", ")
                    ));
                }
                definition
            })
            .collect()
    }

    /// The server's instructions, with a word about [`MORE`] when it is there.
    pub fn instructions(&self, base: &str) -> String {
        if self.has(MORE) {
            format!(
                "{base} Only the most used tools are listed: {MORE} gives access to the others."
            )
        } else {
            base.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tools::call;

    fn names(list: &str) -> Vec<String> {
        list.parse::<Listing>()
            .unwrap()
            .definitions()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn text(answer: &Value) -> Value {
        serde_json::from_str(answer["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn core_exists_and_is_the_default() {
        assert!(CORE.iter().all(|n| exists(n)), "{CORE:?}");
        assert_eq!("core".parse::<Listing>().unwrap().names.len(), CORE.len());
        assert_eq!(names("core").len(), Listing::default().definitions().len());
        assert_eq!(names("all").len(), TOOLS.len() - 1);
        assert!(!names("all").contains(&MORE.to_string()));
    }

    #[test]
    fn a_list_takes_names_with_or_without_the_prefix() {
        assert_eq!(names("ocr, vink_click,ocr"), names("vink_click,ocr"));
        assert_eq!(names("ocr").len(), 1);
        assert_eq!(names("core,exec").len(), CORE.len() + 1);
        assert!("".parse::<Listing>().is_err());
        let why = "core,clik".parse::<Listing>().unwrap_err().to_string();
        assert!(why.contains("did you mean `vink_click`?"), "{why}");
    }

    #[test]
    fn the_core_costs_a_fraction_of_the_whole_list() {
        let size = |list: &str| {
            let listing: Listing = list.parse().unwrap();
            serde_json::to_string(&listing.definitions()).unwrap().len()
        };
        let (core, all) = (size("core"), size("all"));
        println!("tools/list: core {core} bytes, all {all} bytes");
        assert!(core * 2 < all, "core {core}, all {all}");
    }

    #[test]
    fn more_names_what_is_left_out() {
        let of_more = |list: &str| {
            let listing: Listing = list.parse().unwrap();
            let more = listing
                .definitions()
                .into_iter()
                .find(|d| d["name"] == MORE)
                .unwrap();
            more["description"].as_str().unwrap().to_string()
        };
        assert!(of_more("core").contains("doctor"));
        assert!(of_more("core").contains(" ocr,"));
        assert!(!of_more("core,ocr").contains(" ocr,"));
    }

    #[test]
    fn more_describes_and_runs_the_others() {
        let all = text(&call(MORE, json!({}), 1).unwrap());
        assert_eq!(all["tools"].as_object().unwrap().len(), TOOLS.len() - 1);
        let one = text(&call(MORE, json!({ "tool": "ocr" }), 1).unwrap());
        assert_eq!(one["name"], "vink_ocr");
        assert!(one["inputSchema"]["properties"]["find"].is_object());
        let ran = call(MORE, json!({ "tool": "vink_profiles", "arguments": {} }), 1).unwrap();
        assert_eq!(ran, call("vink_profiles", json!({}), 1).unwrap());

        for (args, why) in [
            (json!({ "arguments": {} }), "needs tool"),
            (json!({ "tool": "clik" }), "did you mean `vink_click`?"),
            (json!({ "tool": MORE, "arguments": {} }), "itself"),
            (
                json!({ "tool": "exec", "arguments": { "command": "ver" } }),
                "--tools core,exec",
            ),
            (
                json!({ "tool": "click", "arguments": { "x": 1, "y": 1, "proces": "x" } }),
                "did you mean `process`?",
            ),
        ] {
            let said = call(MORE, args, 1).unwrap_err().to_string();
            assert!(said.contains(why), "{said}");
        }
    }
}
