# Security Report

## Latest audit
- **Date**: 2026-12-04 (first audit).
- **Scope**: the whole repository at `b539966`: `src/`, `scripts/`, `.github/`,
  `Cargo.toml`/`Cargo.lock`, and the ADRs that set security rules (0007, 0010, 0011, 0012, 0016,
  0018, 0035, 0039).
- **Overall assessment**: no critical or high-severity issues found, by Claude or by Codex. The rules that matter
  most are written into the code and tested:
  - only the writer is writable;
  - bypass modes are refused;
  - read-only turns get none of your MCP servers, hooks, plugins or settings;
  - the `ask` socket takes a token that is issued for one turn and dies with it;
  - your secrets are hidden in output.

  A medium-severity issue was found and fixed in the same change: API keys referenced as
  `env:` reached every CLI process (SEC-001). With the fixes, SEC-002 (Low) and SEC-005
  (Informational) remain open.
- **Methodology and tools**:
  - Manual code reading of each attack surface (below).
  - `gitleaks` 8.x over the git history (148 commits) and the working tree. No leaks were
    found; all output was redacted.
  - `cargo audit` (RustSec), installed with the owner's OK, over 413 crates:
    - no known vulnerabilities;
    - unmaintained: `zbus_names`, `zvariant` and `zvariant_derive` (RUSTSEC-2026-0370 to
      0372), pulled in only by `keyring`'s Linux Secret Service backend, with no fixed release
      (resolved 2026-12-07 by ADR 0043: `keyring` removed, keys read through `secret-service` 6
      / `zbus` 6 on Linux and the Security framework on macOS);
    - yanked: `pin-project-lite 0.2.18`, updated to 0.2.19.
  - The ratatui-core 0.1.2 source, to check how it filters control characters.
- **Limitations**:
  - **Codex's independent audit ran later the same day**, after the limit reset, on `e97032d`
    (the SEC-001/003/004 fixes in place). Its findings are SEC-006 to SEC-022, marked
    `found by: Codex`. Each was checked in the code before it went in.
  - **Not installed:** `cargo-deny`, `osv-scanner`, `semgrep` and `trivy`.
  - **No live tests:** no DAST, and nothing was run against a live roundtable.
  - **Not audited:** Claude Code and Codex themselves. Their plan mode and read-only sandbox
    are taken as given.

### Attack surface checked
| Area | Result |
|---|---|
| `ask` Unix socket and `roundtable mcp` (ADR 0007) | Socket in a `0700` folder in the temp dir, checked for owner, mode and symlinks (`owned_private_dir`). Requests are capped at 1 MiB. Each turn's token is a ULID (80 random bits) bound to its caller and removed when the turn ends. Every ask is answered once. See SEC-002. |
| Read-only vs writable turns (ADR 0004, 0018) | **Claude:** `--permission-mode plan --strict-mcp-config --setting-sources ""`, and only `mcp__roundtable__ask` is allowed. **Codex:** `--ignore-user-config` and `sandbox_mode="read-only"`. The registry refuses bypass or full-access modes with a fixed allowlist. The writer always gets an explicit mode. Nothing found. |
| Process spawning | `cmd` must be the claude or codex CLI. The prompt goes on stdin (never visible in `ps`). Arguments are passed as an array, never through a shell, and `$EDITOR` is split by `shell-words`. See SEC-001. |
| Worktree mirrors (ADR 0016) | Every folder on the way is checked with `symlink_metadata`, and copies never write through a symlink. Git runs with `core.hooksPath=/dev/null` and `core.fsmonitor=false`, and the repo's environment variables are removed. Nothing found. |
| Files at rest (ADR 0010, 0012) | Folders are `0700`, files `0600` and created fresh (`create_new`). Writes are atomic, and the transcript is append-only. See SEC-005. |
| Secrets | Keys are written only as `env:`/`keyring:` references, and literal keys are refused. A key shorter than 8 characters is refused so it can always be hidden. Output, errors, compaction and model lists are redacted before the app sees them. Logs record no prompt or provider text. See SEC-001 for when a key is hidden. |
| OpenAI-compatible HTTP (ADR 0005) | Redirects are off, so a prompt or key never reaches another origin. URLs with `user@host` or control characters are refused. A key over plain `http` is refused unless the host is local. Size caps: an SSE event 1 MiB, a reply 4 MiB, an error body 64 KiB, a model list 8 MiB. Nothing found. |
| Terminal escape injection | Model and tool text reaches the screen only through ratatui. ratatui drops every grapheme containing a control character (`char::is_control`, covering ESC and the C1 range) in both `Span::styled_graphemes` and `Buffer::set_stringn`. Copying to the clipboard (OSC 52) sends the text base64-encoded. Nothing found. |
| CI/CD | `permissions: contents: read`, no secrets used, and no `pull_request_target`. See SEC-003. |
| Dependencies | `cargo audit`: no vulnerabilities and no warnings since ADR 0043 removed `keyring` (2026-12-07). Run in CI (SEC-004). `dbus-secret-service` was rejected for its non-cryptographic RNG (ADR 0043). |

