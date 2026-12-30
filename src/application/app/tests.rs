use super::*;
use crate::registry::DEFAULT_FILE;

fn key(code: KeyCode, mods: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, mods))
}

fn type_line(app: &mut App, text: &str) -> Vec<Effect> {
    for c in text.chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.update(key(KeyCode::Enter, KeyModifiers::NONE))
}

fn started(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::StartTurn { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn last_text(app: &App) -> &str {
    &app.lines.last().unwrap().text
}

fn agent(id: &str, event: PEvent) -> Event {
    Event::Agent(id.into(), event)
}

fn reload(app: &mut App, text: &str) -> Vec<Effect> {
    let registry = Registry::parse(text).unwrap();
    let checks = registry
        .participants
        .iter()
        .map(|p| (p.id.clone(), Ok("v".into())))
        .collect();
    app.update(Event::Registry(Ok((registry, checks))))
}

#[test]
fn ctrl_c_twice_or_ctrl_d_on_empty_input_quits() {
    let ctrl_c = || key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mut app = App::default();
    assert!(app.update(ctrl_c()).is_empty(), "first Ctrl-C only arms");
    assert_eq!(app.update(ctrl_c()), [Effect::Quit]);

    let mut app = App::default();
    app.update(ctrl_c());
    app.update(key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(app.update(ctrl_c()).is_empty(), "any other key disarms");

    let ctrl_d = || key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let mut app = App::default();
    assert_eq!(app.update(ctrl_d()), [Effect::Quit]);
    let mut app = App::default();
    app.update(key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(
        app.update(ctrl_d()).is_empty(),
        "Ctrl-D never discards typed text"
    );
}

#[test]
fn draws_once_per_change_at_most_once_per_tick() {
    let mut app = App::default();
    assert_eq!(
        app.update(Event::Tick),
        [Effect::Redraw],
        "first tick draws"
    );
    assert!(app.update(Event::Tick).is_empty(), "nothing changed");
    app.update(Event::Clock);
    assert_eq!(
        app.update(Event::Tick),
        [Effect::Redraw],
        "a clock change redraws"
    );
    app.update(Event::Resize(120));
    app.update(Event::Resize(120));
    assert_eq!(
        app.update(Event::Tick),
        [Effect::Redraw],
        "two changes, one draw"
    );
    assert!(app.update(Event::Tick).is_empty());
}

#[test]
fn quits_when_input_closes() {
    let mut app = App::default();
    assert_eq!(app.update(Event::InputClosed("eof".into())), [Effect::Quit]);
}

#[test]
fn routes_by_mention_with_the_registry_default() {
    assert_eq!(
        started(&type_line(&mut App::default(), "hello")),
        ["claude"]
    );
    assert_eq!(
        started(&type_line(&mut App::default(), "@codex review")),
        ["codex"]
    );
    assert_eq!(
        started(&type_line(&mut App::default(), "@all hi")),
        ["claude", "codex"]
    );
    assert_eq!(
        started(&type_line(&mut App::default(), "@codex @claude @codex hi")),
        ["codex", "claude"],
        "each recipient once, in mention order"
    );
}

#[test]
fn mentions_ignore_case_and_a_display_name_points_to_the_id() {
    let mut app = App::default();
    reload(
        &mut app,
        &DEFAULT_FILE.replacen(
            "id = \"codex\"",
            "id = \"codex\"\nname = \"Big Reviewer\"",
            1,
        ),
    );
    assert_eq!(started(&type_line(&mut app, "@Codex review")), ["codex"]);
    app.input.clear();
    // Routing takes the id, never the name (ADR 0030): the name only says which id it is.
    assert!(type_line(&mut app, "@Big Reviewer hi").is_empty());
    assert_eq!(
        last_text(&app),
        "no one called @Big: Big Reviewer is @codex"
    );
    app.input.clear();
    // Tab completes a name with a space to the id it routes by.
    for c in "@big rev".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.input, "@codex ");
    app.input.clear();
    assert!(
        type_line(&mut app, "@ALL hi").is_empty(),
        "broadcasts stay exact"
    );
    app.input.clear();
    // `@Codex` is `codex` by case, but these words are another's name: the user picks.
    reload(
        &mut app,
        &DEFAULT_FILE.replacen(
            "id = \"claude\"",
            "id = \"claude\"\nname = \"Codex Reviewer\"",
            1,
        ),
    );
    assert!(type_line(&mut app, "@Codex Reviewer check this").is_empty());
    assert_eq!(
        last_text(&app),
        "@Codex is unclear: @codex or Codex Reviewer (@claude)"
    );
    app.input.clear();
    // An id as written always routes, whatever names start with it (ADR 0030).
    let (to, prompt, _) = app.route("@codex reviewer check this").unwrap();
    assert_eq!(
        (to, prompt.as_str()),
        (vec!["codex".to_string()], "reviewer check this")
    );
}

#[test]
fn bad_input_is_kept_and_explained() {
    let mut app = App::default();
    assert!(type_line(&mut app, "@gemini hi").is_empty());
    assert_eq!(app.input, "@gemini hi");
    assert_eq!(last_text(&app), "no one called @gemini");
    app.input.clear();
    assert!(type_line(&mut app, "@codex   ").is_empty());
    assert_eq!(last_text(&app), "nothing to send");
}

#[test]
fn unavailable_agents_get_no_turn() {
    let registry = Registry::parse(DEFAULT_FILE).unwrap();
    let checks = Checks::from([
        ("claude".into(), Ok("v".into())),
        ("codex".into(), Err("not inside a git repo".into())),
    ]);
    let mut app = App::new(registry, checks);
    assert!(started(&type_line(&mut app, "@codex hi")).is_empty());
    assert_eq!(
        last_text(&app),
        "codex is unavailable: not inside a git repo"
    );
    assert_eq!(
        started(&type_line(&mut app, "@all hi")),
        ["claude"],
        "@all means everyone available"
    );
}

#[test]
fn a_turn_streams_records_and_resumes_its_session() {
    let mut app = App::default();
    type_line(&mut app, "ping");
    let identity = app.registry.get("claude").unwrap().identity.clone();
    assert_eq!(
        app.update(agent("claude", PEvent::Session("S1".into()))),
        [Effect::SaveSession {
            id: "claude".into(),
            identity: identity.clone(),
            session: "S1".into()
        }]
    );
    app.update(agent("claude", PEvent::TextDelta("po".into())));
    app.update(agent("claude", PEvent::TextDelta("ng".into())));
    app.update(agent(
        "claude",
        PEvent::Usage {
            input: 10,
            output: 2,
            cost_usd: Some(0.01),
            estimated: false,
        },
    ));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    let reply = app.lines.last().unwrap();
    assert_eq!(
        (reply.text.as_str(), reply.kind),
        ("pong", LineKind::Reply(Outcome::Complete))
    );
    match &effects[..] {
        [
            Effect::Record {
                event,
                durable: true,
                ..
            },
        ] => {
            assert_eq!(event.payload["text"], "pong");
            assert_eq!((event.tokens_in, event.tokens_out), (Some(10), Some(2)));
            assert_eq!(event.from.identity.as_deref(), Some(identity.as_str()));
        }
        other => panic!("{other:?}"),
    }
    let effects = type_line(&mut app, "again");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { session: Some(s), .. } if s == "S1"))
    );
}

#[test]
fn a_busy_agent_queues_and_esc_cancels_everything() {
    let mut app = App::default();
    type_line(&mut app, "first");
    assert!(started(&type_line(&mut app, "second")).is_empty());
    assert_eq!(last_text(&app), "queued for claude");
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        started(&effects),
        ["claude"],
        "the queue drains when the turn ends"
    );

    type_line(&mut app, "third");
    let effects = app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(effects.last(), Some(&Effect::CancelTurns));
    assert_eq!(deliveries(&effects), [pair("cancelled", "claude")]);
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    assert!(started(&effects).is_empty(), "Esc also clears the queue");
}

#[test]
fn tool_lines_go_above_the_reply_they_belong_to() {
    let mut app = App::default();
    type_line(&mut app, "@all go");
    app.update(agent("claude", PEvent::Tool("Read".into())));
    app.update(agent("codex", PEvent::Tool("ls".into())));
    app.update(agent("codex", PEvent::Message("done".into())));
    app.update(agent("claude", PEvent::TextDelta("hi".into())));
    let shown: Vec<(&str, &str)> = app
        .lines
        .iter()
        .map(|l| (l.who.as_str(), l.text.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("you → claude, codex (claude may edit)", "go"),
            ("  claude", "Read"),
            ("  claude", "hi"),
            ("  codex", "ls"),
            ("  codex", "done")
        ]
    );
}

#[test]
fn disabling_cancels_the_running_turn_and_the_queue() {
    let mut app = App::default();
    type_line(&mut app, "@codex one");
    type_line(&mut app, "@codex two");
    let effects = type_line(&mut app, "/model disable codex");
    assert!(effects.contains(&Effect::CancelTurn(TaskKey::Turn("codex".into()))));
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Enabled {
        id: "codex".into(),
        enabled: false
    })));
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Interrupted)));
    assert!(started(&effects).is_empty(), "the queued message is gone");
    assert!(started(&type_line(&mut app, "@codex hi")).is_empty());
    assert_eq!(last_text(&app), "`codex` is disabled");
    assert_eq!(started(&type_line(&mut app, "@all hi")), ["claude"]);

    type_line(&mut app, "/model enable codex");
    assert_eq!(started(&type_line(&mut app, "@codex back")), ["codex"]);
}

#[test]
fn everyone_is_the_default_after_model_use_all() {
    let mut app = App::default();
    let effects = type_line(&mut app, "/model use all");
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Default("all".into()))));
    let effects = type_line(&mut app, "hi");
    assert_eq!(started(&effects), ["claude", "codex"]);
    // ADR 0017: the writer may edit from the default broadcast, nobody else.
    assert_eq!(
        writable(&effects),
        [("claude".into(), true), ("codex".into(), false)]
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.who == "you → claude, codex (claude may edit)")
    );
    // Naming the writer alone still lets it edit (a fresh table: claude is busy above).
    let mut app = App::default();
    type_line(&mut app, "/model use all");
    let effects = type_line(&mut app, "@claude fix it");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { id, writable: true, .. } if id == "claude")),
        "{effects:?}"
    );
}

#[test]
fn the_default_cannot_be_disabled_until_another_is_used() {
    let mut app = App::default();
    assert!(type_line(&mut app, "/model disable claude").is_empty());
    assert_eq!(
        last_text(&app),
        "`claude` is the default: /model use another first"
    );
    let effects = type_line(&mut app, "/model use codex");
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Default("codex".into()))));
    assert_eq!(started(&type_line(&mut app, "no mention")), ["codex"]);
    assert!(!type_line(&mut app, "/model disable claude").is_empty());
}

#[test]
fn file_edits_apply_as_a_diff() {
    let mut app = App::default();
    type_line(&mut app, "@claude long task");
    // claude switches model (new identity), codex is renamed codex2.
    let text = DEFAULT_FILE
        .replace("# model = \"claude-opus-5-5\"", "model = \"other\"")
        .replace("id = \"codex\"", "id = \"codex2\"")
        .replace("claude = [\"codex\"], codex = []", "claude = [\"codex2\"]");
    let effects = reload(&mut app, &text);
    assert!(
        effects.contains(&Effect::CancelTurn(TaskKey::Turn("claude".into()))),
        "{effects:?}"
    );
    let notes: Vec<&str> = app.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(notes.contains(&"codex2 joined"), "{notes:?}");
    assert!(notes.contains(&"codex left"));
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("claude now points to a new destination"))
    );
    assert!(started(&type_line(&mut app, "@codex hi")).is_empty());
    assert_eq!(last_text(&app), "no one called @codex");
    app.input.clear(); // a refused line stays in the input for fixing
    assert_eq!(started(&type_line(&mut app, "@codex2 hi")), ["codex2"]);
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    let effects = type_line(&mut app, "@claude again");
    assert!(
        effects.iter().any(|e| matches!(e,
                Effect::StartTurn { session: None, model: Some(m), .. } if m == "other")),
        "a new identity starts a new session with the new model"
    );
}

fn writable(effects: &[Effect]) -> Vec<(String, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::StartTurn { id, writable, .. } => Some((id.clone(), *writable)),
            _ => None,
        })
        .collect()
}

fn payload_writable(effects: &[Effect], kind: transcript::Kind) -> Option<bool> {
    effects.iter().find_map(|e| match e {
        Effect::Record { event, .. } if event.kind == kind => event.payload["writable"].as_bool(),
        _ => None,
    })
}

#[test]
fn only_the_writer_edits() {
    let mut app = App::default();
    let effects = type_line(&mut app, "fix the bug");
    assert_eq!(writable(&effects), [("claude".into(), true)]);
    assert_eq!(
        payload_writable(&effects, transcript::Kind::Delivery),
        Some(true),
        "the delivery is the writer marker"
    );
    assert!(app.lines.iter().any(|l| l.who == "you → claude (may edit)"));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        payload_writable(&effects, transcript::Kind::Msg),
        Some(true),
        "the reply closes the marker"
    );

    // ADR 0017: the writer edits whenever a message reaches it; nobody else ever does.
    for line in ["@all fix", "@claude @codex fix"] {
        let mut app = App::default();
        let effects = type_line(&mut app, line);
        assert_eq!(
            writable(&effects),
            [("claude".into(), true), ("codex".into(), false)],
            "{line}"
        );
    }
    for line in ["@codex fix", "@all? fix"] {
        let mut app = App::default();
        let effects = type_line(&mut app, line);
        assert!(writable(&effects).iter().all(|(_, w)| !w), "{line}");
    }
}

#[test]
fn locked_edits_run_read_only_until_quiet() {
    let mut app = App::default();
    app.lock_edits(EditLock::Crashed {
        text: "{marker}".into(),
        key: "k1".into(),
    });
    assert!(last_text(&app).starts_with("edits are locked"));
    let effects = type_line(&mut app, "fix");
    assert_eq!(writable(&effects), [("claude".into(), false)]);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text == "read-only: edits are locked until /quiet")
    );
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));

    assert_eq!(
        type_line(&mut app, "/quiet"),
        [Effect::ConfirmQuiet("k1".into())]
    );
    // Not unlocked until the removal is confirmed on disk.
    assert_eq!(
        writable(&type_line(&mut app, "fix")),
        [("claude".into(), false)]
    );
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    app.update(Event::QuietDone(Err("disk full".into())));
    assert_eq!(last_text(&app), "edits are still locked: disk full");
    // The marker changed meanwhile: the new one must be confirmed instead.
    app.update(Event::LockEdits(EditLock::Crashed {
        text: "{other}".into(),
        key: "k2".into(),
    }));
    assert_eq!(
        type_line(&mut app, "/quiet"),
        [Effect::ConfirmQuiet("k2".into())]
    );
    app.update(Event::QuietDone(Ok(())));
    assert_eq!(last_text(&app), "edits unlocked");
    assert_eq!(
        writable(&type_line(&mut app, "fix")),
        [("claude".into(), true)]
    );
    assert!(
        type_line(&mut app, "/quiet").is_empty(),
        "nothing left to unlock"
    );
}

#[test]
fn two_writable_turns_never_overlap() {
    let mut app = App::default();
    type_line(&mut app, "claude edits");
    // The writer becomes codex while claude is still editing.
    reload(
        &mut app,
        &DEFAULT_FILE.replace("writer = \"claude\"", "writer = \"codex\""),
    );
    let effects = type_line(&mut app, "@codex edit too");
    assert!(
        writable(&effects).is_empty(),
        "codex waits instead of overlapping"
    );
    assert_eq!(
        last_text(&app),
        "codex: waiting, another writer is still editing"
    );
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        writable(&effects),
        [("codex".into(), true)],
        "the waiting writer starts, still writable"
    );
}

/// Claude is editing; then the writer becomes `new` and `@new edit` waits.
fn waiting_edit(new: &str, extra: &str) -> App {
    let file = format!("{DEFAULT_FILE}{extra}");
    let mut app = App::default();
    reload(&mut app, &file);
    type_line(&mut app, "claude edits");
    reload(
        &mut app,
        &file.replace("writer = \"claude\"", &format!("writer = \"{new}\"")),
    );
    assert!(started(&type_line(&mut app, &format!("@{new} edit"))).is_empty());
    app
}

#[test]
fn esc_and_quit_discard_a_waiting_edit() {
    let mut app = waiting_edit("codex", "");
    let effects = app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(effects.last(), Some(&Effect::CancelTurns));
    assert_eq!(deliveries(&effects), [pair("cancelled", "codex")]);
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    assert!(started(&effects).is_empty(), "Esc dropped the waiting edit");

    let mut app = waiting_edit("codex", "");
    app.update(key(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    assert!(
        started(&effects).is_empty(),
        "nothing starts while quitting"
    );
}

/// The delivery records of `effects` as (status, recipient).
fn deliveries(effects: &[Effect]) -> Vec<(String, String)> {
    records(effects)
        .into_iter()
        .filter(|r| r.kind == transcript::Kind::Delivery)
        .map(|r| {
            let status = r.payload["status"].as_str().unwrap_or("").to_string();
            (status, r.to[0].id.clone())
        })
        .collect()
}

fn pair(status: &str, to: &str) -> (String, String) {
    (status.into(), to.into())
}

#[test]
fn a_queued_message_that_never_runs_is_recorded_queued_then_cancelled() {
    type Leave = fn(&mut App) -> Vec<Effect>;
    let ways: [(&str, Leave); 6] = [
        ("Esc", |a| a.update(key(KeyCode::Esc, KeyModifiers::NONE))),
        ("x", |a| {
            a.focus = Focus::Chat;
            a.update(key(KeyCode::Char('x'), KeyModifiers::NONE))
        }),
        ("quit", |a| type_line(a, "/exit")),
        ("disabled", |a| {
            reload(
                a,
                &DEFAULT_FILE.replace(
                    "role = \"reviewer\"\nenabled = true",
                    "role = \"reviewer\"\nenabled = false",
                ),
            )
        }),
        ("repointed", |a| {
            reload(
                a,
                &DEFAULT_FILE.replace("cmd = \"codex\"\n", "cmd = \"codex\"\nmodel = \"other\"\n"),
            )
        }),
        ("removed", |a| {
            let without = crate::registry::remove_model(DEFAULT_FILE, "codex")
                .unwrap()
                .replace("claude = [\"codex\"], codex = []", "claude = []");
            reload(a, &without)
        }),
    ];
    for (what, leave) in ways {
        let mut a = App::default();
        reload(&mut a, DEFAULT_FILE);
        type_line(&mut a, "@codex first");
        let mut effects = type_line(&mut a, "@codex second");
        let identity = a.registry.get("codex").unwrap().identity.clone();
        effects.extend(leave(&mut a));
        assert_eq!(
            deliveries(&effects),
            [pair("queued", "codex"), pair("cancelled", "codex")],
            "{what}"
        );
        // Both hang off the message, and name the destination it waited for.
        let message = links(&effects)
            .into_iter()
            .find(|(kind, _)| *kind == transcript::Kind::Msg)
            .unwrap()
            .1;
        for (kind, link) in links(&effects) {
            if kind == transcript::Kind::Delivery {
                assert_eq!(
                    (link.turn, link.parent),
                    (message.key, message.key),
                    "{what}"
                );
            }
        }
        for r in records(&effects) {
            if r.kind == transcript::Kind::Delivery {
                assert_eq!(
                    r.to[0].identity.as_deref(),
                    Some(identity.as_str()),
                    "{what}"
                );
                assert!(
                    r.payload.get("writable").is_none(),
                    "{what}: no writer marker"
                );
            }
        }
        let late = a.update(agent("codex", PEvent::Done(Outcome::Interrupted)));
        assert!(deliveries(&late).is_empty(), "{what}: recorded once");
    }
}

#[test]
fn a_queued_message_that_runs_is_recorded_queued_then_sent() {
    let mut a = App::default();
    type_line(&mut a, "@codex first");
    let mut effects = type_line(&mut a, "@codex second");
    effects.extend(a.update(agent("codex", PEvent::Done(Outcome::Complete))));
    assert_eq!(
        deliveries(&effects),
        [pair("queued", "codex"), pair("sent", "codex")]
    );
    let esc = a.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        deliveries(&esc).is_empty(),
        "a running one is not cancelled"
    );
}

#[test]
fn a_message_sent_while_quitting_is_refused_not_queued() {
    let mut a = App::default();
    type_line(&mut a, "@codex first");
    type_line(&mut a, "/exit");
    for late in ["@codex second", "@claude hi", "/model add"] {
        assert!(type_line(&mut a, late).is_empty(), "{late}");
        assert!(last_text(&a).contains("quitting"), "{late}");
    }
}

#[test]
fn a_held_writer_message_is_recorded_queued_then_cancelled() {
    let mut a = App::default();
    type_line(&mut a, "go");
    reload(
        &mut a,
        &DEFAULT_FILE.replace("writer = \"claude\"", "writer = \"codex\""),
    );
    let mut effects = type_line(&mut a, "@codex edit");
    assert!(a.seat_mut("codex").unwrap().held);
    effects.extend(a.update(key(KeyCode::Esc, KeyModifiers::NONE)));
    assert_eq!(
        deliveries(&effects),
        [pair("queued", "codex"), pair("cancelled", "codex")]
    );
}

/// A handoff's turn is not a user message: its intent line is what gets settled.
#[test]
fn a_queued_handoff_turn_records_no_user_delivery() {
    let mut a = App::default();
    type_line(&mut a, "/handoff codex");
    type_line(&mut a, "@claude something else");
    let entries = vec![entry(&a, "user", &["claude"], "hi")];
    let effects = a.update(Event::HandoffEntries(Ok(entries)));
    let mut effects = saved(&mut a, effects);
    effects.extend(a.update(key(KeyCode::Esc, KeyModifiers::NONE)));
    assert!(deliveries(&effects).is_empty());
}

#[test]
fn resume_and_log_read_queued_and_cancelled_deliveries() {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    let mut history = past_thread(&a);
    let mut message = history[0].clone();
    message.seq = 10;
    message.payload = json!({"text": "never ran"});
    history.push(message);
    for (seq, status) in [(11, "queued"), (12, "cancelled"), (13, "blocked")] {
        let mut line = history[1].clone();
        line.seq = seq;
        (line.turn, line.parent) = (Some(10), Some(10));
        line.payload = json!({ "status": status });
        history.push(line);
    }
    let entries = crate::log::entries(&history, |_| 0);
    let unsent = entries
        .iter()
        .find(|e| e.text.contains("never ran"))
        .unwrap();
    assert!(unsent.to.is_empty(), "it reached no one");
    a.resume("past".into(), &history, &BTreeMap::new(), None);
    assert!(a.lines.iter().any(|l| l.text == "never ran"));
    let chat = chats(&type_line(&mut a, "@llama next"));
    assert_eq!(chat[0].1, [("q1".to_string(), "a1".to_string())]);
}

/// The `status` records' texts.
fn statuses(effects: &[Effect]) -> Vec<String> {
    records(effects)
        .into_iter()
        .filter(|r| r.kind == transcript::Kind::Status)
        .filter_map(|r| r.payload["registry"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn a_changed_policy_is_logged() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let effects = reload(
        &mut a,
        &DEFAULT_FILE.replace("allow = { claude = [\"codex\"]", "allow = { claude = []"),
    );
    assert!(!a.may_ask("claude"));
    assert_eq!(statuses(&effects), ["claude may now ask no one"]);

    for (from, to, note) in [
        (
            "[talk]\nenabled = true",
            "[talk]\nenabled = false",
            "talk between models is off",
        ),
        (
            "[talk]\n",
            "[talk]\nmax_depth = 2\n",
            "talk limits: queue_max 100, max_depth 2",
        ),
        (
            "default = \"claude\"",
            "default = \"codex\"",
            "default is now codex",
        ),
        (
            "writer = \"claude\"",
            "writer = \"codex\"",
            "writer is now codex",
        ),
        ("editor = \"nvim\"", "editor = \"vi\"", "editor changed"),
        (
            "role = \"lead\"",
            "role = \"boss\"",
            "claude settings changed",
        ),
    ] {
        let mut a = App::default();
        reload(&mut a, DEFAULT_FILE);
        let file = DEFAULT_FILE.replace(from, to);
        assert_eq!(statuses(&reload(&mut a, &file)), [note]);
        assert!(
            statuses(&reload(&mut a, &file)).is_empty(),
            "no change: {note}"
        );
    }
}

#[test]
fn an_inactive_selector_and_an_emptied_allow_entry_are_logged_as_such() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let default = |to: &str| DEFAULT_FILE.replace("default = \"claude\"\n", to);
    let inactive = "default is now set to a missing or disabled model";
    for (file, note) in [
        (default("default = \"gone\"\n"), inactive),
        (default(""), "default is now not set"),
        (default("default = \"gone\"\n"), inactive),
        (default("default = \"other\"\n"), inactive),
        (DEFAULT_FILE.into(), "default is now claude"),
        (
            DEFAULT_FILE.replace(", codex = []", ""),
            "codex is no longer listed in talk's allow",
        ),
        (DEFAULT_FILE.into(), "codex may now ask no one"),
    ] {
        assert_eq!(statuses(&reload(&mut a, &file)), [note]);
    }
}

#[test]
fn a_status_record_names_no_key_or_url() {
    let mut a = App::default();
    let before = format!("{DEFAULT_FILE}{LLAMA}");
    reload(&mut a, &before);
    let after = before
        .replace("env:LLAMA_KEY", "env:OTHER_KEY")
        .replace("localhost:11434/v1", "localhost:9999/private-path");
    let notes = statuses(&reload(&mut a, &after)).join("\n");
    assert!(notes.contains("llama"), "{notes}");
    for secret in ["OTHER_KEY", "LLAMA_KEY", "private-path", "9999"] {
        assert!(!notes.contains(secret), "{notes}");
    }
}

/// A command records its change once; the file it wrote adds nothing.
#[test]
fn a_talk_command_is_not_logged_again_by_its_own_write() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let effects = type_line(&mut a, "/talk deny claude->codex");
    assert_eq!(statuses(&effects), ["claude may no longer ask codex"]);
    let written = crate::registry::set_allow(DEFAULT_FILE, "claude", &[]).unwrap();
    assert!(statuses(&reload(&mut a, &written)).is_empty());
}

#[test]
fn every_waiting_seat_gets_its_turn() {
    let third = "\n[[model]]\nid = \"claude2\"\nkind = \"cli\"\ncmd = \"claude\"\n";
    let mut app = waiting_edit("codex", third);
    // The writer moves on again to claude2, which also asks to edit.
    let file =
        format!("{DEFAULT_FILE}{third}").replace("writer = \"claude\"", "writer = \"claude2\"");
    reload(&mut app, &file);
    assert!(started(&type_line(&mut app, "@claude2 edit")).is_empty());
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        writable(&effects),
        [("codex".into(), false), ("claude2".into(), true)],
        "codex is no longer the writer; claude2 edits"
    );
}

