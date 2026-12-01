//! roundtable: one terminal chat for Claude Code, Codex and other models.
//! The binary (`src/main.rs`) runs the terminal; the logic lives here.
//!
//! Layers (ADR 0037): `domain` → `application` → `adapters` → `infra`, inner never names outer.

pub mod adapters;
pub mod application;
pub mod domain;
pub mod infra;

// The old paths keep working while the migration runs (ADR 0037, step 2).
pub use adapters::{agent, mcp, openai};
pub use application::{app, commands};
pub use domain::{limits, log, registry};
pub use infra::{transcript, worktree, writer_lock};
