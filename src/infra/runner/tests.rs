use super::*;
use crate::app::{KeyCode, KeyEvent, KeyModifiers};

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
        quiet_lock: None,
        in_git: false,
        writers: HashMap::new(),
        data_root: root.into(),
        secrets: vec![],
        env_keys: Arc::default(),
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
        models_refused: false,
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
            crate::agent::PEvent::Done(crate::agent::Outcome::Complete),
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
    let meta = |id: &str| crate::transcript::Meta {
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
fn another_providers_key_across_the_old_cut_is_redacted_whole() {
    let key = "sk-other-provider-0123456789";
    let secrets = vec![(key.to_string(), "env:B".to_string())];
    // The adapter now passes the provider text whole; the key sits where the old cut was.
    let text = format!("http://x 401: {} {key} tail", "x".repeat(285));
    let shown = shown(text, &secrets);
    assert!(!shown.contains("sk-other"), "no piece of the key: {shown}");
    assert!(shown.contains("[redacted:env:B]"), "{shown}");
}

#[test]
fn a_key_that_starts_another_never_breaks_the_longer_one() {
    let root = tempfile::tempdir().unwrap();
    let mut rt = runtime(root.path());
    rt.add_secret("sk-abc".into(), "env:SHORT".into());
    rt.add_secret("sk-abc-longer-0123".into(), "env:LONG".into());
    let shown = shown("echo sk-abc-longer-0123 and sk-abc".into(), &rt.secrets);
    assert_eq!(shown, "echo [redacted:env:LONG] and [redacted:env:SHORT]");
}

#[test]
fn a_cut_front_never_shows_the_end_of_a_key() {
    let root = tempfile::tempdir().unwrap();
    let mut rt = runtime(root.path());
    rt.add_secret("sk-live-0123456789".into(), "env:K".into());
    let mut local = std::collections::VecDeque::new();
    let cut = |text: &str| crate::agent::PEvent::Stderr {
        text: text.into(),
        front_cut: true,
    };
    let out = rt.redact_output("codex", cut("456789 model gpt-x not found"), &mut local);
    assert_eq!(out, Some(cut("… model gpt-x not found")));
    // A cut line that starts with a whole key: redacted, not stripped into a piece.
    let out = rt.redact_output("codex", cut("sk-live-0123456789 rest"), &mut local);
    assert_eq!(out, Some(cut("…[redacted:env:K] rest")));
    // A real error that starts with an ellipsis is not a cut: left alone.
    let out = rt.redact_output(
        "codex",
        roundtable_error("…model gpt-x not found"),
        &mut local,
    );
    assert_eq!(out, Some(roundtable_error("…model gpt-x not found")));
}

fn roundtable_error(text: &str) -> crate::agent::PEvent {
    crate::agent::PEvent::Error(text.into())
}

#[test]
fn env_keys_are_hidden_and_kept_from_cli_turns_before_their_first_use() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    // A name no other test uses: the environment is shared by the test threads.
    let var = "ROUNDTABLE_TEST_SEC001_KEY";
    let registry = Registry::parse(&format!(
        "[[model]]\nid = \"free\"\nkind = \"openai\"\nbase_url = \"https://example.com/v1\"\n\
         model = \"m\"\nkey = \"env:{var}\"\n"
    ))
    .unwrap();
    let lookup = |r: &str| match r.strip_prefix("env:") {
        Some(v) if v == var => Ok("sk-test-sec001-value".to_string()),
        _ => Err("unset".to_string()),
    };
    rt.track_env_keys_with(&registry, lookup);
    rt.track_env_keys_with(&registry, lookup);
    assert_eq!(
        *rt.env_keys.read().unwrap(),
        vec![var.to_string()],
        "named once"
    );
    assert_eq!(
        redact_text("leaked: sk-test-sec001-value".into(), &rt.secrets),
        format!("leaked: [redacted:env:{var}]")
    );
}

