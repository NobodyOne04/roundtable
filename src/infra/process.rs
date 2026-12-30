//! The CLI process of one turn (ADR 0004, 0037): spawned in its own process group, fed its
//! prompt, read line by line, cancelled (SIGTERM, then SIGKILL after a grace period) and reaped.
//! What the lines mean, and the command line itself, come from `adapters::agent`.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::adapters::agent::{
    Kind, Parser, Turn, agy, codex_limits, codex_project_config, command,
};
use crate::app::Event;
use crate::domain::turn::{Outcome, PEvent};

/// Grace period between SIGTERM and SIGKILL when a turn is cancelled.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Runs one turn of participant `id` (a `kind` CLI) and reports through `tx` under that id.
/// Ends with exactly one `Done`.
pub(crate) async fn run(
    id: String,
    kind: Kind,
    turn: Turn,
    tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
    answers: Option<mpsc::UnboundedReceiver<String>>,
) {
    // Checked at every launch, not only at startup: a project config added later would
    // otherwise load into a read-only turn.
    let refused = match kind {
        Kind::Claude => None,
        Kind::Codex => codex_project_config(&turn.cwd).map(|path| {
            format!(
                "{} exists; Codex turns are refused (ADR 0004)",
                path.display()
            )
        }),
        // Off the loop's threads: it walks the whole mirror for links.
        Kind::Agy => {
            let turn = turn.clone();
            tokio::task::spawn_blocking(move || {
                agy::refusal(&turn).or_else(|| agy_home(&turn).err())
            })
            .await
            .unwrap_or_else(|err| Some(err.to_string()))
        }
    };
    if let Some(why) = refused {
        let _ = tx.send(Event::Agent(id.clone(), PEvent::Error(why))).await;
        let _ = tx
            .send(Event::Agent(id, PEvent::Done(Outcome::Failed)))
            .await;
        return;
    }
    let (cmd, input) = command(kind, &turn);
    run_command(id, kind, cmd, input, tx, cancel, answers).await;
}

/// agy's private home (ADR 0045), set up for this turn.
fn agy_home(turn: &Turn) -> Result<(), String> {
    let home = turn.agy.as_ref().map(|seat| seat.home.as_path());
    let (Some(home), Some(user)) = (home, dirs::home_dir()) else {
        return Err("no home folder for agy".into());
    };
    let failed = |err: std::io::Error| format!("agy's private home: {err}");
    crate::infra::transcript::private_dir(home).map_err(failed)?;
    agy::link_home(&user, home, turn.writable)?;
    if let Some(text) = agy::mcp_config(&user, turn)? {
        crate::infra::transcript::write_atomic(&home.join(agy::MCP_CONFIG), text.as_bytes())
            .map_err(failed)?;
    }
    Ok(())
}

