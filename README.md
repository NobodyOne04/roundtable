# roundtable

A terminal console where Claude Code, Codex and free models sit at one table, and you watch them talk.

> **Status: in daily use.** Every planned step is built except `/fork` and an ACP adapter, which
> wait for things outside this repo (see [Roadmap](#roadmap)). The decisions behind it are in
> [`docs/adr/`](docs/adr/README.md).
>
> **Screen preview:** [docs/design/screen.html](docs/design/screen.html), the current design
> in its colours (open the file in a browser; GitHub shows its source).

## What it is

One chat, several participants:

- **Agents**: Claude Code, Codex and agy (Gemini), driven through their own CLIs and your own logins.
  They edit files and run tools.
- **Models**: any OpenAI-compatible endpoint: Ollama, LM Studio, OpenRouter free models,
  Groq, Gemini. Chat only: they answer, review and give second opinions; they don't edit
  files or start conversations with others.

What makes it different from running them side by side: participants can **ask each other**
(`claude → codex`), and every exchange shows inline in the chat with the exact prompt sent,
the reply, and the tokens it cost.

```
┌ threads ─┬ conversation ──────────────────────────────┬ context ────────┐
│ #auth    │ you    › fix the login bug                 │ claude  ? 41k ↑ │
│ #review  │ claude › plan…                             │ codex   ? 12k ↑ │
│          │   ↳ claude → codex  [handoff ▸]            │ llama ██░ ~38%  │
│          │ claude › applying fix  [tool: edit ▸]      │ (disabled)      │
├──────────┴────────────────────────────────────────────┴─────────────────┤
│ > @codex review this                                              talk:on│
└─────────────────────────────────────────────────────────────────────────┘
```

## Features

- `@claude`, `@codex`, `@all` to address participants; no mention goes to the default.
  With `@all`, every enabled participant answers you independently. `default = "all"`
  (or `/model use all`) makes every message without a mention an `@all`. `@all?` sends to
  everyone with nobody editing.
- Slash commands like Claude Code (`/help` lists them, `Tab` completes them and `@` ids):
  `/status`, `/usage [thread|today|all]`, `/context [id]`, `/models`,
  `/model add`, `/model enable|disable|use|test|remove <id>`,
  `/talk on|off|show|allow a->b|deny a->b`, `/clear`, `/resume [n|id]`, `/log`, `/handoff`,
  `/compact [id]`, `/worktrees [clean [id]]`, `/exit`, `/quiet`. `Alt-Enter` adds a line, `PgUp`/`PgDn` scroll, `\/` sends a literal
  slash. `/fork` comes later ([ADR 0008](docs/adr/0008-slash-commands-and-mentions.adr)).
- `/model add` adds a model one question at a time. `claude`, `codex` or `agy` adds another agent on
  that CLI ([ADR 0034](docs/adr/0034-instance-add-and-remove.adr)): its model, a unique name,
  whether it may ask others. A free model ([ADR 0022](docs/adr/0022-model-add.adr)) needs:
  provider (`ollama`, `lmstudio`, `openrouter`
  or `other` with its URL), a key reference if it needs one (`env:VAR` or
  `keyring:<name>`; the chat prints the command to store the key, which is never typed into
  roundtable), the model from the endpoint's list (or typed), an id, the context window.
  The URL is checked before any key goes to it, the whole file is validated with the new
  entry before it is written (comments kept), then `/model test` runs on it. `Esc` aborts
  with nothing written.
- `/model remove <id>` takes a model out of `models.toml` and cleans its mirror
  ([ADR 0032](docs/adr/0032-instance-lifecycle.adr)). It is refused while the model is the
  default, the writer, named in `[talk] allow`, or answering. Its lines stay in the transcript,
  marked `(removed)`; added again, it starts fresh, with none of its old approvals, history or
  sessions.
- `/compact [id]` keeps a free model's long thread from losing its start
  ([ADR 0021](docs/adr/0021-compact.adr)): the model summarizes its own history in chunks
  that fit its window, and from then on gets the summary, then the newer messages. Without
  an id, every free model with history. A failed or cut-off summary changes nothing;
  `/context` shows where it was compacted. When fitting would drop more than a quarter of
  the window, the chat suggests it once. Claude and Codex compact on their own.
- `/handoff <id> [note]` passes the thread on: the default (or the writer, with
  `default = "all"`; or `from <id>`) summarizes it read-only, `<id>` gets the summary and
  answers with its first step, then becomes the default (`writer` stays). If the summarizer
  hasn't seen parts of the thread, you're asked before they go to it. `/handoff <id> raw [n]`
  sends the last `n` messages verbatim instead, after asking.
- `/resume` reopens a past thread: the chat, each CLI's session and each free model's
  history come back, and new messages continue it. A thread from another checkout opens
  read-only. One that was closed while a model still waited for another's answer is archived: you
  can read it, but it takes no new messages.
- `/log` opens the whole thread as Markdown in your `editor`, notes between models included.
- Add any free model with a few lines of config, no rebuild, no restart: the registry is
  hot, so edits to the file or `/model …` commands apply at once. An edit with an error
  is not applied at all; the chat shows the error and the old registry stays live.
- Disable a model at any time: its running reply and queued messages are cancelled, and
  it keeps its history for when you enable it again.
- Model-to-model talk with a policy matrix (who may ask whom), a nesting limit, and
  a global off switch.
- One writer per checkout: only the `writer` agent edits files, one turn at a time across
  all threads; everyone else is read-only and runs without your own MCP servers and hooks,
  which could write. Each non-writer runs in its own git worktree, synced with the writer's
  uncommitted work before every turn, so what slips past its flags lands there (ADR 0016).
- Every message, handoff and blocked call is kept as plain JSONL files, one folder per
  thread (`tail -f` it to watch live): replay, resume, usage per model. A thread is tied to
  the checkout it started in; resumed elsewhere, it is read-only.

## Config

`models.toml` in your config dir (Linux: `~/.config/roundtable/`, macOS:
`~/Library/Application Support/roundtable/`), written on first run with `claude` and `codex`
and commented. Edit it while roundtable runs: changes apply within a fraction of a second.
A file with any error is not applied; the chat shows the error with its line and the
previous registry stays. `/model enable|disable|use <id>` change it from the chat, keeping
your comments. Example with a free local model added:

```toml
default = "claude"
writer = "claude"   # the only one that edits files
editor = "nvim"     # /log opens the thread here; the temp file is deleted on exit

[[model]]
id = "claude"
kind = "cli"
cmd = "claude"
role = "lead"
enabled = true
# model = "claude-opus-5-5"         # passed to the CLI
# permission_mode = "acceptEdits"   # only for the writer's own turns; bypass is refused

[[model]]
id = "codex"
kind = "cli"
cmd = "codex"
role = "reviewer"
enabled = true

[[model]]
id = "llama"
kind = "openai"
base_url = "http://localhost:11434/v1"
model = "llama3.3"
context_window = 128000
enabled = true

[talk]
enabled = true
allow = { claude = ["codex", "llama"], codex = [] }
```

**agy (Gemini)** (ADR 0045) sits like Claude and Codex, on your agy login: `/model add` → `agy`, or by hand,
with any model from `agy models`:

```toml
[[model]]
id = "helium"
kind = "cli"
cmd = "agy"
model = "gemini-helium-high"
repos = ["github.com/you/repo"]   # required: the only repos it may see
# permission_mode = "accept-edits" # only for the writer's own turns; or "plan"
```

- **Where**: what it reads goes to Google, its web searches too (they can't be turned off). So it sits only in a
  checkout whose `origin` is in `repos`; anywhere else `@all` skips it and `@helium` says why.
- **As `writer`** it edits the checkout with your own agy rules, skills, hooks and MCP servers. Commands run only inside
  agy's sandbox: it has no way to ask you, so anything that would leave the sandbox is refused.
- **Otherwise** it is read-only in its mirror, without your agy setup. A mirror with an `.agents` or `.gemini` folder
  (agy would run its hooks) or a link that leads out of the repo is refused.
- Both rely on agy's own permission checks: after an agy update, repeat ADR 0045's probes before trusting it.

Free models answer in the chat like the agents, from their own history (what you sent them
and what they replied), trimmed oldest-first to fit `context_window` (default 8192) while
keeping `max_output_tokens` (default 4096) free for the reply. They never edit files.

API keys are never written here: use `key = "keyring:<name>"` (OS keychain, service
`roundtable`: `security add-generic-password -s roundtable -a <name> -w` on macOS) or
`key = "env:<VAR>"`. Keys are read for each request (shorter than 8 characters is refused)
and removed from everything roundtable shows, logs or saves, whichever participant printed
them. `connect_timeout_s` (default 10) and `idle_timeout_s` (default 120) tune the HTTP
timeouts; redirects are never followed; a literal key is refused, and so is a key over plain `http://` to a
non-local host. Changing a model's `cmd`, `base_url` or `model` makes it a new destination:
its old session and history are not carried over.

## Build and run

```sh
make release                         # or: cargo build --release --locked
./target/release/roundtable          # Ctrl-C twice, or Ctrl-D on an empty line, to quit
./target/release/roundtable --outside-repo   # let Codex run outside a git repo
```

`make` lists every command. The ones for working on it:

| Command | What it does |
|---|---|
| `make run` | debug build and run; options go in `ARGS`: `make run ARGS=--outside-repo` |
| `make test` | all tests, or the matching ones: `make test T=handoff` |
| `make snapshots` | accept changed UI snapshots, then review the `.snap` diff |
| `make check` | what CI requires: format, clippy, layer rule, tests, `cargo audit` (needs `cargo install --locked cargo-audit`) |

Type to talk to Claude; start a line with `@codex` or `@all` to address others. `Esc`
cancels running replies and switches to Normal mode.

`/usage` starts with each CLI's plan limits, as Claude's `/usage` and Codex's `/status`
show them: how much of the 5-hour and weekly window is used and when it resets, from
Claude's stream and Codex's own session files (`~/.codex/sessions`, or `$CODEX_HOME`).
A window at 80% or more also shows in the status line.

**Keys, vim-style** ([ADR 0015](docs/adr/0015-vim-keys.adr)). Insert mode (the input box) types;
`Esc` goes to Normal mode, shown in the status line. Normal mode: `j`/`k` move between chat
lines, `Enter` or `o` expands a tool or handoff line, `y` copies the selected line (OSC 52:
needs `set-clipboard on` in tmux), `gg`/`G` top and bottom, `Ctrl-U`/`Ctrl-D` scroll, `h`/`l`
threads and chat, `x` cancels running replies, `?` help, `q` hides the side panes and quits
when pressed twice; `i` or `a` back to typing, `/` or `:` starts a command. In both modes:
`PgUp`/`PgDn` scroll, `Ctrl-B`/`Ctrl-K` toggle the side panes, `Ctrl-C` twice quits.

**The screen.** Threads on the left (`Ctrl-B` hides it; pick one and `Enter` to resume),
the conversation in the middle (replies rendered as Markdown; tool calls and handoffs as
one-liners that `Enter` or `o` expands), each participant on the right (`Ctrl-K`): state, role,
how full its window is (`~NN%` for free models, `?` for CLI agents, which keep their own
context) and tokens this thread. The status line shows the talk switch, the edit lock and
waiting approvals. `Tab` completes, or moves
between input, chat and threads. Under 100 columns the side panes hide.

**Who may edit.** Only the `writer` from `models.toml` (default `claude`), whenever a message
reaches it, alone or in a broadcast ([ADR 0017](docs/adr/0017-writer-edits-from-any-message.adr)):
the chat shows `you → claude (may edit)` or `you → claude, codex (claude may edit)`. Start a
message with `@all?` and nobody edits. It runs with your own
setup and the `permission_mode` you give it; unset means `acceptEdits` for Claude and
`workspace-write` for Codex, never what your own CLI config says. Whatever else Claude wants
to do that needs approval (most shell commands) comes to you as a yellow card in the chat
([ADR 0018](docs/adr/0018-approvals-in-the-chat.adr)): `Ctrl-A` gives it the keys, then `y`
allows once, `a` allows Claude's suggested rule (e.g. `Bash(cargo test:*)`) for the rest of
the thread, `n` denies, `Esc` leaves it waiting. The status line counts waiting cards; every
decision is logged. Codex has no such channel: `auto_review = true` lets its own reviewer
approve the writer's escalations (wider than its sandbox, so off by default). Everyone else
is read-only: plan mode for Claude, the read-only sandbox for Codex, both without your own
MCP servers, hooks and plugins, and each in its own mirror of the checkout
(`<data>/worktrees/`): synced before each of its turns (HEAD, uncommitted changes and
untracked files; ignored files like `target/` are not copied, so it builds there itself),
never copied back (needs git 2.35 or later). `/worktrees` lists the mirrors with their sizes, `/worktrees clean [id]`
removes them. Not mirrored yet: a checkout with no commit, a sparse checkout, a populated
submodule, an untracked nested repository; those turns fail and say why rather than review a partial copy.

**After a crash.** Only one writer edits a checkout at a time, across every roundtable on
it, whatever its data folder: the lock and a crash marker live in the checkout's own git
folder (`.git/roundtable/`), so they move with it if it is renamed. If roundtable dies while
the writer works, the CLI may keep editing; on the next start in that checkout edits stay
locked (every turn read-only) and the chat shows the marker. Check nothing is running, then
type `/quiet`. Outside a git checkout (say `~/projects`, a folder of repos) the writer edits
the same way, its lock kept in roundtable's data folder; read-only agents then read that
folder directly, with no mirrors, and a roundtable started inside a repo below it doesn't see
that writer (ADR 0044). If git can't tell the checkout
(git missing, a broken worktree, `GIT_DIR`/`GIT_WORK_TREE` set) edits stay locked.

**Models asking each other.** Claude and Codex seats get an `ask` tool: one can put a
question to another participant mid-turn; the reply comes back and the asker finishes its
answer in a follow-up turn (ADR 0039). That follow-up is a turn of its own and read-only,
the writer's too: to act on the advice, send it a new message. Each exchange shows inline (`claude → codex`) and
is kept in the transcript, blocked ones too. Who may ask whom is the `[talk] allow` matrix
(default: nobody). There is no turn or token cap per message (ADR 0040, 0042): models
can keep asking each other until a dialogue concludes, so watch the chat; `/talk off` refuses
new asks. An asked model never edits files, `Esc`
cancels the whole chain, and a busy model's asks wait in its queue. Setting it up, step by
step: [Setting up the table](#setting-up-the-table).

**Waiting writers.** If you change `writer` while the old one is still editing, a message
to the new writer waits until the old one is done instead of editing alongside it.

## Setting up the table

The `roundtable-setup` skills (Claude: `workflow` plugin; Codex: `~/projects/codex`) follow
these steps. Two kinds of mistake look different: a file roundtable can't accept (a typo in
`allow`, a duplicate name) is refused with an error in the chat and the previous registry stays,
so your edit never took effect; a valid file can still leave a model without the `ask` tool
(an empty `allow` list), and nothing says so. Mentioning a display name instead of an id is
caught only when you send: `no one called @Opus: Opus is @claude`.

1. **Tools.** `roundtable` on `PATH`; for each seat, its `cmd` installed, logged in and at a
   version from [Requirements](#requirements) (Claude Code 2.1.333 or later for the note that
   tells a model whom it may ask). Codex asking was probed with 0.172.0 only (the tool call
   reached roundtable's socket); whether a whole exchange works with your version is what the
   live check in step 5 shows. Codex seats need a git checkout (or `--outside-repo`) and
   no project `.codex/config.toml` in the launch folder or above (a read-only Codex seat runs
   in a mirror of the checkout, which is checked too: a turn refused for it says so).
2. **Seats** in `models.toml` ([Config](#config); back it up first). Each `[[model]]` has:
   - `id`: what `@` routes by. Lowercase letters, digits and `-`; `all`, `user`, `router` and
     `you` are reserved. `@Haiku` reaches `haiku`; a display name never routes.
   - `name`: what the chat shows, unique; completion and hints use it (`@Opus` → `@opus`).
     `@all` and `@all?` are always broadcasts, even if a seat is named `all`.
   - `kind = "cli"`, `cmd` (`claude` or `codex`), `model`, `role`, `enabled`.

   `writer` (optional) is the one enabled CLI seat that may edit files; `default` gets
   messages without `@` (`"all"` for everyone). Renaming an id: change `writer`, `default` and
   both sides of `allow` with it; that model starts a fresh session.

   ```toml
   default = "all"
   writer = "opus"

   [[model]]
   id = "opus"
   kind = "cli"
   cmd = "claude"
   # model = "claude-opus-5-5"   # optional; without it the CLI's default model
   name = "Opus"
   role = "lead"
   enabled = true

   [[model]]
   id = "astra"
   kind = "cli"
   cmd = "codex"
   # model = "gpt-6.2-astra"     # optional, checked only when a turn runs
   name = "Astra"
   role = "reviewer"
   enabled = true

   [talk]
   enabled = true
   allow = { opus = ["astra"], astra = ["opus"] }
   ```
3. **Who may ask whom**, `[talk] allow`, one list per asking id. A model gets the `ask` tool
   only if talk is on (`/talk on`), it is an enabled CLI seat without `ask = false`, and its
   list is not empty: these fail silently (no tool, no note about whom to ask), so check them
   yourself. `ask tool: …` in the chat means roundtable couldn't prepare the tool's config for
   that turn; an MCP server that fails later, inside the CLI, shows no such notice. Free models can be
   asked but don't ask; no one asks itself. Everyone-asks-everyone is one list per id naming
   all the others. An edge only permits: each one lets your prompts reach one more provider,
   and further along a chain (if `opus` may ask `astra` and `astra` may ask a hosted model,
   your question to `opus` can travel there), so check where a seat can reach before sending
   anything sensitive.
4. **Static check.** `/models` (who is seated and available), `/talk show` (the edges you
   configured, including ones that can't run now, such as a seat with `ask = false`). A
   refused ask says why (`blocked: …`); a missing tool says nothing (step 3).
5. **Live check**, best with no `writer` line (a direct message to the writer may edit). For
   each CLI seat: `/clear` (a new thread, and every CLI on a new session), then
   `@<seat> whom may you ask?` naming no one: the answer shows it got the note. `/clear`
   again, so the first real ask also runs on a fresh session:
   `@<claude seat> ask @<other> how it is doing`, or `@<codex seat> ask @<claude seat> …`.
   It works when the question shows nested under the asker, the other model's reply under
   it, and the asker's answer back at the top. Claude seats also show
   `ran [tool] mcp__roundtable__ask`; Codex seats show no tool line. Then, without `/clear`,
   ask again from the same seat: that resumes its session (the seat's session id in the
   thread's `sessions.json` is the same before and after), and the nested question, reply
   and answer must show again. To check that a resumed Codex sees a changed list: define a
   third seat, check `/models` shows it ready and `/talk show` lists the new edge in Codex's
   `allow` (keep the list non-empty), then ask Codex whom it may ask, naming no one; it
   should name the new seat.

## Requirements

- macOS or Linux.
- The agent CLIs, installed and logged in. Tested with Claude Code 2.1.331 and 2.1.332,
  agy 1.6.6, and codex-cli 0.171.0 (0.172.0 for the plan-limit reader; its two-turn recording is pending).
  Their JSON output changes between versions, so others may misbehave: `/status` and
  `/model test` warn on any version but 2.1.331, 2.1.332, 1.6.6 and 0.171.0. Both only run
  `--version`; neither checks that the CLI is logged in or that the model answers. A model that may ask
  is told whom with `--system-prompt-snapshot off`, which needs Claude Code 2.1.333 or later.
- Start it inside a git repo; outside one, Codex is unavailable unless you pass
  `--outside-repo`. Codex is also unavailable in a project that has its own
  `.codex/config.toml` (here or in a parent folder): such a config can start MCP servers
  or run programs that a read-only turn couldn't stop.
- One roundtable at a time; a second instance exits with "already running".
- For free models: any OpenAI-compatible endpoint, e.g. Ollama (`brew install ollama`, then
  `ollama pull llama3.3`) or LM Studio locally, or OpenRouter / Groq / Gemini with a key.

## Privacy

Prompts and replies are stored locally as JSONL files under `roundtable/threads/` in your
data dir, because the
transcript is the product. Configured API keys are redacted before anything is written;
secrets you paste into the chat yourself are not detected. Content goes only to the
participants you address **and** to those they are allowed to `ask` under `[talk]`, which
may be hosted models. `/talk off` stops all indirect delivery.

## Stack

Rust, tokio, ratatui, plain JSONL files for the transcript, MCP for the `ask` tool. Why each:
[`docs/adr/`](docs/adr/README.md).

The code has four layers ([ADR 0037](docs/adr/0037-code-layout.adr)), each depending only on
the ones inside it:

- `src/domain/`: pure rules and data;
- `src/application/`: `App`, the events it takes, the effects it returns, and the text the
  chat shows;
- `src/adapters/`: the CLIs, the HTTP chat, the MCP server and the drawing;
- `src/infra/`: files, locks, git, processes and the event loop.

`domain` and `application` read no files, processes, network, environment or clock.
`scripts/check-layers.sh` enforces this in CI. The library exposes only what the binary
uses (`runner`, `mcp`), so the compiler reports unused code.

## Design

![The current screen: threads, conversation, context, input and status line](docs/design/screen.png)

The screen as it is now, in archminimal colours (ADR 0026 decides the palette). The page it
was made from is [docs/design/screen.html](docs/design/screen.html), and the first colour review
is [docs/design/theme-preview.html](docs/design/theme-preview.html).

## Roadmap

Built in dependency order, one ADR per PR ([index](docs/adr/README.md)):

| Step | ADR | What you get | State |
|---|---|---|---|
| 1 | [0001](docs/adr/0001-rust-tokio-ratatui.adr) | Skeleton: toolchain, terminal safety, CI | done |
| 2 | [0002](docs/adr/0002-single-owner-event-loop.adr) | Event loop: one owner of state, events in, effects out | done |
| 3 | [0010](docs/adr/0010-filesystem-event-log.adr) | Transcript as JSONL files, single-instance lock | done |
| 4 | [0004](docs/adr/0004-cli-agent-adapters.adr) | Claude Code and Codex in the chat, read-only until 0011 | done |
| 5 | [0011](docs/adr/0011-hot-model-registry.adr) | Hot model registry, `writer`, enable/disable | done |
| 6 | [0005](docs/adr/0005-openai-compatible-models.adr) | Free models over the OpenAI-compatible API | done |
| 7 | [0007](docs/adr/0007-model-to-model-communication.adr) | Model-to-model `ask`, talk policy, limits, `/talk on\|off` | done |
| 8 | [0008](docs/adr/0008-slash-commands-and-mentions.adr) | Full command set and completion | done |
| 9 | [0009](docs/adr/0009-tui-layout.adr) | Three-pane layout | done |
| 10 | [0024](docs/adr/0024-log-command.adr) | `/log`: the whole thread as Markdown in your configured editor | done |
| 11 | [0015](docs/adr/0015-vim-keys.adr) | Vim keys: Insert and Normal modes | done |
| 12 | [0014](docs/adr/0014-usage-plan-limits.adr) | `/usage` shows Claude's and Codex's 5-hour and weekly limits; 80%+ in the status line | done |
| 13 | [0017](docs/adr/0017-writer-edits-from-any-message.adr) | The writer edits from any message; `@all?` keeps everyone read-only | done |
| 14 | [0018](docs/adr/0018-approvals-in-the-chat.adr) | Tool approvals in the chat; the writer's unset mode is `acceptEdits` | done |
| 15 | [0016](docs/adr/0016-worktree-per-agent.adr) | A git worktree per read-only agent | done |
| 16 | [0020](docs/adr/0020-handoff.adr) | `/handoff`: pass the thread to another model | done |
| 17 | [0021](docs/adr/0021-compact.adr) | `/compact`: summarize a free model's history | done |
| 18 | [0022](docs/adr/0022-model-add.adr) | `/model add`: add a free model from the chat | done |
| 19 | [0023](docs/adr/0023-acp-adapter.adr) | An ACP adapter for other coding agents (waits for an agent you want at the table, with a verified read-only mode and a recorded fixture) | |
| 20 | [0019](docs/adr/0019-fork.adr) | `/fork`: branch the thread (waits for a recorded Codex `exec fork` fixture) | |
| 21 | [0026](docs/adr/0026-archminimal-colours.adr) | Archminimal colours on the ANSI palette, rounded borders | done |
| 22 | [0035](docs/adr/0035-shared-space-and-point-to-point-messages.adr) | Asks between models: async, queued, owed replies, notes, nesting by depth (temporary; live check pending) | done |
| 23 | [0029](docs/adr/0029-instance-identity.adr) | Instance identity: a re-added instance never inherits old approvals | done |
| 24 | [0032](docs/adr/0032-instance-lifecycle.adr) | `/model remove`, refused while the instance is the default, the writer or in `[talk].allow`; its mirror is cleaned with it | done |
| 25 | [0031](docs/adr/0031-writer-with-several-instances.adr) | One writer per checkout among several instances | done |
| 26 | [0027](docs/adr/0027-agent-instances.adr) | An instance is one registry entry, with a `name` | done |
| 27 | [0030](docs/adr/0030-instance-display-names.adr) | Display names, unique | done |
| 28 | [0028](docs/adr/0028-cli-model-selection.adr) | The model is free text, checked when a turn runs; a rejected model marks the instance unavailable (a heuristic until CLI error fixtures pin the wording) | done |
| 29 | [0033](docs/adr/0033-usage-per-instance.adr) | `/usage` grouped by model, one plan window per account | done |
| 30 | [0034](docs/adr/0034-instance-add-and-remove.adr) | Add and remove CLI instances from the chat | done |
| 31 | [0036](docs/adr/0036-instance-presentation.adr) | Instances shown by name | done |
| 32 | [0037](docs/adr/0037-code-layout.adr) | Code layout: domain, application, adapters, infra; the layer rule checked in CI | done |
| 33 | [0038](docs/adr/0038-no-panics-in-product-code.adr) | Product code never panics: clippy denies `unwrap`, `expect`, `panic!` | done |
| 34 | [0039](docs/adr/0039-dialogues-return-to-depth-0.adr) | Model dialogues run to an answer and return to depth 0 | done |
| 35 | [0040](docs/adr/0040-no-token-budget.adr) | No token budget for model-to-model talk | done |
| 36 | [0042](docs/adr/0042-no-turn-limit.adr) | No turn limit for model-to-model talk (deprecates 0041) | done |
| 37 | [0043](docs/adr/0043-keychain-zbus6.adr) | Keychain keys read directly: secret-service 6 (zbus 6) on Linux, Security framework on macOS | done |
| 38 | [0044](docs/adr/0044-writer-outside-git.adr) | The writer may edit outside git too | done |

### Waiting

- [0019](docs/adr/0019-fork.adr): `/fork`, waits for a recorded Codex `exec fork` fixture where the parent advances after the fork.
- [0023](docs/adr/0023-acp-adapter.adr): an ACP adapter, deferred until there is an agent to seat, with a verified read-only mode and a recorded fixture.

## License

Apache License 2.0. See [LICENSE](LICENSE).
