//! App state and its single update function (ADR 0002).
//! Only the main loop owns `App`; every other task talks to it through `Event`s.

use std::collections::{BTreeMap, VecDeque};

use serde_json::json;

pub use crate::application::input::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::domain::ask::AskAnswer;
use crate::domain::cli;
use crate::domain::grants::ApprovalRequest;
use crate::domain::grants::rule_covers;
use crate::domain::transcript::{self, NewEvent, Party};
use crate::domain::turn::{Outcome, PEvent, TaskKey, model_failure_reason};
use crate::registry::{Adapter, NewToken, Participant, Registry};

/// Preflight result per participant id: the CLI version, or why it can't take turns.
pub type Checks = BTreeMap<String, Result<String, String>>;

/// Everything that can happen to the app. Every source sends these into one channel.
#[derive(Debug)]
pub enum Event {
    Key(KeyEvent),
    /// Text pasted into the terminal (bracketed paste): goes into the input as is, line
    /// breaks included, and is never sent by itself.
    Paste(String),
    /// The terminal's new width: below `WIDE` the side panes are hidden.
    Resize(u16),
    /// The chat's scroll as last drawn (clamped, following the selection), from the loop.
    Viewport(usize),
    /// Something shown depends on the clock and changed (a plan window reset): redraw.
    Clock,
    /// Redraw throttle: at most one draw per tick.
    Tick,
    /// The terminal input stream ended or failed; nothing more can be typed.
    InputClosed(String),
    /// Output of a running turn of participant `id`.
    Agent(String, PEvent),
    /// A participant called `ask` (ADR 0007); the loop has checked its token, so `caller`
    /// is genuine. Answered with `Effect::Answer`.
    Asked {
        ask: u64,
        caller: String,
        to: String,
        prompt: String,
        /// `ASK` or `NOTE` (ADR 0035, decision 5).
        kind: String,
        /// Same caller turn and request id as an earlier call: the same ask (decision 11).
        request: String,
    },
    /// A connection on roundtable's socket asking on behalf of `request.caller`. Handled by
    /// the loop (it checks the token first), never by `update`.
    AskIncoming {
        request: crate::domain::ask::AskRequest,
        reply: Responder,
    },
    /// A chat turn resolved its API key: the loop adds it to the transcript redaction list.
    /// Handled by the loop, never by `update`.
    KeyResolved {
        reference: String,
        value: Secret,
    },
    /// The watcher saw `models.toml` change. The loop reads it (I/O) and turns this into
    /// `Registry`, so `update` never sees it.
    RegistryFileChanged,
    /// `/log`'s editor exited (ADR 0024), with why it failed. The loop restores the screen
    /// and turns a failure into `Notice`, so `update` never sees it.
    EditorClosed(Option<String>),
    /// `models.toml` changed on disk: the new registry, or why it was not applied.
    Registry(Result<(Registry, Checks), String>),
    /// Something the loop failed to do, shown in the chat.
    Notice(String),
    /// An answer to a command the loop had to work out (`/usage`).
    Report(String),
    /// `/model test`'s answer: provider text, so the loop redacts and clips it.
    Tested(String),
    /// `/handoff` (ADR 0020): the open thread as `/log` entries, or why there are none.
    HandoffEntries(Result<Vec<crate::log::Entry>, String>),
    /// `/model add`'s `GET /models` answered (ADR 0022); `wizard` names the wizard it was for.
    ModelList {
        wizard: u64,
        result: Result<Vec<(String, Option<u64>)>, String>,
    },
    /// `/model add` wrote `id` to `models.toml` (the registry was applied just before).
    ModelAdded(String),
    /// Once, when the loop starts: what the file read at start still needs written.
    Started,
    /// `/model remove`'s edit is written: only now the removal takes effect (ADR 0032).
    ModelRemoved(String),
    /// A `/compact` of `id` ended (ADR 0021): the summary, or why it failed. `upto` is the
    /// thread and seq of the last event it covers, as the loop resolved them.
    Compacted {
        id: String,
        key: u64,
        upto: (String, u64),
        result: Result<String, String>,
        /// Tokens in and out over every chunk's request, failed ones included.
        usage: (u64, u64),
    },
    /// The checkpoint recorded with this `Link` key is on disk (ADR 0021): only now does it
    /// take effect.
    CheckpointSaved(u64),
    /// A `/handoff` intent (its `Link` key) is on disk: the summary or dispatch may start.
    HandoffSaved(u64),
    /// A `/handoff` intent could not be written: nothing is sent.
    HandoffFailed(u64),
    /// An accepted ask's record is on disk (or was not): only then is it acknowledged.
    AskSaved(u64),
    AskFailed(u64),
    /// A REPLY record is on disk (or was not): only then does it count for its dialogue
    /// (ADR 0039).
    ReplySaved(u64),
    ReplyFailed(u64),
    /// A participant's `brief` record could not be written: it is recorded again next time.
    BriefFailed(String),
    /// `/worktrees` finished: the loop frees the mirrors it reserved, then shows the report.
    WorktreesDone {
        ids: Vec<String>,
        /// Of `ids`, the mirrors that could not be removed.
        failed: Vec<String>,
        report: String,
    },
    /// The threads pane's list (newest first), from the loop.
    Threads(Vec<ThreadRow>),
    /// `/resume`: the loop opened a past thread; the app rebuilds it.
    Resumed {
        title: String,
        events: Vec<transcript::EventLine>,
        /// `sessions.json`: `id/identity -> native session`.
        sessions: BTreeMap<String, String>,
        /// The thread belongs to another checkout: read it, send nothing (ADR 0010).
        elsewhere: Option<std::path::PathBuf>,
    },
    /// After `/quiet`: the marker was removed durably, or why not.
    QuietDone(Result<(), String>),
    /// The loop found a reason to lock edits mid-run (another instance crashed, or the
    /// marker changed before `/quiet`).
    LockEdits(EditLock),
}