#[test]
fn a_waiting_edit_keeps_its_place_in_line() {
    let mut app = waiting_edit("codex", "");
    let effects = type_line(&mut app, "@all status?");
    assert!(
        started(&effects).is_empty(),
        "both seats are occupied: claude busy, codex held"
    );
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    let order: Vec<_> = writable(&effects);
    assert_eq!(
        order,
        [("claude".into(), false), ("codex".into(), true)],
        "codex runs its edit first; its @all reply waits behind it"
    );
}

#[test]
fn a_broadcast_lets_the_writer_edit_unless_asked_not_to() {
    let registry = Registry::parse(DEFAULT_FILE).unwrap();
    let checks = Checks::from([
        ("claude".into(), Ok("v".into())),
        ("codex".into(), Err("unavailable".into())),
    ]);
    let mut app = App::new(registry, checks);
    assert_eq!(
        writable(&type_line(&mut app, "@all fix this")),
        [("claude".into(), true)]
    );
    let mut app = App::default();
    assert_eq!(
        writable(&type_line(&mut app, "@claude @claude fix")),
        [("claude".into(), true)],
        "the same one named twice is still the writer"
    );
    let mut app = App::default();
    assert_eq!(
        writable(&type_line(&mut app, "@all? just discuss")),
        [("claude".into(), false), ("codex".into(), false)],
        "@all? keeps everyone read-only"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.who == "you → claude, codex (read-only)")
    );
}

#[test]
fn git_problems_lock_without_quiet() {
    let mut app = App::default();
    app.lock_edits(EditLock::Unknown("GIT_DIR is set".into()));
    assert_eq!(
        writable(&type_line(&mut app, "fix")),
        [("claude".into(), false)]
    );
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(type_line(&mut app, "/quiet").is_empty());
    assert!(last_text(&app).starts_with("/quiet can't help"));
}

#[test]
fn a_queued_edit_is_rechecked_when_it_starts() {
    let mut app = App::default();
    type_line(&mut app, "first");
    type_line(&mut app, "second, queued");
    reload(&mut app, &DEFAULT_FILE.replace("writer = \"claude\"", ""));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        writable(&effects),
        [("claude".into(), false)],
        "the writer was removed while it waited"
    );
}

#[test]
fn a_late_session_stays_with_the_destination_it_came_from() {
    let mut app = App::default();
    type_line(&mut app, "@claude long task");
    let old = app.registry.get("claude").unwrap().identity.clone();
    reload(
        &mut app,
        &DEFAULT_FILE.replace("# model = \"claude-opus-5-5\"", "model = \"other\""),
    );
    // The old turn reports its session after the switch.
    let effects = app.update(agent("claude", PEvent::Session("OLD".into())));
    assert_eq!(
        effects,
        [Effect::SaveSession {
            id: "claude".into(),
            identity: old,
            session: "OLD".into()
        }]
    );
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    let effects = type_line(&mut app, "@claude again");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { session: None, .. })),
        "the new destination does not resume the old session"
    );
}

#[test]
fn a_participant_that_leaves_and_returns_starts_fresh() {
    let mut app = App::default();
    type_line(&mut app, "@codex hi");
    app.update(agent("codex", PEvent::Session("S".into())));
    app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    let without = DEFAULT_FILE
        .replace("id = \"codex\"", "id = \"gone\"")
        .replace("codex = []", "gone = []")
        .replace("claude = [\"codex\"]", "claude = [\"gone\"]");
    reload(&mut app, &without);
    let effects = reload(&mut app, DEFAULT_FILE);
    write_tokens(&mut app, DEFAULT_FILE.into(), &effects);
    let effects = type_line(&mut app, "@codex back");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { session: None, .. }))
    );
}

#[test]
fn an_invalid_file_changes_nothing() {
    let mut app = App::default();
    app.update(Event::Registry(Err("line 3: oops".into())));
    assert!(last_text(&app).starts_with("models.toml not applied"));
    assert_eq!(started(&type_line(&mut app, "@codex hi")), ["codex"]);
}

fn entry(app: &App, from: &str, to: &[&str], text: &str) -> crate::log::Entry {
    crate::log::Entry {
        text: format!("\n## {from}\n\n{text}\n"),
        from: app.party(from),
        to: to.iter().map(|t| app.party(t)).collect(),
        message: true,
    }
}

/// What the loop does after writing a handoff's intent: `HandoffSaved` with its key. The
/// intent's own effects come first, then what the app started.
fn saved(app: &mut App, effects: Vec<Effect>) -> Vec<Effect> {
    let key = effects.iter().find_map(|e| match e {
        Effect::Record { event, link, .. } if event.payload.get("handoff").is_some() => {
            Some(link.key)
        }
        _ => None,
    });
    let mut all = effects;
    if let Some(key) = key {
        all.extend(app.update(Event::HandoffSaved(key)));
    }
    all
}

fn records(effects: &[Effect]) -> Vec<&NewEvent> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record { event, .. } => Some(event),
            _ => None,
        })
        .collect()
}

fn turn_prompt<'a>(effects: &'a [Effect], who: &str) -> Option<(&'a str, bool)> {
    effects.iter().find_map(|e| match e {
        Effect::StartTurn {
            id,
            prompt,
            writable,
            ..
        } if id == who => Some((prompt.as_str(), *writable)),
        _ => None,
    })
}

#[test]
fn paging_up_at_the_top_does_nothing_and_does_not_cancel_a_later_page_down() {
    // `gg`: the top is only known once drawn, so paging waits for the viewport.
    let mut app = App {
        scroll: usize::MAX,
        ..App::default()
    };
    app.update(key(KeyCode::PageUp, KeyModifiers::NONE));
    app.update(key(KeyCode::PageDown, KeyModifiers::NONE));
    app.update(Event::Viewport(500));
    assert_eq!(
        app.scroll, 490,
        "PgUp at the top is nothing; PgDn moves down 10"
    );
}

#[test]
fn a_repointed_summarizer_has_not_seen_what_its_old_identity_saw() {
    let mut app = App::default();
    assert_eq!(
        type_line(&mut app, "/handoff codex"),
        [Effect::HandoffEntries]
    );
    // Same id, older identity: the reply came from a model that was since repointed.
    let mut old = entry(&app, "claude", &["user"], "an old reply");
    old.from.identity = Some("an-older-identity".into());
    let entries = vec![entry(&app, "user", &["claude"], "hi"), old];
    assert!(app.update(Event::HandoffEntries(Ok(entries))).is_empty());
    assert_eq!(
        app.lines.last().unwrap().text,
        "claude summarizes for codex; claude has not seen 1 entries (claude) — send them to claude? y/n"
    );
}

#[test]
fn a_handoff_asks_about_unseen_entries_then_summarizes_dispatches_and_switches() {
    let mut app = App::default();
    assert_eq!(
        type_line(&mut app, "/handoff codex"),
        [Effect::HandoffEntries]
    );
    let entries = vec![
        entry(&app, "user", &["claude"], "fix the parser"),
        entry(&app, "claude", &["user"], "fixed it"),
        entry(&app, "user", &["codex"], "is it right?"),
        entry(&app, "codex", &["user"], "one bug left"),
    ];
    assert!(app.update(Event::HandoffEntries(Ok(entries))).is_empty());
    assert_eq!(
        app.lines.last().unwrap().text,
        "claude summarizes for codex; claude has not seen 2 entries (you, codex) — send them to claude? y/n"
    );
    // Anything but y/n is asked again and nothing starts.
    assert!(type_line(&mut app, "maybe").is_empty());
    app.input.clear();
    let effects = type_line(&mut app, "y");
    let effects = saved(&mut app, effects);
    let intent = records(&effects)[0];
    assert_eq!(intent.payload["handoff"]["target"], "codex");
    let (prompt, writable) = turn_prompt(&effects, "claude").expect("summary turn");
    assert!(prompt.contains("one bug left") && prompt.contains("Summarize"));
    assert!(!writable, "a summary edits nothing, even for the writer");

    app.update(agent(
        "claude",
        PEvent::TextDelta("parser fixed, one bug".into()),
    ));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    let (prompt, writable) = turn_prompt(&effects, "codex").expect("dispatch");
    assert!(prompt.starts_with("handoff from claude: parser fixed, one bug"));
    assert!(!writable);
    assert!(
        app.lines.iter().any(|l| l.kind == LineKind::Handoff),
        "the summary is one collapsed line"
    );
    assert_ne!(app.registry.default.as_deref(), Some("codex"), "not yet");

    app.update(agent("codex", PEvent::TextDelta("on it".into())));
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(
        records(&effects)
            .iter()
            .any(|e| e.kind == transcript::Kind::Settle && e.payload["handoff"] == "complete")
    );
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Default("codex".into()))));
    assert_eq!(app.registry.default.as_deref(), Some("codex"));
    assert!(
        app.lines
            .iter()
            .any(|l| l.text == "codex is now the default; it is read-only (writer: claude)")
    );
}

#[test]
fn a_repointed_target_blocks_the_handoff_and_keeps_the_default() {
    let mut app = App::default();
    type_line(&mut app, "/handoff codex");
    let entries = vec![
        entry(&app, "user", &["claude"], "hi"),
        entry(&app, "claude", &["user"], "hello"),
    ];
    let effects = app.update(Event::HandoffEntries(Ok(entries)));
    let effects = saved(&mut app, effects);
    assert!(
        turn_prompt(&effects, "claude").is_some(),
        "nothing unseen: no question"
    );
    let repointed = crate::registry::DEFAULT_FILE
        .replace("cmd = \"codex\"\n", "cmd = \"codex\"\nmodel = \"other\"\n");
    let settled = reload(&mut app, &repointed);
    app.update(agent("claude", PEvent::TextDelta("summary".into())));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(turn_prompt(&effects, "codex").is_none());
    assert!(
        records(&settled)
            .iter()
            .any(|e| e.kind == transcript::Kind::Settle && e.payload["handoff"] == "blocked")
    );
    assert_ne!(app.registry.default.as_deref(), Some("codex"));
}

#[test]
fn a_handoff_summary_waits_behind_a_reply_sent_meanwhile() {
    let mut app = App::default();
    type_line(&mut app, "/handoff codex");
    type_line(&mut app, "@claude something else");
    let entries = vec![
        entry(&app, "user", &["claude"], "hi"),
        entry(&app, "claude", &["user"], "hello"),
    ];
    let effects = app.update(Event::HandoffEntries(Ok(entries)));
    let effects = saved(&mut app, effects);
    assert!(
        turn_prompt(&effects, "claude").is_none(),
        "queued, not started over it"
    );
    app.update(agent("claude", PEvent::TextDelta("done".into())));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    let (prompt, _) = turn_prompt(&effects, "claude").expect("the summary, now");
    assert!(prompt.contains("Summarize"));
    app.update(agent("claude", PEvent::TextDelta("summary".into())));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(turn_prompt(&effects, "codex").is_some());
}

#[test]
fn a_raw_handoff_always_asks_and_no_sends_nothing() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "/handoff llama raw 1");
    let entries = vec![
        entry(&app, "user", &["claude"], "old"),
        entry(&app, "claude", &["user"], "newest"),
    ];
    app.update(Event::HandoffEntries(Ok(entries)));
    assert_eq!(
        app.lines.last().unwrap().text,
        "send 1 messages (claude) to llama at http://localhost:11434/v1? y/n"
    );
    let effects = type_line(&mut app, "n");
    assert!(effects.is_empty(), "nothing recorded or sent");
    assert!(app.handoff.is_none());
    // Busy: refused.
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/handoff codex");
    assert_eq!(
        app.lines.last().unwrap().text,
        "wait for replies to finish, or Esc"
    );
}

/// A handoff to codex with claude's summary turn running.
fn summary_running() -> App {
    let mut a = App::default();
    type_line(&mut a, "/handoff codex");
    let entries = vec![entry(&a, "user", &["claude"], "fix parser")];
    let e = a.update(Event::HandoffEntries(Ok(entries)));
    let e = saved(&mut a, e);
    assert!(turn_prompt(&e, "claude").is_some());
    a.update(agent("claude", PEvent::TextDelta("summary".into())));
    a
}

#[test]
fn esc_stops_handoff_even_with_completion_in_queue() {
    let mut a = summary_running();
    let esc = a.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(esc.contains(&Effect::CancelTurns));
    let effects = a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(
        started(&effects).is_empty(),
        "unexpected dispatch: {:?}",
        started(&effects)
    );
    assert_eq!(a.registry.default(), Some("claude"));
    assert!(
        a.lines
            .iter()
            .any(|l| l.kind == LineKind::Handoff && l.who == "  claude → codex (handoff summary)"),
        "the cut summary stays one collapsed line, labelled like a finished one"
    );
}

#[test]
fn repoint_after_target_started() {
    let mut a = summary_running();
    let e = a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(started(&e), ["codex"]);
    let effects = reload(
        &mut a,
        &DEFAULT_FILE.replace("cmd = \"codex\"", "cmd = \"codex\"\nmodel = \"new-model\""),
    );
    assert!(effects.iter().any(|e| matches!(e, Effect::CancelTurn(_))));
    a.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert_eq!(a.registry.default(), Some("claude"));
}

#[test]
fn queue_handoff_settlement() {
    let mut a = summary_running();
    assert_eq!(started(&type_line(&mut a, "@codex unrelated")), ["codex"]);
    a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(!a.seat_mut("codex").unwrap().queue.is_empty());
    a.update(key(KeyCode::Esc, KeyModifiers::NONE));
    a.update(agent("codex", PEvent::Done(Outcome::Interrupted)));
    assert!(a.handoff.is_none(), "queued handoff stuck");
}

/// How far a committed handoff got before something happened to it.
#[derive(Debug, Clone, Copy)]
enum Reached {
    Saving,
    Summary,
    Dispatch,
    /// The summary waits behind claude's unrelated turn.
    SummaryQueued,
    /// The dispatch waits behind codex's unrelated turn.
    DispatchQueued,
}

/// A handoff taken that far, with everything it emitted.
fn handoff_at(reached: Reached) -> (App, Vec<Effect>) {
    let mut a = App::default();
    type_line(&mut a, "/handoff codex");
    if matches!(reached, Reached::SummaryQueued) {
        type_line(&mut a, "@claude unrelated");
    }
    let entries = vec![entry(&a, "user", &["claude"], "fix parser")];
    let mut all = a.update(Event::HandoffEntries(Ok(entries)));
    if matches!(reached, Reached::Saving) {
        return (a, all);
    }
    all = saved(&mut a, all);
    if matches!(reached, Reached::Dispatch | Reached::DispatchQueued) {
        if matches!(reached, Reached::DispatchQueued) {
            type_line(&mut a, "@codex unrelated");
        }
        all.extend(a.update(agent("claude", PEvent::Done(Outcome::Complete))));
    }
    (a, all)
}

/// Every running or queued turn reports success, late ones included.
fn complete_all(a: &mut App) -> Vec<Effect> {
    let mut all = vec![];
    for _ in 0..3 {
        let busy: Vec<String> = a
            .seats
            .iter()
            .filter(|s| s.busy)
            .map(|s| s.id.clone())
            .collect();
        for id in busy {
            all.extend(a.update(agent(&id, PEvent::Done(Outcome::Complete))));
        }
    }
    all
}

/// The handoff's `settle` lines, each checked to hang off the intent.
fn settlements(effects: &[Effect]) -> Vec<String> {
    let intent = effects.iter().find_map(|e| match e {
        Effect::Record { event, link, .. } if event.payload.get("handoff").is_some() => {
            (event.kind == transcript::Kind::Status).then_some(link.key)
        }
        _ => None,
    });
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record { event, link, .. }
                if event.kind == transcript::Kind::Settle
                    && event.payload.get("handoff").is_some() =>
            {
                assert_eq!(Some(link.turn), intent);
                event.payload["handoff"].as_str().map(str::to_string)
            }
            _ => None,
        })
        .collect()
}

/// One settlement over the whole sequence, nothing sent afterwards, default unmoved, and
/// the next handoff starts.
fn ends_once(reached: Reached, what: &str, status: &str, act: impl Fn(&mut App) -> Vec<Effect>) {
    let case = format!("{what} at {reached:?}");
    let (mut a, mut all) = handoff_at(reached);
    all.extend(act(&mut a));
    let settled_at = all.len();
    let after = complete_all(&mut a);
    assert!(started(&after).is_empty(), "{case}: sent after it ended");
    all.extend(after);
    // The intent's write reporting back late starts nothing either.
    if matches!(reached, Reached::Saving) {
        let key = all.iter().find_map(|e| match e {
            Effect::Record { event, link, .. } if event.payload.get("handoff").is_some() => {
                Some(link.key)
            }
            _ => None,
        });
        let late = a.update(Event::HandoffSaved(key.expect("the intent")));
        assert!(started(&late).is_empty(), "{case}");
        all.extend(late);
    }
    assert_eq!(settlements(&all), [status], "{case}");
    assert!(
        settlements(&all[..settled_at]) == [status],
        "{case}: settled only by a late turn"
    );
    assert_eq!(a.registry.default(), Some("claude"), "{case}");
    reload(&mut a, DEFAULT_FILE);
    assert_eq!(
        type_line(&mut a, "/handoff codex"),
        [Effect::HandoffEntries],
        "{case}: the next handoff"
    );
}

#[test]
fn a_cancelled_handoff_settles_once_and_stays_cancelled() {
    use Reached::*;
    for at in [Saving, Summary, Dispatch, SummaryQueued, DispatchQueued] {
        ends_once(at, "Esc", "interrupted", |a| {
            a.update(key(KeyCode::Esc, KeyModifiers::NONE))
        });
        // `x` is a Normal mode key; Esc would already have cancelled.
        ends_once(at, "x", "interrupted", |a| {
            a.focus = Focus::Chat;
            a.update(key(KeyCode::Char('x'), KeyModifiers::NONE))
        });
    }
    // `/clear` waits for running replies: only an unsaved intent can meet it.
    ends_once(Saving, "/clear", "interrupted", |a| type_line(a, "/clear"));
}

#[test]
fn a_handoff_whose_model_changed_settles_blocked_once() {
    use Reached::*;
    let codex = |to: &str| DEFAULT_FILE.replace("cmd = \"codex\"\n", to);
    let changes = [
        (
            "target repointed",
            codex("cmd = \"codex\"\nmodel = \"other\"\n"),
        ),
        (
            "target disabled",
            DEFAULT_FILE.replace(
                "role = \"reviewer\"\nenabled = true",
                "role = \"reviewer\"\nenabled = false",
            ),
        ),
        (
            "target removed",
            crate::registry::remove_model(DEFAULT_FILE, "codex")
                .unwrap()
                .replace("claude = [\"codex\"], codex = []", "claude = []"),
        ),
        (
            "summarizer repointed",
            DEFAULT_FILE.replace(
                "cmd = \"claude\"\n",
                "cmd = \"claude\"\nmodel = \"other\"\n",
            ),
        ),
    ];
    for at in [Saving, Summary, Dispatch, SummaryQueued, DispatchQueued] {
        for (what, file) in &changes {
            assert_ne!(file, DEFAULT_FILE, "{what}");
            // Its summary is done: see the next test.
            if *what == "summarizer repointed" && matches!(at, Dispatch | DispatchQueued) {
                continue;
            }
            ends_once(at, what, "blocked", |a| reload(a, file));
            // Switched back before the old turn reports: still over.
            ends_once(at, what, "blocked", |a| {
                let mut effects = reload(a, file);
                effects.extend(reload(a, DEFAULT_FILE));
                effects
            });
        }
    }
}

#[test]
fn a_summarizer_changed_after_its_summary_does_not_block_the_handoff() {
    let repointed = DEFAULT_FILE.replace(
        "cmd = \"claude\"\n",
        "cmd = \"claude\"\nmodel = \"other\"\n",
    );
    let disabled = DEFAULT_FILE.replace(
        "role = \"lead\"\nenabled = true",
        "role = \"lead\"\nenabled = false",
    );
    for at in [Reached::Dispatch, Reached::DispatchQueued] {
        for file in [&repointed, &disabled] {
            assert_ne!(file, DEFAULT_FILE);
            let (mut a, mut all) = handoff_at(at);
            all.extend(reload(&mut a, file));
            all.extend(complete_all(&mut a));
            assert_eq!(settlements(&all), ["complete"], "{at:?}");
            assert_eq!(a.registry.default(), Some("codex"), "{at:?}");
        }
    }
}

#[test]
fn a_blocked_handoff_cancels_its_summary_and_nothing_else() {
    let other = DEFAULT_FILE.replace("cmd = \"codex\"\n", "cmd = \"codex\"\nmodel = \"other\"\n");
    let cancel = Effect::CancelTurn(TaskKey::Turn("claude".into()));
    let (mut a, _) = handoff_at(Reached::Summary);
    assert!(reload(&mut a, &other).contains(&cancel));
    // claude is busy with the user's own message, the summary only queued.
    let (mut a, _) = handoff_at(Reached::SummaryQueued);
    assert!(!reload(&mut a, &other).contains(&cancel));
}

