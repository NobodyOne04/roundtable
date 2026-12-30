//! The model registry (ADR 0011): who sits at the table. It lives in memory; `models.toml`
//! is its persisted copy, read whole and applied only when every entry is valid.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::domain::cli;

/// Defaults when `models.toml` doesn't say (ADR 0005).
pub const DEFAULT_CONTEXT_WINDOW: u64 = 8_192;
pub const DEFAULT_MAX_OUTPUT: u64 = 4_096;
pub const DEFAULT_CONNECT_TIMEOUT_S: u64 = 10;
pub const DEFAULT_IDLE_TIMEOUT_S: u64 = 120;

/// Written on first run. Comments survive later edits (`toml_edit`).
pub const DEFAULT_FILE: &str = r#"# roundtable model registry (ADR 0011).
# Edits apply live while roundtable runs. A file with an error is not applied at all:
# the chat shows the error and the previous registry stays in use.

# Who gets a message without an @mention; "all" sends to everyone. The writer may edit from
# any message that reaches it; start one with @all? when nobody should (ADR 0017).
default = "claude"
# The only participant that may edit files; remove the line and everyone is read-only.
writer = "claude"
# The editor /log opens the thread in (a command line; the file is added last). The file is
# deleted when the editor closes (ADR 0024).
editor = "nvim"

[[model]]
id = "claude"
kind = "cli"
cmd = "claude"
role = "lead"
enabled = true
# model = "claude-opus-5-5"          # passed as --model
# permission_mode = "acceptEdits"    # the writer's own turns; unset means acceptEdits, and
#                                    # commands that need approval are asked in the chat

[[model]]
id = "codex"
kind = "cli"
cmd = "codex"
role = "reviewer"
enabled = true
# auto_review = true                 # writer only: Codex's own reviewer approves escalations
#                                    # (network, writes outside the checkout); off by default

# A free model over an OpenAI-compatible API (answers arrive with ADR 0005):
# [[model]]
# id = "llama"
# kind = "openai"
# base_url = "http://localhost:11434/v1"
# model = "llama3.3"
# context_window = 128000
# max_output_tokens = 4096           # kept free for the reply
# connect_timeout_s = 10
# idle_timeout_s = 120               # no data for this long ends the turn
# key = "keyring:ollama"             # or "env:VAR"; never the key itself
# enabled = true

# Model-to-model talk (ADR 0007).
[talk]
enabled = true
allow = { claude = ["codex"], codex = [] }
# queue_max = 100                    # messages a busy model may hold (ADR 0035)
# max_depth = 6                      # how deep asks may nest, per branch
"#;