/// Why edits are locked (ADR 0012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditLock {
    /// A writer crashed and left this marker (`text` to show); `/quiet` removes exactly the
    /// marker with this `key`.
    Crashed { text: String, key: String },
    /// The checkout can't be named reliably (a git problem): fix it and restart.
    Unknown(String),
}

/// Where an `ask`'s answer goes: the waiting `roundtable mcp` connection. The loop builds it
/// around that connection; an ask is answered exactly once (ADR 0007), so `answer` consumes it.
pub struct Responder(Box<dyn FnOnce(AskAnswer) + Send>);

impl Responder {
    pub fn new(send: impl FnOnce(AskAnswer) + Send + 'static) -> Self {
        Self(Box::new(send))
    }

    pub fn answer(self, answer: AskAnswer) {
        (self.0)(answer);
    }
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Responder")
    }
}

/// A secret value whose `Debug` never shows it, so no event dump can leak a key.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// What `/model test` pings.
#[derive(Debug, Clone, PartialEq)]
pub enum TestTarget {
    /// Rerun the CLI's preflight (version, repo and config checks).
    Cli {
        kind: cli::Kind,
        cmd: String,
        repos: Vec<String>,
    },
    /// One minimal request to the chat API.
    Http {
        base_url: String,
        model: String,
        key_ref: Option<String>,
    },
}

/// A change to `models.toml` asked for by a command; the loop writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum FileEdit {
    Enabled {
        id: String,
        enabled: bool,
    },
    Default(String),
    /// Removes a model's `[[model]]` table (ADR 0032).
    Remove(String),
    /// Appends a CLI agent's `[[model]]` entry, with its identity token (ADR 0034).
    AddCli(crate::registry::NewCli),
    /// `[talk] enabled`, the global switch for model-to-model talk.
    Talk(bool),
    /// `[talk] allow.<from>`: the full list of who `from` may ask.
    Allow {
        from: String,
        targets: Vec<String>,
    },
    /// Writes fresh `instance` tokens (ADR 0029), all in one edit.
    Tokens(Vec<NewToken>),
    /// `/model add` (ADR 0022): validated with the whole file before it is written.
    Add(crate::registry::NewModel),
}

/// What `update` asks the loop to do. The loop executes these; results come back as `Event`s.
#[derive(Debug, PartialEq)]
pub enum Effect {
    Redraw,
    Quit,
    /// A chat turn for an OpenAI-compatible model (ADR 0005); the loop resolves the key.
    StartChat {
        id: String,
        base_url: String,
        model: String,
        key_ref: Option<String>,
        system: String,
        /// The `/compact` summary replayed before the history (ADR 0021).
        summary: Option<String>,
        history: std::sync::Arc<Vec<(String, String)>>,
        prompt: String,
        context_window: u64,
        max_output: u64,
        connect_timeout_s: u64,
        idle_timeout_s: u64,
    },
    /// `/model add` (ADR 0022): list the endpoint's models; answered by `ModelList`.
    ListModels {
        wizard: u64,
        base_url: String,
        key_ref: Option<String>,
    },
    /// `/compact` of an OpenAI-compatible model (ADR 0021): summarize `exchanges` in
    /// chunks, on top of `previous`; answered by `Event::Compacted`.
    Compact {
        id: String,
        /// This run's key: its cancel token and its result carry it.
        key: u64,
        base_url: String,
        model: String,
        key_ref: Option<String>,
        context_window: u64,
        connect_timeout_s: u64,
        idle_timeout_s: u64,
        previous: Option<String>,
        exchanges: Vec<(String, String)>,
        /// The last exchange's reply, for the checkpoint's `upto`.
        upto: At,
    },
    StartTurn {
        id: String,
        kind: cli::Kind,
        cmd: String,
        model: Option<String>,
        prompt: String,
        session: Option<String>,
        /// The writer's own turn, which may edit files (ADR 0004).
        writable: bool,
        permission_mode: Option<String>,
        /// Codex only: `--approve-for-me` on the writer's turns (ADR 0018).
        auto_review: bool,
        /// Give this turn the `ask` tool (ADR 0007); the loop builds the bridge.
        ask_tool: bool,
        /// Who it may ask (ADR 0039): passed only with a working bridge.
        note: Option<String>,
        /// The identity the turn runs with: native sessions are keyed by it (and the folder).
        identity: String,
        /// Not the writer: runs in its own synced worktree, inside git (ADR 0016).
        mirror: bool,
        /// agy only: the repos it may see (ADR 0045).
        repos: Vec<String>,
    },
    /// Answer an approval request of `id`'s running turn on its stdin (ADR 0018).
    AnswerApproval {
        id: String,
        request_id: String,
        allow: bool,
        input: serde_json::Value,
        message: String,
    },
    /// Cancel one running turn or compaction.
    CancelTurn(TaskKey),
    /// Cancel every running turn (`Esc`).
    CancelTurns,
    /// Append to the transcript; the loop opens the thread on the first one.
    Record {
        event: NewEvent,
        durable: bool,
        link: Link,
    },
    /// Persist a native session id, bound to the participant's identity (ADR 0010).
    SaveSession {
        id: String,
        identity: String,
        session: String,
    },
    EditRegistry(FileEdit),
    /// The answer to an `ask`, back to the calling model as its tool result.
    Answer {
        ask: u64,
        text: String,
        refused: bool,
    },
    /// The user confirmed the checkout is quiet: remove the crash marker with this key
    /// (ADR 0012).
    ConfirmQuiet(String),
    /// `/clear`: the next message opens a new thread.
    NewThread,
    /// `/resume`: list past threads (`None`) or reopen one (a number from the list, or an id).
    Resume(Option<String>),
    /// `/usage <scope>`: the loop sums the transcript's usage files.
    Usage(String),
    /// `/handoff` (ADR 0020): read the open thread's entries, answered by `HandoffEntries`.
    HandoffEntries,
    /// `/worktrees [clean [id]]` (ADR 0016): list the agents' mirrors, or remove them.
    Worktrees {
        clean: bool,
        id: Option<String>,
    },
    /// Keep the CLIs' plan limits in `limits.json` (ADR 0014), so a restart shows the last
    /// known values.
    SaveLimits(BTreeMap<String, crate::domain::limits::Limits>),
    /// The removed identities, for `removed.json` in the data folder (ADR 0032, the denylist).
    SaveRemoved(std::collections::BTreeSet<String>),
    /// `y` in Normal mode (ADR 0015): put the text on the clipboard (OSC 52, by the loop).
    Copy(String),
    /// `/log` (ADR 0024): the loop renders the thread to a temp file and runs `editor` on it.
    OpenLog {
        editor: Vec<String>,
    },
    /// `/model test <id>`: ping it and report latency or the error.
    TestModel {
        id: String,
        target: TestTarget,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// One participant asking another (ADR 0007): shown inline, with the prompt.
    Handoff,
    User,
    Reply(Outcome),
    Streaming,
    Tool,
    Info,
    Error,
    /// A tool approval card (ADR 0018), by its key in `App::approvals`.
    Approval(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub who: String,
    pub text: String,
    pub kind: LineKind,
    /// Tool and handoff lines show one line until expanded (`Enter`, ADR 0009).
    pub expanded: bool,
}

impl ChatLine {
    /// Lines that collapse to one row and expand on `Enter`.
    pub fn expandable(&self) -> bool {
        matches!(self.kind, LineKind::Tool | LineKind::Handoff)
    }
}

/// Below this many columns the side panes hide (ADR 0009).
pub const WIDE: u16 = 100;

/// Which part of the screen keys go to (`Tab` cycles, ADR 0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Input,
    /// Up/Down pick a tool or handoff line, `Enter` expands it.
    Chat,
    /// Up/Down pick a thread, `Enter` resumes it.
    Threads,
}

/// One row of the threads pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRow {
    pub id: String,
    pub title: String,
    pub day: String,
    /// It belongs to another checkout.
    pub elsewhere: bool,
}

