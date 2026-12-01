use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A loop runtime over a fresh data folder, with no checkout lock.
fn runtime(root: &std::path::Path) -> Runtime {
    Runtime {
        store: Store::open(root).unwrap(),
        thread: None,
        keys: HashMap::new(),
        viewing: None,
        approvals: HashMap::new(),
        sessions: BTreeMap::new(),
        turn_cwd: HashMap::new(),
        checkout_error: None,
        cleaning: HashSet::new(),
        syncs: Arc::new(()),
        launch_sub: Some(PathBuf::new()),
        turns: HashMap::new(),
        cwd: root.into(),
        checkout: root.into(),
        lock: None,
        writers: HashMap::new(),
        data_root: root.into(),
        secrets: vec![],
        ask_socket: root.join("ask.sock"),
        ask_tokens: HashMap::new(),
        ask_files: HashMap::new(),
        pending_asks: HashMap::new(),
        next_ask: 1,
        redactors: HashMap::new(),
        threads_changed: false,
        outside_repo: true,
        models_path: root.join("models.toml"),
        models_hash: None,
        checked: HashMap::new(),
    }
}

#[test]
fn log_reads_a_thread_resumed_from_another_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let mut thread = rt.store.create_thread("elsewhere", other.path()).unwrap();
    let mut app = App::default();
    for code in [KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Enter] {
        for effect in app.update(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))) {
            if let Effect::Record { event, durable, .. } = effect {
                thread.append(event, durable).unwrap();
            }
        }
    }
    drop(thread);
    assert!(matches!(
        rt.resume(Some("1")),
        Event::Resumed {
            elsewhere: Some(_),
            ..
        }
    ));
    assert!(rt.thread.is_none(), "never opened for writing");
    let path = rt.write_log().unwrap().expect("the shown thread is logged");
    let text = fs::read_to_string(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(text.starts_with("# elsewhere · "), "{text}");
}

#[test]
fn paging_moves_the_view_even_with_a_line_selected() {
    let mut app = App::default();
    for n in 0..40 {
        app.note(format!("line {n}"), false);
    }
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    // Draws as the loop does, feeding back where the chat was shown; returns the title.
    let draw = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        let mut shown = 0;
        terminal.draw(|frame| shown = ui::draw(frame, app)).unwrap();
        app.update(Event::Viewport(shown));
        terminal.backend().buffer().content[..60]
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    app.update(key(KeyCode::Esc));
    assert!(!draw(&mut app).contains("scrolled up"));
    app.update(key(KeyCode::PageUp));
    assert!(draw(&mut app).contains("scrolled up 10 lines"));
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    assert!(draw(&mut app).contains("scrolled up 20 lines"));
    // Moving the selection brings it back into view.
    app.update(key(KeyCode::Char('G')));
    assert!(!draw(&mut app).contains("scrolled up"));
    // The selection above the view, then PgUp: further up, never back down.
    for _ in 0..25 {
        app.update(key(KeyCode::Char('k')));
    }
    let before = draw(&mut app);
    let up = |t: &str| {
        t.split("scrolled up ")
            .nth(1)
            .and_then(|r| r.split(' ').next()?.parse::<u16>().ok())
            .unwrap_or(0)
    };
    app.update(key(KeyCode::PageUp));
    assert!(up(&draw(&mut app)) > up(&before), "{before}");
    // gg then PgDn before any redraw: the PgDn is not lost.
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::PageDown));
    let top = up(&draw(&mut app));
    assert!(top > 0, "drawn once: at the top");
    assert_eq!(
        up(&draw(&mut app)),
        top - 10,
        "the PgDn is applied once the top is known"
    );
    app.update(key(KeyCode::Char('G')));
    draw(&mut app);
    // At the top after gg, PgDn comes down at once.
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    let top = up(&draw(&mut app));
    app.update(key(KeyCode::PageDown));
    assert_eq!(up(&draw(&mut app)), top - 10);
}

