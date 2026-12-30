//! The loop's two halves that don't touch the terminal (ADR 0002): `inbound` cleans and
//! routes an event before the app sees it, `effect` runs one of the app's effects.

use super::*;

/// Writable turns refused in one batch (lock, marker or transcript), with why.
pub(super) type Refused = Vec<(String, String)>;

impl Runtime {
    /// What the app sees of `event`, or `None` when the loop handled it alone. Every
    /// participant's output, any model or CLI, is cleaned of every known key here.
    pub(super) fn inbound(
        &mut self,
        event: Event,
        app: &App,
        local: &mut VecDeque<Event>,
    ) -> Option<Event> {
        let event = match event {
            Event::RegistryFileChanged => Event::Registry(self.reload_registry(app)?),
            Event::AskIncoming { request, reply } => {
                // Only a live turn's own token may ask, as itself.
                if self.ask_tokens.get(&request.token) != Some(&request.caller) {
                    reply.answer(AskAnswer {
                        text: "blocked: not a running roundtable turn".into(),
                        refused: true,
                    });
                    return None;
                }
                // A target naming a known key never reaches the chat, the handoff or the
                // transcript's recipient list (redaction doesn't cover those): a placeholder
                // goes on, and `App::asked` refuses and records it like any unknown target.
                let to = if redact_text(request.to.clone(), &self.secrets) == request.to {
                    request.to
                } else {
                    "[redacted]".into()
                };
                // The caller's prompt is shown and sent on: any known key in it is hidden first.
                let prompt = redact_text(request.prompt, &self.secrets);
                let ask = self.next_ask;
                self.next_ask += 1;
                self.pending_asks.insert(ask, reply);
                // A retry of the same call in the same turn is the same ask: the token is one
                // per turn, the request id is the CLI's JSON-RPC id (ADR 0035, decision 11).
                let key = format!("{}#{}", request.token, request.request);
                Event::Asked {
                    ask,
                    caller: request.caller,
                    to,
                    prompt,
                    kind: if request.kind.is_empty() {
                        "ASK".into()
                    } else {
                        request.kind
                    },
                    request: if request.request.is_empty() {
                        String::new()
                    } else {
                        key
                    },
                }
            }
            Event::KeyResolved { reference, value } => {
                self.add_secret(value.0, reference);
                return None;
            }
            Event::WorktreesDone {
                ids,
                failed,
                report,
            } => {
                for id in &ids {
                    self.cleaning.remove(id);
                }
                // The file may have been refused for an id freed now: read again after this.
                if self.models_refused && ids.iter().any(|id| !failed.contains(id)) {
                    self.models_hash = None;
                    local.push_back(Event::RegistryFileChanged);
                }
                Event::WorktreesDone {
                    ids,
                    failed,
                    report: redact_text(report, &self.secrets),
                }
            }
            Event::Agent(id, output) => {
                let output = self.redact_output(&id, output, local)?;
                Event::Agent(id, output)
            }
            // A summary is participant output too: cleaned before the app sees it.
            Event::Compacted {
                id,
                key,
                upto,
                result,
                usage,
            } => {
                self.turns.remove(&TaskKey::Compaction(id.clone(), key));
                let clean = |text: String| {
                    let mut value = serde_json::Value::String(text);
                    transcript::redact(&mut value, &self.secrets);
                    value.as_str().unwrap_or_default().to_string()
                };
                let result = result.map(clean).map_err(|why| shown(why, &self.secrets));
                Event::Compacted {
                    id,
                    key,
                    upto,
                    result,
                    usage,
                }
            }
            // Roundtable's own reports (`/usage all` tables): redacted, never cut.
            Event::Report(text) => Event::Report(redact_text(text, &self.secrets)),
            // A test's answer is provider text: redacted, then cut like an error.
            Event::Tested(text) => Event::Tested(shown(text, &self.secrets)),
            // Model lists carry provider text too (`/model add`).
            Event::ModelList { wizard, result } => Event::ModelList {
                wizard,
                result: result
                    .map(|models| {
                        // A name holding a known key is dropped, not offered altered: picking
                        // it would save an id the provider never listed.
                        let keys = key_spellings(&self.secrets);
                        models
                            .into_iter()
                            .filter(|(name, _)| !keys.iter().any(|k| name.contains(k.as_str())))
                            .collect()
                    })
                    .map_err(|why| shown(why, &self.secrets)),
            },
            other => other,
        };
        if let Event::Agent(id, PEvent::Done(_)) = &event {
            self.turns.remove(&TaskKey::Turn(id.clone()));
            self.approvals.remove(id);
            // Its token dies with the turn: a late `ask` from it is refused.
            self.ask_tokens.retain(|_, caller| caller != id);
            if let Some(file) = self.ask_files.remove(id) {
                let _ = fs::remove_file(file);
            }
        }
        Some(event)
    }

