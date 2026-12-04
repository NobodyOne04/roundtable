//! The CLI agents roundtable runs (ADR 0004): their ids and binaries. The commands and
//! their output parsing live in `adapters::agent`.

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
