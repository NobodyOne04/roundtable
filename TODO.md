# TODO

Open items that are not yet decided or built. Each links to the ADR that owns it.

- **Removals made while roundtable isn't running (ADR 0029) are not seen:** an entry deleted and
  added back, or stripped of its `instance` token, between two runs looks unchanged, so a
  tokenless one keeps its history, sessions and grants. Removals seen while running (or by
  `/model remove`) are recorded in `removed.json`, and the returning entry gets a token.
- **A token for every entry added by hand (ADR 0029, decision 2) is not written:** only one that
  returns after a removal gets it, so existing entries keep their identity.
- **Missing live evidence for the CLI versions (ADR 0004):** `/status` warns on Codex 0.172.0 (only
  its plan-limit file is recorded, no two-turn run) and on Claude Code 2.1.333 or later (needed for
  the table note, no recording). Record both, then add them to `Kind::tested_versions`. The
  preflight does not check the login, so a logged-out CLI is not shown as unavailable, as ADR 0004
  says it should be.
- **Live check of asks between models (ADR 0035, decision 8):** a real Claude and Codex round trip
  with the async flow has not been run.