#[test]
fn an_unfinished_writer_above_locks_edits_first_and_quiet_clears_it() {
    let data = tempfile::tempdir().unwrap();
    let tree = tempfile::tempdir().unwrap();
    let parent = tree.path().canonicalize().unwrap();
    let child = parent.join("repo");
    std::fs::create_dir(&child).unwrap();
    let own = writer_lock::folder_lock(&child, data.path());
    assert!(matches!(
        next_crash(&child, data.path(), &own),
        (None, None)
    ));

    // A writer in the parent folder crashed: it may still be editing the child.
    let above = writer_lock::folder_lock(&parent, data.path());
    drop(
        above
            .begin(&writer_lock::marker_for("T1", data.path()))
            .unwrap(),
    );
    let (Some(EditLock::Crashed { text, key }), Some(quiet)) =
        next_crash(&child, data.path(), &own)
    else {
        panic!("the parent's crash is not seen")
    };
    assert!(text.contains(&parent.display().to_string()), "{text}");
    assert_eq!(quiet, above);
    quiet.clear(&key).unwrap();
    assert!(matches!(
        next_crash(&child, data.path(), &own),
        (None, None)
    ));
}

/// `/quiet` through the runtime: each marker is confirmed on its own, and edits stay locked
/// until the last one is gone.
#[test]
fn quiet_clears_a_parent_and_a_child_marker_one_at_a_time() {
    let data = tempfile::tempdir().unwrap();
    let tree = tempfile::tempdir().unwrap();
    let parent = tree.path().canonicalize().unwrap();
    let child = parent.join("repo");
    std::fs::create_dir(&child).unwrap();
    let own = writer_lock::folder_lock(&child, data.path());
    let above = writer_lock::folder_lock(&parent, data.path());
    for lock in [&own, &above] {
        drop(
            lock.begin(&writer_lock::marker_for("", data.path()))
                .unwrap(),
        );
    }
    let mut rt = runtime(data.path());
    rt.cwd = child.clone();
    rt.lock = Some(own.clone());
    let (first, quiet) = next_crash(&child, data.path(), &own);
    rt.quiet_lock = quiet;
    let Some(EditLock::Crashed { key: first, .. }) = first else {
        panic!("the child's own marker comes first")
    };
    let mut local = VecDeque::new();
    let Event::LockEdits(EditLock::Crashed { key: second, .. }) =
        rt.confirm_quiet(&first, &mut local)
    else {
        panic!("still locked by the parent's marker")
    };
    assert!(own.crashed().is_none() && above.crashed().is_some());
    assert!(matches!(
        rt.confirm_quiet(&second, &mut local),
        Event::QuietDone(Ok(()))
    ));
    assert!(above.crashed().is_none());
}

const TWO_MODELS: &str = "[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\n\
                          [[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\n";

/// Runs one effect on the loop and returns what it raised.
fn run_effect(rt: &mut Runtime, effect: Effect) -> VecDeque<Event> {
    let (tx, _rx) = mpsc::channel(8);
    let mut local = VecDeque::new();
    rt.effect(effect, &App::default(), &tx, &mut local, &mut vec![]);
    local
}

fn remove_codex() -> Effect {
    Effect::EditRegistry(FileEdit::Remove("codex".into()))
}

#[test]
fn a_written_removal_is_reported_before_the_new_registry() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    let events = run_effect(&mut rt, remove_codex());
    assert!(
        matches!(
            (&events[0], &events[1]),
            (Event::ModelRemoved(id), Event::Registry(Ok(_))) if id == "codex"
        ),
        "removal first, while the app still has the entry"
    );
    assert!(
        !fs::read_to_string(&rt.models_path)
            .unwrap()
            .contains("codex")
    );
}

#[test]
fn a_removal_the_file_on_disk_refuses_writes_nothing() {
    // Added by hand since the app last read the file: only the fresh text knows.
    for selector in ["writer", "default"] {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = runtime(dir.path());
        let text = format!("{selector} = \"codex\"\n{TWO_MODELS}");
        fs::write(&rt.models_path, &text).unwrap();
        let mut events = run_effect(&mut rt, remove_codex());
        assert!(
            matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("not removed")),
            "{selector}"
        );
        assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), text);
    }
}

#[test]
fn a_failed_write_reports_no_removal() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    // The name fits, its temp file's doesn't: the write fails for any user, root too.
    rt.models_path = dir.path().join("m".repeat(250));
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    let events = run_effect(&mut rt, remove_codex());
    assert_eq!(read_removed(dir.path()), Ok(Default::default()), "undone");
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], Event::Notice(why) if why.contains("codex not removed")));
    assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), TWO_MODELS);
}

