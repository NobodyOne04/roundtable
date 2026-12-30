# Architecture decisions

One decision per file, `NNNN-short-title.adr` (Markdown content). Numbers are never reused.
Implementation order: see the note under the table.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-rust-tokio-ratatui.adr) | Rust, tokio and ratatui as the stack | Accepted |
| [0002](0002-single-owner-event-loop.adr) | One task owns the state; everything else sends events | Accepted |
| [0003](0003-sqlite-event-log.adr) | Append-only SQLite event log is the transcript | Rejected |
| [0004](0004-cli-agent-adapters.adr) | CLI agents through their JSON streaming modes, ACP later | Accepted |
| [0005](0005-openai-compatible-models.adr) | Free and side models through one OpenAI-compatible adapter | Accepted |
| [0006](0006-model-registry-config.adr) | Model registry in TOML, enable/disable, keys in the OS keychain | Rejected |
| [0007](0007-model-to-model-communication.adr) | Model-to-model talk: an `ask` tool, a policy matrix and hard limits | Accepted |
| [0008](0008-slash-commands-and-mentions.adr) | Slash commands and @mentions | Accepted |
| [0009](0009-tui-layout.adr) | Three-pane layout: threads, conversation, context | Accepted |
| [0010](0010-filesystem-event-log.adr) | Append-only JSONL files are the transcript (replaces 0003) | Accepted |
| [0011](0011-hot-model-registry.adr) | Model registry lives in memory, changes hot, persists to TOML (replaces 0006) | Accepted |
| [0012](0012-checkout-writer-lock.adr) | The writer lock lives in the checkout (amends 0010) | Accepted |
| [0013](0013-log-command.adr) | `/log`: read the thread in your editor | Rejected |
| [0014](0014-usage-plan-limits.adr) | `/usage` shows each CLI's plan limits | Accepted |
| [0015](0015-vim-keys.adr) | Vim keys for moving around (amends 0008) | Accepted |
| [0016](0016-worktree-per-agent.adr) | A git worktree per read-only agent | Accepted |
| [0017](0017-writer-edits-from-any-message.adr) | The writer may edit from any message (amends 0004) | Accepted |
| [0018](0018-approvals-in-the-chat.adr) | Tool approvals in the chat | Accepted |
| [0019](0019-fork.adr) | `/fork`: branch the current thread | Accepted |
| [0020](0020-handoff.adr) | `/handoff`: pass the thread to another model | Accepted |
| [0021](0021-compact.adr) | `/compact`: summarize a free model's history | Accepted |
| [0022](0022-model-add.adr) | `/model add`: add a free model from the chat | Accepted |
| [0023](0023-acp-adapter.adr) | An ACP adapter for other coding agents | Accepted |
| [0024](0024-log-command.adr) | `/log`: the whole thread as Markdown in the configured editor (replaces 0013) | Accepted |
| [0025](0025-console-visual-refresh.adr) | Console visual refresh, in steps (amends 0009) | Rejected |
| [0026](0026-archminimal-colours.adr) | Archminimal colours on the ANSI palette, rounded borders (amends 0009) | Accepted |
| [0027](0027-agent-instances.adr) | An agent instance is one registry entry | Accepted |
| [0028](0028-cli-model-selection.adr) | A CLI agent's model is free text, checked when a turn runs | Accepted |
| [0029](0029-instance-identity.adr) | An instance's identity: legacy formula, plus a token for new instances | Accepted |
| [0030](0030-instance-display-names.adr) | Display names: set once, when the instance is added | Accepted |
| [0031](0031-writer-with-several-instances.adr) | Still one writer per checkout, however many instances | Accepted |
| [0032](0032-instance-lifecycle.adr) | Removing an instance: refused while it is in use | Accepted |
| [0033](0033-usage-per-instance.adr) | Usage per model, one plan window per account (amends 0014; decided, not built) | Accepted |
| [0034](0034-instance-add-and-remove.adr) | Adding and removing instances from the chat | Accepted |
| [0036](0036-instance-presentation.adr) | How instances are shown in the chat | Accepted |
| [0035](0035-shared-space-and-point-to-point-messages.adr) | Shared conversation space and point-to-point messages (temporary; replaces the model-to-model part of 0007) | Accepted |
| [0037](0037-code-layout.adr) | Code layout: domain, application, adapters, infra | Accepted |
| [0038](0038-no-panics-in-product-code.adr) | Product code never panics: errors are handled and carry context | Accepted |
| [0039](0039-dialogues-return-to-depth-0.adr) | Model dialogues run to an answer and return to depth 0 (amends 0035); threaded layout (amended 2026-12-03) | Accepted |
| [0040](0040-no-token-budget.adr) | No token budget for model-to-model talk (amends 0007) | Accepted |
| [0041](0041-paused-dialogues-continue.adr) | A dialogue stopped by a limit pauses; `/continue` resumes it (amends 0039) | Deprecated by [0042](0042-no-turn-limit.adr) |
| [0042](0042-no-turn-limit.adr) | No turn limit for model-to-model talk (amends 0007, 0035, 0040; deprecates 0041) | Accepted |
| [0043](0043-keychain-zbus6.adr) | Read keychain keys directly: secret-service 6 on Linux, Security framework on macOS (amends 0005, 0011) | Accepted |
| [0044](0044-writer-outside-git.adr) | The writer may edit outside git too (amends 0012) | Accepted |
| [0045](0045-agy-seat.adr) | agy (Antigravity CLI) as a seat like Claude and Codex (amends 0004, 0011) | Accepted |

Implementation order follows dependencies, not numbers: 0001, 0002, 0010, 0004, 0011,
0005, 0007, 0008, 0009; 0012 lands with the writer fixes (0010 and 0011 replace earlier numbers that others depend on).

0040 is built; 0041 was deprecated by 0042 (accepted 2026-12-07) before it was built.

0045 is built (2026-12-31); its live checks as `writer` and of `ask` wait for agy's quota (2027-01-06).

0043 is built (2026-12-07). It differs from its text in how, not what: `secret-service` 6's
`blocking` wrapper borrows the service for its own lifetime, so it can't be kept in a `static`;
the code drives the async `SecretService` with `zruntime::block_on` (what the wrapper does) and
keeps that, one connection and one session, as the ADR says.

0039 is built (2026-12-02); Codex's side waits for its live round trip (decision 5).

0037 is built (steps 1-6, 2026-12-01): the layer rule runs in CI as `scripts/check-layers.sh`.

0014, 0015, 0016, 0017, 0018, 0020, 0021, 0022 and 0024 are built (0019 waits for a recorded
Codex `exec fork` fixture; 0023 is deferred by the owner, 2026-11-27, until there is an ACP
agent to seat, with a verified read-only mode and a recorded fixture of a turn and a cancel). 0016 differs from its text in
how, not what (found over Codex's reviews): the sync reads the writer's index as a tree
(`write-tree`/`read-tree`) and copies changed and untracked files instead of applying
`git diff HEAD --binary`; mirrors are locked worktrees (`--lock --reason`, git 2.35) and
records carry the folder's identity; a checkout with no commit, a sparse checkout, a
populated submodule or an untracked nested repository gets no mirror (the turn fails and
says why) instead of an `--orphan` mirror or a partial one. 0016-0023 were accepted after Codex's critique, which
changed each of them; build order: 0017, 0018 (together they let the writer work from
roundtable: edits from any message, approvals in the chat), 0016, 0019 (after 0018: forks
start without grants), 0020, 0021, 0022, then 0023 (needs 0016's worktrees).
