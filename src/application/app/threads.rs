//! `/resume` (ADR 0008, 0010): a past thread rebuilt from its transcript, in order: the old
//! thread's state goes, the thread's grants and notes come back, its lines are replayed,
//! then each CLI's native session.

use super::*;

impl App {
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
        let cancels = self.leave_thread(events);
        self.restore_grants(events);
        self.replay(events);
        self.restore_sessions(sessions);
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

    /// Ends the current thread's state before `events` replace it: what is cancelled comes
    /// back as effects. Also reads what the new thread says about itself: archived, briefs.
    fn leave_thread(&mut self, events: &[transcript::EventLine]) -> Vec<Effect> {
        self.lines.clear();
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
        // Retries only match calls of the thread in progress, and replies to asks of the old
        // thread reach no one in the new one.
        self.asks.forget_thread();
        for seat in &mut self.seats {
            seat.session = None;
            cancels.extend(seat.forget());
            seat.queue.clear();
            seat.forget_tokens();
        }
        cancels
    }

    /// The thread's own grants come back (ADR 0018), only for destinations that still are
    /// what they were.
    fn restore_grants(&mut self, events: &[transcript::EventLine]) {
        for e in events.iter().filter(|e| {
            matches!(
                e.kind,
                transcript::Kind::Approval | transcript::Kind::Settle
            )
        }) {
            // A removed model's identity drops the grants it had so far (ADR 0029, 0032): a
            // model re-added later does not inherit them.
            if e.kind == transcript::Kind::Settle {
                // By id when the line names one (all it was ever granted; another model may
                // share the identity), else by identity.
                if let Some(id) = e.payload["removed"].as_str() {
                    self.grants.retain(|g| g.participant != id);
                    let name = e.payload["name"].as_str().unwrap_or(id);
                    self.removed_names.insert(id.to_string(), name.to_string());
                } else if let Some(identity) = e.payload["identity"].as_str() {
                    self.grants.retain(|g| g.identity != identity);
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
                .is_some_and(|p| p.identity == identity && !self.retired(p))
                && !self.removed.contains(&identity)
                && !self.removed_unreadable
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
    }

    /// The thread's lines, nested as they were live, and each free model's history and
    /// checkpoint, for destinations that are still the same.
    fn replay(&mut self, events: &[transcript::EventLine]) {
        let current: BTreeMap<String, String> = self
            .registry
            .participants
            .iter()
            .filter(|p| self.restorable(p))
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
                    // Another destination's tokens are not this one's (ADR 0033).
                    if let Some(now) = current.get(&e.from.id)
                        && let Some(seat) = self.seat_mut(&e.from.id)
                    {
                        let tokens = (e.tokens_in.unwrap_or(0), e.tokens_out.unwrap_or(0));
                        seat.count(e.from.identity.as_deref(), Some(now), tokens);
                    }
                    let prompt = pending.remove(&e.from.id);
                    if outcome == Outcome::Complete
                        && same(&e.from)
                        && let Some(prompt) = prompt
                        && let Some(seat) = self.seat_mut(&e.from.id)
                    {
                        seat.remember(prompt, text("text"), At::Seq(e.seq));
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
                        seat.drop_covered(covered);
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
                    let mut who = format!("{}{} → {to}", indent(depth), e.from.id);
                    // A NOTE looks as it did live: plain, and marked (ADR 0035).
                    let note = e.payload["type"] == "NOTE";
                    if note {
                        who.push_str(" (note)");
                    }
                    if e.payload["status"] == "blocked" {
                        self.push(&who, format!("blocked: {}", text("reason")), LineKind::Info);
                    } else {
                        let kind = if note {
                            LineKind::Info
                        } else {
                            LineKind::Handoff
                        };
                        self.push(&who, text("prompt"), kind);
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
    }

    /// Native CLI sessions, keyed by the identity they were made with.
    fn restore_sessions(&mut self, sessions: &BTreeMap<String, String>) {
        for p in self.registry.participants.clone() {
            if !self.restorable(&p) {
                continue;
            }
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
    }
}

/// `/resume`'s list: the newest threads first, numbered for `/resume <n>`.
pub fn threads_report(rows: &[ThreadRow]) -> String {
    if rows.is_empty() {
        return "no past threads".into();
    }
    let mut lines = vec!["past threads (newest first); /resume <n> reopens one:".to_string()];
    for (n, row) in rows.iter().enumerate() {
        let here = if row.elsewhere { "  [elsewhere]" } else { "" };
        lines.push(format!("{:>2}. {}  {}{here}", n + 1, row.day, row.title));
    }
    lines.join("\n")
}
