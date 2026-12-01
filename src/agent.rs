//! CLI agents (ADR 0004): Claude Code and Codex, driven through their own CLIs' JSON
//! streaming modes, never a scraped terminal. Each adapter builds its command and maps its
//! CLI's events to `PEvent`; one runner owns the process from spawn to reap.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::app::Event;

/// Grace period between SIGTERM and SIGKILL when a turn is cancelled.
const KILL_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Claude,
    Codex,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::Codex];

    /// The id used in `@mentions` and the transcript.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
        }
    }

    pub fn from_id(id: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.id() == id)
    }

    /// The CLI binary.
    pub fn cmd(self) -> &'static str {
        self.id()
    }
}

/// What a running turn reports, mapped from each CLI's own events.
#[derive(Debug, Clone, PartialEq)]
pub enum PEvent {
    /// The CLI's native session/thread id, kept so the next turn resumes it.
    Session(String),
    /// The prompt was written to the CLI (ADR 0035): it has the prompt, whatever comes next.
    Delivered,
    TextDelta(String),
    /// A whole message: Codex sends no deltas.
    Message(String),
    /// A tool the agent ran, as one line.
    Tool(String),
    Usage {
        input: u64,
        output: u64,
        cost_usd: Option<f64>,
        /// Counted by roundtable because the provider didn't report it (ADR 0005).
        estimated: bool,
    },
    Error(String),
    /// The CLI's plan limits (ADR 0014): Claude reports them in its stream, Codex in its
    /// session file, read when the turn ends.
    Limits(crate::limits::Limits),
    /// Claude asks before using a tool (ADR 0018, writer turns only): it waits until the
    /// loop answers `request_id` on its stdin.
    Approval(ApprovalRequest),
    /// A `can_use_tool` request roundtable can't read (no tool name, say): denied at once
    /// with this `request_id`, so Claude never waits on an answer that can't come.
    Unreadable(String),
    /// Always the last event of a turn, sent after the process and its group are gone.
    Done(Outcome),
}

/// One `can_use_tool` request from Claude (recorded with 2.1.332).
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub request_id: String,
    pub tool: String,
    /// The tool's input, sent back unchanged with an allow.
    pub input: Value,
    /// One line for the card: the command, the file, or the input as JSON.
    pub summary: String,
    /// Claude's own suggested rule for this tool (`ruleContent`, e.g. `cargo test:*`): what
    /// "allow for this thread" grants. `None`: only once or deny.
    pub rule: Option<String>,
}

/// The `control_response` line that answers an approval request on Claude's stdin.
pub fn approval_response(request_id: &str, allow: bool, input: &Value, message: &str) -> String {
    let response = if allow {
        json!({"behavior": "allow", "updatedInput": input})
    } else {
        json!({"behavior": "deny", "message": message})
    };
    let line = json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": request_id, "response": response}});
    format!("{line}\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Interrupted,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Complete => "complete",
            Outcome::Interrupted => "interrupted",
            Outcome::Failed => "failed",
        }
    }
}

/// One turn for one agent.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The CLI to run, as configured (a name on `PATH` or a full path).
    pub cmd: String,
    pub prompt: String,
    /// Native session to resume; `None` starts a new one.
    pub session: Option<String>,
    pub cwd: PathBuf,
    /// The user confirmed running Codex outside a git repo (`--outside-repo`).
    pub outside_repo: bool,
    /// From the registry; `None` lets the CLI pick.
    pub model: Option<String>,
    /// The writer's own turn: may edit files (ADR 0004). Every other turn is read-only.
    pub writable: bool,
    /// Gives the turn the `ask` tool (ADR 0007): Claude only for now.
    pub ask: Option<AskBridge>,
    /// The writer's configured mode; `None` means a safe explicit default, never whatever
    /// the user's own CLI config says (it could be bypass). The registry refuses bypass and
    /// full-access modes.
    pub permission_mode: Option<String>,
    /// Runs in a mirror (ADR 0016): the CLI gets none of roundtable's git repository
    /// overrides, so its git uses the mirror's own index and objects.
    pub mirror: bool,
    /// Codex only: `auto_review = true` in the registry (ADR 0018).
    pub auto_review: bool,
}

