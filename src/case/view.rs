//! What a case has, for somebody who decides whether to share or run it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::package::{Build, Case, Outcome, StateFiles};
use crate::history::{Environment, InitialState, StartedFrom};
use crate::instances::{format_bytes, format_timestamp_utc};
use crate::protocol::AgentRequest;
use crate::recorder::Recorded;
use crate::state::SavedFile;

/// Files named one by one before only counting them.
const SHOWN_FILES: usize = 40;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub step: usize,
    /// The operation and everything it was told, in one line.
    pub does: String,
    /// Title of the window it was for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// What must hold first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub id: String,
    pub app: String,
    pub found_at: String,
    pub started_ms: u64,
    pub vink_version: String,
    pub environment: Environment,
    pub outcome: Outcome,
    pub starts_from: InitialState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<StateFiles>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<Build>,
    /// What the other computer must have.
    pub needs: Vec<String>,
    pub steps: Vec<Step>,
    /// Commands that the steps run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// What the steps type or put in the clipboard.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    pub profile: Value,
    pub files: Vec<SavedFile>,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
}

/// Whether a field of a request says nothing: what it is for is in `target`.
fn says_nothing(name: &str, value: &Value) -> bool {
    matches!(
        name,
        "op" | "run_id" | "frame_id" | "context" | "hwnd" | "relative_to_hwnd"
    ) || matches!(value, Value::Null | Value::Bool(false))
        || value.as_array().is_some_and(Vec::is_empty)
}

/// `text` on one line, with nothing that a terminal would obey or that shows
/// it in another order: a case is somebody else's text.
pub fn plain(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let reorders = matches!(
                c,
                '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            );
            let escape = c.is_control() || reorders;
            let shown: Vec<char> = if escape {
                c.escape_default().collect()
            } else {
                vec![c]
            };
            shown
        })
        .collect()
}

/// What a request does, in one line.
pub fn request_text(req: &AgentRequest) -> String {
    let AgentRequest::Launch { .. } = req else {
        let value = serde_json::to_value(req).unwrap_or_default();
        let fields = value.as_object().into_iter().flatten();
        let said: Vec<String> = fields
            .filter(|(name, value)| !says_nothing(name, value))
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let text = format!("{} {}", crate::dispatch::op_name(req), said.join(" "));
        return text.trim_end().into();
    };
    "start the app".into()
}

fn step(number: usize, rec: &Recorded) -> Step {
    let does = match &rec.req {
        AgentRequest::Ping => match (&rec.note, rec.blocked) {
            (Some(note), _) => note.describe(),
            (None, Some(why)) => format!("nothing: {}", why.describe()),
            (None, None) => "check".into(),
        },
        req => request_text(req),
    };
    let window = rec.target.as_ref().and_then(|t| t.window.as_ref());
    Step {
        step: number,
        does,
        window: window.map(|w| w.title.clone()),
        checks: rec.wait.iter().map(|c| c.on.describe()).collect(),
    }
}

impl View {
    pub fn of(id: &str, case: &Case, profile: &Value, recorded: &[Recorded]) -> Self {
        let mut commands = Vec::new();
        let mut types = Vec::new();
        for rec in recorded {
            match &rec.req {
                AgentRequest::Exec { command, .. } => commands.push(command.clone()),
                AgentRequest::TypeText { text, .. } => types.push(text.clone()),
                AgentRequest::ClipboardSet { text, .. } => types.extend(text.clone()),
                _ => {}
            }
        }
        Self {
            id: id.into(),
            app: case.app.clone(),
            found_at: case.found_at.clone(),
            started_ms: case.started_ms,
            vink_version: case.vink_version.clone(),
            environment: case.environment.clone(),
            outcome: case.outcome.clone(),
            starts_from: case.start.state.clone(),
            state: case.start.holds.clone(),
            generation: case.generation.clone(),
            needs: case.needs(),
            steps: recorded
                .iter()
                .enumerate()
                .map(|(i, rec)| step(i + 1, rec))
                .collect(),
            commands,
            types,
            profile: profile.clone(),
            files: case.files.clone(),
            bytes: case.files.iter().map(|f| f.bytes).sum(),
            left_out: case.left_out.clone(),
            limits: case.limits.clone(),
        }
    }

    pub fn start_text(&self) -> String {
        match self.starts_from.kind {
            StartedFrom::Saved => format!(
                "the saved state {}",
                self.starts_from.name.as_deref().unwrap_or("?")
            ),
            StartedFrom::Empty => "nothing: the app's files as they are installed".into(),
            StartedFrom::Inherited => "whatever the instance had".into(),
            StartedFrom::Unknown => "nobody knows".into(),
        }
    }

    pub fn text(&self) -> String {
        let mut out = format!("{}  {}\n", self.id, plain(&self.app));
        let mut fact = |name: &str, value: &str| {
            out.push_str(&format!("  {name:<12}{}\n", plain(value)));
        };
        fact("Run", &format_timestamp_utc(self.started_ms));
        fact("Ended", &self.outcome.text());
        fact("Began with", &self.start_text());
        if let Some(build) = &self.generation {
            fact("Generation", &build.id);
        }
        let machine = &self.environment;
        let mut on = vec![machine.windows.clone()];
        on.extend(machine.gpu.iter().cloned());
        on.push(machine.screen.clone());
        on.push(format!("vink {}", self.vink_version));
        on.retain(|part| !part.is_empty());
        fact("On", &on.join(", "));

        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                out.push_str(&format!("\n{title}\n"));
                for line in lines {
                    out.push_str(&format!("  {}\n", plain(&line)));
                }
            }
        };
        section("The other computer must have:", self.needs.clone());
        let steps = self.steps.iter().map(|s| {
            let mut line = format!("{:>3}  {}", s.step, s.does);
            if let Some(window) = &s.window {
                line.push_str(&format!("  [{window}]"));
            }
            if !s.checks.is_empty() {
                line.push_str(&format!("  once there is {}", s.checks.join(" and ")));
            }
            line
        });
        section("Steps:", steps.collect());
        section("It runs these commands:", self.commands.clone());
        let types = self.types.iter().map(|t| format!("{t:?}"));
        section("It types:", types.collect());
        let instances = &self.profile["instances"];
        let args = [&self.profile["app"]["args"], &instances["args"]];
        let args = args.iter().filter_map(|a| a.as_array()).flatten();
        section(
            "It starts the app with these arguments:",
            args.map(Value::to_string).collect(),
        );
        let env = instances["env"].as_object().into_iter().flatten();
        section(
            "And these variables:",
            env.map(|(name, value)| format!("{name}={value}")).collect(),
        );
        let mut files: Vec<String> = self
            .files
            .iter()
            .take(SHOWN_FILES)
            .map(|f| format!("{}  {}", f.path, format_bytes(f.bytes)))
            .collect();
        if self.files.len() > SHOWN_FILES {
            let more = self.files.len() - SHOWN_FILES;
            files.push(format!("and {more} more: --output json names them"));
        }
        let title = format!(
            "Files ({}, {}):",
            self.files.len(),
            format_bytes(self.bytes)
        );
        section(&title, files);
        section("Left out:", self.left_out.clone());
        section("Limits:", self.limits.clone());
        out
    }
}