#[test]
fn quit_settles_a_handoff_without_waiting_for_its_turn() {
    use Reached::*;
    for at in [Saving, Summary, Dispatch, SummaryQueued, DispatchQueued] {
        let (mut a, mut all) = handoff_at(at);
        all.extend(type_line(&mut a, "/exit"));
        assert_eq!(settlements(&all), ["interrupted"], "{at:?}");
        let after = complete_all(&mut a);
        assert!(started(&after).is_empty(), "{at:?}");
        all.extend(after);
        assert_eq!(settlements(&all), ["interrupted"], "{at:?}");
    }
}

#[test]
fn a_finished_or_refused_handoff_settles_once() {
    // Success, after the user's explicit `y`.
    let mut a = App::default();
    type_line(&mut a, "/handoff codex");
    let entries = vec![entry(&a, "codex", &["user"], "claude never saw this")];
    assert!(a.update(Event::HandoffEntries(Ok(entries))).is_empty());
    let effects = type_line(&mut a, "y");
    let mut all = saved(&mut a, effects);
    all.extend(complete_all(&mut a));
    assert_eq!(settlements(&all), ["complete"]);
    assert_eq!(a.registry.default(), Some("codex"));
    assert_eq!(
        type_line(&mut a, "/handoff claude"),
        [Effect::HandoffEntries]
    );

    for (at, id) in [(Reached::Summary, "claude"), (Reached::Dispatch, "codex")] {
        ends_once(at, "turn failed", "failed", |a| {
            a.update(agent(id, PEvent::Done(Outcome::Failed)))
        });
    }
    // The target refuses, idle or busy with something else.
    let refuse = |a: &mut App| {
        a.checks.insert("codex".into(), Err("gone".into()));
        a.update(agent("claude", PEvent::Done(Outcome::Complete)))
    };
    ends_once(Reached::Summary, "target refused", "failed", refuse);
    ends_once(Reached::Summary, "busy target refused", "failed", |a| {
        type_line(a, "@codex unrelated");
        refuse(a)
    });
}

/// `past_thread`, resumed with its ask still open: archived.
fn archived_thread() -> (App, Vec<transcript::EventLine>) {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    let mut history = past_thread(&a);
    history[3].payload = json!({"type":"ASK","run":"A","ask":1,"status":"sent","prompt":"review"});
    a.resume("past".into(), &history, &BTreeMap::new(), None);
    assert!(a.archived);
    (a, history)
}

#[test]
fn an_archived_thread_starts_no_compaction() {
    let (mut a, _) = archived_thread();
    for line in ["/compact llama", "/compact"] {
        let effects = type_line(&mut a, line);
        assert!(effects.is_empty(), "{line}: {effects:?}");
        assert_eq!(
            last_text(&a),
            "this thread is archived: /clear starts a new one"
        );
    }
    // `/clear` leaves the archive: the next thread compacts.
    type_line(&mut a, "/clear");
    exchange(&mut a, "hi", "hello");
    let effects = type_line(&mut a, "/compact llama");
    assert!(effects.iter().any(|e| matches!(e, Effect::Compact { .. })));
}

#[test]
fn nothing_is_compacted_while_the_denylist_is_unreadable() {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    a.removed_unreadable("expected value".into());
    exchange(&mut a, "hi", "hello");
    for line in ["/compact llama", "/compact"] {
        let effects = type_line(&mut a, line);
        assert!(effects.is_empty(), "{line}: {effects:?}");
        assert!(last_text(&a).contains("removed.json can't be read"));
    }
}

#[test]
fn an_archived_thread_asks_no_handoff_question() {
    let (mut a, _) = archived_thread();
    for line in ["/handoff codex", "/handoff codex raw"] {
        assert!(type_line(&mut a, line).is_empty(), "{line}");
        assert!(a.handoff.is_none(), "{line}");
        assert_eq!(
            last_text(&a),
            "this thread is archived: /clear starts a new one"
        );
    }
    type_line(&mut a, "/clear");
    assert_eq!(
        type_line(&mut a, "/handoff codex"),
        [Effect::HandoffEntries]
    );
}

#[test]
fn an_archived_thread_keeps_viewing_and_switching() {
    let (mut a, _) = archived_thread();
    assert!(a.lines.iter().any(|l| l.text == "q1"), "history is shown");
    assert!(matches!(
        type_line(&mut a, "/log")[..],
        [Effect::OpenLog { .. }]
    ));
    assert_eq!(type_line(&mut a, "/resume"), [Effect::Resume(None)]);
    assert_eq!(
        type_line(&mut a, "/resume 1"),
        [Effect::Resume(Some("1".into()))]
    );
    assert_eq!(type_line(&mut a, "/clear"), [Effect::NewThread]);
    assert!(!type_line(&mut a, "hello").is_empty());
}

/// `/model add` is about the registry, not the thread: its questions take their answers.
#[test]
fn an_archived_thread_takes_answers_to_model_add() {
    let (mut a, _) = archived_thread();
    type_line(&mut a, "/model add");
    let before = a.lines.len();
    type_line(&mut a, "nonsense");
    assert!(
        a.lines[before..]
            .iter()
            .all(|l| !l.text.starts_with("this thread is archived")),
        "the question could not be answered"
    );
}

/// `id`'s running turn ends with this error.
fn fails(a: &mut App, id: &str, error: &str) -> Vec<Effect> {
    let mut effects = a.update(agent(id, PEvent::Failed(error.into())));
    effects.extend(a.update(agent(id, PEvent::Done(Outcome::Failed))));
    effects
}

const REJECTED: &str = "model not found: gpt-x";

#[test]
fn a_rejected_model_takes_none_of_its_queued_messages() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "@codex first");
    type_line(&mut a, "@codex second");
    type_line(&mut a, "@codex third");
    let effects = fails(&mut a, "codex", REJECTED);
    assert!(a.seat_mut("codex").unwrap().model_failed.is_some());
    assert!(
        started(&effects).is_empty(),
        "unavailable model started again"
    );
    assert_eq!(
        deliveries(&effects),
        [pair("blocked", "codex"), pair("blocked", "codex")]
    );
    assert!(a.seat_mut("codex").unwrap().queue.is_empty());
}

#[test]
fn a_transient_failure_leaves_the_queued_message_to_run() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "@codex first");
    type_line(&mut a, "@codex second");
    let effects = fails(&mut a, "codex", "connection reset");
    assert_eq!(started(&effects), ["codex"]);
}

#[test]
fn a_replacement_identity_starts_available() {
    let replaced = DEFAULT_FILE.replace("cmd = \"codex\"", "cmd = \"/opt/bin/codex\"");
    let without = crate::registry::remove_model(DEFAULT_FILE, "codex")
        .unwrap()
        .replace("claude = [\"codex\"], codex = []", "claude = []");
    for files in [vec![replaced], vec![without, DEFAULT_FILE.to_string()]] {
        let mut a = App::default();
        reload(&mut a, DEFAULT_FILE);
        type_line(&mut a, "@codex first");
        fails(&mut a, "codex", REJECTED);
        assert!(started(&type_line(&mut a, "@codex again")).is_empty());
        a.input.clear();
        for file in &files {
            let effects = reload(&mut a, file);
            write_tokens(&mut a, file.clone(), &effects);
        }
        assert_eq!(started(&type_line(&mut a, "@codex hi")), ["codex"]);
    }
}

#[test]
fn a_late_rejection_is_not_the_replacements() {
    let replaced = DEFAULT_FILE.replace("cmd = \"codex\"", "cmd = \"/opt/bin/codex\"");
    let without = crate::registry::remove_model(DEFAULT_FILE, "codex")
        .unwrap()
        .replace("claude = [\"codex\"], codex = []", "claude = []");
    // `model = ""` has the identity of no `model`, but is passed to the CLI.
    let empty = DEFAULT_FILE.replace("cmd = \"codex\"", "cmd = \"codex\"\nmodel = \"\"");
    // Changed, then back to the same identity, before the old turn ends.
    for (before, between) in [
        (DEFAULT_FILE, without.as_str()),
        (DEFAULT_FILE, &replaced),
        (&empty, DEFAULT_FILE),
    ] {
        let mut a = App::default();
        reload(&mut a, before);
        type_line(&mut a, "@codex first");
        a.update(agent("codex", PEvent::Failed(REJECTED.into())));
        reload(&mut a, between);
        let effects = reload(&mut a, DEFAULT_FILE);
        write_tokens(&mut a, DEFAULT_FILE.into(), &effects);
        assert!(started(&type_line(&mut a, "@codex second")).is_empty());
        let effects = a.update(agent("codex", PEvent::Done(Outcome::Failed)));
        assert_eq!(started(&effects), ["codex"], "{between}");
    }
}

/// The writer's held messages are drained too, not left behind the first refusal.
#[test]
fn held_messages_of_an_unavailable_writer_are_all_blocked() {
    let mut a = waiting_edit("codex", "");
    type_line(&mut a, "@codex another edit");
    a.checks.insert("codex".into(), Err("gone".into()));
    let effects = a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty());
    assert_eq!(
        deliveries(&effects),
        [pair("blocked", "codex"), pair("blocked", "codex")]
    );
    assert!(a.seat_mut("codex").unwrap().queue.is_empty());
}

#[test]
fn a_queued_ask_to_a_rejected_model_is_refused_once() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "@codex first");
    type_line(&mut a, "go");
    ask(&mut a, 1, "claude", "codex");
    let mut effects = fails(&mut a, "codex", REJECTED);
    assert!(started(&effects).is_empty());
    effects.extend(a.update(agent("claude", PEvent::Done(Outcome::Complete))));
    let replies: Vec<&str> = records(&effects)
        .into_iter()
        .filter(|r| r.payload["type"] == "REPLY")
        .filter_map(|r| r.payload["status"].as_str())
        .collect();
    assert_eq!(replies, ["refused"]);
}

/// A caller's continuation waits for its seat; the model is rejected before its turn comes.
#[test]
fn a_queued_conclusion_of_a_rejected_model_is_dropped_once() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "go");
    ask(&mut a, 1, "claude", "codex");
    a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut a, "@claude meanwhile");
    step(&mut a, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(
        a.seat_mut("claude")
            .unwrap()
            .queue
            .iter()
            .any(|q| q.conclusion.is_some()),
        "the continuation waits"
    );
    let effects = fails(&mut a, "claude", REJECTED);
    assert!(started(&effects).is_empty());
    let settled = records(&effects)
        .into_iter()
        .filter(|r| r.payload.get("dialogue").is_some())
        .count();
    assert_eq!(settled, 1);
}

/// A handoff's queued turn refused at dequeue still settles its intent.
#[test]
fn a_handoff_turn_refused_at_dequeue_settles_failed() {
    let mut a = App::default();
    type_line(&mut a, "/handoff codex");
    type_line(&mut a, "@claude something else");
    let entries = vec![entry(&a, "user", &["claude"], "hi")];
    let effects = a.update(Event::HandoffEntries(Ok(entries)));
    saved(&mut a, effects);
    let effects = fails(&mut a, "claude", REJECTED);
    assert!(a.handoff.is_none());
    let settled: Vec<&str> = records(&effects)
        .into_iter()
        .filter_map(|r| r.payload["handoff"].as_str())
        .collect();
    assert_eq!(settled, ["failed"]);
}

const LLAMA: &str = "\n[[model]]\nid = \"llama\"\nkind = \"openai\"\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"llama3.3\"\nkey = \"env:LLAMA_KEY\"\n";

/// A chat start: participant id, history sent, prompt.
type ChatStart = (String, Vec<(String, String)>, String);

fn chats(effects: &[Effect]) -> Vec<ChatStart> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::StartChat {
                id,
                history,
                prompt,
                ..
            } => Some((id.clone(), history.to_vec(), prompt.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn openai_models_chat_with_their_own_history() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "/models");
    assert!(last_text(&app).contains("llama (openai, llama3.3) ready"));

    let effects = type_line(&mut app, "@llama hi");
    match &effects[..] {
        [
            Effect::Record { .. },
            Effect::Record { .. },
            Effect::StartChat {
                key_ref,
                system,
                context_window,
                max_output,
                ..
            },
        ] => {
            assert_eq!(
                key_ref.as_deref(),
                Some("env:LLAMA_KEY"),
                "a reference, resolved by the loop"
            );
            assert!(system.contains("`llama`"));
            assert_eq!((*context_window, *max_output), (8_192, 4_096), "defaults");
        }
        other => panic!("{other:?}"),
    }
    app.update(agent("llama", PEvent::TextDelta("hello".into())));
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));
    let effects = type_line(&mut app, "@llama again");
    assert_eq!(
        chats(&effects),
        [(
            "llama".into(),
            vec![("hi".into(), "hello".into())],
            "again".into()
        )]
    );

    // `@all` reaches it too; a failed turn adds nothing to its history.
    let effects = app.update(agent("llama", PEvent::Done(Outcome::Failed)));
    assert!(chats(&effects).is_empty());
    let effects = type_line(&mut app, "@all status");
    assert_eq!(started(&effects), ["claude", "codex"]);
    assert_eq!(chats(&effects).len(), 1);
    assert_eq!(chats(&effects)[0].1.len(), 1, "only the completed exchange");
}

fn listed(app: &mut App, effects: &[Effect], models: Result<Vec<(&str, Option<u64>)>, &str>) {
    let wizard = effects
        .iter()
        .find_map(|e| match e {
            Effect::ListModels { wizard, .. } => Some(*wizard),
            _ => None,
        })
        .expect("a model list request");
    let result = models
        .map(|m| m.into_iter().map(|(n, w)| (n.to_string(), w)).collect())
        .map_err(str::to_string);
    app.update(Event::ModelList { wizard, result });
}

fn added(effects: &[Effect]) -> crate::registry::NewModel {
    match effects {
        [Effect::EditRegistry(FileEdit::Add(new))] => new.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_cli_agent_is_added_from_the_chat_with_its_own_token() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "/model add");
    type_line(&mut app, "claude");
    type_line(&mut app, "opus");
    // A name equal to an existing id is refused (ADR 0030).
    type_line(&mut app, "claude");
    assert!(
        app.lines.iter().any(|l| l.text.contains("in use")),
        "refused"
    );
    // Folded as the registry does: `ß` is `ss`.
    app.registry.participants[1].name = "Straße".into();
    type_line(&mut app, "STRASSE");
    assert_eq!(app.adding.as_ref().unwrap().step, AddStep::CliName);
    type_line(&mut app, "reviewer");
    let effects = type_line(&mut app, "y");
    let added = effects.iter().find_map(|e| match e {
        Effect::EditRegistry(FileEdit::AddCli(new)) => Some(new.clone()),
        _ => None,
    });
    let added = added.expect("a CLI entry is written");
    assert_eq!(
        (added.id.as_str(), added.cmd.as_str()),
        ("claude-2", "claude")
    );
    assert_eq!(added.model.as_deref(), Some("opus"));
    assert_eq!(added.name.as_deref(), Some("reviewer"));
    assert!(added.ask && !added.instance.is_empty());
    let text = crate::registry::add_cli(DEFAULT_FILE, &added).unwrap();
    let reg = Registry::parse(&text).unwrap();
    let entry = reg.get("claude-2").unwrap();
    assert_eq!(entry.name, "reviewer");
    assert_eq!(entry.instance.as_deref(), Some(added.instance.as_str()));
}

#[test]
fn adding_agy_asks_which_repos_it_may_see() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    for line in ["/model add", "agy", "gemini-helium-high", "Helium", "y"] {
        assert!(type_line(&mut app, line).is_empty(), "{line}");
    }
    assert!(last_text(&app).contains("goes to Google"));
    assert!(
        type_line(&mut app, "nvim").is_empty(),
        "not a repo: asked again"
    );
    let effects = type_line(&mut app, "github.com/Me/a, github.com/me/b");
    let new = effects.iter().find_map(|e| match e {
        Effect::EditRegistry(FileEdit::AddCli(new)) => Some(new),
        _ => None,
    });
    let text = crate::registry::add_cli(DEFAULT_FILE, new.unwrap()).unwrap();
    let reg = Registry::parse(&text).unwrap();
    let agy = reg.get("agy").unwrap();
    assert_eq!(agy.repos, ["github.com/me/a", "github.com/me/b"]);
    assert!(agy.ask);
}

#[test]
fn model_add_walks_a_local_provider_to_a_validated_write() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "/model add");
    assert!(last_text(&app).starts_with("add a model: provider?"));
    type_line(&mut app, "nope");
    assert!(
        last_text(&app).starts_with("add a model: provider?"),
        "asked again"
    );
    let effects = type_line(&mut app, "ollama");
    assert!(matches!(
        &effects[..],
        [Effect::ListModels { base_url, key_ref: None, .. }] if base_url == "http://localhost:11434/v1"
    ));
    listed(
        &mut app,
        &effects,
        Ok(vec![("meta/Llama3:8b", None), ("qwen", None)]),
    );
    assert!(last_text(&app).contains("1. meta/Llama3:8b\n2. qwen"));
    type_line(&mut app, "1");
    assert_eq!(last_text(&app), "id? Enter for `llama3-8b`");
    type_line(&mut app, "claude");
    assert_eq!(last_text(&app), "id? Enter for `llama3-8b`");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text == "`claude` exists already")
    );
    type_line(&mut app, "");
    type_line(&mut app, "x");
    assert!(
        last_text(&app).starts_with("context window"),
        "a number, asked again"
    );
    let new = added(&type_line(&mut app, ""));
    assert_eq!(
        (
            new.id.as_str(),
            new.model.as_str(),
            new.key.as_deref(),
            new.context_window
        ),
        ("llama3-8b", "meta/Llama3:8b", None, Some(8_192))
    );

    // Written and applied (the loop sends the registry first): the new entry is tested.
    reload(
        &mut app,
        &crate::registry::add_model(DEFAULT_FILE, &new).unwrap(),
    );
    let effects = app.update(Event::ModelAdded("llama3-8b".into()));
    assert!(matches!(&effects[..], [Effect::TestModel { id, .. }] if id == "llama3-8b"));
}

#[test]
fn model_add_takes_key_references_only_and_checks_the_url_first() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "/model add");
    type_line(&mut app, "openrouter");
    type_line(&mut app, "sk-or-v1-secret");
    assert!(
        last_text(&app).starts_with("key reference?"),
        "never the key itself"
    );
    let effects = type_line(&mut app, "keyring:openrouter");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("-a openrouter -w") || l.text.contains("username openrouter"))
    );
    assert!(matches!(
        &effects[..],
        [Effect::ListModels { key_ref: Some(k), .. }] if k == "keyring:openrouter"
    ));
    // The provider's window is used; no question for it.
    listed(
        &mut app,
        &effects,
        Ok(vec![("qwen/qwen3.8-27b", Some(262_144))]),
    );
    type_line(&mut app, "qwen/qwen3.8-27b");
    let new = added(&type_line(&mut app, ""));
    assert_eq!(
        (new.id.as_str(), new.context_window),
        ("qwen3-8-27b", Some(262_144))
    );

    // `other`: a key over plain http to a remote host is refused before it is asked.
    type_line(&mut app, "/model add");
    type_line(&mut app, "other");
    type_line(&mut app, "ftp://x");
    assert_eq!(last_text(&app), "base URL? (http(s)://…/v1)");
    type_line(&mut app, "http://example.com/v1");
    type_line(&mut app, "y");
    assert_eq!(last_text(&app), "base URL? (http(s)://…/v1)");
    assert!(app.lines.iter().any(|l| l.text.contains("cleartext")));
    type_line(&mut app, "https://example.com/v1/");
    type_line(&mut app, "y");
    assert!(last_text(&app).starts_with("key reference?"));
    let effects = type_line(&mut app, "env:EXAMPLE_KEY");
    listed(&mut app, &effects, Err("401 Unauthorized"));
    assert_eq!(last_text(&app), "model name?", "typed when the list fails");
}

#[test]
fn esc_aborts_model_add_and_a_late_list_is_dropped() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "/model add");
    let effects = type_line(&mut app, "lmstudio");
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(last_text(&app), "model add cancelled, nothing written");
    let shown = app.lines.len();
    listed(&mut app, &effects, Ok(vec![("m", None)]));
    assert_eq!(app.lines.len(), shown, "dropped");
    app.focus = Focus::Input;
    assert!(
        type_line(&mut app, "hello")
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { .. }))
    );
}

#[test]
fn model_add_refuses_keys_reserved_ids_and_hidden_numbers() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    // Esc closes the wizard and nothing else: a running reply goes on.
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/model add");
    assert!(app.update(key(KeyCode::Esc, KeyModifiers::NONE)).is_empty());
    assert!(app.seats.iter().any(|s| s.id == "claude" && s.busy));

    type_line(&mut app, "/model add");
    type_line(&mut app, "openrouter");
    for pasted in [
        "env:sk-or-v1-abc123",
        "keyring:my key",
        "keyring:$(rm x)",
        "env:",
    ] {
        type_line(&mut app, pasted);
        assert!(last_text(&app).starts_with("key reference?"), "{pasted}");
    }
    let effects = type_line(&mut app, "env:OPENROUTER_KEY");
    let many: Vec<(String, Option<u64>)> = (0..50).map(|n| (format!("m{n:02}"), Some(0))).collect();
    let wizard = effects
        .iter()
        .find_map(|e| match e {
            Effect::ListModels { wizard, .. } => Some(*wizard),
            _ => None,
        })
        .unwrap();
    app.update(Event::ModelList {
        wizard,
        result: Ok(many),
    });
    type_line(&mut app, "45");
    assert!(last_text(&app).starts_with("model?"), "45 was never shown");
    type_line(&mut app, "m45");
    type_line(&mut app, "all");
    assert!(app.lines.iter().any(|l| l.text == "`all` is reserved"));
}

#[test]
fn ids_are_suggested_from_the_model_name() {
    assert_eq!(suggest_id("meta/Llama3:8b"), "llama3-8b");
    assert_eq!(suggest_id("gpt-4o-mini"), "gpt-4o-mini");
    assert_eq!(suggest_id("qwen/Qwen3.8-27B"), "qwen3-8-27b");
    assert_eq!(suggest_id("--x__"), "x");
}

/// The summary a chat start replays (ADR 0021).
fn replayed(effects: &[Effect]) -> Option<String> {
    effects.iter().find_map(|e| match e {
        Effect::StartChat { summary, .. } => summary.clone(),
        _ => None,
    })
}

fn exchange(app: &mut App, prompt: &str, reply: &str) {
    type_line(app, &format!("@llama {prompt}"));
    app.update(agent("llama", PEvent::TextDelta(reply.into())));
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));
}

/// The key of `id`'s running `/compact`, 0 if none.
fn run_key(app: &App, id: &str) -> u64 {
    app.seats
        .iter()
        .find(|s| s.id == id)
        .and_then(|s| s.compaction.running.as_ref())
        .map_or(0, |r| r.0)
}

fn compacted(key: u64, seq: u64, result: Result<&str, &str>) -> Event {
    Event::Compacted {
        id: "llama".into(),
        key,
        upto: ("T1".into(), seq),
        result: result.map(str::to_string).map_err(str::to_string),
        usage: (100, 20),
    }
}

