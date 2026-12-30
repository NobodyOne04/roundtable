//! /handoff (ADR 0020): entries, the question, the summary turn and the dispatch.

use super::*;

impl App {
    /// `/handoff <id> [from <summarizer>] [note]` or `/handoff <id> raw [n]` (ADR 0020).
    pub(super) fn handoff(&mut self, args: &[&str]) -> Vec<Effect> {
        let fail = |app: &mut Self, why: String| {
            app.push("roundtable", why, LineKind::Error);
            vec![]
        };
        if self.read_only.is_some() {
            return fail(self, "this thread is read-only here".into());
        }
        // ADR 0035, decision 13: nothing new starts in an archived thread.
        if self.archived {
            return fail(
                self,
                "this thread is archived: /clear starts a new one".into(),
            );
        }
        if self.handoff.is_some() {
            return fail(
                self,
                "a handoff is already under way (Esc cancels it)".into(),
            );
        }
        if self.seats.iter().any(|s| s.busy || !s.queue.is_empty()) {
            return fail(self, "wait for replies to finish, or Esc".into());
        }
        let Some((target, rest)) = args.split_first() else {
            return fail(
                self,
                "usage: /handoff <id> [from <id>] [note] | /handoff <id> raw [n]".into(),
            );
        };
        let target = target.trim_start_matches('@').to_string();
        let (raw, summarizer, note) = match rest {
            ["raw"] => (Some(20), None, String::new()),
            ["raw", n] => match n.parse::<usize>() {
                Ok(n) if n > 0 => (Some(n), None, String::new()),
                _ => return fail(self, format!("`{n}` is not a number of messages")),
            },
            ["from", who, note @ ..] => (
                None,
                Some(who.trim_start_matches('@').to_string()),
                note.join(" "),
            ),
            note => (None, None, note.join(" ")),
        };
        // The summarizer: named, else the default, else (default `all`) the writer.
        let summarizer = summarizer.or_else(|| match self.registry.default.as_deref() {
            Some("all") | None => self.registry.writer().map(str::to_string),
            Some(id) => Some(id.to_string()),
        });
        let enabled = |id: &str| self.registry.get(id).filter(|p| p.enabled).cloned();
        let Some(to) = enabled(&target) else {
            return fail(self, format!("`{target}` is not an enabled model"));
        };
        let from = match (&raw, &summarizer) {
            (Some(_), _) => None,
            (None, None) => {
                return fail(
                    self,
                    "no default or writer to summarize: /handoff <id> from <id>".into(),
                );
            }
            (None, Some(id)) if *id == target => {
                return fail(self, format!("{target} can't hand off to itself"));
            }
            (None, Some(id)) => match enabled(id) {
                Some(p) => Some(p),
                None => return fail(self, format!("`{id}` is not an enabled model")),
            },
        };
        let key = self.next_key();
        self.handoff = Some(Handoff {
            summarizer: from
                .as_ref()
                .map_or_else(|| "user".into(), |p| p.id.clone()),
            summarizer_identity: from.map(|p| p.identity).unwrap_or_default(),
            target: to.id,
            target_identity: to.identity,
            note,
            raw,
            key,
            stage: Stage::Reading,
        });
        vec![Effect::HandoffEntries]
    }

