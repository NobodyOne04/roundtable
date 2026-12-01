//! Tool approvals (ADR 0018): the request a CLI asks about, and whether a granted rule
//! covers it. Pure: the card, the grants list and the answer live in the application.

use serde_json::Value;

/// One `can_use_tool` request from Claude (recorded with 2.1.332).
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub request_id: String,
    pub tool: String,
    /// The tool's input, sent back unchanged with an allow.
    pub input: Value,
    /// One line for the card: the command, the file, or the input as JSON.
    pub summary: String,
    /// Claude's own suggested rule for this tool (`ruleContent`, e.g. `cargo test:*`): what
    /// "allow for this thread" grants. `None`: only once or deny.
    pub rule: Option<String>,
}

/// Whether Claude's suggested `rule` (its `ruleContent`) covers this request: `prefix *` or
/// `prefix:*` match a command starting with `prefix` (whole words), anything else must be
/// the command or path exactly. Matched against the request's full input, never the card's
/// shortened text, and never for a command with shell control syntax: `cargo test:*` must
/// not let `cargo test; rm -rf ~` through, so such a command is always asked.
pub(crate) fn rule_covers(rule: &str, request: &ApprovalRequest) -> bool {
    let Some(subject) = ["command", "file_path", "path", "url", "pattern"]
        .iter()
        .find_map(|k| request.input.get(k).and_then(serde_json::Value::as_str))
    else {
        return false;
    };
    const CONTROL: &[char] = &[
        ';', '&', '|', '`', '$', '<', '>', '(', ')', '{', '}', '\n', '\r', '\\',
    ];
    if subject.contains(CONTROL) {
        return false;
    }
    match rule.strip_suffix(" *").or_else(|| rule.strip_suffix(":*")) {
        Some(prefix) => {
            subject == prefix
                || subject
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(' '))
        }
        None => subject == rule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(command: &str) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool: "Bash".into(),
            input: json!({ "command": command }),
            summary: command.into(),
            rule: None,
        }
    }

    #[test]
    fn a_rule_covers_whole_words_and_never_shell_control_syntax() {
        assert!(rule_covers("cargo test:*", &bash("cargo test")));
        assert!(rule_covers("cargo test *", &bash("cargo test --lib")));
        assert!(
            !rule_covers("cargo test:*", &bash("cargo tests")),
            "whole words"
        );
        assert!(!rule_covers("cargo test:*", &bash("cargo test; rm -rf ~")));
        assert!(!rule_covers("cargo test:*", &bash("cargo test $(whoami)")));
        assert!(rule_covers("ls", &bash("ls")), "exact");
        assert!(!rule_covers("ls", &bash("ls -la")));
    }
}
