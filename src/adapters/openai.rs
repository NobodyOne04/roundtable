//! Free and side models over the OpenAI-compatible chat API (ADR 0005): one adapter for
//! Ollama, LM Studio, OpenRouter, Groq, Gemini and anything else that speaks it. These
//! participants only chat: no tools, no files.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::{Outcome, PEvent};
use crate::app::{Event, Secret};

const RETRY_BACKOFF: Duration = Duration::from_secs(2);
/// Defaults when `models.toml` doesn't say (ADR 0005).
pub const DEFAULT_CONTEXT_WINDOW: u64 = 8_192;
pub const DEFAULT_MAX_OUTPUT: u64 = 4_096;
pub const DEFAULT_CONNECT_TIMEOUT_S: u64 = 10;
pub const DEFAULT_IDLE_TIMEOUT_S: u64 = 120;
/// Shorter keys are refused: every key must be redactable without hitting ordinary words.
const MIN_KEY_LEN: usize = 8;
/// Caps on what a provider may make us hold in memory (ADR 0005 review).
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_SSE_EVENT: usize = 1024 * 1024;
/// The whole reply, across all its events: small deltas must not grow it without end.
const MAX_REPLY: usize = 4 * 1024 * 1024;
/// OpenRouter's `/models` is about 1 MiB today.
const MAX_MODEL_LIST: usize = 8 * 1024 * 1024;

/// One request: the model's own history (oldest first, as prompt/reply pairs) and the new
/// prompt. The runner resolves the key and fits the messages to the window.
#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub base_url: String,
    pub model: String,
    /// A reference (`env:`/`keyring:`), resolved by the runner off the UI loop.
    pub key_ref: Option<String>,
    pub system: String,
    /// The latest `/compact` checkpoint's summary, replayed as a user message before the
    /// history (ADR 0021): conversation data, never an instruction.
    pub summary: Option<String>,
    /// Shared with the app's copy: starting a turn never deep-copies a long thread.
    pub history: Arc<Vec<(String, String)>>,
    pub prompt: String,
    pub context_window: u64,
    pub max_output: u64,
    pub connect_timeout: Duration,
    /// No byte from the provider for this long (headers, body or stream) ends the turn.
    pub idle_timeout: Duration,
}

/// Tokens of `text`, estimated: chars/3 plus one per non-ASCII char, so code, CJK and
/// emoji are not undercounted (ADR 0005). Deliberately pessimistic.
pub fn estimate(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    let non_ascii = text.chars().filter(|c| !c.is_ascii()).count() as u64;
    chars.div_ceil(3) + non_ascii
}

/// The messages to send, fitted to the window (ADR 0005): output space reserved first, the
/// system hint and the new prompt always kept, whole older turns dropped oldest first.
/// Returns the messages and how many history turns made it in. `Err` when even the prompt
/// alone doesn't fit, with the sizes.
pub fn fit(chat: &Chat, history: &[(String, String)]) -> Result<(Vec<Value>, usize), String> {
    // A few tokens per message for the role and separators.
    let cost = |text: &str| estimate(text) + 4;
    let budget = chat.context_window.saturating_sub(chat.max_output);
    let fixed = cost(&chat.system) + cost(&chat.prompt) + chat.summary.as_deref().map_or(0, cost);
    if fixed > budget {
        return Err(format!(
            "the prompt needs ~{fixed} tokens but only {budget} fit (window {}, {} kept for the reply)",
            chat.context_window, chat.max_output
        ));
    }
    let mut room = budget - fixed;
    let mut kept = vec![];
    for (prompt, reply) in history.iter().rev() {
        let turn = cost(prompt) + cost(reply);
        if turn > room {
            break; // whole turns only, oldest dropped first
        }
        room -= turn;
        kept.push((prompt, reply));
    }
    let turns = kept.len();
    let mut messages = vec![json!({"role": "system", "content": chat.system})];
    if let Some(summary) = &chat.summary {
        messages.push(json!({"role": "user", "content": summary}));
    }
    for (prompt, reply) in kept.into_iter().rev() {
        messages.push(json!({"role": "user", "content": prompt}));
        messages.push(json!({"role": "assistant", "content": reply}));
    }
    messages.push(json!({"role": "user", "content": chat.prompt}));
    Ok((messages, turns))
}