    /// The thread's entries arrived: fit them to the window, then ask or go.
    pub(super) fn handoff_entries(
        &mut self,
        entries: Result<Vec<crate::log::Entry>, String>,
    ) -> Vec<Effect> {
        let Some(h) = self.handoff.clone().filter(|h| h.stage == Stage::Reading) else {
            return vec![];
        };
        // What roundtable told a model (ADR 0039) is not the conversation: never handed off.
        let entries = entries.map(|all| {
            all.into_iter()
                .filter(|e| e.from.id != "router")
                .collect::<Vec<_>>()
        });
        let entries = match entries {
            Ok(entries) if entries.iter().any(|e| e.message) => entries,
            Ok(_) => return self.handoff_drop("nothing to hand off yet".into()),
            Err(why) => return self.handoff_drop(format!("handoff: {why}")),
        };
        // Newest first until the reader's window is full (about 3 characters a token,
        // leaving room for the instructions and the reply).
        let reader = if h.raw.is_some() {
            &h.target
        } else {
            &h.summarizer
        };
        let window = self
            .registry
            .get(reader)
            .and_then(|p| p.context_window)
            .unwrap_or(CLI_WINDOW);
        let mut budget = usize::try_from(window.saturating_mul(3) / 2).unwrap_or(usize::MAX);
        let pool: Vec<&crate::log::Entry> = match h.raw {
            Some(n) => entries.iter().filter(|e| e.message).rev().take(n).collect(),
            None => entries.iter().rev().collect(),
        };
        let mut kept: Vec<&crate::log::Entry> = pool
            .into_iter()
            .take_while(|e| match budget.checked_sub(e.text.len()) {
                Some(left) => {
                    budget = left;
                    true
                }
                None => false,
            })
            .collect();
        kept.reverse();
        if kept.is_empty() {
            return self.handoff_drop("the last message alone doesn't fit the window".into());
        }
        let log: String = kept.iter().map(|e| e.text.as_str()).collect();
        let note = match h.note.as_str() {
            "" => String::new(),
            note => format!("\n\nNote from the user: {note}"),
        };
        let authors = |entries: &[&crate::log::Entry]| {
            let mut names: Vec<String> = vec![];
            for e in entries {
                let name = if e.from.id == "user" {
                    "you"
                } else {
                    e.from.id.as_str()
                };
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
            names.join(", ")
        };
        let (question, prompt) = match h.raw {
            Some(_) => {
                let place = self
                    .registry
                    .get(&h.target)
                    .and_then(|p| p.base_url.clone())
                    .map_or_else(String::new, |url| format!(" at {url}"));
                // Named: whose replies would reach the target's provider.
                let others: Vec<&crate::log::Entry> = kept
                    .iter()
                    .copied()
                    .filter(|e| e.from.id != "user")
                    .collect();
                let whose = match authors(&others).as_str() {
                    "" => "yours only".to_string(),
                    names => names.to_string(),
                };
                let question = format!(
                    "send {} messages ({whose}) to {}{place}? y/n",
                    kept.len(),
                    h.target
                );
                let prompt = format!(
                    "handoff from the user: the last {} messages of this thread, verbatim.{note}\n\n{log}\n\nReply with what you understood and your first step.",
                    kept.len()
                );
                (Some(question), prompt)
            }
            None => {
                // Anything not from or to the summarizer is new to its provider: asked first.
                // By identity: a repointed summarizer keeps its id, not what it saw.
                let is_summarizer = |p: &Party| {
                    p.id == h.summarizer
                        && p.identity.as_deref().unwrap_or("") == h.summarizer_identity
                };
                let unseen: Vec<&crate::log::Entry> = kept
                    .iter()
                    .copied()
                    .filter(|e| !is_summarizer(&e.from) && !e.to.iter().any(is_summarizer))
                    .collect();
                let question = (!unseen.is_empty()).then(|| {
                    format!(
                        "{s} summarizes for {t}; {s} has not seen {n} entries ({who}) — send them to {s}? y/n",
                        s = h.summarizer,
                        t = h.target,
                        n = unseen.len(),
                        who = authors(&unseen)
                    )
                });
                let prompt = format!(
                    "You are handing this roundtable thread over to `{}`. Summarize it for a colleague who takes over: the goal, decisions made, the state of the work, open questions, files touched, and the next step. Answer with the summary only.{note}\n\nThe thread:\n{log}",
                    h.target
                );
                (question, prompt)
            }
        };
        match question {
            Some(question) => {
                self.push("roundtable", question, LineKind::Info);
                if let Some(h) = &mut self.handoff {
                    h.stage = Stage::Confirm(prompt);
                }
                vec![]
            }
            None => self.handoff_go(prompt),
        }
    }

    /// The y/n answer to the handoff question; anything else is asked again.
    pub(super) fn handoff_answer(&mut self, answer: &str) -> Vec<Effect> {
        let Some(Stage::Confirm(prompt)) = self.handoff.as_ref().map(|h| h.stage.clone()) else {
            return vec![];
        };
        match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => self.handoff_go(prompt),
            "n" | "no" => self.handoff_drop("handoff cancelled".into()),
            _ => {
                self.push(
                    "roundtable",
                    "the handoff is waiting: y or n".into(),
                    LineKind::Error,
                );
                vec![]
            }
        }
    }

