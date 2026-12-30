//! An error that a program can tell from the others, not only a person who
//! reads it: the agent's error codes, and what a caller needs to go on.

use std::fmt;

use serde::Serialize;

use crate::protocol::ErrorCode;

/// What a program gets of an error. MCP answers it as `_meta["vink/error"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Details {
    /// One of [`ErrorCode`], or of a later agent.
    pub code: String,
    /// `vink_wait_event`: the newest event seen, to go on from there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    /// How long until trying again can work, at most.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_s: Option<u64>,
}

#[derive(Debug)]
pub struct Failure {
    message: String,
    details: Option<Details>,
}

impl Failure {
    /// An error the agent answered. Those of most kinds have no code.
    pub fn of_agent(message: &str, code: Option<String>) -> Self {
        Self {
            message: format!("Agent error: {message}"),
            details: code.map(|code| Details {
                code,
                ..Details::default()
            }),
        }
    }

    /// What was waited for did not come in time.
    pub fn timeout(message: String) -> Self {
        Self::of_kind(ErrorCode::Timeout, message)
    }

    pub fn of_kind(code: ErrorCode, message: String) -> Self {
        Self {
            message,
            details: Some(Details {
                code: code.name(),
                ..Details::default()
            }),
        }
    }

    pub fn is(&self, code: ErrorCode) -> bool {
        self.details.as_ref().is_some_and(|d| d.code == code.name())
    }

    pub fn retry_after(mut self, seconds: Option<u64>) -> Self {
        if let Some(details) = &mut self.details {
            details.retry_after_s = seconds;
        }
        self
    }

    pub fn after_seq(mut self, seq: u64) -> Self {
        if let Some(details) = &mut self.details {
            details.after_seq = Some(seq);
        }
        self
    }

    /// Those of `e`, also when something else was said on top of it.
    pub fn details(e: &anyhow::Error) -> Option<&Details> {
        e.downcast_ref::<Self>()?.details.as_ref()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    #[test]
    fn its_details_are_found_under_what_was_said_on_top() {
        let why = Failure::timeout("Too late".into()).after_seq(7);
        let e = Err::<(), _>(why).context("Could not wait").unwrap_err();
        assert_eq!(format!("{e:#}"), "Could not wait: Too late");
        let details = serde_json::to_value(Failure::details(&e)).unwrap();
        assert_eq!(
            details,
            serde_json::json!({ "code": "timeout", "after_seq": 7 })
        );
        assert!(Failure::details(&Failure::of_agent("No", None).into()).is_none());
        assert!(Failure::details(&anyhow::anyhow!("No")).is_none());
    }
}