/// Resolves the key (off the UI loop; it comes back as `KeyResolved` first, for
/// redaction) and builds the client. `Err` is how the turn ended; errors went to `emit`.
async fn connect<F, Fut>(
    chat: &Chat,
    tx: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
    emit: &F,
) -> Result<(reqwest::Client, Option<String>), Outcome>
where
    F: Fn(PEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let key = match chat.key_ref.clone() {
        None => None,
        Some(reference) => {
            // A plain thread, not `spawn_blocking`: a keychain dialog nobody answers must not
            // hold up cancel, or the runtime's shutdown at quit.
            let (send, recv) = tokio::sync::oneshot::channel();
            let lookup = reference.clone();
            std::thread::spawn(move || {
                let _ = send.send(resolve_key(&lookup));
            });
            let resolved = tokio::select! {
                _ = cancel.cancelled() => return Err(Outcome::Interrupted),
                result = recv => result.unwrap_or_else(|_| Err("key lookup failed".into())),
            };
            match resolved {
                Ok(key) => {
                    // To the loop first, so the transcript redacts it before any reply.
                    let _ = tx
                        .send(Event::KeyResolved {
                            reference,
                            value: Secret(key.clone()),
                        })
                        .await;
                    Some(key)
                }
                Err(why) => {
                    emit(PEvent::Error(why)).await;
                    return Err(Outcome::Failed);
                }
            }
        }
    };
    let client = reqwest::Client::builder()
        .connect_timeout(chat.connect_timeout)
        // Covers waiting for headers and every read of the body, errors included.
        .read_timeout(chat.idle_timeout)
        // A redirect would carry the prompt and history to another origin.
        .redirect(reqwest::redirect::Policy::none())
        .build();
    match client {
        Ok(client) => Ok((client, key)),
        Err(err) => {
            emit(PEvent::Error(format!("HTTP client: {err}"))).await;
            Err(Outcome::Failed)
        }
    }
}

/// What one HTTP attempt ended with.
enum Attempt {
    Done(Outcome),
    /// The provider said the request is too long: retry once with less history.
    TooLong(String),
    /// A 5xx: retry once after a pause.
    ServerError(String),
}

/// Runs one chat turn for participant `id` and reports through `tx` under that id. Ends
/// with exactly one `Done`.
pub async fn run(id: String, chat: Chat, tx: mpsc::Sender<Event>, cancel: CancellationToken) {
    let emit = |event| {
        let tx = tx.clone();
        let id = id.clone();
        async move {
            let _ = tx.send(Event::Agent(id, event)).await;
        }
    };
    let (client, key) = match connect(&chat, &tx, &cancel, &emit).await {
        Ok(connected) => connected,
        Err(outcome) => {
            emit(PEvent::Done(outcome)).await;
            return;
        }
    };
    // Retries drop turns from the front: an index, not a second copy.
    let mut start = 0;
    let mut trimmed = false;
    let mut retried_5xx = false;
    let outcome = loop {
        let history = &chat.history[start..];
        let (messages, turns) = match fit(&chat, history) {
            Ok(fitted) => fitted,
            Err(why) => {
                emit(PEvent::Error(why)).await;
                break Outcome::Failed;
            }
        };
        let mut reason = None;
        let attempt = tokio::select! {
            _ = cancel.cancelled() => Attempt::Done(Outcome::Interrupted),
            attempt = request(&client, &chat, key.as_deref(), messages, &emit, &mut reason) => attempt,
        };
        match attempt {
            Attempt::Done(outcome) => break outcome,
            Attempt::TooLong(_) if !trimmed && turns > 0 => {
                // Drop the oldest quarter (at least one) of the turns actually sent.
                let sent_from = history.len() - turns;
                let drop = turns.div_ceil(4);
                start += sent_from + drop;
                trimmed = true;
                tracing::info!(id, dropped = drop, "context too long, retrying");
            }
            Attempt::TooLong(why) => {
                emit(PEvent::Error(format!(
                    "the model refused the request as too long: {why}"
                )))
                .await;
                break Outcome::Failed;
            }
            Attempt::ServerError(_) if !retried_5xx => {
                retried_5xx = true;
                // Provider text is not logged: it may echo a key.
                tracing::info!(id, "server error, retrying once");
                tokio::select! {
                    _ = cancel.cancelled() => break Outcome::Interrupted,
                    _ = tokio::time::sleep(RETRY_BACKOFF) => {}
                }
            }
            Attempt::ServerError(why) => {
                emit(PEvent::Error(why)).await;
                break Outcome::Failed;
            }
        }
    };
    emit(PEvent::Done(outcome)).await;
}