#[test]
fn a_removal_is_recorded_before_the_file_drops_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    // The events are never handled: a crash right after the write.
    run_effect(&mut rt, remove_codex());
    let identity = Registry::parse(registry::DEFAULT_FILE)
        .unwrap()
        .get("codex")
        .unwrap()
        .identity
        .clone();
    let recorded = read_removed(dir.path()).unwrap();
    assert!(
        recorded.contains(&format!("codex/{identity}")),
        "{recorded:?}"
    );

    // It can't be recorded: the model stays.
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    fs::remove_file(dir.path().join("removed.json")).unwrap();
    fs::create_dir(dir.path().join("removed.json")).unwrap();
    let events = run_effect(&mut rt, remove_codex());
    assert!(matches!(&events[0], Event::Notice(why) if why.contains("codex not removed")));
    assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), TWO_MODELS);
}

#[test]
fn a_dangling_denylist_link_is_unreadable_not_empty() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("removed.json")).unwrap();
    assert!(read_removed(dir.path()).is_err());
}

#[tokio::test]
async fn a_mirror_that_cannot_be_checked_is_not_reported_clean() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let mirrors = worktree::checkout_dir(dir.path(), &rt.checkout);
    fs::create_dir_all(mirrors.join("bare")).unwrap();
    fs::write(mirrors.join("torn.json"), "{").unwrap();
    for id in ["bare", "torn"] {
        let (tx, mut rx) = mpsc::channel(8);
        let clean = Effect::Worktrees {
            clean: true,
            id: Some(id.into()),
        };
        rt.effect(
            clean,
            &App::default(),
            &tx,
            &mut VecDeque::new(),
            &mut vec![],
        );
        let Some(Event::WorktreesDone {
            ids,
            failed,
            report,
        }) = rx.recv().await
        else {
            panic!("{id}")
        };
        assert_eq!((ids, failed), (vec![id.to_string()], vec![id.to_string()]));
        assert!(report.contains("left alone"), "{report}");
    }
    assert!(mirrors.join("bare").exists() && mirrors.join("torn.json").exists());
    let mut left = worktree::ids(dir.path(), &rt.checkout);
    left.sort();
    assert_eq!(left, ["bare", "torn"], "still reserved after a restart");
}

#[test]
fn a_file_refused_for_a_reserved_id_applies_once_its_mirror_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    for cmd in ["claude", "codex"] {
        rt.checked.insert(cmd.into(), Ok("v".into()));
    }
    let one = TWO_MODELS
        .split_inclusive("cmd = \"claude\"\n")
        .next()
        .unwrap();
    fs::write(&rt.models_path, one).unwrap();
    let (registry, checks) = rt.load_registry().unwrap();
    let mut app = App::new(registry, checks);
    app.reserve(["claude".to_string(), "codex".to_string()]);
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    file_changed(&mut rt, &mut app);
    assert!(!app.cli_agents().contains(&"codex".to_string()));
    let last = &app.lines.last().unwrap().text;
    assert!(last.contains("/worktrees clean codex"), "{last}");

    let done = |failed: Vec<String>| Event::WorktreesDone {
        ids: vec!["codex".into()],
        failed,
        report: "codex: …".into(),
    };
    for (failed, back) in [(vec!["codex".to_string()], false), (vec![], true)] {
        let mut local = VecDeque::from([done(failed)]);
        while let Some(event) = local.pop_front() {
            if let Some(event) = rt.inbound(event, &app, &mut local) {
                app.update(event);
            }
        }
        assert_eq!(app.cli_agents().contains(&"codex".to_string()), back);
    }
}

#[test]
fn a_denylist_that_cannot_be_saved_or_read_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    assert_eq!(read_removed(dir.path()), Ok(Default::default()), "none yet");
    // A folder where the file goes: the save fails, and so does the next start's read.
    fs::create_dir(dir.path().join("removed.json")).unwrap();
    let mut events = run_effect(&mut rt, Effect::SaveRemoved(["x".to_string()].into()));
    assert!(
        matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("removed.json"))
    );
    assert!(read_removed(dir.path()).is_err());
    fs::remove_dir(dir.path().join("removed.json")).unwrap();
    fs::write(dir.path().join("removed.json"), "[\"a").unwrap();
    assert!(read_removed(dir.path()).is_err(), "torn JSON is not empty");
}

#[tokio::test]
async fn cleaning_a_model_without_a_mirror_still_reports_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let (tx, mut rx) = mpsc::channel(8);
    rt.effect(
        Effect::Worktrees {
            clean: true,
            id: Some("llama".into()),
        },
        &App::default(),
        &tx,
        &mut VecDeque::new(),
        &mut vec![],
    );
    let done = rx.recv().await.unwrap();
    assert!(matches!(
        done,
        Event::WorktreesDone { ids, failed, .. } if ids == ["llama"] && failed.is_empty()
    ));
}