pub const RESERVED: [&str; 4] = ["all", "user", "router", "you"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Cli,
    Openai,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    id: String,
    kind: EntryKind,
    cmd: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    connect_timeout_s: Option<u64>,
    idle_timeout_s: Option<u64>,
    key: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
    role: Option<String>,
    permission_mode: Option<String>,
    #[serde(default)]
    auto_review: bool,
    /// May this model get the `ask` tool (ADR 0035). Absent: yes for a cli, no for openai.
    ask: Option<bool>,
    /// agy only (ADR 0045): the repos it may see, as `github.com/owner/repo`.
    repos: Option<Vec<String>>,
    /// The instance token (ADR 0029): part of the identity when present; absent for legacy entries.
    instance: Option<String>,
    /// The display name (ADR 0027, 0030): set once, unique across models.
    name: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Talk {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// No longer used (ADR 0042): read only so an old file still loads, and to say so.
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// No longer used (ADR 0040): read only so an old file still loads, and to say so.
    #[serde(default)]
    pub budget_tokens: Option<u64>,
    /// Who may `ask` whom; a caller not listed may ask no one (default deny).
    #[serde(default)]
    pub allow: BTreeMap<String, Vec<String>>,
    /// Messages a busy model may hold waiting (ADR 0035); a message over it is refused.
    #[serde(default = "hundred")]
    pub queue_max: u32,
    /// How deep asks may nest, per branch (ADR 0035); deeper asks are refused.
    #[serde(default = "six")]
    pub max_depth: u32,
}

/// ADR 0042: `max_turns = 0` (the old `/turns 0`) blocked every ask, so it still means talk off.
fn old_turns_off(mut talk: Talk) -> Talk {
    if talk.max_turns == Some(0) {
        talk.enabled = false;
    }
    talk
}

fn hundred() -> u32 {
    100
}

fn six() -> u32 {
    6
}

impl Default for Talk {
    fn default() -> Self {
        Self {
            enabled: true,
            max_turns: None,
            budget_tokens: None,
            allow: BTreeMap::new(),
            queue_max: hundred(),
            max_depth: six(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    default: Option<String>,
    writer: Option<String>,
    editor: Option<String>,
    #[serde(default, rename = "model")]
    models: Vec<RawEntry>,
    #[serde(default)]
    talk: Talk,
}

/// Which code drives a participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Cli(cli::Kind),
    /// OpenAI-compatible HTTP (ADR 0005).
    OpenAi,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Participant {
    pub id: String,
    pub adapter: Adapter,
    pub cmd: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<u64>,
    /// Tokens kept free for the reply when fitting history (ADR 0005).
    pub max_output_tokens: Option<u64>,
    /// HTTP timeouts in seconds (ADR 0005: configurable).
    pub connect_timeout_s: Option<u64>,
    pub idle_timeout_s: Option<u64>,
    /// A reference (`keyring:<name>` or `env:<VAR>`), resolved per request.
    pub key: Option<String>,
    pub enabled: bool,
    pub role: Option<String>,
    pub permission_mode: Option<String>,
    /// Codex only: its own reviewer approves escalations for the writer (ADR 0018). Wider
    /// than the workspace sandbox (network, writes outside the checkout), so opt-in.
    pub auto_review: bool,
    /// Gets the `ask` tool for its turns; who may ask whom is `[talk].allow` (ADR 0035).
    pub ask: bool,
    /// agy only (ADR 0045): the repos it may see, lowercase; empty for every other kind.
    pub repos: Vec<String>,
    /// The instance token (ADR 0029); `None` for a legacy entry.
    pub instance: Option<String>,
    /// Names the exact destination; history and sessions are bound to it, not to `id`.
    pub identity: String,
    /// The display name (ADR 0030): `name` as set, else the model, else the id.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Registry {
    pub participants: Vec<Participant>,
    /// As configured; `default()` and `writer()` give what is in effect right now.
    pub default: Option<String>,
    pub writer: Option<String>,
    /// `/log`'s editor command, split into words (ADR 0024); empty when unset.
    pub editor: Vec<String>,
    pub talk: Talk,
    /// Not errors, but the user should know (e.g. a `writer` that was dropped).
    pub warnings: Vec<String>,
}

impl Registry {
    /// Every `env:VAR` key reference, enabled or not (SEC-001).
    pub fn env_keys(&self) -> Vec<String> {
        self.participants
            .iter()
            .filter_map(|p| p.key.clone())
            .filter(|k| k.starts_with("env:"))
            .collect()
    }

    /// Nothing configured: the start when the file is rejected (ADR 0011).
    pub fn empty() -> Self {
        Registry {
            participants: vec![],
            default: None,
            writer: None,
            editor: vec![],
            talk: Talk::default(),
            warnings: vec![],
        }
    }

    /// Parses and validates a whole file. Any error rejects all of it (ADR 0011).
    pub fn parse(text: &str) -> Result<Registry, String> {
        let raw: RawFile = toml::from_str(text).map_err(|err| err.to_string())?;
        let mut errors = vec![];
        let mut participants: Vec<Participant> = vec![];
        for entry in raw.models {
            match participant(entry) {
                Ok(p) if participants.iter().any(|q| q.id == p.id) => {
                    errors.push(format!("model `{}`: id used twice", p.id));
                }
                // Two entries with one token would share an identity (ADR 0029, decision 4).
                Ok(p)
                    if p.instance.is_some()
                        && participants.iter().any(|q| q.instance == p.instance) =>
                {
                    errors.push(format!("model `{}`: instance token used twice", p.id));
                }
                Ok(p) => participants.push(p),
                Err(err) => errors.push(err),
            }
        }
        // Display names are unique, case-insensitively as completion compares them, and never
        // another model's id (ADR 0030).
        for (i, p) in participants.iter().enumerate() {
            let name = fold(&p.name);
            for (j, q) in participants.iter().enumerate() {
                if i != j && name == fold(&q.id) {
                    errors.push(format!(
                        "model `{}`: name `{}` is another model's id (`{}`)",
                        p.id, p.name, q.id
                    ));
                }
                if i < j && name == fold(&q.name) {
                    errors.push(format!(
                        "model `{}`: name `{}` is used twice: model `{}` has `{}`",
                        q.id, q.name, p.id, p.name
                    ));
                }
            }
        }
        for (caller, targets) in &raw.talk.allow {
            for id in std::iter::once(caller).chain(targets) {
                if !participants.iter().any(|p| &p.id == id) {
                    errors.push(format!("[talk] allow: no model `{id}`"));
                }
            }
        }
        if let Some(id) = &raw.writer
            && participants
                .iter()
                .any(|p| p.id == *id && p.adapter == Adapter::Cli(cli::Kind::Agy))
        {
            errors.push(format!("writer `{id}`: agy is read-only (ADR 0045)"));
        }
        let editor = match raw.editor.as_deref().map(shell_words::split) {
            None => vec![],
            Some(Ok(words)) => words,
            Some(Err(err)) => {
                errors.push(format!("editor: {err}"));
                vec![]
            }
        };
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }

        let mut reg = Registry {
            participants,
            default: raw.default,
            writer: raw.writer,
            editor,
            talk: old_turns_off(raw.talk),
            warnings: vec![],
        };
        if let Some(id) = &reg.default
            && reg.default().is_none()
        {
            let warning =
                format!("default `{id}` is missing or disabled: start messages with @<id>");
            reg.warnings.push(warning);
        }
        if let Some(id) = &reg.writer
            && reg.writer().is_none()
        {
            let warning =
                format!("writer `{id}` is not an enabled cli model: everyone is read-only");
            reg.warnings.push(warning);
        }
        Ok(reg)
    }

    /// Who gets a message without an `@mention`: `None` when unset, unknown or disabled.
    /// `"all"` means every enabled participant (a broadcast, so read-only).
    pub fn default(&self) -> Option<&str> {
        let id = self.default.as_deref()?;
        if id == "all" {
            return self.participants.iter().any(|p| p.enabled).then_some("all");
        }
        self.get(id).filter(|p| p.enabled).map(|p| p.id.as_str())
    }

    /// The one participant allowed to edit: `None` unless it is an enabled cli model
    /// (fail closed).
    pub fn writer(&self) -> Option<&str> {
        let id = self.writer.as_deref()?;
        self.get(id)
            .filter(|p| {
                p.enabled && matches!(p.adapter, Adapter::Cli(kind) if kind != cli::Kind::Agy)
            })
            .map(|p| p.id.as_str())
    }

    pub fn get(&self, id: &str) -> Option<&Participant> {
        self.participants.iter().find(|p| p.id == id)
    }
}

fn participant(e: RawEntry) -> Result<Participant, String> {
    let at = |msg: &str| format!("model `{}`: {msg}", e.id);
    if e.id.is_empty()
        || !e
            .id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(at("id must be lowercase letters, digits and -"));
    }
    if RESERVED.contains(&e.id.as_str()) {
        return Err(at("this id is reserved"));
    }
    if let Some(key) = &e.key
        && !(key.starts_with("keyring:") || key.starts_with("env:"))
    {
        return Err(at(
            "`key` must be a reference (keyring:<name> or env:<VAR>), never the key itself",
        ));
    }
    let adapter = match e.kind {
        EntryKind::Cli => {
            // Fields of the other kind are refused rather than silently ignored.
            if e.base_url.is_some()
                || e.key.is_some()
                || e.context_window.is_some()
                || e.max_output_tokens.is_some()
                || e.connect_timeout_s.is_some()
                || e.idle_timeout_s.is_some()
            {
                return Err(at(
                    "cli models take no `base_url`, `key`, `context_window`, `max_output_tokens` or timeouts",
                ));
            }
            let cmd = e
                .cmd
                .as_deref()
                .ok_or_else(|| at("cli models need `cmd`"))?;
            let name = std::path::Path::new(cmd)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let kind = cli::Kind::from_id(name)
                .ok_or_else(|| at("`cmd` must be the claude, codex or agy CLI"))?;
            if let Some(mode) = &e.permission_mode {
                let ok = match kind {
                    cli::Kind::Claude => [
                        "default",
                        "acceptEdits",
                        "plan",
                        "dontAsk",
                        "auto",
                        "manual",
                    ]
                    .contains(&mode.as_str()),
                    cli::Kind::Codex => ["read-only", "workspace-write"].contains(&mode.as_str()),
                    cli::Kind::Agy => {
                        return Err(at("agy takes no `permission_mode`: it is read-only"));
                    }
                };
                if !ok {
                    return Err(at(&format!(
                        "permission_mode `{mode}` is not allowed (never bypass or full access)"
                    )));
                }
            }
            if e.auto_review && kind != cli::Kind::Codex {
                return Err(at("`auto_review` is for codex only"));
            }
            if kind == cli::Kind::Agy {
                if e.ask == Some(true) {
                    return Err(at("agy has no `ask` tool"));
                }
                let repos = e.repos.as_deref().unwrap_or_default();
                if repos.is_empty() || !repos.iter().all(|r| is_github_repo(r)) {
                    return Err(at(
                        "agy needs `repos`, the ones it may see, each as \"github.com/owner/repo\"",
                    ));
                }
            } else if e.repos.is_some() {
                return Err(at("`repos` is for agy only"));
            }
            Adapter::Cli(kind)
        }
        EntryKind::Openai => {
            if e.auto_review {
                return Err(at("openai models take no `auto_review`"));
            }
            if e.ask.is_some() {
                return Err(at("openai models take no `ask`"));
            }
            if e.repos.is_some() {
                return Err(at("`repos` is for agy only"));
            }
            if e.cmd.is_some() || e.permission_mode.is_some() {
                return Err(at("openai models take no `cmd` or `permission_mode`"));
            }
            let url = e
                .base_url
                .as_deref()
                .ok_or_else(|| at("openai models need `base_url`"))?;
            if e.model.is_none() {
                return Err(at("openai models need `model`"));
            }
            check_url(url, e.key.is_some()).map_err(|why| at(&why))?;
            Adapter::OpenAi
        }
    };
    // Each kind's own destination: a cli is its command, an openai model its URL.
    let destination = match e.kind {
        EntryKind::Cli => e.cmd.as_deref(),
        EntryKind::Openai => e.base_url.as_deref(),
    }
    .unwrap_or("");
    let name = match e.name.as_deref().map(str::trim) {
        Some("") => return Err(at("`name` must not be blank")),
        Some(set) => set.to_string(),
        None => e.model.clone().unwrap_or_else(|| e.id.clone()),
    };
    // A legacy entry (no token) keeps the formula it always had (ADR 0029, decision 1).
    let identity = fingerprint(&match &e.instance {
        None => format!(
            "{:?}|{destination}|{}",
            e.kind,
            e.model.as_deref().unwrap_or("")
        ),
        Some(token) => format!(
            "{:?}|{destination}|{}|{token}",
            e.kind,
            e.model.as_deref().unwrap_or("")
        ),
    });
    Ok(Participant {
        id: e.id,
        adapter,
        cmd: e.cmd,
        base_url: e.base_url,
        model: e.model,
        context_window: e.context_window,
        max_output_tokens: e.max_output_tokens,
        connect_timeout_s: e.connect_timeout_s,
        idle_timeout_s: e.idle_timeout_s,
        key: e.key,
        enabled: e.enabled,
        role: e.role,
        permission_mode: e.permission_mode,
        auto_review: e.auto_review,
        ask: e
            .ask
            .unwrap_or(matches!(adapter, Adapter::Cli(kind) if kind != cli::Kind::Agy)),
        repos: e
            .repos
            .unwrap_or_default()
            .iter()
            .map(|r| r.to_ascii_lowercase())
            .collect(),
        instance: e.instance,
        name,
        identity,
    })
}

/// `github.com/owner/repo`, in any case: how an agy entry names a repo (ADR 0045).
pub fn is_github_repo(text: &str) -> bool {
    let parts: Vec<&str> = text.split('/').collect();
    matches!(parts[..], [host, owner, repo] if host.eq_ignore_ascii_case("github.com")
        && [owner, repo].iter().all(|p| !p.is_empty()
            && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))))
}