/// What a turn needs to reach roundtable's `ask` tool: the CLI launches `exe mcp`, which
/// talks to `socket` as `caller`, proving it with `token` (one per turn).
#[derive(Debug, Clone, PartialEq)]
pub struct AskBridge {
    pub exe: PathBuf,
    pub socket: PathBuf,
    pub caller: String,
    pub token: String,
    /// Where the loop wrote `claude_config()` (0600, owner-only folder): the token never
    /// appears on a command line, where `ps` would show it.
    pub config_file: PathBuf,
}

impl AskBridge {
    /// Claude's `--mcp-config` JSON: the roundtable server, and only it. Written to
    /// `config_file` by the loop; never passed inline.
    pub fn claude_config(&self) -> String {
        json!({"mcpServers": {"roundtable": {
            "command": self.exe,
            "args": ["mcp"],
            "env": {
                crate::mcp::ENV_SOCKET: self.socket,
                crate::mcp::ENV_CALLER: self.caller,
                crate::mcp::ENV_TOKEN: self.token,
            }
        }}})
        .to_string()
    }
}

/// How long an `ask` may take before the CLI gives up on the tool call: the asked model
/// may run a whole turn.
const ASK_TIMEOUT_MS: &str = "900000";

/// The command for a turn, plus what goes on its stdin. The prompt always travels on stdin:
/// no quoting issues, no length limit, not visible in `ps`.
pub fn command(kind: Kind, turn: &Turn) -> (Command, Vec<u8>) {
    let mut cmd = Command::new(&turn.cmd);
    cmd.current_dir(&turn.cwd);
    if turn.mirror {
        for var in crate::worktree::REPO_ENV {
            cmd.env_remove(var);
        }
    }
    match kind {
        Kind::Claude => {
            cmd.args([
                "-p",
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json",
                "--include-partial-messages",
                "--verbose",
            ]);
            let servers = turn.ask.as_ref().map_or_else(
                || r#"{"mcpServers":{}}"#.to_string(),
                |bridge| bridge.config_file.to_string_lossy().into_owned(),
            );
            if turn.writable {
                // The writer runs with the user's own setup, but always with an explicit mode,
                // so a bypass default in the user's settings can't apply. Unset means
                // `acceptEdits` (ADR 0018, amending 0004): edits go through, and whatever else
                // needs approval is asked of roundtable (`--permission-prompt-tool stdio`),
                // which asks the owner.
                let mode = turn.permission_mode.as_deref().unwrap_or("acceptEdits");
                cmd.args([
                    "--permission-mode",
                    mode,
                    "--permission-prompt-tool",
                    "stdio",
                ]);
                if turn.ask.is_some() {
                    cmd.args(["--mcp-config", &servers]);
                }
            } else {
                // Read-only, and without the user's MCP servers, hooks and plugins, which
                // could write despite plan mode: only roundtable's own server, if any.
                cmd.args([
                    "--permission-mode",
                    "plan",
                    "--strict-mcp-config",
                    "--mcp-config",
                    &servers,
                    "--setting-sources",
                    "",
                ]);
            }
            if turn.ask.is_some() {
                // Registering a server doesn't let a headless turn call it: grant exactly
                // this tool; who may ask whom is the router's decision (ADR 0007).
                cmd.args(["--allowedTools", "mcp__roundtable__ask"]);
                cmd.env("MCP_TOOL_TIMEOUT", ASK_TIMEOUT_MS);
            }
            if let Some(session) = &turn.session {
                cmd.args(["--resume", session]);
            }
            if let Some(model) = &turn.model {
                cmd.args(["--model", model]);
            }
            let line = json!({"type": "user", "message": {"role": "user", "content": turn.prompt}});
            (cmd, format!("{line}\n").into_bytes())
        }
        Kind::Codex => {
            cmd.arg("exec");
            // Codex's own reviewer approves escalations (ADR 0018), writer only and opt-in.
            // Before `resume`: 0.172.0 rejects it after the subcommand.
            if turn.writable && turn.auto_review {
                cmd.arg("--approve-for-me");
            }
            if let Some(session) = &turn.session {
                cmd.args(["resume", session.as_str()]);
            }
            cmd.arg("--json");
            if let Some(bridge) = &turn.ask {
                // The same `ask` server as Claude's (ADR 0007), through `-c`. Codex forwards
                // only the vars named in `env_vars`, so they are set on the child; the token
                // stays off the command line.
                let command = json!(bridge.exe).to_string();
                cmd.args([
                    "-c",
                    &format!("mcp_servers.roundtable.command={command}"),
                    "-c",
                    r#"mcp_servers.roundtable.args=["mcp"]"#,
                    "-c",
                    &format!(
                        r#"mcp_servers.roundtable.env_vars=["{}","{}","{}"]"#,
                        crate::mcp::ENV_SOCKET,
                        crate::mcp::ENV_CALLER,
                        crate::mcp::ENV_TOKEN
                    ),
                    // `exec` has no one to approve a tool call: `ask` alone is preapproved (ADR 0007).
                    "-c",
                    r#"mcp_servers.roundtable.tools.ask.approval_mode="approve""#,
                ]);
                cmd.env(crate::mcp::ENV_SOCKET, &bridge.socket)
                    .env(crate::mcp::ENV_CALLER, &bridge.caller)
                    .env(crate::mcp::ENV_TOKEN, &bridge.token);
            }
            // The sandbox is set through `-c` because `exec resume` has no `-s`.
            if turn.writable {
                // Always explicit, so a full-access sandbox in the user's config can't apply.
                let mode = turn.permission_mode.as_deref().unwrap_or("workspace-write");
                cmd.args(["-c", &format!("sandbox_mode=\"{mode}\"")]);
            } else {
                // `--ignore-user-config` drops the user's MCP servers (auth still works).
                cmd.args(["--ignore-user-config", "-c", r#"sandbox_mode="read-only""#]);
            }
            if turn.outside_repo {
                cmd.arg("--skip-git-repo-check");
            }
            if let Some(model) = &turn.model {
                cmd.args(["-m", model]);
            }
            cmd.arg("-");
            (cmd, turn.prompt.clone().into_bytes())
        }
    }
}

/// Maps one JSON line of a CLI's output. Unknown events map to nothing: CLI formats change
/// between versions, and a new event type must never break a turn.
pub fn parse(kind: Kind, line: &str) -> Vec<PEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        // Never the line itself: it may hold tool output or credentials.
        tracing::debug!(agent = kind.id(), bytes = line.len(), "not JSON, skipped");
        return vec![];
    };
    match kind {
        Kind::Claude => parse_claude(&v),
        Kind::Codex => parse_codex(&v),
    }
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(k))?.as_str()
}

