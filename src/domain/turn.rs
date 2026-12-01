//! What a running turn reports and how it ended (ADR 0004, 0005): the contract between the
//! adapters, which produce these events, and the app, which consumes them.

use crate::domain::grants::ApprovalRequest;
use crate::domain::limits::Limits;

/// What a running turn reports, mapped from each CLI's own events.
#[derive(Debug, Clone, PartialEq)]
pub enum PEvent {
    /// The CLI's native session/thread id, kept so the next turn resumes it.
    Session(String),
    /// The prompt was written to the CLI (ADR 0035): it has the prompt, whatever comes next.
    Delivered,
    TextDelta(String),
    /// A whole message: Codex sends no deltas.
    Message(String),
    /// A tool the agent ran, as one line.
    Tool(String),
    Usage {
        input: u64,
        output: u64,
        cost_usd: Option<f64>,
        /// Counted by roundtable because the provider didn't report it (ADR 0005).
        estimated: bool,
    },
    Error(String),
    /// The CLI's plan limits (ADR 0014): Claude reports them in its stream, Codex in its
    /// session file, read when the turn ends.
    Limits(Limits),
    /// Claude asks before using a tool (ADR 0018, writer turns only): it waits until the
    /// loop answers `request_id` on its stdin.
    Approval(ApprovalRequest),
    /// A `can_use_tool` request roundtable can't read (no tool name, say): denied at once
    /// with this `request_id`, so Claude never waits on an answer that can't come.
    Unreadable(String),
    /// Always the last event of a turn, sent after the process and its group are gone.
    Done(Outcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Interrupted,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Complete => "complete",
            Outcome::Interrupted => "interrupted",
            Outcome::Failed => "failed",
        }
    }
}

/// Whether a CLI's error text says the model itself is the problem (ADR 0028): unknown,
/// unavailable to the account, or rejected. Any other failure is transient. A heuristic until
/// recorded CLI error fixtures pin the wording of each version.
pub fn is_model_failure(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("model")
        && [
            "not found",
            "does not exist",
            "not exist",
            "not available",
            "unknown model",
            "not supported",
            "invalid model",
            "no access",
        ]
        .iter()
        .any(|p| text.contains(p))
}