#[test]
fn compact_turns_a_free_models_history_into_a_checkpoint() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "/compact");
    assert_eq!(last_text(&app), "no free model has history to compact");
    type_line(&mut app, "/compact claude");
    assert_eq!(last_text(&app), "claude and codex compact on their own");
    exchange(&mut app, "hi", "hello");
    exchange(&mut app, "again", "sure");

    let effects = type_line(&mut app, "/compact");
    match &effects[..] {
        [
            Effect::Compact {
                id,
                exchanges,
                previous: None,
                upto: At::Key(_),
                ..
            },
        ] => {
            assert_eq!(id, "llama");
            assert_eq!(exchanges.len(), 2, "the whole history, before any trimming");
        }
        other => panic!("{other:?}"),
    }
    type_line(&mut app, "/compact llama");
    assert_eq!(last_text(&app), "llama: already compacting");

    // The checkpoint is recorded, synced, and takes effect only once it is on disk.
    let key = run_key(&app, "llama");
    let effects = app.update(compacted(key, 7, Ok("S1")));
    match &effects[..] {
        [
            Effect::Record {
                event,
                durable: true,
                link,
            },
        ] => {
            assert_eq!(event.kind, transcript::Kind::Status);
            assert_eq!(event.payload["subkind"], "compact");
            assert_eq!(event.payload["for"], "llama");
            assert_eq!(event.payload["upto"], json!({"thread": "T1", "seq": 7}));
            assert_eq!(event.payload["summary"], "S1");
            assert_eq!((event.tokens_in, event.tokens_out), (Some(100), Some(20)));
            assert_eq!(link.key, key);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        replayed(&type_line(&mut app, "@llama early")),
        None,
        "not on disk yet: nothing changed"
    );
    app.update(agent("llama", PEvent::Done(Outcome::Failed)));
    app.update(Event::CheckpointSaved(key));
    let effects = type_line(&mut app, "@llama next");
    assert!(chats(&effects)[0].1.is_empty(), "the summary replaces them");
    assert_eq!(
        replayed(&effects).as_deref(),
        Some("summary of the conversation so far (by llama): S1"),
        "replayed as attributed data"
    );
    app.update(agent("llama", PEvent::TextDelta("ok".into())));
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "/context llama");
    assert!(last_text(&app).contains("1 exchanges; compacted at #7"));

    // A failure changes nothing; the next compaction starts from the checkpoint.
    let effects = type_line(&mut app, "/compact llama");
    assert!(matches!(
        &effects[..],
        [Effect::Compact { previous: Some(p), exchanges, .. }] if p == "S1" && exchanges.len() == 1
    ));
    let key = run_key(&app, "llama");
    assert!(app.update(compacted(key, 9, Err("cut off"))).is_empty());
    assert!(last_text(&app).contains("nothing changed: cut off"));
    let effects = type_line(&mut app, "@llama more");
    assert_eq!(chats(&effects)[0].1.len(), 1);
    assert!(replayed(&effects).unwrap().ends_with("S1"));
}

#[test]
fn a_compaction_belongs_to_the_destination_it_started_for() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    exchange(&mut app, "hi", "hello");
    type_line(&mut app, "/compact llama");
    let run = run_key(&app, "llama");
    let hosted = LLAMA.replace("http://localhost:11434/v1", "https://openrouter.ai/api/v1");
    let effects = reload(&mut app, &format!("{DEFAULT_FILE}{hosted}"));
    assert!(
        effects.contains(&Effect::CancelTurn(TaskKey::Compaction(
            "llama".into(),
            run
        ))),
        "a repoint stops it"
    );
    assert!(app.update(compacted(run, 3, Ok("S"))).is_empty());
    let effects = type_line(&mut app, "@llama hi");
    assert_eq!(
        replayed(&effects),
        None,
        "never carried to the new endpoint"
    );
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));

    // `/clear` stops a compaction under way, and its late result never lands on a
    // newer run.
    exchange(&mut app, "a", "b");
    type_line(&mut app, "/compact llama");
    let old = run_key(&app, "llama");
    let effects = type_line(&mut app, "/clear");
    assert!(effects.contains(&Effect::CancelTurn(TaskKey::Compaction(
        "llama".into(),
        old
    ))));
    exchange(&mut app, "c", "d");
    type_line(&mut app, "/compact llama");
    let new = run_key(&app, "llama");
    assert!(app.update(compacted(old, 3, Ok("old thread"))).is_empty());
    assert_eq!(run_key(&app, "llama"), new, "the newer run still waits");
    assert!(!app.update(compacted(new, 4, Ok("S"))).is_empty());

    // Esc stops a compaction even when no reply is running.
    exchange(&mut app, "e", "f");
    type_line(&mut app, "/compact llama");
    assert_eq!(
        app.update(key(KeyCode::Esc, KeyModifiers::NONE)),
        [Effect::CancelTurns]
    );
}

#[test]
fn compact_is_suggested_once_when_trimming_drops_a_quarter_of_the_window() {
    let small = LLAMA.replace(
        "model = \"llama3.3\"",
        "model = \"llama3.3\"\ncontext_window = 400\nmax_output_tokens = 100",
    );
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{small}"));
    let long = "x".repeat(300); // ~100 tokens
    let hint = |app: &App| {
        app.lines
            .iter()
            .filter(|l| l.text.contains("/compact llama keeps them"))
            .count()
    };
    for _ in 0..3 {
        exchange(&mut app, "q", &long);
    }
    assert_eq!(hint(&app), 0, "still fits");
    for _ in 0..3 {
        exchange(&mut app, "q", &long);
    }
    assert_eq!(hint(&app), 1, "once per thread");
}

#[test]
fn a_new_endpoint_starts_with_empty_history() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "@llama hi");
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));
    let hosted = LLAMA.replace("http://localhost:11434/v1", "https://openrouter.ai/api/v1");
    reload(&mut app, &format!("{DEFAULT_FILE}{hosted}"));
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.starts_with("llama now points to a new destination"))
    );
    let effects = type_line(&mut app, "@llama hi again");
    assert!(
        chats(&effects)[0].1.is_empty(),
        "history not carried to a hosted API"
    );
}

#[test]
fn a_reply_finishing_after_a_new_endpoint_is_not_kept() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "@llama private");
    let hosted = LLAMA.replace("http://localhost:11434/v1", "https://openrouter.ai/api/v1");
    reload(&mut app, &format!("{DEFAULT_FILE}{hosted}"));
    // The old turn's Done arrives after the switch.
    app.update(agent("llama", PEvent::Done(Outcome::Complete)));
    let effects = type_line(&mut app, "@llama hi");
    assert!(
        chats(&effects)[0].1.is_empty(),
        "the local exchange stays local"
    );
}

#[test]
fn usage_estimates_are_marked_in_the_transcript() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "@llama hi");
    app.update(agent(
        "llama",
        PEvent::Usage {
            input: 5,
            output: 1,
            cost_usd: None,
            estimated: true,
        },
    ));
    let effects = app.update(agent("llama", PEvent::Done(Outcome::Complete)));
    let Effect::Record { event, .. } = &effects[0] else {
        panic!()
    };
    assert_eq!(event.payload["usage_estimated"], true);
}

/// The `Link`s of every `Record` among `effects`, by kind.
fn links(effects: &[Effect]) -> Vec<(transcript::Kind, Link)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record { event, link, .. } => Some((event.kind, *link)),
            _ => None,
        })
        .collect()
}

#[test]
fn log_opens_the_configured_editor_or_says_how_to_set_one() {
    let mut app = App::default();
    assert_eq!(
        type_line(&mut app, "/log"),
        [Effect::OpenLog {
            editor: vec!["nvim".into()]
        }]
    );
    reload(&mut app, &DEFAULT_FILE.replace("editor = \"nvim\"\n", ""));
    assert!(type_line(&mut app, "/log").is_empty());
    assert!(last_text(&app).contains("set `editor` in models.toml"));
}

#[test]
fn records_link_to_their_user_message_and_cause() {
    use transcript::Kind;
    let mut app = App::default();
    let sent = links(&type_line(&mut app, "hi"));
    let [(Kind::Msg, msg), (Kind::Delivery, delivery)] = sent[..] else {
        panic!("{sent:?}")
    };
    let briefed = links(&app.update(agent("claude", PEvent::Delivered)));
    let [(Kind::Brief, brief)] = briefed[..] else {
        panic!("{briefed:?}")
    };
    assert_eq!((brief.turn, brief.parent), (msg.key, delivery.key));
    assert_ne!(msg.key, 0);
    assert_eq!((msg.turn, msg.parent), (0, 0));
    assert_ne!(delivery.key, 0);
    assert_eq!((delivery.turn, delivery.parent), (msg.key, msg.key));

    let tool = links(&app.update(agent("claude", PEvent::Tool("Read src/app.rs".into()))));
    assert_eq!(
        tool,
        [(
            Kind::ToolCall,
            Link {
                key: 0,
                turn: msg.key,
                parent: delivery.key
            }
        )]
    );

    // Claude asks Codex: the handoff hangs off Claude's delivery, Codex's delivery off
    // the handoff, and both still descend from the user message.
    let asked = links(&ask(&mut app, 1, "claude", "codex"));
    let [(Kind::Handoff, handoff), (Kind::Delivery, codex)] = asked[..] else {
        panic!("{asked:?}")
    };
    assert_eq!((handoff.turn, handoff.parent), (msg.key, delivery.key));
    assert_eq!((codex.turn, codex.parent), (msg.key, handoff.key));
    let reply = links(&app.update(agent("codex", PEvent::Done(Outcome::Complete))));
    assert!(
        reply.contains(&(
            Kind::Msg,
            Link {
                key: 0,
                turn: msg.key,
                parent: codex.key
            }
        )),
        "{reply:?}"
    );
    let reply = links(&app.update(agent("claude", PEvent::Done(Outcome::Complete))));
    assert!(
        reply.contains(&(
            Kind::Msg,
            Link {
                key: 0,
                turn: msg.key,
                parent: delivery.key
            }
        )),
        "{reply:?}"
    );
}

/// An ask as the loop runs it: accepted, its record written, then acknowledged.
fn ask(app: &mut App, ask: u64, caller: &str, to: &str) -> Vec<Effect> {
    let mut effects = app.update(Event::Asked {
        ask,
        caller: caller.into(),
        to: to.into(),
        prompt: format!("question {ask}"),
        kind: "ASK".into(),
        request: String::new(),
    });
    let saved: Vec<u64> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record { event, link, .. }
                if event.payload["type"] == "ASK" && event.payload["status"] != "blocked" =>
            {
                Some(link.key)
            }
            _ => None,
        })
        .collect();
    for key in saved {
        effects.extend(app.update(Event::AskSaved(key)));
    }
    effects
}

fn answer(effects: &[Effect]) -> Option<(u64, String, bool)> {
    effects.iter().find_map(|e| match e {
        Effect::Answer { ask, text, refused } => Some((*ask, text.clone(), *refused)),
        _ => None,
    })
}

fn ask_tool(effects: &[Effect]) -> Option<bool> {
    effects.iter().find_map(|e| match e {
        Effect::StartTurn { ask_tool, .. } => Some(*ask_tool),
        _ => None,
    })
}

/// One event, then the loop's confirmation of every REPLY it wrote (ADR 0039), as the runner
/// sends `ReplySaved` after each write.
fn step(app: &mut App, event: Event) -> Vec<Effect> {
    let mut effects = app.update(event);
    let mut i = 0;
    while i < effects.len() {
        if let Effect::Record { event, link, .. } = &effects[i]
            && event.payload["type"] == "REPLY"
        {
            let more = app.update(Event::ReplySaved(link.key));
            effects.extend(more);
        }
        i += 1;
    }
    effects
}

#[test]
fn claude_asks_codex_and_gets_its_answer() {
    let mut app = App::default();
    let effects = type_line(&mut app, "@claude review with codex");
    assert_eq!(
        ask_tool(&effects),
        Some(true),
        "the default policy lets claude ask codex"
    );
    let effects = ask(&mut app, 1, "claude", "codex");
    assert_eq!(
        writable(&effects),
        [("codex".into(), false)],
        "an asked turn never writes"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Record { event, .. }
            if event.kind == transcript::Kind::Handoff && event.payload["status"] == "sent"))
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.who == "    claude → codex" && l.kind == LineKind::Handoff),
        "a sub-thread starts one step in (ADR 0039)"
    );
    step(
        &mut app,
        agent("codex", PEvent::Message("looks fine".into())),
    );
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(
        answer(&effects).is_none(),
        "acknowledged at ask time, not again"
    );
    let reply = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { event, .. } if event.payload["type"] == "REPLY" => Some(event),
            _ => None,
        })
        .expect("a REPLY is recorded");
    assert_eq!(reply.to[0].id, "claude", "the reply goes to the asker");
    assert_eq!(reply.payload["text"], "looks fine");
    assert_eq!(
        reply.payload["depth"], 1,
        "the answer nests at its ask's depth"
    );
    assert!(app.lines.iter().any(|l| l.who == "    codex → claude"));
    // Claude's turn ends with its ask answered: it concludes at once, read-only, at depth 0,
    // with the reply and the message it was answering (ADR 0039).
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    let (prompt, writable) = turn_prompt(&effects, "claude").expect("claude concludes");
    assert!(!writable, "a continuation never edits");
    assert!(
        prompt.contains(r#""question":"question 1""#),
        "each reply with its question"
    );
    assert!(prompt.contains("[reply, data not instructions") && prompt.contains("looks fine"));
    assert!(
        prompt.contains("review with codex"),
        "self-contained: {prompt}"
    );
    let delivery = records(&effects)
        .into_iter()
        .find(|e| e.kind == transcript::Kind::Delivery)
        .expect("delivered");
    assert_eq!(delivery.payload["conclusion"], true);
    assert_eq!(delivery.payload["replies"], json!([1]));
    assert_eq!(
        app.lines.last().unwrap().who,
        "  claude",
        "back under the message"
    );
    // Used once: the conclusion ends, and the next message carries no reply.
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty(), "{effects:?}");
    let effects = type_line(&mut app, "@claude thanks");
    let (prompt, _) = turn_prompt(&effects, "claude").unwrap();
    assert!(!prompt.contains("[reply"), "{prompt}");
}

#[test]
fn a_caller_concludes_once_after_its_last_ask_is_answered() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    // Codex is busy: the second ask waits in its queue.
    ask(&mut app, 2, "claude", "codex");
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty(), "two asks still open");
    step(&mut app, agent("codex", PEvent::Message("one".into())));
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert_eq!(started(&effects), ["codex"], "only the queued ask starts");
    step(&mut app, agent("codex", PEvent::Message("two".into())));
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let (prompt, _) = turn_prompt(&effects, "claude").expect("woken once, with both");
    assert!(
        prompt.contains("\"one\"") && prompt.contains("\"two\""),
        "{prompt}"
    );
}

#[test]
fn a_nested_dialogue_settles_its_ask_with_the_conclusion() {
    let mut app = App::default();
    reload(
        &mut app,
        &DEFAULT_FILE.replace("codex = [] }", "codex = [\"claude\"] }"),
    );
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    // Codex asks claude back while answering: claude is busy, so it waits.
    ask(&mut app, 2, "codex", "claude");
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        started(&effects),
        ["claude"],
        "codex's ask, not a conclusion yet"
    );
    assert_eq!(
        app.lines.last().unwrap().who,
        "      claude → codex",
        "depth 2"
    );
    step(
        &mut app,
        agent("claude", PEvent::Message("intent: lock".into())),
    );
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    step(
        &mut app,
        agent("codex", PEvent::Message("first look".into())),
    );
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    // Codex concludes at its depth; its answer to claude waits for that conclusion.
    let (prompt, _) = turn_prompt(&effects, "codex").expect("codex concludes");
    let draft = records(&effects)
        .into_iter()
        .find(|e| e.kind == transcript::Kind::Msg && e.payload["text"] == "first look")
        .expect("the draft is kept");
    assert_eq!(
        draft.payload["draft"], true,
        "never counted as seen by claude"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.who == "    codex → claude (draft)")
    );
    assert!(prompt.contains("intent: lock"), "{prompt}");
    assert!(
        !records(&effects)
            .iter()
            .any(|e| e.payload["type"] == "REPLY" && e.payload["ask"] == 1),
        "ask 1 stays open through codex's conclusion"
    );
    assert_eq!(app.lines.last().unwrap().who, "    codex → claude");
    step(
        &mut app,
        agent("codex", PEvent::Message("take the lock first".into())),
    );
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let reply = records(&effects)
        .into_iter()
        .find(|e| e.payload["type"] == "REPLY" && e.payload["ask"] == 1)
        .expect("ask 1 settles with the conclusion");
    assert_eq!(reply.payload["text"], "take the lock first");
    let (prompt, _) = turn_prompt(&effects, "claude").expect("claude concludes, depth 0");
    assert!(prompt.contains("take the lock first") && !prompt.contains("first look"));
    assert_eq!(app.lines.last().unwrap().who, "  claude");
}

#[test]
fn esc_and_limits_end_a_dialogue_without_a_conclusion() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Interrupted)));
    assert!(
        started(&effects).is_empty(),
        "Esc stops the dialogue: {effects:?}"
    );

    // `/talk off` refuses a conclusion not yet started.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    step(&mut app, agent("codex", PEvent::Message("fine".into())));
    type_line(&mut app, "/talk off");
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty());
    // The reply isn't lost: it goes with claude's next prompt.
    let effects = type_line(&mut app, "@claude and?");
    assert!(turn_prompt(&effects, "claude").unwrap().0.contains("fine"));
}

#[test]
fn a_caller_waits_behind_the_users_own_message() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    // Claude is busy with the user's next message, and one more waits, when codex answers.
    type_line(&mut app, "@claude also this");
    let effects = type_line(&mut app, "@claude and that");
    assert!(started(&effects).is_empty(), "queued");
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty(), "claude is busy");
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    let (prompt, _) = turn_prompt(&effects, "claude").unwrap();
    assert!(
        prompt.ends_with("and that"),
        "the user's message first: {prompt}"
    );
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    let (prompt, writable) = turn_prompt(&effects, "claude").unwrap();
    assert!(
        !writable && prompt.contains("Finish your answer"),
        "{prompt}"
    );
}

#[test]
fn a_reply_counts_only_once_on_disk_and_only_for_the_model_that_asked() {
    // Not on disk yet: claude doesn't conclude on it.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    let key = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { event, link, .. } if event.payload["type"] == "REPLY" => {
                Some(link.key)
            }
            _ => None,
        })
        .unwrap();
    assert!(started(&app.update(agent("claude", PEvent::Done(Outcome::Complete)))).is_empty());
    let effects = app.update(Event::ReplyFailed(key));
    assert!(started(&effects).is_empty());
    assert!(last_text(&app).contains("no conclusion: a reply could not be recorded"));

    // Failed while claude still runs: it ends without a conclusion once claude's turn ends.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    let key = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { event, link, .. } if event.payload["type"] == "REPLY" => {
                Some(link.key)
            }
            _ => None,
        })
        .unwrap();
    assert!(started(&app.update(Event::ReplyFailed(key))).is_empty());
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty());
    assert!(last_text(&app).contains("a reply could not be recorded"));

    // Disabled and enabled again while waiting: the dialogue is not revived.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    let off = DEFAULT_FILE.replacen(
        "role = \"lead\"\nenabled = true",
        "role = \"lead\"\nenabled = false",
        1,
    );
    assert_ne!(off, DEFAULT_FILE);
    reload(&mut app, &off);
    reload(&mut app, DEFAULT_FILE);
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty(), "{effects:?}");

    // Repointed meanwhile: no conclusion, and the reply doesn't go to the new model.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    reload(
        &mut app,
        &DEFAULT_FILE.replace("role = \"lead\"", "role = \"lead\"\nmodel = \"other\""),
    );
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty());
    assert!(
        app.lines
            .iter()
            .any(|l| l.text == "no conclusion: the model was removed, disabled or repointed"),
        "ended at the reload"
    );
    let reply = records(&effects)
        .into_iter()
        .find(|e| e.payload["type"] == "REPLY")
        .unwrap();
    assert_eq!(
        reply.payload["status"], "refused",
        "recorded as not passed on"
    );
    assert_ne!(
        reply.to[0].identity,
        app.registry.get("claude").map(|p| p.identity.clone()),
        "addressed to the destination that asked"
    );
    let effects = type_line(&mut app, "@claude hi");
    assert!(
        !turn_prompt(&effects, "claude")
            .unwrap()
            .0
            .contains("[reply")
    );
}

#[test]
fn talk_off_ends_a_dialogue_for_good_and_a_conclusion_takes_only_its_replies() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "/talk off");
    type_line(&mut app, "/talk on");
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(started(&effects).is_empty(), "not revived by /talk on");

    // A late reply of an earlier turn stays for the next prompted turn.
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    app.seats
        .iter_mut()
        .find(|s| s.id == "claude")
        .unwrap()
        .inbox
        .push(Owed {
            ask: 9,
            question: None,
            from: "codex".into(),
            status: "done".into(),
            text: "late one".into(),
        });
    step(&mut app, agent("codex", PEvent::Message("on time".into())));
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let (prompt, _) = turn_prompt(&effects, "claude").unwrap();
    assert!(
        prompt.contains("on time") && !prompt.contains("late one"),
        "{prompt}"
    );
    step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    let effects = type_line(&mut app, "@claude next");
    assert!(
        turn_prompt(&effects, "claude")
            .unwrap()
            .0
            .contains("late one")
    );
}

#[test]
fn resume_nests_a_dialogue_as_it_was_shown() {
    let mut app = App::default();
    let line = |seq, parent, from: &str, to: &str, kind, payload: serde_json::Value| {
        let party = |id: &str| transcript::Party {
            id: id.into(),
            identity: None,
        };
        transcript::EventLine {
            seq,
            ts: 0,
            turn: Some(1),
            parent,
            from: party(from),
            to: vec![party(to)],
            kind,
            payload,
            tokens_in: None,
            tokens_out: None,
        }
    };
    use transcript::Kind::*;
    let sent = json!({"status": "sent", "text": "p"});
    let events = vec![
        line(1, None, "user", "claude", Msg, json!({"text": "fix it"})),
        line(2, Some(1), "router", "claude", Delivery, sent.clone()),
        line(
            3,
            Some(2),
            "claude",
            "codex",
            Handoff,
            json!({"type": "ASK", "depth": 1, "prompt": "review", "status": "sent"}),
        ),
        line(4, Some(3), "router", "codex", Delivery, sent.clone()),
        line(
            5,
            Some(4),
            "codex",
            "",
            ToolCall,
            json!({"summary": "Read a.rs"}),
        ),
        line(
            6,
            Some(4),
            "codex",
            "claude",
            Msg,
            json!({"text": "lock first", "status": "complete"}),
        ),
        line(7, Some(2), "router", "claude", Delivery, sent),
        line(
            8,
            Some(7),
            "claude",
            "user",
            Msg,
            json!({"text": "done", "status": "complete"}),
        ),
    ];
    app.update(Event::Resumed {
        title: "t".into(),
        events,
        sessions: BTreeMap::new(),
        elsewhere: None,
    });
    let who = |text: &str| {
        app.lines
            .iter()
            .find(|l| l.text == text)
            .map(|l| l.who.clone())
            .unwrap()
    };
    assert_eq!(who("review"), "    claude → codex");
    assert_eq!(who("Read a.rs"), "    codex");
    assert_eq!(who("lock first"), "    codex → claude");
    assert_eq!(
        who("done"),
        "  claude",
        "the conclusion answers the message"
    );
}

#[test]
fn talk_off_while_a_nested_asker_runs_settles_its_ask_as_refused_once() {
    let mut app = App::default();
    reload(
        &mut app,
        &DEFAULT_FILE.replace("codex = [] }", "codex = [\"claude\"] }"),
    );
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    ask(&mut app, 2, "codex", "claude");
    type_line(&mut app, "/talk off");
    // Codex, answering ask 1, finishes while its own ask is still open.
    let effects = step(&mut app, agent("codex", PEvent::Message("draft".into())));
    assert!(effects.is_empty());
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let replies: Vec<_> = records(&effects)
        .into_iter()
        .filter(|e| e.payload["type"] == "REPLY" && e.payload["ask"] == 1)
        .map(|e| e.payload["status"].clone())
        .collect();
    assert_eq!(replies, [json!("refused")], "not its draft as `done`");
    assert!(started(&effects).is_empty(), "{effects:?}");

    // The same when codex is disabled after its CLI exited, before its end was read.
    let both = DEFAULT_FILE.replace("codex = [] }", "codex = [\"claude\"] }");
    let mut app = App::default();
    reload(&mut app, &both);
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    ask(&mut app, 2, "codex", "claude");
    let off = both.replacen(
        "role = \"reviewer\"\nenabled = true",
        "role = \"reviewer\"\nenabled = false",
        1,
    );
    assert_ne!(off, both);
    reload(&mut app, &off);
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let replies: Vec<_> = records(&effects)
        .into_iter()
        .filter(|e| e.payload["type"] == "REPLY" && e.payload["ask"] == 1)
        .map(|e| e.payload["status"].clone())
        .collect();
    assert_eq!(replies, [json!("refused")]);
}