/// One row of the context pane (ADR 0009).
#[derive(Debug, Clone, PartialEq)]
pub struct ContextRow {
    pub id: String,
    /// The display name (ADR 0030), and the model it runs (ADR 0036).
    pub name: String,
    pub model: Option<String>,
    pub role: Option<String>,
    /// idle, streaming, unavailable, disabled.
    pub state: &'static str,
    /// Estimated fill of the window, 0..1, only when knowable (chat-only models).
    pub fill: Option<f64>,
    pub tokens: (u64, u64),
}

/// A tool request waiting for the owner (ADR 0018).
#[derive(Debug, Clone)]
struct Pending {
    /// Its card's `LineKind::Approval` key.
    key: u64,
    id: String,
    request: ApprovalRequest,
}

/// "Allow for this thread" (ADR 0018): matched by roundtable, bound to the destination.
#[derive(Debug, Clone, PartialEq)]
struct Grant {
    /// The participant it was given to: two participants with the same command and model
    /// share an identity, and must not share approvals.
    participant: String,
    identity: String,
    tool: String,
    rule: String,
    /// The approval event that made it, for the log's `who`.
    key: u64,
}

/// An approval card's text: the request, then its state or the keys to answer it.
fn card(request: &ApprovalRequest, state: &str) -> String {
    let head = format!("{}: {}", request.tool, request.summary);
    if state != "waiting" {
        return format!("{head}\n{state}");
    }
    let thread = request
        .rule
        .as_ref()
        .map(|r| format!(" · [a] allow `{}({r})` in this thread", request.tool))
        .unwrap_or_default();
    format!("{head}\nCtrl-A, then [y] allow once{thread} · [n] deny")
}

/// How a recorded event hangs together (ADR 0010 `turn`/`parent`), in `App`'s own keys: the
/// loop assigns `seq`, so it maps each `key` to the `seq` it wrote and fills `turn` and
/// `parent` from that. 0 means none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Link {
    /// This event's key, for later events to point at.
    pub key: u64,
    /// The user message it descends from.
    pub turn: u64,
    /// The event that caused it.
    pub parent: u64,
}

/// Where a history exchange's reply is in the transcript: its seq when rebuilt by
/// `/resume`, its `Link` key when recorded live (the loop knows the seq).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum At {
    Seq(u64),
    Key(u64),
}

/// `/compact` state of one free model (ADR 0021), bound to its destination like `history`.
#[derive(Debug, Default)]
struct Compaction {
    /// Parallel to `Seat::history`: where each exchange's reply was recorded.
    at: Vec<At>,
    /// The latest checkpoint: its summary and the seq it covers up to.
    checkpoint: Option<(String, u64)>,
    /// A compaction under way: its key (results of older runs are dropped), the identity
    /// it was started for and how many exchanges of `history` it covers.
    running: Option<(u64, String, usize)>,
    /// A finished summary whose checkpoint is being written: it takes effect only when the
    /// loop says it is on disk (`CheckpointSaved` with this key).
    saving: Option<Saving>,
    /// `/compact` was suggested in this thread already.
    suggested: bool,
}

