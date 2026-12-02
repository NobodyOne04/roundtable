//! Tool approvals in the chat (ADR 0018): cards, answers, expiry.

use super::*;

impl App {
    /// Claude asks to use a tool (ADR 0018): answered at once by a matching grant of this
    /// thread, otherwise shown as a card for the owner.
    pub(super) fn approval_requested(
        &mut self,
        id: &str,
        identity: Option<String>,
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
        // A grant answers only the current writer: a turn still running after the writer moved
        // on is asked again (ADR 0018).
        let writer = self.registry.writer() == Some(id);
        let grant = identity.as_ref().filter(|_| writer).and_then(|ident| {
            self.grants
                .iter()
                .find(|g| {
                    g.participant == id
                        && &g.identity == ident
                        && g.tool == request.tool
                        && rule_covers(&g.rule, &request)
                })
                .cloned()
        });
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
        // A turn still running after the writer moved on can't be allowed: denied now, logged
        // as expired, rather than a card the owner can't answer while it waits (ADR 0018).
        if !writer {
            self.push(
                "roundtable",
                format!("{id}: {} expired: no longer the writer", request.summary),
                LineKind::Info,
            );
            return vec![
                Effect::AnswerApproval {
                    id: id.into(),
                    request_id: request.request_id.clone(),
                    allow: false,
                    input: request.input.clone(),
                    message: "expired in roundtable: this model is no longer the writer".into(),
                },
                self.approval_event(id, &request, "expired", "registry", None, link),
            ];
        }
        let key = self.next_key();
        let text = card(&request, "waiting");
        self.push(&format!("{id} asks"), text, LineKind::Approval(key));
        self.approvals.push(Pending {
            key,
            id: id.into(),
            request,
            identity,
        });
        vec![]
    }

    /// The owner's answer to the oldest waiting card (`y`, `a`, `n` after `Ctrl-A`).
    pub(super) fn answer_approval(&mut self, allow: bool, for_thread: bool) -> Vec<Effect> {
        if self.approvals.is_empty() {
            self.approving = false;
            return vec![];
        }
        let p = self.approvals.remove(0);
        // Bound to the destination that asked: a repointed participant gets no answer from
        // a card shown for another.
        let current = self.registry.get(&p.id).map(|x| x.identity.clone());
        // Expired too when it is no longer the writer: only the writer edits (ADR 0017, 0018).
        let repointed = current != p.identity || self.registry.writer() != Some(p.id.as_str());
        let allow = allow && !repointed;
        let grant = (allow && for_thread)
            .then(|| p.request.rule.clone())
            .flatten()
            .zip(p.identity.clone());
        if let Some((rule, identity)) = &grant {
            self.grants.push(Grant {
                participant: p.id.clone(),
                identity: identity.clone(),
                tool: p.request.tool.clone(),
                rule: rule.clone(),
                key: p.key,
            });
        }
        let state = match (repointed, allow, &grant) {
            (true, ..) => "expired: the model was repointed or is no longer the writer".to_string(),
            (_, true, Some((rule, _))) => {
                format!("allowed in this thread: `{}({rule})`", p.request.tool)
            }
            (_, true, None) => "allowed once".to_string(),
            _ => "denied".to_string(),
        };
        self.set_card(p.key, &card(&p.request, &state));
        let link = self.seat_link(&p.id);
        let decision = if allow { "allow" } else { "deny" };
        let event_grant = grant.map(|(rule, _)| (p.request.tool.clone(), rule));
        let mut effects = vec![
            Effect::AnswerApproval {
                id: p.id.clone(),
                request_id: p.request.request_id.clone(),
                allow,
                input: p.request.input.clone(),
                message: if repointed {
                    "expired in roundtable: this model was repointed or stopped being the writer \
                     before the answer"
                        .into()
                } else {
                    "denied by the owner in roundtable".into()
                },
            },
            self.approval_event(&p.id, &p.request, decision, "you", event_grant, link),
        ];
        if repointed {
            effects.truncate(1);
            effects.push(self.approval_event(&p.id, &p.request, "expired", "registry", None, link));
        }
        self.approving = !self.approvals.is_empty();
        if self.approving {
            self.show_card();
        }
        effects
    }

    /// A turn ended: its waiting requests can't be answered any more.
    pub(super) fn expire_approvals(&mut self, id: &str) -> Vec<Effect> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.approvals)
            .into_iter()
            .partition(|p| p.id == id);
        self.approvals = kept;
        if self.approvals.is_empty() {
            self.approving = false;
        }
        let link = self.seat_link(id);
        gone.iter()
            .map(|p| {
                self.set_card(p.key, &card(&p.request, "expired: the turn ended"));
                self.approval_event(id, &p.request, "expired", "turn ended", None, link)
            })
            .collect()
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
        record(self.party(id), vec![], transcript::Kind::Approval, payload).linked(link)
    }
}