#[test]
fn log_folders_differ_for_paths_that_differ_only_in_non_utf8_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let a = Path::new(std::ffi::OsStr::from_bytes(b"/data/\xff"));
    let b = Path::new(std::ffi::OsStr::from_bytes(b"/data/\xfe"));
    assert_eq!(
        a.display().to_string(),
        b.display().to_string(),
        "lossy alike"
    );
    assert_ne!(log_dir(a), log_dir(b));
}

#[test]
fn a_chat_longer_than_u16_rows_still_shows_its_newest_line() {
    let mut app = App::default();
    for n in 0..70_000 {
        app.note(format!("line {n}"), false);
    }
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::NONE,
    )));
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("line 69999"), "the newest line is on screen");
    assert!(!text.contains("scrolled up"));
    // From the very top, PgDn moves ten rows, not thousands.
    let mut shown = 0;
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    terminal
        .draw(|frame| shown = ui::draw(frame, &app))
        .unwrap();
    app.update(Event::Viewport(shown));
    app.update(key(KeyCode::PageDown));
    terminal
        .draw(|frame| shown = ui::draw(frame, &app))
        .unwrap();
    let top_row: String = terminal.backend().buffer().content[60..120]
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(top_row.contains("line 10 "), "{top_row}");
    // One entry alone past u16::MAX rows: its last line still shows at the bottom.
    let mut app = App::default();
    let huge: Vec<String> = (0..70_000).map(|n| format!("row {n}")).collect();
    app.note(huge.join("\n"), false);
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(
        text.contains("row 69999"),
        "the end of the huge entry is on screen"
    );
}

#[test]
fn g_shows_the_end_of_a_last_reply_taller_than_the_pane() {
    let mut app = App::default();
    app.note("first".into(), false);
    let tall: Vec<String> = (0..50).map(|n| format!("row {n}")).collect();
    app.note(tall.join("\n"), false);
    let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    app.update(key('k'));
    app.update(key('G'));
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("row 49"), "the reply's end, not its start");
    assert!(!text.contains("scrolled up"));
}

#[test]
fn one_unbroken_line_past_u16_rows_shows_its_end() {
    let mut app = App::default();
    app.note(format!("{}END", "a".repeat(58 * 70_000)), false);
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("END"));
}

#[test]
fn g_in_a_huge_thread_list_shows_the_picked_thread() {
    let mut app = App::default();
    app.update(Event::Threads(
        (0..70_000)
            .map(|n| roundtable::app::ThreadRow {
                id: format!("{n}"),
                title: format!("thread {n}"),
                day: "2026-11-25".into(),
                elsewhere: false,
            })
            .collect(),
    ));
    app.update(Event::Resize(130));
    let key = |c| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Char('h')));
    app.update(key(KeyCode::Char('G')));
    let screen = render(&app, 130, 14);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("thread 69999"));
}

#[test]
fn an_interrupt_meant_for_the_editor_does_not_kill_roundtable() {
    let file = Path::new("/dev/null");
    let sh = |script: &str| vec!["sh".to_string(), "-c".into(), script.into()];
    // The "editor" interrupts roundtable (its parent): ignored while the guard is held.
    let guard = InterruptGuard::hold();
    assert_eq!(run_editor(&sh("kill -INT $PPID; exit 0"), file), Ok(()));
    // The editor itself still gets the default action.
    let err = run_editor(&sh("kill -INT $$; sleep 5"), file).unwrap_err();
    assert!(err.contains("exited with"), "{err}");
    drop(guard);
}

#[test]
fn keys_are_hidden_inside_serialized_tool_input_too() {
    let key = "ab\"cd\\efgh-SECRET";
    let input = serde_json::json!({ "command": key }).to_string();
    let shown = redact_text(input, &[(key.into(), "keyring:k".into())]);
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.contains("[redacted:keyring:k]"), "{shown}");
}

