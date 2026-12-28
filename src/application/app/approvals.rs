//! Tool approvals in the chat (ADR 0018): cards, answers, expiry.

use super::*;

impl App {
    /// Claude asks to use a tool (ADR 0018): answered at once by a matching grant of this
    /// thread, otherwise shown as a card for the owner.
    pub(super) fn approval_requested(
        &mut self,
        id: &str,
        mut request: ApprovalRequest,
        link: Link,
    ) -> Vec<Effect> {
        // `[a]` only for a rule roundtable can match, starting with this very request: a
        // grant that would ask again next time is not offered.
        if request
            .rule
            .as_ref()
            .is_some_and(|rule| !rule_covers(rule, &request))
        {
            request.rule = None;
        }
        // Before any grant is looked at: a turn that lost its approvals is denied at once
        // rather than given a card (ADR 0018).
        let Some(identity) = self.approval_identity(id) else {
            let cancelled = self.quitting || self.seats.iter().any(|s| s.id == id && s.cancelled);
            let who = if cancelled { "cancelled" } else { "registry" };
            let why = "this turn can no longer be approved";
            self.push(
                "roundtable",
                format!("{id}: {} expired: {why}", request.summary),
                LineKind::Info,
            );
            return vec![
                self.approval_event(id, &request, "expired", who, None, link),
                deny_expired(id, &request, why),
            ];
        };
        let grant = self
            .grants
            .iter()
            .find(|g| {
                g.participant == id
                    && g.identity == identity
                    && g.tool == request.tool
                    && rule_covers(&g.rule, &request)
            })
            .cloned();
        if let Some(grant) = grant {
            self.push(
                "roundtable",
                format!(
                    "{id}: {} allowed by this thread's rule `{}({})`",
                    request.summary, grant.tool, grant.rule
                ),
                LineKind::Info,
            );
            return vec![
                Effect::AnswerApproval {
                    id: id.into(),
                    request_id: request.request_id.clone(),
                    allow: true,
                    input: request.input.clone(),
                    message: String::new(),
                },
                self.approval_event(
                    id,
                    &request,
                    "allow",
                    &format!("rule {}", grant.key),
                    None,
                    link,
                ),
            ];
        }
        let key = self.next_key();
        let text = card(&request, "waiting");
        self.push(&format!("{id} asks"), text, LineKind::Approval(key));
        self.approvals.push(Pending {
            key,
            id: id.into(),
            request,
        });
        vec![]
    }

    /// The one rule for who may be allowed anything (ADR 0018): the running turn's identity,
    /// while that turn is writable, neither cancelled nor revoked, and still the writer's
    /// current destination.
    fn approval_identity(&self, id: &str) -> Option<String> {
        let seat = self.seats.iter().find(|s| s.id == id)?;
        let identity = seat.turn_identity.as_ref()?;
        let live = seat.busy && seat.writable && !seat.cancelled && !seat.revoked && !self.quitting;
        let current = self.registry.writer() == Some(id)
            && self
                .registry
                .get(id)
                .is_some_and(|p| &p.identity == identity);
        (live && current).then(|| identity.clone())
    }

    /// The owner's answer to the oldest waiting card (`y`, `a`, `n` after `Ctrl-A`).
    pub(super) fn answer_approval(&mut self, allow: bool, for_thread: bool) -> Vec<Effect> {
        let Some(id) = self.approvals.first().map(|p| p.id.clone()) else {
            self.approving = false;
            return vec![];
        };
        // Every loss of the right revokes its cards at once; checked again so that a missed
        // one still can't be allowed.
        let Some(identity) = self.approval_identity(&id) else {
            return self.revoke_approvals(&id, "registry", "this turn can no longer be approved");
        };
        let p = self.approvals.remove(0);
        let grant = (allow && for_thread)
            .then(|| p.request.rule.clone())
            .flatten();
        if let Some(rule) = &grant {
            self.grants.push(Grant {
                participant: p.id.clone(),
                identity,
                tool: p.request.tool.clone(),
                rule: rule.clone(),
                key: p.key,
            });
        }
        let state = match (allow, &grant) {
            (true, Some(rule)) => format!("allowed in this thread: `{}({rule})`", p.request.tool),
            (true, None) => "allowed once".to_string(),
            _ => "denied".to_string(),
        };
        self.set_card(p.key, &card(&p.request, &state));
        let link = self.seat_link(&p.id);
        let decision = if allow { "allow" } else { "deny" };
        let event_grant = grant.map(|rule| (p.request.tool.clone(), rule));
        let effects = vec![
            Effect::AnswerApproval {
                id: p.id.clone(),
                request_id: p.request.request_id.clone(),
                allow,
                input: p.request.input.clone(),
                message: "denied by the owner in roundtable".into(),
            },
            self.approval_event(&p.id, &p.request, decision, "you", event_grant, link),
        ];
        self.approving = !self.approvals.is_empty();
        if self.approving {
            self.show_card();
        }
        effects
    }

