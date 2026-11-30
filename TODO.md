# TODO

Open items that are not yet decided or built. Each links to the ADR that owns it.

- **Re-add gets a new identity (ADR 0029, decision 2):** a model re-added after `/model remove`
  must get a fresh `instance` token, so it does not share the removed model's identity. Until the
  add flow (ADR 0034) writes tokens, the removed-identity denylist (`removed.json`, ADR 0032) stops
  it from inheriting grants.
- **Live check of asks between models (ADR 0035, decision 8):** a real Claude and Codex round trip
  with the async flow has not been run.
