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

/// One participant as completion sees it: its id, display name and whether it is enabled.
pub type Person = (String, String, bool);

/// Where the mention being typed starts: the last of the leading `@` words. A display name may
/// have spaces (`@Opus 2`), so the words after it can still be part of it.
pub fn mention_start(input: &str) -> Option<usize> {
    let mut start = None;
    let mut at = 0;
    for word in input.split(' ') {
        if !word.starts_with('@') {
            break;
        }
        start = Some(at);
        at += word.len() + 1;
    }
    start
}

/// Completions for what is typed: a command name at the start, a participant id after a
/// command that takes one, or a mention (`@`) among the leading mentions. A participant is
/// found by its id or display name, case-insensitively, and always completes to its id, which is
/// what routes (ADR 0030, 0036); only enabled ones are offered (ADR 0008).
pub fn complete(input: &str, people: &[Person]) -> Vec<String> {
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
    // What routing takes as a complete mention: any id in any case, enabled or not, and the
    // broadcasts exactly. Tab never swaps one for someone else, only fixes its spelling.
    let is_token = |typed: &str| {
        typed == "all"
            || typed == "all?"
            || people.iter().any(|(id, ..)| *id == typed.to_lowercase())
    };
    // Enabled participants whose id or name starts with `typed`; an exact name first, so Tab on
    // a full name never picks a longer one (names are unique, ADR 0030).
    let matching = |typed: &str, by_id: bool| -> Vec<String> {
        let typed = typed.to_lowercase();
        let mut found: Vec<(bool, String)> = people
            .iter()
            .filter(|(_, _, enabled)| *enabled)
            .filter_map(|(id, name, _)| {
                let name = name.to_lowercase();
                let hit = (by_id && id.starts_with(&typed)) || name.starts_with(&typed);
                hit.then(|| (name != typed, id.clone()))
            })
            .collect();
        found.sort_by_key(|(inexact, _)| *inexact);
        found.into_iter().map(|(_, id)| id).collect()
    };
    let found = |typed: &str| -> Vec<String> {
        if is_token(typed) {
            let lower = typed.to_lowercase();
            return people
                .iter()
                .filter(|(id, _, enabled)| *enabled && *id == lower && id != typed)
                .map(|(id, ..)| id.clone())
                .collect();
        }
        matching(typed, true)
    };
    if takes_id {
        return found(last);
    }
    let Some(start) = mention_start(input) else {
        return vec![];
    };
    let mention = &input[start + 1..];
    if !mention.contains(' ') {
        // `@all?`: everyone, nobody edits (ADR 0017).
        let all = ["all", "all?"]
            .into_iter()
            .filter(|all| all.starts_with(mention) && *all != mention)
            .map(String::from);
        return found(mention)
            .into_iter()
            .chain(all)
            .map(|id| format!("@{id}"))
            .collect();
    }
    // A display name with spaces, unless its first word is already a complete mention: then
    // the words after it are the message.
    let first = mention.split(' ').next().unwrap_or_default();
    if is_token(first) {
        return vec![];
    }
    matching(mention, false)
        .into_iter()
        .map(|id| format!("@{id}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> Vec<Person> {
        ["claude", "codex", "llama"]
            .map(|id| (id.to_string(), id.to_string(), true))
            .to_vec()
    }

    fn roster(list: &[(&str, &str, bool)]) -> Vec<Person> {
        list.iter()
            .map(|(id, name, on)| (id.to_string(), name.to_string(), *on))
            .collect()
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
        let people = roster(&[
            ("opus2", "Opus 2", true),
            ("claude", "Opus", true),
            ("haiku", "Haiku", true),
        ]);
        assert_eq!(complete("@Op", &people), ["@opus2", "@claude"]);
        assert_eq!(
            complete("@Opus", &people),
            ["@claude", "@opus2"],
            "the exact name first"
        );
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
        let people = roster(&[
            ("claude", "All? Reviewer", true),
            ("codex", "Reviewer", true),
        ]);
        assert!(
            complete("@all?", &people).is_empty(),
            "the read-only broadcast stays"
        );
        assert_eq!(complete("@all", &people), ["@all?"]);
        let people = roster(&[("codex", "Codex", true), ("helper", "Codex Helper", true)]);
        assert!(complete("@codex", &people).is_empty(), "an exact id stays");
        assert!(
            complete("@codex h", &people).is_empty(),
            "words after an id are the message"
        );
    }
}
