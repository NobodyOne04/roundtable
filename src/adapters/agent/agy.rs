//! agy, the Antigravity CLI (ADR 0045): a seat like the others, but only in the repos its entry
//! lists, because what it reads goes to Google. Read-only turns run in a private home with a
//! deny list, since plan mode alone does not keep agy from writing; the writer's turns run with
//! the owner's own setup, their commands only inside agy's sandbox.

use super::*;

/// What only an agy turn needs.
#[derive(Debug, Clone, Default)]
pub struct Seat {
    /// The repos it may see (`github.com/owner/repo`, lowercase).
    pub repos: Vec<String>,
    /// Its private home: links to agy's login, its conversations, its config for this turn.
    pub home: PathBuf,
    /// The root of the mirror (or checkout) it runs in: all a read-only turn may read.
    pub root: PathBuf,
}

/// agy's own login files, below the home folder; on macOS its token is in the keychain.
const LOGIN: [&str; 3] = [
    ".gemini/antigravity-unified-session",
    ".gemini/antigravity-cli/jetski_state.pbtxt",
    ".gemini/antigravity-cli/installation_id",
];
const KEYCHAINS: &str = "Library/Keychains";
/// agy's global config and rules.
const CONFIG: &str = ".gemini/config";
const RULES: &str = ".gemini/GEMINI.md";
pub const MCP_CONFIG: &str = ".gemini/config/mcp_config.json";
/// The one MCP tool roundtable grants; who may ask whom is the router's decision (ADR 0007).
const ASK: &str = "mcp(roundtable/ask)";

/// All a read-only turn gets of roundtable's environment: no key of another model, no git override.
const ENV: [&str; 6] = ["PATH", "LANG", "LC_ALL", "TMPDIR", "USER", "LOGNAME"];

/// `github.com/owner/repo`, lowercase, for any form of a GitHub remote URL.
fn github_repo(url: &str) -> Option<String> {
    let url = url.trim().to_ascii_lowercase();
    let path = [
        "git@github.com:",
        "ssh://git@github.com/",
        "https://github.com/",
    ]
    .iter()
    .find_map(|p| url.strip_prefix(p))?;
    let path = path.trim_end_matches('/');
    let repo = format!("github.com/{}", path.strip_suffix(".git").unwrap_or(path));
    crate::domain::registry::is_github_repo(&repo).then_some(repo)
}

/// Whether the checkout `cwd` is in may be shown to agy: its `origin` must be listed.
pub fn repo_allowed(cwd: &Path, repos: &[String]) -> Result<(), String> {
    let mut git = std::process::Command::new("git");
    git.args(["remote", "get-url", "origin"]).current_dir(cwd);
    for var in crate::domain::cli::REPO_ENV {
        git.env_remove(var);
    }
    let origin = git
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| github_repo(&String::from_utf8_lossy(&o.stdout)))
        .ok_or("agy works only in a git checkout whose `origin` is on GitHub (ADR 0045)")?;
    if repos.contains(&origin) {
        return Ok(());
    }
    Err(format!(
        "{origin} is not in its `repos`: what agy reads goes to Google (ADR 0045)"
    ))
}

/// Why this turn must not start, checked right before the process would (fail closed).
pub fn refusal(turn: &Turn) -> Option<String> {
    let Some(seat) = &turn.agy else {
        return Some("agy has no seat settings".into());
    };
    if let Err(why) = repo_allowed(&turn.cwd, &seat.repos) {
        return Some(why);
    }
    // The writer works in the owner's checkout with the owner's setup, hooks included.
    if turn.writable {
        return None;
    }
    // A hook in there runs as agy starts, whatever the deny list says.
    let hooks = turn
        .cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(&seat.root))
        .flat_map(|dir| [dir.join(".agents"), dir.join(".gemini")])
        .find(|path| path.symlink_metadata().is_ok())
        .map(|path| format!("{} exists: agy would run its hooks", path.display()));
    // The writer's own read-only turns are in the checkout, which it reads whole anyway.
    hooks.or_else(|| turn.mirror.then(|| link_out(&seat.root)).flatten())
}

