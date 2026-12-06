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
        name: "/continue",
        args: "",
        help: "give dialogues paused at the turn limit another round",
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

use crate::domain::registry::fold;

/// Whether the mention word `typed` is complete as routing takes it (`App::route`): an id as
/// written, enabled or not, the broadcasts, and an id in another ASCII case unless the text
/// from it on (`rest`) may be a display name of several words that starts with it (then the
/// user may be typing that name, and routing would ask which one).
// shortcut: a display name that itself holds another participant's `@id` (`Codex @Claude
// Review`) can make the popup offer that name over the separate mentions; Enter still routes
// right. Refusing `@` in names (an ADR 0030 change) would remove the case.
fn is_token(typed: &str, rest: &str, people: &[Person]) -> bool {
    if typed == "all" || typed == "all?" || people.iter().any(|(id, ..)| id == typed) {
        return true;
    }
    if !people.iter().any(|(id, ..)| id.eq_ignore_ascii_case(typed)) {
        return false;
    }
    // Only as much of the rest as a name could take: linear however long the input.
    let (word, rest) = (fold(typed), folded_head(rest, people));
    !people.iter().any(|(id, name, _)| {
        let name = fold(name);
        // Another's name that is this word (another spelling of it), or any name that starts
        // with it and goes on.
        // Its own names don't compete: routing takes the id either way.
        let other = !id.eq_ignore_ascii_case(typed);
        let several = other
            && (name == word
                || name
                    .strip_prefix(&word)
                    .is_some_and(|after| after.starts_with(char::is_whitespace)));
        let fits = name.starts_with(&rest)
            || rest
                .strip_prefix(&name)
                .is_some_and(|after| after.starts_with(char::is_whitespace));
        several && fits
    })
}

/// The start of `text` a display name could cover, folded: one folded char longer than the
/// longest folded name (folding may lengthen text: `ß` is `ss`). Linear however long `text` is.
pub fn folded_head(text: &str, people: &[Person]) -> String {
    let longest = people
        .iter()
        .map(|(_, n, _)| fold(n).chars().count())
        .max()
        .unwrap_or(0);
    let (mut head, mut count) = (String::new(), 0);
    for c in text.chars() {
        if count > longest {
            break;
        }
        let folded = fold(&c.to_string());
        count += folded.chars().count();
        head.push_str(&folded);
    }
    head
}

/// Where the mention being typed starts, while the input is still in its leading recipient
/// list. After a complete mention, whitespace and then `@` start the next one and any other
/// word starts the message, as in routing. Anything else may be a display name with spaces or
/// an `@` (`@Research @Home`): the rest of the input belongs to it, if it stays on one line.
/// Linear in the input.
pub fn mention_start(input: &str, people: &[Person]) -> Option<usize> {
    if !input.starts_with('@') {
        return None;
    }
    let mut start = 0;
    loop {
        let end = input[start + 1..]
            .find(char::is_whitespace)
            .map_or(input.len(), |n| start + 1 + n);
        if !is_token(&input[start + 1..end], &input[start + 1..], people) {
            return (!input[start..].contains(['\n', '\r'])).then_some(start);
        }
        match input[end..].find(|c: char| !c.is_whitespace()) {
            // Only whitespace after it, if anything: still in the list.
            None => return Some(start),
            Some(n) if input[end + n..].starts_with('@') => start = end + n,
            Some(_) => return None,
        }
    }
}

