//! agy, the Antigravity CLI (ADR 0045): a read-only seat, only in the repos its entry lists,
//! because what it reads goes to Google. Plan mode alone does not keep it from writing: the
//! deny list and a home with nothing but its login do.

use super::*;

/// What only an agy turn needs.
#[derive(Debug, Clone, Default)]
pub struct Seat {
    /// The repos it may see (`github.com/owner/repo`, lowercase).
    pub repos: Vec<String>,
    /// Its private home: links to agy's login, and its own conversations.
    pub home: PathBuf,
    /// Its mirror's root: the only folder it may read.
    pub root: PathBuf,
}

/// agy's own login files, below the home folder; on macOS its token is in the keychain.
const LOGIN: [&str; 3] = [
    ".gemini/antigravity-unified-session",
    ".gemini/antigravity-cli/jetski_state.pbtxt",
    ".gemini/antigravity-cli/installation_id",
];
const KEYCHAINS: &str = "Library/Keychains";

/// All agy gets of roundtable's environment: no key of another model, no git override.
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
    if turn.writable || !turn.mirror {
        return Some("agy runs read-only, in its own mirror (ADR 0045)".into());
    }
    if let Err(why) = repo_allowed(&turn.cwd, &seat.repos) {
        return Some(why);
    }
    // A hook in there runs as agy starts, whatever the deny list says.
    turn.cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(&seat.root))
        .flat_map(|dir| [dir.join(".agents"), dir.join(".gemini")])
        .find(|path| path.symlink_metadata().is_ok())
        .map(|path| format!("{} exists: agy would run its hooks", path.display()))
}

/// Links agy's login from `user` (the user's home) into `home`; never reads or copies it.
pub fn link_login(user: &Path, home: &Path) -> Result<(), String> {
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
        link(rel).map_err(|err| format!("agy's private home: {err}"))?;
    }
    if user.join(KEYCHAINS).is_dir() {
        link(KEYCHAINS).map_err(|err| format!("agy's private home: {err}"))?;
    }
    Ok(())
}

pub(super) fn command(cmd: &mut Command, turn: &Turn) -> Vec<u8> {
    let seat = turn.agy.clone().unwrap_or_default();
    cmd.env_clear();
    for var in ENV {
        if let Some(value) = std::env::var_os(var) {
            cmd.env(var, value);
        }
    }
    cmd.env("HOME", &seat.home);
    let settings = json!({"permissions": {
        "allow": [format!("read_file({}/**)", seat.root.display())],
        "deny": ["command(*)", "write_file(*)", "edit_file(*)", "execute_url(*)", "read_url(*)", "mcp(*)"],
    }});
    cmd.args([
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--mode",
        "plan",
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
    let line = json!({"event": "user", "message": {"content": turn.prompt}});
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
