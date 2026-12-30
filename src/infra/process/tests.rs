use super::*;
use crate::adapters::agent::approval_response;

async fn run_fake(script: &str, cancel: CancellationToken) -> Vec<PEvent> {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script]);
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(run_command(
        "codex".into(),
        Kind::Codex,
        cmd,
        b"prompt".to_vec(),
        tx,
        cancel,
        None,
    ));
    let mut events = vec![];
    while let Some(Event::Agent(_, event)) = rx.recv().await {
        let done = matches!(event, PEvent::Done(_));
        // Delivery is bookkeeping (ADR 0035); the output is what these tests check.
        if !matches!(event, PEvent::Delivered) {
            events.push(event);
        }
        if done {
            break;
        }
    }
    events
}

#[tokio::test]
async fn runner_reads_the_prompt_from_stdin_and_streams_events() {
    // The fake CLI echoes its stdin back as an agent message.
    // A turn counts as finished only with its end event (Codex's `turn.completed`).
    let script = r#"read p; printf '{"type":"item.completed","item":{"type":"agent_message","text":"got %s"}}\n{"type":"turn.completed"}\n' "$p""#;
    let events = run_fake(script, CancellationToken::new()).await;
    assert_eq!(
        events,
        [
            PEvent::Message("got prompt".into()),
            PEvent::Usage {
                input: 0,
                output: 0,
                cost_usd: None,
                estimated: false
            },
            PEvent::Done(Outcome::Complete)
        ]
    );
}

#[tokio::test]
async fn a_writer_turn_keeps_stdin_open_for_answers_until_the_result() {
    // A fake Claude: the prompt, a request, the answer it reads back, then the result.
    // The last `read` only returns once stdin is closed: a runner that kept it open
    // past the result would hang here.
    let script = r#"read p
printf '%s\n' '{"type":"control_request","request_id":"R1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}'
read answer
printf '{"type":"assistant","message":{"content":[]},"got":%s}\n' "$answer"
printf '%s\n' '{"duration_api_ms":1,"type":"result","usage":{"input_tokens":1,"output_tokens":1}}'
read rest || exit 0
exit 9"#;
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script]);
    let (tx, mut rx) = mpsc::channel(64);
    let (answer_tx, answer_rx) = mpsc::unbounded_channel();
    tokio::spawn(run_command(
        "claude".into(),
        Kind::Claude,
        cmd,
        b"prompt\n".to_vec(),
        tx,
        CancellationToken::new(),
        Some(answer_rx),
    ));
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        let mut events = vec![];
        while let Some(Event::Agent(_, event)) = rx.recv().await {
            if let PEvent::Approval(r) = &event {
                answer_tx
                    .send(approval_response(&r.request_id, true, &r.input, ""))
                    .unwrap();
            }
            let done = matches!(event, PEvent::Done(_));
            if !matches!(event, PEvent::Delivered) {
                events.push(event);
            }
            if done {
                break;
            }
        }
        events
    })
    .await
    .expect("stdin closed after the result");
    assert!(matches!(&events[0], PEvent::Approval(r) if r.request_id == "R1"));
    assert_eq!(
        events.last(),
        Some(&PEvent::Done(Outcome::Complete)),
        "{events:?}"
    );
}

#[tokio::test]
async fn runner_reports_failure_with_stderr() {
    let events = run_fake("echo boom >&2; exit 3", CancellationToken::new()).await;
    assert_eq!(
        events,
        [
            PEvent::Stderr {
                text: "boom".into(),
                front_cut: false,
            },
            PEvent::Done(Outcome::Failed)
        ]
    );
}

#[tokio::test]
async fn a_recovered_error_still_completes_the_turn() {
    // Codex reports a reconnect, recovers, and completes: the turn is a success.
    let script =
        r#"printf '{"type":"error","message":"reconnecting"}\n{"type":"turn.completed"}\n'"#;
    let events = run_fake(script, CancellationToken::new()).await;
    assert_eq!(
        events.last(),
        Some(&PEvent::Done(Outcome::Complete)),
        "{events:?}"
    );
}

#[tokio::test]
async fn an_explicit_failure_is_shown_with_its_stderr() {
    // Codex's `turn.failed` is the reason; no "ended before" line follows it.
    let script =
        r#"printf '{"type":"turn.failed","error":{"message":"usage limit"}}\n'; echo noise >&2"#;
    let events = run_fake(script, CancellationToken::new()).await;
    assert_eq!(
        events,
        [
            PEvent::Failed("usage limit".into()),
            PEvent::Stderr {
                text: "noise".into(),
                front_cut: false,
            },
            PEvent::Done(Outcome::Failed)
        ]
    );
}

#[tokio::test]
async fn a_clean_exit_without_an_end_event_is_a_failure() {
    // Empty output and a clean exit: not a finished reply.
    let events = run_fake("true", CancellationToken::new()).await;
    assert_eq!(
        events,
        [
            PEvent::Error("codex ended before finishing its reply".into()),
            PEvent::Done(Outcome::Failed)
        ]
    );
}

