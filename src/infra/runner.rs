//! The event loop and its effects (ADR 0002): `prepare` builds the app and the runtime, `run`
//! owns them until quit. Transcript files: ADR 0010. CLI agents: ADR 0004. Layout: ADR 0037.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event as TermEvent, EventStream,
};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::adapters::mcp::{self, AskAnswer};
use crate::adapters::ui::{self, utc_offset_at};
use crate::agent::{self, AskBridge, Outcome, PEvent, Turn};
use crate::app::{
    self as app, App, At, Checks, EditLock, Effect, Event, FileEdit, Link, TestTarget, WIDE,
};
use crate::domain::turn::TaskKey;
use crate::openai;
use crate::registry::{self, Adapter, Registry};
use crate::transcript::{self, NewEvent, Store, Thread};
use crate::worktree;
use crate::writer_lock::{
    self, Checkout, CheckoutLock, Cleared, MarkerState, Refusal, WriterGuard,
};
use notify_debouncer_mini::notify::RecursiveMode;
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, new_debouncer};

mod effects;

/// Bounded so a flood of events slows its senders instead of growing memory (ADR 0002).
const CHANNEL_CAPACITY: usize = 1024;
/// ~30 fps redraw cap.
const TICK: Duration = Duration::from_millis(33);
/// How long quitting waits for cancelled turns to stop and be recorded.
const QUIT_GRACE: Duration = Duration::from_secs(5);

/// The app and its runtime between `prepare` and `run`. Its fields are private, so `App` is not
/// part of the library's public surface and the compiler reports its unused members.
pub struct Prepared {
    app: App,
    runtime: Runtime,
}

/// Everything before the terminal is taken over: the data lock, logging, the checkout and its
/// writer lock, the registry and the app's first notes. `main.rs` owns the terminal (ADR 0037).
pub fn prepare(outside_repo: bool) -> Result<Prepared> {
    let root = data_root()?;
    init_logging(&root)?;
    // Before the terminal is taken over, so "already running" prints plainly.
    let store = Store::open(&root)?;
    // `/log` files left by a crash (ADR 0024): only this data folder's own, and only now
    // that its instance lock is held, so no running roundtable still has one open.
    for file in log_files(&root) {
        let _ = fs::remove_file(file);
    }
    let cwd = std::env::current_dir().context("reading the current directory")?;
    // Canonical: mirror paths, their records, session keys and a plain folder's lock are
    // built from it, and the same folder reached through another link must give the same
    // ones (ADR 0016, 0044).
    let data_root = root.canonicalize().unwrap_or_else(|_| root.clone());

    let models_path = config_root()?.join("models.toml");
    // The writer lock lives in the checkout (ADR 0012), or in the data folder for a plain
    // folder (ADR 0044); a git problem locks edits.
    let resolved = writer_lock::resolve(&cwd, &data_root);
    let checkout_error = resolved.as_ref().err().cloned();
    let in_git = matches!(resolved, Ok(Checkout::Git { .. }));
    let plain = matches!(resolved, Ok(Checkout::Folder { .. }));
    let (checkout, lock, edit_lock, quiet_lock) = match resolved {
        Ok(Checkout::Git { root, lock } | Checkout::Folder { root, lock }) => {
            let (crashed, quiet_lock) = next_crash(&cwd, &data_root, &lock);
            (root, Some(lock), crashed, quiet_lock)
        }
        Err(why) => (cwd.clone(), None, Some(EditLock::Unknown(why)), None),
    };
    let launch_sub = cwd.canonicalize().ok().and_then(|cwd| {
        let base = checkout.canonicalize().ok()?;
        cwd.strip_prefix(base).ok().map(Path::to_path_buf)
    });
    let mut runtime = Runtime {
        store,
        thread: None,
        keys: HashMap::new(),
        viewing: None,
        approvals: HashMap::new(),
        sessions: BTreeMap::new(),
        turn_cwd: HashMap::new(),
        checkout_error,
        cleaning: HashSet::new(),
        syncs: Arc::new(()),
        launch_sub,
        turns: HashMap::new(),
        checkout,
        lock,
        quiet_lock,
        in_git,
        writers: HashMap::new(),
        data_root,
        secrets: vec![],
        env_keys: Arc::default(),
        ask_socket: ask_socket_path(&root)?,
        ask_tokens: HashMap::new(),
        ask_files: HashMap::new(),
        pending_asks: HashMap::new(),
        next_ask: 1,
        redactors: HashMap::new(),
        threads_changed: true,
        cwd,
        outside_repo,
        models_path,
        models_hash: None,
        models_refused: false,
        checked: HashMap::new(),
    };
    let (registry, checks, load_error) = match runtime.load_registry() {
        Ok((registry, checks)) => (registry, checks, None),
        // Not applied at all (ADR 0011): start empty and say why; fixing the file applies it.
        Err(why) => (Registry::empty(), Checks::new(), Some(why)),
    };
    let mut app = App::new(registry, checks.clone());
    // Removed models' identities, from every thread (ADR 0032).
    match read_removed(&root) {
        Ok(identities) => app.load_removed(identities),
        Err(why) => app.removed_unreadable(why),
    }
    // A mirror left without its entry is a removal that did not finish (ADR 0032). With no
    // readable registry every mirror would look like one.
    if load_error.is_none() {
        app.reserve(worktree::ids(&runtime.data_root, &runtime.checkout));
    }
    // The last known plan limits (ADR 0014); a missing or unreadable file just means none.
    if let Ok(bytes) = fs::read(root.join("limits.json"))
        && let Ok(limits) = serde_json::from_slice(&bytes)
    {
        app.limits = limits;
    }
    for (id, check) in &checks {
        tracing::info!(id, ?check, "preflight");
        match check {
            Ok(version) => app.note(format!("{id}: {version}"), false),
            Err(why) => app.note(format!("{id}: unavailable: {why}"), true),
        }
    }
    if plain {
        app.note(
            "not a git checkout: the writer may edit here; a roundtable inside a repo below \
             won't see it (ADR 0044)"
                .into(),
            false,
        );
    }
    if let Some(edit_lock) = edit_lock {
        app.lock_edits(edit_lock);
    }
    if let Some(why) = load_error {
        app.note(
            format!("{} not applied: {why}", runtime.models_path.display()),
            true,
        );
    }

    Ok(Prepared { app, runtime })
}