/// A link in `root` that leads out of it or nowhere: agy's allow rule names the path, not
/// where it ends, so following one could send any file to Google. Unreadable counts as one.
fn link_out(root: &Path) -> Option<String> {
    let bad = |path: &Path, why: &str| Some(format!("{}: {why} (ADR 0045)", path.display()));
    let Ok(real) = root.canonicalize() else {
        return bad(root, "can't be checked for links");
    };
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return bad(&dir, "can't be checked for links");
        };
        for entry in entries {
            let Some((path, kind)) = entry
                .ok()
                .and_then(|e| e.file_type().ok().map(|kind| (e.path(), kind)))
            else {
                return bad(&dir, "can't be checked for links");
            };
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_symlink()
                && !path.canonicalize().is_ok_and(|to| to.starts_with(&real))
            {
                return bad(&path, "a link that leads out of the repo or nowhere");
            }
        }
    }
    None
}

/// Sets `home` up for one turn: agy's login linked in (never read or copied), and an empty
/// config, or for the writer the owner's own (rules, skills, hooks), linked too.
pub fn link_home(user: &Path, home: &Path, writable: bool) -> Result<(), String> {
    let failed = |err: std::io::Error| format!("agy's private home: {err}");
    let link = |rel: &str| -> std::io::Result<()> {
        let (from, to) = (user.join(rel), home.join(rel));
        if std::fs::read_link(&to).is_ok_and(|at| at == from) {
            return Ok(());
        }
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::remove_file(&to) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        std::os::unix::fs::symlink(from, to)
    };
    for rel in LOGIN {
        if !user.join(rel).is_file() {
            return Err("agy is not logged in: run `agy login`".into());
        }
        link(rel).map_err(failed)?;
    }
    if user.join(KEYCHAINS).is_dir() {
        link(KEYCHAINS).map_err(failed)?;
    }
    // Rebuilt every turn, so nothing of a writer's turn is left for a read-only one.
    // Removing a folder removes the links in it, never what they point at.
    match std::fs::remove_dir_all(home.join(CONFIG)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(failed(err)),
        _ => {}
    }
    std::fs::create_dir_all(home.join(CONFIG)).map_err(failed)?;
    if writable && user.join(RULES).exists() {
        link(RULES).map_err(failed)?;
    } else if home.join(RULES).symlink_metadata().is_ok() {
        std::fs::remove_file(home.join(RULES)).map_err(failed)?;
    }
    if writable && let Ok(entries) = std::fs::read_dir(user.join(CONFIG)) {
        for entry in entries {
            let name = entry.map_err(failed)?.file_name();
            let name = name.to_string_lossy();
            // Written by the caller, with the `ask` server (`mcp_config`).
            if !name.starts_with("mcp_config") {
                link(&format!("{CONFIG}/{name}")).map_err(failed)?;
            }
        }
    }
    Ok(())
}

/// The turn's MCP servers, for `MCP_CONFIG` in its home: roundtable's `ask`, if it may ask,
/// and for the writer the owner's own servers. `None` when there are none.
pub fn mcp_config(user: &Path, turn: &Turn) -> Result<Option<String>, String> {
    let mut config = json!({});
    if turn.writable {
        let path = user.join(MCP_CONFIG);
        let text = match std::fs::read_to_string(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            text => text.map_err(|err| format!("{}: {err}", path.display()))?,
        };
        if !text.trim().is_empty() {
            config = serde_json::from_str(&text)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
        }
    }
    if let Some(ask) = &turn.ask {
        let ours: Value = serde_json::from_str(&ask.claude_config()).map_err(|e| e.to_string())?;
        if !config["mcpServers"].is_object() {
            config["mcpServers"] = json!({});
        }
        config["mcpServers"]["roundtable"] = ours["mcpServers"]["roundtable"].clone();
    }
    Ok(config.get("mcpServers").map(|_| config.to_string()))
}

