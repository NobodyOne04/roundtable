//! What the UI reads (ADR 0009): context rows, limits, status line, completions.

use super::*;

impl App {
    /// The context pane (ADR 0009): CLI agents show no fill, because their own compaction
    /// hides what they keep; chat-only models show the estimated fill of their window.
    pub fn context_rows(&self) -> Vec<ContextRow> {
        self.registry
            .participants
            .iter()
            .filter_map(|p| {
                let seat = self.seats.iter().find(|s| s.id == p.id)?;
                let state = if !p.enabled {
                    "disabled"
                } else if self.availability(p).is_err() {
                    "unavailable"
                } else if seat.busy {
                    "streaming"
                } else {
                    "idle"
                };
                let fill = (p.adapter == Adapter::OpenAi).then(|| {
                    let window = p
                        .context_window
                        .unwrap_or(crate::domain::registry::DEFAULT_CONTEXT_WINDOW);
                    (seat.used() as f64 / window.max(1) as f64).min(1.0)
                });
                Some(ContextRow {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    model: p.model.clone(),
                    role: p.role.clone(),
                    state,
                    fill,
                    tokens: seat.thread_tokens,
                })
            })
            .collect()
    }

    /// The readings that still describe an enabled CLI agent's current destination: a
    /// repointed, disabled or removed id shows nothing (ADR 0014).
    pub fn shown_limits(&self) -> BTreeMap<String, crate::domain::limits::Limits> {
        self.registry
            .participants
            .iter()
            .filter(|p| p.enabled && matches!(p.adapter, crate::registry::Adapter::Cli(_)))
            .filter_map(|p| {
                let l = self.limits.get(&p.id)?;
                (l.identity.as_deref() == Some(p.identity.as_str()))
                    .then(|| (p.id.clone(), l.clone()))
            })
            .collect()
    }

    /// Enabled CLI agents, whose plan limits `/usage` shows (ADR 0014).
    pub fn cli_agents(&self) -> Vec<String> {
        self.registry
            .participants
            .iter()
            .filter(|p| p.enabled && matches!(p.adapter, crate::registry::Adapter::Cli(_)))
            .map(|p| p.id.clone())
            .collect()
    }

    /// Whether a message without an @mention goes to everyone (`default = "all"`).
    pub fn default_is_everyone(&self) -> bool {
        self.registry.default() == Some("all")
    }

    /// The status line: the talk switch and the latest message's model-to-model use
    /// against its limits.
    pub fn status_line(&self) -> String {
        let talk = &self.registry.talk;
        let (turns, tokens) = self
            .origins
            .get(&self.last_origin)
            .copied()
            .unwrap_or_default();
        let edits = if self.locked() {
            " · edits locked"
        } else {
            ""
        };
        format!(
            "talk:{} · {turns}/{} turns · {tokens}/{} tokens{edits}{waiting}",
            if self.talk_on { "on" } else { "off" },
            talk.max_turns,
            talk.budget_tokens,
            waiting = match self.approvals.len() {
                0 => String::new(),
                1 => " · 1 approval waiting (Ctrl-A)".into(),
                n => format!(" · {n} approvals waiting (Ctrl-A)"),
            }
        )
    }

    /// What `Tab` would complete the input to (ADR 0008), for the popup.
    /// The name a participant is shown by in the chat, when it isn't its id (ADR 0036).
    pub fn display_name(&self, id: &str) -> Option<&str> {
        self.registry
            .get(id)
            .map(|p| p.name.as_str())
            .filter(|name| *name != id)
    }

    /// Every participant as completion sees it: id, display name, enabled.
    pub(super) fn people(&self) -> Vec<crate::commands::Person> {
        self.registry
            .participants
            .iter()
            .map(|p| (p.id.clone(), p.name.clone(), p.enabled))
            .collect()
    }

    pub fn completions(&self) -> Vec<String> {
        crate::commands::complete(&self.input, &self.people())
    }
}

/// `/usage <scope>`: tokens and cost per model, or why they couldn't be read (ADR 0010).
pub fn usage_report(
    scope: &str,
    totals: Result<BTreeMap<String, transcript::Tally>, String>,
) -> String {
    match totals {
        Err(why) => format!("usage: {why}"),
        Ok(totals) if totals.is_empty() => format!("usage ({scope}): nothing yet"),
        Ok(totals) => {
            let mut rows = vec![format!("usage ({scope}):")];
            for (id, t) in totals {
                let cost = if t.cost_usd > 0.0 {
                    format!(", ${:.4}", t.cost_usd)
                } else {
                    String::new()
                };
                let estimated = if t.estimated {
                    " (partly estimated)"
                } else {
                    ""
                };
                rows.push(format!(
                    "{id}: {} in, {} out{cost}{estimated}",
                    t.input, t.output
                ));
            }
            rows.join("\n")
        }
    }
}