#[test]
fn tokens_are_written_at_once_and_only_over_the_one_to_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    fs::write(&rt.models_path, TWO_MODELS).unwrap();
    let token = |id: &str, replaces: Option<&str>, instance: &str| crate::registry::NewToken {
        id: id.into(),
        replaces: replaces.map(Into::into),
        instance: instance.into(),
    };
    let write = |rt: &mut Runtime, tokens| {
        run_effect(rt, Effect::EditRegistry(FileEdit::Tokens(tokens)));
        let registry = Registry::parse(&fs::read_to_string(&rt.models_path).unwrap()).unwrap();
        ["claude", "codex"].map(|id| registry.get(id).unwrap().instance.clone().unwrap())
    };
    let both = vec![token("claude", None, "C1"), token("codex", None, "T1")];
    assert_eq!(write(&mut rt, both), ["C1", "T1"]);
    // A second edit for the same entry, and one for an entry that is gone.
    let late = vec![token("codex", None, "T2"), token("ghost", None, "G")];
    assert_eq!(write(&mut rt, late), ["C1", "T1"]);
}

/// `run_effect` against the registry the app holds.
fn run_effect_on(rt: &mut Runtime, app: &App, effect: Effect) -> VecDeque<Event> {
    let (tx, _rx) = mpsc::channel(8);
    let mut local = VecDeque::new();
    rt.effect(effect, app, &tx, &mut local, &mut vec![]);
    local
}

#[test]
fn an_edit_the_app_would_refuse_writes_nothing_and_announces_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let tokened = TWO_MODELS.replace("id = \"claude\"", "id = \"claude\"\ninstance = \"T1\"");
    let app = App::new(Registry::parse(&tokened).unwrap(), Default::default());
    let add = FileEdit::Add(crate::registry::NewModel {
        id: "llama".into(),
        base_url: "https://example.org/v1".into(),
        model: "m".into(),
        key: None,
        context_window: None,
        instance: "T9".into(),
    });
    // The hand edit on disk, not yet applied: stripped, then swapped.
    for disk in [TWO_MODELS.to_string(), tokened.replace("T1", "T2")] {
        for effect in [
            remove_codex(),
            Effect::EditRegistry(FileEdit::Default("codex".into())),
        ] {
            fs::write(&rt.models_path, &disk).unwrap();
            let mut events = run_effect_on(&mut rt, &app, effect);
            assert!(
                matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("`instance` token"))
            );
            assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), disk);
        }
        let mut events = run_effect_on(&mut rt, &app, Effect::EditRegistry(add.clone()));
        assert!(
            matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("llama not added"))
        );
        assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), disk);
    }
}

#[test]
fn the_last_model_can_be_removed_and_one_added_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    fs::write(
        &rt.models_path,
        "[[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\n",
    )
    .unwrap();
    run_effect(&mut rt, remove_codex());
    let events = run_effect(
        &mut rt,
        Effect::EditRegistry(FileEdit::Add(crate::registry::NewModel {
            id: "llama".into(),
            base_url: "https://example.org/v1".into(),
            model: "m".into(),
            key: None,
            context_window: None,
            instance: "T1".into(),
        })),
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ModelAdded(id) if id == "llama"))
    );
    let text = fs::read_to_string(&rt.models_path).unwrap();
    assert!(Registry::parse(&text).unwrap().get("llama").is_some());
}

#[test]
fn a_removal_before_any_message_opens_no_thread() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let mut app = App::default();
    let without = Registry::parse(
        TWO_MODELS
            .split("[[model]]\nid = \"codex\"")
            .next()
            .unwrap(),
    );
    for effect in app.update(Event::Registry(Ok((without.unwrap(), Default::default())))) {
        if matches!(effect, Effect::Record { .. }) {
            run_effect(&mut rt, effect);
        }
    }
    assert!(rt.thread.is_none());
}

/// The watcher saw the file change: what the loop and the app do about it.
fn file_changed(rt: &mut Runtime, app: &mut App) -> Vec<Effect> {
    match rt.inbound(Event::RegistryFileChanged, app, &mut VecDeque::new()) {
        Some(event) => app.update(event),
        None => vec![],
    }
}