/// A blank `models.toml` parses as a table with no models, but is what a save caught halfway
/// looks like, and dropping every entry can't be undone (ADR 0029). Comments alone count as
/// an edit.
fn not_blank(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("models.toml is blank: restore it, or keep a comment line in it".into());
    }
    Ok(())
}

/// The denylist in `removed.json`; no file means nothing was removed yet.
fn read_removed(root: &Path) -> Result<std::collections::BTreeSet<String>, String> {
    match fs::read(root.join("removed.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        // A link to a missing file is not "nothing removed yet".
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                && fs::symlink_metadata(root.join("removed.json")).is_err() =>
        {
            Ok(Default::default())
        }
        Err(err) => Err(err.to_string()),
    }
}

/// Hands the terminal to another program: what `ratatui::init` and bracketed paste set up,
/// undone.
fn leave_screen() -> Result<()> {
    crossterm::execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    )?;
    crossterm::terminal::disable_raw_mode()?;
    Ok(())
}

/// Takes the terminal back after `leave_screen`.
fn enter_screen() -> Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::EnterAlternateScreen,
        EnableBracketedPaste
    )?;
    Ok(())
}

/// While held, roundtable ignores SIGINT and SIGQUIT, as `system(3)` does: out of raw mode
/// Ctrl-C reaches the whole foreground group, and an interrupt meant for the editor (e.g.
/// `code --wait`) must not kill roundtable. Held from before leaving the screen until after
/// taking it back, so no moment of the hand-over is exposed.
struct InterruptGuard {
    int: libc::sighandler_t,
    quit: libc::sighandler_t,
}

impl InterruptGuard {
    fn hold() -> Self {
        // SAFETY: `signal` only swaps dispositions; `Drop` puts the old ones back.
        unsafe {
            InterruptGuard {
                int: libc::signal(libc::SIGINT, libc::SIG_IGN),
                quit: libc::signal(libc::SIGQUIT, libc::SIG_IGN),
            }
        }
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        // SAFETY: as in `hold`.
        unsafe {
            libc::signal(libc::SIGINT, self.int);
            libc::signal(libc::SIGQUIT, self.quit);
        }
    }
}

/// Runs `/log`'s editor on `file` and waits (ADR 0024). `Err` says why it failed. Call it
/// with an `InterruptGuard` held.
fn run_editor(editor: &[String], file: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let (program, args) = editor.split_first().ok_or("no editor set")?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).arg(file);
    // The caller ignores interrupts (`InterruptGuard`); the editor gets the defaults back.
    // SAFETY: between fork and exec `signal` is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            Ok(())
        });
    }
    match cmd.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("/log: editor `{program}` exited with {status}")),
        Err(err) => Err(format!("/log: editor `{program}`: {err}")),
    }
}

/// The owner-only folder in the system temp dir that holds `/log` files of the data folder
/// `root` (ADR 0024): one per data folder, so instances never touch each other's files.
fn log_dir(root: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    // The data folder itself, as the instance lock sees it (device and inode), so any
    // spelling of its path (a symlink, `XDG_DATA_HOME`) names the same log folder. A path
    // that doesn't exist yet falls back to its raw bytes (`display()` would be lossy).
    let key = match fs::metadata(root) {
        Ok(meta) => format!("dev{}ino{}", meta.dev(), meta.ino()),
        Err(_) => root
            .as_os_str()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    };
    let id = crate::registry::fingerprint(&key);
    std::env::temp_dir().join(format!("roundtable-log-{id}"))
}

/// The `/log` files of data folder `root`; none unless the folder is verified ours.
fn log_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    let dir = log_dir(root);
    let ours = transcript::owned_private_dir(&dir).is_ok();
    ours.then(|| fs::read_dir(dir))
        .into_iter()
        .flatten()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        // Only names roundtable makes, `<ULID>.md`: a copy the owner saved there stays.
        .filter(|path| {
            path.extension().is_some_and(|e| e == "md")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.len() == 26 && ulid::Ulid::from_string(s).is_ok())
        })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// What the loop owns besides `App`: handles that do I/O.
pub(crate) struct Runtime {
    store: Store,
    /// Opened on the first message, so starting and quitting leaves no empty thread.
    thread: Option<Thread>,
    /// Per running writer turn: where its approval answers go (ADR 0018).
    approvals: HashMap<String, mpsc::UnboundedSender<String>>,
    /// A thread resumed from another checkout: shown and readable (`/log`), never written.
    viewing: Option<Thread>,
    /// `App`'s `Link` keys to the `seq` they were written at, for the open thread only.
    keys: HashMap<u64, u64>,
    /// Native sessions by `id/identity/cwd`, so a new destination, or a move between the
    /// checkout and a mirror (ADR 0016), never resumes a session made elsewhere.
    sessions: BTreeMap<String, String>,
    /// The folder each running turn runs in, for keying the session it reports.
    turn_cwd: HashMap<String, PathBuf>,
    /// Why the checkout couldn't be named, if git failed: then no agent gets a mirror and
    /// non-writer turns fail rather than run in the checkout (ADR 0016).
    checkout_error: Option<String>,
    /// Mirrors `/worktrees clean` is removing: their agents' turns wait for it to finish.
    cleaning: HashSet<String>,
    /// One clone per running mirror sync or removal: quitting waits for them (ADR 0016).
    syncs: Arc<()>,
    /// Where roundtable was started, relative to the checkout root, fixed at startup: the
    /// same folder in each mirror. `None` if it can't be placed (then no mirrors).
    launch_sub: Option<PathBuf>,
    turns: HashMap<TaskKey, CancellationToken>,
    cwd: PathBuf,
    /// The git checkout root around `cwd` (or `cwd` outside git), recorded in each thread.
    checkout: PathBuf,
    /// The checkout's writer lock (ADR 0012); `None` outside git or when git failed, and
    /// then the app keeps edits locked.
    lock: Option<CheckoutLock>,
    /// The lock whose crash marker `/quiet` clears when it isn't `lock`'s: a plain folder's
    /// writer above or before `git init` (ADR 0044).
    quiet_lock: Option<CheckoutLock>,
    /// The checkout is a git one: read-only agents get mirrors only then (ADR 0016, 0044).
    in_git: bool,
    /// The running writable turn's lock and marker, by participant id.
    writers: HashMap<String, WriterGuard>,
    data_root: PathBuf,
    /// Resolved API keys with their references, redacted from everything shown or written
    /// (ADR 0010). Values only ever live in memory.
    secrets: Vec<(String, String)>,
    /// Variables named by `env:` key references, kept out of every read-only CLI turn
    /// (SEC-001). Shared, so a turn reads the list as it is when its CLI starts.
    env_keys: Arc<std::sync::RwLock<Vec<String>>>,
    /// `ask` (ADR 0007): the socket `roundtable mcp` connects to, the one-time token of each
    /// running turn that may ask (token -> caller), and the connections waiting for answers.
    ask_socket: PathBuf,
    ask_tokens: HashMap<String, String>,
    /// Per caller: its turn's MCP config file, deleted when the turn ends.
    ask_files: HashMap<String, PathBuf>,
    pending_asks: HashMap<u64, crate::app::Responder>,
    next_ask: u64,
    /// The threads list changed (a thread was created or resumed): resend it to the pane.
    threads_changed: bool,
    /// Per participant: streamed text held back while it could still be part of a key.
    redactors: HashMap<String, transcript::StreamRedactor>,
    outside_repo: bool,
    models_path: PathBuf,
    /// Fingerprint of the `models.toml` text last applied or written, so own writes and
    /// unrelated changes in the folder are not reloaded.
    models_hash: Option<String>,
    /// The app refused that text: read again once a mirror cleanup frees an id.
    models_refused: bool,
    /// Preflight per CLI command, so a reload doesn't rerun it for known commands.
    checked: HashMap<String, Result<String, String>>,
}