/// A free model's `base_url` (ADR 0005, 0022): a parsed http(s) URL without user info, and
/// plain http with a key only to a loopback host. `/model add` checks with this too, before
/// any key is touched.
pub fn check_url(url: &str, with_key: bool) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("`base_url` must be http(s)".into());
    }
    // The URL parser drops tabs and newlines, so `https://\t/u:p@h` would hide user info.
    if url.chars().any(|c| c.is_ascii_control()) {
        return Err("`base_url` must not contain control characters".into());
    }
    if authority(url).contains('@') {
        return Err("`base_url` must not contain user info (user@host)".into());
    }
    if url::Url::parse(url).is_err() {
        return Err(format!("`{url}` is not a valid URL"));
    }
    if with_key && url.starts_with("http://") && !is_loopback(url) {
        return Err(
            "a key over plain http to a non-local host would travel in cleartext; use https".into(),
        );
    }
    Ok(())
}

/// A free model `/model add` writes (ADR 0022).
#[derive(Debug, Clone, PartialEq)]
pub struct NewModel {
    pub id: String,
    pub base_url: String,
    pub model: String,
    pub key: Option<String>,
    pub context_window: Option<u64>,
    /// The identity token (ADR 0029), a fresh ULID.
    pub instance: String,
}

/// Appends `new` as a `[[model]]` entry, keeping comments and layout. The caller validates
/// the whole result before writing it.
pub fn add_model(text: &str, new: &NewModel) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    if doc.get("model").is_none() {
        doc["model"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
    }
    unselected(&doc, &new.id)?;
    let models = doc["model"]
        .as_array_of_tables_mut()
        .ok_or("`model` is not a list of [[model]] tables")?;
    let mut table = toml_edit::Table::new();
    table["id"] = toml_edit::value(new.id.as_str());
    table["kind"] = toml_edit::value("openai");
    table["base_url"] = toml_edit::value(new.base_url.as_str());
    table["model"] = toml_edit::value(new.model.as_str());
    if let Some(key) = &new.key {
        table["key"] = toml_edit::value(key.as_str());
    }
    if let Some(window) = new.context_window {
        table["context_window"] = toml_edit::value(i64::try_from(window).unwrap_or(i64::MAX));
    }
    table["instance"] = toml_edit::value(new.instance.as_str());
    table["enabled"] = toml_edit::value(true);
    models.push(table);
    Ok(doc.to_string())
}

