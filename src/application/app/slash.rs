//! Slash commands (ADR 0008) and the threads they open: /resume, /clear, /context, /talk.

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

    /// Rebuilds a past thread from its transcript (`/resume`): the chat, each CLI's native
    /// session and each OpenAI model's history, but only for participants still pointing
    /// where they did then (identity), so nothing reaches a new destination.
    pub(super) fn resume(
        &mut self,
        title: String,
        events: &[transcript::EventLine],
        sessions: &BTreeMap<String, String>,
        elsewhere: Option<std::path::PathBuf>,
    ) -> Vec<Effect> {
        self.lines.clear();
        self.origins.clear();
        self.handoff = None;
        self.scroll = 0;
        self.grants.clear();
        // A thread that restarts with asks still open is archived: read-only (decision 13).
        // An ask and its reply match by run and number: numbers restart with each run.
        let key = |e: &transcript::EventLine| {
            (
                e.payload["run"].as_str().unwrap_or_default().to_string(),
                e.payload["ask"].as_u64(),
            )
        };
        let answered: std::collections::BTreeSet<_> = events
            .iter()
            .filter(|e| e.kind == transcript::Kind::Handoff && e.payload["type"] == "REPLY")
            .map(key)
            .collect();
        self.archived = events.iter().any(|e| {
            e.kind == transcript::Kind::Handoff
                && e.payload["type"] == "ASK"
                && matches!(e.payload["status"].as_str(), Some("queued" | "sent"))
                && !answered.contains(&key(e))
        });
        // Retries only match calls of the thread in progress.
        self.requests.clear();
        // Queued asks of the old thread get a status before the thread is replaced; no
        // dialogue of it concludes in the new one (ADR 0039).
        let mut cancels = self.end_dialogues("the thread was replaced", "refused");
        cancels.extend(self.settle_all_queued("the thread was replaced", "refused"));
        // What each model was last told in that thread: unchanged, it isn't recorded again.
        self.briefed = events
            .iter()
            .filter(|e| e.kind == transcript::Kind::Brief)
            .filter_map(|e| {
                let to = e.to.first()?;
                let text = e.payload["text"].as_str()?.to_string();
                Some((to.id.clone(), (to.identity.clone()?, text)))
            })
            .collect();
        // Replies to asks of the old thread reach no one in the new one.
        self.askers.clear();
        for seat in &mut self.seats {
            seat.session = None;
            cancels.extend(seat.forget());
            seat.queue.clear();
            seat.thread_tokens = (0, 0);
        }
        // The thread's own grants come back (ADR 0018); `same` below keeps only the ones of
        // destinations that still are what they were.
        for e in events.iter().filter(|e| {
            matches!(
                e.kind,
                transcript::Kind::Approval | transcript::Kind::Settle
            )
        }) {
            // A removed model's identity drops the grants it had so far (ADR 0029, 0032): a
            // model re-added later does not inherit them.
            if e.kind == transcript::Kind::Settle {
                if let Some(identity) = e.payload["identity"].as_str() {
                    self.grants.retain(|g| g.identity != identity);
                }
                if let Some(id) = e.payload["removed"].as_str() {
                    let name = e.payload["name"].as_str().unwrap_or(id);
                    self.removed_names.insert(id.to_string(), name.to_string());
                }
                continue;
            }
            if let (Some(identity), Some(tool), Some(rule)) = (
                e.from.identity.clone(),
                e.payload["grant"]["tool"].as_str(),
                e.payload["grant"]["rule"].as_str(),
            ) && self
                .registry
                .get(&e.from.id)
                .is_some_and(|p| p.identity == identity)
                && !self.removed.contains(&identity)
            {
                self.grants.push(Grant {
                    participant: e.from.id.clone(),
                    identity,
                    tool: tool.into(),
                    rule: rule.into(),
                    key: e.seq,
                });
            }
        }
        let current: BTreeMap<String, String> = self
            .registry
            .participants
            .iter()
            .map(|p| (p.id.clone(), p.identity.clone()))
            .collect();
        let same = |party: &transcript::Party| {
            party.identity.is_some() && current.get(&party.id) == party.identity.as_ref()
        };
        // Per participant: the prompt of its latest delivery, waiting for its reply.
        let mut pending: BTreeMap<String, String> = BTreeMap::new();
        // How deep each ask and delivery sits, so lines nest as they did live (ADR 0039): an
        // ask's own depth; a delivery that of what caused it; a turn's lines their delivery's.
        let mut depths: BTreeMap<u64, u32> = BTreeMap::new();
        for e in events {
            let text = |key: &str| e.payload[key].as_str().unwrap_or_default().to_string();
            let depth = e.parent.and_then(|p| depths.get(&p)).copied().unwrap_or(0);
            match e.kind {
                transcript::Kind::Handoff if e.payload["type"] == "ASK" => {
                    depths.insert(e.seq, e.payload["depth"].as_u64().unwrap_or(1) as u32);
                }
                transcript::Kind::Delivery => {
                    depths.insert(e.seq, depth);
                }
                _ => {}
            }
            match e.kind {
                transcript::Kind::Msg if e.from.id == "user" => {
                    let to: Vec<&str> = e.to.iter().map(|p| p.id.as_str()).collect();
                    self.push(
                        &format!("you → {}", to.join(", ")),
                        text("text"),
                        LineKind::User,
                    );
                }
                transcript::Kind::Msg => {
                    let outcome = match e.payload["status"].as_str() {
                        Some("interrupted") => Outcome::Interrupted,
                        Some("failed") => Outcome::Failed,
                        _ => Outcome::Complete,
                    };
                    let mut who = match e.to.first().map(|p| p.id.as_str()) {
                        Some(to) if to != "user" => {
                            format!("{}{} → {to}", indent(depth), e.from.id)
                        }
                        _ => format!("{}{}", indent(depth), e.from.id),
                    };
                    if e.payload["draft"] == true {
                        who.push_str(" (draft)");
                    }
                    self.push(&who, text("text"), LineKind::Reply(outcome));
                    if let Some(seat) = self.seat_mut(&e.from.id) {
                        seat.thread_tokens.0 += e.tokens_in.unwrap_or(0);
                        seat.thread_tokens.1 += e.tokens_out.unwrap_or(0);
                    }
                    let prompt = pending.remove(&e.from.id);
                    if outcome == Outcome::Complete
                        && same(&e.from)
                        && let Some(prompt) = prompt
                        && let Some(seat) = self.seat_mut(&e.from.id)
                    {
                        std::sync::Arc::make_mut(&mut seat.history).push((prompt, text("text")));
                        seat.compaction.at.push(At::Seq(e.seq));
                    }
                }
                // A checkpoint of a destination that is still the same (ADR 0021): its
                // summary replaces the exchanges it covers.
                transcript::Kind::Status if e.payload["subkind"] == "compact" => {
                    let upto = e.payload["upto"]["seq"].as_u64().unwrap_or(0);
                    if let Some(party) = e.to.first().filter(|p| same(p))
                        && let Some(seat) = self.seat_mut(&party.id)
                    {
                        let covered = seat
                            .compaction
                            .at
                            .iter()
                            .take_while(|at| matches!(at, At::Seq(seq) if *seq <= upto))
                            .count();
                        std::sync::Arc::make_mut(&mut seat.history).drain(..covered);
                        seat.compaction.at.drain(..covered);
                        seat.compaction.checkpoint = Some((text("summary"), upto));
                    }
                    self.push("roundtable", text("text"), LineKind::Info);
                }
                transcript::Kind::Delivery if e.payload["status"] == "sent" => {
                    for to in e.to.iter().filter(|p| same(p)) {
                        pending.insert(to.id.clone(), text("text"));
                    }
                }
                // A REPLY (ADR 0035): a finished answer is already shown as the reply.
                transcript::Kind::Handoff if e.payload["type"] == "REPLY" => {
                    let to = e.to.first().map(|p| p.id.as_str()).unwrap_or("?");
                    if e.payload["status"] == "refused" || e.payload["queued"] == true {
                        let status = e.payload["status"].as_str().unwrap_or("?");
                        let who = format!("{} → {to} (reply {status})", e.from.id);
                        self.push(&who, text("text"), LineKind::Info);
                    }
                }
                transcript::Kind::Handoff => {
                    let to = e.to.first().map(|p| p.id.as_str()).unwrap_or("?");
                    let depth = e.payload["depth"].as_u64().unwrap_or(1) as u32;
                    let who = format!("{}{} → {to}", indent(depth), e.from.id);
                    if e.payload["status"] == "blocked" {
                        self.push(&who, format!("blocked: {}", text("reason")), LineKind::Info);
                    } else {
                        self.push(&who, text("prompt"), LineKind::Handoff);
                    }
                }
                // A dialogue that ended without its conclusion says why (ADR 0039).
                transcript::Kind::Settle if e.payload.get("dialogue").is_some() => {
                    let caller = e.to.first().map(|p| p.id.as_str()).unwrap_or("?");
                    let who = format!("{}{caller}", indent(depth));
                    self.push(
                        &who,
                        format!("no conclusion: {}", text("reason")),
                        LineKind::Info,
                    );
                }
                transcript::Kind::ToolCall => {
                    let who = format!("{}{}", indent(depth), e.from.id);
                    self.push(&who, text("summary"), LineKind::Tool);
                }
                transcript::Kind::Error => {
                    let who = format!("{}{}", indent(depth), e.from.id);
                    self.push(&who, text("text"), LineKind::Error);
                }
                _ => {}
            }
        }
        // Native CLI sessions, keyed by the identity they were made with.
        for p in self.registry.participants.clone() {
            // `id/identity/cwd` (ADR 0016), or `id/identity` from before it: the loop picks
            // the one for the folder the turn runs in, and starts over when there is none.
            let bare = format!("{}/{}", p.id, p.identity);
            let any = sessions
                .iter()
                .find(|(k, _)| **k == bare || k.starts_with(&format!("{bare}/")))
                .map(|(_, v)| v);
            if let Some(session) = any
                && let Some(seat) = self.seat_mut(&p.id)
            {
                seat.session = Some(session.clone());
            }
        }
        let note = match &elsewhere {
            Some(checkout) => format!(
                "resumed \"{title}\" read-only: it belongs to {}; /clear starts a new thread here",
                checkout.display()
            ),
            None => format!("resumed \"{title}\""),
        };
        self.read_only = elsewhere;
        self.push("roundtable", note, LineKind::Info);
        cancels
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
