//! Slash commands (ADR 0008): /clear, /context, /talk; `/resume` replays in `threads.rs`.

use super::*;

impl App {
    // shortcut: only the registry commands of ADR 0011; ADR 0008 brings the full command table.
    pub(super) fn command(&mut self, line: &str) -> Vec<Effect> {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["/help"] => {
                self.push("roundtable", crate::commands::help(), LineKind::Info);
                vec![]
            }
            ["/exit"] => self.quit(),
            ["/clear"] => self.clear(),
            ["/resume"] => vec![Effect::Resume(None)],
            ["/resume", which] => {
                if self.seats.iter().any(|s| s.busy) {
                    self.push(
                        "roundtable",
                        "replies are still running; Esc cancels them first".into(),
                        LineKind::Error,
                    );
                    return vec![];
                }
                vec![Effect::Resume(Some(which.to_string()))]
            }
            ["/status"] => {
                let text = self.status_text();
                self.push("roundtable", text, LineKind::Info);
                vec![]
            }
            ["/usage"] => vec![Effect::Usage("thread".into())],
            ["/worktrees"] => vec![Effect::Worktrees {
                clean: false,
                id: None,
            }],
            ["/worktrees", "clean"] => vec![Effect::Worktrees {
                clean: true,
                id: None,
            }],
            ["/worktrees", "clean", id] => vec![Effect::Worktrees {
                clean: true,
                id: Some(id.to_string()),
            }],
            ["/usage", scope @ ("thread" | "today" | "all")] => {
                vec![Effect::Usage(scope.to_string())]
            }
            ["/log"] if self.registry.editor.is_empty() => {
                self.push(
                    "roundtable",
                    "set `editor` in models.toml, e.g. editor = \"nvim\"".into(),
                    LineKind::Error,
                );
                vec![]
            }
            ["/log"] => vec![Effect::OpenLog {
                editor: self.registry.editor.clone(),
            }],
            ["/compact"] => self.compact(None),
            ["/compact", id] => self.compact(Some(id.trim_start_matches('@'))),
            ["/context"] => self.context(None),
            ["/context", id] => self.context(Some(id)),
            ["/model", "add"] => self.add_start(),
            ["/model", "test", id] => self.test_model(id),
            ["/talk", "show"] => {
                let text = self.talk_text();
                self.push("roundtable", text, LineKind::Info);
                vec![]
            }
            ["/talk", verb @ ("allow" | "deny"), pair] => self.set_allow(pair, *verb == "allow"),
            ["/budget", n] => match n.parse::<u64>() {
                Ok(n) => {
                    self.registry.talk.budget_tokens = n;
                    self.talk_changed(
                        format!("token budget per message is now {n}"),
                        FileEdit::Budget(n),
                    )
                }
                Err(_) => self.usage_error("/budget <tokens>"),
            },
            ["/turns", n] => match n.parse::<u32>() {
                Ok(n) => {
                    self.registry.talk.max_turns = n;
                    self.talk_changed(
                        format!("model-to-model turns per message: {n}"),
                        FileEdit::Turns(n),
                    )
                }
                Err(_) => self.usage_error("/turns <n>"),
            },
            ["/models"] => {
                let text = self.models_table();
                self.push("roundtable", text, LineKind::Info);
                vec![]
            }
            ["/model", "enable", id] => self.set_enabled(id, true),
            ["/model", "disable", id] => self.set_enabled(id, false),
            ["/model", "remove", id] => self.remove_model(id),
            ["/model", "use", id] => self.use_default(id),
            ["/handoff", ..] => self.handoff(&words[1..]),
            ["/talk", state @ ("on" | "off")] => {
                let on = *state == "on";
                self.talk_on = on;
                self.registry.talk.enabled = on;
                let note = format!("talk between models is {state}");
                self.push("roundtable", note.clone(), LineKind::Info);
                let mut effects = if on { vec![] } else { self.talk_off() };
                effects.extend([status(note), Effect::EditRegistry(FileEdit::Talk(on))]);
                effects
            }
            ["/quiet"] => match &self.edit_lock {
                // Lifted only when `QuietDone` confirms the marker is gone from disk.
                Some(EditLock::Crashed { key, .. }) => vec![Effect::ConfirmQuiet(key.clone())],
                Some(_) => {
                    let hint =
                        format!("/quiet can't help: edits are locked {}", self.unlock_hint());
                    self.push("roundtable", hint, LineKind::Error);
                    vec![]
                }
                None => {
                    self.push("roundtable", "edits are not locked".into(), LineKind::Info);
                    vec![]
                }
            },
            _ => {
                let name = words.first().copied().unwrap_or("");
                let hint = match crate::commands::COMMANDS.iter().find(|c| c.name == name) {
                    Some(c) => format!("usage: {} {}", c.name, c.args),
                    None => format!("no command {name}; /help lists them"),
                };
                self.push("roundtable", hint, LineKind::Error);
                vec![]
            }
        }
    }

    pub(super) fn usage_error(&mut self, usage: &str) -> Vec<Effect> {
        self.push("roundtable", format!("usage: {usage}"), LineKind::Error);
        vec![]
    }

    pub(super) fn talk_changed(&mut self, note: String, edit: FileEdit) -> Vec<Effect> {
        self.push("roundtable", note.clone(), LineKind::Info);
        vec![status(note), Effect::EditRegistry(edit)]
    }

    /// `/clear`: a fresh thread, sessions and model histories included.
    pub(super) fn clear(&mut self) -> Vec<Effect> {
        if self.seats.iter().any(|s| s.busy) {
            self.push(
                "roundtable",
                "replies are still running; Esc cancels them first".into(),
                LineKind::Error,
            );
            return vec![];
        }
        self.lines.clear();
        self.origins.clear();
        self.scroll = 0;
        self.read_only = None;
        self.archived = false;
        self.requests.clear();
        self.handoff = None;
        self.grants.clear();
        self.briefed.clear();
        // Settled in the old thread, before it closes (ADR 0039).
        let mut effects = self.end_dialogues("the thread was cleared", "refused");
        self.askers.clear();
        effects.push(Effect::NewThread);
        for seat in &mut self.seats {
            seat.session = None;
            effects.extend(seat.forget());
            seat.queue.clear();
            seat.thread_tokens = (0, 0);
        }
        self.push("roundtable", "new thread".into(), LineKind::Info);
        effects
    }

    pub(super) fn status_text(&self) -> String {
        let mut rows = vec![];
        for p in &self.registry.participants {
            let state = match (p.enabled, self.availability(p), self.checks.get(&p.id)) {
                (false, ..) => "disabled".to_string(),
                (true, Err(why), _) => format!("unavailable: {why}"),
                (true, Ok(()), Some(Ok(version))) => format!("ready ({version})"),
                (true, Ok(()), _) => "ready".to_string(),
            };
            let busy = if self.seats.iter().any(|s| s.id == p.id && s.busy) {
                ", answering"
            } else {
                ""
            };
            rows.push(format!("{}: {state}{busy}", p.id));
        }
        rows.push(format!(
            "talk: {}; writer: {}; edits: {}",
            if self.talk_on { "on" } else { "off" },
            self.registry.writer().unwrap_or("none"),
            if self.locked() {
                format!("locked {}", self.unlock_hint())
            } else {
                "unlocked".to_string()
            }
        ));
        rows.join("\n")
    }

    /// `/context [id]` (ADR 0008): for a CLI agent only what roundtable sent and the usage it
    /// reported (its own compaction is invisible); for an OpenAI model the estimated fill.
    pub(super) fn context(&mut self, only: Option<&str>) -> Vec<Effect> {
        if let Some(id) = only
            && self.registry.get(id).is_none()
        {
            self.push("roundtable", format!("no model `{id}`"), LineKind::Error);
            return vec![];
        }
        let mut rows = vec![];
        for p in &self.registry.participants {
            if only.is_some_and(|id| id != p.id) {
                continue;
            }
            let Some(seat) = self.seats.iter().find(|s| s.id == p.id) else {
                continue;
            };
            let (sent, received) = seat.thread_tokens;
            rows.push(match p.adapter {
                Adapter::Cli(_) => format!(
                    "{}: {sent} tokens in, {received} out this thread; window fill unknown (the CLI keeps and compacts its own context)",
                    p.id
                ),
                Adapter::OpenAi => {
                    let window = p.context_window.unwrap_or(crate::domain::registry::DEFAULT_CONTEXT_WINDOW);
                    let compacted = match &seat.compaction.checkpoint {
                        Some((summary, seq)) => format!(
                            "; compacted at #{seq}, summary ~{} tokens",
                            crate::domain::compaction::estimate(summary)
                        ),
                        None => String::new(),
                    };
                    format!(
                        "{}: ~{} of {window} tokens of history (estimate, {} exchanges{compacted}); {sent} in, {received} out this thread",
                        p.id,
                        seat.used(),
                        seat.history.len()
                    )
                }
            });
        }
        self.push("roundtable", rows.join("\n"), LineKind::Info);
        vec![]
    }

    pub(super) fn talk_text(&self) -> String {
        let talk = &self.registry.talk;
        let mut rows = vec![format!(
            "talk is {}; per message: {} turns, {} tokens",
            if self.talk_on { "on" } else { "off" },
            talk.max_turns,
            talk.budget_tokens
        )];
        for p in &self.registry.participants {
            let targets = talk.allow.get(&p.id).filter(|t| !t.is_empty());
            rows.push(match targets {
                Some(t) => format!("{} may ask {}", p.id, t.join(", ")),
                None => format!("{} may ask no one", p.id),
            });
        }
        rows.join("\n")
    }

    /// `/talk allow a->b` / `/talk deny a->b`.
    pub(super) fn set_allow(&mut self, pair: &str, allow: bool) -> Vec<Effect> {
        let Some((from, to)) = pair.split_once("->") else {
            return self.usage_error("/talk allow|deny <a>-><b>");
        };
        for id in [from, to] {
            if self.registry.get(id).is_none() {
                self.push("roundtable", format!("no model `{id}`"), LineKind::Error);
                return vec![];
            }
        }
        let targets = self
            .registry
            .talk
            .allow
            .entry(from.to_string())
            .or_default();
        targets.retain(|t| t != to);
        if allow {
            targets.push(to.to_string());
        }
        let targets = targets.clone();
        let note = format!(
            "{from} {} ask {to}",
            if allow { "may now" } else { "may no longer" }
        );
        self.talk_changed(
            note,
            FileEdit::Allow {
                from: from.to_string(),
                targets,
            },
        )
    }
}