    /// Records the intent (synced first) and starts the summary, or for `raw` the dispatch.
    pub(super) fn handoff_go(&mut self, prompt: String) -> Vec<Effect> {
        let Some(h) = self.handoff.clone() else {
            return vec![];
        };
        let line = format!("handoff {} → {}", h.summarizer, h.target);
        let intent = record(
            router(),
            vec![self.party(&h.summarizer), self.party(&h.target)],
            transcript::Kind::Status,
            json!({
                "text": line,
                "handoff": {
                    "summarizer": h.summarizer,
                    "summarizer_identity": h.summarizer_identity,
                    "target": h.target,
                    "target_identity": h.target_identity,
                    "note": h.note,
                    "raw": h.raw,
                }
            }),
        )
        .durable()
        .linked(Link {
            key: h.key,
            turn: 0,
            parent: 0,
        });
        // Nothing goes out until the intent is on disk (ADR 0020): `handoff_saved` goes on.
        if let Some(h) = &mut self.handoff {
            h.stage = Stage::Saving(prompt);
        }
        vec![intent]
    }

    /// The loop wrote the handoff's intent: the summary starts, or for `raw` the dispatch.
    pub(super) fn handoff_saved(&mut self, key: u64) -> Vec<Effect> {
        let Some(h) = self.handoff.clone().filter(|h| h.key == key) else {
            return vec![];
        };
        let Stage::Saving(prompt) = h.stage.clone() else {
            return vec![];
        };
        let line = format!("handoff {} → {}", h.summarizer, h.target);
        let mut effects = vec![];
        if h.raw.is_some() {
            effects.extend(self.handoff_dispatch(prompt));
            return effects;
        }
        // Rechecked: the summarizer may have been repointed while the question was open.
        let Some(p) = self
            .registry
            .get(&h.summarizer)
            .filter(|p| p.enabled && p.identity == h.summarizer_identity)
            .cloned()
        else {
            effects
                .extend(self.handoff_settle("blocked", Some(format!("{} changed", h.summarizer))));
            return effects;
        };
        self.push(
            "roundtable",
            format!("{line}: {} summarizes…", h.summarizer),
            LineKind::Info,
        );
        if let Some(h) = &mut self.handoff {
            h.stage = Stage::Summary;
        }
        // Read-only, even for the writer: a summary edits nothing.
        effects.extend(self.handoff_turn(&p.id, prompt, h.key));
        effects
    }

    /// The intent could not be written: the handoff stops before anything is sent.
    pub(super) fn handoff_failed(&mut self, key: u64) -> Vec<Effect> {
        if !self.handoff.as_ref().is_some_and(|h| h.key == key) {
            return vec![];
        }
        // Settled, not just dropped: the intent line may be on disk though its sync failed, and
        // must not look unfinished (ADR 0020).
        self.handoff_settle(
            "failed",
            Some("the handoff could not be recorded; nothing was sent".into()),
        )
    }

    /// Step 2: the message to the target, after rechecking it is still what was pinned.
    pub(super) fn handoff_dispatch(&mut self, prompt: String) -> Vec<Effect> {
        let Some(h) = self.handoff.clone() else {
            return vec![];
        };
        let Some(p) = self
            .registry
            .get(&h.target)
            .filter(|p| p.enabled && p.identity == h.target_identity)
            .cloned()
        else {
            let why = format!("{} was disabled or repointed", h.target);
            return self.handoff_settle("blocked", Some(why));
        };
        if let Some(h) = &mut self.handoff {
            h.stage = Stage::Dispatch;
        }
        self.handoff_turn(&p.id, prompt, h.key)
    }

    /// Sends a handoff turn like any message: queued behind a reply still running (one
    /// the user sent meanwhile). A model that can't take it settles the handoff `failed`.
    pub(super) fn handoff_turn(&mut self, id: &str, prompt: String, key: u64) -> Vec<Effect> {
        let effects = self.deliver(id, prompt, false, key);
        let taken =
            self.seats.iter().find(|s| s.id == id).is_some_and(|s| {
                s.busy && s.origin == key || s.queue.iter().any(|q| q.origin == key)
            });
        if taken {
            effects
        } else {
            self.handoff_settle("failed", Some(format!("{id} is unavailable")))
        }
    }

    /// A handoff turn ended: the summary goes on, the reply completes it.
    pub(super) fn handoff_turn_done(
        &mut self,
        id: &str,
        origin: u64,
        outcome: Outcome,
        text: &str,
    ) -> Vec<Effect> {
        let Some(h) = self.handoff.clone().filter(|h| h.key == origin) else {
            return vec![];
        };
        let status = match outcome {
            Outcome::Complete => None,
            Outcome::Interrupted => Some("interrupted"),
            Outcome::Failed => Some("failed"),
        };
        match (&h.stage, status) {
            (Stage::Summary, None) if id == h.summarizer => {
                let note = match h.note.as_str() {
                    "" => String::new(),
                    note => format!("\n\nNote from the user: {note}"),
                };
                self.handoff_dispatch(format!(
                    "handoff from {}: {}{note}\n\nReply with what you understood and your first step.",
                    h.summarizer,
                    text.trim()
                ))
            }
            (Stage::Dispatch, None) if id == h.target => {
                let mut effects = self.handoff_settle("complete", None);
                // The default moves only now, as `/model use` does it; `writer` never.
                effects.extend(self.use_default(&h.target));
                if let Some(writer) = self.registry.writer()
                    && writer != h.target
                {
                    let note = format!(
                        "{} is now the default; it is read-only (writer: {writer})",
                        h.target
                    );
                    self.push("roundtable", note, LineKind::Info);
                }
                effects
            }
            (_, Some(status)) => self.handoff_settle(status, None),
            _ => vec![],
        }
    }

