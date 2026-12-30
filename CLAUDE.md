# roundtable

Rust TUI console that runs Claude Code, Codex and OpenAI-compatible models in one chat and shows their conversation with each other.

## Commands
- `make help` lists them all; `make check` runs what CI's `check` job does (with `cargo test` for nextest)
- `cargo build`, `cargo run` (needs a real terminal; Ctrl-C twice quits; `--outside-repo` lets Codex run outside git)
- `cargo nextest run` in CI; `cargo test` locally works the same
- `cargo clippy --all-targets --locked -- -D warnings`, `cargo fmt --check`, `scripts/check-layers.sh` (ADR 0037 layer rule; CI job `check` runs all four)
- Snapshot tests use insta: after an intended UI change, `INSTA_UPDATE=always cargo test`, then review the `.snap` diff.

## Layout
- Layers (ADR 0037): `src/domain/` (pure, no I/O), `src/application/` (App, Event, Effect), `src/adapters/` (CLIs, HTTP, MCP), `src/infra/` (files, locks, git, processes). Inner layers never name outer ones and `domain`/`application` do no I/O, checked by `scripts/check-layers.sh`. To that check, the environment (`std::env`) and clock reads (`SystemTime::now`, `Instant::now`, `Ulid::new`/`generate`/`with_source`, `Generator::generate`/`generate_with_source`, `.elapsed()`) count as I/O; a `// shortcut:` comment that mentions the clock, up to three lines above, excuses exactly one such call, in `application` only (three today: run id, reply fence, instance id). A new one is a deliberate exception the PR names; prefer taking the time from an event. The domain gets no waivers. Types shared across layers live in `domain`. The layer modules are private; `lib.rs` exports only `runner` and `mcp` for `main.rs` (ADR 0037 rule 2), and `runner::Prepared` keeps `App` out of the public API, so the compiler reports unused items. Old paths (`crate::app`, ...) stay as crate-internal `use`s in `lib.rs`. Text the chat shows (reports, lists) is built in `application` from data that `infra` returns (e.g. `app::threads_report`, `app::usage_report`).
- `src/adapters/ui.rs`: drawing: panes, chat lines, Markdown, status line (ADR 0009), and the local UTC offset for shown times; screen snapshots in `src/adapters/ui/snapshots/`.
- `src/main.rs`: entry point only: arguments, terminal setup/teardown (raw mode, bracketed paste, panic hook), then `runner::prepare` and `runner::run`.
- `src/infra/runner.rs`: the event loop, its source tasks (terminal input, tick, the `ask` socket, the registry watcher), `Runtime` (ADR 0002); `run` keeps only the terminal's effects (draw, clipboard, `/log`'s editor, quit). `src/infra/runner/effects.rs`: `Runtime::inbound` (redaction and routing before the app sees an event) and `Runtime::effect` (every other effect: turns, chats, compaction, records, mirrors).
- `src/lib.rs`: the library (all logic), exporting only `runner` and `mcp`; `main.rs` only runs the terminal.
- `src/adapters/agent.rs`: Claude Code and Codex adapters: the command line and the JSON parser (ADR 0004).
- `src/adapters/agent/agy.rs`: agy (ADR 0045): its command, stream parser, the `repos` rule and the checks right before launch. Read-only turns: private home `<data>/agy/<id>`, deny list, short environment. Writer: the owner's home and agy setup (`--gemini_dir`), commands only in agy's sandbox. New agy version: also repeat the ADR's probes by hand.
- `src/infra/process.rs`: one turn's CLI process: its own process group, the prompt on stdin (and approval answers), cancel (SIGTERM, then SIGKILL), reap, the stderr tail.
- `tests/fixtures/`: recorded CLI output per version (`claude-<ver>-turnN.jsonl`, `codex-<ver>-turnN.jsonl`), stripped of paths and account fields.
- `src/domain/registry.rs`: `models.toml` parsing and validation (all or nothing), default file, identities (FNV-1a), comment-keeping edits (ADR 0011).
- `src/application/commands.rs`: the slash-command table (`/help` and completion come from it) (ADR 0008).
- `src/adapters/mcp.rs`: `roundtable mcp`, the stdio MCP server giving Claude the `ask` tool, and its socket client (ADR 0007).
- `src/domain/limits.rs`: plan limits (ADR 0014): Claude's `rate_limit_event`, Codex's session file (`token_count` lines), the `/usage` block and status warnings; `App::limits`, saved to `<data>/limits.json`.
- `src/domain/log.rs`: `/log`'s Markdown render of a thread from its transcript (ADR 0024), as `entries` that `/handoff` (ADR 0020, `App::handoff*`) fits and checks one by one; the loop writes the temp file and hands the terminal to `editor` (`leave_screen`/`enter_screen`).
- `src/adapters/openai.rs`: OpenAI-compatible chat: streaming SSE, history fitting, retries, key resolution (ADR 0005); `keyring:` keys read per platform in its `keychain` modules (ADR 0043: `secret-service` 6 on Linux, type-checked only by CI's Linux job; Security framework on macOS).
- `src/infra/worktree.rs`: the read-only agents' mirrors (ADR 0016): create, sync (the writer's index via `write-tree`/`read-tree --reset -u`, then changed and untracked files copied, listed in `<id>.copied`), list, remove; git runs with hooks and fsmonitor off, in its own process group.
- `src/infra/writer_lock.rs`: checkout resolution (git root, git dir) and the writer lock and crash marker (ADR 0012).
- `src/infra/transcript.rs`: transcript files, single-instance lock, atomic writes (ADR 0010).
- `src/application/app.rs`: `App` state, `Event`, `Effect` and `App::update`, the only place state changes (ADR 0002).
- `src/application/app/*.rs`: the rest of `impl App`, one file per feature (`keys`, `views`, `slash`, `threads` (`/resume`), `models`, `turns`, `asks`, `approvals`, `compaction`, `handoff`); methods used across files are `pub(super)`. A new feature method goes in its feature's file.
- `.github/workflows/check.yml`: CI (fmt, clippy, layer check, nextest, `cargo audit`), required check `check` on `main`; a `macos` job runs `cargo check` for the macOS-only code (ADR 0043); actions pinned to commit SHAs.
- `rust-toolchain.toml`: pinned toolchain.
- `docs/adr/`: architecture decisions (`NNNN-title.adr`), index and statuses in `docs/adr/README.md`.
- `README.md`: user-facing overview, config preview, roadmap.
- `docs/security/SECURITY_REPORT.md`: the Security Report (findings `SEC-NNN`, audit history); update it in place on each audit.
- `AGENTS.md`: Codex context (its role here, state, pending tasks); keep "Pending for Codex" current.

