# TODO

Open items that are not yet decided or built. Each links to the ADR that owns it.

- **Re-add gets a new identity (ADR 0029, decision 2), partly done:** a model added from the chat
  (`/model add`, ADR 0034) gets a fresh `instance` token. An entry added by hand still has none, so
  re-adding it by hand gives the old identity. The removed-identity denylist (`removed.json`, ADR
  0032) stops it from inheriting grants until that is fixed.
- **Missing live evidence for the CLI versions (ADR 0004):** `/status` warns on Codex 0.172.0 (only
  its plan-limit file is recorded, no two-turn run) and on Claude Code 2.1.333 or later (needed for
  the table note, no recording). Record both, then add them to `Kind::tested_versions`. The
  preflight does not check the login, so a logged-out CLI is not shown as unavailable, as ADR 0004
  says it should be.
- **Live check of asks between models (ADR 0035, decision 8):** a real Claude and Codex round trip
  with the async flow has not been run.