impl Runtime {
    // shortcut: appends run on the loop task, not a writer task with acks (ADR 0010);
    // fine while writes are small, move them off the loop when fsync latency shows.
    fn record(&mut self, mut event: NewEvent, durable: bool, link: Link) -> Result<()> {
        transcript::redact(&mut event.payload, &self.secrets);
        if self.thread.is_none() {
            self.keys.clear();
        }
        let thread = match &mut self.thread {
            Some(thread) => thread,
            // Only a message opens a thread; registry notes before it go to the log only.
            None if event.kind == transcript::Kind::Status
                || event.payload.get("removed").is_some() =>
            {
                tracing::info!(payload = %event.payload, "registry change before any thread");
                return Ok(());
            }
            None => {
                let title: String = event.payload["text"]
                    .as_str()
                    .unwrap_or("untitled")
                    .chars()
                    .take(60)
                    .collect();
                let thread = self.store.create_thread(&title, &self.checkout)?;
                self.threads_changed = true;
                tracing::info!(thread = %thread.meta.id, "thread opened");
                self.viewing = None;
                self.thread.insert(thread)
            }
        };
        let resolve = |key| (key != 0).then(|| self.keys.get(&key).copied()).flatten();
        event.turn = resolve(link.turn);
        event.parent = resolve(link.parent);
        let seq = thread.append(event, durable)?;
        if link.key != 0 {
            self.keys.insert(link.key, seq);
        }
        Ok(())
    }

    /// Mirror syncs and removals must end before the instance lock goes, or the next
    /// roundtable could work on the same mirror (ADR 0016); a cancelled sync ends promptly.
    async fn mirror_work_done(&self) {
        while Arc::strong_count(&self.syncs) > 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn save_session(&mut self, id: &str, identity: &str, session: String) -> Result<()> {
        let cwd = self.turn_cwd.get(id).unwrap_or(&self.cwd);
        self.sessions
            .insert(session_key(id, identity, cwd), session);
        if let Some(thread) = &self.thread {
            // Over what the file has: after a `/resume` that restored none (`removed.json`
            // unreadable), the others are still there once it is fixed.
            let mut all = thread.load_sessions();
            all.extend(self.sessions.clone());
            thread.save_sessions(&all)?;
        }
        Ok(())
    }

    /// Reads `models.toml`, writing the default file first if there is none.
    fn load_registry(&mut self) -> Result<(Registry, Checks), String> {
        let text = match fs::read_to_string(&self.models_path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                transcript::write_atomic(&self.models_path, registry::DEFAULT_FILE.as_bytes())
                    .map_err(|e| format!("writing the default file: {e}"))?;
                registry::DEFAULT_FILE.to_string()
            }
            Err(err) => return Err(err.to_string()),
        };
        self.models_hash = Some(registry::fingerprint(&text));
        not_blank(&text)?;
        let registry = Registry::parse(&text)?;
        self.track_env_keys(&registry);
        let checks = self.checks(&registry);
        Ok((registry, checks))
    }

    /// `None` when the file is unchanged since the last read or write.
    fn reload_registry(&mut self, app: &App) -> Option<Result<(Registry, Checks), String>> {
        let text = match fs::read_to_string(&self.models_path) {
            Ok(text) => text,
            Err(err) => return Some(Err(format!("reading models.toml: {err}"))),
        };
        let hash = registry::fingerprint(&text);
        if self.models_hash.as_ref() == Some(&hash) {
            return None;
        }
        self.models_hash = Some(hash);
        self.models_refused = false;
        if let Err(why) = not_blank(&text) {
            return Some(Err(why));
        }
        Some(Registry::parse(&text).and_then(|registry| {
            self.track_env_keys(&registry);
            // Before the preflights: a refused file must not run its commands.
            if let Err(why) = app.check_reload(&registry) {
                self.models_refused = true;
                return Err(why);
            }
            let checks = self.checks(&registry);
            Ok((registry, checks))
        }))
    }

    // shortcut: preflight runs on the loop; only new commands are checked, each in ~100 ms.
    fn checks(&mut self, registry: &Registry) -> Checks {
        let mut checks = Checks::new();
        for p in &registry.participants {
            let (Adapter::Cli(kind), Some(cmd)) = (p.adapter, &p.cmd) else {
                continue;
            };
            let result = self
                .checked
                .entry(cmd.clone())
                .or_insert_with(|| agent::preflight(kind, cmd, &self.cwd, self.outside_repo))
                .clone()
                .and_then(|version| {
                    if kind == agent::Kind::Agy {
                        agent::agy::repo_allowed(&self.cwd, &p.repos)?;
                    }
                    Ok(version)
                });
            checks.insert(p.id.clone(), result);
        }
        checks
    }

