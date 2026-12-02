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

/// A name for comparing, case left out char by char: the same text folds the same whatever
/// comes after it (`str::to_lowercase` writes a word-final sigma differently).
pub fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// What routing takes as a complete mention (`App::route`): any id in any case, enabled or
/// not, and the broadcasts exactly.
fn is_token(typed: &str, people: &[Person]) -> bool {
    typed == "all"
        || typed == "all?"
        || people.iter().any(|(id, ..)| id.eq_ignore_ascii_case(typed))
}

/// Where the mention being typed starts, while the input is still in its leading recipient
/// list. After a complete mention, a word with `@` starts the next one and any other word
/// starts the message. A mention that isn't complete may be a display name with spaces, or
/// even with an `@` (`@Research @Home`): the rest of the line belongs to it. Words end at any
/// whitespace, as in routing; a mention never spans a line. Linear in the input.
pub fn mention_start(input: &str, people: &[Person]) -> Option<usize> {
    if !input.starts_with('@') {
        return None;
    }
    let mut start = 0;
    loop {
        let rest = &input[start + 1..];
        let end = rest
            .find(char::is_whitespace)
            .map_or(input.len(), |n| start + 1 + n);
        if !is_token(&input[start + 1..end], people) {
            // A name candidate: only one that stays on its line.
            let single_line = !input[start..].contains(|c: char| c.is_whitespace() && c != ' ');
            return single_line.then_some(start);
        }
        let Some(next) = input[end..].find(|c: char| c != ' ').map(|n| end + n) else {
            // Only spaces after it, if anything: still in the list.
            return (!input[end..].contains(|c: char| c.is_whitespace() && c != ' '))
                .then_some(start);
        };
        // A newline or tab right after it, or a word without `@`: the message has begun.
        if next == end || !input[next..].starts_with('@') {
            return None;
        }
        start = next;
    }
}

/// Completions for what is typed: a command name at the start, a participant id after a
/// command that takes one, or a mention (`@`) in the leading recipient list. A mention finds a
/// participant by its id or display name, case-insensitively, and always completes to its id,
/// which is what routes (ADR 0030, 0036); only enabled ones are offered (ADR 0008).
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
    // A command's argument is an id: completed by id only.
    if takes_id {
        return people
            .iter()
            .filter(|(id, _, on)| *on && id.starts_with(last) && id.as_str() != last)
            .map(|(id, ..)| id.clone())
            .collect();
    }
    let Some(start) = mention_start(input, people) else {
        return vec![];
    };
    let mention = &input[start + 1..];
    let lower = fold(mention);
    if is_token(mention, people) {
        // Complete already: only its spelling is fixed, never swapped for someone else; `@all`
        // may still become `@all?` (everyone, nobody edits, ADR 0017).
        return people
            .iter()
            .filter(|(id, _, on)| *on && *id == lower && id != mention)
            .map(|(id, ..)| id.clone())
            .chain((mention == "all").then(|| "all?".to_string()))
            .map(|id| format!("@{id}"))
            .collect();
    }
    // An exact display name is that participant, enabled or not: a disabled one is not offered,
    // and no one else is offered in its place (names are unique, ADR 0030).
    if let Some((id, _, on)) = people.iter().find(|(_, name, _)| fold(name) == lower) {
        return if *on { vec![format!("@{id}")] } else { vec![] };
    }
    let one_word = !mention.contains(' ');
    people
        .iter()
        .filter(|(id, name, on)| {
            *on && ((one_word && id.starts_with(&lower)) || fold(name).starts_with(&lower))
        })
        .map(|(id, ..)| format!("@{id}"))
        .chain(
            ["all", "all?"]
                .into_iter()
                .filter(|all| one_word && all.starts_with(mention))
                .map(|all| format!("@{all}")),
        )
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
            ["@claude"],
            "an exact name is that one"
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
        assert_eq!(
            complete("/model use opus", &people),
            ["opus2"],
            "a command takes ids"
        );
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
        let people = roster(&[("reviewer", "Review", false), ("pro", "Review Pro", true)]);
        assert!(
            complete("@reviewer Pro", &people).is_empty(),
            "a disabled id still routes"
        );
        assert!(
            complete("@Review", &people).is_empty(),
            "a disabled exact name: no one in its place"
        );
        assert_eq!(complete("@Review P", &people), ["@pro"]);
    }

    #[test]
    fn mentions_end_where_routing_ends_them() {
        let people = roster(&[
            ("codex", "Codex", true),
            ("rev", "Big Reviewer", true),
            ("home", "Research @Home", true),
            ("hands", "All Hands", true),
        ]);
        assert!(
            complete("@codex\nDiscuss @Big Rev", &people).is_empty(),
            "a newline ends the list"
        );
        assert_eq!(complete("@Research @Ho", &people), ["@home"]);
        assert_eq!(mention_start("@Research @Ho", &people), Some(0));
        assert_eq!(mention_start("@codex  @Big Re", &people), Some(8));
        assert_eq!(complete("@codex  @Big Re", &people), ["@rev"]);
        assert_eq!(
            complete("@All Ha", &people),
            ["@hands"],
            "`@All` is no broadcast"
        );
        assert_eq!(mention_start("hi @x", &people), None);
        let people = roster(&[("osa", "ΟΣΑ", true)]);
        assert_eq!(complete("@ΟΣ", &people), ["@osa"], "folded char by char");
    }
}