/// A checkpoint on its way to disk (ADR 0021).
#[derive(Debug)]
struct Saving {
    key: u64,
    summary: String,
    seq: u64,
    covered: usize,
    line: String,
}

/// The state of the asks of the open thread (ADR 0035, 0039), from acceptance to settlement.
#[derive(Debug, Default)]
struct Asks {
    /// Accepted asks whose record is not on disk yet, by their record key (ADR 0035).
    pending: BTreeMap<u64, PendingAsk>,
    /// Turns waiting for their asks' replies, to conclude (ADR 0039).
    dialogues: BTreeMap<u64, Dialogue>,
    /// REPLY records not yet on disk, by record key.
    unsaved: BTreeMap<u64, UnsavedReply>,
    /// Who sent each accepted ask, by its record key: its reply goes to no other (ADR 0039).
    askers: BTreeMap<u64, Asker>,
    /// Accepted asks by their call (turn token and request id): a retry is the same ask.
    requests: BTreeMap<String, u64>,
}

impl Asks {
    /// A new thread: asks of the old one are neither retried nor answered in it. Run after
    /// its dialogues ended, which still route their replies.
    fn forget_thread(&mut self) {
        self.requests.clear();
        self.askers.clear();
    }

    /// `id` was disabled, removed or repointed: replies to its asks go to no one (ADR 0039).
    fn void_caller(&mut self, id: &str) {
        for asker in self.askers.values_mut() {
            asker.void |= asker.caller == id;
        }
    }
}

/// A REPLY on its way to disk: the dialogue it counts for and the record of the ask it answers.
#[derive(Debug)]
struct UnsavedReply {
    dialogue: u64,
    ask: u64,
}

/// The caller of an accepted ask: its id and the destination it was then.
#[derive(Debug)]
struct Asker {
    caller: String,
    identity: Option<String>,
    /// The caller was disabled, removed or repointed: its reply goes to no one, but is still
    /// recorded for that destination.
    void: bool,
}

/// A message waiting for a busy seat (ADR 0007, 0035): a user message, or an `ask`.
#[derive(Debug, Clone)]
struct Queued {
    prompt: String,
    writable: bool,
    origin: u64,
    ask: Option<AskFrom>,
    /// A caller's continuation, waiting for its seat (ADR 0039).
    conclusion: Option<Box<Dialogue>>,
}

/// The asks one turn sent, waited on until every one settles; then its caller concludes
/// (ADR 0039). Keyed in `App::dialogues` by that turn's delivery key.
#[derive(Debug, Clone)]
struct Dialogue {
    key: u64,
    caller: String,
    /// The destination the asking turn ran with: a repointed caller gets no continuation.
    identity: Option<String>,
    origin: u64,
    depth: u32,
    /// The asking turn's prompt: the continuation's prompt repeats it, self-contained.
    prompt: String,
    /// The accepted asks still waiting for their reply, by record key, with their question.
    open: BTreeMap<u64, String>,
    replies: Vec<Owed>,
    /// The asking turn completed; until then more asks may join.
    exited: bool,
    /// The ask the asking turn was itself answering: settled with the conclusion, not before.
    answering: Option<AskFrom>,
    /// Why and how the dialogue ends without a conclusion once its turn ends: a reply could not
    /// be written, or the dialogues were ended while that turn still ran.
    failed: Option<(String, String)>,
}

/// The `ask` a queued message answers: its id, who asked, and how deep it is (ADR 0035).
#[derive(Debug, Clone)]
struct AskFrom {
    ask: u64,
    caller: String,
    depth: u32,
    /// The key of the ask's record: what its delivery and its reply descend from.
    record: u64,
}

/// A model's lines indent like a threaded discussion (ADR 0039, amended): your message at the
/// margin, an answer to it one step in (depth 0), an exchange between models one step deeper
/// per level. Capped, so a deep chain stays on screen.
fn indent(depth: u32) -> String {
    // Clamped before the step is added: a transcript's depth is not trusted (ADR 0038).
    "  ".repeat(depth.min(3) as usize + 1)
}

/// Points a turn's delivery at the record that caused it (ADR 0035).
fn under_record(effects: Vec<Effect>, record: u64) -> Vec<Effect> {
    effects
        .into_iter()
        .map(|e| match e {
            Effect::Record {
                event,
                durable,
                link,
            } if event.kind == transcript::Kind::Delivery => Effect::Record {
                event,
                durable,
                link: Link {
                    parent: record,
                    ..link
                },
            },
            other => other,
        })
        .collect()
}

/// An accepted ask waiting for its record to be written (ADR 0035).
#[derive(Debug, Clone)]
struct PendingAsk {
    ask: u64,
    /// The delivery key of the caller's turn that asked: its dialogue (ADR 0039).
    turn: u64,
    caller: String,
    to: String,
    prompt: String,
    origin: u64,
    depth: u32,
}

/// A reply owed to a caller, delivered with its next prompt (ADR 0035).
#[derive(Debug, Clone)]
struct Owed {
    ask: u64,
    /// The question it answers, when a continuation carries it (ADR 0039).
    question: Option<String>,
    from: String,
    status: String,
    text: String,
}

