//! The CLI agents roundtable runs (ADR 0004): their ids and binaries. The commands and
//! their output parsing live in `adapters::agent`.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Claude,
    Codex,
    /// The Antigravity CLI: only ever read-only (ADR 0045).
    Agy,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Claude, Kind::Codex, Kind::Agy];

    /// The id used in `@mentions` and the transcript.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
            Kind::Agy => "agy",
        }
    }

    pub fn from_id(id: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.id() == id)
    }

    /// The CLI binary.
    pub fn cmd(self) -> &'static str {
        self.id()
    }

    /// The versions whose JSON output is recorded as a turn in `tests/fixtures/` (ADR 0004).
    /// The README lists the same ones; a test keeps the three together.
    pub fn tested_versions(self) -> &'static [&'static str] {
        match self {
            Kind::Claude => &["2.1.331", "2.1.332"],
            Kind::Codex => &["0.171.0"],
            Kind::Agy => &["1.6.6"],
        }
    }

    /// What a passed preflight says about `version` (the CLI's `--version` line): only that
    /// the CLI is there. Nothing checks its login or runs its model.
    pub fn found(self, version: &str) -> String {
        let found = format!("CLI found ({version}), login and model not checked");
        let tested = self.tested_versions();
        if version
            .split_whitespace()
            .any(|word| tested.contains(&word))
        {
            return found;
        }
        format!(
            "{found}; warning: untested version (tested: {})",
            tested.join(", ")
        )
    }

    /// Variables the CLI itself may log in with: kept even when a model's `env:` key names
    /// one (SEC-001), since the CLI needs it and already holds it.
    /// shortcut: a fixed list; a provider configured another way (a custom `env_key`) is not
    /// known here, so name such a key with `keyring:` instead.
    pub fn own_env(self) -> &'static [&'static str] {
        match self {
            // Its own API, and Bedrock's (bearer token or AWS credentials).
            Kind::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "AWS_BEARER_TOKEN_BEDROCK",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
            ],
            Kind::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            Kind::Agy => &[],
        }
    }
}

/// Repository overrides (an index, an object store, config) that would point git at another
/// repository's state: `git rev-parse --local-env-vars`, plus config injection. Cleared for
/// every git call here and for the CLI that runs in a mirror.
pub const REPO_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];