#[test]
fn log_writes_the_thread_to_an_owner_only_temp_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    assert!(rt.write_log().unwrap().is_none(), "no thread yet");
    let mut app = App::default();
    for code in [KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Enter] {
        for effect in app.update(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))) {
            if let Effect::Record {
                event,
                durable,
                link,
            } = effect
            {
                rt.record(event, durable, link).unwrap();
            }
        }
    }
    let path = rt.write_log().unwrap().expect("a file");
    let text = fs::read_to_string(&path).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    fs::remove_file(&path).unwrap();
    assert!(text.starts_with("# hi · "), "{text}");
    assert!(text.contains("\n\nhi\n"), "{text}");
    assert_eq!(mode, 0o600);
    assert!(path.starts_with(log_dir(dir.path())));
    // Something the owner saved beside it is never treated as a snapshot.
    let notes = log_dir(dir.path()).join("notes.md");
    fs::write(&notes, "mine").unwrap();
    assert!(log_files(dir.path()).all(|f| f != notes));
    fs::remove_file(&notes).unwrap();
    // Another spelling of the same data folder (a symlink) names the same log folder.
    let link = tempfile::tempdir().unwrap();
    let alias = link.path().join("alias");
    std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
    assert_eq!(log_dir(&alias), log_dir(dir.path()));
    assert!(log_files(dir.path()).all(|f| f != path));
    assert!(
        log_files(Path::new("/elsewhere")).all(|f| !f.starts_with(log_dir(dir.path()))),
        "another data folder's files are never listed"
    );
}

#[test]
fn records_carry_turn_and_parent_as_written_seqs() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let mut app = App::default();
    let write = |effects: Vec<Effect>, rt: &mut Runtime| {
        for effect in effects {
            if let Effect::Record {
                event,
                durable,
                link,
            } = effect
            {
                rt.record(event, durable, link).unwrap();
            }
        }
    };
    // A status line first, so seqs and App keys can't line up by accident.
    rt.record(transcript::settle_event(), true, Link::default())
        .unwrap();
    let mut typed = vec![];
    for code in [KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Enter] {
        typed.extend(app.update(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))));
    }
    write(typed, &mut rt);
    write(
        app.update(Event::Agent(
            "claude".into(),
            roundtable::agent::PEvent::Done(roundtable::agent::Outcome::Complete),
        )),
        &mut rt,
    );
    let events = rt.thread.as_ref().unwrap().events().unwrap();
    let by_kind = |kind| events.iter().find(|e| e.kind == kind).unwrap();
    let msg = events
        .iter()
        .find(|e| e.kind == transcript::Kind::Msg && e.from.id == "user")
        .unwrap();
    let delivery = by_kind(transcript::Kind::Delivery);
    let reply = events
        .iter()
        .find(|e| e.kind == transcript::Kind::Msg && e.from.id == "claude")
        .unwrap();
    assert_eq!((msg.turn, msg.parent), (None, None));
    assert_eq!(
        (delivery.turn, delivery.parent),
        (Some(msg.seq), Some(msg.seq))
    );
    assert_eq!(
        (reply.turn, reply.parent),
        (Some(msg.seq), Some(delivery.seq))
    );
}

fn render(app: &App, width: u16, height: u16) -> TestBackend {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, app);
        })
        .unwrap();
    terminal.backend().clone()
}

#[test]
fn draws_the_completion_popup_and_a_scrolled_view() {
    let mut app = App::default();
    for c in "/mo".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    insta::assert_snapshot!("popup", render(&app, 60, 12));
    let mut app = App::default();
    for n in 0..12 {
        app.note(format!("line {n}"), false);
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::PageUp,
        KeyModifiers::NONE,
    )));
    insta::assert_snapshot!("scrolled", render(&app, 60, 9));
}

#[test]
fn the_ask_socket_path_always_fits() {
    assert_eq!(
        ask_socket_path(Path::new("/d")).unwrap(),
        Path::new("/d/ask.sock")
    );
    let long = Path::new("/").join("x".repeat(150));
    let path = ask_socket_path(&long).unwrap();
    assert!(path.as_os_str().len() < 100, "{}", path.display());
    assert!(path.ends_with("ask.sock"));
}