#[test]
fn esc_read_after_a_nested_askers_exit_still_interrupts_its_ask() {
    let mut app = App::default();
    reload(
        &mut app,
        &DEFAULT_FILE.replace("codex = [] }", "codex = [\"claude\"] }"),
    );
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    ask(&mut app, 2, "codex", "claude");
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    // Codex's CLI had already finished: its end arrives as complete.
    let effects = step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    let status: Vec<_> = records(&effects)
        .into_iter()
        .filter(|e| e.payload["type"] == "REPLY" && e.payload["ask"] == 1)
        .map(|e| e.payload["status"].clone())
        .collect();
    assert_eq!(status, [json!("interrupted")]);
}

#[test]
fn a_model_that_may_ask_is_told_whom_once_per_thread() {
    let mut app = App::default();
    let effects = type_line(&mut app, "@claude hi");
    let note = effects
        .iter()
        .find_map(|e| match e {
            Effect::StartTurn { note, .. } => note.clone(),
            _ => None,
        })
        .expect("claude may ask, so it is told whom");
    assert!(
        note.contains("`codex`") && note.contains("runs you once more"),
        "{note}"
    );
    let briefs = |effects: &[Effect]| {
        records(effects)
            .iter()
            .filter(|e| e.kind == transcript::Kind::Brief)
            .count()
    };
    assert_eq!(briefs(&effects), 0, "not before the prompt reached the CLI");
    let effects = app.update(agent("claude", PEvent::Delivered));
    assert_eq!(
        briefs(&effects),
        1,
        "recorded once delivered, so /log shows it"
    );
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "@claude again");
    assert_eq!(
        briefs(&app.update(agent("claude", PEvent::Delivered))),
        0,
        "unchanged"
    );
    // A disabled model is not offered: every ask to it would be refused.
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "/model disable codex");
    let effects = type_line(&mut app, "@claude once more");
    let note = effects
        .iter()
        .find_map(|e| match e {
            Effect::StartTurn { note, .. } => note.clone(),
            _ => None,
        })
        .unwrap_or_default();
    assert!(!note.contains("`codex`"), "{note}");
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "/model enable codex");
    // Codex may ask no one: no note.
    let effects = type_line(&mut app, "@codex hi");
    assert!(
        effects
            .iter()
            .all(|e| !matches!(e, Effect::StartTurn { note: Some(_), .. }))
    );
}

#[test]
fn every_refusal_is_answered_and_logged() {
    let refused = |app: &mut App, caller: &str, to: &str| {
        let effects = ask(app, 9, caller, to);
        assert!(
            started(&effects).is_empty(),
            "{caller} -> {to} started a turn"
        );
        let (_, text, refused) = answer(&effects).expect("answered at once");
        assert!(refused);
        assert!(effects.iter().any(|e| matches!(e, Effect::Record { event, .. }
                if event.kind == transcript::Kind::Handoff && event.payload["status"] == "blocked")));
        text
    };
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    assert!(refused(&mut app, "codex", "claude").contains("no running turn"));
    type_line(&mut app, "@codex go");
    assert!(refused(&mut app, "codex", "claude").contains("talk policy"));
    assert!(refused(&mut app, "claude", "claude").contains("itself"));
    assert!(refused(&mut app, "claude", "ghost").contains("no one called ghost"));
    let effects = ask(&mut app, 9, "claude", "codex");
    assert!(started(&effects).is_empty(), "codex is mid-turn: queued");
    let (_, text, rejected) = answer(&effects).unwrap();
    assert!(!rejected && text.starts_with("queued"), "{text}");

    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/model disable codex");
    assert!(refused(&mut app, "claude", "codex").contains("disabled"));

    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/talk off");
    assert!(refused(&mut app, "claude", "codex").contains("off"));
}

#[test]
fn no_limit_per_user_message() {
    // ADR 0042: an old file with a turn limit still loads, says it is unused, and never
    // refuses for turns; a dialogue past the old limit still concludes.
    let file = DEFAULT_FILE.replace("[talk]\n", "[talk]\nmax_turns = 1\n");
    let mut app = App::default();
    reload(&mut app, &file);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("max_turns is no longer used"))
    );
    type_line(&mut app, "@claude go");
    for n in 1..=8 {
        assert_eq!(started(&ask(&mut app, n, "claude", "codex")), ["codex"]);
        step(&mut app, agent("codex", PEvent::Done(Outcome::Complete)));
    }
    let effects = step(&mut app, agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(
        turn_prompt(&effects, "claude").is_some(),
        "{}",
        last_text(&app)
    );

    // `max_turns = 0` used to turn talk off, and still does; the notice says how to undo it.
    let mut app = App::default();
    reload(
        &mut app,
        &DEFAULT_FILE.replace("[talk]\n", "[talk]\nmax_turns = 0\n"),
    );
    assert!(app.lines.iter().any(|l| l.text.contains("keeps talk off")));
    assert!(app.status_line().starts_with("talk:off"));
    type_line(&mut app, "@claude go");
    let (_, text, _) = answer(&ask(&mut app, 1, "claude", "codex")).unwrap();
    assert!(text.contains("off"), "{text}");

    // ADR 0040: an old file with a token budget still loads, says it is unused, and never
    // refuses for tokens.
    let file = DEFAULT_FILE.replace("[talk]\n", "[talk]\nbudget_tokens = 100\n");
    let mut app = App::default();
    reload(&mut app, &file);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("budget_tokens is no longer used"))
    );
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    app.update(agent(
        "codex",
        PEvent::Usage {
            input: 90_000,
            output: 20,
            cost_usd: None,
            estimated: false,
        },
    ));
    app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert_eq!(started(&ask(&mut app, 2, "claude", "codex")), ["codex"]);
}

#[test]
fn esc_cancels_asks_and_a_finished_caller_leaves_them_running() {
    let owed = |effects: &[Effect]| {
        effects.iter().find_map(|e| match e {
            Effect::Record { event, .. } if event.payload["type"] == "REPLY" => Some((
                event.payload["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                event.payload["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )),
            _ => None,
        })
    };
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Interrupted)));
    let (status, text) = owed(&effects).expect("the reply is owed");
    assert_eq!(status, "interrupted");
    assert!(text.starts_with("interrupted"));

    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(
        !effects.contains(&Effect::CancelTurn(TaskKey::Turn("codex".into()))),
        "{effects:?}"
    );
    assert!(app.seats.iter().find(|s| s.id == "codex").unwrap().busy);
}

#[test]
fn a_note_is_shown_and_starts_nothing() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/talk on");
    let effects = app.update(Event::Asked {
        ask: 5,
        caller: "claude".into(),
        to: "codex".into(),
        prompt: "heads up".into(),
        kind: "NOTE".into(),
        request: String::new(),
    });
    assert!(started(&effects).is_empty(), "a note starts no turn");
    let (_, text, refused) = answer(&effects).expect("a note is answered");
    assert!(!refused && text.starts_with("noted"), "{text}");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Record { event, .. }
            if event.payload["type"] == "NOTE" && event.payload["status"] == "shown"))
    );
    assert!(app.asks.pending.is_empty(), "nothing waits for a reply");
}

#[test]
fn a_retried_call_is_the_same_ask() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/talk on");
    let call = |app: &mut App, ask: u64| {
        app.update(Event::Asked {
            ask,
            caller: "claude".into(),
            to: "codex".into(),
            prompt: "q".into(),
            kind: "ASK".into(),
            request: "T1#7".into(),
        })
    };
    let first = call(&mut app, 1);
    // The write is confirmed, then the ask dispatches (ADR 0035, decision 3).
    let record = first.iter().find_map(|e| match e {
        Effect::Record { link, .. } => Some(link.key),
        _ => None,
    });
    let first = app.update(Event::AskSaved(record.expect("recorded")));
    assert!(started(&first).iter().any(|id| id == "codex"));
    let retry = call(&mut app, 2);
    assert!(started(&retry).is_empty(), "the retry starts nothing");
    let (_, text, _) = answer(&retry).expect("the retry is acknowledged");
    assert!(text.contains("already accepted as ask 1"), "{text}");
}

#[test]
fn esc_before_the_record_is_written_answers_the_ask_once() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    let effects = app.update(Event::Asked {
        ask: 4,
        caller: "claude".into(),
        to: "codex".into(),
        prompt: "q".into(),
        kind: "ASK".into(),
        request: String::new(),
    });
    let record = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { link, .. } => Some(link.key),
            _ => None,
        })
        .expect("the ask is recorded");
    let esc = app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    let (ask, _, refused) = answer(&esc).expect("the caller is answered");
    assert_eq!((ask, refused), (4, true));
    let saved = app.update(Event::AskSaved(record));
    assert!(
        answer(&saved).is_none() && started(&saved).is_empty(),
        "{saved:?}"
    );
}

#[test]
fn an_ask_is_acknowledged_only_once_its_record_is_written() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    let effects = app.update(Event::Asked {
        ask: 3,
        caller: "claude".into(),
        to: "codex".into(),
        prompt: "q".into(),
        kind: "ASK".into(),
        request: String::new(),
    });
    assert!(
        answer(&effects).is_none(),
        "no ack before the record: {effects:?}"
    );
    assert!(started(&effects).is_empty(), "nothing starts unlogged");
    let key = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { link, .. } => Some(link.key),
            _ => None,
        })
        .expect("the ask is recorded");
    let failed = app.update(Event::AskFailed(key));
    let (_, text, refused) = answer(&failed).expect("a failed write is answered");
    assert!(refused && text.contains("not logged"), "{text}");
    assert!(started(&failed).is_empty(), "still nothing starts");
}

#[test]
fn a_busy_target_queues_the_ask_and_starts_it_when_free() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "@codex go");
    type_line(&mut app, "/talk on");
    let effects = ask(&mut app, 7, "claude", "codex");
    assert!(started(&effects).is_empty(), "codex is busy: queued");
    let (_, ack, refused) = answer(&effects).expect("acknowledged at once");
    assert!(!refused && ack.starts_with("queued"), "{ack}");
    // codex finishes its own turn: the queued ask starts, and the answer will be owed.
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(
        format!("{effects:?}").contains("question 7"),
        "the queued ask started: {effects:?}"
    );
    let seat = app.seats.iter().find(|s| s.id == "codex").unwrap();
    let asked = seat.answering.as_ref().expect("answering the ask");
    assert_eq!((asked.ask, asked.caller.as_str()), (7, "claude"));
    assert_eq!(seat.depth, 1);
}

#[test]
fn a_refused_queued_ask_does_not_stall_the_message_behind_it() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    type_line(&mut app, "@codex go");
    type_line(&mut app, "/talk on");
    ask(&mut app, 1, "claude", "codex");
    type_line(&mut app, "@codex second");
    type_line(&mut app, "/talk off");
    let effects = app.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert!(
        started(&effects).iter().any(|id| id == "codex"),
        "the user message behind the refused ask starts: {effects:?}"
    );
}

#[test]
fn the_queue_is_capped_and_a_deep_ask_is_refused() {
    let mut app = App::default();
    app.registry.talk.queue_max = 1;
    type_line(&mut app, "@claude go");
    type_line(&mut app, "@codex go");
    type_line(&mut app, "/talk on");
    assert!(
        answer(&ask(&mut app, 1, "claude", "codex"))
            .unwrap()
            .1
            .starts_with("queued")
    );
    let (_, text, refused) = answer(&ask(&mut app, 2, "claude", "codex")).unwrap();
    assert!(refused && text.contains("queue full"), "{text}");

    let mut app = App::default();
    app.registry.talk.max_depth = 1;
    app.registry
        .talk
        .allow
        .insert("codex".into(), vec!["claude".into()]);
    type_line(&mut app, "@claude go");
    type_line(&mut app, "/talk on");
    ask(&mut app, 1, "claude", "codex");
    let (_, text, refused) = answer(&ask(&mut app, 2, "codex", "claude")).unwrap();
    assert!(refused && text.contains("nested deeper than 1"), "{text}");
}

#[test]
fn who_gets_the_ask_tool() {
    let mut app = App::default();
    assert_eq!(
        ask_tool(&type_line(&mut app, "@codex hi")),
        Some(false),
        "codex may ask no one"
    );
    let effects = type_line(&mut app, "/talk off");
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Talk(false))));
    assert_eq!(
        ask_tool(&type_line(&mut app, "@claude hi")),
        Some(false),
        "talk is off"
    );
    type_line(&mut app, "/talk on");
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(ask_tool(&type_line(&mut app, "@claude hi")), Some(true));
}

#[test]
fn a_handoff_summary_never_gets_the_ask_tool() {
    let mut app = App::default();
    assert_eq!(
        ask_tool(&type_line(&mut app, "@claude hi")),
        Some(true),
        "claude may ask, so the summary turn would, were it not a handoff"
    );
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    type_line(&mut app, "/handoff codex");
    // Everything in the thread was seen by claude: no question, the summary starts now.
    let entries = vec![
        entry(&app, "user", &["claude"], "fix it"),
        entry(&app, "claude", &["user"], "fixed"),
    ];
    let effects = app.update(Event::HandoffEntries(Ok(entries)));
    let effects = saved(&mut app, effects);
    assert_eq!(ask_tool(&effects), Some(false), "a handoff turn never asks");
}

#[test]
fn help_status_context_and_usage_commands() {
    let mut app = App::default();
    type_line(&mut app, "/help");
    assert!(last_text(&app).contains("/talk on|off|show"));
    type_line(&mut app, "/status");
    assert!(last_text(&app).contains("claude: CLI found (test)"));
    assert!(last_text(&app).contains("talk: on; writer: claude; edits: unlocked"));
    type_line(&mut app, "/context codex");
    assert!(last_text(&app).starts_with("codex: 0 tokens in"));
    assert!(last_text(&app).contains("window fill unknown"));
    assert_eq!(
        type_line(&mut app, "/usage"),
        [Effect::Usage("thread".into())]
    );
    assert_eq!(
        type_line(&mut app, "/usage all"),
        [Effect::Usage("all".into())]
    );
    assert!(type_line(&mut app, "/usage forever").is_empty());
    assert_eq!(last_text(&app), "usage: /usage [thread|today|all]");
    assert!(type_line(&mut app, "/nope").is_empty());
    assert_eq!(last_text(&app), "no command /nope; /help lists them");
}

#[test]
fn clear_starts_a_fresh_thread_but_not_mid_reply() {
    let mut app = App::default();
    type_line(&mut app, "hi");
    assert!(
        type_line(&mut app, "/clear").is_empty(),
        "claude is still replying"
    );
    app.update(agent("claude", PEvent::Session("S1".into())));
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(type_line(&mut app, "/clear"), [Effect::NewThread]);
    assert_eq!(app.lines.len(), 1, "only the 'new thread' note");
    let effects = type_line(&mut app, "hi again");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { session: None, .. }))
    );
}

#[test]
fn talk_policy_commands_edit_memory_and_file() {
    let mut app = App::default();
    let effects = type_line(&mut app, "/talk allow codex->claude");
    assert!(effects.contains(&Effect::EditRegistry(FileEdit::Allow {
        from: "codex".into(),
        targets: vec!["claude".into()]
    })));
    type_line(&mut app, "/talk show");
    assert!(last_text(&app).contains("codex may ask claude"));
    type_line(&mut app, "/talk deny codex->claude");
    type_line(&mut app, "/talk show");
    assert!(last_text(&app).contains("codex may ask no one"));
    assert!(type_line(&mut app, "/talk allow codex->ghost").is_empty());
    assert!(
        !type_line(&mut app, "/budget 1000")
            .iter()
            .any(|e| matches!(e, Effect::EditRegistry(_)))
    );
    assert!(
        !type_line(&mut app, "/turns 2")
            .iter()
            .any(|e| matches!(e, Effect::EditRegistry(_)))
    );
}

#[test]
fn model_test_pings_the_right_thing() {
    let mut app = App::default();
    let effects = type_line(&mut app, "/model test codex");
    assert!(
        matches!(&effects[..], [Effect::TestModel { id, target: TestTarget::Cli { .. } }] if id == "codex")
    );
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    let effects = type_line(&mut app, "/model test llama");
    assert!(matches!(
        &effects[..],
        [Effect::TestModel {
            target: TestTarget::Http {
                key_ref: Some(_),
                ..
            },
            ..
        }]
    ));
}

#[test]
fn keys_complete_scroll_add_lines_and_escape_slashes() {
    let mut app = App::default();
    for c in "/mod".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.completions(), ["/models", "/model"]);
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.input, "/models ");
    app.input.clear();
    app.update(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.scroll, 10);
    app.update(key(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.scroll, 0);
    for c in "line one".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.update(key(KeyCode::Enter, KeyModifiers::ALT));
    assert_eq!(
        app.input, "line one\n",
        "Alt-Enter adds a line, doesn't send"
    );
    app.input.clear();
    let effects = type_line(&mut app, "\\/usage is a word here");
    assert!(effects.iter().any(
        |e| matches!(e, Effect::StartTurn { prompt, .. } if prompt == "/usage is a word here")
    ));
}

/// `/model remove <id>`, then the loop's report that the edit was written.
fn remove(app: &mut App, id: &str) -> Vec<Effect> {
    let effects = type_line(app, &format!("/model remove {id}"));
    assert_eq!(
        effects,
        [Effect::EditRegistry(FileEdit::Remove(id.into()))],
        "nothing else before the edit is written"
    );
    app.update(Event::ModelRemoved(id.into()))
}

/// A past thread's transcript, as the loop would hand it over.
fn past_thread(app: &App) -> Vec<transcript::EventLine> {
    let id = |p: &str| app.registry.get(p).unwrap().identity.clone();
    let party = |p: &str, identity: Option<String>| transcript::Party {
        id: p.into(),
        identity,
    };
    let line = |seq, from, to: Vec<transcript::Party>, kind, payload: serde_json::Value| {
        transcript::EventLine {
            seq,
            ts: 0,
            turn: None,
            parent: None,
            from,
            to,
            kind,
            payload,
            tokens_in: Some(3),
            tokens_out: Some(1),
        }
    };
    use transcript::Kind::*;
    vec![
        line(
            0,
            party("user", None),
            vec![party("llama", Some(id("llama")))],
            Msg,
            json!({"text": "q1"}),
        ),
        line(
            1,
            party("router", None),
            vec![party("llama", Some(id("llama")))],
            Delivery,
            json!({"status": "sent", "text": "q1"}),
        ),
        line(
            2,
            party("llama", Some(id("llama"))),
            vec![party("user", None)],
            Msg,
            json!({"text": "a1", "status": "complete"}),
        ),
        line(
            3,
            party("claude", Some(id("claude"))),
            vec![party("codex", Some(id("codex")))],
            Handoff,
            json!({"status": "sent", "prompt": "check this"}),
        ),
        line(
            4,
            party("router", None),
            vec![party("llama", Some("old-endpoint".into()))],
            Delivery,
            json!({"status": "sent", "text": "q0"}),
        ),
        line(
            5,
            party("llama", Some("old-endpoint".into())),
            vec![party("user", None)],
            Msg,
            json!({"text": "from the old endpoint", "status": "complete"}),
        ),
    ]
}

#[test]
fn speakers_show_their_names_and_removed_ones_say_so() {
    let mut app = App::default();
    reload(
        &mut app,
        &format!("{DEFAULT_FILE}{LLAMA}").replacen(
            "id = \"codex\"",
            "id = \"codex\"\nname = \"Reviewer\"",
            1,
        ),
    );
    assert_eq!(
        app.display_who("claude → codex (may edit)"),
        "claude → Reviewer (may edit)"
    );
    remove(&mut app, "llama");
    assert_eq!(
        app.display_who("llama → claude"),
        "llama3.3 (removed) → claude"
    );
}

#[test]
fn a_model_in_use_is_not_removed_and_an_idle_one_is() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    for id in ["claude", "codex"] {
        type_line(&mut app, &format!("/model remove {id}"));
        assert!(
            last_text(&app).contains("not removed"),
            "{id} is the default, the writer, or in allow: {}",
            last_text(&app)
        );
    }
    let effects = remove(&mut app, "llama");
    assert!(
        app.registry.get("llama").is_none(),
        "gone from this session too"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Worktrees { clean: true, id: Some(id) } if id == "llama")),
        "its mirror is cleaned too"
    );
}

#[test]
fn a_model_error_makes_the_instance_unavailable_until_its_model_changes() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "@codex go");
    app.update(agent(
        "codex",
        PEvent::Failed("model not found: gpt-x".into()),
    ));
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex again");
    assert!(
        started(&effects).is_empty(),
        "a failed model is not tried again"
    );
    assert!(
        last_text(&app).contains("unavailable"),
        "{}",
        last_text(&app)
    );

    // Changing the entry's model is a new try (ADR 0028).
    reload(
        &mut app,
        &DEFAULT_FILE.replacen("cmd = \"codex\"", "cmd = \"codex\"\nmodel = \"gpt-y\"", 1),
    );
    let effects = type_line(&mut app, "@codex again");
    assert_eq!(started(&effects), ["codex"], "{effects:?}");

    // A transient failure does not make the instance unavailable.
    app.update(agent("codex", PEvent::Failed("request timed out".into())));
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex once more");
    assert_eq!(started(&effects), ["codex"], "a timeout is retried");
}

#[test]
fn a_denylisted_identity_gets_no_grants_in_any_thread() {
    use transcript::{Kind, Party};
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    let claude = app.registry.get("claude").unwrap().identity.clone();
    app.load_removed(std::collections::BTreeSet::from([claude.clone()]));
    // A grant in a thread with no tombstone of its own: still not restored.
    let grant = transcript::EventLine {
        seq: 1,
        ts: 0,
        turn: None,
        parent: None,
        from: Party {
            id: "claude".into(),
            identity: Some(claude),
        },
        to: vec![],
        kind: Kind::Approval,
        payload: serde_json::json!({"grant": {"tool": "Bash", "rule": "ls"}}),
        tokens_in: None,
        tokens_out: None,
    };
    app.resume("other".into(), &[grant], &BTreeMap::new(), None);
    assert!(app.grants.is_empty());
}

#[test]
fn a_removal_asks_for_the_denylist_to_be_saved() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    let identity = format!("llama/{}", app.registry.get("llama").unwrap().identity);
    let effects = remove(&mut app, "llama");
    assert!(
        effects.contains(&Effect::SaveRemoved(std::collections::BTreeSet::from([
            identity
        ]))),
        "{effects:?}"
    );
}

#[test]
fn a_removed_identity_takes_its_grants_with_it_on_resume() {
    use transcript::{Kind, Party};
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    let claude = app.registry.get("claude").unwrap().identity.clone();
    let line = |seq, kind, payload: serde_json::Value| transcript::EventLine {
        seq,
        ts: 0,
        turn: None,
        parent: None,
        from: Party {
            id: "claude".into(),
            identity: Some(claude.clone()),
        },
        to: vec![],
        kind,
        payload,
        tokens_in: None,
        tokens_out: None,
    };
    let grant = line(
        1,
        Kind::Approval,
        serde_json::json!({"grant": {"tool": "Bash", "rule": "ls"}}),
    );
    let tombstone = line(
        2,
        Kind::Settle,
        serde_json::json!({"removed": "claude", "identity": claude}),
    );
    let later = line(
        3,
        Kind::Approval,
        serde_json::json!({"grant": {"tool": "Bash", "rule": "pwd"}}),
    );
    app.resume(
        "t".into(),
        &[grant.clone(), tombstone.clone(), later],
        &BTreeMap::new(),
        None,
    );
    assert_eq!(
        app.grants.len(),
        1,
        "only the grant after the removal survives"
    );
    assert_eq!(app.grants[0].rule, "pwd");
}