/// The `host[:port]` part of a URL, user info included if present.
fn authority(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    // The URL parser skips extra slashes (and backslashes) before the host: `https:///u@h`.
    rest.trim_start_matches(['/', '\\'])
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or("")
}

fn is_loopback(url: &str) -> bool {
    let rest = authority(url);
    let host = match rest.strip_prefix('[') {
        Some(v6) => v6.split(']').next(),
        None => rest.split(['/', ':']).next(),
    };
    matches!(host, Some("localhost" | "127.0.0.1" | "::1"))
}

/// FNV-1a: stable across Rust versions and runs, unlike `DefaultHasher`, so identities
/// written to the transcript keep matching.
pub fn fingerprint(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Sets `enabled` of model `id` in the file text, keeping comments and layout.
pub fn set_enabled(text: &str, id: &str, enabled: bool) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    let models = doc
        .get_mut("model")
        .and_then(|m| m.as_array_of_tables_mut())
        .ok_or("no [[model]] entries")?;
    let table = models
        .iter_mut()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
        .ok_or_else(|| format!("no model `{id}` in the file"))?;
    table["enabled"] = toml_edit::value(enabled);
    Ok(doc.to_string())
}

/// A token for entry `id`, whose token is `replaces` (none, or a retired one).
#[derive(Debug, Clone, PartialEq)]
pub struct NewToken {
    pub id: String,
    pub replaces: Option<String>,
    pub instance: String,
}

/// Writes each token into its entry (ADR 0029), keeping comments. An entry that is gone, or
/// no longer has the token to be replaced, is left alone.
pub fn set_instances(text: &str, tokens: &[NewToken]) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    let models = doc
        .get_mut("model")
        .and_then(|m| m.as_array_of_tables_mut())
        .ok_or(
            "`model` is not a list of [[model]] tables: write each entry as its own [[model]]",
        )?;
    for table in models.iter_mut() {
        let id = table.get("id").and_then(|v| v.as_str());
        let has = table.get("instance").and_then(|v| v.as_str());
        if let Some(token) = tokens
            .iter()
            .find(|t| Some(t.id.as_str()) == id && t.replaces.as_deref() == has)
        {
            let mut value = toml_edit::Value::from(token.instance.as_str());
            // A comment on the line stays with it.
            if let Some(old) = table.get("instance").and_then(|v| v.as_value()) {
                *value.decor_mut() = old.decor().clone();
            }
            table["instance"] = toml_edit::Item::Value(value);
        }
    }
    Ok(doc.to_string())
}

/// Sets `[talk] enabled`, keeping comments and layout.
pub fn set_talk_enabled(text: &str, enabled: bool) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    if doc.get("talk").is_none() {
        doc["talk"] = toml_edit::table();
    }
    doc["talk"]["enabled"] = toml_edit::value(enabled);
    // Turning talk on also drops an old `max_turns = 0`, which would keep it off (ADR 0042).
    if enabled
        && doc["talk"].get("max_turns").and_then(|v| v.as_integer()) == Some(0)
        && let Some(talk) = doc["talk"].as_table_like_mut()
    {
        talk.remove("max_turns");
    }
    Ok(doc.to_string())
}

