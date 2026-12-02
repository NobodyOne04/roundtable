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
    /// An error the turn goes on after (Codex's `error`), or one roundtable noticed itself.
    /// Shown, never taken as a model rejection: the CLI may have recovered (ADR 0028).
    Error(String),
    /// The error that ended the turn, as the CLI said it (Claude's error `result`, Codex's
    /// `turn.failed`): what tells a model rejection (ADR 0028).
    Failed(String),
    /// The tail of a failed CLI's stderr, sent once after the process is gone. Shown like an
    /// error; it tells a model rejection when the terminal error did not. `front_cut`: its first
    /// line was cut at the front, so it may start with the end of a key (the loop strips that).
    Stderr {
        text: String,
        front_cut: bool,
    },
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
    /// The provider confirmed the reply ended normally (`finish_reason` `stop` or a tool call),
    /// sent before `Done`. Without it (a length cut, a filter, any CLI) a held piece of a key at
    /// the reply's end is not released: the safe default.
    Stopped,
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
    names_a_failure(text)
}

const FAILURE_PHRASES: [&str; 8] = [
    "not found",
    "does not exist",
    "not exist",
    "not available",
    "unknown model",
    "not supported",
    "invalid model",
    "no access",
];

/// Byte offsets of `needle` in `text`, ASCII case-insensitive (offsets stay valid in `text`).
fn find_all(text: &str, needle: &str) -> Vec<usize> {
    text.as_bytes()
        .windows(needle.len())
        .enumerate()
        .filter(|(_, w)| w.eq_ignore_ascii_case(needle.as_bytes()))
        .map(|(at, _)| at)
        .collect()
}

fn contains(text: &str, needle: &str) -> bool {
    text.as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Whether `text` names the model and one of the failure phrases (linear).
fn names_a_failure(text: &str) -> bool {
    contains(text, "model") && FAILURE_PHRASES.iter().any(|p| contains(text, p))
}

/// Where the phrase that marks a model failure starts in `text`: of the phrases present, the
/// one closest to a mention of "model", so an unrelated `not found` earlier is not taken.
fn failure_phrase(text: &str) -> Option<usize> {
    let models = find_all(text, "model"); // ascending
    if models.is_empty() {
        return None;
    }
    let distance = |at: usize| {
        let i = models.partition_point(|&m| m < at);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter_map(|i| models.get(i))
            .map(|&m| m.abs_diff(at))
            .min()
            .unwrap_or(usize::MAX)
    };
    FAILURE_PHRASES
        .iter()
        .flat_map(|p| find_all(text, p))
        .min_by_key(|&at| distance(at))
}

/// The words that say why the model was rejected, at most `max` characters around the phrase
/// `is_model_failure` matched: a long CLI error is shown clipped, and this part must stay.
pub fn model_failure_reason(text: &str, max: usize) -> Option<String> {
    // One line must say it, or two adjacent ones (a wrapped message); lines further apart, or
    // separate messages, are unrelated.
    let lines: Vec<&str> = text.lines().collect();
    let wrapped;
    let line = match lines.iter().find(|l| is_model_failure(l)) {
        Some(line) => *line,
        None => {
            // A wrapped line continues the sentence; a new message (`DNS record not found`)
            // starts with a capital. Classified joined by a space, shown with its line break:
            // joining could rebuild a key that has a space in it.
            wrapped = lines
                .windows(2)
                .filter(|pair| !pair[1].trim_start().starts_with(char::is_uppercase))
                .find(|pair| is_model_failure(&format!("{} {}", pair[0], pair[1])))
                .map(|pair| format!("{}\n{}", pair[0], pair[1]))?;
            wrapped.as_str()
        }
    };
    // Offsets are the same with a space or a line break between the two lines.
    let at = failure_phrase(&line.replace('\n', " "))?;
    let around = line[..at].chars().count().saturating_sub(max / 2);
    let reason: String = line.chars().skip(around).take(max).collect();
    Some(reason.trim().to_string())
}

/// What the loop's cancel map is keyed by: a participant's turn, or one `/compact` run of
/// it (ADR 0021), which runs beside its turns.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskKey {
    Turn(String),
    Compaction(String, u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_a_model_was_rejected_is_found_in_a_long_error() {
        let long = format!(
            "{} Model not found: gpt-x {}",
            "x".repeat(2_000),
            "y".repeat(2_000)
        );
        let reason = model_failure_reason(&long, 60).unwrap();
        assert!(reason.contains("Model not found: gpt-x"), "{reason}");
        assert!(reason.chars().count() <= 60);
        let lines = "starting\nerror: model gpt-x does not exist\nbye";
        assert_eq!(
            model_failure_reason(lines, 300).as_deref(),
            Some("error: model gpt-x does not exist")
        );
        assert_eq!(model_failure_reason("request timed out", 300), None);
        assert_eq!(
            model_failure_reason("Retrying model request\nDNS record not found", 300),
            None,
            "two unrelated lines"
        );
        assert!(
            model_failure_reason("The model gpt-x\nis not supported for this account", 300)
                .is_some(),
            "a wrapped message"
        );
        assert!(
            model_failure_reason("The requested model\n'gpt-x' is not supported", 300).is_some(),
            "a wrapped message that goes on with a quote"
        );
        // Shown as written: a space join could rebuild a key that has a space in it.
        let wrapped = model_failure_reason("The model gpt-x\nis not supported", 300).unwrap();
        assert_eq!(wrapped, "The model gpt-x\nis not supported");
        // Characters that lower-case into more bytes do not shift the excerpt.
        let wide = format!("{} model not found: gpt-x", "İ".repeat(500));
        assert!(
            model_failure_reason(&wide, 40)
                .unwrap()
                .contains("model not found")
        );
    }
}