    /// Writes a command's change into `models.toml`, keeping comments (ADR 0011).
    fn edit_registry(&mut self, app: &App, edit: &FileEdit) -> Result<String, String> {
        let text = fs::read_to_string(&self.models_path).map_err(|e| e.to_string())?;
        // Writing into it would make a file that drops every entry.
        not_blank(&text)?;
        let text = match edit {
            FileEdit::Enabled { id, enabled } => registry::set_enabled(&text, id, *enabled),
            FileEdit::Default(id) => registry::set_default(&text, id),
            FileEdit::AddCli(new) => {
                return registry::add_cli(&text, new)
                    .and_then(|text| self.write_models(app, text))
                    .map_err(|e| format!("{} not added, nothing written: {e}", new.id));
            }
            FileEdit::Remove(id) => {
                return registry::remove_model(&text, id)
                    .and_then(|text| self.write_models(app, text))
                    .map_err(|e| format!("{id} not removed, nothing written: {e}"));
            }
            FileEdit::Tokens(tokens) => {
                return registry::set_instances(&text, tokens)
                    .and_then(|text| self.write_models(app, text))
                    .map_err(|e| format!("no new `instance` token written, nothing changed: {e}"));
            }
            FileEdit::Talk(on) => registry::set_talk_enabled(&text, *on),
            FileEdit::Allow { from, targets } => registry::set_allow(&text, from, targets),
            FileEdit::Add(new) => {
                return registry::add_model(&text, new)
                    .and_then(|text| self.write_models(app, text))
                    .map_err(|e| format!("{} not added, nothing written: {e}", new.id));
            }
        }
        .map_err(|e| format!("{e} (fix models.toml; the change applies in this session only)"))?;
        self.write_models(app, text)
            .map_err(|e| format!("nothing written, the change applies in this session only: {e}"))
    }

    /// Writes `models.toml` and remembers its fingerprint, so the watcher skips our write.
    fn write_models(&mut self, app: &App, text: String) -> Result<String, String> {
        // Every edit is validated whole, as a reload is (ADR 0011, 0022).
        let registry = Registry::parse(&text)?;
        app.check_reload(&registry)?;
        // The file a symlink names, not the link: the rename would replace it.
        let path = fs::canonicalize(&self.models_path).map_err(|e| e.to_string())?;
        let removed = app.removed_with(&registry);
        let removes = removed != *app.removed_so_far();
        if removes {
            self.save_json("removed.json", &removed)
                .map_err(|e| format!("removed.json not saved: {e}"))?;
        }
        if let Err(err) = transcript::write_atomic(&path, text.as_bytes()) {
            if removes && let Err(undo) = self.save_json("removed.json", app.removed_so_far()) {
                return Err(format!(
                    "{err}; removed.json still lists the model ({undo}), so after a restart it \
                     starts fresh"
                ));
            }
            return Err(err.to_string());
        }
        self.models_hash = Some(registry::fingerprint(&text));
        self.track_env_keys(&registry);
        Ok(text)
    }

    /// SEC-001: the variables `env:` keys name are kept out of CLI turns (only ever added, so
    /// a key once named stays hidden this session), and their values join the redaction list
    /// now, not at that model's first request. Reading the environment never blocks, unlike
    /// the keychain, so `keyring:` keys stay resolved per request.
    fn track_env_keys(&mut self, registry: &Registry) {
        self.track_env_keys_with(registry, openai::resolve_key);
    }

    /// `track_env_keys` with the lookup given, so tests needn't touch the process environment.
    fn track_env_keys_with(
        &mut self,
        registry: &Registry,
        resolve: impl Fn(&str) -> Result<String, String>,
    ) {
        for reference in registry.env_keys() {
            if let Ok(value) = resolve(&reference) {
                self.add_secret(value, reference.clone());
            }
            let Some(var) = reference.strip_prefix("env:") else {
                continue;
            };
            // A poisoned lock still holds a whole list: nothing panics while writing it.
            let mut keys = self
                .env_keys
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !keys.iter().any(|v| v == var) {
                keys.push(var.to_string());
            }
        }
    }

    /// Takes the checkout lock and writes the crash marker for a writable turn of `id`,
    /// before its delivery is recorded (ADR 0012).
    fn begin_writer(&mut self, id: &str) -> Result<(), Refusal> {
        let lock = self
            .lock
            .as_ref()
            .ok_or_else(|| Refusal::Failed("this checkout has no writer lock".into()))?;
        // The folder may have become a different checkout since start (say, a nested
        // `git init`): never lock one checkout while editing another.
        match writer_lock::resolve(&self.cwd, &self.data_root) {
            Ok(Checkout::Git { lock: now, .. } | Checkout::Folder { lock: now, .. })
                if now == *lock => {}
            _ => {
                return Err(Refusal::Failed(
                    "the checkout changed since roundtable started; restart it".into(),
                ));
            }
        }
        let thread = self
            .thread
            .as_ref()
            .map(|t| t.meta.id.as_str())
            .unwrap_or("");
        let guard = lock.begin(&writer_lock::marker_for(thread, &self.data_root))?;
        self.writers.insert(id.into(), guard);
        Ok(())
    }

    /// The writable turn of `id` is over (or never started): clear its marker, release the
    /// lock. A failure leaves the marker, so later edits stay refused (fail closed).
    fn end_writer(&mut self, id: &str) -> Result<()> {
        if let Some(guard) = self.writers.remove(id) {
            guard.finish().context("removing the writer marker")?;
        }
        Ok(())
    }