/// The runner, separate from `command` so tests can drive it with a fake CLI.
async fn run_command(
    id: String,
    kind: Kind,
    mut cmd: Command,
    input: Vec<u8>,
    tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
    // Approval answers to write to stdin (ADR 0018); `None` closes stdin after the prompt.
    mut answers: Option<mpsc::UnboundedReceiver<String>>,
) {
    let emit = |event| {
        let tx = tx.clone();
        let id = id.clone();
        async move {
            // The loop is gone only when the app is exiting; nothing left to report to.
            let _ = tx.send(Event::Agent(id, event)).await;
        }
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group, so cancelling reaches the tools the CLI started too.
        .process_group(0)
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            emit(PEvent::Error(format!("cannot start {}: {err}", kind.cmd()))).await;
            emit(PEvent::Done(Outcome::Failed)).await;
            return;
        }
    };
    let pgid = child.id();
    // The prompt is written alongside reading the output, not before it: a CLI that fills
    // its output pipe before reading all of a large prompt would otherwise deadlock.
    // With approvals, stdin stays open for the answers until Claude's `result` (it would
    // wait for another message otherwise) or the turn ends.
    let (close_stdin, mut stdin_closed) = tokio::sync::oneshot::channel::<()>();
    let mut close_stdin = Some(close_stdin);
    if let Some(mut stdin) = child.stdin.take() {
        let agent = kind.id();
        let mut answers = answers.take();
        let delivered = emit(PEvent::Delivered);
        tokio::spawn(async move {
            if let Err(err) = stdin.write_all(&input).await {
                tracing::warn!(agent, %err, "writing the prompt failed");
                return;
            }
            // Only now is the prompt the CLI's own: a turn cut before this point keeps its
            // owed replies (ADR 0035).
            delivered.await;
            let Some(answers) = answers.as_mut() else {
                return; // dropping stdin closes it: the prompt is complete
            };
            loop {
                tokio::select! {
                    _ = &mut stdin_closed => return,
                    answer = answers.recv() => match answer {
                        Some(line) => {
                            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                                tracing::warn!(agent, %err, "writing an approval failed");
                                return;
                            }
                        }
                        None => return,
                    }
                }
            }
        });
    }
    let (Some(stderr), Some(stdout)) = (child.stderr.take(), child.stdout.take()) else {
        emit(PEvent::Error(format!("cannot read {} output", kind.cmd()))).await;
        emit(PEvent::Done(Outcome::Failed)).await;
        return;
    };
    let stderr_task = tokio::spawn(stderr_tail(stderr));
    let mut lines = BufReader::new(stdout).lines();

    let mut parser = Parser::new(kind);
    let mut session: Option<String> = None;
    // Only the CLI's own end-of-turn event (Claude's `result`, Codex's `turn.completed`) says
    // the turn finished: a closed pipe alone does not.
    let mut finished = false;
    let mut ended_early = false;
    // An error already reported (e.g. Codex's `turn.failed`): no second, vaguer one.
    let mut reported = false;
    let mut outcome = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Outcome::Interrupted,
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let batch = parser.line(&line);
                    // A turn ends well only if the line that ends it carries no error.
                    let batch_failed = batch
                        .iter()
                        .any(|e| matches!(e, PEvent::Error(_) | PEvent::Failed(_)));
                    for event in batch {
                        reported |= matches!(event, PEvent::Error(_) | PEvent::Failed(_));
                        // Claude's `result` (parsed, never by text: its keys come in any
                        // order) ends the turn: close stdin or Claude waits for more. The turn
                        // counts as finished only if no error came with its end event.
                        if matches!(event, PEvent::Usage { .. }) {
                            finished = !batch_failed;
                            if let Some(close) = close_stdin.take() {
                                let _ = close.send(());
                            }
                        }
                        if let PEvent::Session(thread) = &event {
                            session = Some(thread.clone());
                        }
                        emit(event).await;
                    }
                }
                Ok(None) => {
                    ended_early = !finished;
                    break if finished { Outcome::Complete } else { Outcome::Failed };
                }
                Err(err) => {
                    emit(PEvent::Error(format!("reading {} output: {err}", kind.cmd()))).await;
                    break Outcome::Failed;
                }
            }
        }
    };

    // Whatever ended the output, a writer waiting on its stdin must not wait forever.
    if let Some(close) = close_stdin.take() {
        let _ = close.send(());
    }
    // Output closed is not the end: the CLI may still run. Cancellation stays honoured
    // while waiting for it to exit.
    let status = if outcome == Outcome::Interrupted {
        None
    } else {
        tokio::select! {
            status = child.wait() => Some(status),
            _ = cancel.cancelled() => {
                outcome = Outcome::Interrupted;
                None
            }
        }
    };
    let status = match status {
        Some(status) => status,
        None => {
            signal_group(pgid, libc::SIGTERM);
            if tokio::time::timeout(KILL_GRACE, child.wait())
                .await
                .is_err()
            {
                signal_group(pgid, libc::SIGKILL);
            }
            child.wait().await
        }
    };
    // Tools the CLI started share its group; none may outlive the turn.
    signal_group(pgid, libc::SIGKILL);
    if outcome == Outcome::Complete && !status.as_ref().is_ok_and(|s| s.success()) {
        outcome = Outcome::Failed;
    }
    if outcome == Outcome::Failed {
        // Stderr is always shown: an earlier recoverable error must not hide the real reason.
        let (text, front_cut) = stderr_task.await.unwrap_or_default();
        if kind == Kind::Agy && text.contains("RESOURCE_EXHAUSTED") {
            emit(PEvent::Error("agy's quota is used up".into())).await;
        } else if !text.is_empty() {
            emit(PEvent::Stderr { text, front_cut }).await;
        } else if ended_early && !reported {
            emit(PEvent::Error(format!(
                "{} ended before finishing its reply",
                kind.cmd()
            )))
            .await;
        }
    }
    // Codex writes its limits to its own session file, done by now (ADR 0014); a failed
    // turn (e.g. the usage limit itself) still updated them.
    if kind == Kind::Codex
        && let Some(thread) = session
        && let Ok(Some(limits)) = tokio::task::spawn_blocking(move || codex_limits(&thread)).await
    {
        emit(PEvent::Limits(limits)).await;
    }
    emit(PEvent::Done(outcome)).await;
}

/// The last few lines of stderr, read continuously but kept bounded: a noisy CLI must not
/// grow memory without limit when only the tail is ever shown. The flag says the first line
/// shown was cut at its front.
async fn stderr_tail(mut stderr: tokio::process::ChildStderr) -> (String, bool) {
    const KEEP: usize = 4096;
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    // Whether the front was cut inside a line: the byte before the kept tail was no newline.
    let mut split = false;
    while let Ok(n) = stderr.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > KEEP {
            let cut = tail.len() - KEEP;
            split = tail[cut - 1] != b'\n';
            tail.drain(..cut);
        }
    }
    // A first line cut at its front could begin with the end of a key, which no redaction
    // matches as such. It is kept and flagged: the loop, which knows every key, strips
    // whatever there could be the end of one (`transcript::strip_key_end`).
    let text = String::from_utf8_lossy(&tail);
    let all: Vec<&str> = text.lines().collect();
    let kept = &all[all.len().saturating_sub(3)..];
    // The cut line is the first one, so it is shown only when three or fewer lines remain.
    let front_cut = split && kept.len() == all.len();
    (kept.join("\n"), front_cut)
}

fn signal_group(pgid: Option<u32>, signal: libc::c_int) {
    let Some(pgid) = pgid else { return };
    // SAFETY: killpg only sends a signal; an empty or vanished group returns ESRCH, ignored.
    unsafe {
        libc::killpg(pgid as libc::pid_t, signal);
    }
}

#[cfg(test)]
mod tests;