/// Runtime state of one participant; survives registry reloads for as long as it runs.
#[derive(Debug)]
struct Seat {
    id: String,
    busy: bool,
    session: Option<String>,
    /// Direct messages waiting while busy (ADR 0007: queued, not dropped), each with
    /// whether it may edit.
    queue: VecDeque<Queued>,
    /// The user message the running turn descends from: limits count per origin.
    origin: u64,
    /// The key of the running turn's delivery: the `parent` of what the turn records.
    delivery_key: u64,
    /// The `ask` this turn answers: its id, who asked and the record its reply descends from.
    answering: Option<AskFrom>,
    /// How deep the `ask` this turn answers is: 0 for a user message (ADR 0035).
    depth: u32,
    /// Replies owed to this seat, delivered with its next prompt (ADR 0035).
    inbox: Vec<Owed>,
    /// How many of `inbox` the running turn was given; they go once that turn ends.
    delivered: usize,
    /// Whether the running turn has produced any output: then its prompt reached the CLI.
    heard: bool,
    /// Its turn was interrupted: asks it still sends are refused.
    cancelled: bool,
    /// The running turn lost its right to approvals: not given back if the registry changes
    /// back (ADR 0018).
    revoked: bool,
    /// The entry was removed, repointed or its model changed under the running turn: its failure is the old one's.
    replaced: bool,
    /// The rejection reason in the error that ended the running turn, if any (ADR 0028).
    last_error: Option<String>,
    /// The rejection reason in its failed CLI's stderr tail, the fallback.
    stderr_reason: Option<String>,
    /// The model itself failed (unknown, unavailable, rejected): the instance is unavailable
    /// until its entry changes (ADR 0028).
    model_failed: Option<String>,
    /// The running turn may edit; its reply then ends the writer marker.
    writable: bool,
    /// The front of `queue` is an edit waiting for another writer to finish (ADR 0004: one
    /// writable turn at a time). The seat counts as occupied, so later messages queue
    /// behind the edit instead of overtaking it.
    held: bool,
    /// Index of the reply being streamed in `lines`.
    reply: Option<usize>,
    /// Input and output tokens, cost, and whether roundtable estimated them (ADR 0005);
    /// `None` until the turn reports usage, which a cut-off turn may never do.
    usage: Option<(u64, u64, Option<f64>, bool)>,
    /// An OpenAI-compatible model's own history, as prompt/reply pairs (ADR 0005); it
    /// starts empty for a new destination.
    // shortcut: kept in memory for the open thread; `/resume` (ADR 0008) rebuilds it from
    // the transcript.
    history: std::sync::Arc<Vec<(String, String)>>,
    /// The running turn's prompt, added to `history` when the reply completes.
    prompt: Option<String>,
    /// The message the running turn answers, without the replies put in front of it: what a
    /// continuation repeats (ADR 0039).
    message: String,
    /// A note about the table not yet recorded: written once the prompt reaches the CLI.
    brief: Option<String>,
    /// The identity the running turn was sent to. Its events belong to that destination,
    /// even if the registry changed meanwhile (ADR 0011).
    turn_identity: Option<String>,
    /// The model the running turn was started with: its usage is that model's (ADR 0033).
    turn_model: Option<String>,
    /// Tokens sent and received in this thread (for `/context`), by the current destination.
    thread_tokens: (u64, u64),
    /// The same for destinations this model pointed to before, by identity: switching back
    /// shows what `/resume` would (ADR 0033).
    other_tokens: BTreeMap<String, (u64, u64)>,
    compaction: Compaction,
}

impl Seat {
    /// Adds a turn's tokens to the destination that ran it.
    fn count(&mut self, by: Option<&str>, current: Option<&str>, tokens: (u64, u64)) {
        let total = match by {
            by if by == current => &mut self.thread_tokens,
            Some(by) => self.other_tokens.entry(by.into()).or_default(),
            None => return,
        };
        total.0 += tokens.0;
        total.1 += tokens.1;
    }

    fn forget_tokens(&mut self) {
        self.thread_tokens = (0, 0);
        self.other_tokens.clear();
    }

    /// Estimated tokens of a free model's memory: the checkpoint's summary and the history.
    fn used(&self) -> u64 {
        let summary = self.compaction.checkpoint.as_ref();
        summary.map_or(0, |(s, _)| crate::domain::compaction::estimate(s))
            + self
                .history
                .iter()
                .map(|(q, a)| {
                    crate::domain::compaction::estimate(q) + crate::domain::compaction::estimate(a)
                })
                .sum::<u64>()
    }

    /// One more exchange in a free model's memory, with where its reply was recorded: the
    /// two lists stay parallel (ADR 0005, 0021). Copies only if a turn still shares `history`.
    fn remember(&mut self, prompt: String, reply: String, at: At) {
        std::sync::Arc::make_mut(&mut self.history).push((prompt, reply));
        self.compaction.at.push(at);
    }

    /// Drops the first `covered` exchanges, which a checkpoint now summarizes (ADR 0021).
    fn drop_covered(&mut self, covered: usize) {
        std::sync::Arc::make_mut(&mut self.history).drain(..covered);
        self.compaction.at.drain(..covered);
    }

    /// A fresh start for a free model's memory: no history, no checkpoint (ADR 0005, 0021).
    /// A compaction still running is cancelled: its result would belong to nothing.
    fn forget(&mut self) -> Option<Effect> {
        self.history = Default::default();
        // A new thread starts with no replies owed from the old one (ADR 0035).
        self.inbox.clear();
        self.delivered = 0;
        let running = self.compaction.running.take();
        self.compaction = Compaction::default();
        running.map(|(key, ..)| Effect::CancelTurn(TaskKey::Compaction(self.id.clone(), key)))
    }
}