    /// `/quiet`: removes exactly the crash marker the user confirmed, durably (ADR 0012).
    fn confirm_quiet(&mut self, confirmed: &str, local: &mut VecDeque<Event>) -> Event {
        let Some(lock) = self.quiet_lock.as_ref().or(self.lock.as_ref()) else {
            return Event::QuietDone(Err("this checkout has no writer lock".into()));
        };
        match lock.clear(confirmed) {
            Ok(Cleared::Removed(marker)) => {
                // Another unfinished writer may cover this folder too: show it next.
                let next = self.lock.as_ref().map_or((None, None), |own| {
                    next_crash(&self.cwd, &self.data_root, own)
                });
                self.quiet_lock = next.1;
                tracing::info!(?marker, "crash marker removed after /quiet");
                // History: close the crashed turn in its own thread when it is in this data
                // folder (through the live handle if it is the open thread, so sequence
                // numbers stay unique); otherwise note the recovery in the current thread.
                let active = self.thread.as_ref().map(|t| t.meta.id.clone());
                let result = match &marker {
                    Some(m)
                        if m.data_root == self.data_root && active.as_ref() == Some(&m.thread) =>
                    {
                        self.record(transcript::settle_event(), true, Link::default())
                    }
                    Some(m) if m.data_root == self.data_root && !m.thread.is_empty() => self
                        .store
                        .settle_writer(&m.thread)
                        .map_err(anyhow::Error::from),
                    _ => {
                        let note = serde_json::json!({
                            "recovered": "crash marker cleared by /quiet",
                            "marker": marker,
                        });
                        self.record(
                            NewEvent {
                                turn: None,
                                parent: None,
                                from: transcript::Party {
                                    id: "user".into(),
                                    identity: None,
                                },
                                to: vec![],
                                kind: transcript::Kind::Status,
                                payload: note,
                                tokens_in: None,
                                tokens_out: None,
                            },
                            true,
                            Link::default(),
                        )
                    }
                };
                if let Err(err) = result {
                    tracing::warn!(%err, "recording the recovery after /quiet failed");
                }
                // Still locked by the next marker: show it, never "edits unlocked".
                next.0.map_or(Event::QuietDone(Ok(())), Event::LockEdits)
            }
            Ok(Cleared::Changed(state)) => {
                local.push_back(Event::LockEdits(marker_lock(state)));
                Event::QuietDone(Err(
                    "the marker changed since it was shown; check the new one, then /quiet".into(),
                ))
            }
            Ok(Cleared::Busy) => Event::QuietDone(Err(
                "a writer is running right now in another roundtable".into(),
            )),
            Err(err) => Event::QuietDone(Err(format!("removing the marker: {err}"))),
        }
    }

    /// See `Event::Agent` in the loop. Held-back text is released before `Done`, so a turn
    /// that ends early still shows and records what it said.
    /// A resolved key joins the redaction list (`Event::KeyResolved`), longest first: a key
    /// that starts another must not be replaced inside it, or the longer one would no longer
    /// match and its rest would show.
    fn add_secret(&mut self, value: String, reference: String) {
        if !self.secrets.iter().any(|(v, _)| *v == value) {
            self.secrets.push((value, reference));
            self.secrets
                .sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        }
    }

    fn redact_output(
        &mut self,
        id: &str,
        output: PEvent,
        local: &mut VecDeque<Event>,
    ) -> Option<PEvent> {
        let secrets = &self.secrets;
        let clean = |text: String| redact_text(text, secrets);
        let redactor = self.redactors.entry(id.to_string()).or_default();
        match output {
            PEvent::TextDelta(text) => {
                let shown = redactor.push(&text, secrets);
                (!shown.is_empty()).then_some(PEvent::TextDelta(shown))
            }
            PEvent::Message(text) => Some(PEvent::Message(clean(text))),
            // Whole: the app tells a model failure from its wording, then clips what it shows.
            PEvent::Error(text) => Some(PEvent::Error(clean_error(text, false, secrets))),
            PEvent::Failed(text) => Some(PEvent::Failed(clean_error(text, false, secrets))),
            PEvent::Stderr { text, front_cut } => Some(PEvent::Stderr {
                text: clean_error(text, front_cut, secrets),
                front_cut,
            }),
            // Whole after redaction: the expanded line shows it; the collapsed one shows the first line.
            PEvent::Tool(text) => Some(PEvent::Tool(clean(text))),
            // What the card shows is cleaned; the input goes back to Claude as it came.
            PEvent::Approval(mut request) => {
                request.summary = agent::card_text(&clean(request.summary));
                // A rule holding a key would show the key on "allow in this thread": no rule
                // then, so the card offers no such option.
                request.rule = request.rule.filter(|rule| clean(rule.clone()) == *rule);
                Some(PEvent::Approval(request))
            }
            // Not shown: it tells the redactor a held piece at the end may be released.
            PEvent::Stopped => {
                redactor.stopped();
                None
            }
            PEvent::Done(outcome) => {
                // A failed reply's held-back tail may be the start of a key: dropped, not shown.
                // Drained on every path: the redactor is reused by this participant's next turn.
                // Only a complete reply shows its held tail; any other end drops it, since it
                // may be the start of a key.
                let flushed = redactor.flush(secrets);
                let rest = if outcome == Outcome::Complete {
                    flushed
                } else {
                    String::new()
                };
                if rest.is_empty() {
                    Some(PEvent::Done(outcome))
                } else {
                    local.push_front(Event::Agent(id.to_string(), PEvent::Done(outcome)));
                    Some(PEvent::TextDelta(rest))
                }
            }
            other => Some(other),
        }
    }

    /// A one-time token for `id`'s turn and its MCP config, written owner-only so the token
    /// stays off command lines (ADR 0007).
    fn ask_bridge(&mut self, id: &str) -> Result<AskBridge> {
        let token = ulid::Ulid::generate().to_string();
        let dir = self.data_root.join("mcp");
        transcript::private_dir(&dir)?;
        // The file name is not the token.
        let config_file = dir.join(format!("{}.json", ulid::Ulid::generate()));
        let bridge = AskBridge {
            exe: std::env::current_exe().unwrap_or_else(|_| "roundtable".into()),
            socket: self.ask_socket.clone(),
            caller: id.to_string(),
            token: token.clone(),
            config_file,
        };
        transcript::write_atomic(&bridge.config_file, bridge.claude_config().as_bytes())?;
        self.ask_tokens.insert(token, id.to_string());
        self.ask_files
            .insert(id.to_string(), bridge.config_file.clone());
        Ok(bridge)
    }

    /// `/resume`: without a choice, the recent threads, numbered; with one (a number from that
    /// list or an id prefix), the thread opened for further messages.
    fn resume(&mut self, which: Option<&str>) -> Event {
        let threads = match self.store.list_threads() {
            Ok(threads) => threads,
            Err(err) => return Event::Notice(format!("listing threads: {err}")),
        };
        let Some(which) = which else {
            let rows: Vec<_> = threads.into_iter().take(20).map(|m| self.row(m)).collect();
            return Event::Report(app::threads_report(&rows));
        };
        let Some(meta) = pick_thread(&threads, which) else {
            return Event::Notice(format!("no thread {which}; /resume lists them"));
        };
        let thread = match self.store.open_thread(&meta.id) {
            Ok(thread) => thread,
            Err(err) => return Event::Notice(format!("opening the thread: {err}")),
        };
        let events = match thread.events() {
            Ok(events) => events,
            Err(err) => return Event::Notice(format!("reading the thread: {err}")),
        };
        let sessions = thread.load_sessions();
        let elsewhere = (meta.checkout != self.checkout).then(|| meta.checkout.clone());
        self.sessions = sessions.clone();
        // Further messages go into this thread (ADR 0010); nothing is sent into one from
        // another checkout, so it is not opened for writing then.
        if elsewhere.is_none() {
            self.thread = Some(thread);
            self.viewing = None;
        } else {
            self.thread = None;
            self.viewing = Some(thread);
        }
        self.keys.clear();
        Event::Resumed {
            title: meta.title.clone(),
            events,
            sessions,
            elsewhere,
        }
    }

