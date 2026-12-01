//! roundtable: one terminal chat for Claude Code, Codex and other models.
//! The binary: arguments, the terminal and the call into the library (ADR 0037). The loop
//! and its effects live in `roundtable::infra::runner`.

use std::process::ExitCode;

use anyhow::Result;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};

use roundtable::infra::runner;
use roundtable::mcp;

const USAGE: &str = "usage: roundtable [--outside-repo]

  --outside-repo   let Codex run outside a git repo (it refuses by default)";

fn main() -> ExitCode {
    // `roundtable mcp` is the `ask` tool's server, launched by an agent CLI: plain stdio, no
    // terminal, no data lock (the running roundtable holds it).
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        return match mcp::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    tui_main()
}

#[tokio::main]
async fn tui_main() -> ExitCode {
    match start().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // The terminal is restored by now, so the message is readable.
            eprintln!("roundtable: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn start() -> Result<()> {
    let Some(outside_repo) = parse_args()? else {
        println!("{USAGE}");
        return Ok(());
    };
    // Before the terminal is taken over, so errors such as "already running" print plainly.
    let (app, runtime) = runner::prepare(outside_repo)?;

    // Enters raw mode and the alternate screen, and installs a panic hook that restores the
    // terminal first, so a crash never leaves the user's shell broken.
    let terminal = ratatui::init();
    // Bracketed paste: a pasted block arrives whole, so its line breaks don't send it.
    let _ = crossterm::execute!(std::io::stdout(), EnableBracketedPaste);
    let restore_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(std::io::stdout(), DisableBracketedPaste);
        restore_hook(info);
    }));
    let result = runner::run(terminal, app, runtime).await;
    let _ = crossterm::execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

/// `Ok(None)` means help was asked for.
fn parse_args() -> Result<Option<bool>> {
    let mut outside_repo = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--outside-repo" => outside_repo = true,
            "-h" | "--help" => return Ok(None),
            other => anyhow::bail!("unknown argument `{other}`\n\n{USAGE}"),
        }
    }
    Ok(Some(outside_repo))
}