fn u64_at(v: &Value, path: &[&str]) -> u64 {
    path.iter()
        .try_fold(v, |v, k| v.get(k))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn parse_claude(v: &Value) -> Vec<PEvent> {
    match (str_at(v, &["type"]), str_at(v, &["subtype"])) {
        (Some("system"), Some("init")) => str_at(v, &["session_id"])
            .map(|id| vec![PEvent::Session(id.into())])
            .unwrap_or_default(),
        (Some("stream_event"), _) => {
            if str_at(v, &["event", "delta", "type"]) == Some("text_delta") {
                str_at(v, &["event", "delta", "text"])
                    .map(|t| vec![PEvent::TextDelta(t.into())])
                    .unwrap_or_default()
            } else {
                vec![]
            }
        }
        (Some("assistant"), _) => v
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| str_at(c, &["type"]) == Some("tool_use"))
            .map(|c| {
                let name = str_at(c, &["name"]).unwrap_or("tool");
                PEvent::Tool(tool_text(name, c.get("input")))
            })
            .collect(),
        (Some("control_request"), _)
            if str_at(v, &["request", "subtype"]) == Some("can_use_tool") =>
        {
            match (approval_request(v), str_at(v, &["request_id"])) {
                (Some(r), _) => vec![PEvent::Approval(r)],
                (None, Some(id)) => vec![PEvent::Unreadable(id.to_string())],
                (None, None) => vec![],
            }
        }
        (Some("rate_limit_event"), _) => crate::limits::from_claude(v, now_ms())
            .map(|l| vec![PEvent::Limits(l)])
            .unwrap_or_default(),
        // Claude's `result`: its Usage ends the turn; an error comes first, so the runner
        // knows the turn failed even though the tokens are still counted.
        (Some("result"), _) => {
            let mut out = vec![];
            if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                let msg = str_at(v, &["result"]).unwrap_or("Claude reported an error");
                out.push(PEvent::Error(msg.into()));
            }
            out.push(PEvent::Usage {
                input: u64_at(v, &["usage", "input_tokens"])
                    + u64_at(v, &["usage", "cache_read_input_tokens"]),
                output: u64_at(v, &["usage", "output_tokens"]),
                cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
                estimated: false,
            });
            out
        }
        _ => vec![],
    }
}