    /// Runs one effect that needs no terminal; `run` keeps drawing, the clipboard, `/log`'s
    /// editor and quitting.
    pub(super) fn effect(
        &mut self,
        effect: Effect,
        app: &App,
        tx: &mpsc::Sender<Event>,
        local: &mut VecDeque<Event>,
        refused: &mut Refused,
    ) {
        match effect {
            Effect::AnswerApproval {
                id,
                request_id,
                allow,
                input,
                message,
            } => {
                let line = agent::approval_response(&request_id, allow, &input, &message);
                // Gone: the turn ended meanwhile; the app already expired the request.
                if let Some(answers) = self.approvals.get(&id) {
                    let _ = answers.send(line);
                }
            }
            effect @ Effect::StartTurn { .. } => self.start_turn(effect, tx, local, refused),
            Effect::StartChat {
                id,
                base_url,
                model,
                key_ref,
                system,
                summary,
                history,
                prompt,
                context_window,
                max_output,
                connect_timeout_s,
                idle_timeout_s,
            } => {
                // The key is resolved inside the turn, off this loop (the keychain may
                // block); it comes back as `KeyResolved` before any reply.
                let token = CancellationToken::new();
                self.turns.insert(TaskKey::Turn(id.clone()), token.clone());
                let chat = openai::Chat {
                    base_url,
                    model,
                    key_ref,
                    system,
                    summary,
                    history,
                    prompt,
                    context_window,
                    max_output,
                    connect_timeout: Duration::from_secs(connect_timeout_s),
                    idle_timeout: Duration::from_secs(idle_timeout_s),
                };
                tokio::spawn(openai::run(id, chat, tx.clone(), token));
            }
            Effect::ListModels {
                wizard,
                base_url,
                key_ref,
            } => {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let result = openai::list_models(&base_url, key_ref, &tx).await;
                    let _ = tx.send(Event::ModelList { wizard, result }).await;
                });
            }
            effect @ Effect::Compact { .. } => self.compact(effect, tx, local),
            Effect::CancelTurn(task) => {
                if let Some(token) = self.turns.get(&task) {
                    token.cancel();
                }
            }
            Effect::CancelTurns => self.cancel_all(),
            Effect::Answer { ask, text, refused } => {
                if let Some(reply) = self.pending_asks.remove(&ask) {
                    reply.answer(AskAnswer { text, refused });
                }
            }
            Effect::NewThread => {
                // The next message opens a new thread; native sessions start over.
                self.thread = None;
                self.viewing = None;
                self.sessions.clear();
            }
            Effect::Worktrees { clean, id } => self.worktrees(clean, id, tx),
            Effect::HandoffEntries => {
                let entries = match self.thread.as_ref().map(Thread::events) {
                    None => Err("nothing to hand off yet".to_string()),
                    Some(Err(err)) => Err(format!("{err:#}")),
                    Some(Ok(events)) => Ok(crate::log::entries(&events, utc_offset_at)),
                };
                local.push_back(Event::HandoffEntries(entries));
            }
            Effect::Usage(scope) => {
                let agents = app.cli_agents();
                let agents: Vec<&str> = agents.iter().map(String::as_str).collect();
                let limits = crate::domain::limits::report(
                    &agents,
                    &app.shown_limits(),
                    now_ms(),
                    utc_offset_at,
                );
                let usage = crate::app::usage_report(&scope, self.usage_totals(&scope));
                local.push_back(Event::Report(format!("{limits}\n{usage}")));
            }
            Effect::SaveLimits(limits) => {
                if let Err(err) = self.save_json("limits.json", &limits) {
                    tracing::warn!(%err, "saving limits.json failed");
                }
            }
            Effect::SaveRemoved(identities) => {
                if let Err(err) = self.save_json("removed.json", &identities) {
                    tracing::error!(%err, "saving removed.json failed");
                    local.push_back(Event::Notice(format!(
                        "removed.json not saved ({err}): after a restart, other threads may \
                         restore the removed model's grants"
                    )));
                }
            }
            Effect::Resume(which) => {
                let event = self.resume(which.as_deref());
                // The app restores none then; a later turn in another folder mustn't find one.
                if app.removed_is_unreadable() && matches!(event, Event::Resumed { .. }) {
                    self.sessions.clear();
                }
                local.push_back(event);
            }
            Effect::TestModel { id, target } => self.test_model(id, target, tx),
            Effect::ConfirmQuiet(marker) => {
                let result = self.confirm_quiet(&marker, local);
                local.push_back(result);
            }
            Effect::EditRegistry(edit) => match self.edit_registry(app, &edit) {
                // The file may carry hand edits the app hasn't applied yet (say, a
                // revoked writer): apply the whole written file, not just the command.
                Ok(text) => {
                    // Before the registry, while the app still has the entry.
                    if let FileEdit::Remove(id) = &edit {
                        local.push_back(Event::ModelRemoved(id.clone()));
                    }
                    local.push_back(Event::Registry(Registry::parse(&text).map(|registry| {
                        let checks = self.checks(&registry);
                        (registry, checks)
                    })));
                    // After the registry, so the test runs on the new entry.
                    if let FileEdit::Add(new) = edit {
                        local.push_back(Event::ModelAdded(new.id));
                    }
                }
                Err(err) => {
                    tracing::error!(%err, "editing models.toml failed");
                    local.push_back(Event::Notice(format!("models.toml: {err}")));
                }
            },
            Effect::Record {
                event,
                durable,
                link,
            } => self.record_effect(event, durable, link, local, refused),
            Effect::SaveSession {
                id,
                identity,
                session,
            } => {
                if let Err(err) = self.save_session(&id, &identity, session) {
                    tracing::error!(%err, "saving the session failed");
                    local.push_back(Event::Notice(format!("sessions: {err:#}")));
                }
            }
            // The terminal's own: handled by `run` before it gets here.
            Effect::Redraw | Effect::Copy(_) | Effect::OpenLog { .. } | Effect::Quit => {}
        }
    }

    pub(super) fn save_json(
        &self,
        name: &str,
        value: &impl serde::Serialize,
    ) -> std::io::Result<()> {
        let path = self.data_root.join(name);
        serde_json::to_vec_pretty(value)
            .map_err(std::io::Error::other)
            .and_then(|bytes| transcript::write_atomic(&path, &bytes))
    }

    fn start_turn(
        &mut self,
        effect: Effect,
        tx: &mpsc::Sender<Event>,
        local: &mut VecDeque<Event>,
        refused: &Refused,
    ) {
        let Effect::StartTurn {
            id,
            kind,
            cmd,
            model,
            prompt,
            session,
            writable,
            permission_mode,
            auto_review,
            ask_tool,
            note,
            identity,
            mirror,
            repos,
        } = effect
        else {
            return;
        };
        if writable && let Some((_, why)) = refused.iter().find(|(r, _)| *r == id) {
            // Fail closed (ADR 0012): an editable turn never starts without its
            // lock and its marker, or a crash during it would leave nothing.
            let why = format!("not started: {why}");
            local.push_back(Event::Agent(id.clone(), PEvent::Error(why)));
            local.push_back(Event::Agent(id, PEvent::Done(Outcome::Failed)));
            return;
        }
        let ask = if ask_tool {
            match self.ask_bridge(&id) {
                Ok(bridge) => Some(bridge),
                Err(err) => {
                    // Without its config file the turn just runs without `ask`, and
                    // without the note about it.
                    local.push_back(Event::Notice(format!("ask tool: {err:#}")));
                    local.push_back(Event::BriefFailed(id.clone()));
                    None
                }
            }
        } else {
            None
        };
        // Every CLI agent but the writer runs in its own mirror (ADR 0016),
        // inside git only; the sync runs in the turn's task, off this loop.
        let refuse = if !mirror {
            None
        } else if let Some(why) = &self.checkout_error {
            Some(format!("no mirror, git can't name the checkout: {why}"))
        } else if !self.in_git
            && !matches!(
                writer_lock::resolve(&self.cwd, &self.data_root),
                Ok(Checkout::Folder { .. })
            )
        {
            // Outside git at startup, but `git init` since: no running in it.
            Some("this folder is in a git checkout now: restart roundtable".into())
        } else if self.in_git && self.launch_sub.is_none() {
            Some("no mirror: the launch folder can't be placed in the checkout".into())
        } else if self.cleaning.contains(&id) {
            Some("its mirror is being removed (/worktrees clean); try again".into())
        } else {
            None
        };
        if let Some(why) = refuse {
            // Fail closed: never fall back to running in the checkout.
            local.push_back(Event::Agent(id.clone(), PEvent::Error(why)));
            local.push_back(Event::Agent(id, PEvent::Done(Outcome::Failed)));
            return;
        }
        // Outside git there are no mirrors: read-only turns run in the folder (ADR 0044).
        let mirror = (mirror && self.in_git).then(|| self.launch_sub.clone());
        let mirror = mirror.flatten();
        let cwd = match &mirror {
            Some(sub) => worktree::cwd(&self.data_root, &self.checkout, &id, sub),
            None => self.cwd.clone(),
        };
        // The app's session says whether to resume at all (it drops one the CLI
        // lost); which one is bound to the folder.
        let found = self
            .sessions
            .get(&session_key(&id, &identity, &cwd))
            .cloned();
        if session.is_some() && found.is_none() {
            local.push_back(Event::Notice(format!(
                "{id}: new session, it now runs in {}",
                cwd.display()
            )));
        }
        let session = session.and(found);
        let prompt = match &mirror {
            Some(_) => format!(
                "[roundtable: you are in a read-only mirror of `{}` at `{}`; give \
                 paths relative to the repo root]\n\n{prompt}",
                self.checkout.display(),
                worktree::cwd(&self.data_root, &self.checkout, &id, Path::new("")).display()
            ),
            None => prompt,
        };
        // A relative command path (`../tools/codex`) was checked from the launch
        // folder; from the mirror it would name another file.
        let cmd = if mirror.is_some() && cmd.contains('/') && Path::new(&cmd).is_relative() {
            self.cwd.join(&cmd).to_string_lossy().into_owned()
        } else {
            cmd
        };
        self.turn_cwd.insert(id.clone(), cwd.clone());
        let token = CancellationToken::new();
        self.turns.insert(TaskKey::Turn(id.clone()), token.clone());
        // The writer's Claude turns may ask for approvals (ADR 0018): their answers
        // go down this channel to the CLI's stdin.
        let answers = (writable && kind == agent::Kind::Claude).then(|| {
            let (answer_tx, answer_rx) = mpsc::unbounded_channel();
            self.approvals.insert(id.clone(), answer_tx);
            answer_rx
        });
        let agy = (kind == agent::Kind::Agy).then(|| agent::agy::Seat {
            repos,
            home: self.data_root.join("agy").join(&id),
            root: match &mirror {
                Some(_) => worktree::cwd(&self.data_root, &self.checkout, &id, Path::new("")),
                None => self.checkout.clone(),
            },
        });
        let turn = Turn {
            agy,
            cmd,
            prompt,
            session,
            cwd,
            outside_repo: self.outside_repo,
            model,
            writable,
            permission_mode,
            auto_review,
            // Only with a working bridge: no note about a tool it doesn't have.
            note: ask.as_ref().and(note),
            ask,
            mirror: mirror.is_some(),
            // Filled in just before the CLI starts (below), after any mirror sync.
            scrub_env: vec![],
        };
        // The writer runs with the owner's own setup (ADR 0018), whose provider may log in
        // with one of these variables: only read-only turns are scrubbed (SEC-001).
        let env_keys = (!writable).then(|| self.env_keys.clone());
        let tx = tx.clone();
        let (data, checkout) = (self.data_root.clone(), self.checkout.clone());
        // Only a mirror sync holds the quit barrier, and only while it syncs.
        let syncing = mirror.is_some().then(|| self.syncs.clone());
        let mut turn = turn;
        tokio::spawn(async move {
            if let Some(sub) = mirror {
                let who = id.clone();
                // A cancel kills the sync's git and stops its copying.
                let stop = Arc::new(AtomicBool::new(false));
                let watch = tokio::spawn({
                    let (stop, token) = (stop.clone(), token.clone());
                    async move {
                        token.cancelled().await;
                        stop.store(true, Ordering::Relaxed);
                    }
                });
                let synced = tokio::task::spawn_blocking(move || {
                    worktree::sync(&data, &checkout, &who, &sub, &stop)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                watch.abort();
                drop(syncing);
                if token.is_cancelled() {
                    let done = PEvent::Done(Outcome::Interrupted);
                    let _ = tx.send(Event::Agent(id, done)).await;
                    return;
                }
                // Fail closed: never fall back to running in the checkout.
                if let Err(why) = synced {
                    let why = format!("mirror sync failed: {why}");
                    let _ = tx.send(Event::Agent(id.clone(), PEvent::Error(why))).await;
                    let _ = tx
                        .send(Event::Agent(id, PEvent::Done(Outcome::Failed)))
                        .await;
                    return;
                }
            }
            // The list as it is now: a reload during the sync may have named another key.
            if let Some(keys) = env_keys {
                turn.scrub_env = keys
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
            }
            crate::infra::process::run(id, kind, turn, tx, token, answers).await;
        });
    }

    fn compact(&mut self, effect: Effect, tx: &mpsc::Sender<Event>, local: &mut VecDeque<Event>) {
        let Effect::Compact {
            id,
            key,
            base_url,
            model,
            key_ref,
            context_window,
            connect_timeout_s,
            idle_timeout_s,
            previous,
            exchanges,
            upto,
        } = effect
        else {
            return;
        };
        // The checkpoint names the last covered reply by thread and seq (ADR 0021).
        let seq = match upto {
            At::Seq(seq) => Some(seq),
            At::Key(key) => self.keys.get(&key).copied(),
        };
        let thread = self.thread.as_ref().map(|t| t.meta.id.clone());
        let (Some(thread), Some(seq)) = (thread, seq) else {
            local.push_back(Event::Compacted {
                id,
                key,
                upto: (String::new(), 0),
                result: Err("its history is not in this thread's transcript".into()),
                usage: (0, 0),
            });
            return;
        };
        let token = CancellationToken::new();
        self.turns
            .insert(TaskKey::Compaction(id.clone(), key), token.clone());
        let chat = openai::Chat {
            base_url,
            model,
            key_ref,
            system: String::new(),
            summary: None,
            history: Default::default(),
            prompt: String::new(),
            context_window,
            max_output: 0,
            connect_timeout: Duration::from_secs(connect_timeout_s),
            idle_timeout: Duration::from_secs(idle_timeout_s),
        };
        let tx = tx.clone();
        tokio::spawn(async move {
            let (result, usage) =
                openai::compact(id.clone(), chat, exchanges, previous, tx.clone(), token).await;
            let upto = (thread, seq);
            let _ = tx
                .send(Event::Compacted {
                    id,
                    key,
                    upto,
                    result,
                    usage,
                })
                .await;
        });
    }

    fn worktrees(&mut self, clean: bool, id: Option<String>, tx: &mpsc::Sender<Event>) {
        let found = worktree::list(&self.data_root, &self.checkout);
        let found: Vec<_> = found
            .into_iter()
            .filter(|(who, _)| id.as_ref().is_none_or(|id| id == who))
            .collect();
        let busy: Vec<String> = found
            .iter()
            .filter(|(who, _)| {
                clean
                    && (self.turns.contains_key(&TaskKey::Turn(who.clone()))
                        || self.cleaning.contains(who))
            })
            .map(|(who, _)| who.clone())
            .collect();
        // Reserved on this loop before any removal starts: a turn for one of
        // them now fails instead of syncing into a folder being deleted.
        let mut ids: Vec<String> = found
            .iter()
            .filter(|(who, _)| clean && !busy.contains(who))
            .map(|(who, _)| who.clone())
            .collect();
        // What can't be checked is not clean: said, and never freed or deleted.
        let mut failed = vec![];
        let mut lines = vec![];
        match worktree::unverified(&self.data_root, &self.checkout) {
            Ok(unverified) => {
                for (who, why) in unverified {
                    if id.as_ref().is_none_or(|id| *id == who) {
                        lines.push(format!("{who}: {why}"));
                        failed.push(who);
                    }
                }
            }
            Err(why) => {
                lines.push(why);
                failed.extend(id.clone());
            }
        }
        if clean {
            ids.extend(failed.iter().cloned());
        }
        // A named id with no mirror is clean already: reported, so the app frees it.
        if clean
            && let Some(id) = &id
            && found.is_empty()
            && failed.is_empty()
            && !self.cleaning.contains(id)
        {
            ids.push(id.clone());
        }
        self.cleaning.extend(ids.iter().cloned());
        let tx = tx.clone();
        // Removals hold the quit barrier too: the next roundtable must not
        // sync a mirror this one is still deleting.
        let removing = clean.then(|| self.syncs.clone());
        // Sizes and removals walk whole trees: off the loop.
        tokio::task::spawn_blocking(move || {
            for (who, record) in &found {
                if busy.contains(who) {
                    lines.push(format!("{who}: kept, its turn or a removal is running"));
                } else if clean {
                    lines.push(match worktree::remove(who, record) {
                        Ok(note) => format!("{who}: {note}"),
                        Err(err) => {
                            failed.push(who.clone());
                            format!("{who}: {err}")
                        }
                    });
                } else {
                    let mb = worktree::size(&record.mirror) as f64 / 1e6;
                    lines.push(format!("{who}: {mb:.1} MB  {}", record.mirror.display()));
                }
            }
            if lines.is_empty() {
                lines.push("no mirrors for this checkout".into());
            }
            let report = lines.join("\n");
            // Released before sending: a quitting loop waits on it and no longer
            // drains the channel.
            drop(removing);
            let _ = tx.blocking_send(Event::WorktreesDone {
                ids,
                failed,
                report,
            });
        });
    }

    fn test_model(&self, id: String, target: TestTarget, tx: &mpsc::Sender<Event>) {
        let tx = tx.clone();
        let (cwd, outside) = (self.cwd.clone(), self.outside_repo);
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let text = match target {
                TestTarget::Cli { kind, cmd, repos } => {
                    let check = tokio::task::spawn_blocking(move || {
                        let version = agent::preflight(kind, &cmd, &cwd, outside)?;
                        if kind == agent::Kind::Agy {
                            agent::agy::repo_allowed(&cwd, &repos)?;
                        }
                        Ok(version)
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                    match check {
                        Ok(version) => format!(
                            "{id}: {} ({} ms)",
                            kind.found(&version),
                            started.elapsed().as_millis()
                        ),
                        Err(why) => format!("{id}: unavailable: {why}"),
                    }
                }
                TestTarget::Http {
                    base_url,
                    model,
                    key_ref,
                } => match openai::ping(&base_url, &model, key_ref, &tx).await {
                    Ok(took) => format!("{id}: answered in {} ms", took.as_millis()),
                    Err(why) => format!("{id}: {why}"),
                },
            };
            let _ = tx.send(Event::Tested(text)).await;
        });
    }

    /// Writes one transcript line, taking the writer lock around writable deliveries
    /// (ADR 0012), and tells the app which waiting record reached disk or failed.
    fn record_effect(
        &mut self,
        mut event: NewEvent,
        durable: bool,
        link: Link,
        local: &mut VecDeque<Event>,
        refused: &mut Refused,
    ) {
        let writer = (event.kind == transcript::Kind::Delivery
            && event.payload["writable"] == true)
            .then(|| event.to.first().map(|p| p.id.clone()))
            .flatten();
        // Lock and marker first, then the delivery (ADR 0012); a refused turn is
        // recorded as refused, not sent.
        if let Some(id) = &writer
            && let Err(refusal) = self.begin_writer(id)
        {
            event.payload["status"] = "refused".into();
            event.payload["writable"] = false.into();
            event.payload["refused"] = refusal.to_string().into();
            if let Refusal::Unfinished(state) = &refusal {
                local.push_back(Event::LockEdits(marker_lock(state.clone())));
            }
            refused.push((id.clone(), refusal.to_string()));
        }
        // The writer's own reply closes its turn: clear the marker right after it
        // is recorded, so a queued edit in this same batch finds the lock free.
        let reply_of = (event.kind == transcript::Kind::Msg
            && event.payload["writable"] == true
            && self.writers.contains_key(&event.from.id))
        .then(|| event.from.id.clone());
        // A `/compact` checkpoint takes effect only once it is on disk (ADR 0021).
        let checkpoint = (event.payload["subkind"] == "compact").then_some(link.key);
        // A `/handoff` intent lets its summary or dispatch start only once on disk.
        let handoff = (event.kind == transcript::Kind::Status
            && event.payload.get("handoff").is_some())
        .then_some(link.key);
        // An accepted ask is acknowledged only once it is on disk (ADR 0035).
        let ask = (event.kind == transcript::Kind::Handoff
            && event.payload["type"] == "ASK"
            && event.payload["status"] != "blocked")
            .then_some(link.key);
        // A reply counts for its caller's dialogue only once on disk (ADR 0039).
        let reply = (event.kind == transcript::Kind::Handoff && event.payload["type"] == "REPLY")
            .then_some(link.key);
        let brief = (event.kind == transcript::Kind::Brief)
            .then(|| event.to.first().map(|p| p.id.clone()))
            .flatten();
        match self.record(event, durable, link) {
            Ok(()) => {
                if let Some(key) = checkpoint {
                    local.push_back(Event::CheckpointSaved(key));
                }
                if let Some(key) = ask {
                    local.push_back(Event::AskSaved(key));
                }
                if let Some(key) = reply {
                    local.push_back(Event::ReplySaved(key));
                }
                if let Some(key) = handoff {
                    local.push_back(Event::HandoffSaved(key));
                }
                if let Some(id) = reply_of
                    && let Err(err) = self.end_writer(&id)
                {
                    tracing::error!(%err, "ending the writer turn failed");
                    local.push_back(Event::Notice(format!("{err:#}")));
                }
            }
            Err(err) => {
                tracing::error!(%err, "transcript write failed");
                local.push_back(Event::Notice(format!("transcript: {err:#}")));
                if let Some(key) = ask {
                    local.push_back(Event::AskFailed(key));
                }
                if let Some(key) = reply {
                    local.push_back(Event::ReplyFailed(key));
                }
                if let Some(id) = brief {
                    local.push_back(Event::BriefFailed(id));
                }
                if let Some(key) = handoff {
                    local.push_back(Event::HandoffFailed(key));
                }
                if let Some(id) = reply_of {
                    // The reply isn't on disk: keep the marker (fail closed),
                    // only let the lock go.
                    self.writers.remove(&id);
                }
                if let Some(id) = writer
                    && !refused.iter().any(|(r, _)| *r == id)
                {
                    if let Err(err) = self.end_writer(&id) {
                        local.push_back(Event::Notice(format!("{err:#}")));
                    }
                    refused.push((id, "the transcript could not be written".into()));
                }
            }
        }
    }
}