/// Sets who `from` may ask (`[talk] allow`), keeping comments and layout.
pub fn set_allow(text: &str, from: &str, targets: &[String]) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    if doc.get("talk").is_none() {
        doc["talk"] = toml_edit::table();
    }
    if doc["talk"].get("allow").is_none() {
        doc["talk"]["allow"] = toml_edit::value(toml_edit::InlineTable::new());
    }
    let mut list = toml_edit::Array::new();
    for target in targets {
        list.push(target.as_str());
    }
    doc["talk"]["allow"][from] = toml_edit::value(list);
    Ok(doc.to_string())
}

/// Sets the top-level `default`, keeping comments and layout.
/// A CLI agent to add (ADR 0034).
#[derive(Debug, Clone, PartialEq)]
pub struct NewCli {
    pub id: String,
    pub cmd: String,
    pub model: Option<String>,
    pub name: Option<String>,
    pub ask: bool,
    /// The identity token (ADR 0029), a fresh ULID.
    pub instance: String,
}

/// Appends a CLI agent's `[[model]]` entry, keeping comments. The caller validates the result.
pub fn add_cli(text: &str, new: &NewCli) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    if doc.get("model").is_none() {
        doc["model"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
    }
    unselected(&doc, &new.id)?;
    let models = doc["model"]
        .as_array_of_tables_mut()
        .ok_or("`model` is not a list of [[model]] tables")?;
    let mut table = toml_edit::Table::new();
    table["id"] = toml_edit::value(new.id.as_str());
    table["kind"] = toml_edit::value("cli");
    table["cmd"] = toml_edit::value(new.cmd.as_str());
    if let Some(model) = &new.model {
        table["model"] = toml_edit::value(model.as_str());
    }
    if let Some(name) = &new.name {
        table["name"] = toml_edit::value(name.as_str());
    }
    table["ask"] = toml_edit::value(new.ask);
    table["instance"] = toml_edit::value(new.instance.as_str());
    table["enabled"] = toml_edit::value(true);
    models.push(table);
    Ok(doc.to_string())
}

/// Refuses while the file's `default` or `writer` names `id`: an entry added under it would
/// get that role without anyone choosing it, and a removed one would leave it to be taken
/// over (ADR 0031, 0032).
fn unselected(doc: &toml_edit::DocumentMut, id: &str) -> Result<(), String> {
    for key in ["default", "writer"] {
        if doc.get(key).and_then(|v| v.as_str()) == Some(id) {
            return Err(format!("`{key}` names `{id}`: change that first"));
        }
    }
    Ok(())
}

/// Removes model `id`'s `[[model]]` table, keeping the rest of the file and its comments
/// (ADR 0032). The whole result is checked by the caller, all or nothing.
pub fn remove_model(text: &str, id: &str) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    unselected(&doc, id)?;
    let models = doc
        .get_mut("model")
        .and_then(|m| m.as_array_of_tables_mut())
        .ok_or("`model` is not a list of [[model]] tables")?;
    let index = models
        .iter()
        .position(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
        .ok_or_else(|| format!("no model `{id}` in models.toml"))?;
    models.remove(index);
    let text = doc.to_string();
    // A blank file is not applied (ADR 0029), and `/model add` could not write into it again.
    if text.trim().is_empty() {
        return Ok("# No models: add one with /model add\n".into());
    }
    Ok(text)
}

pub fn set_default(text: &str, id: &str) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    doc["default"] = toml_edit::value(id);
    Ok(doc.to_string())
}