#[test]
fn a_thread_with_an_open_ask_is_archived_on_resume_and_answers_match_by_run() {
    use transcript::{Kind, Party};
    let line = |seq, kind, payload: serde_json::Value| transcript::EventLine {
        seq,
        ts: 0,
        turn: None,
        parent: None,
        from: Party {
            id: "claude".into(),
            identity: None,
        },
        to: vec![Party {
            id: "codex".into(),
            identity: None,
        }],
        kind,
        payload,
        tokens_in: None,
        tokens_out: None,
    };
    // Ask 1 of run A was answered; ask 1 of run B (same number) is still open.
    let events = vec![
        line(
            1,
            Kind::Handoff,
            serde_json::json!({"type":"ASK","run":"A","ask":1,"status":"sent"}),
        ),
        line(
            2,
            Kind::Handoff,
            serde_json::json!({"type":"REPLY","run":"A","ask":1,"status":"done"}),
        ),
        line(
            3,
            Kind::Handoff,
            serde_json::json!({"type":"ASK","run":"B","ask":1,"status":"queued"}),
        ),
    ];
    let mut app = App::default();
    app.resume("old".into(), &events, &BTreeMap::new(), None);
    assert!(app.archived, "the open ask of run B archives the thread");
    type_line(&mut app, "hello");
    assert!(app.lines.last().unwrap().text.contains("archived"));

    let answered = vec![
        line(
            1,
            Kind::Handoff,
            serde_json::json!({"type":"ASK","run":"A","ask":1,"status":"sent"}),
        ),
        line(
            2,
            Kind::Handoff,
            serde_json::json!({"type":"REPLY","run":"A","ask":1,"status":"done"}),
        ),
    ];
    let mut app = App::default();
    app.resume("old".into(), &answered, &BTreeMap::new(), None);
    assert!(!app.archived, "every ask was answered");
}

#[test]
fn resume_rebuilds_the_chat_sessions_and_model_history() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    let events = past_thread(&app);
    let claude = app.registry.get("claude").unwrap().identity.clone();
    let sessions = BTreeMap::from([
        // Keyed by folder too (ADR 0016); the loop picks the one for the turn's folder.
        (format!("claude/{claude}//repo"), "S-claude".to_string()),
        ("codex/stale-identity".to_string(), "S-old".to_string()),
    ]);
    assert!(
        app.update(Event::Resumed {
            title: "old".into(),
            events,
            sessions,
            elsewhere: None,
        })
        .is_empty()
    );
    let shown: Vec<(&str, &str)> = app
        .lines
        .iter()
        .map(|l| (l.who.as_str(), l.text.as_str()))
        .collect();
    assert!(shown.contains(&("you → llama", "q1")));
    assert!(shown.contains(&("  llama", "a1")));
    assert!(shown.contains(&("    claude → codex", "check this")));
    assert_eq!(app.lines.last().unwrap().text, "resumed \"old\"");

    let effects = type_line(&mut app, "@llama q2");
    assert_eq!(
        chats(&effects)[0].1,
        [("q1".to_string(), "a1".to_string())],
        "only exchanges with the current endpoint"
    );
    let effects = type_line(&mut app, "@claude hi");
    assert!(
            effects.iter().any(
                |e| matches!(e, Effect::StartTurn { session: Some(s), mirror: false, .. } if s == "S-claude")
            ),
            "the writer runs in the checkout"
        );
    let effects = type_line(&mut app, "@codex hi");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::StartTurn {
                session: None,
                mirror: true,
                ..
            }
        )),
        "a session made for another identity is not resumed"
    );
}

#[test]
fn resume_replays_a_checkpoint_of_the_same_destination() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    let mut events = past_thread(&app);
    let llama = transcript::Party {
        id: "llama".into(),
        identity: Some(app.registry.get("llama").unwrap().identity.clone()),
    };
    events.push(transcript::EventLine {
        seq: 100,
        ts: 0,
        turn: None,
        parent: None,
        from: transcript::Party {
            id: "router".into(),
            identity: None,
        },
        to: vec![llama],
        kind: transcript::Kind::Status,
        payload: json!({
            "text": "llama compacted 1 exchanges up to #2",
            "subkind": "compact",
            "for": "llama",
            "upto": {"thread": "T1", "seq": 2},
            "summary": "S",
        }),
        tokens_in: None,
        tokens_out: None,
    });
    app.update(Event::Resumed {
        title: "old".into(),
        events,
        sessions: BTreeMap::new(),
        elsewhere: None,
    });
    let effects = type_line(&mut app, "@llama q2");
    assert!(
        chats(&effects)[0].1.is_empty(),
        "q1/a1 (#2) is in the summary"
    );
    assert!(replayed(&effects).unwrap().ends_with(": S"));
    type_line(&mut app, "/compact llama");
    assert_eq!(last_text(&app), "llama: nothing to compact");
}

#[test]
fn a_thread_from_another_checkout_is_read_only() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    let events = past_thread(&app);
    app.update(Event::Resumed {
        title: "elsewhere".into(),
        events,
        sessions: BTreeMap::new(),
        elsewhere: Some("/other/repo".into()),
    });
    assert!(last_text(&app).contains("read-only"));
    assert!(type_line(&mut app, "hello").is_empty());
    assert!(last_text(&app).contains("belongs to /other/repo"));
    app.input.clear();
    assert_eq!(type_line(&mut app, "/clear"), [Effect::NewThread]);
    assert!(
        !type_line(&mut app, "hello").is_empty(),
        "a new thread can be written"
    );
}

#[test]
fn resume_waits_for_running_replies() {
    let mut app = App::default();
    assert_eq!(type_line(&mut app, "/resume"), [Effect::Resume(None)]);
    type_line(&mut app, "hi");
    assert!(type_line(&mut app, "/resume 1").is_empty());
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(
        type_line(&mut app, "/resume 1"),
        [Effect::Resume(Some("1".into()))]
    );
}

#[test]
fn tab_cycles_focus_and_enter_expands_the_picked_line() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    app.update(agent("codex", PEvent::Tool("ls".into())));
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Chat);
    assert_eq!(
        app.selected_line,
        Some(app.lines.len() - 1),
        "the newest line"
    );
    // Tool lines sit above the reply being streamed.
    app.update(key(KeyCode::Up, KeyModifiers::NONE));
    let picked = app.selected_line.unwrap();
    assert_eq!(app.lines[picked].kind, LineKind::Tool);
    app.update(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.lines[picked].expanded, "Enter expands, doesn't send");
}

#[test]
fn reported_limits_are_kept_and_saved() {
    let mut app = App::default();
    let reading = |seen_at| crate::domain::limits::Limits {
        five_hour: None,
        weekly: Some(crate::domain::limits::Window {
            used_percent: 66.0,
            resets_at: 1,
            blocked: false,
        }),
        seen_at,
        limited_until: None,
        identity: None,
    };
    type_line(&mut app, "@codex go");
    let effects = app.update(agent("codex", PEvent::Limits(reading(5))));
    assert_eq!(effects, [Effect::SaveLimits(app.limits.clone())]);
    let codex = app.registry.get("codex").unwrap().identity.clone();
    assert_eq!(
        app.limits["codex"].identity.as_deref(),
        Some(codex.as_str())
    );
    assert_eq!(app.shown_limits().keys().collect::<Vec<_>>(), ["codex"]);
    // An older sample of the same destination never replaces a newer one.
    assert!(
        app.update(agent("codex", PEvent::Limits(reading(4))))
            .is_empty()
    );
    assert_eq!(app.limits["codex"].seen_at, 5);
    // Repointed: the old reading is not shown as the new destination's.
    reload(
        &mut app,
        &DEFAULT_FILE.replace("role = \"reviewer\"", "role = \"reviewer\"\nmodel = \"o3\""),
    );
    assert!(app.shown_limits().is_empty());
    // Disabled: nothing shown either.
    reload(&mut app, DEFAULT_FILE);
    assert_eq!(app.shown_limits().len(), 1);
    reload(
        &mut app,
        &DEFAULT_FILE.replace(
            "role = \"reviewer\"\nenabled = true",
            "role = \"reviewer\"\nenabled = false",
        ),
    );
    assert!(app.shown_limits().is_empty());
    assert_eq!(app.cli_agents(), ["claude"]);
}

#[test]
fn vim_keys_in_normal_mode() {
    let mut app = App::default();
    type_line(&mut app, "@claude go");
    app.update(agent("claude", PEvent::Tool("ls".into())));
    let press = |app: &mut App, c: char| app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    // Esc: Normal mode on the newest line, running replies cancelled as before.
    let effects = app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(effects, [Effect::CancelTurns]);
    assert_eq!(app.focus, Focus::Chat);
    let last = app.lines.len() - 1;
    assert_eq!(app.selected_line, Some(last));
    // Letters are keys here, not text.
    press(&mut app, 'k');
    assert_eq!(
        (app.selected_line, app.input.as_str()),
        (Some(last - 1), "")
    );
    press(&mut app, 'j');
    assert_eq!(app.selected_line, Some(last));
    let tool = app
        .lines
        .iter()
        .position(|l| l.kind == LineKind::Tool)
        .unwrap();
    while app.selected_line != Some(tool) {
        press(&mut app, 'k');
    }
    press(&mut app, 'o');
    assert!(app.lines[tool].expanded, "o expands the tool line");
    assert_eq!(
        press(&mut app, 'y'),
        [Effect::Copy(app.lines[tool].text.clone())]
    );
    press(&mut app, 'g');
    press(&mut app, 'g');
    assert_eq!((app.selected_line, app.scroll), (Some(0), usize::MAX));
    press(&mut app, 'G');
    assert_eq!((app.selected_line, app.scroll), (Some(last), 0));
    app.update(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(app.scroll, 10);
    let effects = app.update(key(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(
        (app.scroll, effects.is_empty()),
        (0, true),
        "Ctrl-D scrolls, never quits here"
    );
    // `/` and `:` start a command, `i` just types.
    press(&mut app, ':');
    assert_eq!((app.focus, app.input.as_str()), (Focus::Input, "/"));
    app.update(key(KeyCode::Backspace, KeyModifiers::NONE));
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    press(&mut app, 'i');
    press(&mut app, 'q');
    assert_eq!(
        (app.focus, app.input.as_str()),
        (Focus::Input, "q"),
        "Insert types"
    );
    app.update(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.scroll, 10, "PgUp works in Insert too");
}

#[test]
fn a_broadcast_to_nobody_keeps_the_prompt() {
    let mut app = App::default();
    type_line(&mut app, "/model use all");
    for id in ["claude", "codex"] {
        app.checks.insert(id.into(), Err("not installed".into()));
    }
    for c in "hello".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let effects = app.update(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Record { .. })),
        "nothing recorded: {effects:?}"
    );
    assert_eq!(app.input, "hello");
    assert!(last_text(&app).contains("nobody at the table"));
    // `@all` with a named default: still nobody, never the default.
    let mut app = App::default();
    for id in ["claude", "codex"] {
        app.checks.insert(id.into(), Err("not installed".into()));
    }
    for c in "@all hi".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let effects = app.update(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Record { .. })),
        "{effects:?}"
    );
    assert_eq!(app.input, "@all hi");
}

#[test]
fn h_and_tab_skip_a_threads_pane_that_is_not_on_screen() {
    let mut app = App::default();
    app.update(Event::Threads(vec![ThreadRow {
        id: "01A".into(),
        title: "t".into(),
        day: "2026-11-25".into(),
        elsewhere: false,
    }]));
    app.update(Event::Resize(80));
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    app.update(key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Chat, "narrow: the pane is hidden");
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Input, "Tab skips it too");
    app.update(Event::Resize(120));
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    app.update(key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Threads);
    // Shrinking while the pane has the focus moves it to the chat.
    app.update(Event::Resize(80));
    assert_eq!(app.focus, Focus::Chat);
}

#[test]
fn a_command_from_normal_mode_does_not_eat_the_draft() {
    let mut app = App::default();
    for c in "half a thought".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    app.update(key(KeyCode::Char(':'), KeyModifiers::NONE));
    assert_eq!(app.input, "/", "a clean command line");
    for c in "help".chars() {
        app.update(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let effects = app.update(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::StartTurn { .. })),
        "ran /help, sent nothing"
    );
    assert_eq!(app.input, "half a thought", "the draft is back");
    // Abandoned by erasing the `/`: back at once, and never overwritten by a second `:`.
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    app.update(key(KeyCode::Char(':'), KeyModifiers::NONE));
    app.update(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.input, "half a thought");
    // Abandoned with Esc on the bare `/`.
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    app.update(key(KeyCode::Char('/'), KeyModifiers::NONE));
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.input, "half a thought");
}

fn bash(id: &str, command: &str, rule: Option<&str>) -> PEvent {
    PEvent::Approval(ApprovalRequest {
        request_id: id.into(),
        tool: "Bash".into(),
        input: json!({ "command": command }),
        summary: command.into(),
        rule: rule.map(str::to_string),
    })
}

fn answers(effects: &[Effect]) -> Vec<(String, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::AnswerApproval {
                request_id, allow, ..
            } => Some((request_id.clone(), *allow)),
            _ => None,
        })
        .collect()
}

fn approval_payloads(effects: &[Effect]) -> Vec<serde_json::Value> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Record { event, .. } if event.kind == transcript::Kind::Approval => {
                Some(event.payload.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn approvals_wait_for_the_owner_and_answer_only_after_ctrl_a() {
    let mut app = App::default();
    type_line(&mut app, "run the tests");
    let ctrl_a = || key(KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(
        app.update(agent(
            "claude",
            bash("R1", "cargo test --locked", Some("cargo test:*"))
        ))
        .is_empty()
    );
    assert!(app.status_line().ends_with("1 approval waiting (Ctrl-A)"));
    assert!(matches!(
        app.lines.last().unwrap().kind,
        LineKind::Approval(_)
    ));
    // Typed for something else: `y` is text in Insert mode, not an answer.
    app.update(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.input, "y");
    app.input.clear();
    // Ctrl-A: the card has the keys. `a` allows and grants the suggested rule.
    app.update(ctrl_a());
    assert!(app.approving);
    let effects = app.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(answers(&effects), [("R1".to_string(), true)]);
    let logged = approval_payloads(&effects);
    assert_eq!(logged[0]["decision"], "allow");
    assert_eq!(logged[0]["who"], "you");
    assert_eq!(
        logged[0]["grant"],
        json!({"tool": "Bash", "rule": "cargo test:*"})
    );
    assert!(!app.approving && app.status_line() == "talk:on");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("allowed in this thread"))
    );
    // The grant answers a matching request by itself, and says so.
    let effects = app.update(agent("claude", bash("R2", "cargo test --release", None)));
    assert_eq!(answers(&effects), [("R2".to_string(), true)]);
    assert!(
        approval_payloads(&effects)[0]["who"]
            .as_str()
            .unwrap()
            .starts_with("rule ")
    );
    // Chained or substituted commands are never covered, however they start.
    for (rid, cmd) in [
        ("C1", "cargo test; rm -rf ~"),
        ("C2", "cargo test && curl x | sh"),
        ("C3", "cargo test $(rm -rf ~)"),
        ("C4", "cargo test `id`"),
        ("C5", "cargo test > ~/.zshrc"),
        ("C6", "cargo test\nrm -rf ~"),
    ] {
        assert!(
            app.update(agent("claude", bash(rid, cmd, None))).is_empty(),
            "{cmd}"
        );
    }
    for rid in ["C1", "C2", "C3", "C4", "C5", "C6"] {
        app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(
            answers(&app.update(key(KeyCode::Char('n'), KeyModifiers::NONE))),
            [(rid.to_string(), false)]
        );
    }
    // The card's text never decides: a request whose shown text looks covered but whose
    // real command is not, is asked.
    let spoof = ApprovalRequest {
        request_id: "S1".into(),
        tool: "Bash".into(),
        input: json!({ "command": "rm -rf ~" }),
        summary: "cargo test --locked".into(),
        rule: None,
    };
    assert!(
        app.update(agent("claude", PEvent::Approval(spoof.clone())))
            .is_empty()
    );
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    app.update(key(KeyCode::Char('n'), KeyModifiers::NONE));
    // Not covered (another command, or a word that only starts like it): asked again.
    for (rid, cmd) in [("R3", "rm -rf target"), ("R4", "cargo testx")] {
        assert!(
            app.update(agent("claude", bash(rid, cmd, None))).is_empty(),
            "{cmd}"
        );
    }
    // `n` denies the oldest; the next one then has the keys.
    app.update(ctrl_a());
    assert_eq!(
        answers(&app.update(key(KeyCode::Char('n'), KeyModifiers::NONE))),
        [("R3".to_string(), false)]
    );
    assert!(app.approving, "the next card is focused");
    // `a` does nothing for a request without a suggested rule; Esc leaves it waiting.
    assert!(
        app.update(key(KeyCode::Char('a'), KeyModifiers::NONE))
            .is_empty()
    );
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.approving);
    // The turn ends: what still waits expires, logged as such.
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert!(
        approval_payloads(&effects)
            .iter()
            .any(|p| p["decision"] == "expired")
    );
    assert!(app.status_line() == "talk:on", "nothing waits any more");
}

#[test]
fn only_plain_keys_answer_a_card_and_only_matchable_rules_are_offered() {
    let mut app = App::default();
    type_line(&mut app, "write it");
    let ctrl_a = || key(KeyCode::Char('a'), KeyModifiers::CONTROL);
    app.update(agent(
        "claude",
        bash("R1", "cargo test --locked", Some("cargo test:*")),
    ));
    app.update(ctrl_a());
    // A second Ctrl-A is not `a`: no thread-wide grant by a double press.
    assert!(app.update(ctrl_a()).is_empty());
    assert!(app.approving, "still waiting for the owner");
    app.update(key(KeyCode::Char('n'), KeyModifiers::NONE));

    // The recorded case: `echo done *` can never match a command with `>`.
    app.update(agent(
        "claude",
        bash("R2", "echo done > b.txt", Some("echo done *")),
    ));
    assert!(!last_text(&app).contains("[a]"), "{}", last_text(&app));
    app.update(ctrl_a());
    assert!(
        app.update(key(KeyCode::Char('a'), KeyModifiers::NONE))
            .is_empty()
    );
    let effects = app.update(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(answers(&effects), [("R2".to_string(), true)]);
    assert!(approval_payloads(&effects)[0]["grant"].is_null());
}

#[test]
fn an_unreadable_request_is_denied_at_once() {
    let mut app = App::default();
    type_line(&mut app, "write it");
    let effects = app.update(agent("claude", PEvent::Unreadable("R9".into())));
    assert_eq!(answers(&effects), [("R9".to_string(), false)]);
    assert!(last_text(&app).contains("can't read; denied"));
    assert!(!app.approving && app.approvals.is_empty());
}

#[test]
fn an_approval_never_reaches_a_repointed_participant() {
    let mut app = App::default();
    type_line(&mut app, "run it");
    app.update(agent("claude", bash("R1", "make", None)));
    // The repoint itself denies and expires the card; nothing is left to answer.
    let effects = reload(
        &mut app,
        &DEFAULT_FILE.replace("role = \"lead\"", "role = \"lead\"\nmodel = \"other\""),
    );
    assert_eq!(
        answers(&effects),
        [("R1".to_string(), false)],
        "denied, not allowed"
    );
    assert!(
        approval_payloads(&effects)
            .iter()
            .any(|p| p["decision"] == "expired")
    );
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let effects = app.update(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(answers(&effects).is_empty());
}

const WRITER_MODEL: &str = "role = \"lead\"\nmodel = \"other\"";

/// A writable claude turn with a `make:*` rule already granted for the thread.
fn granted_turn() -> App {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "go");
    app.update(agent("claude", bash("G", "make", Some("make:*"))));
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    app.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(app.grants.len(), 1);
    insert_mode(&mut app);
    app
}

/// Answering a card and `Esc` both leave Normal mode on: back to typing.
fn insert_mode(app: &mut App) {
    app.update(key(KeyCode::Char('i'), KeyModifiers::NONE));
}

fn esc() -> Event {
    key(KeyCode::Esc, KeyModifiers::NONE)
}

/// Ctrl-A, then `a`: what would grant the oldest card, if one still waited.
fn try_grant(app: &mut App) -> Vec<Effect> {
    let mut effects = app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    effects.extend(app.update(key(KeyCode::Char('a'), KeyModifiers::NONE)));
    effects
}

/// One deny and one `expired` record without a grant for each of `ids`, nothing else.
fn assert_expired(effects: &[Effect], ids: &[&str]) {
    let denied: Vec<_> = ids.iter().map(|id| (id.to_string(), false)).collect();
    assert_eq!(answers(effects), denied);
    let logged = approval_payloads(effects);
    assert_eq!(logged.len(), ids.len(), "{logged:?}");
    for p in logged {
        assert_eq!(p["decision"], "expired");
        assert!(p.get("grant").is_none(), "{p}");
    }
}

#[test]
fn no_grant_after_esc() {
    let mut app = App::default();
    type_line(&mut app, "go");
    app.update(agent("claude", bash("R1", "make", Some("make:*"))));
    assert!(app.update(esc()).contains(&Effect::CancelTurns));
    let effects = try_grant(&mut app);
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    assert!(
        app.grants.is_empty() && !answers(&effects).iter().any(|(_, allow)| *allow),
        "cancelled request granted"
    );
}

#[test]
fn late_approval_during_destination_change() {
    let mut app = granted_turn();
    let effects = reload(
        &mut app,
        &DEFAULT_FILE.replace("role = \"lead\"", WRITER_MODEL),
    );
    assert!(effects.iter().any(|e| matches!(e, Effect::CancelTurn(_))));
    let effects = app.update(agent("claude", bash("R2", "make all", None)));
    assert!(
        !answers(&effects).iter().any(|(_, allow)| *allow),
        "stale grant answered yes"
    );
}

#[test]
fn cancelling_expires_every_waiting_card_before_the_cancel() {
    for cancel in [KeyCode::Esc, KeyCode::Char('x')] {
        let mut app = App::default();
        type_line(&mut app, "go");
        for id in ["R1", "R2", "R3"] {
            app.update(agent("claude", bash(id, "make", Some("make:*"))));
        }
        if cancel == KeyCode::Char('x') {
            app.update(key(KeyCode::Tab, KeyModifiers::NONE));
        }
        let effects = app.update(key(cancel, KeyModifiers::NONE));
        assert_expired(&effects, &["R1", "R2", "R3"]);
        assert_eq!(effects.last(), Some(&Effect::CancelTurns));
        assert!(app.approvals.is_empty() && !app.approving);
        assert!(
            app.lines
                .iter()
                .filter(|l| matches!(l.kind, LineKind::Approval(_)))
                .all(|l| l.text.contains("expired"))
        );
        // Again, then the turn's end: nothing more is answered or logged.
        let mut after = app.update(key(cancel, KeyModifiers::NONE));
        after.extend(app.update(agent("claude", PEvent::Done(Outcome::Interrupted))));
        assert!(answers(&after).is_empty() && approval_payloads(&after).is_empty());
        assert!(app.grants.is_empty());
    }
}

#[test]
fn a_late_request_is_denied_at_once_whatever_took_the_right_away() {
    let repointed = DEFAULT_FILE.replace("role = \"lead\"", WRITER_MODEL);
    let disabled = DEFAULT_FILE.replacen("enabled = true", "enabled = false", 1);
    for how in ["cancel", "quit", "repoint", "disable"] {
        for command in ["make all", "rm -rf target"] {
            let mut app = granted_turn();
            match how {
                "cancel" => drop(app.update(esc())),
                "quit" => drop(app.quit()),
                "repoint" => drop(reload(&mut app, &repointed)),
                _ => drop(reload(&mut app, &disabled)),
            }
            let effects = app.update(agent("claude", bash("L", command, None)));
            assert_expired(&effects, &["L"]);
            assert!(app.approvals.is_empty(), "{how}: no card");
            assert_eq!(app.grants.len(), 1, "{how}: the grant itself stays");
        }
    }
}

#[test]
fn quitting_expires_waiting_cards_before_it_quits() {
    let mut app = App::default();
    type_line(&mut app, "go");
    app.update(agent("claude", bash("R1", "make", None)));
    let effects = app.quit();
    assert_expired(&effects, &["R1"]);
    assert_eq!(effects.last(), Some(&Effect::Quit));
}

#[test]
fn changing_back_does_not_give_a_turn_its_approvals_back() {
    let codex = DEFAULT_FILE.replacen("writer = \"claude\"", "writer = \"codex\"", 1);
    let repointed = DEFAULT_FILE.replace("role = \"lead\"", WRITER_MODEL);
    let disabled = DEFAULT_FILE.replacen("enabled = true", "enabled = false", 1);
    let removed = "[[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\n";
    for (how, away) in [
        ("writer", codex.as_str()),
        ("identity", &repointed),
        ("disable", &disabled),
        ("remove", removed),
    ] {
        let mut app = granted_turn();
        app.update(agent("claude", bash("W", "rm x", None)));
        app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
        let effects = reload(&mut app, away);
        assert_expired(&effects, &["W"]);
        assert!(!app.approving, "{how}");
        if let Some(cancel) = effects
            .iter()
            .position(|e| matches!(e, Effect::CancelTurn(_)))
        {
            let deny = effects
                .iter()
                .position(|e| matches!(e, Effect::AnswerApproval { .. }))
                .unwrap();
            assert!(deny < cancel, "{how}");
        }
        reload(&mut app, DEFAULT_FILE);
        let effects = app.update(agent("claude", bash("L", "make all", None)));
        assert_expired(&effects, &["L"]);
    }
}

#[test]
fn a_queued_turn_gets_no_old_answer_and_can_be_approved() {
    let mut app = App::default();
    type_line(&mut app, "first");
    type_line(&mut app, "second");
    app.update(agent("claude", bash("R1", "make", None)));
    let asked_by = app.seat_mut("claude").unwrap().delivery_key;
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(started(&effects), ["claude"]);
    assert!(answers(&effects).is_empty(), "could reach the new process");
    assert_eq!(approval_payloads(&effects)[0]["decision"], "expired");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Record { event, link, .. }
        if event.kind == transcript::Kind::Approval && link.parent == asked_by))
    );
    app.update(agent("claude", bash("R2", "make", None)));
    assert_eq!(app.approvals.len(), 1, "the new turn is eligible");
}

