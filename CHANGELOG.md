# Changelog

## Unreleased

### Added
- agy (Antigravity CLI, Gemini) as a seat like Claude and Codex, `writer` and `ask` included, only in the repos its `repos` lists (ADR 0045)
- `Makefile`: `make help` lists the build, run, test and check commands; `make check` runs what CI does
- `/model add` adds a Claude or Codex agent from the chat: model, unique name, whether it may ask; each gets its own identity token (ADR 0034)
- Instance names (`name` in `models.toml`, unique) and model errors that mark an instance unavailable until its model changes (ADR 0027, 0028, 0030)
- `/model remove <id>` (ADR 0032): removes a model that is not the default, the writer, named in `[talk].allow`, or answering; its grants stay gone on resume (ADR 0029)
- `/model add` (ADR 0022): add a free model step by step: provider preset or URL, a key reference (never the key), the model from the endpoint's `/models` list, id, context window; the URL is checked before any key goes to it, the whole file is validated before the write, then the model is tested; `Esc` aborts with nothing written
- `/compact [id]` (ADR 0021): a free model summarizes its own history in chunks that fit its window; the summary is a checkpoint in the transcript, replayed before newer messages (also on `/resume`); a failed or cut-off summary changes nothing; suggested once when fitting would drop more than a quarter of the window
- `/handoff <id>` (ADR 0020): the default (or writer) summarizes the thread read-only, `<id>` takes it over and becomes the default; asks before sending entries the summarizer never saw; `raw [n]` sends the last messages verbatim after asking
- A git worktree per read-only agent (ADR 0016): every CLI agent but the writer runs in its own mirror, synced with the checkout before each turn; `/worktrees` lists them, `/worktrees clean [id]` removes them; sessions are bound to the folder they ran in
- Tool approvals in the chat (ADR 0018): what the writer Claude wants to run shows as a card; `Ctrl-A`, then `y` once, `a` its suggested rule for the thread, `n` deny; every decision logged, grants bound to the destination and restored on `/resume`. Codex: opt-in `auto_review`
- `/usage` shows Claude's and Codex's plan limits (ADR 0014): 5-hour and weekly use and reset times, from Claude's stream and Codex's session files; 80%+ shows in the status line; kept across restarts in `limits.json`
- Vim keys (ADR 0015): `Esc` to Normal mode (`j`/`k`, `gg`/`G`, `Ctrl-U`/`Ctrl-D`, `h`/`l`, `o`, `y` copies via OSC 52, `x`, `?`, `q`), `i`/`a`/`/`/`:` back to typing; the mode shows in the status line
- `/log` (ADR 0024): the whole thread as Markdown in a temp file, opened in the `editor` set in `models.toml` (new files get `editor = "nvim"`), deleted when the editor closes
- Three-pane layout (ADR 0009): threads (`Ctrl-B`, `Enter` resumes), context per participant (`Ctrl-K`), status line, collapsible tool and handoff lines, Markdown replies, `Tab` focus
- `/resume` (ADR 0008, 0010): reopen a past thread with its chat, CLI sessions and model histories (only for participants still pointing where they did); threads from another checkout open read-only
- Commands (ADR 0008): `/help`, `/clear`, `/exit`, `/status`, `/usage`, `/context`, `/model test`, `/talk show|allow|deny`, `/budget`, `/turns`; `Tab` completion for commands and `@` ids, `Alt-Enter` new lines, `PgUp`/`PgDn` scrolling, `\/` escape; per-thread `usage.json`
- Models ask each other (ADR 0007): Claude's `ask` tool through `roundtable mcp`, talk policy, per-message turn and token limits, `/talk on|off`, inline handoffs, `Esc` cancels the chain
- Free models over the OpenAI-compatible API (ADR 0005): streaming replies, their own history fitted to the window, one retry on 5xx or a too-long request, keys from env or the OS keychain, redacted from the transcript
- Writer lock in the checkout (ADR 0012, accepted): one writer per checkout across every roundtable and data folder, survives renames; nobody edits outside git
- The writer may edit (ADR 0004, 0011): only a message to the writer alone, with its `permission_mode`; after a crash edits stay locked until `/quiet` (ADR 0010)
- Live model registry (ADR 0011): `models.toml` written on first run, edits applied while running (all or nothing), `/models`, `/model enable|disable|use`, identities bind sessions and history to a destination
- Claude Code and Codex in the chat (ADR 0004): `@claude`, `@codex`, `@all`, streaming replies, tool lines, queue when busy, `Esc` cancels (whole process group), sessions resumed, read-only for now, preflight with versions
- Transcript files (ADR 0010): append-only JSONL per thread, torn-line repair, atomic metadata, and only one roundtable running at a time
- Event loop (ADR 0002): one task owns the app state; terminal input and a 30 fps tick send events through one bounded channel; redraw only on change
- Rust skeleton (ADR 0001): pinned toolchain, empty table screen, terminal restored on exit and panic, file logging, CI
- Proposed ADRs 0001-0009 (stack, event loop, event log, adapters, model registry, model-to-model talk, commands, layout) and the README
- AGENTS.md: Codex context with its role, state and pending review
- Proposed ADR 0010 (JSONL files as the transcript) and 0011 (hot in-memory model registry)