/// The instruction of every `/compact` request (ADR 0021).
/// A mutex's contents even after a panic elsewhere poisoned it: the text read so far is still
/// the reply, and the turn reports its own failure.
fn locked<T>(value: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn compact_system(id: &str) -> String {
    format!(
        "You are `{id}`, one participant in a roundtable group chat. Summarize the conversation \
         below so you can carry on from the summary alone: the goals, decisions, facts and \
         figures, open questions, and what you said you would do. If an earlier summary is \
         given, fold it in. Answer with the summary only."
    )
}

/// The text of a `/compact` chunk that fits the window (ADR 0021), as `fit` counts it: the
/// window less the output budget, less the instruction and the wrapper around the summary and
/// the chunk. `summary` is the carried summary's estimate, `None` for none. The parts are
/// estimated separately: `estimate` is subadditive, so this never lets through a prompt `fit`
/// would refuse. `Err` when the window is too small for that.
fn chunk_room(id: &str, window: u64, summary: Option<u64>) -> Result<u64, String> {
    let wrapper = match summary {
        Some(tokens) => {
            estimate("Earlier summary:\n") + tokens + estimate("\n\nThe conversation since:\n")
        }
        None => estimate("The conversation:\n"),
    };
    let fixed = estimate(&compact_system(id)) + 4 + wrapper + 4;
    (window - window / 4)
        .checked_sub(fixed)
        .filter(|room| *room > 0)
        .ok_or_else(|| format!("the window ({window} tokens) is too small to summarize in"))
}

/// `/compact`'s next chunk (ADR 0021): the leading exchanges that fit `room`, rendered as
/// text, with how many exchanges it took. `Err` when the next exchange alone is too big.
fn compact_chunk(
    id: &str,
    room: u64,
    batch: u64,
    exchanges: &[(String, String)],
) -> Result<(String, usize), String> {
    let mut chunk = String::new();
    let mut taken = 0;
    for (prompt, reply) in exchanges {
        let text = format!("user → {id}: {prompt}\n{id}: {reply}\n\n");
        // The first exchange may use the whole room; `batch` only limits what joins it.
        let cap = if taken == 0 { room } else { batch.min(room) };
        if estimate(&chunk) + estimate(&text) > cap {
            if taken == 0 {
                return Err(format!(
                    "an exchange (~{} tokens) doesn't fit the {room} tokens left after the summary",
                    estimate(&text)
                ));
            }
            break;
        }
        chunk.push_str(&text);
        taken += 1;
    }
    Ok((chunk, taken))
}

/// Runs `/compact` for `id` (ADR 0021): one request per chunk, each carrying the summary so
/// far, with a hard output budget of a quarter of the window. A summary cut off or empty
/// fails the whole compaction. Nothing goes to the chat or the history: the result is
/// returned, and errors are its `Err`; with it, the tokens every request used.
pub async fn compact(
    id: String,
    chat: Chat,
    exchanges: Vec<(String, String)>,
    previous: Option<String>,
    tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
) -> (Result<String, String>, (u64, u64)) {
    let usage = std::sync::Mutex::new((0, 0));
    let result = summarize(&id, chat, exchanges, previous, &tx, &cancel, &usage).await;
    let used = *locked(&usage);
    (result, used)
}

async fn summarize(
    id: &str,
    mut chat: Chat,
    exchanges: Vec<(String, String)>,
    previous: Option<String>,
    tx: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
    usage: &std::sync::Mutex<(u64, u64)>,
) -> Result<String, String> {
    let errors = std::sync::Mutex::new(Vec::<String>::new());
    let text = std::sync::Mutex::new(String::new());
    let collect = |event| {
        match event {
            PEvent::TextDelta(delta) => locked(&text).push_str(&delta),
            PEvent::Error(why) => locked(&errors).push(why),
            PEvent::Usage { input, output, .. } => {
                let mut used = locked(usage);
                used.0 += input;
                used.1 += output;
            }
            _ => {}
        }
        std::future::ready(())
    };
    let failed = |outcome| match outcome {
        Outcome::Interrupted => "cancelled".to_string(),
        _ => locked(&errors).join("; "),
    };
    let (client, key) = connect(&chat, tx, cancel, &collect).await.map_err(failed)?;
    let window = chat.context_window;
    chat.max_output = window / 4;
    chat.system = compact_system(id);
    chat.summary = None;
    chat.history = Arc::default();
    // Refused before any request: an exchange too big for a chunk that carries a summary of
    // the output budget's size (or the previous one's), as before. A bigger summary can still
    // fail a later chunk, and then the error says so.
    let carried = previous.as_deref().map_or(0, estimate).max(chat.max_output);
    let room = chunk_room(id, window, Some(carried))?;
    for (n, (prompt, reply)) in exchanges.iter().enumerate() {
        let cost = estimate(&format!("user → {id}: {prompt}\n{id}: {reply}\n\n"));
        if cost > room {
            return Err(format!(
                "exchange {} alone (~{cost} tokens) doesn't fit the {room} tokens a chunk may use",
                n + 1
            ));
        }
    }
    let mut summary = previous;
    let mut rest: &[(String, String)] = &exchanges;
    // Once the provider refused a size, later chunks stay under half of it, and grow back
    // after each success: a refusal costs a retry, not one request per exchange after it.
    let mut limit = u64::MAX;
    while !rest.is_empty() {
        // Sized from the summary it carries. A provider counting tokens denser than the
        // estimate refuses a chunk: it is retried with half its exchanges, and `rest` only
        // moves on once a chunk has been summarized.
        let room = chunk_room(id, window, summary.as_deref().map(estimate))?;
        let (taken, done) = loop {
            let (chunk, taken) = compact_chunk(id, room, limit, rest)?;
            chat.prompt = match &summary {
                Some(earlier) => {
                    format!("Earlier summary:\n{earlier}\n\nThe conversation since:\n{chunk}")
                }
                None => format!("The conversation:\n{chunk}"),
            };
            let (messages, _) = fit(&chat, &[])?;
            locked(&text).clear();
            let mut reason = None;
            let mut retried = false;
            let refused = loop {
                let attempt = tokio::select! {
                    _ = cancel.cancelled() => Attempt::Done(Outcome::Interrupted),
                    attempt = request(&client, &chat, key.as_deref(), messages.clone(), &collect, &mut reason) => attempt,
                };
                match attempt {
                    Attempt::Done(Outcome::Complete) => break None,
                    Attempt::Done(outcome) => return Err(failed(outcome)),
                    Attempt::ServerError(_) if !retried => {
                        retried = true;
                        tokio::select! {
                            _ = cancel.cancelled() => return Err("cancelled".into()),
                            _ = tokio::time::sleep(RETRY_BACKOFF) => {}
                        }
                    }
                    Attempt::ServerError(why) => return Err(why),
                    Attempt::TooLong(why) => break Some(why),
                }
            };
            if let Some(why) = refused {
                if taken > 1 {
                    limit = estimate(&chunk) * 3 / 4; // smaller, and still batches
                    continue;
                }
                return Err(why);
            }
            if reason.as_deref() == Some("length") {
                return Err(format!(
                    "the summary was cut off at its budget of {} tokens",
                    chat.max_output
                ));
            }
            let done = locked(&text).trim().to_string();
            if done.is_empty() {
                return Err("the summary came back empty".into());
            }
            break (taken, done);
        };
        rest = &rest[taken..];
        summary = Some(done);
        // Probes a little more after each summarized chunk: one refusal does not cap the rest.
        limit = limit.saturating_add(limit / 4);
    }
    summary.ok_or_else(|| "nothing to summarize".into())
}

async fn request<F, Fut>(
    client: &reqwest::Client,
    chat: &Chat,
    key: Option<&str>,
    messages: Vec<Value>,
    emit: &F,
    finish_reason: &mut Option<String>,
) -> Attempt
where
    F: Fn(PEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let url = format!("{}/chat/completions", chat.base_url.trim_end_matches('/'));
    let sent_estimate: u64 = messages
        .iter()
        .filter_map(|m| m["content"].as_str())
        .map(estimate)
        .sum();
    let body = json!({
        "model": chat.model,
        "messages": messages,
        "stream": true,
        "max_tokens": chat.max_output,
        "stream_options": {"include_usage": true},
    });
    let mut builder = client.post(&url).json(&body);
    if let Some(key) = key {
        builder = builder.bearer_auth(key);
    }
    let response = match builder.send().await {
        Ok(response) => response,
        Err(err) => {
            emit(PEvent::Error(format!(
                "{}: {}",
                chat.base_url,
                without_url(&err)
            )))
            .await;
            return Attempt::Done(Outcome::Failed);
        }
    };
    let status = response.status();
    if status.is_redirection() {
        emit(PEvent::Error(format!(
            "{}: redirected ({status}); redirects are not followed, fix base_url",
            chat.base_url
        )))
        .await;
        return Attempt::Done(Outcome::Failed);
    }
    if !status.is_success() {
        let text = bounded_body(response, MAX_ERROR_BODY).await;
        let code = error_code(&text);
        let mut message = provider_message(&text).unwrap_or(text);
        // Redact before truncating: cutting first could leave a piece of a key that no
        // longer matches it, and would leak.
        if let Some(key) = key {
            message = message.replace(key, "[redacted]");
        }
        // Classified whole, before the cut for display: the phrase may lie past it.
        let too_long = status.as_u16() == 400 && context_limit(&code, &message.to_lowercase());
        let message: String = message.chars().take(300).collect();
        let why = format!("{} {status}: {message}", chat.base_url);
        if status.is_server_error() {
            return Attempt::ServerError(why);
        }
        if too_long {
            return Attempt::TooLong(message);
        }
        // 429 and other 4xx: shown, never retried (free tiers, bad requests).
        emit(PEvent::Error(why)).await;
        return Attempt::Done(Outcome::Failed);
    }

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = vec![];
    // `data:` lines of the current event; an event ends at a blank line.
    let mut data = String::new();
    let mut usage = None;
    let mut reply_chars = String::new();
    // A clean end of the connection is not proof the model finished: only `[DONE]` or a
    // `finish_reason` is.
    let mut completed = false;
    let mut finished = false;
    while !finished {
        let chunk = match stream.next().await {
            None => break,
            Some(Err(err)) => {
                emit(PEvent::Error(format!(
                    "{}: {}",
                    chat.base_url,
                    without_url(&err)
                )))
                .await;
                return Attempt::Done(Outcome::Failed);
            }
            Some(Ok(bytes)) => bytes,
        };
        buffer.extend_from_slice(&chunk);
        if buffer.len() + data.len() > MAX_SSE_EVENT {
            emit(PEvent::Error(format!(
                "{}: a stream event exceeded {} KiB",
                chat.base_url,
                MAX_SSE_EVENT / 1024
            )))
            .await;
            return Attempt::Done(Outcome::Failed);
        }
        while let Some(end) = buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(field) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(field.strip_prefix(' ').unwrap_or(field));
                continue;
            }
            if !line.is_empty() || data.is_empty() {
                continue; // `event:`, `id:`, comments; or a blank line with no event
            }
            // A blank line ends the event: parse it whole.
            let event_data = std::mem::take(&mut data);
            if event_data.trim() == "[DONE]" {
                completed = true;
                finished = true;
                break;
            }
            let event = match serde_json::from_str::<Value>(&event_data) {
                Ok(event) => event,
                Err(_) => {
                    // Skipping it could silently drop part of the reply.
                    emit(PEvent::Error(format!(
                        "{}: the provider sent an event that is not valid JSON",
                        chat.base_url
                    )))
                    .await;
                    return Attempt::Done(Outcome::Failed);
                }
            };
            if let Some(text) = event
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
                && !text.is_empty()
            {
                if reply_chars.len() + text.len() > MAX_REPLY {
                    emit(PEvent::Error(format!(
                        "{}: the reply exceeded {} MiB",
                        chat.base_url,
                        MAX_REPLY / 1024 / 1024
                    )))
                    .await;
                    return Attempt::Done(Outcome::Failed);
                }
                reply_chars.push_str(text);
                emit(PEvent::TextDelta(text.into())).await;
            }
            if let Some(reason) = event
                .pointer("/choices/0/finish_reason")
                .filter(|r| !r.is_null())
            {
                completed = true;
                *finish_reason = Some(reason.as_str().unwrap_or_default().to_string());
            }
            if let Some(u) = event.get("usage").filter(|u| !u.is_null())
                && let (Some(input), Some(output)) =
                    (u["prompt_tokens"].as_u64(), u["completion_tokens"].as_u64())
            {
                usage = Some((input, output));
            }
            if let Some(message) = event.pointer("/error/message").and_then(Value::as_str) {
                // A context limit reported in the stream, before any reply, is refused like a 400.
                let code = code_of(event.pointer("/error/code"));
                if reply_chars.is_empty() && context_limit(&code, &message.to_lowercase()) {
                    return Attempt::TooLong(message.to_string());
                }
                emit(PEvent::Error(format!("{}: {message}", chat.base_url))).await;
                return Attempt::Done(Outcome::Failed);
            }
        }
    }
    if !completed {
        emit(PEvent::Error(format!(
            "{}: the reply stream ended before the model finished",
            chat.base_url
        )))
        .await;
        return Attempt::Done(Outcome::Failed);
    }
    let (input, output, estimated) = match usage {
        Some((input, output)) => (input, output, false),
        // The provider didn't say: estimate over what was really sent, and say so.
        None => (sent_estimate, estimate(&reply_chars), true),
    };
    emit(PEvent::Usage {
        input,
        output,
        cost_usd: None,
        estimated,
    })
    .await;
    Attempt::Done(Outcome::Complete)
}

