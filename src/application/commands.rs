//! The slash commands (ADR 0008): one static table, so `/help` and completion can't drift
//! from what the app accepts.

pub struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "/help",
        args: "",
        help: "list the commands",
    },
    Command {
        name: "/clear",
        args: "",
        help: "start a new thread",
    },
    Command {
        name: "/resume",
        args: "[n|id]",
        help: "list past threads, or reopen one (by number or id)",
    },
    Command {
        name: "/exit",
        args: "",
        help: "quit (also Ctrl-D on an empty line, or Ctrl-C twice)",
    },
    Command {
        name: "/status",
        args: "",
        help: "each participant: ready or why not; talk and edit state",
    },
    Command {
        name: "/usage",
        args: "[thread|today|all]",
        help: "plan limits of claude and codex (5h, week), then tokens and cost per model",
    },
    Command {
        name: "/worktrees",
        args: "[clean [id]]",
        help: "the read-only agents' mirrors of this checkout, with sizes; or remove them",
    },
    Command {
        name: "/log",
        args: "",
        help: "open the whole thread as Markdown in the configured `editor`",
    },
    Command {
        name: "/compact",
        args: "[id]",
        help: "summarize a free model's history so its start isn't dropped",
    },
    Command {
        name: "/context",
        args: "[id]",
        help: "what each participant has seen and how full its window is",
    },
    Command {
        name: "/handoff",
        args: "<id> [from <id>] [note] | <id> raw [n]",
        help: "a summary of the thread to <id>, which then becomes the default",
    },
    Command {
        name: "/models",
        args: "",
        help: "list the models",
    },
    Command {
        name: "/model",
        args: "add | enable|disable|use|test|remove <id>",
        help: "add a free model step by step; switch one on or off, make it the default, ping it, or remove it (when nothing uses it)",
    },
    Command {
        name: "/talk",
        args: "on|off|show|allow a->b|deny a->b",
        help: "model-to-model talk: the switch and who may ask whom",
    },
    Command {
        name: "/budget",
        args: "<tokens>",
        help: "model-to-model token budget per message",
    },
    Command {
        name: "/turns",
        args: "<n>",
        help: "model-to-model turns per message",
    },
    Command {
        name: "/quiet",
        args: "",
        help: "after a crash: confirm no writer is still running, unlock edits",
    },
];

/// The generated `/help` text.
pub fn help() -> String {
    let width = COMMANDS
        .iter()
        .map(|c| c.name.len() + c.args.len() + 1)
        .max()
        .unwrap_or(0);
    let mut lines: Vec<String> = COMMANDS
        .iter()
        .map(|c| {
            let usage = format!("{} {}", c.name, c.args);
            format!("{:width$}  {}", usage.trim_end(), c.help)
        })
        .collect();
    lines.push(String::new());
    lines.push(
        "@id or @all at the start of a message picks who gets it; \\/ sends a literal /.".into(),
    );
    lines.push("Enter sends, Alt-Enter (or Shift-Enter) adds a line, Tab completes, Esc cancels running replies, PgUp/PgDn scroll.".into());
    lines.join("\n")
}