### Removed
- The per-message turn limit (`max_turns`, `/turns`) and the turn count in the status line (ADR 0042): a team dialogue runs until it concludes; an old `max_turns = 0` still keeps talk off until `/talk on`. The token budget went in ADR 0040

### Fixed
- Linux keychain: zbus 6.11.1 for RUSTSEC-2026-0740 (one message could cut a program off from D-Bus or use up its memory)
- Linux keychain: zbus 6.9.0 for RUSTSEC-2026-0724 (a message with an unknown header field could cut a program off from D-Bus)
- A cancelled, repointed or replaced turn can no longer be approved, by you or by a thread rule: its waiting cards are denied and expire at once (ADR 0018)
- Archived threads start no `/compact` or `/handoff`, and `/model add` questions can be answered there (ADR 0035)
- `/handoff` (ADR 0020): Esc, `x`, quit, or disabling, removing or repointing either model ends it for good, each with one `settle` line; a late or queued turn sends nothing and leaves the default
- `/handoff` (ADR 0020): once the summary is done, changing or disabling the model that wrote it no longer blocks the handoff; when the target changes, the summary still running for it is cancelled
- `/model remove` is refused while `writer` or `default` names the model, disabled or not; it takes effect only after `models.toml` is written, the id stays reserved until its mirror is cleaned, and an unwritable or unreadable `removed.json` is shown (ADR 0032)
- A turn's usage is credited to the model and destination that ran it, also after a repoint, on `/resume` and for a late `/compact` result (ADR 0033)
- Switching a model away and back in one thread shows its earlier token total again in `/context` and the context pane, as `/resume` does (ADR 0033)
- Outside git, a `.git` here or above that can't be checked keeps edits locked instead of counting as absent (ADR 0044)
- A note between models is shown and logged as a note, not as an ask, also on `/resume` and in `/log` (ADR 0024, 0035)
- Linux: a turn cancelled while its key lookup waits behind another one's unlock prompt no longer opens a prompt of its own (ADR 0043)
- Two display names that completion reads as the same (`Straße`, `STRASSE`) are refused, naming both models; a `models.toml` that had such a pair no longer loads until one is renamed (ADR 0030)
- `/status` keeps the CLI version and its warning next to a rejected model's reason (ADR 0004); `/model add` refuses a name that differs only by case or `ß` at the name question, not at the end
- Archived-thread check matches asks to replies per run, and retries are forgotten on `/clear` (ADR 0035)
- `/status` and `/model test` warn on an untested CLI version and no longer call a CLI ready: they say it was found, and that login and model were not checked (ADR 0004, 0008)
- Tool lines show the whole call when expanded: an Edit shows its old and new text with real newlines, not a 100-character cut of raw JSON; the collapsed line names the file or command
- The transcript records a waiting message as `queued`, and `cancelled` if it never runs (ADR 0010), and every applied registry change, talk policy included, as a `status` line (ADR 0011)
- A message sent while roundtable is quitting is refused instead of staying `queued` in the transcript; the log tells an unset default or writer from one that is missing or disabled, and an absent `allow` entry from an empty one (ADR 0010, 0011)
- Codex audit: tool approvals and "allow for this thread" grants bind to the participant as well as its destination; a key in an `ask` prompt or approval rule is hidden, and tool lines and approval cards are cut only after redaction; a CLI turn finishes only on its end event, and a reply is capped at 4 MiB; a CLI whose `--version` fails is not ready
- A message queued for a model that was rejected or became unavailable no longer starts, and a repointed or re-added model starts available (ADR 0028)
- `/model add` (ADR 0022): Esc closes the wizard without cancelling running replies; a pasted key after `env:`/`keyring:` and unsafe keyring names are refused; reserved ids are asked again instead of failing at the write; only shown numbers pick a model; a provider's window of 0 is ignored; an over-size model list says so
- A model removed and added back starts fresh, by hand, `/model add` (free models now get a token too) or CLI: no old grants, history, session or unavailable state; a reload or command edit that strips or swaps an `instance` token is refused and writes nothing, as are a blank `models.toml` and, while `removed.json` can't be read, one that drops a model; a repointed model's token count restarts (ADR 0029)
- `/model remove` survives a crash halfway: the removal is recorded before the entry goes, so old grants never come back; its id stays reserved until its mirror is clean, also after a restart and for a hand edit; a mirror that can't be checked is no longer reported clean (ADR 0032)
- `/compact` (ADR 0021): a compaction from before `/clear`, `/resume` or a repoint is cancelled and its late result never lands on a newer one; Esc stops it; its tokens count in `/context` and the transcript; the checkpoint takes effect only once it is on disk; no hint to compact while one runs
- Approvals (ADR 0018): a second `Ctrl-A` no longer counts as `a` (a thread-wide grant); `[a]` is offered only for a rule roundtable can match; a request roundtable can't read is denied at once instead of leaving Claude waiting; a repointed model is told its request expired, not that the owner denied it
- After Codex's review: `/log` files live in a temp folder of their own per data folder, and only that folder is cleaned at start (before, any `roundtable-*.md` in the temp dir was deleted); Ctrl-C meant for the editor no longer kills roundtable; `/log` works on a thread resumed from another checkout
- After Codex's review: paging (`PgUp`, `Ctrl-U`) moves the view even with a line selected; `h`/`Tab` skip a threads pane the narrow layout hides; the picked thread stays in view; `/` or `:` in Normal mode puts a half-typed message aside instead of sending it with the command; input wraps by grapheme (joined emoji stay whole); a broadcast nobody can answer keeps the prompt and says so
- After Codex's review: plan limits belong to the destination that reported them (a repointed, disabled or removed model shows none), use Codex's own sample time, read only the end of Codex's session file, keep the last reading when Claude reports no windows, and show `limited until` in the context pane; parsers tested against recorded CLI lines
- Transcript events carry `turn` (the user message they descend from) and `parent` (the event that caused them), as ADR 0010 says; they were always empty
- Long prompts wrap in the input box (up to 8 rows, then the last ones) and the cursor stays in view; a pasted multi-line block goes into the input whole instead of sending at its first line break
- The `ask` socket falls back to a short owner-only temp folder when the data folder path is too long for a Unix socket (startup failed)
- Writer safety after Codex review: broadcasts never write, explicit safe default modes, waiting writers keep order, the crash lock covers the whole git checkout and fails closed on unreadable history or git errors, `/quiet` unlocks only after the settle is on disk
- Transcript, sessions and logs are readable by the owner only (data folder 0700, files 0600)