    /// Esc, `x`, quit and `/clear`: terminal at once, so a late completion finds no handoff.
    pub(super) fn handoff_cancel(&mut self) -> Vec<Effect> {
        match self.handoff.as_ref().map(|h| &h.stage) {
            Some(Stage::Reading | Stage::Confirm(_)) => {
                self.handoff_drop("handoff cancelled".into())
            }
            _ => self.handoff_settle("interrupted", None),
        }
    }

    /// After a registry change: a committed handoff whose target, or summarizer until its summary
    /// is done (ADR 0020), was disabled, removed or repointed ends now. Waiting for its turn would miss a queued one, which the
    /// change drops, and a model switched off and on again.
    pub(super) fn handoff_recheck(&mut self) -> Vec<Effect> {
        let Some(h) = self
            .handoff
            .as_ref()
            .filter(|h| !matches!(h.stage, Stage::Reading | Stage::Confirm(_)))
        else {
            return vec![];
        };
        let gone = |id: &str, identity: &str| {
            !self
                .registry
                .get(id)
                .is_some_and(|p| p.enabled && p.identity == identity)
        };
        // `raw` has no summarizer model: the user is. Once dispatched, its part is over.
        let summarizing = h.raw.is_none() && h.stage != Stage::Dispatch;
        let who = if summarizing && gone(&h.summarizer, &h.summarizer_identity) {
            h.summarizer.clone()
        } else if gone(&h.target, &h.target_identity) {
            h.target.clone()
        } else {
            return vec![];
        };
        let key = h.key;
        let mut effects =
            self.handoff_settle("blocked", Some(format!("{who} was disabled or repointed")));
        // The other side's turn for this handoff has no use left; `unseat` stopped `who`'s own.
        for seat in self
            .seats
            .iter_mut()
            .filter(|s| s.busy && s.origin == key && s.id != who)
        {
            seat.cancelled = true;
            effects.push(Effect::CancelTurn(TaskKey::Turn(seat.id.clone())));
        }
        effects
    }

    /// Ends the handoff with its one `settle` line.
    pub(super) fn handoff_settle(&mut self, status: &str, reason: Option<String>) -> Vec<Effect> {
        let Some(h) = self.handoff.take() else {
            return vec![];
        };
        // A summary cut short stays one collapsed line, like a finished one.
        if h.stage == Stage::Summary
            && let Some(i) = self
                .seats
                .iter()
                .find(|s| s.id == h.summarizer && s.busy && s.origin == h.key)
                .and_then(|s| s.reply)
        {
            self.lines[i].kind = LineKind::Handoff;
            self.lines[i].who = format!(
                "{}{} → {} (handoff summary)",
                indent(0),
                h.summarizer,
                h.target
            );
        }
        // Its turn still waiting in a queue never goes out.
        for seat in &mut self.seats {
            seat.queue.retain(|q| q.origin != h.key);
        }
        let shown = match &reason {
            Some(why) => format!("handoff {} → {}: {status} ({why})", h.summarizer, h.target),
            None => format!("handoff {} → {}: {status}", h.summarizer, h.target),
        };
        let kind = if status == "complete" {
            LineKind::Info
        } else {
            LineKind::Error
        };
        self.push("roundtable", shown, kind);
        vec![
            record(
                router(),
                vec![],
                transcript::Kind::Settle,
                json!({ "handoff": status, "reason": reason }),
            )
            .durable()
            .linked(Link {
                key: 0,
                turn: h.key,
                parent: h.key,
            }),
        ]
    }

    /// Drops a handoff that never started (nothing recorded yet).
    pub(super) fn handoff_drop(&mut self, why: String) -> Vec<Effect> {
        self.handoff = None;
        self.push("roundtable", why, LineKind::Error);
        vec![]
    }
}