/// Completions for what is typed: a command name at the start, a participant id after a
/// command that takes one, or a mention (`@`) among the leading mentions. `people` are
/// (id, display name): a participant is found by either, case-insensitively, and always
/// completes to its id, which is what routes (ADR 0030, 0036).
pub fn complete(input: &str, people: &[(String, String)]) -> Vec<String> {
    let words: Vec<&str> = input.split(' ').collect();
    let last = *words.last().unwrap_or(&"");
    if words.len() == 1 && last.starts_with('/') {
        return COMMANDS
            .iter()
            .map(|c| c.name.to_string())
            .filter(|name| name.starts_with(last) && name != last)
            .collect();
    }
    let takes_id = matches!(
        words.as_slice(),
        ["/context" | "/compact", _]
            | [
                "/model",
                "enable" | "disable" | "use" | "test" | "remove",
                _
            ]
    );
    let is_token = |typed: &str| {
        let lower = typed.to_lowercase();
        lower == "all" || lower == "all?" || people.iter().any(|(id, _)| *id == lower)
    };
    // A participant by id or display name, any case; it always completes to its id. A complete
    // routing token (an id in any case, `all`, `all?`) is never swapped for someone else: only
    // its own spelling is fixed (ADR 0017, 0030).
    let found = |typed: &str| -> Vec<String> {
        let lower = typed.to_lowercase();
        if is_token(typed) {
            return people
                .iter()
                .filter(|(id, _)| *id == lower && id != typed)
                .map(|(id, _)| id.clone())
                .collect();
        }
        people
            .iter()
            .filter(|(id, name)| id.starts_with(&lower) || name.to_lowercase().starts_with(&lower))
            .map(|(id, _)| id.clone())
            .collect()
    };
    if takes_id {
        return found(last);
    }
    let leading = words.iter().take_while(|w| w.starts_with('@')).count();
    if leading == words.len()
        && let Some(partial) = last.strip_prefix('@')
    {
        // `@all?`: everyone, nobody edits (ADR 0017).
        let all = ["all", "all?"]
            .into_iter()
            .filter(|all| all.starts_with(partial) && *all != partial)
            .map(String::from);
        return found(partial)
            .into_iter()
            .chain(all)
            .map(|id| format!("@{id}"))
            .collect();
    }
    // A display name with spaces (`@Opus 2`): the words after the last leading `@` are part of
    // it, unless that mention is already complete, and then they are the message.
    if leading > 0 && !is_token(words[leading - 1].trim_start_matches('@')) {
        let typed = words[leading - 1..].join(" ").to_lowercase();
        let typed = typed.trim_start_matches('@');
        return people
            .iter()
            .filter(|(_, name)| name.to_lowercase().starts_with(typed))
            .map(|(id, _)| format!("@{id}"))
            .collect();
    }
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> Vec<(String, String)> {
        ["claude", "codex", "llama"]
            .map(|id| (id.to_string(), id.to_string()))
            .to_vec()
    }

    #[test]
    fn help_lists_every_command() {
        let help = help();
        for c in COMMANDS {
            assert!(help.contains(c.name), "{}", c.name);
        }
    }

    #[test]
    fn completes_commands_ids_and_mentions() {
        assert_eq!(complete("/mo", &ids()), ["/models", "/model"]);
        assert_eq!(complete("/model use c", &ids()), ["claude", "codex"]);
        assert_eq!(complete("/context l", &ids()), ["llama"]);
        assert_eq!(complete("@c", &ids()), ["@claude", "@codex"]);
        assert_eq!(complete("@codex @a", &ids()), ["@all", "@all?"]);
        assert_eq!(complete("@all", &ids()), ["@all?"]);
        assert!(
            complete("hello @c", &ids()).is_empty(),
            "only leading mentions route"
        );
        assert!(complete("/models", &ids()).is_empty(), "already complete");
    }

    #[test]
    fn completes_by_display_name_to_the_id() {
        let people: Vec<(String, String)> =
            [("claude", "Opus"), ("opus2", "Opus 2"), ("haiku", "Haiku")]
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .to_vec();
        assert_eq!(complete("@Op", &people), ["@claude", "@opus2"]);
        assert_eq!(
            complete("@opus2", &people),
            Vec::<String>::new(),
            "already the id"
        );
        assert_eq!(
            complete("@Haiku", &people),
            ["@haiku"],
            "case is not the id's"
        );
        assert_eq!(complete("@haiku", &people), Vec::<String>::new());
        assert_eq!(complete("/model use opus", &people), ["claude", "opus2"]);
        assert_eq!(
            complete("@Opus 2", &people),
            ["@opus2"],
            "a name with a space"
        );
        assert_eq!(complete("@Opus 2 hi", &people), Vec::<String>::new());
        assert!(
            complete("@haiku hi", &people).is_empty(),
            "after an id: the message"
        );
    }

    #[test]
    fn a_complete_mention_is_never_swapped_for_another_participant() {
        let people: Vec<(String, String)> = [("claude", "All? Reviewer"), ("codex", "Reviewer")]
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .to_vec();
        assert!(
            complete("@all?", &people).is_empty(),
            "the read-only broadcast stays"
        );
        assert_eq!(complete("@all", &people), ["@all?"]);
        let people: Vec<(String, String)> = [("codex", "Codex"), ("helper", "Codex Helper")]
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .to_vec();
        assert!(complete("@codex", &people).is_empty(), "an exact id stays");
        assert!(
            complete("@codex h", &people).is_empty(),
            "words after an id are the message"
        );
    }
}
