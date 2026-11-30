# TODO

Open items that are not yet decided or built. Each links to the ADR that owns it.

- **Re-add gets a new identity (ADR 0029, decision 2), partly done:** a model added from the chat
  (`/model add`, ADR 0034) gets a fresh `instance` token. An entry added by hand still has none, so
  re-adding it by hand gives the old identity. The removed-identity denylist (`removed.json`, ADR
  0032) stops it from inheriting grants until that is fixed.
- **Live check of asks between models (ADR 0035, decision 8):** a real Claude and Codex round trip
  with the async flow has not been run.