/// A `/handoff` (ADR 0020): who summarizes for whom, pinned to both identities.
#[derive(Debug, Clone)]
struct Handoff {
    summarizer: String,
    summarizer_identity: String,
    target: String,
    target_identity: String,
    note: String,
    /// `raw [n]`: the last n messages verbatim instead of a summary.
    raw: Option<usize>,
    /// The intent event's `Link` key; every turn of the handoff hangs off it.
    key: u64,
    stage: Stage,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    /// Waiting for the thread's entries from the loop.
    Reading,
    /// Asked y/n; the prompt to send on yes.
    Confirm(String),
    /// The intent is being written; the prompt goes out once it is on disk (ADR 0020).
    Saving(String),
    /// The summarizer's turn is running.
    Summary,
    /// `<target>`'s turn is running.
    Dispatch,
}

/// How many of a `/models` list `/model add` shows; the rest are picked by name.
const SHOWN_MODELS: usize = 40;

/// `/model add` presets (ADR 0022): name, base URL, whether it takes a key.
const PROVIDERS: [(&str, &str, bool); 3] = [
    ("ollama", "http://localhost:11434/v1", false),
    ("lmstudio", "http://localhost:1234/v1", false),
    ("openrouter", "https://openrouter.ai/api/v1", true),
];

/// `/model add` in progress (ADR 0022): one question per step in the input box.
#[derive(Debug, Clone, PartialEq)]
struct Adding {
    /// A `/models` answer for another wizard or provider is dropped.
    wizard: u64,
    step: AddStep,
    base_url: String,
    key: Option<String>,
    models: Vec<(String, Option<u64>)>,
    model: String,
    window: Option<u64>,
    id: String,
    /// A CLI agent (ADR 0034): its command (`claude`, `codex` or `agy`). `model` is then the CLI's
    /// model, empty for its default.
    cmd: Option<String>,
    name: Option<String>,
    ask: bool,
    /// agy only: the repos it may see (ADR 0045).
    repos: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum AddStep {
    Provider,
    Url,
    NeedsKey,
    Key,
    /// Waiting for `GET /models`.
    Listing,
    Model,
    Id,
    Window,
    /// A CLI agent's model (ADR 0034): empty for the CLI's default.
    CliModel,
    /// The display name, or none (ADR 0030).
    CliName,
    /// Whether it may ask other models (ADR 0035).
    CliAsk,
    /// agy only: the repos it may see (ADR 0045).
    Repos,
}

/// A CLI agent's window when the registry gives none: what Claude and Codex have today.
const CLI_WINDOW: u64 = 200_000;

#[derive(Debug)]
pub struct App {
    /// State changed since the last draw.
    dirty: bool,
    pub lines: Vec<ChatLine>,
    pub input: String,
    registry: Registry,
    checks: Checks,
    seats: Vec<Seat>,
    /// Why nobody may edit right now; `None` lets the writer edit.
    edit_lock: Option<EditLock>,
    /// Lines scrolled up from the newest (PgUp/PgDn); 0 follows the conversation.
    pub scroll: usize,
    /// A resumed thread from another checkout: nothing may be sent into it (ADR 0010).
    read_only: Option<std::path::PathBuf>,
    /// The `/handoff` in progress, if any (ADR 0020): one at a time.
    handoff: Option<Handoff>,
    /// `/model add` in progress, if any (ADR 0022).
    adding: Option<Adding>,
    pub focus: Focus,
    /// The terminal width, from `Event::Resize`: the side panes show only from `WIDE` up.
    pub width: u16,
    /// The line picked in the chat (an index into `lines`).
    pub selected_line: Option<usize>,
    /// The view keeps `selected_line` in sight; paging keys turn this off so they page.
    pub follow_selection: bool,
    /// Paging typed after `gg` and before the top offset was drawn, applied once it is.
    pending_page: isize,
    /// Tool requests waiting for the owner, oldest first (ADR 0018).
    approvals: Vec<Pending>,
    /// `Ctrl-A` gave the oldest waiting card the keys: `y`, `a`, `n` answer it.
    pub approving: bool,
    /// This thread's "allow for this thread" grants.
    grants: Vec<Grant>,
    /// The threads pane: past threads, newest first, and the picked one.
    pub threads: Vec<ThreadRow>,
    pub thread_pick: usize,
    pub show_threads: bool,
    pub show_context: bool,
    /// Quitting: running turns are being cancelled and nothing new may start.
    quitting: bool,
    /// The global talk switch (`[talk] enabled`, `/talk on|off`).
    talk_on: bool,
    /// Every ask between its acceptance and its settlement (ADR 0035, 0039).
    asks: Asks,
    /// The note each participant was last given about the table, recorded on change (ADR 0039).
    /// Keyed by id, with the destination it went to: a repointed model is told afresh.
    briefed: BTreeMap<String, (String, String)>,
    /// The thread restarted with asks still open: no new message is accepted (decision 13).
    archived: bool,
    /// This process's run id: ask numbers restart with each run, so records carry it too.
    run: String,
    /// Identities of removed models, in every thread: their grants never come back (ADR 0032).
    removed: std::collections::BTreeSet<String>,
    /// Removed models by id, with their names: history keeps them (ADR 0036).
    removed_names: BTreeMap<String, String>,
    /// Removed ids whose mirror isn't cleaned yet: not reused (ADR 0032).
    removing: std::collections::BTreeSet<String>,
    /// `removed.json` could not be read at start.
    removed_unreadable: bool,
    /// Origins and transcript keys (`Link`) share this counter, so an origin is also the
    /// key of its user message.
    next_origin: u64,
    /// First Ctrl-C (or `q` in Normal mode) arms, the second quits.
    quit_armed: bool,
    /// Each CLI agent's plan limits as last reported (ADR 0014), by participant id.
    pub limits: BTreeMap<String, crate::domain::limits::Limits>,
    /// A message draft put aside by `/` or `:` in Normal mode, back after the command.
    stashed_draft: Option<String>,
    /// Normal mode saw `g`: a second one goes to the top (`gg`, ADR 0015).
    pending_g: bool,
}

impl Default for App {
    /// The default registry with every CLI available; the binary passes real ones to `new`.
    fn default() -> Self {
        // shortcut: the built-in file is checked by registry's `the_default_file_is_valid`; if it
        // were ever rejected, the app would start empty rather than panic.
        let registry =
            Registry::parse(crate::registry::DEFAULT_FILE).unwrap_or_else(|_| Registry::empty());
        let checks = registry
            .participants
            .iter()
            .map(|p| (p.id.clone(), Ok("test".into())))
            .collect();
        Self::new(registry, checks)
    }
}

impl App {
    pub fn new(registry: Registry, checks: Checks) -> Self {
        let mut app = Self {
            // Dirty from the start, so the first tick draws the screen.
            dirty: true,
            lines: vec![],
            input: String::new(),
            registry: Registry::empty(),
            checks: Checks::new(),
            seats: vec![],
            edit_lock: None,
            scroll: 0,
            read_only: None,
            handoff: None,
            adding: None,
            focus: Focus::Input,
            selected_line: None,
            width: WIDE,
            follow_selection: true,
            pending_page: 0,
            approvals: vec![],
            approving: false,
            grants: vec![],
            threads: vec![],
            thread_pick: 0,
            show_threads: true,
            show_context: true,
            quitting: false,
            talk_on: true,
            asks: Asks::default(),
            briefed: BTreeMap::new(),
            archived: false,
            // shortcut: ids come from ulid's clock and randomness inside the app, so `update` isn't
            // fully deterministic; pass them in through an event if a test ever needs fixed ids.
            run: ulid::Ulid::generate().to_string(),
            removed: Default::default(),
            removed_names: BTreeMap::new(),
            removing: Default::default(),
            removed_unreadable: false,
            next_origin: 1,
            quit_armed: false,
            pending_g: false,
            stashed_draft: None,
            limits: BTreeMap::new(),
        };
        app.apply_registry(registry, checks, false);
        app
    }

