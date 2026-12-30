//! CLI agents (ADR 0004): Claude Code, Codex and agy (`agy`, ADR 0045), driven through their own CLIs' JSON
//! streaming modes, never a scraped terminal. Each adapter builds its command and maps its
//! CLI's events to `PEvent`. The process itself, from spawn to reap, is `infra::process`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::process::Command;

pub mod agy;

pub use crate::domain::cli::Kind;
pub use crate::domain::turn::{Outcome, PEvent};

pub use crate::domain::grants::ApprovalRequest;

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
    /// Who it may ask (ADR 0039), used only with `ask`: a system note, not the prompt.
    pub note: Option<String>,
    /// The writer's configured mode; `None` means a safe explicit default, never whatever
    /// the user's own CLI config says (it could be bypass). The registry refuses bypass and
    /// full-access modes.
    pub permission_mode: Option<String>,
    /// Runs in a mirror (ADR 0016): the CLI gets none of roundtable's git repository
    /// overrides, so its git uses the mirror's own index and objects.
    pub mirror: bool,
    /// Codex only: `auto_review = true` in the registry (ADR 0018).
    pub auto_review: bool,
    /// Variables holding other models' API keys (`env:` references): removed from the CLI's
    /// environment, except the ones it logs in with itself (SEC-001).
    pub scrub_env: Vec<String>,
    /// agy only (ADR 0045).
    pub agy: Option<agy::Seat>,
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
                crate::domain::ask::ENV_SOCKET: self.socket,
                crate::domain::ask::ENV_CALLER: self.caller,
                crate::domain::ask::ENV_TOKEN: self.token,
            }
        }}})
        .to_string()
    }
}

/// How long an `ask` may take before the CLI gives up on the tool call: the asked model
/// may run a whole turn.
const ASK_TIMEOUT_MS: &str = "900000";

/// The note in front of the prompt, for a CLI with no other place for it.
fn noted(note: &str, prompt: &str) -> String {
    format!("[roundtable note]\n{note}\n[end of note]\n\n{prompt}")
}

/// The command for a turn, plus what goes on its stdin. The prompt always travels on stdin:
/// no quoting issues, no length limit, not visible in `ps`.
pub fn command(kind: Kind, turn: &Turn) -> (Command, Vec<u8>) {
    let mut cmd = Command::new(&turn.cmd);
    cmd.current_dir(&turn.cwd);
    if turn.mirror {
        for var in crate::domain::cli::REPO_ENV {
            cmd.env_remove(var);
        }
    }
    for var in &turn.scrub_env {
        if !kind.own_env().contains(&var.as_str()) {
            cmd.env_remove(var);
        }
    }
    match kind {
        Kind::Agy => {
            let input = agy::command(&mut cmd, turn);
            (cmd, input)
        }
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
                if let Some(note) = &turn.note {
                    // Snapshot off: a resumed session would keep the first note (ADR 0039).
                    cmd.args([
                        "--append-system-prompt",
                        note,
                        "--system-prompt-snapshot",
                        "off",
                    ]);
                }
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
                        crate::domain::ask::ENV_SOCKET,
                        crate::domain::ask::ENV_CALLER,
                        crate::domain::ask::ENV_TOKEN
                    ),
                    // `exec` has no one to approve a tool call: `ask` alone is preapproved (ADR 0007).
                    "-c",
                    r#"mcp_servers.roundtable.tools.ask.approval_mode="approve""#,
                ]);
                // Encoded as TOML, which `-c` parses (ADR 0039). The writer keeps the user's own
                // config, whose `developer_instructions` this would replace: its note leads the
                // prompt instead (below).
                if let Some(note) = turn.note.as_ref().filter(|_| !turn.writable) {
                    let value = toml::Value::String(note.clone());
                    cmd.args(["-c", &format!("developer_instructions={value}")]);
                }
                cmd.env(crate::domain::ask::ENV_SOCKET, &bridge.socket)
                    .env(crate::domain::ask::ENV_CALLER, &bridge.caller)
                    .env(crate::domain::ask::ENV_TOKEN, &bridge.token);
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
            let prompt = match turn
                .note
                .as_ref()
                .filter(|_| turn.writable && turn.ask.is_some())
            {
                Some(note) => noted(note, &turn.prompt),
                None => turn.prompt.clone(),
            };
            (cmd, prompt.into_bytes())
        }
    }
}

/// Maps one turn's output, line by line. Unknown events map to nothing: CLI formats change
/// between versions, and a new event type must never break a turn.
pub struct Parser {
    kind: Kind,
    agy: agy::State,
}

impl Parser {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            agy: agy::State::default(),
        }
    }

    pub fn line(&mut self, line: &str) -> Vec<PEvent> {
        parse(self.kind, line, &mut self.agy)
    }
}

fn parse(kind: Kind, line: &str, agy: &mut agy::State) -> Vec<PEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        // Never the line itself: it may hold tool output or credentials.
        tracing::debug!(agent = kind.id(), bytes = line.len(), "not JSON, skipped");
        return vec![];
    };
    match kind {
        Kind::Claude => parse_claude(&v),
        Kind::Codex => parse_codex(&v),
        Kind::Agy => agy.event(&v),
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
        (Some("rate_limit_event"), _) => crate::domain::limits::from_claude(v, now_ms())
            .map(|l| vec![PEvent::Limits(l)])
            .unwrap_or_default(),
        // Claude's `result`: its Usage ends the turn; an error comes first, so the runner
        // knows the turn failed even though the tokens are still counted.
        (Some("result"), _) => {
            let mut out = vec![];
            if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                let msg = str_at(v, &["result"]).unwrap_or("Claude reported an error");
                out.push(PEvent::Failed(msg.into()));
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
        Some("turn.failed") => vec![PEvent::Failed(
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
pub(crate) fn codex_limits(thread_id: &str) -> Option<crate::domain::limits::Limits> {
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    let file = codex_session_file(&home, thread_id)?;
    let limits = read_tail(&file, crate::domain::limits::from_codex_session);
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

/// A Claude tool call as text: the tool and its main argument (a path or command) on the first
/// line, then each input field on its own lines, strings with real newlines, so an expanded
/// line shows the code as written. Over `MAX_RAW_TEXT` it is left out, keeping the name.
fn tool_text(name: &str, input: Option<&Value>) -> String {
    // The last two are agy's.
    const MAIN: [&str; 7] = [
        "file_path",
        "path",
        "command",
        "pattern",
        "url",
        "Path",
        "CommandLine",
    ];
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

/// Startup check of one agent: its CLI version, or why it can't take turns. agy's repo rule
/// is `agy::repo_allowed`, apart because it depends on the entry, not only on the command.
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
pub(crate) fn codex_project_config(cwd: &std::path::Path) -> Option<PathBuf> {
    let user_config = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
        .map(|d| d.join("config.toml"));
    cwd.ancestors()
        .map(|dir| dir.join(".codex").join("config.toml"))
        .filter(|path| Some(path) != user_config.as_ref())
        .find(|path| path.exists())
}

/// The session file of Codex thread `thread_id` under `codex_home`
/// (`sessions/YYYY/MM/DD/rollout-*-<thread_id>.jsonl`), newest day first.
pub fn codex_session_file(codex_home: &Path, thread_id: &str) -> Option<std::path::PathBuf> {
    let suffix = format!("-{thread_id}.jsonl");
    let sorted = |dir: &Path| -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v
    };
    for year in sorted(&codex_home.join("sessions")) {
        for month in sorted(&year) {
            for day in sorted(&month) {
                if let Some(file) = sorted(&day).into_iter().find(|f| {
                    f.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
                }) {
                    return Some(file);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
