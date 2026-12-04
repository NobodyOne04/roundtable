//! roundtable: one terminal chat for Claude Code, Codex and other models.
//! The binary (`src/main.rs`) runs the terminal; the logic lives here.
//!
//! Layers (ADR 0037): `domain` → `application` → `adapters` → `infra`, inner never names outer.

// Private: the binary needs only `runner` and `mcp` (ADR 0037 rule 2), so the compiler's
// dead-code check sees every other item.
mod adapters;
mod application;
mod domain;
mod infra;

/// `roundtable mcp`, the `ask` tool's server; the rest of the adapter stays inside.
pub mod mcp {
    pub use crate::adapters::mcp::serve;
}
pub use infra::runner;

// The old paths, for code inside the crate (ADR 0037, step 2).
use adapters::{agent, openai};
use application::{app, commands};
use domain::{log, registry};
use infra::{transcript, worktree, writer_lock};