/// Completions for what is typed: a command name at the start, a participant id after a
/// command that takes one, or a mention (`@`) in the leading recipient list. A mention finds a
/// participant by its id (any ASCII case, as routing does) or its display name, and always
/// completes to its id, which is what routes (ADR 0030, 0036); only enabled ones are offered
/// (ADR 0008). A complete mention is never swapped for someone else.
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
    let first = mention
        .split(char::is_whitespace)
        .next()
        .unwrap_or_default();
    if is_token(first, mention, people) {
        // Complete, and finished once a space follows; `@all` may still become `@all?`
        // (everyone, nobody edits, ADR 0017), and an id in another case its own spelling.
        if mention == "all" {
            return vec!["@all?".to_string()];
        }
        return people
            .iter()
            .filter(|(id, _, on)| *on && mention.eq_ignore_ascii_case(id) && id != mention)
            .map(|(id, ..)| format!("@{id}"))
            .collect();
    }
    // After a first word that routes (an id in another case), a complete mention typed later
    // (`@all?`, `@claude`) is a recipient of its own, never folded into a name: Tab must not
    // drop it or the read-only marker (ADR 0008, 0017).
    let first_routes = people.iter().any(|(id, ..)| id.eq_ignore_ascii_case(first));
    if first_routes
        && mention.split(char::is_whitespace).skip(1).any(|w| {
            w.strip_prefix('@').is_some_and(|w| {
                w == "all"
                    || w == "all?"
                    || people.iter().any(|(id, ..)| id.eq_ignore_ascii_case(w))
            })
        })
    {
        return vec![];
    }
    let one_word = first == mention;
    let id_matches = |id: &str| {
        id.to_ascii_lowercase()
            .starts_with(&mention.to_ascii_lowercase())
    };
    // The id routing would take (any ASCII case), or an exact display name, is that one: no one
    // else is offered in its place, and a disabled one is not offered (names are unique, ADR 0030).
    let typed = folded_head(mention, people);
    // The id routing would take, or an exact display name, is that one: no one else is offered
    // in its place, and a disabled one is not offered (two names folding alike are both offered).
    let exact: Vec<&Person> = people
        .iter()
        .filter(|(id, name, _)| {
            (one_word && id.eq_ignore_ascii_case(mention))
                || (!typed.is_empty() && fold(name) == typed)
        })
        .collect();
    // The name exactly as written is that participant, as routing's hint takes it: disabled,
    // it is not offered, and no look-alike is offered in its place.
    let literal = exact.iter().find(|(_, name, _)| name == mention);
    if let Some((id, _, true)) = literal {
        return vec![format!("@{id}")];
    }
    // A disabled name typed exactly, in any case: no other name is offered in its place.
    let disabled_literal = literal.is_some()
        || exact
            .iter()
            .any(|(_, name, on)| !*on && !typed.is_empty() && fold(name) == typed);
    let mut exact: Vec<&Person> = exact.into_iter().filter(|(_, _, on)| *on).collect();
    if !disabled_literal && !exact.is_empty() {
        // An id that differs only in ASCII case first: Enter would take it (ADR 0027).
        exact.sort_by_key(|(id, ..)| !id.eq_ignore_ascii_case(mention));
        return exact.into_iter().map(|(id, ..)| format!("@{id}")).collect();
    }
    // Id and name prefixes, and the broadcasts; a disabled name typed exactly keeps ids and
    // broadcasts but offers no other name in its place.
    people
        .iter()
        .filter(|(id, name, on)| {
            *on && ((one_word && id_matches(id))
                || (!disabled_literal && fold(name).starts_with(&typed)))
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
        let people = roster(&[
            ("claude", "All? Reviewer", true),
            ("codex", "Codex", true),
            ("rev", "Codex Reviewer", true),
            ("kit", "Kit", true),
            ("k", "K", true),
            ("bigr", "Big\u{a0}Reviewer", true),
        ]);
        assert!(
            complete("@all? ", &people).is_empty(),
            "a finished broadcast stays"
        );
        assert!(complete("@all?  hi", &people).is_empty());
        assert_eq!(
            complete("@Codex Rev", &people),
            ["@rev"],
            "a name past a cased id"
        );
        assert_eq!(complete("@K", &people), ["@k"], "the id routing would take");
        assert_eq!(
            complete("@Big\u{a0}Re", &people),
            ["@bigr"],
            "a non-breaking space"
        );
        assert_eq!(mention_start("@codex\n@Codex Rev", &people), Some(7));
        let people = roster(&[("codex", "Codex", true), ("claude", "Claude", true)]);
        assert_eq!(
            complete("@Codex @cl", &people),
            ["@claude"],
            "a cased id ends its mention"
        );
        assert_eq!(complete("@Codex", &people), ["@codex"]);
        let people = roster(&[
            ("codex", "Codex", true),
            ("claude", "Claude", true),
            ("rev", "Codex Reviewer", true),
            ("old", "", false),
        ]);
        assert_eq!(
            complete("@Codex @cl", &people),
            ["@claude"],
            "not a way into the name"
        );
        assert_eq!(
            complete("@Codex Re", &people),
            ["@rev"],
            "still maybe the name"
        );
        assert_eq!(
            complete("@", &people).len(),
            5,
            "an empty name hides no one"
        );
        let people = roster(&[
            ("claude", "Codex @all? Review", true),
            ("codex", "Codex", true),
            ("cl", "Codex @cl", true),
            ("claudia", "Claudia", true),
        ]);
        assert!(
            complete("@Codex @all? ", &people).is_empty(),
            "a typed @all? stays"
        );
        let with_help = roster(&[
            ("codex", "Codex", true),
            ("claude", "Claude", true),
            ("help", "Codex @claude Help", true),
        ]);
        assert!(
            complete("@Codex @claude", &with_help).is_empty(),
            "a typed @id stays"
        );
        assert!(
            complete("@Codex @Claude Re", &with_help).is_empty(),
            "in any case"
        );
        let streets = roster(&[("b", "Strasse", true), ("a", "Straße", true)]);
        assert_eq!(
            complete("@Straße", &streets),
            ["@a"],
            "the spelling typed is that one"
        );
        let streets = roster(&[("b", "Strasse", true), ("a", "Straße", false)]);
        assert!(
            complete("@Straße", &streets).is_empty(),
            "disabled: no look-alike"
        );
        let hidden = roster(&[("codex", "Codex", true), ("old", "Cod", false)]);
        assert_eq!(
            complete("@cod", &hidden),
            ["@codex"],
            "a disabled name hides no id"
        );
        let own = roster(&[("codex", "Codex Reviewer", true)]);
        assert!(
            complete("@Codex Reviewer", &own).is_empty(),
            "its own name: the prompt stays"
        );
        let old = roster(&[("old", "Review", false), ("pro", "Review Pro", true)]);
        assert!(
            complete("@review", &old).is_empty(),
            "a disabled name in any case"
        );
        let home = roster(&[("r", "Research @Home", true), ("home", "Home", true)]);
        assert_eq!(
            complete("@Research @Home", &home),
            ["@r"],
            "@Home is part of the name"
        );
        let streets = roster(&[("strasse", "Strasse", true), ("a", "Straße", true)]);
        assert_eq!(
            complete("@STRASSE", &streets),
            ["@strasse", "@a"],
            "both, the id first"
        );
        assert_eq!(
            complete("@Codex @clau", &people),
            ["@claude", "@claudia"],
            "a name ends at a word"
        );
        let people = roster(&[("osa", "ΟΣΑ", true)]);
        assert_eq!(complete("@ΟΣ", &people), ["@osa"], "folded char by char");
    }
}