    /// The threads pane's rows, newest first.
    fn thread_rows(&self) -> Vec<crate::app::ThreadRow> {
        self.store
            .list_threads()
            .unwrap_or_default()
            .into_iter()
            .take(50)
            .map(|m| self.row(m))
            .collect()
    }

    fn row(&self, m: transcript::Meta) -> crate::app::ThreadRow {
        crate::app::ThreadRow {
            elsewhere: m.checkout != self.checkout,
            day: transcript::day_of(m.created_at),
            id: m.id,
            title: m.title,
        }
    }

    /// `/log` (ADR 0024): the open thread as Markdown in a new owner-only temp file;
    /// `None` when there is no message to log yet.
    fn write_log(&self) -> Result<Option<PathBuf>> {
        let Some(thread) = self.thread.as_ref().or(self.viewing.as_ref()) else {
            return Ok(None);
        };
        let events = thread.events()?;
        if !events.iter().any(|e| e.kind == transcript::Kind::Msg) {
            return Ok(None);
        }
        let text = crate::log::render(&thread.meta.title, &events, utc_offset_at);
        let dir = log_dir(&self.data_root);
        transcript::owned_private_dir(&dir).with_context(|| format!("using {}", dir.display()))?;
        let path = dir.join(format!("{}.md", ulid::Ulid::generate()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        Ok(Some(path))
    }

    /// `/usage <scope>`: tokens and cost per model from `usage.json` (ADR 0010).
    fn usage_totals(&self, scope: &str) -> Result<BTreeMap<String, transcript::Tally>, String> {
        match scope {
            "thread" => match &self.thread {
                Some(thread) => {
                    let mut total = BTreeMap::<String, transcript::Tally>::new();
                    for by in thread.usage().values() {
                        for (id, tally) in by {
                            total.entry(id.clone()).or_default().add(tally);
                        }
                    }
                    Ok(total)
                }
                None => Ok(BTreeMap::new()),
            },
            "today" => self
                .store
                .usage(Some(&transcript::today()))
                .map_err(|e| e.to_string()),
            _ => self.store.usage(None).map_err(|e| e.to_string()),
        }
    }

    fn cancel_all(&self) {
        for token in self.turns.values() {
            token.cancel();
        }
    }
}

pub async fn run(mut terminal: DefaultTerminal, prepared: Prepared) -> Result<()> {
    let Prepared {
        mut app,
        runtime: mut rt,
    } = prepared;
    let (tx, mut rx) = mpsc::channel(CHANNEL_CAPACITY);
    // Events the loop raises itself: handled before the channel, never dropped (a full
    // channel must not lose, say, the `Done` of a turn that never started). The first is
    // the start width: the pane layout and `h`/`Tab` depend on it.
    let mut local: VecDeque<Event> = VecDeque::new();
    local.push_back(Event::Resize(terminal.size().map_or(WIDE, |s| s.width)));
    local.push_back(Event::Started);
    let mut input = tokio::spawn(read_terminal(tx.clone()));
    // `/log`'s temp file while its editor has the terminal (ADR 0024): no drawing then. The
    // guard keeps interrupts away from roundtable for the whole hand-over.
    let mut editing: Option<(PathBuf, InterruptGuard)> = None;
    tokio::spawn(tick(tx.clone()));
    // Held for the whole run: dropping it stops the watch.
    let _watcher = watch_registry(&rt.models_path, tx.clone())?;
    listen_for_asks(&rt.ask_socket, tx.clone())?;

    let mut quit_by: Option<tokio::time::Instant> = None;
    // The last tick's time: a plan window resetting since then needs a redraw (ADR 0014).
    let mut last_tick = now_ms();
    loop {
        let deadline = quit_by.unwrap_or_else(tokio::time::Instant::now);
        let event = if let Some(event) = local.pop_front() {
            event
        } else {
            tokio::select! {
            event = rx.recv() => match event {
                Some(event) => event,
                None => return Ok(()),
            },
            _ = tokio::time::sleep_until(deadline), if quit_by.is_some() => {
                tracing::warn!(left = rt.turns.len(), "turns did not stop in time");
                rt.mirror_work_done().await;
                return Ok(());
            }
            }
        };
        if let Event::Tick = event {
            let now = now_ms();
            // Through the local queue, as every event the loop raises; drawn next tick.
            if crate::domain::limits::resets_between(&app.shown_limits(), last_tick, now) {
                local.push_back(Event::Clock);
            }
            last_tick = now;
        }
        let event = match event {
            Event::EditorClosed(failure) => {
                let guard = editing.take().map(|(path, guard)| {
                    let _ = fs::remove_file(path);
                    guard
                });
                enter_screen()?;
                terminal.clear()?;
                drop(guard);
                input = tokio::spawn(read_terminal(tx.clone()));
                // The terminal may have been resized meanwhile: refresh the width either way.
                if let Some(why) = failure {
                    local.push_back(Event::Notice(why));
                }
                Event::Resize(terminal.size().map_or(WIDE, |s| s.width))
            }
            other => match rt.inbound(other, &app, &mut local) {
                Some(event) => event,
                None => continue,
            },
        };
        let mut refused = effects::Refused::new();
        for effect in app.update(event) {
            match effect {
                Effect::Redraw if editing.is_some() => {}
                Effect::Redraw => {
                    let mut shown = app.scroll;
                    terminal.draw(|frame| shown = ui::draw(frame, &app))?;
                    if shown != app.scroll {
                        local.push_back(Event::Viewport(shown));
                    }
                }
                Effect::Copy(text) => {
                    use crossterm::clipboard::CopyToClipboard;
                    // OSC 52: the terminal sets the clipboard, so it works over ssh and in tmux
                    // (with `set-clipboard on`).
                    if let Err(err) = crossterm::execute!(
                        std::io::stdout(),
                        CopyToClipboard::to_clipboard_from(text)
                    ) {
                        local.push_back(Event::Notice(format!("copy: {err}")));
                    }
                }
                Effect::OpenLog { .. } if editing.is_some() => {
                    local.push_back(Event::Notice("/log is already open".into()));
                }
                Effect::OpenLog { editor } => match rt.write_log() {
                    Ok(None) => local.push_back(Event::Report("nothing to log yet".into())),
                    Err(err) => local.push_back(Event::Notice(format!("/log: {err:#}"))),
                    Ok(Some(path)) => {
                        // The editor gets the keyboard: stop reading it, then leave the screen.
                        let guard = InterruptGuard::hold();
                        input.abort();
                        let _ = (&mut input).await;
                        leave_screen()?;
                        let (tx, file) = (tx.clone(), path.clone());
                        tokio::task::spawn_blocking(move || {
                            let failure = run_editor(&editor, &file).err();
                            let _ = tx.blocking_send(Event::EditorClosed(failure));
                        });
                        editing = Some((path, guard));
                    }
                },
                Effect::Quit => {
                    tracing::info!("quit");
                    // Let cancelled turns report `Done`, so no CLI outlives roundtable and
                    // each interrupted reply is still recorded.
                    rt.cancel_all();
                    quit_by.get_or_insert(tokio::time::Instant::now() + QUIT_GRACE);
                }
                other => rt.effect(other, &app, &tx, &mut local, &mut refused),
            }
        }
        if std::mem::take(&mut rt.threads_changed) {
            local.push_back(Event::Threads(rt.thread_rows()));
        }
        if quit_by.is_some() && rt.turns.is_empty() {
            rt.mirror_work_done().await;
            return Ok(());
        }
    }
}

/// Native sessions are bound to the folder the CLI ran in (ADR 0016): Claude Code only
/// resumes a session from the folder it was started in.
fn session_key(id: &str, identity: &str, cwd: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    // Lossless: `display()` would map two non-UTF-8 folders to one key.
    let cwd = match cwd.to_str() {
        Some(cwd) => cwd.to_string(),
        None => cwd
            .as_os_str()
            .as_bytes()
            .iter()
            .fold("hex:".to_string(), |s, b| format!("{s}{b:02x}")),
    };
    format!("{id}/{identity}/{cwd}")
}

/// Where the `ask` socket lives: the owner-only data folder, unless that path is too long
/// for a Unix socket (about 104 bytes on macOS); then an owner-only folder in the temp dir.
fn ask_socket_path(root: &Path) -> Result<PathBuf> {
    const MAX: usize = 100;
    let preferred = root.join("ask.sock");
    if preferred.as_os_str().len() < MAX {
        return Ok(preferred);
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir().join(format!("roundtable-{uid}"));
    transcript::owned_private_dir(&dir).with_context(|| format!("using {}", dir.display()))?;
    let path = dir.join("ask.sock");
    anyhow::ensure!(
        path.as_os_str().len() < MAX,
        "no short enough place for the ask socket ({})",
        path.display()
    );
    Ok(path)
}

/// The socket `roundtable mcp` connects to (ADR 0007), in the owner-only data folder. Each
/// connection carries one `ask` and waits for its answer.
fn listen_for_asks(path: &Path, tx: mpsc::Sender<Event>) -> Result<()> {
    // We hold the data lock, so a leftover socket file is from a dead run.
    let _ = fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("listening on {}", path.display()))?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                // One request line, bounded: nothing else is spoken here.
                let mut reader = BufReader::new(read.take(1024 * 1024));
                if reader.read_line(&mut line).await.is_err() {
                    return;
                }
                let answer = match serde_json::from_str::<mcp::AskRequest>(&line) {
                    Ok(request) => {
                        let (send, recv) = tokio::sync::oneshot::channel();
                        let event = Event::AskIncoming {
                            request,
                            reply: crate::app::Responder::new(move |answer| {
                                // Gone: the caller hung up; nothing is waiting for it.
                                let _ = send.send(answer);
                            }),
                        };
                        if tx.send(event).await.is_err() {
                            return;
                        }
                        recv.await.unwrap_or(AskAnswer {
                            text: "blocked: roundtable is shutting down".into(),
                            refused: true,
                        })
                    }
                    Err(_) => AskAnswer {
                        text: "blocked: malformed request".into(),
                        refused: true,
                    },
                };
                if let Ok(mut bytes) = serde_json::to_vec(&answer) {
                    bytes.push(b'\n');
                    let _ = write.write_all(&bytes).await;
                }
            });
        }
    });
    Ok(())
}

