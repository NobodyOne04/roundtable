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
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn chat(history: Vec<(&str, &str)>, window: u64) -> Chat {
        Chat {
            base_url: String::new(),
            model: "m".into(),
            key_ref: None,
            system: "sys".into(),
            summary: None,
            history: Arc::new(
                history
                    .into_iter()
                    .map(|(a, b)| (a.into(), b.into()))
                    .collect(),
            ),
            prompt: "now".into(),
            context_window: window,
            max_output: 10,
            connect_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn estimates_are_pessimistic_for_non_ascii() {
        assert_eq!(estimate("abcdef"), 2);
        assert_eq!(estimate("日本語"), 1 + 3);
        assert_eq!(estimate(""), 0);
    }

    #[test]
    fn fitting_keeps_system_and_prompt_and_drops_oldest_whole_turns() {
        let c = chat(
            vec![("old q", "old a"), ("new q", "new a")],
            10 + 5 + 5 + 7 + 7,
        );
        let (messages, turns) = fit(&c, &c.history).unwrap();
        let texts: Vec<&str> = messages
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["sys", "new q", "new a", "now"],
            "only the newest turn fits"
        );
        assert_eq!(turns, 1);
        let roomy = chat(vec![("old q", "old a"), ("new q", "new a")], 1000);
        assert_eq!(fit(&roomy, &roomy.history).unwrap().0.len(), 6);
        let tiny = chat(vec![], 12);
        assert!(fit(&tiny, &[]).unwrap_err().contains("only 2 fit"));
    }

    #[test]
    fn the_summary_goes_after_the_system_message_and_always_counts() {
        let mut c = chat(vec![("q", "a")], 1_000);
        c.summary = Some("summary of the conversation so far (by m): S".into());
        let (messages, turns) = fit(&c, &c.history).unwrap();
        assert_eq!(turns, 1);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        assert!(messages[1]["content"].as_str().unwrap().ends_with(": S"));
        c.summary = Some("x".repeat(3_000));
        assert!(fit(&c, &c.history).is_err(), "never dropped to make room");
    }

    #[test]
    fn compact_chunks_keep_order_and_refuse_what_cannot_fit() {
        let ex = |n: usize| (format!("q{n}"), "a".repeat(300));
        let exchanges: Vec<(String, String)> = (0..6).map(ex).collect();
        let room = chunk_room("m", 1_000, None).unwrap();
        let mut rest = &exchanges[..];
        let mut chunks = vec![];
        while !rest.is_empty() {
            let (chunk, taken) = compact_chunk("m", room, room, rest).unwrap();
            chunks.push(chunk);
            rest = &rest[taken..];
        }
        assert!(chunks.len() > 1, "{chunks:?}");
        let joined: String = chunks.concat();
        let order: Vec<usize> = (0..6)
            .map(|n| joined.find(&format!("q{n}")).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "chronological");
        let huge = vec![("q".to_string(), "a".repeat(3_000))];
        assert!(compact_chunk("m", room, room, &huge).is_err());
        assert!(chunk_room("m", 100, None).is_err(), "no room at all");
    }

    #[test]
    fn model_lists_come_with_a_window_when_the_provider_says() {
        let text = r#"{"data": [{"id": "b/x", "context_length": 32768}, {"id": "a:8b", "context_length": 0}, {"no": 1}]}"#;
        assert_eq!(
            parse_models(text).unwrap(),
            [("a:8b".to_string(), None), ("b/x".to_string(), Some(32768))]
        );
        assert!(parse_models("<html>").is_err());
    }

    #[test]
    fn keys_resolve_from_env_and_never_from_text() {
        // SAFETY: variables only this test reads.
        unsafe {
            std::env::set_var("ROUNDTABLE_TEST_KEY", "sekret-12345");
            std::env::set_var("ROUNDTABLE_SHORT_KEY", "abc");
        }
        assert_eq!(
            resolve_key("env:ROUNDTABLE_TEST_KEY").unwrap(),
            "sekret-12345"
        );
        assert!(
            resolve_key("env:ROUNDTABLE_NO_SUCH_VAR")
                .unwrap_err()
                .contains("not set")
        );
        assert!(
            resolve_key("env:ROUNDTABLE_SHORT_KEY")
                .unwrap_err()
                .contains("shorter")
        );
        assert!(resolve_key("sk-literal").is_err());
    }

    /// A fake provider: answers each connection with the next canned response and hands
    /// back the request bodies and authorization headers it got.
    async fn fake(
        responses: Vec<String>,
    ) -> (String, tokio::task::JoinHandle<Vec<(Value, String)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let mut got = vec![];
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![];
                let mut buf = [0u8; 65536];
                let (body, auth) = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some(split) = text.find("\r\n\r\n") {
                        let header = |name: &str| {
                            text.lines().find_map(|l| {
                                let lower = l.to_lowercase();
                                lower
                                    .strip_prefix(&format!("{name}:"))
                                    .map(|v| v.trim().to_string())
                            })
                        };
                        let length: usize = header("content-length")
                            .map(|v| v.parse().unwrap())
                            .unwrap_or(0);
                        if request.len() >= split + 4 + length {
                            let body =
                                serde_json::from_slice(&request[split + 4..split + 4 + length])
                                    .unwrap();
                            break (body, header("authorization").unwrap_or_default());
                        }
                    }
                };
                got.push((body, auth));
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            got
        });
        (url, handle)
    }

    fn sse(lines: &[&str]) -> String {
        let body: String = lines.iter().map(|l| format!("data: {l}\n\n")).collect();
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}"
        )
    }

    fn status(code: u16, message: &str) -> String {
        let body = json!({"error": {"message": message}}).to_string();
        format!(
            "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    async fn run_chat(c: Chat) -> Vec<PEvent> {
        let (tx, mut rx) = mpsc::channel(64);
        tokio::spawn(run("llama".into(), c, tx, CancellationToken::new()));
        let mut events = vec![];
        while let Some(event) = rx.recv().await {
            let Event::Agent(_, event) = event else {
                continue; // KeyResolved goes to the loop, not the chat
            };
            let done = matches!(event, PEvent::Done(_));
            events.push(event);
            if done {
                break;
            }
        }
        events
    }

    fn summary(text: &str, reason: &str) -> String {
        let delta = json!({"choices": [{"delta": {"content": text}}]}).to_string();
        let end = json!({"choices": [{"delta": {}, "finish_reason": reason}]}).to_string();
        sse(&[&delta, &end, "[DONE]"])
    }

    async fn run_compact(
        responses: Vec<String>,
        exchanges: Vec<(String, String)>,
    ) -> (Result<String, String>, Vec<Value>) {
        let (url, server) = fake(responses).await;
        let mut c = chat(vec![], 1_000);
        c.base_url = url;
        let (tx, _rx) = mpsc::channel(64);
        let result = compact(
            "m".into(),
            c,
            exchanges,
            Some("S0".into()),
            tx,
            CancellationToken::new(),
        )
        .await;
        server.abort();
        let sent = server
            .await
            .map(|got| got.into_iter().map(|g| g.0).collect());
        (result.0, sent.unwrap_or_default())
    }

    #[test]
    fn a_context_limit_is_its_code_or_its_wording_and_a_timeout_is_not() {
        assert!(context_limit(
            "context_length_exceeded",
            "Input is too long"
        ));
        assert!(context_limit("", "maximum context length is 8192 tokens"));
        assert!(context_limit(
            "",
            "the request exceeds the available context size"
        ));
        assert!(!context_limit("", "request took too long"), "a timeout");
        assert!(context_limit("", "request too long"));
        assert!(
            !context_limit("429", "context window exceeded: slow down"),
            "a rate limit"
        );
        assert!(context_limit(
            "",
            "Prompt length exceeds the model's context size"
        ));
        assert!(!context_limit("", "context canceled"));
        assert_eq!(
            error_code(r#"{"error":{"code":"context_length_exceeded"}}"#),
            "context_length_exceeded"
        );
        assert_eq!(error_code("<html>"), "");
    }

    #[test]
    fn a_compact_chunk_is_never_refused_by_fit() {
        let exchanges: Vec<(String, String)> = (0..40)
            .map(|n| (format!("q{n}"), "lorem ipsum dolor ".repeat(20)))
            .collect();
        let summary = "S".repeat(300);
        for (window, earlier) in [(2_000, Some(summary.as_str())), (4_000, None)] {
            let room = chunk_room("m", window, earlier.map(estimate)).unwrap();
            let (chunk, taken) = compact_chunk("m", room, room, &exchanges).unwrap();
            assert!(taken > 0 && taken < exchanges.len(), "{taken} taken");
            let mut c = chat(vec![], window);
            c.max_output = window / 4;
            c.system = compact_system("m");
            c.prompt = match earlier {
                Some(s) => format!("Earlier summary:\n{s}\n\nThe conversation since:\n{chunk}"),
                None => format!("The conversation:\n{chunk}"),
            };
            assert!(fit(&c, &[]).is_ok(), "window {window}");
        }
    }

    #[tokio::test]
    async fn compact_retries_a_chunk_the_provider_refuses_with_fewer_exchanges() {
        let exchanges: Vec<(String, String)> =
            (0..4).map(|n| (format!("q{n}"), "a".repeat(400))).collect();
        let (url, server) = fake(vec![
            status(400, "maximum context length exceeded"),
            summary("S1", "stop"),
            summary("S2", "stop"),
        ])
        .await;
        let mut c = chat(vec![], 1_000);
        c.base_url = url;
        let (tx, _rx) = mpsc::channel(64);
        let result = compact(
            "m".into(),
            c,
            exchanges,
            Some("S0".into()),
            tx,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(
            result.0.as_deref(),
            Ok("S2"),
            "every exchange is summarized"
        );
        let sent = server.await.unwrap();
        assert_eq!(sent.len(), 3, "the refused chunk, then two summarized ones");
        let prompt = |n: usize| sent[n].0["messages"][1]["content"].as_str().unwrap();
        assert!(
            prompt(0).contains("q3") && !prompt(1).contains("q3"),
            "the retry carries one exchange fewer"
        );
        assert!(
            prompt(1).contains("q0"),
            "the retry starts where the refused one did"
        );
        assert!(prompt(2).starts_with("Earlier summary:\nS1") && prompt(2).contains("q3"));
    }

    #[tokio::test]
    async fn a_400_that_is_not_about_input_size_is_shown_not_retried_smaller() {
        let (url, server) = fake(vec![status(400, "request took too long")]).await;
        let mut c = chat(vec![], 1_000);
        c.base_url = url;
        let events = run_chat(c).await;
        server.await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PEvent::Error(why) if why.contains("took too long"))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn compact_retries_a_context_limit_reported_inside_the_stream() {
        let exchanges: Vec<(String, String)> =
            (0..4).map(|n| (format!("q{n}"), "a".repeat(400))).collect();
        let refused = sse(&[r#"{"error":{"message":"maximum context length exceeded"}}"#]);
        let (url, server) = fake(vec![refused, summary("S1", "stop"), summary("S2", "stop")]).await;
        let mut c = chat(vec![], 1_000);
        c.base_url = url;
        let (tx, _rx) = mpsc::channel(64);
        let result = compact(
            "m".into(),
            c,
            exchanges,
            Some("S0".into()),
            tx,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(result.0.as_deref(), Ok("S2"));
        assert_eq!(server.await.unwrap().len(), 3, "refused, then two chunks");
    }

    #[tokio::test]
    async fn compact_carries_each_chunks_summary_into_the_next() {
        let exchanges: Vec<(String, String)> =
            (0..8).map(|n| (format!("q{n}"), "a".repeat(400))).collect();
        let (url, server) = fake(vec![summary("S1", "stop"), summary("S2", "stop")]).await;
        let mut c = chat(vec![], 1_000);
        c.base_url = url;
        let (tx, _rx) = mpsc::channel(64);
        let result = compact(
            "m".into(),
            c,
            exchanges,
            Some("S0".into()),
            tx,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(result.0.as_deref(), Ok("S2"));
        assert!(
            result.1.0 > 0 && result.1.1 > 0,
            "both chunks counted: {:?}",
            result.1
        );
        let sent = server.await.unwrap();
        assert_eq!(sent.len(), 2, "two chunks");
        let prompt = |n: usize| {
            sent[n].0["messages"][1]["content"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert!(prompt(0).starts_with("Earlier summary:\nS0"));
        assert!(prompt(1).starts_with("Earlier summary:\nS1"));
        assert!(prompt(0).contains("q0") && prompt(1).contains("q7"));
        assert_eq!(sent[0].0["max_tokens"], 250, "a quarter of the window");
        assert_eq!(sent[0].0["messages"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_summary_cut_off_or_empty_fails_the_compaction() {
        let one = vec![("q".to_string(), "a".to_string())];
        let (result, _) = run_compact(vec![summary("half", "length")], one.clone()).await;
        assert!(result.unwrap_err().contains("cut off"));
        let (result, _) = run_compact(vec![summary("  ", "stop")], one.clone()).await;
        assert_eq!(result.unwrap_err(), "the summary came back empty");
        let (result, _) = run_compact(vec![status(429, "slow down")], one).await;
        assert!(result.unwrap_err().contains("slow down"));
    }

    #[tokio::test]
    async fn streams_deltas_and_reported_usage() {
        let (url, server) = fake(vec![sse(&[
            r#"{"choices":[{"delta":{"content":"po"}}]}"#,
            r#"{"choices":[{"delta":{"content":"ng"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":2}}"#,
            "[DONE]",
        ])])
        .await;
        // SAFETY: a variable only this test reads.
        unsafe { std::env::set_var("ROUNDTABLE_STREAM_KEY", "sk-stream-0001") };
        let mut c = chat(vec![("q", "a")], 1000);
        c.base_url = url;
        c.key_ref = Some("env:ROUNDTABLE_STREAM_KEY".into());
        let events = run_chat(c).await;
        assert_eq!(
            events,
            [
                PEvent::TextDelta("po".into()),
                PEvent::TextDelta("ng".into()),
                PEvent::Usage {
                    input: 12,
                    output: 2,
                    cost_usd: None,
                    estimated: false
                },
                PEvent::Done(Outcome::Complete)
            ]
        );
        let (body, auth) = &server.await.unwrap()[0];
        assert_eq!(auth, "bearer sk-stream-0001", "lowercased by the fake");
        assert_eq!(
            body["messages"].as_array().unwrap().len(),
            4,
            "system, q, a, prompt"
        );
    }

    #[tokio::test]
    async fn a_stream_cut_short_is_a_failure_not_a_reply() {
        let (url, _server) = fake(vec![sse(&[
            r#"{"choices":[{"delta":{"content":"half"}}]}"#,
        ])])
        .await;
        let mut c = chat(vec![], 1000);
        c.base_url = url;
        let events = run_chat(c).await;
        assert!(matches!(&events[1], PEvent::Error(e) if e.contains("ended before")));
        assert_eq!(events.last(), Some(&PEvent::Done(Outcome::Failed)));
    }

    #[tokio::test]
    async fn a_429_is_shown_and_not_retried() {
        let (url, server) = fake(vec![status(429, "rate limited, try later")]).await;
        let mut c = chat(vec![], 1000);
        c.base_url = url;
        let events = run_chat(c).await;
        assert!(
            matches!(&events[0], PEvent::Error(e) if e.contains("429") && e.contains("rate limited"))
        );
        assert_eq!(events.last(), Some(&PEvent::Done(Outcome::Failed)));
        assert_eq!(server.await.unwrap().len(), 1, "one request only");
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let redirect = "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://127.0.0.1:9/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string();
        let (url, server) = fake(vec![redirect]).await;
        let mut c = chat(vec![("private q", "private a")], 1000);
        c.base_url = url;
        let events = run_chat(c).await;
        assert!(matches!(&events[0], PEvent::Error(e) if e.contains("redirects are not followed")));
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_5xx_is_retried_once_and_usage_is_estimated_over_what_was_sent() {
        let (url, server) = fake(vec![
            status(503, "overloaded"),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]),
        ])
        .await;
        let mut c = chat(
            vec![("a long earlier question here", "and its long answer")],
            1000,
        );
        c.base_url = url;
        let events = run_chat(c).await;
        assert_eq!(events[0], PEvent::TextDelta("ok".into()));
        let PEvent::Usage {
            input, estimated, ..
        } = events[1]
        else {
            panic!("{events:?}")
        };
        assert!(estimated);
        assert!(
            input > estimate("sys") + estimate("now"),
            "history counted: {input}"
        );
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn too_long_retries_once_with_a_quarter_less_of_what_was_sent() {
        let (url, server) = fake(vec![
            status(400, "This model's maximum context length is 4096 tokens"),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]),
        ])
        .await;
        let history = (0..8)
            .map(|i| (format!("q{i}"), format!("a{i}")))
            .collect::<Vec<_>>();
        let mut c = chat(vec![], 100_000);
        c.history = Arc::new(history);
        c.base_url = url;
        let events = run_chat(c).await;
        assert_eq!(events.last(), Some(&PEvent::Done(Outcome::Complete)));
        let got = server.await.unwrap();
        let count = |b: &Value| b["messages"].as_array().unwrap().len();
        assert_eq!(
            (count(&got[0].0), count(&got[1].0)),
            (2 + 16, 2 + 12),
            "8 turns, then 6"
        );
    }

    #[tokio::test]
    async fn the_retry_shrinks_even_when_fitting_already_dropped_turns() {
        let (url, server) = fake(vec![
            status(400, "context too long"),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]),
        ])
        .await;
        // Ten turns, but the window only fits the newest few.
        let history = (0..10)
            .map(|i| (format!("question {i}"), format!("answer {i}")))
            .collect::<Vec<_>>();
        let mut c = chat(vec![], 10 + 5 + 5 + 4 * 16);
        c.history = Arc::new(history);
        c.base_url = url;
        run_chat(c).await;
        let got = server.await.unwrap();
        let count = |b: &Value| b["messages"].as_array().unwrap().len();
        assert!(count(&got[1].0) < count(&got[0].0), "the retry sends less");
    }

    #[tokio::test]
    async fn a_malformed_event_fails_instead_of_dropping_part_of_the_reply() {
        let (url, _server) = fake(vec![sse(&[
            r#"{"choices":[{"delta":{"content":"start"}}]}"#,
            r#"{"choices":[{"delta":{"content":"#,
            "[DONE]",
        ])])
        .await;
        let mut c = chat(vec![], 1000);
        c.base_url = url;
        let events = run_chat(c).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PEvent::Error(m) if m.contains("not valid JSON")))
        );
        assert_eq!(events.last(), Some(&PEvent::Done(Outcome::Failed)));
    }

    #[tokio::test]
    async fn an_event_split_over_several_data_lines_is_one_event() {
        let body = "data: {\"choices\":[{\"delta\":\ndata: {\"content\":\"joined\"}}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}"
        );
        let (url, _server) = fake(vec![response]).await;
        let mut c = chat(vec![], 1000);
        c.base_url = url;
        let events = run_chat(c).await;
        assert_eq!(events[0], PEvent::TextDelta("joined".into()));
        assert_eq!(events.last(), Some(&PEvent::Done(Outcome::Complete)));
    }
}