## Findings

### SEC-001: API keys referenced as `env:` are inherited by every CLI turn, read-only ones included
- **Severity**: Medium · **Confidence**: High · **Status**: Resolved (verified 2026-12-04)
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/adapters/agent.rs` `command`; `src/adapters/openai.rs` `resolve_key`
- **Evidence**:
  - `command` starts each Claude or Codex child with roundtable's whole environment. It removes
    only the repository variables (`REPO_ENV`), and only for turns in a mirror.
  - A model reachable through roundtable can use `key = "env:VAR"`, and that variable stays set
    in every child.
  - A key joins the redaction list only once that model first makes a request
    (`Event::KeyResolved`), so before that it isn't hidden.
- **Attack scenario**:
  1. A file in the repository, or an asked model's reply, tells a read-only Codex turn to run
     `env` or `printenv VAR`. The read-only sandbox allows reading commands.
  2. The key goes into the Codex turn's context and so to its provider.
  3. If that OpenAI-compatible model hasn't been used yet this session, the key also shows in
     the chat unredacted and is written to the transcript.
- **Impact**: the key of a third-party provider is disclosed to another provider, and possibly
  stored in `events.jsonl`.
- **Prerequisites**:
  - an OpenAI-compatible model with an `env:` key (the current `models.toml` has none);
  - a prompt injection, or a model that misbehaves.

  `keyring:` keys are not affected.
- **Remediation, to discuss**:
  - remove every variable named by an `env:` reference from CLI children, unless that CLI
    needs it itself (Codex may use `OPENAI_API_KEY` for its own login);
  - resolve all keys at startup, so redaction covers them from the first message.
- **Fix**:
  - `Runtime::track_env_keys` runs whenever `models.toml` is loaded, reloaded or written. It
    records every variable an `env:` key names and puts its value on the redaction list
    straight away. Reading the environment never blocks; `keyring:` keys stay resolved when
    first needed.
  - Every read-only CLI turn reads that list just before its CLI starts, after any mirror
    sync (`Turn::scrub_env`), and `agent::command` removes those variables from the child. The
    exception is a variable the CLI logs in with itself (`Kind::own_env`: Anthropic's
    and Bedrock's login variables for Claude, `OPENAI_API_KEY`/`CODEX_API_KEY` for Codex),
    which that CLI already holds.
  - Covered by the tests `other_models_env_keys_are_removed_but_a_clis_own_login_stays` and
    `env_keys_are_hidden_and_kept_from_cli_turns_before_their_first_use`.
  - **Remaining limits**:
    - The writer keeps its environment. It runs with the owner's own CLI setup (ADR 0018), and
      that setup's model provider may log in with one of these variables.
    - An `env:` key that reuses a CLI's own login variable (say `env:OPENAI_API_KEY`) still
      reaches that CLI.
    - A key added to `models.toml` in the moment between a turn reading the list and its CLI
      starting reaches that one CLI. The window is that short and a lock across the process
      start costs more than it saves, so it is accepted.

    In both cases the key is hidden in output from the start. For full protection, use a
    `keyring:` reference: it is never in the environment.
- **References**: CWE-526 (exposure of sensitive information through environment variables),
  CWE-200, OWASP LLM01 (prompt injection).

### SEC-002: other turns' `ask` tokens can be read by any process of the same user
- **Severity**: Low · **Confidence**: Medium (theoretical) · **Status**: Open
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/runner.rs` `ask_bridge`; `src/adapters/agent.rs` (Codex token
  environment variable)