    /// Adds a line before the first draw, e.g. startup notes.
    pub fn note(&mut self, text: String, is_error: bool) {
        let kind = if is_error {
            LineKind::Error
        } else {
            LineKind::Info
        };
        self.push("roundtable", text, kind);
    }

    /// At startup: a previous writer in this checkout may still be running (ADR 0010).
    pub fn lock_edits(&mut self, lock: EditLock) {
        let text = match &lock {
            EditLock::Crashed { text: marker, .. } => format!(
                "edits are locked: a writer never finished in this checkout and may still be \
                 running. Check nothing is editing it, then type /quiet. Its marker:\n{marker}"
            ),
            EditLock::Unknown(why) => format!(
                "edits are locked: git can't tell this checkout ({why}), so a writer elsewhere \
                 in it could be missed. Fix that, then restart."
            ),
        };
        self.push("roundtable", text, LineKind::Error);
        self.edit_lock = Some(lock);
    }

    /// How to lift the lock, for messages.
    fn unlock_hint(&self) -> &'static str {
        match self.edit_lock {
            Some(EditLock::Crashed { .. }) => "until /quiet",
            Some(EditLock::Unknown(_)) => "until the git problem is fixed and roundtable restarted",
            None => "",
        }
    }

    fn locked(&self) -> bool {
        self.edit_lock.is_some()
    }