/// Watches the folder of `models.toml` (editors save by rename, so the file itself can't be
/// watched) and reports changes to it, debounced 200 ms (ADR 0011).
fn watch_registry(
    path: &Path,
    tx: mpsc::Sender<Event>,
) -> Result<notify_debouncer_mini::Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>> {
    let name = path.file_name().map(ToOwned::to_owned);
    let mut debouncer = new_debouncer(
        Duration::from_millis(200),
        move |result: DebounceEventResult| {
            let ours = match &result {
                Ok(DebouncedEventBatch::Events(events)) => {
                    events.iter().any(|e| e.path.file_name() == name.as_deref())
                }
                // Missed events: re-read to be safe; the hash check drops non-changes.
                Ok(_) => true,
                Err(err) => {
                    tracing::warn!(?err, "watching models.toml");
                    false
                }
            };
            if ours {
                // Runs on the watcher's own thread, outside the runtime.
                let _ = tx.blocking_send(Event::RegistryFileChanged);
            }
        },
    )
    .context("starting the models.toml watcher")?;
    let dir = path.parent().context("models.toml has no folder")?;
    debouncer
        .watcher()
        .watch(dir, RecursiveMode::NonRecursive)
        .with_context(|| format!("watching {}", dir.display()))?;
    Ok(debouncer)
}

/// Keyboard and resize events from the terminal.
async fn read_terminal(tx: mpsc::Sender<Event>) {
    let mut input = EventStream::new();
    let reason = loop {
        let event = match input.next().await {
            Some(Ok(TermEvent::Key(key))) => Event::Key(app_key(key)),
            Some(Ok(TermEvent::Paste(text))) => Event::Paste(text),
            Some(Ok(TermEvent::Resize(width, _))) => Event::Resize(width),
            Some(Ok(_)) => continue,
            Some(Err(err)) => break err.to_string(),
            None => break "end of input".to_string(),
        };
        if tx.send(event).await.is_err() {
            return; // the loop is gone: the app is exiting
        }
    };
    let _ = tx.send(Event::InputClosed(reason)).await;
}