### Changed
- `keyring:` keys are read directly (ADR 0043): `secret-service` 6 on Linux, the Security framework on macOS; the `keyring` crate and the unmaintained `zvariant`, `zbus_names` and `zvariant_derive` are gone. Same entries as before; Windows is no longer covered
- The writer may edit when roundtable runs outside git, its lock kept in the data folder (ADR 0044)
- serde_json 1.0.157: RUSTSEC-2026-0649 and RUSTSEC-2026-0650 (cargo audit)
- The chat and the context pane show each instance by its name, with its `@id`, model and state; a removed instance shows `(removed)`; instances of one CLI share a colour (ADR 0036)
- `/usage` groups tokens and cost by model rather than by model id (ADR 0033)
- Notes between models (NOTE), retry-safe asks, and archived threads after a restart (ADR 0035)
- Asks between models no longer block the caller: an ask is acknowledged at once, queued behind a busy model (cap `queue_max`, default 100), and its reply reaches the caller's next prompt; asks nest up to `max_depth` (default 6); a finished caller no longer cancels its asks (ADR 0035)
- Who may get the `ask` tool is set per model in `models.toml` (`ask`, default on for a cli); no provider is hardcoded (ADR 0035)
- Archminimal colours and rounded borders (ADR 0026): the 16 ANSI colours mapped to the owner's theme, cyan focus, a solid Insert pill, `⎿` for tool and handoff lines
- ADR 0023 (ACP adapter) deferred until there is an ACP agent with a verified read-only mode and a recorded fixture
- The writer's unset `permission_mode` is now `acceptEdits` for Claude (was `default`, which refused every edit it couldn't ask about): an existing config without the key behaves differently after the upgrade (ADR 0018)
- The writer may edit from any message that reaches it, `@all` and `default = "all"` included (ADR 0017); `@all?` keeps everyone read-only, and the echo shows who may edit
- ADRs 0016-0023 accepted, each revised after Codex's critique: worktree per agent, writer edits from any message, approvals in the chat, `/fork`, `/handoff`, `/compact`, `/model add`, ACP adapter
- Proposed ADRs 0014-0024: `/usage` plan limits, vim keys, worktree per agent, writer edits from any message, approvals in the chat, `/fork`, `/handoff`, `/compact`, `/model add`, ACP adapter, `/log` (0024; the first `/log` draft, 0013, rejected)
- ADRs 0015 (vim keys) and 0024 (`/log`) accepted
- `default = "all"` (or `/model use all`): a message without an @mention goes to everyone, read-only like `@all`; `@<id>` still picks one, and only the writer named alone may edit
- Speaker colours: you are cyan, Codex (the reviewer) is green
- README brought up to date: what is built, `/model remove`, adding CLI agents, archived threads, the `make` commands
- README matches the ADRs: roadmap in build order with progress, worktree decision, hot-registry and disable behaviour, chat-only models, requirements
- ADRs 0010 and 0011 accepted
- ADRs 0001, 0002, 0004, 0005, 0007, 0008, 0009 accepted; 0003 (SQLite) and 0006 (registry) rejected
- ADR 0004: single-writer limit decided, git worktree per agent