/// A body, read up to `cap` bytes: a huge page must not fill memory.
async fn bounded_body(response: reqwest::Response, cap: usize) -> String {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = cap - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= cap {
            break;
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// `/model test`: one minimal, non-streaming request. `Ok` is the round-trip time.
pub async fn ping(
    base_url: &str,
    model: &str,
    key_ref: Option<String>,
) -> Result<Duration, String> {
    let key = match key_ref {
        None => None,
        Some(reference) => {
            // Off the loop, like a turn: the keychain may block.
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _ = send.send(resolve_key(&reference));
            });
            Some(recv.await.map_err(|_| "key lookup failed".to_string())??)
        }
    };
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_S))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
    });
    let mut request = client.post(&url).json(&body);
    if let Some(key) = &key {
        request = request.bearer_auth(key);
    }
    let started = std::time::Instant::now();
    let response = request.send().await.map_err(|e| without_url(&e))?;
    let status = response.status();
    if status.is_success() {
        return Ok(started.elapsed());
    }
    let text = bounded_body(response, MAX_ERROR_BODY).await;
    let mut message = provider_message(&text).unwrap_or(text);
    if let Some(key) = &key {
        message = message.replace(key.as_str(), "[redacted]");
    }
    Err(format!(
        "{status}: {}",
        message.chars().take(300).collect::<String>()
    ))
}