async fn tick(tx: mpsc::Sender<Event>) {
    let mut interval = tokio::time::interval(TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if tx.send(Event::Tick).await.is_err() {
            return;
        }
    }
}

/// `/resume <which>`: a number from the list (newest first) or the start of an id.
fn pick_thread<'a>(threads: &'a [transcript::Meta], which: &str) -> Option<&'a transcript::Meta> {
    match which.parse::<usize>() {
        Ok(n) if n >= 1 => threads.get(n - 1),
        _ => {
            let which = which.to_uppercase();
            let mut found = threads.iter().filter(|m| m.id.starts_with(&which));
            // Ambiguous prefixes pick nothing rather than a guess.
            match (found.next(), found.next()) {
                (Some(one), None) => Some(one),
                _ => None,
            }
        }
    }
}

/// The edit lock for a crash marker. One that can't be read can't be confirmed by `/quiet`
/// either: it locks until it can be read.
/// The first unfinished writer that may still be editing `cwd`, and the lock `/quiet` must
/// clear for it when it isn't `own`: a plain-folder writer here or above (ADR 0044), even one
/// that ran `git init` since, comes before `own`'s.
fn next_crash(
    cwd: &Path,
    data_root: &Path,
    own: &CheckoutLock,
) -> (Option<EditLock>, Option<CheckoutLock>) {
    let above = cwd.canonicalize().ok().and_then(|c| {
        c.ancestors().find_map(|folder| {
            let lock = writer_lock::folder_lock(folder, data_root);
            let state = lock.crashed()?;
            Some((folder.to_path_buf(), lock, state))
        })
    });
    match above {
        Some((_, lock, state)) if lock == *own => (Some(marker_lock(state)), None),
        Some((folder, lock, state)) => {
            let state = match state {
                MarkerState::Present { text, key } => MarkerState::Present {
                    text: format!(
                        "(left in {}, which holds this folder; /quiet clears it)\n{text}",
                        folder.display()
                    ),
                    key,
                },
                other => other,
            };
            (Some(marker_lock(state)), Some(lock))
        }
        None => (own.crashed().map(marker_lock), None),
    }
}

fn marker_lock(state: MarkerState) -> EditLock {
    match state {
        MarkerState::Present { text, key } => EditLock::Crashed { text, key },
        MarkerState::Unreadable(why) => {
            EditLock::Unknown(format!("the crash marker can't be read: {why}"))
        }
        MarkerState::Absent => EditLock::Unknown("the crash marker vanished".into()),
    }
}

/// `<config_dir>/roundtable`: `models.toml` (ADR 0011). Same folder as the data on macOS.
fn config_root() -> Result<PathBuf> {
    let dir = dirs::config_dir()
        .context("no config directory on this system")?
        .join("roundtable");
    transcript::private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `<data_dir>/roundtable`: transcript, lock and log (ADR 0010).
fn data_root() -> Result<PathBuf> {
    let dir = dirs::data_dir()
        .context("no data directory on this system")?
        .join("roundtable");
    crate::transcript::private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Logs go to `<root>/roundtable.log`: the TUI owns stdout. Level from `RUST_LOG`.
fn init_logging(root: &Path) -> Result<()> {
    let path = root.join("roundtable.log");
    let file = OpenOptions::new()
        .mode(0o600)
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    tracing_subscriber::fmt()
        .with_writer(Mutex::new(file))
        .with_ansi(false)
        .with_env_filter(EnvFilter::from_default_env())
        .init();
    Ok(())
}

/// Hides every known key in `text`, raw and as it appears inside JSON: tool input and
/// approval text are serialized before they get here, which escapes quotes and backslashes.
/// An error or stderr text as the app may see it: whole keys redacted first, then, for text
/// cut at its front (`front_cut`), whatever there could be the end of a key stripped.
fn clean_error(text: String, front_cut: bool, secrets: &[(String, String)]) -> String {
    let text = redact_text(text, secrets);
    if !front_cut {
        return text;
    }
    // A line that starts with a whole key is redacted, not stripped into a piece.
    let rest = if text.starts_with("[redacted") {
        text.as_str()
    } else {
        crate::domain::transcript::strip_key_end(&text, secrets)
    };
    format!("…{rest}")
}

/// Every known key as it may be written (see `transcript::spellings`).
fn key_spellings(secrets: &[(String, String)]) -> Vec<String> {
    secrets
        .iter()
        .filter(|(key, _)| !key.is_empty())
        .flat_map(|(key, _)| crate::domain::transcript::spellings(key))
        .collect()
}

/// Text as the chat may show it: every known key redacted first, then each line cut.
fn shown(text: String, secrets: &[(String, String)]) -> String {
    crate::domain::transcript::clip_text(&redact_text(text, secrets))
}

fn redact_text(text: String, secrets: &[(String, String)]) -> String {
    crate::domain::transcript::redact_str(&text, secrets)
}

/// The terminal's key event as the app reads it (ADR 0037: the app names no terminal crate).
fn app_key(key: crossterm::event::KeyEvent) -> app::KeyEvent {
    use crossterm::event::{KeyCode as C, KeyEventKind as K, KeyModifiers as M};
    let code = match key.code {
        C::Char(c) => app::KeyCode::Char(c),
        C::Enter => app::KeyCode::Enter,
        C::Esc => app::KeyCode::Esc,
        C::Tab => app::KeyCode::Tab,
        C::Backspace => app::KeyCode::Backspace,
        C::Up => app::KeyCode::Up,
        C::Down => app::KeyCode::Down,
        C::PageUp => app::KeyCode::PageUp,
        C::PageDown => app::KeyCode::PageDown,
        _ => app::KeyCode::Other,
    };
    let mut modifiers = app::KeyModifiers::NONE;
    for (theirs, ours) in [
        (M::SHIFT, app::KeyModifiers::SHIFT),
        (M::CONTROL, app::KeyModifiers::CONTROL),
        (M::ALT, app::KeyModifiers::ALT),
    ] {
        if key.modifiers.contains(theirs) {
            modifiers |= ours;
        }
    }
    if key.modifiers.intersects(M::SUPER | M::HYPER | M::META) {
        modifiers |= app::KeyModifiers::OTHER;
    }
    let kind = match key.kind {
        K::Press => app::KeyEventKind::Press,
        K::Repeat => app::KeyEventKind::Repeat,
        K::Release => app::KeyEventKind::Release,
    };
    app::KeyEvent {
        code,
        modifiers,
        kind,
    }
}

#[cfg(test)]
mod tests;