/// Sends `go`, has claude ask to run a command, and gives back what that raised.
fn approval(app: &mut App, request: &str) -> Vec<Effect> {
    app.update(Event::Agent(
        "claude".into(),
        crate::agent::PEvent::Approval(crate::agent::ApprovalRequest {
            request_id: request.into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": "make" }),
            summary: "make".into(),
            rule: Some("make:*".into()),
        }),
    ))
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
    app.update(Event::Key(KeyEvent::new(code, modifiers)))
}

#[test]
fn a_blank_models_file_is_not_applied_and_the_old_text_applies_again() {
    for blank in ["", " \n\t\n"] {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = runtime(dir.path());
        for cmd in ["claude", "codex"] {
            rt.checked.insert(cmd.into(), Ok("v".into()));
        }
        fs::write(&rt.models_path, registry::DEFAULT_FILE).unwrap();
        let (registry, checks) = rt.load_registry().unwrap();
        let mut app = App::new(registry, checks);
        for code in [KeyCode::Char('g'), KeyCode::Enter] {
            press(&mut app, code, KeyModifiers::NONE);
        }
        approval(&mut app, "R1");
        press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);

        fs::write(&rt.models_path, blank).unwrap();
        let effects = file_changed(&mut rt, &mut app);
        assert!(effects.is_empty(), "{effects:?}");
        assert!(
            app.lines
                .last()
                .unwrap()
                .text
                .contains("models.toml is blank")
        );
        // A command meanwhile writes nothing into it either.
        let events = run_effect(
            &mut rt,
            Effect::EditRegistry(FileEdit::Default("codex".into())),
        );
        assert!(matches!(&events[0], Event::Notice(why) if why.contains("blank")));
        assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), blank);

        fs::write(&rt.models_path, registry::DEFAULT_FILE).unwrap();
        let back = rt
            .reload_registry(&app)
            .expect("read again, though it was applied before");
        let effects = app.update(Event::Registry(back));
        assert!(
            effects.iter().all(|e| !matches!(
                e,
                Effect::SaveRemoved(_) | Effect::EditRegistry(_) | Effect::Record { .. }
            )),
            "same identities, nothing removed: {effects:?}"
        );
        assert!(!dir.path().join("removed.json").exists());
        assert_eq!(
            fs::read_to_string(&rt.models_path).unwrap(),
            registry::DEFAULT_FILE
        );
        assert!(
            approval(&mut app, "R2")
                .iter()
                .any(|e| matches!(e, Effect::AnswerApproval { allow: true, .. })),
            "the grant is still there"
        );
    }
}

#[test]
fn a_file_of_comments_alone_is_a_real_edit() {
    assert!(not_blank("# nothing seated\n").is_ok());
    assert!(not_blank("\n  \n").is_err());
}

#[test]
fn an_edit_of_a_file_that_does_not_parse_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let text = format!("{TWO_MODELS}[talk]\nallow = {{ claude = [\"ghost\"] }}\n");
    fs::write(&rt.models_path, &text).unwrap();
    for edit in [
        FileEdit::Default("codex".into()),
        FileEdit::Talk(false),
        FileEdit::Enabled {
            id: "codex".into(),
            enabled: false,
        },
        FileEdit::Allow {
            from: "codex".into(),
            targets: vec!["claude".into()],
        },
    ] {
        let mut events = run_effect(&mut rt, Effect::EditRegistry(edit));
        assert!(
            matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("no model `ghost`")),
        );
        assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), text);
    }
}

#[test]
fn a_refused_file_runs_no_preflight() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let tokened = TWO_MODELS.replace("id = \"claude\"", "id = \"claude\"\ninstance = \"T1\"");
    let mut app = App::new(Registry::parse(&tokened).unwrap(), Default::default());
    let before = app.lines.len();
    // The token is gone, and a command not checked yet came with it.
    let next = TWO_MODELS.replace("cmd = \"codex\"", "cmd = \"/nowhere/codex\"");
    fs::write(&rt.models_path, next).unwrap();
    file_changed(&mut rt, &mut app);
    assert!(rt.checked.is_empty(), "{:?}", rt.checked);
    assert_eq!(app.lines.len(), before + 1);
    assert!(app.lines[before].text.contains("lost its `instance` token"));
}