fn parse_codex(v: &Value) -> Vec<PEvent> {
    match str_at(v, &["type"]) {
        Some("thread.started") => str_at(v, &["thread_id"])
            .map(|id| vec![PEvent::Session(id.into())])
            .unwrap_or_default(),
        Some("item.completed") if str_at(v, &["item", "type"]) == Some("agent_message") => {
            str_at(v, &["item", "text"])
                .map(|t| vec![PEvent::Message(t.into())])
                .unwrap_or_default()
        }
        Some("item.started") if str_at(v, &["item", "type"]) == Some("command_execution") => {
            str_at(v, &["item", "command"])
                .map(|c| vec![PEvent::Tool(bounded(c))])
                .unwrap_or_default()
        }
        Some("turn.completed") => vec![PEvent::Usage {
            input: u64_at(v, &["usage", "input_tokens"]),
            output: u64_at(v, &["usage", "output_tokens"]),
            cost_usd: None,
            estimated: false,
        }],
        Some("error") => vec![PEvent::Error(
            str_at(v, &["message"]).unwrap_or("Codex error").into(),
        )],
        Some("turn.failed") => vec![PEvent::Error(
            str_at(v, &["error", "message"])
                .unwrap_or("Codex turn failed")
                .into(),
        )],
        _ => vec![],
    }
}