- **Evidence**:
  - A Claude turn's token is in `<data>/mcp/<ulid>.json` (`0600`, folder `0700`).
  - A Codex turn's token is in the environment of the `codex` process.
  - Both can be read by any process of the same user, which includes the shell commands of a
    read-only Codex turn whose sandbox allows reads.
- **Attack scenario**: a prompt-injected Codex turn reads another running turn's token. If its
  sandbox lets it connect to the Unix socket (not verified), it can send an `ask` as that
  caller. That gets around the `[talk] allow` matrix for the length of that turn.
- **Impact**: low. Asked turns are never writable, the token dies with its turn, and the
  current config already lets everyone ask everyone.
- **Remediation, optional**: bind a token to the connecting process. For example, check that
  the peer PID (`getpeereid`/`SO_PEERCRED`) descends from that turn's process group.
- **References**: CWE-522, CWE-639.

### SEC-003: CI actions are pinned to tags, not commit SHAs
- **Severity**: Low · **Confidence**: High · **Status**: Resolved (verified 2026-12-04)
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `.github/workflows/check.yml`
- **Evidence**: `actions/checkout@v4` and `taiki-e/install-action@nextest` are mutable tags.
- **Attack scenario**: if an upstream action were compromised, the attacker's code would run in
  CI. The workflow holds only `contents: read` and no secrets, so the main risk is a
  manipulated check result.
- **Remediation**: pin each action to a full commit SHA, with the tag in a comment.
- **Fix**: every `uses:` is now a full commit SHA with the tag in a comment
  (`actions/checkout` v4, `taiki-e/install-action` nextest and cargo-audit).
- **References**: CWE-829; GitHub's security hardening guide for Actions.

### SEC-004: dependency vulnerabilities are not checked
- **Severity**: Informational · **Confidence**: High · **Status**: Resolved (verified 2026-12-04)
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `Cargo.lock`, CI
- **Evidence**: no `cargo audit` or `cargo deny` locally or in CI. The lockfile is enforced
  (`--locked`).
- **Remediation**: install `cargo-audit`, run it now, and add it to CI. Optionally add
  `cargo-deny` to check licenses and where crates come from.
- **Fix**: `cargo audit` now runs in the CI `check` job and fails it on a known
  vulnerability; unmaintained or yanked crates only warn. A local run on 2026-12-04 found no
  vulnerabilities and one yanked crate, which was updated.
- **References**: OWASP A06 (vulnerable and outdated components).

### SEC-005: transcripts and sessions are stored unencrypted
- **Severity**: Informational · **Confidence**: High · **Status**: Open
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/transcript.rs` (ADR 0010)
- **Evidence**: prompts and replies are stored as plain JSONL under the data folder, with
  owner-only modes. That's by design: ADR 0010 chose plain files.
- **Note**: anything a model was told is kept on disk until the thread is deleted. Full-disk
  encryption (FileVault) is the expected protection.
- **References**: CWE-312.

### SEC-006: an approval card can show less than what "allow once" approves
- **Severity**: Medium · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/adapters/agent.rs` `approval_request` and `card_text`; `src/application/app.rs` `card`
- **Evidence**:
  - The card shows a single field: the first of `command`, `file_path`, `path`, `url` or
    `pattern`. It shows the whole JSON only when none of those exists.
  - Allowing sends the full input back unchanged.
  - A `Write` request shows its path but not its content. So does an MCP tool from your own
    config that takes a `path` plus other arguments.
  - Text over 500 characters is cut, with a warning.
