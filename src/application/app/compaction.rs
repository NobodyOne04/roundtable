//! /compact (ADR 0021): starting a run, its result, the checkpoint, the suggestion.

use super::*;

impl App {
    /// `/compact [id]` (ADR 0021): summarize a free model's history into a checkpoint;
    /// without an id, every enabled free model with something to compact.
    pub(super) fn compact(&mut self, only: Option<&str>) -> Vec<Effect> {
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
        // `/resume` restored no history then: a checkpoint would cover exchanges its summary
        // never saw.
        if self.removed_unreadable {
            return fail(
                self,
                "no /compact while removed.json can't be read: fix or delete it, then restart"
                    .into(),
            );
        }
        let targets: Vec<crate::registry::Participant> = match only {
            Some(id) => match self.registry.get(id) {
                None => return fail(self, format!("no model `{id}`")),
                Some(p) if matches!(p.adapter, Adapter::Cli(_)) => {
                    return fail(self, "claude and codex compact on their own".into());
                }
                Some(p) if !p.enabled => return fail(self, format!("`{id}` is not enabled")),
                Some(p) => vec![p.clone()],
            },
            None => self
                .registry
                .participants
                .iter()
                .filter(|p| p.enabled && p.adapter == Adapter::OpenAi)
                .filter(|p| {
                    self.seats
                        .iter()
                        .any(|s| s.id == p.id && !s.history.is_empty())
                })
                .cloned()
                .collect(),
        };
        if targets.is_empty() {
            return fail(self, "no free model has history to compact".into());
        }
        let mut effects = vec![];
        for p in targets {
            let Some(seat) = self.seat_mut(&p.id) else {
                continue;
            };
            let why = if seat.compaction.running.is_some() {
                Some("already compacting")
            } else if seat.history.is_empty() {
                Some("nothing to compact")
            } else {
                None
            };
            if let Some(why) = why {
                self.push("roundtable", format!("{}: {why}", p.id), LineKind::Error);
                continue;
            }
            let covered = seat.history.len();
            let Some(&upto) = seat.compaction.at.last() else {
                continue;
            };
            let key = self.next_key();
            let Some(seat) = self.seat_mut(&p.id) else {
                continue;
            };
            seat.compaction.running = Some((key, p.identity.clone(), covered));
            let previous = seat.compaction.checkpoint.as_ref().map(|(s, _)| s.clone());
            let exchanges = seat.history.to_vec();
            self.push(
                "roundtable",
                format!("{}: summarizing {covered} exchanges…", p.id),
                LineKind::Info,
            );
            effects.push(Effect::Compact {
                id: p.id.clone(),
                key,
                base_url: p.base_url.clone().unwrap_or_default(),
                model: p.model.clone().unwrap_or_default(),
                key_ref: p.key.clone(),
                context_window: p
                    .context_window
                    .unwrap_or(crate::domain::registry::DEFAULT_CONTEXT_WINDOW),
                connect_timeout_s: p
                    .connect_timeout_s
                    .unwrap_or(crate::domain::registry::DEFAULT_CONNECT_TIMEOUT_S),
                idle_timeout_s: p
                    .idle_timeout_s
                    .unwrap_or(crate::domain::registry::DEFAULT_IDLE_TIMEOUT_S),
                previous,
                exchanges,
                upto,
            });
        }
        effects
    }