#[test]
fn resume_picks_by_number_or_unambiguous_id_prefix() {
    let meta = |id: &str| roundtable::transcript::Meta {
        id: id.into(),
        title: id.into(),
        created_at: 0,
        checkout: "/".into(),
        parent_id: None,
        fork_event: None,
    };
    let threads = [meta("01AAA"), meta("01AAB"), meta("01BCC")];
    assert_eq!(pick_thread(&threads, "2").unwrap().id, "01AAB");
    assert!(pick_thread(&threads, "9").is_none());
    assert!(pick_thread(&threads, "0").is_none());
    assert_eq!(
        pick_thread(&threads, "01b").unwrap().id,
        "01BCC",
        "case-insensitive"
    );
    assert!(
        pick_thread(&threads, "01AA").is_none(),
        "ambiguous picks nothing"
    );
}

#[test]
fn draws_three_panes_when_wide_and_one_when_narrow() {
    let mut app = App::default();
    app.update(Event::Threads(vec![
        roundtable::app::ThreadRow {
            id: "01A".into(),
            title: "fix the login bug".into(),
            day: "2026-11-25".into(),
            elsewhere: false,
        },
        roundtable::app::ThreadRow {
            id: "01B".into(),
            title: "review in another repo".into(),
            day: "2026-11-24".into(),
            elsewhere: true,
        },
    ]));
    for c in "@claude check with codex".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    let asked = app.update(Event::Asked {
        ask: 1,
        caller: "claude".into(),
        to: "codex".into(),
        prompt: "is the **fix** right?\nline two".into(),
        kind: "ASK".into(),
        request: String::new(),
    });
    // The loop writes the ask, then the ask is acknowledged and dispatched (ADR 0035).
    let saved = asked.iter().find_map(|e| match e {
        Effect::Record { link, .. } => Some(link.key),
        _ => None,
    });
    app.update(Event::AskSaved(saved.expect("the ask is recorded")));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Message("Yes, `ok`.".into()),
    ));
    // Esc to Normal mode, k up to the handoff, Enter expands it (ADR 0015).
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    let handoff = app
        .lines
        .iter()
        .position(|l| l.kind == roundtable::app::LineKind::Handoff)
        .unwrap();
    while app.selected_line != Some(handoff) {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    insta::assert_snapshot!("wide", render(&app, 130, 14));
    insta::assert_snapshot!("narrow", render(&app, 80, 14));
}

#[test]
fn draws_the_empty_table() {
    insta::assert_snapshot!(render(&App::default(), 60, 8));
}

#[test]
fn draws_a_conversation_scrolled_to_the_newest_line() {
    let mut app = App::default();
    for c in "@all review the plan".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Tool("cat CLAUDE.md".into()),
    ));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Message("Looks fine.".into()),
    ));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Done(Outcome::Complete),
    ));
    app.update(Event::Agent(
        "claude".into(),
        PEvent::TextDelta("Two notes:\n1. a".into()),
    ));
    insta::assert_snapshot!(render(&app, 60, 10));
}

/// The screen and where the cursor ended up.
fn render_with_cursor(app: &App, width: u16, height: u16) -> (TestBackend, (u16, u16)) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, app);
        })
        .unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    (terminal.backend().clone(), (cursor.x, cursor.y))
}

#[test]
fn a_long_prompt_wraps_and_keeps_the_cursor_in_view() {
    let mut app = App::default();
    let prompt = "please review the writer lock and tell me whether a crash mid-turn leaves the marker behind";
    for c in prompt.chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    let (screen, cursor) = render_with_cursor(&app, 60, 12);
    insta::assert_snapshot!("long_input", screen);
    // "> " + 91 characters in 58 columns: 58 on the first row, 35 on the second.
    assert_eq!(cursor, (36, 9));
}

#[test]
fn a_tall_prompt_shows_its_last_rows() {
    let mut app = App::default();
    let text = (1..=12)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.update(Event::Paste(text));
    let (screen, cursor) = render_with_cursor(&app, 60, 16);
    insta::assert_snapshot!("tall_input", screen);
    assert_eq!(cursor, (8, 13));
}

#[test]
fn a_paste_goes_into_the_input_and_is_not_sent() {
    let mut app = App::default();
    let effects = app.update(Event::Paste("first\r\nsecond\rthird".into()));
    assert!(effects.is_empty());
    assert_eq!(app.input, "first\nsecond\nthird");
}