- **Attack scenario**:
  1. A prompt-injected writer asks to run a tool whose dangerous part is in a field the card
     doesn't show.
  2. You approve once, based on what you see.
- **Impact**: an action you didn't see gets run by the writer. Only the writer gets approval
  requests, and edits under `acceptEdits` don't ask at all.
- **Remediation**: show every field of the input on the card, or show the whole input
  whenever it has fields beyond the one shown.
- **References**: CWE-451.

### SEC-007: model-written text reaches the writer's prompt and its native session
- **Severity**: Medium · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/application/app/turns.rs` (the inbox), `src/application/app/asks.rs` (replies returned to the inbox), `src/infra/runner/effects.rs` (the session lookup)
- **Evidence**:
  - Replies from other models are delivered into the writer's next prompt, by design (shared
    context).
  - The writer's read-only turns (`@all?`) and its writable turns resume the same native
    session.
- **Attack scenario**: a malicious file read by a read-only model, or a reply it writes,
  carries instructions. Those reach the writer, which edits files without asking under
  `acceptEdits`.
- **Impact**: prompt injection can cross from read-only seats into edits.
- **Remediation**: this needs a design decision (`architecture-review`). Options include
  marking model-written text as quoted data in the writer's prompt, keeping separate native
  sessions for writable and read-only turns, and asking before edits that follow a message
  carrying model text.
- **References**: OWASP LLM01, CWE-1427.

### SEC-008: a thread grant covers any arguments after its prefix
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/domain/grants.rs` `rule_covers`
- **Evidence**:
  - `git push:*` covers `git push --force origin main`. The match is by whole words, and shell
    control syntax is always refused.
  - Other tools match a single field.
  - Codex rated this Medium; it's Low here because the card names the exact rule
    (`[a] allow Bash(git push:*)`) before you grant it.
- **Remediation**: show what the rule covers when granting. Optionally, refuse to grant rules
  for tools whose other fields matter.
- **References**: CWE-863.

### SEC-009: git filters during a mirror sync inherit roundtable's environment
- **Severity**: Low · **Confidence**: Medium · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/worktree.rs` (the sync's git calls)
- **Evidence**:
  - The sync runs git with hooks and fsmonitor off, but filter drivers (clean/smudge) still
    run.
  - Filter drivers come from your own git config. `.gitattributes` can only select a driver
    that is already configured.
  - Those helpers get roundtable's whole environment, including `env:` keys (compare SEC-001).
- **Remediation**: remove the `env:` variables from the sync's git calls too.

### SEC-010: the writer lock and data-store paths follow symlinks
- **Severity**: Low · **Confidence**: Medium (theoretical) · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/writer_lock.rs`, `src/infra/transcript.rs` (`private_dir`, the data lock)
- **Evidence**: `private_dir` creates a folder and sets its mode without checking for a
  symlink or its owner. Lock files are opened without `O_NOFOLLOW`.
- **Prerequisites**: someone able to plant a symlink in `<git dir>/roundtable/` or the data
  folder, which is to say already able to write your files.
- **Remediation**: use the `owned_private_dir` checks everywhere, and open lock files with
  `O_NOFOLLOW`.
- **References**: CWE-59.