#[test]
fn inline_entries_get_no_token_and_the_reason_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let text = "model = [{ id = \"codex\", kind = \"cli\", cmd = \"codex\" }]\n";
    fs::write(&rt.models_path, text).unwrap();
    let edit = FileEdit::Tokens(vec![crate::registry::NewToken {
        id: "codex".into(),
        replaces: None,
        instance: "T1".into(),
    }]);
    let mut events = run_effect(&mut rt, Effect::EditRegistry(edit));
    assert!(
        matches!(events.make_contiguous(), [Event::Notice(why)] if why.contains("is not a list of [[model]] tables"))
    );
    assert_eq!(fs::read_to_string(&rt.models_path).unwrap(), text);
}

#[test]
fn a_resume_without_the_denylist_keeps_no_session_for_later_turns() {
    for unreadable in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = runtime(dir.path());
        let thread = rt.store.create_thread("old", dir.path()).unwrap();
        thread
            .save_sessions(&BTreeMap::from([("claude/x/dir".into(), "s".into())]))
            .unwrap();
        drop(thread);
        let mut app = App::default();
        if unreadable {
            app.removed_unreadable("expected value".into());
        }
        let events = run_effect_on(&mut rt, &app, Effect::Resume(Some("1".into())));
        assert!(matches!(events[0], Event::Resumed { .. }));
        assert_eq!(rt.sessions.is_empty(), unreadable);
    }
}

#[test]
fn a_session_saved_after_a_resume_without_the_denylist_keeps_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    // As the thread records it, or it would be another checkout's, opened read-only.
    rt.checkout = dir.path().canonicalize().unwrap();
    let old = ("codex/x/dir".to_string(), "old".to_string());
    let thread = rt.store.create_thread("old", &rt.checkout).unwrap();
    thread
        .save_sessions(&BTreeMap::from([old.clone()]))
        .unwrap();
    drop(thread);
    let mut app = App::default();
    app.removed_unreadable("expected value".into());
    run_effect_on(&mut rt, &app, Effect::Resume(Some("1".into())));
    rt.save_session("claude", "y", "new".into()).unwrap();
    assert_eq!(rt.sessions.len(), 1, "the old one is still not used");
    let saved = rt.thread.as_ref().unwrap().load_sessions();
    assert_eq!(saved.get(&old.0), Some(&old.1));
    assert_eq!(saved.len(), 2);
}

#[test]
fn an_edit_keeps_a_symlinked_models_file_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    let managed = dir.path().join("managed.toml");
    fs::write(&managed, TWO_MODELS).unwrap();
    let _ = fs::remove_file(&rt.models_path);
    std::os::unix::fs::symlink(&managed, &rt.models_path).unwrap();
    run_effect(
        &mut rt,
        Effect::EditRegistry(FileEdit::Default("codex".into())),
    );
    assert!(fs::symlink_metadata(&rt.models_path).unwrap().is_symlink());
    assert!(fs::read_to_string(&managed).unwrap().contains("default"));
}

#[test]
fn a_blank_models_file_is_refused_at_start_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime(dir.path());
    fs::write(&rt.models_path, "\n").unwrap();
    assert!(rt.load_registry().unwrap_err().contains("is blank"));
}

#[test]
fn agy_is_available_only_in_a_repo_its_entry_lists() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output();
        assert!(out.unwrap().status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "git@github.com:Me/Listed.git"]);
    let agy = dir.path().join("agy");
    fs::write(&agy, "#!/bin/sh\necho 1.6.6\n").unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o755)).unwrap();
    let mut rt = runtime(dir.path());
    rt.cwd = dir.path().to_path_buf();
    let entry = |id: &str, repo: &str| {
        format!(
            "[[model]]\nid = \"{id}\"\nkind = \"cli\"\ncmd = \"{}\"\nrepos = [\"{repo}\"]\n",
            agy.display()
        )
    };
    let text = entry("yes", "github.com/me/listed") + &entry("no", "github.com/me/other");
    // One command, two entries: each is judged by its own list, not by a cached answer.
    let checks = rt.checks(&Registry::parse(&text).unwrap());
    assert_eq!(checks["yes"], Ok("1.6.6".into()));
    assert!(
        checks["no"]
            .as_ref()
            .unwrap_err()
            .contains("not in its `repos`")
    );
    git(&["remote", "set-url", "origin", "git@github.com:me/else.git"]);
    let checks = rt.checks(&Registry::parse(&text).unwrap());
    assert!(checks["yes"].is_err(), "read again on every reload");
}