## Team at the roundtable (for now)
When Opus works here inside roundtable (rt), the table has fixed jobs:
- **Opus** (`opus`, the `writer`): runs the discussion, splits the work, decides with the owner, and is the only one that edits files, commits and opens PRs.
- **Sonnet, Sonnet 2** (`sonnet`, `sonnet2`): write the code. Asked turns are read-only (ADR 0007, 0039), so they hand back a patch or exact edits in their reply; Opus applies it unchanged, or says why not, then runs the four CI checks.
- **Luna, Luna 2** (`luna`, `luna2`): review each change (the diff and the code around it): correctness, tests, the conventions below. One per ADR or PR when there are two.
- **Astra** (`astra`): reviews the whole (ADRs, design, the finished branch) and checks security on every change: secrets, redaction, the read-only and writer rules, trust boundaries. Findings go in `docs/security/SECURITY_REPORT.md`.
- Order: ADR (Astra reviews) → owner accepts → Sonnets write → Lunas review → Astra checks the branch → Opus fixes, then pushes and opens the PR once the owner says so. A finding that is not fixed is named in the PR.

## Conventions
- No `unwrap`, `expect`, `panic!`, `unreachable!`, `todo!` in product code (ADR 0038, denied by `[lints.clippy]`). Return `Result`, add context, handle the `None` case. Tests may.
- A new slash command goes in `commands::COMMANDS` and in `App::command`; `/help` and completion read the table.
- Keys (ADR 0015): the mode is the focus: `Focus::Input` is Insert, `Chat`/`Threads` are Normal (`App::normal_key`). A new Normal key goes there and in the input box hint in `ui.rs`; keys for both modes go before the mode split in `App::key`.
- Colours (ADR 0009, 0026): the 16 ANSI colours only, never RGB; archminimal comes from the terminal theme. Muted text is the dim attribute, not ANSI 8.
- Live-testing keys in tmux: send `Escape` and the next key in separate `send-keys` calls with a pause, or the terminal reads them as one Alt key.
- `ask` (ADR 0007): the loop gives each Claude turn that may ask a one-time token (`Runtime::ask_tokens`) and only accepts asks carrying it; `App::asked` runs the checks in the ADR's order and every ask is answered exactly once (`Effect::Answer`), refusals included. Asked turns are never writable.
- Dialogues (ADR 0039): an accepted ask joins its caller's turn's `Dialogue` (`App::asks.dialogues`, keyed by that turn's delivery key; `Asks` holds every ask from acceptance to settlement); once the turn completed and every ask settled, `wake` runs the caller's read-only continuation at its depth (queued behind the user's own messages), and an ask the caller was answering settles with that conclusion. Esc, `/clear`, `/resume` and quit call `end_dialogues` first, so nothing wakes; a refused conclusion goes through `no_conclusion` (chat line, `settle` record, replies to the inbox). A model that may ask gets `table_note` (Claude `--append-system-prompt` with the snapshot off, Codex `developer_instructions`), recorded as a `brief` line when it changes.
- Resolved API keys reach the loop only as `Event::KeyResolved` (`Secret` hides its value in Debug) and live in `Runtime::secrets`. All participant output is cleaned by `Runtime::redact_output` before the app sees it, and transcript writes by `Runtime::record`; never log or show a key value, only its reference. Provider text is not logged. Variables named by `env:` keys are resolved into the redaction list when `models.toml` is read (`Runtime::track_env_keys`) and removed from every read-only CLI turn just before it starts, except a CLI's own login variables (`Turn::scrub_env`, `Kind::own_env`, SEC-001); the writer keeps its environment (its own provider may need one).
- Tool lines are kept whole after redaction (the collapsed line shows the first line); approval cards are cut only after redaction (`agent::card_text`); adapters pass the full text. Grants match the participant and its destination identity (`Grant`).
- Events the loop raises itself go into its `local` queue, never `try_send` on its own channel (a full channel would drop them).
- Each ADR implementation PR marks its row `done` in the README roadmap and the next one `next`.
- New CLI version: record a fresh two-turn fixture (sanitize: no paths, account or credential fields, no request ids such as `api_message_id`, `msg_…`, `uuid`, thinking `signature`), keep the old one, and update the tested versions in the README.
- Only the `writer` is ever writable, on any message that reaches it unless it starts with `@all?` or edits are locked (`App::submit`, ADR 0017); every other turn gets the read-only flags in `agent::command`. Never pass a bypass/full-access flag to a CLI; the registry refuses such `permission_mode`s.
- Mirrors (ADR 0016): `Effect::StartTurn { mirror: true }` runs in `worktree::sync`'s folder, synced inside the turn's task; a sync failure fails the turn, never falls back to the checkout. Native sessions are keyed `id/identity/cwd` (`session_key` in main.rs). Cleanup only touches mirrors with a record; never `git worktree prune`.
- Approvals (ADR 0018): only the writer's Claude turns get `--permission-prompt-tool stdio` and an open stdin (`Runtime::approvals`); `App::approvals` holds waiting cards, answered only while `App::approving` (`Ctrl-A`). Grants are matched by roundtable, never passed as `--allowedTools`. Shapes come from `tests/fixtures/claude-2.1.332-approval.txt`.
- `/compact` (ADR 0021): `Seat::compaction.at` runs parallel to `history` (where each reply was recorded: seq on `/resume`, `Link` key live, resolved by the loop for `upto`); reset both with `Seat::forget` (which cancels a running compaction). Compaction requests run in `openai::compact`, outside the seat's turn: never part of history or the chat. Each run has a key (`compact_key` in the loop's turn map); a result for another key is dropped, and a checkpoint takes effect only on `Event::CheckpointSaved`, after the loop wrote it.
- `/model add` (ADR 0022): `App::adding` holds the wizard; while it is open every submitted line answers it. URLs go through `registry::check_url` (the registry's own check); `FileEdit::Add` is validated with the whole file in `Runtime::edit_registry` before the write, and `Event::ModelAdded` comes after the new registry so the test sees the entry.
- Writer lock (ADR 0012): `writer_lock::CheckoutLock` in `<git dir>/roundtable/` is the only authority; outside git (`Checkout::Folder`, ADR 0044) it is `<data_root>/locks/<path hash>/` and there are no mirrors (`Runtime::in_git`). The loop takes it and writes `writer.json` before recording a writable delivery (`Runtime::begin_writer`) and clears it after the reply (`end_writer`); `/quiet` removes exactly the marker shown. Transcript `writable` lines are history only.
- The registry lives in `App`; the loop does the file I/O (`Runtime::reload_registry`, `edit_registry`). Own writes are skipped by fingerprint, so never reload on every watcher event without the hash check.
- Transcript lines are append-only: never rewrite `events.jsonl`; a status change is a new `settle`/`delivery` line. Small JSON files go through `transcript::write_atomic`.
- State changes only in `App::update` (no I/O there); tasks send `Event`s, the loop runs `Effect`s. Never share `App` behind a lock.
- ADR first: no code for a feature until its ADR is Accepted by the owner. Statuses live in `docs/adr/README.md`.
- Proposals may be reviewed together in one docs PR; implementation is one ADR per PR, in the order noted in `docs/adr/README.md`, commit subjects carry `[ADR-NNNN]`.
- When an ADR changes status, update the table in `docs/adr/README.md` in the same PR.
- Never put API keys in config examples, fixtures or the event log (ADR 0011, 0010).
