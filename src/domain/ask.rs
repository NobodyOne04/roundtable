//! The `ask` protocol (ADR 0007, 0035): the request and answer lines on roundtable's socket and
//! the environment that tells `roundtable mcp` where to send them.

use serde::{Deserialize, Serialize};

/// Environment the agent's MCP config passes to `roundtable mcp`.
pub const ENV_SOCKET: &str = "ROUNDTABLE_SOCKET";
pub const ENV_CALLER: &str = "ROUNDTABLE_CALLER";
pub const ENV_TOKEN: &str = "ROUNDTABLE_TOKEN";

/// One line on the socket, from `roundtable mcp` to roundtable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRequest {
    /// Proves the call comes from the caller's live turn (one-time per turn).
    pub token: String,
    pub caller: String,
    pub to: String,
    pub prompt: String,
    /// `ASK` (the default) or `NOTE` (ADR 0035, decision 5).
    #[serde(default)]
    pub kind: String,
    /// The JSON-RPC id of the call: a retry with the same id is the same ask (ADR 0035, 11).
    #[serde(default)]
    pub request: String,
}

/// The answer line back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAnswer {
    pub text: String,
    /// Blocked, busy or failed: shown to the calling model as a tool error it can work around.
    pub refused: bool,
}