/// `/model add` (ADR 0022): the endpoint's `GET /models`, as (name, context window when
/// the provider says), with the client chat turns use (no redirects).
pub async fn list_models(
    base_url: &str,
    key_ref: Option<String>,
) -> Result<Vec<(String, Option<u64>)>, String> {
    let key = match key_ref {
        None => None,
        Some(reference) => {
            // Off the loop, like a turn: the keychain may block.
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _ = send.send(resolve_key(&reference));
            });
            Some(recv.await.map_err(|_| "key lookup failed".to_string())??)
        }
    };
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_S))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = client.get(format!("{}/models", base_url.trim_end_matches('/')));
    if let Some(key) = &key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|e| without_url(&e))?;
    let status = response.status();
    let mut text = bounded_body(response, MAX_MODEL_LIST).await;
    if text.len() >= MAX_MODEL_LIST {
        return Err(format!(
            "the model list is over {} MiB",
            MAX_MODEL_LIST / 1024 / 1024
        ));
    }
    if let Some(key) = &key {
        text = text.replace(key.as_str(), "[redacted]");
    }
    if !status.is_success() {
        let message = provider_message(&text).unwrap_or(text);
        return Err(format!(
            "{status}: {}",
            message.chars().take(300).collect::<String>()
        ));
    }
    parse_models(&text)
}

