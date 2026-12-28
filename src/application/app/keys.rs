//! Keys and focus (ADR 0015): Insert and Normal modes, panes, paging.

use super::*;

impl App {
    pub(super) fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let armed = std::mem::take(&mut self.quit_armed);
        if ctrl && key.code == KeyCode::Char('c') {
            if armed {
                return self.quit();
            }
            self.quit_armed = true;
            self.push("roundtable", "Ctrl-C again to quit".into(), LineKind::Info);
            return vec![];
        }
        // An approval card has the keys (ADR 0018): only these answer, nothing else acts.
        // Plain keys only: a second Ctrl-A must not count as `a` (a thread-wide grant).
        if self.approving {
            if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                return vec![];
            }
            return match key.code {
                KeyCode::Char('y') => self.answer_approval(true, false),
                KeyCode::Char('a')
                    if self
                        .approvals
                        .first()
                        .is_some_and(|p| p.request.rule.is_some()) =>
                {
                    self.answer_approval(true, true)
                }
                KeyCode::Char('n') => self.answer_approval(false, false),
                KeyCode::Esc => {
                    self.approving = false;
                    vec![]
                }
                _ => vec![],
            };
        }
        match key.code {
            KeyCode::Char('a') if ctrl => {
                self.focus_approval();
                return vec![];
            }
            KeyCode::Char('b') if ctrl => {
                self.show_threads = !self.show_threads;
                self.leave_hidden_pane();
                return vec![];
            }
            KeyCode::Char('k') if ctrl => {
                self.show_context = !self.show_context;
                return vec![];
            }
            KeyCode::Tab if self.completions().is_empty() => {
                self.cycle_focus();
                return vec![];
            }
            KeyCode::PageUp => {
                self.page(10);
                return vec![];
            }
            KeyCode::PageDown => {
                self.page(-10);
                return vec![];
            }
            // Normal mode (ADR 0015): the panes have the keys, nothing is typed.
            _ if self.focus != Focus::Input => return self.normal_key(key, armed),
            _ => {}
        }
        match key.code {
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.quit(),
            KeyCode::Char(c) if !ctrl => {
                self.input.push(c);
                vec![]
            }
            KeyCode::Backspace => {
                self.input.pop();
                // Erasing the command's `/` abandons it: the draft put aside comes back.
                if self.input.is_empty()
                    && let Some(draft) = self.stashed_draft.take()
                {
                    self.input = draft;
                }
                vec![]
            }
            // Alt-Enter everywhere, Shift-Enter where the terminal reports it: a new line.
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.input.push('\n');
                vec![]
            }
            KeyCode::Enter => self.submit(),
            // To Normal mode; running replies are cancelled as `Esc` always did.
            // With `/model add` open, Esc only closes it: replies keep running.
            KeyCode::Esc if self.adding.is_some() => {
                self.adding = None;
                self.push(
                    "roundtable",
                    "model add cancelled, nothing written".into(),
                    LineKind::Info,
                );
                vec![]
            }
            KeyCode::Esc => {
                // Leaving an untouched command line abandons it: the draft comes back.
                if self.input == "/"
                    && let Some(draft) = self.stashed_draft.take()
                {
                    self.input = draft;
                }
                self.focus = Focus::Chat;
                self.select_last();
                self.cancel_all()
            }
            KeyCode::Tab => {
                if let Some(first) = self.completions().into_iter().next() {
                    // A mention replaces everything from its `@`: a name may have spaces.
                    let keep = match first.starts_with('@') {
                        true => crate::commands::mention_start(&self.input, &self.people()),
                        false => self.input.rfind(' ').map(|i| i + 1),
                    }
                    .unwrap_or(0);
                    self.input.truncate(keep);
                    self.input.push_str(&first);
                    self.input.push(' ');
                }
                vec![]
            }
            _ => vec![],
        }
    }

    /// From here on nothing new starts: queued and waiting work is dropped while the loop
    /// cancels what runs.
    pub(super) fn quit(&mut self) -> Vec<Effect> {
        self.quitting = true;
        // Queued asks are settled, not left open: the session is closing (ADR 0035, 13).
        let mut effects = self.end_dialogues("session closing", "refused");
        effects.extend(self.handoff_cancel());
        let ids: Vec<String> = self.seats.iter().map(|s| s.id.clone()).collect();
        for id in ids {
            effects.extend(self.revoke_approvals(&id, "cancelled", "roundtable is quitting"));
            effects.extend(self.settle_queued(&id, "session closing", "refused"));
        }
        for pending in std::mem::take(&mut self.asks.pending).into_values() {
            effects.push(Effect::Answer {
                ask: pending.ask,
                text: "blocked: session closing".into(),
                refused: true,
            });
        }
        for seat in &mut self.seats {
            seat.queue.clear();
            seat.held = false;
        }
        effects.push(Effect::Quit);
        effects
    }

    /// `Tab` with nothing to complete: input → chat → threads (when shown) → input.
    pub(super) fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Input => Focus::Chat,
            Focus::Chat if self.threads_visible() => Focus::Threads,
            _ => Focus::Input,
        };
        if self.focus == Focus::Chat && self.selected_line.is_none() {
            self.select_last();
        }
    }

    /// Focus never stays on a pane that is not on screen: keys would act on it unseen.
    pub(super) fn leave_hidden_pane(&mut self) {
        if self.focus == Focus::Threads && !self.threads_visible() {
            self.focus = Focus::Chat;
        }
    }

    /// The threads pane is on screen: switched on, wide enough, with something in it.
    pub(super) fn threads_visible(&self) -> bool {
        self.show_threads && self.width >= WIDE && !self.threads.is_empty()
    }

    pub(super) fn select_last(&mut self) {
        self.selected_line = self.lines.len().checked_sub(1);
        self.follow_selection = true;
    }

    /// Scrolls `lines` up (positive) or down; the view stops following the selection. After
    /// `gg` the real top offset is only known once drawn: paging waits for it.
    pub(super) fn page(&mut self, lines: i32) {
        if self.scroll == usize::MAX {
            // Up from the top is nothing, and must not cancel a later PgDn: clamped here.
            self.pending_page = (self.pending_page + lines as isize).min(0);
        } else {
            self.scroll = self.scroll.saturating_add_signed(lines as isize);
        }
        self.follow_selection = false;
    }

    /// Normal mode (ADR 0015): vim keys over the chat and threads panes.
    pub(super) fn normal_key(&mut self, key: KeyEvent, armed: bool) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let pending_g = std::mem::take(&mut self.pending_g);
        match (self.focus, key.code) {
            (_, KeyCode::Char('i' | 'a')) => self.focus = Focus::Input,
            (_, KeyCode::Char('/' | ':')) => {
                self.focus = Focus::Input;
                // A half-typed message is put aside, so the command runs as a command.
                if !self.input.is_empty() && !self.input.starts_with('/') {
                    self.stashed_draft = Some(std::mem::take(&mut self.input));
                    self.push(
                        "roundtable",
                        "draft put aside: it comes back after the command".into(),
                        LineKind::Info,
                    );
                }
                if self.input.is_empty() {
                    self.input.push('/');
                }
            }
            (_, KeyCode::Char('?')) => return self.command("/help"),
            (_, KeyCode::Char('x')) => return self.cancel_all(),
            (_, KeyCode::Char('q')) if armed => return self.quit(),
            (_, KeyCode::Char('q')) => {
                self.show_threads = false;
                self.show_context = false;
                self.leave_hidden_pane();
                self.quit_armed = true;
                self.push("roundtable", "q again to quit".into(), LineKind::Info);
            }
            (_, KeyCode::Char('h')) if self.threads_visible() => {
                self.focus = Focus::Threads;
            }
            (_, KeyCode::Char('l')) => {
                self.focus = Focus::Chat;
                if self.selected_line.is_none() {
                    self.select_last();
                }
            }
            // shortcut: 10 lines like PgUp/PgDn, not a measured half page; App doesn't know
            // the pane's height. Pass it in if the jump feels wrong.
            (_, KeyCode::Char('d')) if ctrl => self.page(-10),
            (_, KeyCode::Char('u')) if ctrl => self.page(10),
            (Focus::Chat, KeyCode::Char('G')) => {
                self.scroll = 0;
                self.select_last();
                // The bottom of the thread, even when the last reply is taller than the pane:
                // not "show the selected reply's start".
                self.follow_selection = false;
            }
            (Focus::Chat, KeyCode::Char('g')) if pending_g => {
                self.scroll = usize::MAX;
                self.selected_line = (!self.lines.is_empty()).then_some(0);
                self.follow_selection = true;
            }
            (Focus::Threads, KeyCode::Char('G')) => {
                self.thread_pick = self.threads.len().saturating_sub(1);
            }
            (Focus::Threads, KeyCode::Char('g')) if pending_g => self.thread_pick = 0,
            (_, KeyCode::Char('g')) => self.pending_g = true,
            (_, KeyCode::Char('j')) => return self.pane_key(KeyCode::Down),
            (_, KeyCode::Char('k')) if !ctrl => return self.pane_key(KeyCode::Up),
            (_, KeyCode::Char('o')) => return self.pane_key(KeyCode::Enter),
            (Focus::Chat, KeyCode::Char('y')) => {
                if let Some(line) = self.selected_line.and_then(|i| self.lines.get(i)) {
                    return vec![Effect::Copy(line.text.clone())];
                }
            }
            (_, KeyCode::Up | KeyCode::Down | KeyCode::Enter) => return self.pane_key(key.code),
            _ => {}
        }
        vec![]
    }

    /// Up/Down/Enter while the chat or the threads pane has the focus.
    pub(super) fn pane_key(&mut self, code: KeyCode) -> Vec<Effect> {
        match (self.focus, code) {
            (Focus::Chat, KeyCode::Up | KeyCode::Down) => {
                let last = self.lines.len().checked_sub(1);
                self.selected_line = match (code, self.selected_line) {
                    (_, None) => last,
                    (KeyCode::Up, Some(i)) => Some(i.saturating_sub(1)),
                    (_, Some(i)) => last.map(|l| (i + 1).min(l)),
                };
                self.follow_selection = true;
                vec![]
            }
            (Focus::Chat, _) => {
                if let Some(line) = self.selected_line.and_then(|i| self.lines.get_mut(i))
                    && line.expandable()
                {
                    line.expanded = !line.expanded;
                }
                vec![]
            }
            (Focus::Threads, KeyCode::Up) => {
                self.thread_pick = self.thread_pick.saturating_sub(1);
                vec![]
            }
            (Focus::Threads, KeyCode::Down) => {
                self.thread_pick = (self.thread_pick + 1).min(self.threads.len().saturating_sub(1));
                vec![]
            }
            (Focus::Threads, _) => match self.threads.get(self.thread_pick) {
                Some(row) if !self.seats.iter().any(|s| s.busy) => {
                    self.focus = Focus::Input;
                    vec![Effect::Resume(Some(row.id.clone()))]
                }
                Some(_) => {
                    self.push(
                        "roundtable",
                        "replies are still running; Esc cancels them first".into(),
                        LineKind::Error,
                    );
                    vec![]
                }
                None => vec![],
            },
            (Focus::Input, _) => vec![],
        }
    }
}