#[tokio::test]
async fn a_large_prompt_does_not_deadlock_a_chatty_cli() {
    // Writes 1 MiB of output before reading any input: with the prompt written first,
    // both sides would block on full pipes.
    let script = r#"head -c 1048576 /dev/zero | tr '\0' 'x'; echo; cat > /dev/null; printf '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}\n{"type":"turn.completed"}\n'"#;
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script]);
    let (tx, mut rx) = mpsc::channel(64);
    let prompt = vec![b'p'; 4 * 1024 * 1024];
    tokio::spawn(run_command(
        "codex".into(),
        Kind::Codex,
        cmd,
        prompt,
        tx,
        CancellationToken::new(),
        None,
    ));
    let events = tokio::time::timeout(Duration::from_secs(20), async {
        let mut events = vec![];
        while let Some(Event::Agent(_, event)) = rx.recv().await {
            let done = matches!(event, PEvent::Done(_));
            if !matches!(event, PEvent::Delivered) {
                events.push(event);
            }
            if done {
                break;
            }
        }
        events
    })
    .await
    .expect("deadlocked");
    assert_eq!(
        events,
        [
            PEvent::Message("ok".into()),
            PEvent::Usage {
                input: 0,
                output: 0,
                cost_usd: None,
                estimated: false
            },
            PEvent::Done(Outcome::Complete)
        ]
    );
}

#[tokio::test]
async fn only_the_tail_of_noisy_stderr_is_kept() {
    let events = run_fake(
            "i=0; while [ $i -lt 20000 ]; do echo noise $i >&2; i=$((i+1)); done; echo last >&2; exit 1",
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        events,
        [
            PEvent::Stderr {
                text: "noise 19998\nnoise 19999\nlast".into(),
                front_cut: false,
            },
            PEvent::Done(Outcome::Failed)
        ]
    );
}

#[tokio::test]
async fn cancel_kills_the_whole_group() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("tool.pid");
    // A "tool" in the background, as an agent's shell command would be.
    let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stop.cancel();
    });
    let started = std::time::Instant::now();
    let events = run_fake(&script, cancel).await;
    assert_eq!(events, [PEvent::Done(Outcome::Interrupted)]);
    assert!(started.elapsed() < Duration::from_secs(5));
    let pid: libc::pid_t = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The killed tool may linger briefly as a zombie until its new parent reaps it.
    let gone =
        (0..100).any(|_| !running(pid) || (std::thread::sleep(Duration::from_millis(20)), false).1);
    assert!(gone, "the background tool outlived the cancelled turn");
}

/// Alive and not a zombie (`/proc` on Linux; elsewhere existence only).
fn running(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat.contains(") Z "),
        Err(_) => true,
    }
}

#[tokio::test]
async fn a_stderr_line_cut_at_its_front_is_marked() {
    // More than the kept 4 KiB: the first kept line was cut at its front.
    let script = r#"head -c 5000 /dev/zero | tr '\0' 'k'; printf '\nreal cause\n' >&2; exit 1"#;
    let script = script.replace("tr '\\0' 'k';", "tr '\\0' 'k' >&2;");
    let events = run_fake(&script, CancellationToken::new()).await;
    let error = events
        .iter()
        .find_map(|e| match e {
            PEvent::Stderr { text, front_cut } => Some((text.clone(), *front_cut)),
            _ => None,
        })
        .unwrap();
    let (text, front_cut) = error;
    assert!(front_cut, "a cut front is flagged for the loop to strip");
    assert!(text.ends_with("real cause"), "{text}");
}

#[tokio::test]
async fn a_stderr_line_cut_exactly_at_its_start_is_kept() {
    // 4096 bytes kept: the first kept line starts right after a newline, so it is whole.
    let script = r#"{ head -c 999 /dev/zero | tr '\0' 'a'; echo; printf 'model gpt-x not found\n'; head -c 4074 /dev/zero | tr '\0' 'b'; } >&2; exit 1"#;
    let events = run_fake(script, CancellationToken::new()).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PEvent::Stderr { text, front_cut: false } if text.contains("model gpt-x not found"))),
        "{events:?}"
    );
}

#[tokio::test]
async fn one_over_long_stderr_line_is_kept_and_marked() {
    let script = r#"{ head -c 5000 /dev/zero | tr '\0' 'z'; echo; } >&2; exit 1"#;
    let events = run_fake(script, CancellationToken::new()).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PEvent::Stderr { text, front_cut: true } if text.ends_with('z'))),
        "{events:?}"
    );
}

#[tokio::test]
async fn an_agy_turn_outside_its_repos_never_starts_the_cli() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (cli, ran) = (dir.path().join("agy"), dir.path().join("ran"));
    std::fs::write(&cli, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let turn = Turn {
        cmd: cli.to_string_lossy().into_owned(),
        prompt: "hi".into(),
        session: None,
        cwd: dir.path().into(),
        mirror: true,
        outside_repo: false,
        model: None,
        writable: false,
        permission_mode: None,
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec![],
        agy: Some(agy::Seat {
            repos: vec!["github.com/me/listed".into()],
            home: dir.path().join("home"),
            root: dir.path().into(),
        }),
    };
    let (tx, mut rx) = mpsc::channel(8);
    run(
        "helium".into(),
        Kind::Agy,
        turn,
        tx,
        CancellationToken::new(),
        None,
    )
    .await;
    let mut events = vec![];
    while let Some(Event::Agent(_, event)) = rx.recv().await {
        events.push(event);
    }
    assert!(
        matches!(&events[..], [PEvent::Error(why), PEvent::Done(Outcome::Failed)] if why.contains("origin")),
        "{events:?}"
    );
    assert!(!ran.exists() && !dir.path().join("home").exists());
}