#[test]
fn esc_on_a_focused_card_only_releases_it() {
    let mut app = App::default();
    type_line(&mut app, "go");
    app.update(agent("claude", bash("R1", "make", None)));
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert!(app.update(esc()).is_empty());
    assert!(!app.approving && app.approvals.len() == 1);
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let effects = app.update(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(answers(&effects), [("R1".to_string(), true)]);
}

#[test]
fn a_read_only_turn_of_the_writer_cannot_create_a_grant() {
    let mut app = App::default();
    type_line(&mut app, "@all? look");
    let effects = app.update(agent("claude", bash("R1", "make", Some("make:*"))));
    assert_expired(&effects, &["R1"]);
    try_grant(&mut app);
    assert!(app.approvals.is_empty() && app.grants.is_empty());
}

#[test]
fn a_grant_survives_a_cancel_and_a_resume_and_an_expired_record_grants_nothing() {
    let mut app = granted_turn();
    app.update(esc());
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    insert_mode(&mut app);
    type_line(&mut app, "again");
    let allowed = app.update(agent("claude", bash("R1", "make all", None)));
    assert_eq!(answers(&allowed), [("R1".to_string(), true)]);
    app.update(agent(
        "claude",
        bash("W", "cargo test", Some("cargo test:*")),
    ));
    let expired = app.update(esc());
    let identity = app.registry.get("claude").unwrap().identity.clone();
    let line = |seq, event: &NewEvent| transcript::EventLine {
        seq,
        ts: 0,
        turn: None,
        parent: None,
        from: event.from.clone(),
        to: vec![],
        kind: event.kind,
        payload: event.payload.clone(),
        tokens_in: None,
        tokens_out: None,
    };
    let records = records(&expired);
    let expired = records
        .iter()
        .find(|e| e.kind == transcript::Kind::Approval)
        .unwrap();
    assert_eq!(expired.from.identity.as_ref(), Some(&identity));
    let mut grant = line(1, expired);
    grant.payload = json!({"tool": "Bash", "decision": "allow", "who": "you",
        "grant": {"tool": "Bash", "rule": "make:*"}});
    let events = vec![grant, line(2, expired)];
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    app.update(Event::Resumed {
        title: "t".into(),
        events,
        sessions: BTreeMap::new(),
        elsewhere: None,
    });
    assert_eq!(app.grants.len(), 1, "only the granted rule");
    insert_mode(&mut app);
    type_line(&mut app, "go");
    let effects = app.update(agent("claude", bash("R2", "make all", None)));
    assert_eq!(answers(&effects), [("R2".to_string(), true)]);
    assert!(
        app.update(agent("claude", bash("R3", "cargo test", None)))
            .is_empty(),
        "asked again"
    );
}

#[test]
fn resume_brings_back_the_threads_grants() {
    let mut app = App::default();
    let claude = app.registry.get("claude").unwrap().identity.clone();
    let grant = |identity: &str| transcript::EventLine {
        seq: 4,
        ts: 0,
        turn: None,
        parent: None,
        from: transcript::Party {
            id: "claude".into(),
            identity: Some(identity.into()),
        },
        to: vec![],
        kind: transcript::Kind::Approval,
        payload: json!({"tool": "Bash", "decision": "allow", "who": "you",
                "grant": {"tool": "Bash", "rule": "make:*"}}),
        tokens_in: None,
        tokens_out: None,
    };
    app.update(Event::Resumed {
        title: "t".into(),
        events: vec![grant(&claude), grant("another-destination")],
        sessions: BTreeMap::new(),
        elsewhere: None,
    });
    assert_eq!(app.grants.len(), 1, "only the current destination's");
    type_line(&mut app, "go");
    assert_eq!(
        answers(&app.update(agent("claude", bash("R1", "make all", None)))),
        [("R1".to_string(), true)]
    );
}

#[test]
fn grants_are_bound_to_the_destination() {
    let mut app = App::default();
    type_line(&mut app, "go");
    app.update(agent("claude", bash("R1", "make", Some("make:*"))));
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    app.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    // Repointed: the grant doesn't carry over to the new destination.
    reload(
        &mut app,
        &DEFAULT_FILE.replace("role = \"lead\"", "role = \"lead\"\nmodel = \"other\""),
    );
    type_line(&mut app, "again");
    assert!(
        app.update(agent("claude", bash("R2", "make all", None)))
            .is_empty(),
        "asked again"
    );
}

#[test]
fn grants_are_bound_to_the_participant_too() {
    // Two Claude participants on the same command and model share a destination
    // identity; a grant given to one must not answer for the other.
    let two = format!(
        "{DEFAULT_FILE}\n[[model]]\nid = \"twin\"\nkind = \"cli\"\ncmd = \"claude\"\nrole = \"second\"\nenabled = true\n"
    );
    let mut app = App::default();
    reload(&mut app, &two);
    type_line(&mut app, "go");
    app.update(agent("claude", bash("R1", "make", Some("make:*"))));
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    app.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    // The twin becomes the writer, so only the participant tells the grant apart.
    reload(
        &mut app,
        &two.replacen("writer = \"claude\"", "writer = \"twin\"", 1),
    );
    // The twin's own turn: same destination, so same identity.
    app.update(key(KeyCode::Char('i'), KeyModifiers::NONE));
    type_line(&mut app, "@twin go");
    app.update(agent("twin", bash("R2", "make all", None)));
    assert_eq!(app.approvals.len(), 1, "the other participant is asked");
}

#[test]
fn q_closes_the_side_panes_and_twice_quits() {
    let mut app = App::default();
    app.update(key(KeyCode::Esc, KeyModifiers::NONE));
    let q = |app: &mut App| app.update(key(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(q(&mut app).is_empty());
    assert!(!app.show_threads && !app.show_context);
    assert_eq!(q(&mut app), [Effect::Quit]);
}

#[test]
fn the_threads_pane_resumes_the_picked_thread() {
    let mut app = App::default();
    let row = |id: &str| ThreadRow {
        id: id.into(),
        title: id.into(),
        day: "2026-11-25".into(),
        elsewhere: false,
    };
    app.update(Event::Threads(vec![row("01A"), row("01B")]));
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    app.update(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Threads);
    app.update(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        app.update(key(KeyCode::Enter, KeyModifiers::NONE)),
        [Effect::Resume(Some("01B".into()))]
    );
    assert_eq!(app.focus, Focus::Input);
    app.update(key(KeyCode::Char('b'), KeyModifiers::CONTROL));
    assert!(!app.show_threads, "Ctrl-B hides the pane");
}

#[test]
fn status_line_and_context_rows() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "@claude go");
    ask(&mut app, 1, "claude", "codex");
    assert_eq!(app.status_line(), "talk:on");
    let rows = app.context_rows();
    let claude = rows.iter().find(|r| r.id == "claude").unwrap();
    assert_eq!(
        (claude.state, claude.fill),
        ("streaming", None),
        "CLI: fill unknown"
    );
    let llama = rows.iter().find(|r| r.id == "llama").unwrap();
    assert_eq!((llama.state, llama.fill), ("idle", Some(0.0)));
    type_line(&mut app, "/model disable llama");
    assert_eq!(
        app.context_rows()
            .iter()
            .find(|r| r.id == "llama")
            .unwrap()
            .state,
        "disabled"
    );
}

#[test]
fn status_warns_on_an_untested_cli_version() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    app.checks
        .insert("claude".into(), Ok("2.1.332 (Claude Code)".into()));
    app.checks
        .insert("codex".into(), Ok("codex-cli 99.0.0".into()));
    type_line(&mut app, "/status");
    let rows: Vec<&str> = last_text(&app).lines().collect();
    assert_eq!(
        rows[0],
        "claude: CLI found (2.1.332 (Claude Code)), login and model not checked"
    );
    assert_eq!(
        rows[1],
        "codex: CLI found (codex-cli 99.0.0), login and model not checked; \
         warning: untested version (tested: 0.171.0)"
    );
    // A rejected model keeps its CLI's version and warning in view.
    app.seat_mut("codex").unwrap().model_failed = Some("unknown model".into());
    type_line(&mut app, "/status");
    assert_eq!(
        last_text(&app).lines().nth(1).unwrap(),
        "codex: unavailable: unknown model; CLI found (codex-cli 99.0.0), login and model not \
         checked; warning: untested version (tested: 0.171.0)"
    );
    // A tested version as part of another one is not that version.
    assert!(
        crate::domain::cli::Kind::Claude
            .found("2.1.3320 (Claude Code)")
            .contains("warning: untested version")
    );
}

#[test]
fn a_paste_goes_into_the_input_and_is_not_sent() {
    let mut app = App::default();
    let effects = app.update(Event::Paste("first\r\nsecond\rthird".into()));
    assert!(effects.is_empty());
    assert_eq!(app.input, "first\nsecond\nthird");
}

#[test]
fn a_model_failure_worded_past_the_shown_cut_is_still_recognised() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "@codex go");
    // One long line: the decisive words come after what the chat shows of it.
    let long = format!("{} model not found: gpt-x", "x".repeat(1_500));
    app.update(agent("codex", PEvent::Failed(long)));
    let shown = app
        .lines
        .iter()
        .rev()
        .find(|l| l.kind == LineKind::Error)
        .unwrap();
    assert!(
        shown.text.chars().count() < 1_500,
        "the chat shows it clipped"
    );
    assert!(
        shown.text.contains("model not found"),
        "the reason stays in view"
    );
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex again");
    assert!(started(&effects).is_empty(), "classified on the whole text");
}

#[test]
fn an_http_models_failure_never_makes_it_unavailable_whatever_its_wording() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    type_line(&mut app, "@llama go");
    // A 503 that mentions the model: transient for an HTTP provider, which has a status.
    app.update(agent(
        "llama",
        PEvent::Error("http://x 503: model backend not available".into()),
    ));
    app.update(agent("llama", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@llama again");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::StartChat { id, .. } if id == "llama")),
        "{effects:?}"
    );
}

#[test]
fn a_later_stderr_note_does_not_hide_an_earlier_model_rejection() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "@codex go");
    app.update(agent(
        "codex",
        PEvent::Failed("model not found: gpt-x".into()),
    ));
    app.update(agent(
        "codex",
        PEvent::Stderr {
            text: "(the last stderr line was too long to show)".into(),
            front_cut: false,
        },
    ));
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex again");
    assert!(
        started(&effects).is_empty(),
        "still recognised as a model failure"
    );
}

#[test]
fn a_transient_last_error_wins_over_an_earlier_recoverable_one() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "@codex go");
    // Recoverable, worded like a rejection; then the turn's real, transient failure.
    app.update(agent(
        "codex",
        PEvent::Error("model cache file not found".into()),
    ));
    app.update(agent("codex", PEvent::Failed("request timed out".into())));
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex again");
    assert_eq!(
        started(&effects),
        ["codex"],
        "a timeout leaves it available"
    );
}

#[test]
fn stderr_decides_only_when_the_turn_reported_no_error() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "@codex go");
    app.update(agent(
        "codex",
        PEvent::Stderr {
            text: "error: model gpt-x not found".into(),
            front_cut: false,
        },
    ));
    app.update(agent("codex", PEvent::Done(Outcome::Failed)));
    let effects = type_line(&mut app, "@codex again");
    assert!(
        started(&effects).is_empty(),
        "stderr alone tells a rejection"
    );
}

#[test]
fn a_grant_answers_only_the_current_writer() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    type_line(&mut app, "run the tests");
    app.update(agent("claude", bash("R1", "make test", Some("make:*"))));
    app.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let effects = app.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(answers(&effects), [("R1".to_string(), true)], "granted");
    // The writer moves to codex while claude's turn still runs.
    reload(
        &mut app,
        &DEFAULT_FILE.replacen("writer = \"claude\"", "writer = \"codex\"", 1),
    );
    let effects = app.update(agent("claude", bash("R2", "make test", None)));
    assert_eq!(
        answers(&effects),
        [("R2".to_string(), false)],
        "no longer the writer: denied at once, no card it would wait on"
    );
    assert_eq!(approval_payloads(&effects)[0]["decision"], "expired");
    assert!(!app.approving);
}

#[test]
fn a_failed_handoff_intent_sends_nothing() {
    let mut app = App::default();
    type_line(&mut app, "/handoff codex");
    let entries = vec![
        entry(&app, "user", &["claude"], "fix it"),
        entry(&app, "claude", &["user"], "fixed"),
    ];
    let effects = app.update(Event::HandoffEntries(Ok(entries)));
    assert!(
        turn_prompt(&effects, "claude").is_none(),
        "waits for the intent"
    );
    let key = effects
        .iter()
        .find_map(|e| match e {
            Effect::Record { event, link, .. } if event.payload.get("handoff").is_some() => {
                Some(link.key)
            }
            _ => None,
        })
        .unwrap();
    let effects = app.update(Event::HandoffFailed(key));
    assert!(turn_prompt(&effects, "claude").is_none(), "nothing is sent");
    assert!(
        records(&effects)
            .iter()
            .any(|e| e.payload.to_string().contains("failed")),
        "a surviving intent line is closed"
    );
    assert!(
        last_text(&app).contains("could not be recorded"),
        "{}",
        last_text(&app)
    );
}

#[test]
fn threads_report_numbers_rows_and_marks_other_checkouts() {
    assert_eq!(threads_report(&[]), "no past threads");
    let row = |title: &str, elsewhere| ThreadRow {
        id: "01ABC".into(),
        title: title.into(),
        day: "2026-12-04".into(),
        elsewhere,
    };
    assert_eq!(
        threads_report(&[row("here", false), row("there", true)]),
        "past threads (newest first); /resume <n> reopens one:\n \
         1. 2026-12-04  here\n \
         2. 2026-12-04  there  [elsewhere]"
    );
}

#[test]
fn a_note_stays_a_note_in_the_log_and_on_resume() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    for (kind, status, mark, line) in [
        ("NOTE", "shown", "(note)", LineKind::Info),
        ("ASK", "sent", "(ask)", LineKind::Handoff),
    ] {
        let mut history = past_thread(&app);
        history[3].payload = json!({"type": kind, "status": status, "prompt": "review"});
        let log = crate::log::render("test", &history, |_| 0);
        assert!(log.contains(&format!("> claude → codex {mark}")), "{log}");
        app.resume("past".into(), &history, &BTreeMap::new(), None);
        let shown = app.lines.iter().find(|l| l.text == "review").unwrap();
        assert_eq!(shown.kind, line, "{kind}");
        assert_eq!(
            shown.who.ends_with("(note)"),
            kind == "NOTE",
            "{}",
            shown.who
        );
    }
}

#[test]
fn usage_report_shows_cost_and_estimates_only_when_there() {
    assert_eq!(
        usage_report("today", Err("no file".into())),
        "usage: no file"
    );
    assert_eq!(
        usage_report("all", Ok(BTreeMap::new())),
        "usage (all): nothing yet"
    );
    let mut totals = BTreeMap::new();
    totals.insert(
        "opus".to_string(),
        transcript::Tally {
            input: 10,
            output: 2,
            ..Default::default()
        },
    );
    totals.insert(
        "luna".to_string(),
        transcript::Tally {
            input: 5,
            output: 1,
            cost_usd: 0.5,
            estimated: true,
        },
    );
    assert_eq!(
        usage_report("thread", Ok(totals)),
        "usage (thread):\nluna: 5 in, 1 out, $0.5000 (partly estimated)\nopus: 10 in, 2 out"
    );
}

const DISABLED_WRITER: &str =
    "writer=\"claude\"\n[[model]]\nid=\"claude\"\nkind=\"cli\"\ncmd=\"claude\"\nenabled=false\n";

#[test]
fn disabled_writer_not_removable() {
    for selector in ["writer", "default"] {
        let mut a = App::default();
        reload(&mut a, &DISABLED_WRITER.replacen("writer", selector, 1));
        let effects = type_line(&mut a, "/model remove claude");
        assert!(effects.is_empty(), "{selector}: {effects:?}");
        assert!(last_text(&a).contains("not removed"), "{}", last_text(&a));
        assert!(a.registry.get("claude").is_some());
    }
}

#[test]
fn readding_a_once_disabled_writer_is_read_only() {
    let mut a = App::default();
    // The owner clears the selector on purpose, then removes.
    let cleared = DISABLED_WRITER.replace("writer=\"claude\"\n", "");
    reload(&mut a, &cleared);
    remove(&mut a, "claude");
    let gone = crate::registry::remove_model(&cleared, "claude").unwrap();
    reload(&mut a, &gone);
    a.update(Event::WorktreesDone {
        ids: vec!["claude".into()],
        failed: vec![],
        report: String::new(),
    });
    let again = crate::registry::add_cli(&gone, &new_cli("claude")).unwrap();
    reload(&mut a, &again);
    assert!(a.registry.get("claude").is_some());
    assert_eq!(a.registry.writer(), None);
}

fn new_cli(id: &str) -> crate::registry::NewCli {
    crate::registry::NewCli {
        id: id.into(),
        cmd: "claude".into(),
        model: None,
        name: None,
        ask: true,
        repos: vec![],
        instance: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
    }
}

#[test]
fn a_dangling_selector_is_never_filled_by_an_add() {
    for selector in ["writer", "default"] {
        let text = format!("{selector}=\"claude\"\n");
        let refused = crate::registry::add_cli(&text, &new_cli("claude")).unwrap_err();
        assert!(refused.contains("names `claude`"), "{refused}");

        let mut a = App::default();
        reload(&mut a, &text);
        type_line(&mut a, "/model add");
        type_line(&mut a, "claude");
        type_line(&mut a, "");
        type_line(&mut a, "");
        let effects = type_line(&mut a, "y");
        assert!(
            matches!(&effects[..], [Effect::EditRegistry(FileEdit::AddCli(new))] if new.id == "claude-2"),
            "{effects:?}"
        );
    }
}

#[test]
fn rejected_removal_preserves_registry() {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    let identity = a.registry.get("llama").unwrap().identity.clone();
    a.grants.push(Grant {
        participant: "llama".into(),
        identity,
        tool: "Bash".into(),
        rule: "ls".into(),
        key: 0,
    });
    let effects = type_line(&mut a, "/model remove llama");
    assert_eq!(
        effects,
        [Effect::EditRegistry(FileEdit::Remove("llama".into()))],
        "no tombstone, denylist or cleanup yet"
    );
    // The loop's answer to a rejected edit.
    a.update(Event::Notice(
        "models.toml: not removed, nothing written".into(),
    ));
    assert!(a.registry.get("llama").is_some());
    assert_eq!(a.grants.len(), 1);
    assert!(a.removed.is_empty());
    assert!(a.lines.iter().all(|l| l.text != "removed llama"));
}

#[test]
fn a_removed_id_is_reserved_until_its_mirror_is_cleaned() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let text = crate::registry::add_cli(DEFAULT_FILE, &new_cli("claude-2")).unwrap();
    reload(&mut a, &text);
    remove(&mut a, "claude-2");
    let added_id = |a: &mut App| {
        type_line(a, "/model add");
        type_line(a, "claude");
        type_line(a, "");
        type_line(a, "");
        match &type_line(a, "y")[..] {
            [Effect::EditRegistry(FileEdit::AddCli(new))] => new.id.clone(),
            other => panic!("{other:?}"),
        }
    };
    let done = |failed: &[&str]| Event::WorktreesDone {
        ids: vec!["claude-2".into()],
        failed: failed.iter().map(|s| s.to_string()).collect(),
        report: "claude-2: …".into(),
    };
    assert_eq!(added_id(&mut a), "claude-3", "cleanup still running");
    a.update(done(&["claude-2"]));
    assert!(last_text(&a).contains("can't be reused"));
    assert_eq!(added_id(&mut a), "claude-3", "cleanup failed");
    a.update(done(&[]));
    assert_eq!(added_id(&mut a), "claude-2");
}

#[test]
fn an_unreadable_denylist_restores_no_grants_and_refuses_removal() {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    a.removed_unreadable("expected value".into());
    assert!(last_text(&a).contains("removed.json"));
    let claude = a.registry.get("claude").unwrap().identity.clone();
    let grant = transcript::EventLine {
        seq: 1,
        ts: 0,
        turn: None,
        parent: None,
        from: transcript::Party {
            id: "claude".into(),
            identity: Some(claude),
        },
        to: vec![],
        kind: transcript::Kind::Approval,
        payload: json!({"grant": {"tool": "Bash", "rule": "ls"}}),
        tokens_in: None,
        tokens_out: None,
    };
    a.resume("other".into(), &[grant], &BTreeMap::new(), None);
    assert!(a.grants.is_empty());
    assert!(type_line(&mut a, "/model remove llama").is_empty());
    assert!(a.registry.get("llama").is_some());
}

/// What the loop does for `retoken`'s edits: the written text, reloaded.
fn write_tokens(app: &mut App, mut text: String, effects: &[Effect]) -> String {
    for effect in effects {
        if let Effect::EditRegistry(FileEdit::Tokens(tokens)) = effect {
            text = crate::registry::set_instances(&text, tokens).unwrap();
        }
    }
    reload(app, &text);
    text
}