    /// The only place state changes. No I/O here, so it is testable without a terminal.
    pub fn update(&mut self, event: Event) -> Vec<Effect> {
        if let Event::Tick = event {
            if !self.dirty {
                return vec![];
            }
            self.dirty = false;
            return vec![Effect::Redraw];
        }
        // Where the chat was actually shown: paging starts from there. Not a change to draw.
        if let Event::Viewport(shown) = event {
            self.scroll = shown.saturating_add_signed(std::mem::take(&mut self.pending_page));
            if self.scroll != shown {
                self.dirty = true;
            }
            return vec![];
        }
        self.dirty = true;
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.key(key),
            Event::Resize(width) => {
                self.width = width;
                self.leave_hidden_pane();
                vec![]
            }
            Event::Paste(text) => {
                self.focus = Focus::Input;
                self.input
                    .push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
                vec![]
            }
            Event::Key(_)
            | Event::Tick
            | Event::RegistryFileChanged
            | Event::EditorClosed(_)
            | Event::Viewport(_)
            | Event::Clock
            | Event::KeyResolved { .. }
            | Event::AskIncoming { .. } => vec![],
            Event::InputClosed(reason) => {
                // shortcut: logs from inside the app (the global subscriber); move it to the loop
                // if `update` must stay free of side effects for a test.
                tracing::error!(%reason, "terminal input closed");
                self.quit()
            }
            Event::Agent(id, event) => self.agent_event(&id, event),
            Event::Asked {
                ask,
                caller,
                to,
                prompt,
                kind,
                request,
            } => self.asked(ask, caller, to, prompt, kind, request),
            Event::Registry(Ok((registry, checks))) => self.reload(registry, checks),
            Event::Started => self.retoken(),
            Event::Registry(Err(why)) => {
                self.push(
                    "roundtable",
                    format!("models.toml not applied, the previous registry stays: {why}"),
                    LineKind::Error,
                );
                vec![]
            }
            Event::QuietDone(Ok(())) => {
                self.edit_lock = None;
                self.push("roundtable", "edits unlocked".into(), LineKind::Info);
                vec![]
            }
            Event::QuietDone(Err(why)) => {
                self.push(
                    "roundtable",
                    format!("edits are still locked: {why}"),
                    LineKind::Error,
                );
                vec![]
            }
            Event::LockEdits(lock) => {
                self.lock_edits(lock);
                vec![]
            }
            Event::Resumed {
                title,
                events,
                sessions,
                elsewhere,
            } => self.resume(title, &events, &sessions, elsewhere),
            Event::Threads(rows) => {
                self.thread_pick = self.thread_pick.min(rows.len().saturating_sub(1));
                self.threads = rows;
                vec![]
            }
            Event::HandoffEntries(entries) => self.handoff_entries(entries),
            Event::ModelList { wizard, result } => self.add_listed(wizard, result),
            Event::ModelAdded(id) => {
                self.push(
                    "roundtable",
                    format!("added {id} to models.toml"),
                    LineKind::Info,
                );
                self.test_model(&id)
            }
            Event::ModelRemoved(id) => self.removed(&id),
            Event::Compacted {
                id,
                key,
                upto,
                result,
                usage,
            } => self.compacted(&id, key, upto, result, usage),
            Event::CheckpointSaved(key) => self.checkpoint_saved(key),
            Event::HandoffSaved(key) => self.handoff_saved(key),
            Event::HandoffFailed(key) => self.handoff_failed(key),
            Event::AskSaved(key) => self.ask_saved(key),
            Event::AskFailed(key) => self.ask_failed(key),
            Event::ReplySaved(key) => self.reply_saved(key),
            Event::ReplyFailed(key) => self.reply_failed(key),
            Event::BriefFailed(id) => {
                // Not written, or not sent (no `ask` bridge): told again, and recorded, next time.
                self.briefed.remove(&id);
                if let Some(seat) = self.seat_mut(&id) {
                    seat.brief = None;
                }
                vec![]
            }
            Event::WorktreesDone {
                ids,
                failed,
                report,
            } => {
                self.push("roundtable", report, LineKind::Info);
                for id in ids {
                    if !failed.contains(&id) {
                        self.removing.remove(&id);
                    } else if self.removing.contains(&id) {
                        let why = format!(
                            "`{id}` can't be reused until `/worktrees clean {id}` succeeds"
                        );
                        self.push("roundtable", why, LineKind::Error);
                    }
                }
                vec![]
            }
            Event::Report(text) | Event::Tested(text) => {
                self.push("roundtable", text, LineKind::Info);
                vec![]
            }
            Event::Notice(text) => {
                self.push("roundtable", text, LineKind::Error);
                vec![]
            }
        }
    }

    /// The running turn's place in the transcript, for approval events.
    fn seat_link(&self, id: &str) -> Link {
        self.seats
            .iter()
            .find(|s| s.id == id)
            .map_or(Link::default(), |s| Link {
                key: 0,
                turn: s.origin,
                parent: s.delivery_key,
            })
    }

    /// A fresh key for an origin or a `Link`.
    fn next_key(&mut self) -> u64 {
        self.next_origin += 1;
        self.next_origin - 1
    }

    fn seat_mut(&mut self, id: &str) -> Option<&mut Seat> {
        self.seats.iter_mut().find(|s| s.id == id)
    }

    /// The participant as the running turn knew it (see `Seat::turn_identity`).
    fn turn_party(&self, id: &str) -> Party {
        let identity = self
            .seats
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.turn_identity.clone())
            .or_else(|| self.registry.get(id).map(|p| p.identity.clone()));
        Party {
            id: id.into(),
            identity,
        }
    }

    fn party(&self, id: &str) -> Party {
        Party {
            id: id.into(),
            identity: self.registry.get(id).map(|p| p.identity.clone()),
        }
    }

    fn push(&mut self, who: &str, text: String, kind: LineKind) {
        self.lines.push(ChatLine {
            who: who.into(),
            text,
            kind,
            expanded: false,
        });
    }
}

fn user() -> Party {
    Party {
        id: "user".into(),
        identity: None,
    }
}

/// `/model add`'s suggested id (ADR 0022): the model's last path part, lowercase, runs of
/// anything else as one `-` (`meta/Llama3:8b` → `llama3-8b`).
fn suggest_id(model: &str) -> String {
    let base = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    let mut id = String::new();
    for c in base.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.ends_with('-') && !id.is_empty() {
            id.push('-');
        }
    }
    id.trim_end_matches('-').to_string()
}

fn router() -> Party {
    Party {
        id: "router".into(),
        identity: None,
    }
}

fn record(
    from: Party,
    to: Vec<Party>,
    kind: transcript::Kind,
    payload: serde_json::Value,
) -> Effect {
    Effect::Record {
        event: NewEvent {
            turn: None,
            parent: None,
            from,
            to,
            kind,
            payload,
            tokens_in: None,
            tokens_out: None,
        },
        durable: false,
        link: Link::default(),
    }
}

/// A registry change, logged as a `status` event (ADR 0011).
fn status(text: String) -> Effect {
    record(
        router(),
        vec![],
        transcript::Kind::Status,
        json!({ "registry": text }),
    )
}

impl Effect {
    fn durable(self) -> Self {
        match self {
            Effect::Record { event, link, .. } => Effect::Record {
                event,
                durable: true,
                link,
            },
            other => other,
        }
    }

    fn linked(self, link: Link) -> Self {
        match self {
            Effect::Record { event, durable, .. } => Effect::Record {
                event,
                durable,
                link,
            },
            other => other,
        }
    }
}

// The feature parts of `impl App` (ADR 0037, step 4): each file is one feature.
mod approvals;
mod asks;
mod compaction;
mod handoff;
mod keys;
mod models;
mod slash;
mod threads;
mod turns;
mod views;

pub use threads::threads_report;
pub use views::usage_report;

#[cfg(test)]
mod tests;