### SEC-011: token counts from a provider are added without overflow checks
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/adapters/openai.rs` (usage), `src/application/app/turns.rs` (totals)
- **Evidence**: `u64` additions on counts the provider reports. A debug build panics on
  overflow; a release build wraps around.
- **Prerequisites**: a hostile endpoint, which you would have configured yourself.
- **Remediation**: use `saturating_add`, and cap counts when they arrive.
- **References**: CWE-190.

### SEC-012: the talk token budget doesn't reserve the next ask's cost
- **Severity**: Informational · **Confidence**: High · **Status**: Resolved (verified 2026-12-07) · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-07
- **Component**: `src/application/app/asks.rs`
- **Note**: several asks could start before any of them reported usage. ADR 0040 (accepted
  and built 2026-12-07) removed the token budget, and ADR 0042 (accepted 2026-12-07) the turn
  limit, so nothing is left to reserve. What bounds talk now: Esc or `x` (ends dialogues,
  cancels running and queued turns), `/talk off` (refuses new asks; running turns go on, and a
  queued ask is rechecked when its target frees up, so it starts only if talk is on again), the
  policy matrix, `queue_max` and `max_depth`. Accepted risk (owner, ADR 0042): two models can
  keep asking each other until the owner presses Esc or a plan limit stops the CLI.

### SEC-013: retries of a `NOTE`, and requests with no request id, aren't de-duplicated
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/runner/effects.rs` `inbound`, `src/application/app/asks.rs`
- **Evidence**: an empty `request` id skips de-duplication, and a retried `NOTE` is shown and
  recorded twice. It still needs a valid, live token.
- **Remediation**: require a request id at the socket, and keep the outcome of both kinds for
  the token's lifetime.

### SEC-014: the number of socket connections and how long they stay open are unbounded
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/runner.rs` `listen_for_asks`
- **Evidence**: each connection gets a task with no read deadline, and no limit applies before
  the token is checked. Only a process of the same user can connect.
- **Remediation**: cap concurrent connections, and add a read deadline for the request line.
- **References**: CWE-400.

### SEC-015: two roundtables with long data paths share the fallback socket
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/runner.rs` `ask_socket_path`
- **Evidence**:
  - When `<data>/ask.sock` is too long for a socket path, roundtable falls back to
    `$TMPDIR/roundtable-<uid>/ask.sock`, and that path is the same for every data folder.
  - The second instance deletes the first one's live socket and receives its asks. The first
    one's tokens are unknown there, so those asks are refused.
- **Remediation**: give each data folder its own fallback path, for example a hash of the data
  folder's path.

### SEC-016: registry and preflight error messages skip redaction
- **Severity**: Low · **Confidence**: Medium · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/domain/registry.rs` `Registry::parse`, `src/infra/runner.rs` (startup notes, the preflight log)
- **Evidence**:
  - A TOML parse error quotes the line it failed on, so a key pasted into `models.toml` by
    mistake can show in the chat and the log.
  - The preflight's version output is shown and logged as is.
- **Remediation**: report the line and column of a parse error without its text, and accept
  only a version-shaped string from the preflight.
- **References**: CWE-532.

### SEC-017: `/log` and `/handoff` don't redact the stored transcript again
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/runner.rs` `write_log`, `src/infra/runner/effects.rs` (handoff entries)
- **Evidence**: the transcript is redacted with the keys known when each line was written. A
  key learned later is not applied to older lines when they are exported. Since SEC-001's fix,
  `env:` keys are known at startup; `keyring:` keys are learned at their first use.
- **Remediation**: redact the rendered text again at both exports.

### SEC-018: the docs-only CI shortcut is fooled by renames
- **Severity**: Low · **Confidence**: High · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `.github/workflows/check.yml` (the `changes` job)
- **Evidence**: with git's rename detection on, `git diff --name-only` lists only the new path.
  Moving `src/x.rs` to `docs/x.rs` therefore counts as docs-only, and the required check
  passes without building.
- **Remediation**: `git diff --no-renames --name-only`.
- **References**: CWE-693.