    /// The running turn of `id` loses its approvals for good, whatever the registry says
    /// later: its waiting cards expire and are denied (ADR 0018).
    pub(super) fn revoke_approvals(&mut self, id: &str, who: &str, why: &str) -> Vec<Effect> {
        if let Some(seat) = self.seat_mut(id) {
            seat.revoked = true;
        }
        self.expire_approvals(id, who, why, true)
    }

    /// `id`'s waiting requests can't be answered any more. `deny` is off once the turn ended:
    /// the answer could reach a new process started under the same id.
    pub(super) fn expire_approvals(
        &mut self,
        id: &str,
        who: &str,
        why: &str,
        deny: bool,
    ) -> Vec<Effect> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.approvals)
            .into_iter()
            .partition(|p| p.id == id);
        self.approvals = kept;
        if self.approvals.is_empty() {
            self.approving = false;
        } else if self.approving && !gone.is_empty() {
            self.show_card();
        }
        let link = self.seat_link(id);
        let mut effects = vec![];
        for p in gone {
            self.set_card(p.key, &card(&p.request, &format!("expired: {why}")));
            effects.push(self.approval_event(id, &p.request, "expired", who, None, link));
            if deny {
                effects.push(deny_expired(id, &p.request, why));
            }
        }
        effects
    }

    /// `Ctrl-A`: the oldest waiting card gets the keys, selected and in view.
    pub(super) fn focus_approval(&mut self) {
        if self.approvals.is_empty() {
            self.push("roundtable", "no approval waiting".into(), LineKind::Info);
            return;
        }
        self.approving = true;
        self.show_card();
    }

    pub(super) fn show_card(&mut self) {
        let Some(key) = self.approvals.first().map(|p| p.key) else {
            return;
        };
        self.focus = Focus::Chat;
        self.selected_line = self
            .lines
            .iter()
            .position(|l| l.kind == LineKind::Approval(key));
        self.follow_selection = true;
    }

    pub(super) fn set_card(&mut self, key: u64, text: &str) {
        if let Some(line) = self
            .lines
            .iter_mut()
            .find(|l| l.kind == LineKind::Approval(key))
        {
            line.text = text.into();
        }
    }

    /// An `approval` event (ADR 0010 kind, ADR 0018): what, the decision and who made it.
    pub(super) fn approval_event(
        &self,
        id: &str,
        request: &ApprovalRequest,
        decision: &str,
        who: &str,
        grant: Option<(String, String)>,
        link: Link,
    ) -> Effect {
        let mut payload = json!({
            "tool": request.tool,
            "request": request.summary,
            "decision": decision,
            "who": who,
        });
        if let Some((tool, rule)) = grant {
            payload["grant"] = json!({ "tool": tool, "rule": rule });
        }
        record(
            self.turn_party(id),
            vec![],
            transcript::Kind::Approval,
            payload,
        )
        .linked(link)
    }
}

fn deny_expired(id: &str, request: &ApprovalRequest, why: &str) -> Effect {
    Effect::AnswerApproval {
        id: id.into(),
        request_id: request.request_id.clone(),
        allow: false,
        input: request.input.clone(),
        message: format!("expired in roundtable: {why}"),
    }
}