    /// A compaction ended: the checkpoint is recorded (synced) before it takes effect, and
    /// only for the destination it was started for (ADR 0021). A failure changes nothing.
    pub(super) fn compacted(
        &mut self,
        id: &str,
        key: u64,
        upto: (String, u64),
        result: Result<String, String>,
        usage: (u64, u64),
    ) -> Vec<Effect> {
        let current = self.registry.get(id).map(|p| p.identity.clone());
        let Some(seat) = self.seat_mut(id) else {
            return vec![];
        };
        // Only this run's result: `/clear`, `/resume` or a repoint since cancelled it, and
        // a later run may be under way.
        let Some((_, identity, covered)) = seat
            .compaction
            .running
            .take_if(|(running, ..)| *running == key)
        else {
            return vec![];
        };
        if current.as_ref() != Some(&identity) {
            self.push(
                "roundtable",
                format!("{id}: compaction dropped, it now points to a new destination"),
                LineKind::Info,
            );
            return vec![];
        }
        // What this run cost counts even if it failed (`/context`); a run cancelled above
        // belongs to another thread or destination (ADR 0033).
        if let Some(seat) = self.seat_mut(id) {
            seat.thread_tokens.0 += usage.0;
            seat.thread_tokens.1 += usage.1;
        }
        let summary = match result {
            Ok(summary) => summary,
            Err(why) => {
                self.push(
                    id,
                    format!("compaction failed, nothing changed: {why}"),
                    LineKind::Error,
                );
                return vec![];
            }
        };
        let (thread, seq) = upto;
        let line = format!(
            "{id} compacted {covered} exchanges up to #{seq} (summary ~{} tokens)",
            crate::domain::compaction::estimate(&summary)
        );
        let mut checkpoint = record(
            router(),
            vec![self.party(id)],
            transcript::Kind::Status,
            json!({
                "text": line,
                "subkind": "compact",
                "for": id,
                "identity": identity,
                "upto": {"thread": thread, "seq": seq},
                "summary": summary,
            }),
        )
        .durable()
        .linked(Link {
            key,
            turn: 0,
            parent: 0,
        });
        if let Effect::Record { event, .. } = &mut checkpoint {
            event.tokens_in = Some(usage.0);
            event.tokens_out = Some(usage.1);
        }
        // Applied by `checkpoint_saved`, once the loop has it on disk.
        let Some(seat) = self.seat_mut(id) else {
            return vec![];
        };
        seat.compaction.saving = Some(Saving {
            key,
            summary,
            seq,
            covered,
            line,
        });
        vec![checkpoint]
    }

    /// The checkpoint is on disk: from now on the model gets the summary instead of the
    /// exchanges it covers (ADR 0021).
    pub(super) fn checkpoint_saved(&mut self, key: u64) -> Vec<Effect> {
        let Some(seat) = self.seats.iter_mut().find(|s| {
            s.compaction
                .saving
                .as_ref()
                .is_some_and(|saving| saving.key == key)
        }) else {
            return vec![];
        };
        let Some(saving) = seat.compaction.saving.take() else {
            return vec![];
        };
        seat.drop_covered(saving.covered);
        seat.compaction.checkpoint = Some((saving.summary, saving.seq));
        self.push("roundtable", saving.line, LineKind::Info);
        vec![]
    }

    /// Suggests `/compact <id>` once per thread when fitting would drop more than a
    /// quarter of the window from a free model's history (ADR 0021).
    pub(super) fn suggest_compact(
        &mut self,
        id: &str,
        system: &str,
        summary: Option<&str>,
        prompt: &str,
        window: u64,
        max_output: u64,
    ) {
        let cost = |text: &str| crate::domain::compaction::estimate(text) + 4;
        let Some(seat) = self.seat_mut(id) else {
            return;
        };
        if seat.compaction.suggested || seat.compaction.running.is_some() {
            return;
        }
        let room = window
            .saturating_sub(max_output)
            .saturating_sub(cost(system) + cost(prompt) + summary.map_or(0, cost));
        let history: u64 = seat.history.iter().map(|(q, a)| cost(q) + cost(a)).sum();
        let dropped = history.saturating_sub(room);
        if dropped > window / 4 {
            seat.compaction.suggested = true;
            self.push(
                "roundtable",
                format!(
                    "{id}'s history no longer fits: ~{dropped} of its oldest tokens are left out; /compact {id} keeps them as a summary"
                ),
                LineKind::Info,
            );
        }
    }
}