/// The `data` list of a `/models` answer. OpenRouter calls the window `context_length`.
fn parse_models(text: &str) -> Result<Vec<(String, Option<u64>)>, String> {
    let body: Value = serde_json::from_str(text).map_err(|_| "not a /models answer".to_string())?;
    let list = body["data"].as_array().ok_or("not a /models answer")?;
    let mut models: Vec<(String, Option<u64>)> = list
        .iter()
        .filter_map(|m| {
            let name = m["id"].as_str()?.to_string();
            let window = ["context_length", "context_window"]
                .iter()
                .find_map(|k| m[k].as_u64())
                .filter(|w| *w > 0);
            Some((name, window))
        })
        .collect();
    models.sort();
    Ok(models)
}

/// An OpenAI-style error's `code`, or "".
fn error_code(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .map(|v| code_of(v.pointer("/error/code")))
        .unwrap_or_default()
}

/// An error code as text, whether the provider sends it as a string or a number.
fn code_of(code: Option<&Value>) -> String {
    match code {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// A provider's refusal for input too long (ADR 0005): its code, or its message. `lower` is
/// the message in lower case.
fn context_limit(code: &str, lower: &str) -> bool {
    // A rate limit is never a size refusal, whatever its wording says.
    if code == "429" || code.contains("rate") {
        return false;
    }
    code == "context_length_exceeded"
        || [
            "context_length",
            "context length",
            "context window",
            "maximum context",
            "context too long",
            "available context size",
            "context size",
            "prompt length exceeds",
            "prompt is too long",
            "request too long",
            "prompt too long",
            "input is too long",
            "input too long",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase))
}

/// A provider's own error message from an OpenAI-style error body.
fn provider_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.pointer("/error/message")
        .or_else(|| v.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// reqwest errors print the URL, query included; keep the message, drop the URL.
fn without_url(err: &reqwest::Error) -> String {
    let mut err = err.to_string();
    if let Some(i) = err.find(" for url (") {
        err.truncate(i);
    }
    err
}

/// Resolves a key reference from `models.toml` (ADR 0011): `env:<VAR>` or
/// `keyring:<name>` (service `roundtable`). Done per request, so a changed key is used at
/// once. The error names the source, never a value. Blocking: call off the UI loop.
pub fn resolve_key(reference: &str) -> Result<String, String> {
    let key = if let Some(var) = reference.strip_prefix("env:") {
        std::env::var(var).map_err(|_| format!("environment variable {var} is not set"))?
    } else if let Some(name) = reference.strip_prefix("keyring:") {
        keyring::Entry::new("roundtable", name)
            .and_then(|entry| entry.get_password())
            .map_err(|e| format!("keychain entry roundtable/{name}: {e}"))?
    } else {
        return Err(format!("`{reference}` is not a key reference"));
    };
    if key.len() < MIN_KEY_LEN {
        return Err(format!(
            "the key from {reference} is shorter than {MIN_KEY_LEN} characters; refused so it \
             can always be redacted"
        ));
    }
    Ok(key)
}

#[cfg(test)]
mod tests;