/// A display name for comparing, case left out: lowercased char by char, and every sigma one
/// sigma, so a prefix folds like the name it starts (`str::to_lowercase` writes a word-final
/// sigma as `ς`). Completion, mention hints and the uniqueness check compare names this way
/// (ADR 0030, 0036), so no two models have names that fold alike.
pub fn fold(text: &str) -> String {
    // shortcut: lowercase plus the two folds people meet in names (final sigma, sharp s), not
    // Unicode's full case folding table; add a crate if names in other scripts need it.
    let mut folded = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'ς' => folded.push('σ'),
            'ß' => folded.push_str("ss"),
            c => folded.push(c),
        }
    }
    folded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_default_then_must_be_unique() {
        let reg = Registry::parse(
            "[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\nmodel = \"opus\"\n\
             [[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\nname = \"Reviewer\"\n\
             [[model]]\nid = \"other\"\nkind = \"cli\"\ncmd = \"codex\"\n",
        )
        .unwrap();
        assert_eq!(
            reg.get("claude").unwrap().name,
            "opus",
            "the model when no name is set"
        );
        assert_eq!(reg.get("codex").unwrap().name, "Reviewer");
        assert_eq!(
            reg.get("other").unwrap().name,
            "other",
            "the id when there is no model"
        );
        let dup = Registry::parse(
            "[[model]]\nid = \"a\"\nkind = \"cli\"\ncmd = \"claude\"\nname = \"Sam\"\n\
             [[model]]\nid = \"b\"\nkind = \"cli\"\ncmd = \"codex\"\nname = \"sam\"\n",
        )
        .unwrap_err();
        assert!(dup.contains("used twice"), "{dup}");
        let shadow = Registry::parse(
            "[[model]]\nid = \"a\"\nkind = \"cli\"\ncmd = \"claude\"\nname = \"b\"\n\
             [[model]]\nid = \"b\"\nkind = \"cli\"\ncmd = \"codex\"\n",
        )
        .unwrap_err();
        assert!(shadow.contains("another model's id"), "{shadow}");
        let blank = Registry::parse(
            "[[model]]\nid = \"a\"\nkind = \"cli\"\ncmd = \"claude\"\nname = \"  \"\n",
        )
        .unwrap_err();
        assert!(blank.contains("must not be blank"), "{blank}");
    }

    #[test]
    fn a_legacy_identity_is_unchanged_and_a_token_changes_it() {
        let legacy =
            Registry::parse("[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\n")
                .unwrap();
        let expected = fingerprint(&format!("{:?}|claude|", EntryKind::Cli));
        assert_eq!(
            legacy.get("claude").unwrap().identity,
            expected,
            "the old formula"
        );
        let tokened = Registry::parse(
            "[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\ninstance = \"T1\"\n",
        )
        .unwrap();
        assert_ne!(tokened.get("claude").unwrap().identity, expected);
        let twice = Registry::parse(
            "[[model]]\nid = \"a\"\nkind = \"cli\"\ncmd = \"claude\"\ninstance = \"T1\"\n\
             [[model]]\nid = \"b\"\nkind = \"cli\"\ncmd = \"claude\"\ninstance = \"T1\"\n",
        )
        .unwrap_err();
        assert!(twice.contains("instance token used twice"), "{twice}");
    }

    #[test]
    fn replacing_a_token_keeps_the_comment_on_its_line() {
        let text = "[[model]]\nid = \"x\"\ninstance = \"T1\" # mine\n";
        let token = NewToken {
            id: "x".into(),
            replaces: Some("T1".into()),
            instance: "T2".into(),
        };
        let out = set_instances(text, &[token]).unwrap();
        assert!(out.contains("instance = \"T2\" # mine"), "{out}");
    }

    #[test]
    fn remove_model_drops_one_table_and_keeps_the_rest() {
        let text = "# keep me\n[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\n\
                    [[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\n";
        let out = remove_model(text, "codex").unwrap();
        assert!(out.contains("# keep me") && out.contains("claude") && !out.contains("codex"));
        assert!(remove_model(text, "ghost").is_err());
    }

    #[test]
    fn ask_is_set_per_entry_not_per_kind() {
        let reg = Registry::parse(
            "[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\n\
             [[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\nask = true\n\
             [[model]]\nid = \"quiet\"\nkind = \"cli\"\ncmd = \"claude\"\nask = false\n",
        )
        .unwrap();
        assert!(reg.get("claude").unwrap().ask, "absent on a cli: allowed");
        assert!(
            reg.get("codex").unwrap().ask,
            "codex may be set the same way"
        );
        assert!(!reg.get("quiet").unwrap().ask, "false is respected");
        let err = Registry::parse(
            "[[model]]\nid = \"llama\"\nkind = \"openai\"\nbase_url = \"https://example.com/v1\"\nmodel = \"m\"\nask = true\n",
        )
        .unwrap_err();
        assert!(err.contains("take no `ask`"), "{err}");
    }

    #[test]
    fn queue_and_depth_are_configurable() {
        let reg = Registry::parse(
            "[talk]\nqueue_max = 5\nmax_depth = 2\n\n[[model]]\nid = \"claude\"\nkind = \"cli\"\ncmd = \"claude\"\n",
        )
        .unwrap();
        assert_eq!((reg.talk.queue_max, reg.talk.max_depth), (5, 2));
        let defaults = Registry::parse(DEFAULT_FILE).unwrap();
        assert_eq!((defaults.talk.queue_max, defaults.talk.max_depth), (100, 6));
    }

    #[test]
    fn the_default_file_is_valid() {
        let reg = Registry::parse(DEFAULT_FILE).unwrap();
        let ids: Vec<_> = reg.participants.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["claude", "codex"]);
        assert_eq!(reg.default(), Some("claude"));
        assert_eq!(reg.writer(), Some("claude"));
        assert!(reg.warnings.is_empty());
    }

    #[test]
    fn the_editor_is_a_command_line_from_the_file() {
        assert_eq!(Registry::parse(DEFAULT_FILE).unwrap().editor, ["nvim"]);
        let set = |line: &str| Registry::parse(&DEFAULT_FILE.replace("editor = \"nvim\"", line));
        assert_eq!(
            set("editor = \"code --wait 'my dir'\"").unwrap().editor,
            ["code", "--wait", "my dir"]
        );
        assert!(
            set("").unwrap().editor.is_empty(),
            "unset: no editor, nothing built in"
        );
        assert!(set("editor = \"\"").unwrap().editor.is_empty());
        let err = set("editor = \"nvim 'unclosed\"").unwrap_err();
        assert!(err.contains("editor"), "{err}");
    }

    #[test]
    fn agy_needs_its_repos_and_is_never_the_writer() {
        let file = |extra: &str| {
            format!(
                "[[model]]\nid = \"helium\"\nkind = \"cli\"\ncmd = \"agy\"\n\
                 model = \"gemini-helium-high\"\n{extra}\n"
            )
        };
        let repos = "repos = [\"github.com/NobodyOne04/nvim\"]";
        let reg = Registry::parse(&file(repos)).unwrap();
        let p = reg.get("helium").unwrap();
        assert_eq!(p.adapter, Adapter::Cli(cli::Kind::Agy));
        assert_eq!(
            p.repos,
            ["github.com/nobodyone04/nvim"],
            "compared lowercase"
        );
        assert!(!p.ask, "no `ask` tool");
        for (extra, why) in [
            ("", "agy needs `repos`"),
            ("repos = []", "agy needs `repos`"),
            ("repos = [\"nvim\"]", "agy needs `repos`"),
            ("repos = [\"github.com/a/*\"]", "agy needs `repos`"),
            (&format!("{repos}\nask = true"), "no `ask` tool"),
            (&format!("{repos}\nauto_review = true"), "codex only"),
            (&format!("{repos}\npermission_mode = \"plan\""), "read-only"),
        ] {
            let err = Registry::parse(&file(extra)).unwrap_err();
            assert!(err.contains(why), "{extra}: {err}");
        }
        let writer = format!("writer = \"helium\"\n{}", file(repos));
        assert!(
            Registry::parse(&writer)
                .unwrap_err()
                .contains("agy is read-only")
        );
        let claude = DEFAULT_FILE.replace("role = \"lead\"", repos);
        assert!(Registry::parse(&claude).unwrap_err().contains("agy only"));
    }

    #[test]
    fn auto_review_is_for_codex_only() {
        let codex = DEFAULT_FILE.replace(
            "role = \"reviewer\"",
            "role = \"reviewer\"\nauto_review = true",
        );
        assert!(
            Registry::parse(&codex)
                .unwrap()
                .get("codex")
                .unwrap()
                .auto_review
        );
        let claude = DEFAULT_FILE.replace("role = \"lead\"", "role = \"lead\"\nauto_review = true");
        assert!(Registry::parse(&claude).unwrap_err().contains("codex only"));
    }

    #[test]
    fn the_default_may_be_everyone() {
        let reg =
            Registry::parse(&DEFAULT_FILE.replace("default = \"claude\"", "default = \"all\""))
                .unwrap();
        assert_eq!(reg.default(), Some("all"));
        assert!(reg.warnings.is_empty());
        let none = DEFAULT_FILE
            .replace("default = \"claude\"", "default = \"all\"")
            .replace("enabled = true", "enabled = false");
        assert_eq!(Registry::parse(&none).unwrap().default(), None);
    }

    fn entry(extra: &str) -> String {
        format!("[[model]]\nid = \"x\"\n{extra}\n")
    }

    #[test]
    fn bad_entries_reject_the_whole_file() {
        let cases = [
            (entry("kind = \"cli\""), "need `cmd`"),
            (
                entry("kind = \"cli\"\ncmd = \"gemini\""),
                "claude, codex or agy",
            ),
            (
                entry("kind = \"openai\"\nbase_url = \"https://a\""),
                "need `model`",
            ),
            (
                entry(
                    "kind = \"openai\"\nbase_url = \"https://a\"\nmodel = \"m\"\nkey = \"sk-123\"",
                ),
                "never the key itself",
            ),
            (
                entry(
                    "kind = \"openai\"\nbase_url = \"http://example.com/v1\"\nmodel = \"m\"\nkey = \"env:K\"",
                ),
                "cleartext",
            ),
            (
                entry("kind = \"cli\"\ncmd = \"claude\"\npermission_mode = \"bypassPermissions\""),
                "never bypass",
            ),
            (
                entry("kind = \"cli\"\ncmd = \"codex\"\npermission_mode = \"danger-full-access\""),
                "never bypass",
            ),
            (
                entry(
                    "kind = \"openai\"\nbase_url = \"https://a\"\nmodel = \"m\"\ncmd = \"claude\"",
                ),
                "take no `cmd`",
            ),
            (
                entry("kind = \"cli\"\ncmd = \"claude\"\nbase_url = \"https://a\""),
                "take no `base_url`",
            ),
            (
                entry("kind = \"cli\"\ncmd = \"claude\"\ncolour = \"red\""),
                "unknown field",
            ),
            (
                "[[model]]\nid = \"all\"\nkind = \"cli\"\ncmd = \"claude\"\n".into(),
                "reserved",
            ),
            (
                "[[model]]\nid = \"Big\"\nkind = \"cli\"\ncmd = \"claude\"\n".into(),
                "lowercase",
            ),
            (
                format!(
                    "{}{}",
                    entry("kind = \"cli\"\ncmd = \"claude\""),
                    entry("kind = \"cli\"\ncmd = \"codex\"")
                ),
                "used twice",
            ),
            (
                format!(
                    "{}[talk]\nallow = {{ x = [\"ghost\"] }}\n",
                    entry("kind = \"cli\"\ncmd = \"claude\"")
                ),
                "no model `ghost`",
            ),
            ("default = \n".into(), "expected"),
        ];
        for (text, expected) in cases {
            let err = Registry::parse(&text).unwrap_err();
            assert!(err.contains(expected), "{text:?}: {err}");
        }
    }

    #[test]
    fn local_http_without_tls_is_fine() {
        for url in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:1234/v1",
            "http://[::1]:8080",
        ] {
            let text = entry(&format!(
                "kind = \"openai\"\nbase_url = \"{url}\"\nmodel = \"m\"\nkey = \"env:K\""
            ));
            assert!(Registry::parse(&text).is_ok(), "{url}");
        }
        for url in [
            "http://[2001:db8::1]/v1",
            "http://localhost.evil.com/v1",
            "http://localhost:1@evil.com/v1",
        ] {
            let text = entry(&format!(
                "kind = \"openai\"\nbase_url = \"{url}\"\nmodel = \"m\"\nkey = \"env:K\""
            ));
            assert!(Registry::parse(&text).is_err(), "{url} is not local");
        }
    }

    #[test]
    fn default_and_writer_fail_closed() {
        let text = "default = \"codex\"\nwriter = \"codex\"\n[[model]]\nid = \"codex\"\nkind = \"cli\"\ncmd = \"codex\"\nenabled = false\n";
        let reg = Registry::parse(text).unwrap();
        assert_eq!((reg.default(), reg.writer()), (None, None));
        assert_eq!(reg.warnings.len(), 2);
    }

    #[test]
    fn identity_follows_destination_not_id() {
        let a = Registry::parse(&entry("kind = \"cli\"\ncmd = \"claude\"")).unwrap();
        let b =
            Registry::parse(&entry("kind = \"cli\"\ncmd = \"claude\"\nrole = \"other\"")).unwrap();
        let c =
            Registry::parse(&entry("kind = \"cli\"\ncmd = \"claude\"\nmodel = \"m2\"")).unwrap();
        assert_eq!(a.participants[0].identity, b.participants[0].identity);
        assert_ne!(a.participants[0].identity, c.participants[0].identity);
        assert_eq!(fingerprint(""), "cbf29ce484222325", "FNV-1a offset basis");
    }

    #[test]
    fn urls_are_checked_before_any_key_goes_to_them() {
        assert!(check_url("http://localhost:11434/v1", true).is_ok());
        assert!(check_url("http://[::1]:8080/v1", true).is_ok());
        assert!(check_url("https://openrouter.ai/api/v1", true).is_ok());
        assert!(
            check_url("http://example.com/v1", false).is_ok(),
            "no key, no secret"
        );
        assert!(
            check_url("http://example.com/v1", true)
                .unwrap_err()
                .contains("cleartext")
        );
        assert!(check_url("ftp://example.com", false).is_err());
        assert!(
            check_url("https://user:pw@example.com/v1", false)
                .unwrap_err()
                .contains("user info")
        );
        // The URL parser reads extra slashes before the host as nothing: user info hides there too.
        assert!(
            check_url("https:///user:pw@example.com/v1", false)
                .unwrap_err()
                .contains("user info")
        );
        assert!(
            check_url("https://\t/user:pw@example.com/v1", false).is_err(),
            "a tab is dropped by the parser"
        );
        assert!(check_url("https://exa mple.com", false).is_err(), "parsed");
    }

    #[test]
    fn an_added_model_keeps_comments_and_validates() {
        let new = NewModel {
            id: "llama3-8b".into(),
            base_url: "http://localhost:11434/v1".into(),
            model: "llama3:8b".into(),
            key: None,
            context_window: Some(8192),
            instance: "T1".into(),
        };
        let text = add_model(DEFAULT_FILE, &new).unwrap();
        assert!(
            text.contains("# roundtable model registry"),
            "comments kept"
        );
        let reg = Registry::parse(&text).unwrap();
        let p = reg.get("llama3-8b").unwrap();
        assert_eq!(p.adapter, Adapter::OpenAi);
        assert_eq!(
            (p.model.as_deref(), p.context_window, p.enabled),
            (Some("llama3:8b"), Some(8192), true)
        );
        assert!(
            Registry::parse(&add_model(&text, &new).unwrap()).is_err(),
            "duplicate id"
        );
    }

    #[test]
    fn edits_keep_comments() {
        let text = set_enabled(DEFAULT_FILE, "codex", false).unwrap();
        let text = set_default(&text, "codex").unwrap();
        assert!(text.contains("# The only participant that may edit files"));
        let reg = Registry::parse(&text).unwrap();
        assert!(!reg.get("codex").unwrap().enabled);
        assert_eq!(
            reg.default(),
            None,
            "codex is disabled, so it can't be default"
        );
        assert!(set_enabled(DEFAULT_FILE, "ghost", true).is_err());
        let text = set_allow(DEFAULT_FILE, "codex", &["claude".into()]).unwrap();
        let reg = Registry::parse(&text).unwrap();
        assert_eq!(reg.talk.allow["codex"], ["claude"]);
        assert_eq!(reg.talk.allow["claude"], ["codex"], "others untouched");
        assert!(text.contains("# Model-to-model talk"), "comments kept");
        // ADR 0042: an old `max_turns = 0` keeps talk off until `/talk on` drops it.
        let old = DEFAULT_FILE.replace("[talk]\n", "[talk]\nmax_turns = 0\n");
        assert!(!Registry::parse(&old).unwrap().talk.enabled);
        let on = set_talk_enabled(&old, true).unwrap();
        assert!(!on.contains("max_turns"));
        assert!(Registry::parse(&on).unwrap().talk.enabled);
        let kept = DEFAULT_FILE.replace("[talk]\n", "[talk]\nmax_turns = 6\n");
        assert!(
            set_talk_enabled(&kept, true)
                .unwrap()
                .contains("max_turns = 6")
        );
    }
}

#[cfg(test)]
mod fold_tests {
    #[test]
    fn names_that_fold_alike_are_refused_naming_both() {
        let two = |a: &str, b: &str| {
            let entry = |id: &str, name: &str| {
                format!(
                    "[[model]]\nid = \"{id}\"\nkind = \"cli\"\ncmd = \"claude\"\nname = \"{name}\"\n"
                )
            };
            super::Registry::parse(&(entry("one", a) + &entry("two", b)))
        };
        for (a, b) in [("Straße", "STRASSE"), ("ΟΔΟΣ", "οδος"), ("Opus", "OPUS")] {
            let why = two(a, b).unwrap_err().to_string();
            assert!(
                [a, b, "`one`", "`two`"]
                    .iter()
                    .all(|part| why.contains(part)),
                "{why}"
            );
        }
        assert!(two("Straße", "Strasbourg").is_ok());
    }

    #[test]
    fn folds_case_sigma_and_sharp_s() {
        assert_eq!(super::fold("ΟΣ"), super::fold("ος"));
        assert_eq!(super::fold("Straße"), "strasse");
    }
}