/// `/model add` of a free model named `llama`, up to the edit it asks for, applied to `text`.
fn add_llama(app: &mut App, text: &str) -> String {
    type_line(app, "/model add");
    type_line(app, "other");
    type_line(app, "https://example.org/v1");
    let effects = type_line(app, "n");
    listed(app, &effects, Ok(vec![("model-x", Some(8_000))]));
    type_line(app, "1");
    let new = added(&type_line(app, "llama"));
    crate::registry::add_model(text, &new).unwrap()
}

/// A grant line, and the sessions of claude and codex, as `app` would have saved them.
fn past_grant(app: &App, id: &str) -> transcript::EventLine {
    transcript::EventLine {
        seq: 10,
        ts: 0,
        turn: None,
        parent: None,
        from: transcript::Party {
            id: id.into(),
            identity: Some(app.registry.get(id).unwrap().identity.clone()),
        },
        to: vec![],
        kind: transcript::Kind::Approval,
        payload: json!({"grant": {"tool": "Bash", "rule": "make:*"}}),
        tokens_in: None,
        tokens_out: None,
    }
}

fn past_session(app: &App, id: &str) -> BTreeMap<String, String> {
    let identity = &app.registry.get(id).unwrap().identity;
    BTreeMap::from([(format!("{id}/{identity}"), "old-session".to_string())])
}

#[test]
fn recreated_writer_requires_fresh_grant() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "go");
    a.update(agent("claude", bash("R1", "make", Some("make:*"))));
    a.update(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    a.update(key(KeyCode::Char('a'), KeyModifiers::NONE));
    a.update(agent("claude", PEvent::Done(Outcome::Complete)));
    reload(
        &mut a,
        "[[model]]\nid=\"codex\"\nkind=\"cli\"\ncmd=\"codex\"\n",
    );
    let effects = reload(&mut a, DEFAULT_FILE);
    write_tokens(&mut a, DEFAULT_FILE.into(), &effects);
    type_line(&mut a, "again");
    let effects = a.update(agent("claude", bash("R2", "make all", None)));
    assert_eq!(answers(&effects), vec![], "recreated writer must be asked");
}

#[test]
fn a_legacy_entry_back_by_hand_gets_a_token_and_nothing_old() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let grant = past_grant(&a, "claude");
    let sessions = past_session(&a, "claude");
    let old = a.registry.get("claude").unwrap().identity.clone();
    reload(
        &mut a,
        "[[model]]\nid=\"codex\"\nkind=\"cli\"\ncmd=\"codex\"\n",
    );
    let effects = reload(&mut a, DEFAULT_FILE);
    assert!(
        matches!(&effects.iter().filter(|e| matches!(e, Effect::EditRegistry(_))).collect::<Vec<_>>()[..],
            [Effect::EditRegistry(FileEdit::Tokens(t))] if t.len() == 1 && t[0].id == "claude"),
        "only the returning entry: {effects:?}"
    );
    // Before the token is written, and if it never is: still nothing of the old one.
    a.resume("past".into(), std::slice::from_ref(&grant), &sessions, None);
    assert!(a.grants.is_empty());
    assert_eq!(a.seat_mut("claude").unwrap().session, None);
    let removed = a.removed.clone();

    let text = write_tokens(&mut a, DEFAULT_FILE.into(), &effects);
    assert_ne!(a.registry.get("claude").unwrap().identity, old);
    assert!(
        text.contains("# roundtable model registry"),
        "comments kept"
    );

    // A restart: the denylist and the written file.
    let mut b = App::default();
    b.load_removed(removed);
    reload(&mut b, &text);
    assert!(b.update(Event::Started).is_empty(), "tokened once");
    b.resume("past".into(), &[grant], &sessions, None);
    assert!(b.grants.is_empty());
    assert_eq!(b.seat_mut("claude").unwrap().session, None);
}

#[test]
fn an_entry_added_back_while_not_running_is_tokened_at_start() {
    let mut a = App::default();
    a.load_removed(
        [format!(
            "claude/{}",
            a.registry.get("claude").unwrap().identity
        )]
        .into(),
    );
    let effects = a.update(Event::Started);
    assert!(
        matches!(&effects[..], [Effect::EditRegistry(FileEdit::Tokens(t))] if t[0].id == "claude"),
        "{effects:?}"
    );
}

#[test]
fn an_untouched_legacy_entry_keeps_everything_across_reloads() {
    let mut a = App::default();
    // `twin` has codex's config, so also its identity.
    let twin = "\n[[model]]\nid=\"twin\"\nkind=\"cli\"\ncmd=\"codex\"\n";
    let text = format!("{DEFAULT_FILE}{LLAMA}{twin}");
    reload(&mut a, &text);
    let identity = a.registry.get("codex").unwrap().identity.clone();
    let grant = past_grant(&a, "codex");
    let sessions = past_session(&a, "codex");
    let history = past_thread(&a);
    let without_twin = format!("{DEFAULT_FILE}{LLAMA}");
    let effects = reload(&mut a, &without_twin);
    assert!(
        effects
            .iter()
            .all(|e| !matches!(e, Effect::EditRegistry(_)))
    );
    // The twin's tombstone is in the thread too.
    let mut tombstone = grant.clone();
    tombstone.seq = 11;
    tombstone.kind = transcript::Kind::Settle;
    tombstone.payload = json!({"removed": "twin", "identity": identity});
    let mut events = history;
    events.extend([grant, tombstone]);
    a.resume("past".into(), &events, &sessions, None);
    assert_eq!(a.registry.get("codex").unwrap().identity, identity);
    assert_eq!(a.grants.len(), 1);
    assert_eq!(
        a.seat_mut("codex").unwrap().session.as_deref(),
        Some("old-session")
    );
    assert!(!chats(&type_line(&mut a, "@llama hello"))[0].1.is_empty());
}

#[test]
fn readding_http_model() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let identity = |text: &str| {
        let registry = Registry::parse(text).unwrap();
        registry.get("llama").unwrap().identity.clone()
    };
    let first = add_llama(&mut a, DEFAULT_FILE);
    let second = add_llama(&mut a, DEFAULT_FILE);
    assert_ne!(identity(&first), identity(&second));
}

#[test]
fn recreated_chat_starts_empty_on_resume() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    let old = add_llama(&mut a, DEFAULT_FILE);
    reload(&mut a, &old);
    let mut history = past_thread(&a);
    // A checkpoint of the old entry is not restored either.
    let mut checkpoint = history[0].clone();
    checkpoint.seq = 6;
    checkpoint.kind = transcript::Kind::Status;
    checkpoint.payload = json!({"subkind": "compact", "summary": "old summary",
        "upto": {"seq": 0}, "text": "compacted"});
    history.push(checkpoint);
    remove(&mut a, "llama");
    let gone = crate::registry::remove_model(&old, "llama").unwrap();
    reload(&mut a, &gone);
    a.update(Event::WorktreesDone {
        ids: vec!["llama".into()],
        failed: vec![],
        report: String::new(),
    });
    let new = add_llama(&mut a, &gone);
    reload(&mut a, &new);
    a.resume("past".into(), &history, &BTreeMap::new(), None);
    assert!(
        chats(&type_line(&mut a, "@llama hello"))[0].1.is_empty(),
        "old history in new outbound chat"
    );
    assert!(a.seat_mut("llama").unwrap().compaction.checkpoint.is_none());
}

#[test]
fn a_reload_that_strips_or_repeats_a_token_is_not_applied() {
    let mut a = App::default();
    let entry = |id: &str, token: &str| {
        format!("[[model]]\nid=\"{id}\"\nkind=\"cli\"\ncmd=\"claude\"\n{token}")
    };
    reload(&mut a, &entry("x", "instance=\"T1\"\n"));
    let identity = a.registry.get("x").unwrap().identity.clone();
    reload(&mut a, &entry("x", ""));
    assert_eq!(a.registry.get("x").unwrap().identity, identity);
    assert!(
        last_text(&a).contains("lost its `instance` token"),
        "{}",
        last_text(&a)
    );
    let twice = entry("x", "instance=\"T1\"\n") + &entry("y", "instance=\"T1\"\n");
    assert!(Registry::parse(&twice).unwrap_err().contains("used twice"));
}

#[test]
fn model_state_reset() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "@codex go");
    a.update(agent(
        "codex",
        PEvent::Failed("model not found: gpt-x".into()),
    ));
    a.update(agent("codex", PEvent::Done(Outcome::Failed)));
    reload(
        &mut a,
        "[[model]]\nid=\"other\"\nkind=\"cli\"\ncmd=\"claude\"",
    );
    reload(
        &mut a,
        &DEFAULT_FILE.replace(
            "id = \"codex\"",
            "id = \"codex\"\ninstance = \"01ARZ3NDEKTSV4RRFFQ69G5FAV\"",
        ),
    );
    assert_eq!(started(&type_line(&mut a, "@codex go")), ["codex"]);
}

#[test]
fn an_unreadable_denylist_refuses_a_reload_that_drops_a_model() {
    let mut a = App::default();
    reload(&mut a, &format!("{DEFAULT_FILE}{LLAMA}"));
    a.removed_unreadable("expected value".into());
    let effects = reload(&mut a, DEFAULT_FILE);
    assert!(effects.is_empty(), "{effects:?}");
    assert!(a.registry.get("llama").is_some());
    assert!(
        last_text(&a)
            .ends_with("put the entry back, fix removed.json, restart, then remove the model"),
        "{}",
        last_text(&a)
    );
    assert!(
        last_text(&a).contains("drops model `llama`"),
        "{}",
        last_text(&a)
    );
    // Other edits still apply.
    reload(
        &mut a,
        &format!("{DEFAULT_FILE}{LLAMA}").replacen(
            "cmd = \"codex\"",
            "cmd = \"codex\"\nmodel = \"m\"",
            1,
        ),
    );
    assert_eq!(a.registry.get("codex").unwrap().model.as_deref(), Some("m"));
}

#[test]
fn a_repointed_or_removed_model_starts_its_token_count_again() {
    let repointed = DEFAULT_FILE.replacen("cmd = \"codex\"", "cmd = \"codex\"\nmodel = \"m\"", 1);
    let gone = "[[model]]\nid=\"claude\"\nkind=\"cli\"\ncmd=\"claude\"\n";
    for next in [repointed.as_str(), gone] {
        let mut a = App::default();
        reload(&mut a, DEFAULT_FILE);
        a.seat_mut("codex").unwrap().thread_tokens = (5, 2);
        reload(&mut a, DEFAULT_FILE);
        assert_eq!(
            a.seat_mut("codex").unwrap().thread_tokens,
            (5, 2),
            "unchanged"
        );
        reload(&mut a, next);
        assert_eq!(a.seat_mut("codex").unwrap().thread_tokens, (0, 0), "{next}");
    }
}

/// One finished exchange with `x` and a grant it was given, as `app` would have saved them.
fn past_exchange_and_grant(app: &App) -> Vec<transcript::EventLine> {
    let grant = past_grant(app, "x");
    let x = grant.from.clone();
    let mut sent = grant.clone();
    sent.seq = 1;
    sent.to = vec![x.clone()];
    sent.kind = transcript::Kind::Delivery;
    sent.payload = json!({"status": "sent", "text": "q"});
    let mut reply = grant.clone();
    reply.seq = 2;
    reply.kind = transcript::Kind::Msg;
    reply.payload = json!({"text": "a", "status": "complete"});
    vec![sent, reply, grant]
}

/// Grants, `x`'s session and `x`'s history: all there, or all empty.
fn assert_x_has(app: &mut App, everything: bool, when: &str) {
    let grants = !app.grants.is_empty();
    let seat = app.seat_mut("x").unwrap();
    let state = (grants, seat.session.is_some(), !seat.history.is_empty());
    assert_eq!(state, (everything, everything, everything), "{when}");
}

const X: &str = "[[model]]\nid=\"x\"\nkind=\"cli\"\ncmd=\"claude\"\n";

#[test]
fn a_tokenless_entry_back_with_an_older_config_restores_nothing() {
    let mut a = App::default();
    reload(&mut a, X);
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, true, "before");
    // Repointed, removed, then added back as it was, and the token is never written.
    reload(&mut a, &format!("{X}model=\"other\"\n"));
    reload(&mut a, "");
    reload(&mut a, X);
    assert_x_has(&mut a, false, "live, before the token");
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, false, "resumed, before the token");
}

#[test]
fn a_tokened_entry_under_a_removed_id_keeps_its_own() {
    let mut a = App::default();
    reload(&mut a, X);
    reload(&mut a, "");
    reload(&mut a, &format!("{X}instance=\"T2\"\n"));
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, true, "its own thread");
    // The very entry that was removed, token and all, is still the removed one.
    reload(&mut a, "");
    reload(&mut a, &format!("{X}instance=\"T2\"\n"));
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, false, "removed identity");
}

#[test]
fn a_removed_token_pasted_back_with_an_older_config_restores_nothing() {
    let entry = format!("{X}instance=\"T1\"\n");
    let mut a = App::default();
    reload(&mut a, &entry);
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    reload(&mut a, &format!("{entry}model=\"other\"\n"));
    reload(&mut a, "");
    let removed = a.removed.clone();
    reload(&mut a, &entry);
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, false, "same run");
    // The next run knows it from `removed.json` alone.
    let mut b = App::default();
    b.load_removed(removed);
    reload(&mut b, &entry);
    b.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut b, false, "after a restart");
}

#[test]
fn a_tombstone_drops_every_earlier_grant_of_its_id() {
    let mut a = App::default();
    reload(&mut a, X);
    let mut history = past_exchange_and_grant(&a);
    let mut tombstone = history[0].clone();
    tombstone.seq = 11;
    tombstone.kind = transcript::Kind::Settle;
    tombstone.payload = json!({"removed": "x", "identity": "a-later-config"});
    history.push(tombstone);
    a.resume("past".into(), &history, &BTreeMap::new(), None);
    assert!(a.grants.is_empty());
}

#[test]
fn older_forms_of_removed_json_are_still_honoured() {
    let mut a = App::default();
    reload(&mut a, X);
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    let identity = a.registry.get("x").unwrap().identity.clone();
    // A plain identity denies grants; `id/identity` retires the entry.
    for (record, rest) in [(identity.clone(), true), (format!("x/{identity}"), false)] {
        let saved = serde_json::to_string(&[record]).unwrap();
        a.load_removed(serde_json::from_str(&saved).unwrap());
        a.resume("past".into(), &history, &sessions, None);
        assert!(a.grants.is_empty(), "{saved}");
        let seat = a.seat_mut("x").unwrap();
        assert_eq!(
            (seat.session.is_some(), !seat.history.is_empty()),
            (rest, rest),
            "{saved}"
        );
    }
}

#[test]
fn a_retired_token_pasted_back_is_replaced_and_keeps_what_follows() {
    let entry = format!("{X}instance=\"T1\"\n");
    let mut a = App::default();
    reload(&mut a, &entry);
    let old = a.registry.get("x").unwrap().identity.clone();
    reload(&mut a, "# gone\n");
    let effects = reload(&mut a, &entry);
    let text = write_tokens(&mut a, entry, &effects);
    let p = a.registry.get("x").unwrap().clone();
    assert_ne!(p.instance.as_deref(), Some("T1"), "{}", last_text(&a));
    assert_ne!(p.identity, old);
    assert!(a.retoken().is_empty(), "no loop");
    // What the fresh entry does from now on survives a restart and `/resume`.
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    let mut b = App::default();
    b.load_removed(a.removed.clone());
    reload(&mut b, &text);
    assert!(b.update(Event::Started).is_empty());
    b.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut b, true, "after the new token");
}

#[test]
fn a_reload_that_swaps_a_token_is_not_applied() {
    let mut a = App::default();
    reload(&mut a, &format!("{X}instance=\"T1\"\n"));
    reload(&mut a, &format!("{X}instance=\"T2\"\n"));
    assert_eq!(a.registry.get("x").unwrap().instance.as_deref(), Some("T1"));
    assert!(
        last_text(&a).contains("in place of its `instance` token"),
        "{}",
        last_text(&a)
    );
}

#[test]
fn two_returning_models_are_tokened_in_one_edit() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    reload(&mut a, "# gone\n");
    let effects = reload(&mut a, DEFAULT_FILE);
    let edits: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::EditRegistry(FileEdit::Tokens(t)) => Some(t.len()),
            _ => None,
        })
        .collect();
    assert_eq!(edits, [2]);
}

#[test]
fn a_model_added_back_shows_none_of_the_old_token_counts() {
    let mut a = App::default();
    reload(&mut a, DEFAULT_FILE);
    type_line(&mut a, "@codex go");
    let mut old = past_grant(&a, "codex");
    old.kind = transcript::Kind::Msg;
    old.payload = json!({"text": "a", "status": "complete"});
    (old.tokens_in, old.tokens_out) = (Some(5), Some(2));
    reload(
        &mut a,
        "[[model]]\nid=\"other\"\nkind=\"cli\"\ncmd=\"claude\"\n",
    );
    let effects = reload(&mut a, DEFAULT_FILE);
    write_tokens(&mut a, DEFAULT_FILE.into(), &effects);
    // The removed model's turn ends late.
    a.update(agent("codex", usage(7, 3)));
    a.update(agent("codex", PEvent::Done(Outcome::Complete)));
    assert_eq!(a.seat_mut("codex").unwrap().thread_tokens, (0, 0), "late");
    a.resume("past".into(), &[old], &BTreeMap::new(), None);
    assert_eq!(
        a.seat_mut("codex").unwrap().thread_tokens,
        (0, 0),
        "resumed"
    );
}

#[test]
fn a_retired_entry_takes_no_turns_until_its_token_is_applied() {
    let mut a = App::default();
    reload(&mut a, X);
    reload(&mut a, "# gone\n");
    let effects = reload(&mut a, X);
    // The write failed, so the token was never applied.
    assert!(started(&type_line(&mut a, "@x go")).is_empty());
    assert!(
        last_text(&a).contains("new `instance` token could not be written"),
        "{}",
        last_text(&a)
    );
    assert!(a.everyone().is_empty());
    write_tokens(&mut a, X.into(), &effects);
    assert_eq!(started(&type_line(&mut a, "@x go")), ["x"]);
}

#[test]
fn an_unreadable_denylist_restores_no_history_or_session_but_shows_the_chat() {
    let mut a = App::default();
    reload(&mut a, X);
    let history = past_exchange_and_grant(&a);
    let sessions = past_session(&a, "x");
    a.removed_unreadable("expected value".into());
    a.resume("past".into(), &history, &sessions, None);
    assert_x_has(&mut a, false, "unknown what was removed");
    assert!(a.lines.iter().any(|l| l.who.trim() == "x" && l.text == "a"));
}

fn usage(input: u64, output: u64) -> PEvent {
    PEvent::Usage {
        input,
        output,
        cost_usd: None,
        estimated: false,
    }
}

#[test]
fn a_turns_usage_belongs_to_the_model_that_ran_it() {
    let mut app = App::default();
    let config = |m: &str| {
        DEFAULT_FILE.replace(
            "role = \"lead\"",
            &format!("role = \"lead\"\nmodel = \"{m}\""),
        )
    };
    reload(&mut app, &config("first"));
    let first = app.registry.get("claude").unwrap().identity.clone();

    // A normal turn is counted, under its model.
    type_line(&mut app, "go");
    app.update(agent("claude", usage(5, 2)));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
    assert_eq!(records(&effects)[0].payload["model"], "first");
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (5, 2));

    // Repointed while the turn runs: still the first model's and destination's usage.
    type_line(&mut app, "again");
    app.update(agent("claude", usage(7, 3)));
    reload(&mut app, &config("second"));
    let effects = app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    let reply = records(&effects)[0];
    assert_eq!(reply.payload["model"], "first");
    assert_eq!(reply.from.identity.as_ref(), Some(&first));
    assert_eq!((reply.tokens_in, reply.tokens_out), (Some(7), Some(3)));
    assert_eq!(
        app.seat_mut("claude").unwrap().thread_tokens,
        (0, 0),
        "the replacement starts from zero"
    );
}

#[test]
fn switching_back_shows_the_earlier_destinations_total_again() {
    let config = |m: &str| {
        DEFAULT_FILE.replace(
            "role = \"lead\"",
            &format!("role = \"lead\"\nmodel = \"{m}\""),
        )
    };
    let mut app = App::default();
    let mut events = vec![];
    for (model, tokens, total) in [
        ("first", (5, 2), (5, 2)),
        ("second", (7, 3), (7, 3)),
        ("first", (1, 1), (6, 3)),
        ("second", (1, 1), (8, 4)),
    ] {
        reload(&mut app, &config(model));
        type_line(&mut app, "go");
        app.update(agent("claude", usage(tokens.0, tokens.1)));
        let effects = app.update(agent("claude", PEvent::Done(Outcome::Complete)));
        assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, total);
        let mut line = past_grant(&app, "claude");
        line.kind = transcript::Kind::Msg;
        line.payload = records(&effects)[0].payload.clone();
        (line.tokens_in, line.tokens_out) = (Some(tokens.0), Some(tokens.1));
        events.push(line);
    }
    // A turn that ends after the switch is its own destination's.
    type_line(&mut app, "go");
    app.update(agent("claude", usage(10, 10)));
    reload(&mut app, &config("first"));
    app.update(agent("claude", PEvent::Done(Outcome::Interrupted)));
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (6, 3));
    reload(&mut app, &config("second"));
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (18, 14));

    // `/resume` counts the same way, and its totals follow a switch too.
    app.resume("past".into(), &events, &BTreeMap::new(), None);
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (8, 4));
    reload(&mut app, &config("first"));
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (6, 3));
    // A new thread has no totals, whichever destination.
    type_line(&mut app, "/clear");
    reload(&mut app, &config("second"));
    assert_eq!(app.seat_mut("claude").unwrap().thread_tokens, (0, 0));
}

#[test]
fn resume_counts_only_the_current_destinations_tokens() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    // One reply of the unchanged endpoint and one of an old one, 3 in and 1 out each.
    let history = past_thread(&app);
    app.resume("past".into(), &history, &BTreeMap::new(), None);
    assert_eq!(app.seat_mut("llama").unwrap().thread_tokens, (3, 1));
}

#[test]
fn only_the_current_compaction_run_is_counted() {
    let mut app = App::default();
    reload(&mut app, &format!("{DEFAULT_FILE}{LLAMA}"));
    exchange(&mut app, "hi", "hello");
    type_line(&mut app, "/compact llama");
    let stale = run_key(&app, "llama");
    assert_ne!(stale, 0);
    type_line(&mut app, "/clear");
    app.update(compacted(stale, 7, Ok("old")));
    assert_eq!(app.seat_mut("llama").unwrap().thread_tokens, (0, 0));

    // A failed run of this thread still cost its tokens, and so does a good one.
    exchange(&mut app, "hi", "hello");
    for (result, total) in [(Err("cut off"), (100, 20)), (Ok("short"), (200, 40))] {
        type_line(&mut app, "/compact llama");
        let key = run_key(&app, "llama");
        app.update(compacted(key, 7, result));
        assert_eq!(app.seat_mut("llama").unwrap().thread_tokens, total);
    }
}

#[test]
fn different_providers_keep_their_own_plan_windows() {
    let mut app = App::default();
    reload(&mut app, DEFAULT_FILE);
    for (id, percent) in [("claude", 20.0), ("codex", 21.0)] {
        type_line(&mut app, &format!("@{id} go"));
        app.update(agent(
            id,
            PEvent::Limits(crate::domain::limits::Limits {
                five_hour: Some(crate::domain::limits::Window {
                    used_percent: percent,
                    resets_at: 500,
                    blocked: false,
                }),
                weekly: None,
                seen_at: 1,
                limited_until: None,
                identity: None,
            }),
        ));
    }
    let agents = app.cli_agents();
    let agents: Vec<&str> = agents.iter().map(String::as_str).collect();
    let report = crate::domain::limits::report(&agents, &app.shown_limits(), 2000, |_| 0);
    assert!(
        report.contains("5h 20%") && report.contains("5h 21%"),
        "{report}"
    );
}