fn approval_request(v: &Value) -> Option<ApprovalRequest> {
    let req = v.get("request")?;
    let tool = req.get("tool_name")?.as_str()?.to_string();
    let input = req.get("input").cloned().unwrap_or(Value::Null);
    // The card's text. Shortened commands say so: the owner must know they don't see all
    // of it (grants match the full input, never this).
    let full = ["command", "file_path", "path", "url", "pattern"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .map_or_else(|| input.to_string(), str::to_string);
    // Cut by the loop, after it hides known keys (`card_text`). Not bounded here: the input
    // is kept whole in the request anyway, and the count in the card must be exact.
    let summary = full;
    // Only a rule Claude itself suggests for this very tool.
    let rule = req
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| str_at(s, &["type"]) == Some("addRules"))
        .flat_map(|s| {
            s.get("rules")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .find(|r| str_at(r, &["toolName"]) == Some(tool.as_str()))
        .and_then(|r| str_at(&r, &["ruleContent"]).map(str::to_string));
    Some(ApprovalRequest {
        request_id: v.get("request_id")?.as_str()?.to_string(),
        tool,
        input,
        summary,
        rule,
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Codex's limits for `thread_id` from its own session file (ADR 0014), or `None` when the
/// file or its shape is not what 0.172 writes: never an error.
fn codex_limits(thread_id: &str) -> Option<crate::limits::Limits> {
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    let file = crate::limits::codex_session_file(&home, thread_id)?;
    let limits = read_tail(&file, crate::limits::from_codex_session);
    if limits.is_none() {
        tracing::debug!(file = %file.display(), "no Codex limits in the session file");
    }
    limits
}

/// Runs `find` over `file` from its end backwards, one 64 KiB chunk of whole lines at a
/// time, until it finds something or reaches the start: memory stays bounded however long
/// the session, and no sample is missed (a line longer than 16 MiB is skipped).
fn read_tail<T>(file: &std::path::Path, find: impl Fn(&str) -> Option<T>) -> Option<T> {
    read_back(file, 64 << 10, find)
}

fn read_back<T>(file: &std::path::Path, chunk: u64, find: impl Fn(&str) -> Option<T>) -> Option<T> {
    use std::io::{Read, Seek, SeekFrom};
    const LONGEST_LINE: usize = 16 << 20;
    let mut f = std::fs::File::open(file).ok()?;
    let mut end = f.metadata().ok()?.len();
    // The start of the line cut by the last boundary: the chunks after it, newest last,
    // kept apart and joined once when the line's start is found (never re-copied per step).
    let mut tail: Vec<Vec<u8>> = Vec::new();
    let mut tail_len = 0usize;
    let mut too_long = false;
    while end > 0 {
        let start = end.saturating_sub(chunk);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::with_capacity((end - start) as usize);
        f.by_ref().take(end - start).read_to_end(&mut bytes).ok()?;
        end = start;
        let cut = match bytes.iter().position(|&b| b == b'\n') {
            Some(i) if start > 0 => i + 1,
            None if start > 0 => {
                // No line starts in this chunk: it all belongs to the cut line.
                tail_len += bytes.len();
                if tail_len > LONGEST_LINE {
                    too_long = true;
                    tail.clear();
                } else if !too_long {
                    tail.push(bytes);
                }
                continue;
            }
            _ => 0,
        };
        let mut text = bytes[cut..].to_vec();
        if !too_long {
            for part in tail.drain(..).rev() {
                text.extend_from_slice(&part);
            }
        }
        if let Some(found) = find(&String::from_utf8_lossy(&text)) {
            return Some(found);
        }
        tail = vec![bytes[..cut].to_vec()];
        tail_len = cut;
        too_long = false;
    }
    None
}

/// Raw tool text the loop may see, whole: bounds the event queue's memory. Longer text is
/// left out entirely, never cut: a cut could split a known key into a prefix that survives
/// redaction.
const MAX_RAW_TEXT: usize = 16 * 1024;

fn bounded(s: &str) -> String {
    match s.chars().count() {
        n if n > MAX_RAW_TEXT => format!("[{n} characters omitted]"),
        _ => s.to_string(),
    }
}

/// Whether a CLI's error text says the model itself is the problem (ADR 0028): unknown,
/// unavailable to the account, or rejected. Any other failure is transient. A heuristic until
/// recorded CLI error fixtures pin the wording of each version.
pub fn is_model_failure(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("model")
        && [
            "not found",
            "does not exist",
            "not exist",
            "not available",
            "unknown model",
            "not supported",
            "invalid model",
            "no access",
        ]
        .iter()
        .any(|p| text.contains(p))
}

/// A Claude tool call as text: the tool and its main argument (a path or command) on the first
/// line, then each input field on its own lines, strings with real newlines, so an expanded
/// line shows the code as written. Over `MAX_RAW_TEXT` it is left out, keeping the name.
fn tool_text(name: &str, input: Option<&Value>) -> String {
    const MAIN: [&str; 5] = ["file_path", "path", "command", "pattern", "url"];
    let Some(fields) = input.and_then(Value::as_object) else {
        return name.to_string();
    };
    let main = MAIN
        .iter()
        .find_map(|k| fields.get(*k).and_then(Value::as_str).map(|v| (*k, v)));
    let mut text = match main {
        Some((_, v)) => format!("{name} {}", v.lines().next().unwrap_or("")),
        None => name.to_string(),
    };
    // Old before new, as in the edit; the rest in key order (the map is sorted).
    let mut rest: Vec<_> = fields
        .iter()
        .filter(|(k, _)| main.is_none_or(|(m, _)| m != k.as_str()))
        .collect();
    rest.sort_by_key(|(k, _)| match k.as_str() {
        "old_string" => 0,
        "new_string" => 1,
        _ => 2,
    });
    for (key, value) in rest {
        match value.as_str() {
            Some(s) if s.contains('\n') => text.push_str(&format!("\n{key}:\n{s}")),
            Some(s) => text.push_str(&format!("\n{key}: {s}")),
            None => text.push_str(&format!("\n{key}: {value}")),
        }
    }
    match text.chars().count() {
        n if n > MAX_RAW_TEXT => format!("{name} [{n} characters omitted]"),
        _ => text,
    }
}

/// An approval card's text as shown: cut after redaction, with the owner told so.
pub fn card_text(full: &str) -> String {
    let shown = full.chars().count();
    if shown > 500 {
        format!(
            "{} [truncated: {} more characters; deny unless you know what it is]",
            truncate(full, 500),
            shown - 500
        )
    } else {
        full.to_string()
    }
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Runs one turn of participant `id` (a `kind` CLI) and reports through `tx` under that id.
/// Ends with exactly one `Done`.
pub async fn run(
    id: String,
    kind: Kind,
    turn: Turn,
    tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
    answers: Option<mpsc::UnboundedReceiver<String>>,
) {
    // Checked at every launch, not only at startup: a project config added later would
    // otherwise load into a read-only turn.
    if kind == Kind::Codex
        && let Some(path) = codex_project_config(&turn.cwd)
    {
        let why = format!(
            "{} exists; Codex turns are refused (ADR 0004)",
            path.display()
        );
        let _ = tx.send(Event::Agent(id.clone(), PEvent::Error(why))).await;
        let _ = tx
            .send(Event::Agent(id, PEvent::Done(Outcome::Failed)))
            .await;
        return;
    }
    let (cmd, input) = command(kind, &turn);
    run_command(id, kind, cmd, input, tx, cancel, answers).await;
}

/// The runner, separate from `command` so tests can drive it with a fake CLI.
pub async fn run_command(
    id: String,
    kind: Kind,
    mut cmd: Command,
    input: Vec<u8>,
    tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
    // Approval answers to write to stdin (ADR 0018); `None` closes stdin after the prompt.
    mut answers: Option<mpsc::UnboundedReceiver<String>>,
) {
    let emit = |event| {
        let tx = tx.clone();
        let id = id.clone();
        async move {
            // The loop is gone only when the app is exiting; nothing left to report to.
            let _ = tx.send(Event::Agent(id, event)).await;
        }
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group, so cancelling reaches the tools the CLI started too.
        .process_group(0)
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            emit(PEvent::Error(format!("cannot start {}: {err}", kind.cmd()))).await;
            emit(PEvent::Done(Outcome::Failed)).await;
            return;
        }
    };
    let pgid = child.id();
    // The prompt is written alongside reading the output, not before it: a CLI that fills
    // its output pipe before reading all of a large prompt would otherwise deadlock.
    // With approvals, stdin stays open for the answers until Claude's `result` (it would
    // wait for another message otherwise) or the turn ends.
    let (close_stdin, mut stdin_closed) = tokio::sync::oneshot::channel::<()>();
    let mut close_stdin = Some(close_stdin);
    if let Some(mut stdin) = child.stdin.take() {
        let agent = kind.id();
        let mut answers = answers.take();
        let delivered = emit(PEvent::Delivered);
        tokio::spawn(async move {
            if let Err(err) = stdin.write_all(&input).await {
                tracing::warn!(agent, %err, "writing the prompt failed");
                return;
            }
            // Only now is the prompt the CLI's own: a turn cut before this point keeps its
            // owed replies (ADR 0035).
            delivered.await;
            let Some(answers) = answers.as_mut() else {
                return; // dropping stdin closes it: the prompt is complete
            };
            loop {
                tokio::select! {
                    _ = &mut stdin_closed => return,
                    answer = answers.recv() => match answer {
                        Some(line) => {
                            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                                tracing::warn!(agent, %err, "writing an approval failed");
                                return;
                            }
                        }
                        None => return,
                    }
                }
            }
        });
    }
    let (Some(stderr), Some(stdout)) = (child.stderr.take(), child.stdout.take()) else {
        emit(PEvent::Error(format!("cannot read {} output", kind.cmd()))).await;
        emit(PEvent::Done(Outcome::Failed)).await;
        return;
    };
    let stderr_task = tokio::spawn(stderr_tail(stderr));
    let mut lines = BufReader::new(stdout).lines();

    let mut session: Option<String> = None;
    // Only the CLI's own end-of-turn event (Claude's `result`, Codex's `turn.completed`) says
    // the turn finished: a closed pipe alone does not.
    let mut finished = false;
    let mut ended_early = false;
    // An error already reported (e.g. Codex's `turn.failed`): no second, vaguer one.
    let mut reported = false;
    let mut outcome = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Outcome::Interrupted,
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let batch = parse(kind, &line);
                    // A turn ends well only if the line that ends it carries no error.
                    let batch_failed = batch.iter().any(|e| matches!(e, PEvent::Error(_)));
                    for event in batch {
                        reported |= matches!(event, PEvent::Error(_));
                        // Claude's `result` (parsed, never by text: its keys come in any
                        // order) ends the turn: close stdin or Claude waits for more. The turn
                        // counts as finished only if no error came with its end event.
                        if matches!(event, PEvent::Usage { .. }) {
                            finished = !batch_failed;
                            if let Some(close) = close_stdin.take() {
                                let _ = close.send(());
                            }
                        }
                        if let PEvent::Session(thread) = &event {
                            session = Some(thread.clone());
                        }
                        emit(event).await;
                    }
                }
                Ok(None) => {
                    ended_early = !finished;
                    break if finished { Outcome::Complete } else { Outcome::Failed };
                }
                Err(err) => {
                    emit(PEvent::Error(format!("reading {} output: {err}", kind.cmd()))).await;
                    break Outcome::Failed;
                }
            }
        }
    };

    // Whatever ended the output, a writer waiting on its stdin must not wait forever.
    if let Some(close) = close_stdin.take() {
        let _ = close.send(());
    }
    // Output closed is not the end: the CLI may still run. Cancellation stays honoured
    // while waiting for it to exit.
    let status = if outcome == Outcome::Interrupted {
        None
    } else {
        tokio::select! {
            status = child.wait() => Some(status),
            _ = cancel.cancelled() => {
                outcome = Outcome::Interrupted;
                None
            }
        }
    };
    let status = match status {
        Some(status) => status,
        None => {
            signal_group(pgid, libc::SIGTERM);
            if tokio::time::timeout(KILL_GRACE, child.wait())
                .await
                .is_err()
            {
                signal_group(pgid, libc::SIGKILL);
            }
            child.wait().await
        }
    };
    // Tools the CLI started share its group; none may outlive the turn.
    signal_group(pgid, libc::SIGKILL);
    if outcome == Outcome::Complete && !status.as_ref().is_ok_and(|s| s.success()) {
        outcome = Outcome::Failed;
    }
    if outcome == Outcome::Failed {
        // Stderr is always shown: an earlier recoverable error must not hide the real reason.
        let tail = stderr_task.await.unwrap_or_default();
        if !tail.is_empty() {
            emit(PEvent::Error(tail)).await;
        } else if ended_early && !reported {
            emit(PEvent::Error(format!(
                "{} ended before finishing its reply",
                kind.cmd()
            )))
            .await;
        }
    }
    // Codex writes its limits to its own session file, done by now (ADR 0014); a failed
    // turn (e.g. the usage limit itself) still updated them.
    if kind == Kind::Codex
        && let Some(thread) = session
        && let Ok(Some(limits)) = tokio::task::spawn_blocking(move || codex_limits(&thread)).await
    {
        emit(PEvent::Limits(limits)).await;
    }
    emit(PEvent::Done(outcome)).await;
}

