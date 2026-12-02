# roundtable: Codex context

Read `CLAUDE.md` first: commands, layout and conventions live there. This file replaces
Codex's `CLAUDE.md` fallback, so it only adds what Codex needs. Global rules:
`~/.codex/AGENTS.md`.

## Your role here
- Reviewer and critic. Code has started (ADR 0001 skeleton); Claude implements the
  accepted ADRs in the order noted in `docs/adr/README.md`, one PR each.
- Review the ADRs as a design: contradictions between ADRs, wrong CLI flags (check
  `claude --help`, `codex exec --help`), guarantees the design cannot keep. Never edit
  `*.adr` files; findings go back to Claude.

## State (as of 2026-12-01)
- Repo `NobodyOne04/roundtable`, private, so no "protect main" ruleset.
- The owner accepted 0001, 0002, 0004, 0005, 0007, 0008, 0009 and rejected 0003 (SQLite:
  no database wanted) and 0006 (registry: must be hot, in memory). Their replacements,
  0010 (JSONL files) and 0011 (hot registry), are accepted too (2026-11-24), without a
  Codex critique (usage limit).
- Your earlier findings and what Claude did with each are in PR #1's body under
  `## Codex review`.

## Pending for Codex
Checked 2026-12-01 against `main`: the older items (ADR 0007-0009, 0017, `/resume`, the
`bug/model-add-review-fixes` pass) are fixed on main and were dropped from this list.
- Fixed since your 2026-12-01 review: the provider error cut that could leak another key
  (#72, with follow-ups in #73), and the intent-to-add `.gitignore` the mirror cleaned before
  restoring (reproduced and fixed in #74).
- Fixed too: ADR 0018 grant replay on resume and the ADR 0020 handoff disclosure gap (#76).
- ADR 0039 (dialogues conclude at depth 0): Codex's note goes in `-c developer_instructions=...`.
  Check live on 0.172.0 that it reaches the model, and that it changes or drops on `exec resume`.
- Record a real two-turn Codex fixture (first turn plus `exec resume`) for 0.172.0, the
  installed version: `tests/fixtures/codex-0.171.0-turn1.jsonl` was cut from one turn, and
  resume was never recorded. Sanitize as CLAUDE.md says, and hand it to Claude to commit.
- ADR 0019 (`/fork`) waits for a recorded `codex exec fork` fixture where the parent
  advances after the fork (the owner records Codex fixtures).
- ADR 0016 worktrees: one real Codex turn in its mirror has never run live.
- The live `ask` round trip on Codex (ADR 0007): `mcp_servers.roundtable.tools.ask.approval_mode`
  is set (#58), checked against 0.172.0's config parser only; run it once on `exec` and on
  `exec resume`.

Done 2026-12-01: your review of the ADR 0037 code-layout refactor (PRs #61-#68,
`1278a27..d2bc892`). Three findings, all confirmed: grouped imports pass the layer check, the
sibling-adapter check reads only top-level files, and the CLI process lifecycle is still in
`adapters/agent.rs` (ADR 0037 puts it in infra). Claude fixes them in follow-up PRs.

Done 2026-11-25 (later): your review of everything merged in PRs #21-#26 (`09c50da..eac3c13`)
and your critique of ADRs 0016-0023; the fixes are in `bug/codex-review-fixes`.

Done 2026-11-25: a full-codebase review (every file in `src/`, against the ADRs) replaced the
per-PR reviews that were skipped during the usage limit; its fixes are in PR #15. The
deferred finding: events carry no `turn`/`parent` yet (ADR 0010), to be built with ADR 0007.

## Notes
- The writer lock moved into the checkout (ADR 0012, `src/infra/writer_lock.rs`); the transcript
  scan is gone. Known, accepted limit: a rename *during* a writable turn (needs `openat`).
- ADR 0004: the owner chose a git worktree per agent for the single-writer limit
  (2026-11-24); its own ADR comes later. Don't re-report project hooks or detached tools
  as findings; review the worktree ADR when it exists.
- Earlier passes converged on edge cases in writer recovery; the fail-closed confirm
  dialog (now in ADR 0010) is deliberate, not an omission.