### SEC-019: the preflight runs whatever `cmd` resolves to, even for a disabled model
- **Severity**: Low · **Confidence**: Low (theoretical) · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/adapters/agent.rs` `preflight`, `src/infra/runner.rs` `checks`
- **Evidence**: `cmd` must name the claude or codex CLI, but it is resolved through `PATH`
  (or given as a path). If `PATH` contains a folder inside the checkout, a planted `claude`
  there would run at startup.
- **Prerequisites**: a `PATH` that includes a folder the repository controls.
- **Remediation**: resolve `cmd` to an absolute path once and show it.
- **References**: CWE-426.

### SEC-020: approvals don't re-check the live turn's identity or cancellation
- **Severity**: Low · **Confidence**: High (reproduced in application tests) · **Status**: Fixed · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-28
- **Component**: `src/application/app/approvals.rs`
- **Evidence**: neither path checked cancellation. After `Esc`, a waiting card could still be
  allowed and granted for the thread; after a repoint, an older grant allowed a late request
  of the outgoing turn. Not shown with a real CLI.
- **Fix**: one check (`approval_identity`) for grants, new cards and answers. Cancel, quit,
  repoint, disable, removal and a writer change revoke the running turn for good and expire
  its cards.

### SEC-021: mirror cleanup doesn't validate the last part of a `.copied` path
- **Severity**: Low · **Confidence**: Low (theoretical) · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/infra/worktree.rs` (the remove helper, the manifest reader)
- **Evidence**:
  - Every folder on the way is checked, but a final `..` or an empty last part isn't refused.
  - The `.copied` manifest is owner-only and written by roundtable itself, so only a process
    that can already write your files could plant one.
- **Remediation**: require every part to be a normal relative name.
- **References**: CWE-22.

### SEC-022: `/log` hands model text to your editor without escaping control characters
- **Severity**: Low · **Confidence**: Low (theoretical) · **Status**: Open · **found by: Codex**
- **First detected**: 2026-12-04 · **Last verified**: 2026-12-04
- **Component**: `src/domain/log.rs` `render`, `src/infra/runner.rs` `run_editor`
- **Evidence**: control characters in a reply are written to the Markdown file unchanged.
  Most editors show them inertly, but a pager or a `cat`-like `editor` would send them to the
  terminal.
- **Remediation**: replace control characters other than newline and tab when rendering.
- **References**: CWE-150.

### SEC-023: a keychain lookup has no deadline, and a few failures inside it panic
- **Severity**: Informational · **Confidence**: High · **Status**: Accepted (owner, ADR 0043) · **found by: Codex**
- **First detected**: 2026-12-07 · **Last verified**: 2026-12-07
- **Component**: `src/adapters/openai.rs` `keychain_read` (Linux: `secret-service` 6, `zruntime`)
- **Evidence**: D-Bus calls and an unlock prompt wait with no deadline; an unanswered prompt
  keeps its lookup thread and, on Linux, the kept connection's mutex, so later lookups wait
  for it. `/model test` and `/model add` wait on it with no cancel. `getrandom` failing during
  the session's key exchange, or `zruntime`'s helper thread failing to start, panics inside
  the library; the panic hook then restores the terminal while the UI loop goes on. All of
  this was true of `keyring` too, except the `zruntime` helper.
- **Remediation**: a lookup deadline and a cancel for one-off lookups, if a hang is ever seen.
- **References**: CWE-400.

## Audit history
- **2026-12-04**: the first full audit, of `b539966`. New: SEC-001 (Medium), SEC-002 (Low),
  SEC-003 (Low), SEC-004 (Info), SEC-005 (Info). Codex's independent audit was skipped because
  its usage limit was reached. `cargo audit` found no vulnerabilities.
  - Resolved the same day, with the owner's approval: SEC-001, SEC-003 and SEC-004.
  - SEC-002 is left open (owner's choice). SEC-005 is by design.
  - Codex's independent audit, run on `e97032d` after its limit reset, added SEC-006 to SEC-022:
    two Medium (SEC-006, SEC-007), the rest Low or Informational. All Open. It confirmed the
    SEC-001, SEC-003 and SEC-004 fixes and found nothing new in socket authentication, the
    HTTP client, or the clipboard and terminal output.