pub(super) fn command(cmd: &mut Command, turn: &Turn) -> Vec<u8> {
    let seat = turn.agy.clone().unwrap_or_default();
    let mut allow = vec![];
    if turn.ask.is_some() {
        allow.push(ASK.to_string());
    }
    let (mode, settings) = if turn.writable {
        // The owner's real home (git identity, toolchains), with agy's own files in the seat's.
        let mut dir = std::ffi::OsString::from("--gemini_dir=");
        dir.push(seat.home.join(".gemini"));
        cmd.arg(dir);
        let mode = turn.permission_mode.as_deref().unwrap_or("accept-edits");
        // Explicit, so a wider setting of the owner's can't apply. A headless turn has no one to
        // approve: what would leave the sandbox is refused.
        let commands = match mode {
            "accept-edits" => "proceed-in-sandbox",
            _ => "request-review",
        };
        let settings = json!({
            "toolPermission": commands,
            "enableTerminalSandbox": true,
            "permissions": {"allow": allow},
        });
        (mode, settings)
    } else {
        cmd.env_clear();
        for var in ENV {
            if let Some(value) = std::env::var_os(var) {
                cmd.env(var, value);
            }
        }
        cmd.env("HOME", &seat.home);
        allow.push(format!("read_file({}/**)", seat.root.display()));
        let mut deny = vec![
            "command(*)",
            "write_file(*)",
            "edit_file(*)",
            "execute_url(*)",
            "read_url(*)",
        ];
        // Deny beats allow; with `ask`, roundtable's is the only server the private home has.
        if turn.ask.is_none() {
            deny.push("mcp(*)");
        }
        (
            "plan",
            json!({"permissions": {"allow": allow, "deny": deny}}),
        )
    };
    cmd.args([
        // Never a shared background server, which could keep another turn's settings.
        "--no-server",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--mode",
        mode,
        "--sandbox",
        "--settings",
        &settings.to_string(),
    ]);
    if let Some(model) = &turn.model {
        cmd.args(["--model", model]);
    }
    if let Some(session) = &turn.session {
        cmd.args(["--conversation", session]);
    }
    // Last, with an empty value: a bare `-p` takes the next flag as its prompt.
    cmd.arg("-p=");
    let prompt = match turn.note.as_ref().filter(|_| turn.ask.is_some()) {
        Some(note) => noted(note, &turn.prompt),
        None => turn.prompt.clone(),
    };
    let line = json!({"event": "user", "message": {"content": prompt}});
    format!("{line}\n").into_bytes()
}

/// One turn's state: its tokens come per step, since `result` counts the whole conversation
/// after a resume.
#[derive(Default)]
pub(super) struct State {
    session: String,
    input: u64,
    output: u64,
    /// The last tool step shown: agy may report one more than once.
    tool: Option<u64>,
}

impl State {
    pub(super) fn event(&mut self, v: &Value) -> Vec<PEvent> {
        match str_at(v, &["event"]) {
            Some("init") => {
                let Some(id) = str_at(v, &["conversation_id"]) else {
                    return vec![];
                };
                self.session = id.into();
                vec![PEvent::Session(id.into())]
            }
            Some("step_update") => v
                .get("step_update")
                .map(|s| self.step(s))
                .unwrap_or_default(),
            Some("result") => {
                let mut out = vec![];
                let status = str_at(v, &["result", "status"]).unwrap_or("no status");
                let reply = str_at(v, &["result", "response"]).unwrap_or("");
                // A refused tool can end the turn as a success that says nothing.
                if status != "SUCCESS" || reply.trim().is_empty() {
                    let denied: Vec<&str> = v
                        .pointer("/result/denied_actions")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|d| str_at(d, &["action"]))
                        .collect();
                    out.push(PEvent::Failed(if denied.is_empty() {
                        format!("agy gave no answer ({status})")
                    } else {
                        format!("agy gave no answer: refused {}", denied.join(", "))
                    }));
                }
                out.push(PEvent::Usage {
                    input: self.input,
                    output: self.output,
                    cost_usd: None,
                    estimated: false,
                });
                out
            }
            _ => vec![],
        }
    }

    fn step(&mut self, s: &Value) -> Vec<PEvent> {
        self.input +=
            u64_at(s, &["usage", "input_tokens"]) + u64_at(s, &["usage", "cache_read_tokens"]);
        self.output += u64_at(s, &["usage", "output_tokens"]);
        // A subagent's steps carry its own conversation: counted, not shown as the reply.
        if str_at(s, &["conversation_id"]).is_some_and(|id| id != self.session) {
            return vec![];
        }
        match str_at(s, &["step_type"]) {
            Some("agent_response") => str_at(s, &["text_delta"])
                .map(|t| vec![PEvent::TextDelta(t.into())])
                .unwrap_or_default(),
            Some("tool") if str_at(s, &["state"]) == Some("ACTIVE") => {
                let step = s.get("step_index").and_then(Value::as_u64);
                if step.is_some() && step == self.tool {
                    return vec![];
                }
                self.tool = step;
                let name = str_at(s, &["tool_name"]).unwrap_or("tool");
                vec![PEvent::Tool(tool_text(
                    name,
                    s.pointer("/tool_info/parameters"),
                ))]
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests;
