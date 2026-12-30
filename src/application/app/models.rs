//! The registry in the app (ADR 0011, 0022, 0032, 0034): /models, /model add, remove, enable, test.

use super::*;

impl App {
    pub(super) fn models_table(&self) -> String {
        let mut rows = vec![];
        for p in &self.registry.participants {
            let mut tags = vec![];
            if self.registry.default() == Some(p.id.as_str()) {
                tags.push("default");
            }
            if self.registry.writer() == Some(p.id.as_str()) {
                tags.push(if !self.locked() {
                    "writer"
                } else {
                    "writer, locked"
                });
            }
            let state = match (p.enabled, self.availability(p)) {
                (false, _) => "disabled".to_string(),
                (true, Ok(())) => "ready".to_string(),
                (true, Err(why)) => format!("unavailable: {why}"),
            };
            let kind = match p.adapter {
                Adapter::Cli(kind) => kind.id(),
                Adapter::OpenAi => "openai",
            };
            let model = p
                .model
                .as_deref()
                .map(|m| format!(", {m}"))
                .unwrap_or_default();
            let tags = if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join(", "))
            };
            rows.push(format!("{} ({kind}{model}) {state}{tags}", p.id));
        }
        if rows.is_empty() {
            "no models: add one to models.toml".into()
        } else {
            rows.join("\n")
        }
    }

    /// The provider a speaker belongs to, for its colour (ADR 0036): `claude`, `codex`, `agy`, or
    /// `openai` for a free model; `None` for the ones that are not models.
    pub fn provider_of(&self, id: &str) -> Option<&'static str> {
        self.registry.get(id).map(|p| match p.adapter {
            Adapter::Cli(cli::Kind::Claude) => "claude",
            Adapter::Cli(cli::Kind::Codex) => "codex",
            Adapter::Cli(cli::Kind::Agy) => "agy",
            Adapter::OpenAi => "openai",
        })
    }

    /// How a speaker is shown (ADR 0036): its display name, `(removed)` once it is gone. The id
    /// is what routes and what the transcript records; this is only the label.
    pub fn label_of(&self, id: &str) -> String {
        if let Some(p) = self.registry.get(id) {
            return p.name.clone();
        }
        match self.removed_names.get(id) {
            Some(name) => format!("{name} (removed)"),
            None => id.to_string(),
        }
    }

    /// A chat label such as `claude → codex (may edit)` with each speaker's label
    /// (ADR 0036); the rest of the text is kept.
    pub fn display_who(&self, who: &str) -> String {
        // A sub-thread's indentation stays in front of the names (ADR 0039).
        let names = who.trim_start();
        let pad = &who[..who.len() - names.len()];
        let shown = names
            .split(" → ")
            .map(|part| {
                let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r));
                let label = self.label_of(word);
                if rest.is_empty() {
                    label
                } else {
                    format!("{label} {rest}")
                }
            })
            .collect::<Vec<_>>()
            .join(" → ");
        format!("{pad}{shown}")
    }

    /// The removed identities saved by an earlier run (the loop reads `removed.json` at start).
    pub fn load_removed(&mut self, identities: std::collections::BTreeSet<String>) {
        self.removed = identities;
    }

    /// `removed.json` exists but can't be read: which grants are dead is unknown, so none are
    /// restored and no removal is recorded over it (ADR 0032, fail closed).
    pub fn removed_unreadable(&mut self, why: String) {
        self.removed_unreadable = true;
        self.push(
            "roundtable",
            format!(
                "removed.json can't be read ({why}): /resume shows the chat but restores no \
                 grants, history, sessions or token counts, and no model can be removed. \
                 Fix or delete the file, then restart"
            ),
            LineKind::Error,
        );
    }

    /// Ids whose removal an earlier run did not finish: their mirrors are still there, so they
    /// stay reserved (ADR 0032, decision 3).
    pub fn reserve(&mut self, ids: impl IntoIterator<Item = String>) {
        let registry = &self.registry;
        self.removing
            .extend(ids.into_iter().filter(|id| registry.get(id).is_none()));
    }

    /// What `removed.json` must hold before `next` may be written: a crash between the two
    /// files then leaves a model that starts fresh, never one that gets its grants back.
    pub(crate) fn removed_with(&self, next: &Registry) -> std::collections::BTreeSet<String> {
        let mut removed = self.removed.clone();
        for p in &self.registry.participants {
            if next.get(&p.id).is_none() {
                removed.extend(removal_records(p));
            }
        }
        removed
    }

    pub(crate) fn removed_so_far(&self) -> &std::collections::BTreeSet<String> {
        &self.removed
    }

    /// Whether nothing recorded for this entry may be restored (ADR 0029): it is exactly what
    /// was removed, it carries a removed token, or it is back under a removed id with no token,
    /// whatever it points to now.
    pub(super) fn retired(&self, p: &Participant) -> bool {
        p.instance
            .as_deref()
            .is_some_and(|token| self.removed.contains(&removed_token(&p.id, token)))
            || self.removed.iter().any(|record| {
                record.split_once('/').is_some_and(|(id, identity)| {
                    id == p.id && (p.instance.is_none() || identity == p.identity)
                })
            })
    }

    /// Whether `/resume` may give this entry its history or session: not if it is retired, nor
    /// while what was removed is unknown.
    pub(super) fn restorable(&self, p: &Participant) -> bool {
        !self.removed_unreadable && !self.retired(p)
    }

    pub(crate) fn removed_is_unreadable(&self) -> bool {
        self.removed_unreadable
    }

    // shortcut: a clock read, a random id from inside the app (see `App::new`'s `run`).
    fn token() -> String {
        ulid::Ulid::generate().to_string()
    }

    /// A retired entry gets a fresh token, or it would have the identity it had before, or
    /// restore nothing for good (ADR 0029).
    pub(super) fn retoken(&self) -> Vec<Effect> {
        let tokens: Vec<NewToken> = self
            .registry
            .participants
            .iter()
            .filter(|p| self.retired(p))
            .map(|p| NewToken {
                id: p.id.clone(),
                replaces: p.instance.clone(),
                instance: Self::token(),
            })
            .collect();
        if tokens.is_empty() {
            return vec![];
        }
        vec![Effect::EditRegistry(FileEdit::Tokens(tokens))]
    }

    /// Why the live registry can't become `next`. Asked before a command writes the file and
    /// again when the file is read, so a refused change is never written.
    pub(crate) fn check_reload(&self, next: &Registry) -> Result<(), String> {
        // A token may only go with its entry (ADR 0029, decision 5); a retired one is replaced.
        for p in &next.participants {
            let Some(old) = self
                .registry
                .get(&p.id)
                .filter(|old| old.instance.is_some())
            else {
                continue;
            };
            let how = if p.instance.is_none() {
                "lost its"
            } else if p.instance != old.instance && !self.retired(old) {
                "had another put in place of its"
            } else {
                continue;
            };
            return Err(format!(
                "model `{}` {how} `instance` token; put it back, or remove the whole entry and \
                 add it again",
                p.id
            ));
        }
        // Its old mirror is still there: a new model under the id would meet it (ADR 0032).
        if let Some(p) = next
            .participants
            .iter()
            .find(|p| self.registry.get(&p.id).is_none() && self.removing.contains(&p.id))
        {
            return Err(format!(
                "`{id}` is reserved until its old mirror is cleaned: /worktrees clean {id}",
                id = p.id
            ));
        }
        // A removal that can't be recorded would be forgotten by the next run.
        let dropped = self
            .registry
            .participants
            .iter()
            .find(|p| next.get(&p.id).is_none());
        if self.removed_unreadable
            && let Some(p) = dropped
        {
            return Err(format!(
                "it drops model `{}`, which can't be recorded while removed.json can't be read; \
                 put the entry back, fix removed.json, restart, then remove the model",
                p.id
            ));
        }
        Ok(())
    }

    /// A read of `models.toml`.
    pub(super) fn reload(&mut self, next: Registry, checks: Checks) -> Vec<Effect> {
        if let Err(why) = self.check_reload(&next) {
            let why = format!("models.toml not applied, the previous registry stays: {why}");
            self.push("roundtable", why, LineKind::Error);
            return vec![];
        }
        self.apply_registry(next, checks, true)
    }

    /// `id` is leaving the table, however it was removed: its grants go, and a tombstone
    /// keeps them and its history from coming back (ADR 0029, 0032).
    fn tombstone(&mut self, id: &str) -> Vec<Effect> {
        let Some(p) = self.registry.get(id) else {
            return vec![];
        };
        let (identity, name) = (p.identity.clone(), p.name.clone());
        let records = removal_records(p);
        self.grants.retain(|g| g.participant != id);
        self.removed_names.insert(id.to_string(), name.clone());
        let record = record(
            router(),
            vec![self.party(id)],
            transcript::Kind::Settle,
            json!({ "removed": id, "identity": identity, "name": name }),
        )
        .durable();
        self.removed.extend(records);
        // Never with an unreadable `removed.json`: no removal gets this far then.
        vec![record, Effect::SaveRemoved(self.removed.clone())]
    }

    /// Whether the saved `writer` or `default` names `id`, even while that does nothing
    /// (a disabled or missing entry).
    fn selected(&self, id: &str) -> bool {
        [&self.registry.default, &self.registry.writer]
            .iter()
            .any(|s| s.as_deref() == Some(id))
    }

    /// `/model remove <id>` (ADR 0032): refused while the model is in use. Only asks for the
    /// file edit; `removed` does the rest once it is written.
    pub(super) fn remove_model(&mut self, id: &str) -> Vec<Effect> {
        if self.registry.get(id).is_none() {
            self.push("roundtable", format!("no model `{id}`"), LineKind::Error);
            return vec![];
        }
        let talk = &self.registry.talk;
        let in_use = if self.removed_unreadable {
            Some("removed.json can't be read, so the removal can't be recorded")
        } else if self.registry.default.as_deref() == Some(id) {
            Some("it is the default: /model use another first")
        } else if self.registry.writer.as_deref() == Some(id) {
            Some("it is the writer: name another writer first")
        } else if talk
            .allow
            .iter()
            .any(|(from, to)| from == id || to.iter().any(|t| t == id))
        {
            Some("it is named in [talk].allow: change that first")
        } else if self.seats.iter().any(|s| s.id == id && (s.busy || s.held)) {
            Some("it is answering: Esc first, then remove")
        } else {
            None
        };
        if let Some(why) = in_use {
            self.push(
                "roundtable",
                format!("`{id}` not removed: {why}"),
                LineKind::Error,
            );
            return vec![];
        }
        vec![Effect::EditRegistry(FileEdit::Remove(id.into()))]
    }

    /// The file no longer has `id` (ADR 0032): now the removal takes effect. The id stays
    /// reserved until its mirror is cleaned.
    pub(super) fn removed(&mut self, id: &str) -> Vec<Effect> {
        if self.registry.get(id).is_none() {
            return vec![];
        }
        self.removing.insert(id.to_string());
        let mut next = self.registry.clone();
        next.participants.retain(|p| p.id != id);
        let checks = self.checks.clone();
        let mut effects = self.settle_queued(id, "the model was removed", "refused");
        effects.extend(self.apply_registry(next, checks, true));
        // Its mirror goes too (ADR 0032): the same cleanup as `/worktrees clean <id>`, which
        // skips a mirror that is still busy.
        effects.push(Effect::Worktrees {
            clean: true,
            id: Some(id.into()),
        });
        self.push("roundtable", format!("removed {id}"), LineKind::Info);
        effects
    }

    pub(super) fn set_enabled(&mut self, id: &str, enabled: bool) -> Vec<Effect> {
        if self.registry.get(id).is_none() {
            self.push("roundtable", format!("no model `{id}`"), LineKind::Error);
            return vec![];
        }
        if !enabled && self.registry.default() == Some(id) {
            self.push(
                "roundtable",
                format!("`{id}` is the default: /model use another first"),
                LineKind::Error,
            );
            return vec![];
        }
        let mut next = self.registry.clone();
        for p in &mut next.participants {
            if p.id == id {
                p.enabled = enabled;
            }
        }
        let checks = self.checks.clone();
        let mut effects = self.apply_registry(next, checks, true);
        effects.push(Effect::EditRegistry(FileEdit::Enabled {
            id: id.into(),
            enabled,
        }));
        effects
    }

    pub(super) fn use_default(&mut self, id: &str) -> Vec<Effect> {
        if id != "all" && !self.registry.get(id).is_some_and(|p| p.enabled) {
            self.push(
                "roundtable",
                format!("`{id}` is not an enabled model"),
                LineKind::Error,
            );
            return vec![];
        }
        self.registry.default = Some(id.into());
        let note = format!("default is now {id}");
        self.push("roundtable", note.clone(), LineKind::Info);
        vec![
            status(note),
            Effect::EditRegistry(FileEdit::Default(id.into())),
        ]
    }

    /// `/model test <id>`: a preflight of a CLI, one tiny request to a free model.
    pub(super) fn test_model(&mut self, id: &str) -> Vec<Effect> {
        let Some(p) = self.registry.get(id).cloned() else {
            self.push("roundtable", format!("no model `{id}`"), LineKind::Error);
            return vec![];
        };
        let target = match p.adapter {
            Adapter::Cli(kind) => TestTarget::Cli {
                kind,
                cmd: p.cmd.clone().unwrap_or_else(|| kind.cmd().into()),
                repos: p.repos.clone(),
            },
            Adapter::OpenAi => TestTarget::Http {
                base_url: p.base_url.clone().unwrap_or_default(),
                model: p.model.clone().unwrap_or_default(),
                key_ref: p.key.clone(),
            },
        };
        self.push("roundtable", format!("testing {id}…"), LineKind::Info);
        vec![Effect::TestModel {
            id: id.to_string(),
            target,
        }]
    }

    /// `/model add` (ADR 0022): a free model, one question at a time; `Esc` aborts.
    pub(super) fn add_start(&mut self) -> Vec<Effect> {
        if self.handoff.is_some() {
            self.push(
                "roundtable",
                "a handoff is under way (Esc cancels it)".into(),
                LineKind::Error,
            );
            return vec![];
        }
        let wizard = self.next_key();
        self.adding = Some(Adding {
            wizard,
            step: AddStep::Provider,
            base_url: String::new(),
            key: None,
            models: vec![],
            model: String::new(),
            window: None,
            id: String::new(),
            cmd: None,
            name: None,
            ask: true,
            repos: vec![],
        });
        self.add_ask()
    }

    /// Shows the open step's question (or, for `Listing`, starts the lookup).
    pub(super) fn add_ask(&mut self) -> Vec<Effect> {
        let Some(a) = self.adding.clone() else {
            return vec![];
        };
        let question = match a.step {
            AddStep::Provider => {
                "add a model: provider? ollama · lmstudio · openrouter · other, or claude / codex / agy (Esc cancels)".into()
            }
            AddStep::CliModel => "model? Enter for the CLI's default, or its name".into(),
            AddStep::CliName => "name? Enter for none (shown instead of the id)".into(),
            AddStep::CliAsk => "may it ask other models? y/n (Enter for y)".into(),
            AddStep::Repos => "which repos may it see? What agy reads goes to Google. github.com/owner/repo, several with commas".into(),
            AddStep::Url => "base URL? (http(s)://…/v1)".into(),
            AddStep::NeedsKey => "does it need a key? y/n".into(),
            AddStep::Key => {
                "key reference? env:VAR or keyring:<name> (never the key itself)".into()
            }
            AddStep::Listing => {
                self.push(
                    "roundtable",
                    format!("asking {}/models…", a.base_url),
                    LineKind::Info,
                );
                return vec![Effect::ListModels {
                    wizard: a.wizard,
                    base_url: a.base_url,
                    key_ref: a.key,
                }];
            }
            AddStep::Model if a.models.is_empty() => "model name?".into(),
            AddStep::Model => {
                let mut rows: Vec<String> = a
                    .models
                    .iter()
                    .take(SHOWN_MODELS)
                    .enumerate()
                    .map(|(n, (name, _))| format!("{}. {name}", n + 1))
                    .collect();
                if a.models.len() > SHOWN_MODELS {
                    rows.push(format!(
                        "…{} more: type the name",
                        a.models.len() - SHOWN_MODELS
                    ));
                }
                format!("model? a number or a name\n{}", rows.join("\n"))
            }
            AddStep::Id => match suggest_id(&a.model) {
                id if id.is_empty() => "id? (lowercase letters, digits and -)".into(),
                id => format!("id? Enter for `{id}`"),
            },
            AddStep::Window => "context window in tokens? Enter for 8192".into(),
        };
        self.push("roundtable", question, LineKind::Info);
        vec![]
    }

    /// One answer to the open `/model add` question.
    pub(super) fn add_answer(&mut self, answer: &str) -> Vec<Effect> {
        let Some(mut a) = self.adding.clone() else {
            return vec![];
        };
        let retry = |app: &mut Self, why: String| {
            app.push("roundtable", why, LineKind::Error);
            app.add_ask()
        };
        match a.step {
            AddStep::Provider if ["claude", "codex", "agy"].contains(&answer) => {
                a.cmd = Some(answer.to_string());
                a.step = AddStep::CliModel;
            }
            AddStep::Provider => match PROVIDERS.iter().find(|(name, ..)| *name == answer) {
                Some((_, url, keyed)) => {
                    a.base_url = url.to_string();
                    a.step = if *keyed {
                        AddStep::Key
                    } else {
                        AddStep::Listing
                    };
                }
                None if answer == "other" => a.step = AddStep::Url,
                None => return retry(self, format!("`{answer}` is not one of the providers")),
            },
            AddStep::Url => {
                if let Err(why) = crate::registry::check_url(answer, false) {
                    return retry(self, why);
                }
                a.base_url = answer.trim_end_matches('/').to_string();
                a.step = AddStep::NeedsKey;
            }
            AddStep::NeedsKey => match answer {
                "y" | "yes" => {
                    // Checked before any key goes near it (ADR 0022 step 2).
                    if let Err(why) = crate::registry::check_url(&a.base_url, true) {
                        a.step = AddStep::Url;
                        self.adding = Some(a);
                        return retry(self, why);
                    }
                    a.step = AddStep::Key;
                }
                "n" | "no" => a.step = AddStep::Listing,
                _ => return retry(self, "y or n".into()),
            },
            AddStep::Key => {
                // Names only: a pasted key after the prefix would land in models.toml, and
                // the keyring name goes into a command the owner copies to a shell.
                let env_name = |n: &str| {
                    n.chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                };
                let keyring_name = |n: &str| {
                    !n.is_empty()
                        && n.len() <= 64
                        && n.chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                };
                if answer.strip_prefix("env:").is_some_and(|n| !env_name(n))
                    || answer
                        .strip_prefix("keyring:")
                        .is_some_and(|n| !keyring_name(n))
                {
                    return retry(
                        self,
                        "a name, not the key: env:VAR (letters, digits, _) or keyring:<name> (letters, digits, . _ -)".into(),
                    );
                }
                if let Some(name) = answer.strip_prefix("keyring:") {
                    let store = if cfg!(target_os = "macos") {
                        format!("security add-generic-password -s roundtable -a {name} -w")
                    } else {
                        format!(
                            "secret-tool store --label=\"roundtable {name}\" service roundtable username {name} target default"
                        )
                    };
                    self.push(
                        "roundtable",
                        format!("store the key outside roundtable, if you haven't: {store}"),
                        LineKind::Info,
                    );
                } else if !answer.starts_with("env:") {
                    return retry(self, "a reference: env:VAR or keyring:<name>".into());
                }
                a.key = Some(answer.to_string());
                a.step = AddStep::Listing;
            }
            AddStep::Listing => {
                self.push(
                    "roundtable",
                    "waiting for the model list (Esc cancels)".into(),
                    LineKind::Error,
                );
                return vec![];
            }
            AddStep::Model => {
                // Only numbers that were shown: the rest of a long list is picked by name.
                let picked = answer
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= SHOWN_MODELS)
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| a.models.get(n))
                    .cloned();
                let (name, window) = match picked {
                    Some(entry) => entry,
                    // A number that names no shown entry is a mistake, not a model name.
                    None if answer.parse::<usize>().is_ok() => {
                        let shown = a.models.len().min(SHOWN_MODELS);
                        return retry(self, format!("pick 1-{shown}, or type a model name"));
                    }
                    None if !answer.is_empty() && !answer.contains(char::is_whitespace) => {
                        let window = a.models.iter().find(|(n, _)| n == answer).and_then(|e| e.1);
                        (answer.to_string(), window)
                    }
                    None => return retry(self, "a number from the list or a model name".into()),
                };
                a.model = name;
                a.window = window;
                a.step = AddStep::Id;
            }
            AddStep::Id => {
                let id = match answer {
                    "" => suggest_id(&a.model),
                    id => id.to_string(),
                };
                if self.registry.get(&id).is_some() {
                    return retry(self, format!("`{id}` exists already"));
                }
                if self.selected(&id) {
                    let why = format!("`{id}` is still named as the writer or default");
                    return retry(self, why);
                }
                if self.removing.contains(&id) {
                    let why = format!(
                        "`{id}` is reserved until its mirror is cleaned: /worktrees clean {id}"
                    );
                    return retry(self, why);
                }
                if crate::registry::RESERVED.contains(&id.as_str()) {
                    return retry(self, format!("`{id}` is reserved"));
                }
                if id.is_empty()
                    || !id
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    return retry(self, "an id is lowercase letters, digits and -".into());
                }
                a.id = id;
                a.step = AddStep::Window;
                if a.window.is_some() {
                    return self.add_finish(a);
                }
            }
            AddStep::CliModel => {
                a.model = match answer {
                    "" => String::new(),
                    model => model.to_string(),
                };
                a.step = AddStep::CliName;
            }
            AddStep::CliName => {
                let name = answer.trim();
                if !name.is_empty() {
                    // As the registry compares them, so the write can't refuse it later.
                    let fold = crate::domain::registry::fold;
                    let taken = self
                        .registry
                        .participants
                        .iter()
                        .any(|p| [&p.id, &p.name].iter().any(|n| fold(n) == fold(name)));
                    if taken {
                        return retry(self, format!("`{name}` is in use"));
                    }
                    a.name = Some(name.to_string());
                }
                a.step = AddStep::CliAsk;
            }
            AddStep::CliAsk => {
                a.ask = match answer.to_lowercase().as_str() {
                    "" | "y" | "yes" => true,
                    "n" | "no" => false,
                    _ => return retry(self, "y or n".into()),
                };
                if a.cmd.as_deref() != Some("agy") {
                    return self.add_finish(a);
                }
                a.step = AddStep::Repos;
            }
            AddStep::Repos => {
                a.repos = answer.split(',').map(|r| r.trim().to_string()).collect();
                if let Some(bad) = a.repos.iter().find(|r| !crate::registry::is_github_repo(r)) {
                    return retry(self, format!("`{bad}` is not github.com/owner/repo"));
                }
                return self.add_finish(a);
            }
            AddStep::Window => {
                let window = match answer {
                    "" => 8_192,
                    n => match n.parse::<u64>() {
                        Ok(n) if n > 0 => n,
                        _ => return retry(self, "a number of tokens".into()),
                    },
                };
                a.window = Some(window);
                return self.add_finish(a);
            }
        }
        self.adding = Some(a);
        self.add_ask()
    }

    /// `GET /models` answered: the list to pick from, or a typed name if it failed.
    pub(super) fn add_listed(
        &mut self,
        wizard: u64,
        result: Result<Vec<(String, Option<u64>)>, String>,
    ) -> Vec<Effect> {
        let Some(a) = self
            .adding
            .as_mut()
            .filter(|a| a.wizard == wizard && a.step == AddStep::Listing)
        else {
            return vec![]; // cancelled, or a provider since
        };
        a.step = AddStep::Model;
        match result {
            Ok(models) if !models.is_empty() => a.models = models,
            Ok(_) => self.push(
                "roundtable",
                "the endpoint lists no models".into(),
                LineKind::Info,
            ),
            Err(why) => self.push(
                "roundtable",
                format!("couldn't list models: {why}"),
                LineKind::Error,
            ),
        }
        self.add_ask()
    }

    /// The last answer: the loop validates the whole file with the entry, writes it, and
    /// reports `ModelAdded`, which runs `/model test`.
    pub(super) fn add_finish(&mut self, a: Adding) -> Vec<Effect> {
        self.adding = None;
        let instance = Self::token();
        if let Some(cmd) = a.cmd {
            // A CLI agent takes the first free id from its command: claude, claude-2, …
            let id = (1..)
                .map(|n| {
                    if n == 1 {
                        cmd.clone()
                    } else {
                        format!("{cmd}-{n}")
                    }
                })
                // Never an id a saved selector or an unfinished removal still holds.
                .find(|id| {
                    self.registry.get(id).is_none()
                        && !self.selected(id)
                        && !self.removing.contains(id)
                })
                .unwrap_or_default();
            self.push("roundtable", format!("adding {id}…"), LineKind::Info);
            return vec![Effect::EditRegistry(FileEdit::AddCli(
                crate::registry::NewCli {
                    id,
                    cmd,
                    model: (!a.model.is_empty()).then_some(a.model),
                    name: a.name,
                    ask: a.ask,
                    repos: a.repos,
                    instance,
                },
            ))];
        }
        self.push("roundtable", format!("adding {}…", a.id), LineKind::Info);
        vec![Effect::EditRegistry(FileEdit::Add(
            crate::registry::NewModel {
                id: a.id,
                base_url: a.base_url,
                model: a.model,
                key: a.key,
                context_window: a.window,
                instance,
            },
        ))]
    }

    /// What `next` changes outside the model entries, for the `status` record (ADR 0011).
    /// Model ids, numbers and fixed words only: a value could carry a secret.
    fn policy_notes(&self, next: &Registry) -> Vec<String> {
        let mut notes = vec![];
        let (old, talk) = (&self.registry.talk, &next.talk);
        if self.talk_on != talk.enabled {
            let state = if talk.enabled { "on" } else { "off" };
            notes.push(format!("talk between models is {state}"));
        }
        for p in &next.participants {
            let targets = |allow: &BTreeMap<String, Vec<String>>| {
                allow.get(&p.id).cloned().map(|mut ids| {
                    ids.sort();
                    ids.dedup();
                    ids
                })
            };
            let now = targets(&talk.allow);
            if targets(&old.allow) != now {
                // An empty entry still keeps the model from being removed (ADR 0032).
                notes.push(match now {
                    None => format!("{} is no longer listed in talk's allow", p.id),
                    Some(ids) if ids.is_empty() => format!("{} may now ask no one", p.id),
                    Some(ids) => format!("{} may now ask {}", p.id, ids.join(", ")),
                });
            }
        }
        if (old.queue_max, old.max_depth) != (talk.queue_max, talk.max_depth) {
            notes.push(format!(
                "talk limits: queue_max {}, max_depth {}",
                talk.queue_max, talk.max_depth
            ));
        }
        let live = &self.registry;
        for (what, old, new) in [
            (
                "default",
                (&live.default, live.default()),
                (&next.default, next.default()),
            ),
            (
                "writer",
                (&live.writer, live.writer()),
                (&next.writer, next.writer()),
            ),
        ] {
            if old != new {
                // An inactive one is not quoted: it may name no model at all.
                let value = match new {
                    (_, Some(id)) => id,
                    (None, None) => "not set",
                    (Some(_), None) => "set to a missing or disabled model",
                };
                notes.push(format!("{what} is now {value}"));
            }
        }
        if self.registry.editor != next.editor {
            notes.push("editor changed".into());
        }
        notes
    }

    /// Applies a new registry as a diff against the live one (ADR 0011).
    pub(super) fn apply_registry(
        &mut self,
        next: Registry,
        checks: Checks,
        announce: bool,
    ) -> Vec<Effect> {
        let mut effects = vec![];
        let mut notes = vec![];
        for p in &next.participants {
            let before = self.registry.get(&p.id).cloned();
            let noted = notes.len();
            match &before {
                None => notes.push(format!("{} joined", p.id)),
                Some(old) if old.enabled && !p.enabled => notes.push(format!("{} disabled", p.id)),
                Some(old) if !old.enabled && p.enabled => notes.push(format!("{} enabled", p.id)),
                _ => {}
            }
            let identity_changed = before
                .as_ref()
                .is_some_and(|old| old.identity != p.identity);
            if identity_changed {
                notes.push(format!(
                    "{} now points to a new destination; its history is not carried over",
                    p.id
                ));
            }
            if notes.len() == noted && before.as_ref().is_some_and(|old| old != p) {
                notes.push(format!("{} settings changed", p.id));
            }
            if !p.enabled || identity_changed {
                effects.extend(self.unseat(&p.id));
            }
            // A changed model is a new try: the failure no longer applies (ADR 0028).
            if before
                .as_ref()
                .is_some_and(|old| old.model != p.model || identity_changed)
                && let Some(seat) = self.seat_mut(&p.id)
            {
                seat.model_failed = None;
                seat.replaced = true;
            }
            if identity_changed && let Some(seat) = self.seat_mut(&p.id) {
                // Another destination has not failed yet (ADR 0028).
                seat.model_failed = None;
                seat.replaced = true;
                seat.session = None;
                let earlier = seat.other_tokens.remove(&p.identity).unwrap_or_default();
                let left = std::mem::replace(&mut seat.thread_tokens, earlier);
                if let Some(old) = &before {
                    seat.other_tokens.insert(old.identity.clone(), left);
                }
                effects.extend(seat.forget());
            }
        }
        let gone: Vec<String> = self
            .registry
            .participants
            .iter()
            .filter(|old| next.get(&old.id).is_none())
            .map(|old| old.id.clone())
            .collect();
        for id in gone {
            notes.push(format!("{id} left"));
            effects.extend(self.unseat(&id));
            effects.extend(self.tombstone(&id));
            // Coming back later is a fresh start, whatever it points to then.
            if let Some(seat) = self.seat_mut(&id) {
                seat.model_failed = None;
                seat.replaced = true;
                seat.session = None;
                seat.forget_tokens();
                effects.extend(seat.forget());
            }
        }
        for p in &next.participants {
            if self.seat_mut(&p.id).is_none() {
                self.seats.push(Seat {
                    id: p.id.clone(),
                    busy: false,
                    session: None,
                    queue: VecDeque::new(),
                    origin: 0,
                    delivery_key: 0,
                    answering: None,
                    depth: 0,
                    heard: false,
                    cancelled: false,
                    revoked: false,
                    replaced: false,
                    last_error: None,
                    stderr_reason: None,
                    model_failed: None,
                    inbox: vec![],
                    delivered: 0,
                    writable: false,
                    held: false,
                    reply: None,
                    usage: None,
                    history: Default::default(),
                    prompt: None,
                    message: String::new(),
                    brief: None,
                    turn_identity: None,
                    turn_model: None,
                    thread_tokens: (0, 0),
                    other_tokens: BTreeMap::new(),
                    compaction: Compaction::default(),
                });
            }
        }
        notes.extend(self.policy_notes(&next));
        let warnings = next.warnings.clone();
        // ADR 0040: the key still parses, so an old file loads; it only says it is unused.
        let unused_budget = next.talk.budget_tokens.is_some();
        // ADR 0042: the same for `max_turns`; 0 used to turn talk off, so that one says how now.
        let unused_turns = next.talk.max_turns;
        // The file is the truth for the talk switch too.
        let off = self.talk_on && !next.talk.enabled;
        self.talk_on = next.talk.enabled;
        self.registry = next;
        // A running edit turn the writer moved away from (ADR 0018); repointed, disabled
        // and removed ones went through `unseat` above.
        let moved: Vec<String> = self
            .seats
            .iter()
            .filter(|s| s.busy && s.writable && self.registry.writer() != Some(s.id.as_str()))
            .map(|s| s.id.clone())
            .collect();
        for id in moved {
            effects.extend(self.revoke_approvals(&id, "registry", "no longer the writer"));
        }
        if off {
            effects.extend(self.talk_off());
        }
        effects.extend(self.handoff_recheck());
        self.checks = checks;
        if announce {
            for note in notes {
                self.push("roundtable", note.clone(), LineKind::Info);
                effects.push(status(note));
            }
        }
        if unused_budget {
            self.push(
                "roundtable",
                "models.toml: budget_tokens is no longer used; you can delete it".into(),
                LineKind::Info,
            );
        }
        if let Some(n) = unused_turns {
            let note = if n == 0 {
                "models.toml: max_turns = 0 keeps talk off, as before; /talk on turns it on and removes the key"
            } else {
                "models.toml: max_turns is no longer used; you can delete it"
            };
            self.push("roundtable", note.into(), LineKind::Info);
        }
        for warning in warnings {
            self.push("roundtable", warning, LineKind::Error);
        }
        effects.extend(self.retoken());
        effects
    }

    /// Stops what a participant is doing: its running turn and its queue.
    pub(super) fn unseat(&mut self, id: &str) -> Vec<Effect> {
        let mut effects = self.settle_queued(id, "the model was removed or disabled", "refused");
        // Its asks are void: a late answer is recorded as not passed on, and never waits in its
        // inbox for after it is enabled again (ADR 0039).
        self.asks.void_caller(id);
        // Its dialogues end too: re-enabling it later must not revive them, and a turn still
        // finishing settles its ask as refused, not with its draft (ADR 0039).
        effects.extend(self.end_dialogues_of(
            Some(id),
            "the model was removed, disabled or repointed",
            "refused",
        ));
        effects.extend(self.revoke_approvals(
            id,
            "registry",
            "the model was removed, disabled or repointed",
        ));
        let Some(seat) = self.seat_mut(id) else {
            return effects;
        };
        seat.queue.clear();
        seat.held = false;
        if seat.busy {
            effects.push(Effect::CancelTurn(TaskKey::Turn(id.into())));
        }
        effects
    }

    pub(super) fn availability(&self, p: &Participant) -> Result<(), String> {
        // Until its new token is applied it has the removed instance's identity (ADR 0029).
        if self.retired(p) {
            return Err("its new `instance` token could not be written to models.toml yet".into());
        }
        // A model that failed as a model stays unavailable until its entry changes (ADR 0028).
        if let Some(why) = self
            .seats
            .iter()
            .find(|s| s.id == p.id)
            .and_then(|s| s.model_failed.clone())
        {
            return Err(why);
        }
        // No preflight for HTTP models: a dead endpoint shows up as the turn's error.
        if p.adapter == Adapter::OpenAi {
            return Ok(());
        }
        match self.checks.get(&p.id) {
            Some(Ok(_)) => Ok(()),
            Some(Err(why)) => Err(why.clone()),
            None => Err("not checked yet".into()),
        }
    }
}

/// What `removed.json` keeps of a removed entry: its identity and its token.
fn removal_records(p: &Participant) -> Vec<String> {
    let mut records = vec![format!("{}/{}", p.id, p.identity)];
    records.extend(p.instance.as_deref().map(|t| removed_token(&p.id, t)));
    records
}

/// The `removed.json` record of a removed token. An identity has no `:` or `/`, and in
/// `id/identity` the part before the `/` is an id, which has no `:`.
fn removed_token(id: &str, token: &str) -> String {
    format!("token:{id}/{token}")
}