/// The last few lines of stderr, read continuously but kept bounded: a noisy CLI must not
/// grow memory without limit when only the tail is ever shown.
async fn stderr_tail(mut stderr: tokio::process::ChildStderr) -> String {
    const KEEP: usize = 4096;
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > KEEP {
            tail.drain(..tail.len() - KEEP);
        }
    }
    let text = String::from_utf8_lossy(&tail);
    let lines: Vec<&str> = text.lines().rev().take(3).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn signal_group(pgid: Option<u32>, signal: libc::c_int) {
    let Some(pgid) = pgid else { return };
    // SAFETY: killpg only sends a signal; an empty or vanished group returns ESRCH, ignored.
    unsafe {
        libc::killpg(pgid as libc::pid_t, signal);
    }
}

/// Startup check of one agent: its CLI version, or why it can't take turns.
pub fn preflight(
    kind: Kind,
    cmd: &str,
    cwd: &std::path::Path,
    outside_repo: bool,
) -> Result<String, String> {
    let output = std::process::Command::new(cmd)
        .arg("--version")
        .output()
        .map_err(|err| format!("`{cmd}` not found: {err}"))?;
    // A broken CLI can print a version and still fail: only a clean exit counts as ready.
    if !output.status.success() {
        return Err(format!("`{cmd} --version` failed: {}", output.status));
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if kind == Kind::Codex {
        let in_repo = std::process::Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(cwd)
            .output()
            .is_ok_and(|o| o.status.success());
        if !in_repo && !outside_repo {
            return Err(
                "not inside a git repo: start roundtable in one, or pass --outside-repo".into(),
            );
        }
        if let Some(path) = codex_project_config(cwd) {
            return Err(format!(
                "{} exists; a project Codex config can start MCP servers or run programs \
                 that read-only turns can't exclude (ADR 0004)",
                path.display()
            ));
        }
    }
    Ok(version)
}

/// Any project-level Codex config in `cwd` or a parent. `--ignore-user-config` skips only the
/// user's own config, and a project config can declare MCP servers, `notify` programs and
/// more, so its mere presence fails closed instead of trusting a scan of its keys.
fn codex_project_config(cwd: &std::path::Path) -> Option<PathBuf> {
    let user_config = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
        .map(|d| d.join("config.toml"));
    cwd.ancestors()
        .map(|dir| dir.join(".codex").join("config.toml"))
        .filter(|path| Some(path) != user_config.as_ref())
        .find(|path| path.exists())
}

#[cfg(test)]
mod tests;
