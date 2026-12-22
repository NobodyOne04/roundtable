//! Free and side models over the OpenAI-compatible chat API (ADR 0005): one adapter for
//! Ollama, LM Studio, OpenRouter, Groq, Gemini and anything else that speaks it. These
//! participants only chat: no tools, no files.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::app::{Event, Secret};
pub use crate::domain::compaction::estimate;
use crate::domain::compaction::{chunk_room, compact_chunk, compact_system};
pub use crate::domain::registry::DEFAULT_CONNECT_TIMEOUT_S;
use crate::domain::turn::{Outcome, PEvent};

const RETRY_BACKOFF: Duration = Duration::from_secs(2);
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
            let lookup = reference.clone();
            let found = on_thread(move |cancelled| resolve_key_unless(&lookup, cancelled));
            let resolved = tokio::select! {
                _ = cancel.cancelled() => return Err(Outcome::Interrupted),
                result = found => result.unwrap_or_else(|_| Err("key lookup failed".into())),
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
        // Counted as `fit` counts it: a few tokens per message for the role and separators.
        let sent: u64 = messages
            .iter()
            .map(|m| estimate(m["content"].as_str().unwrap_or_default()) + 4)
            .sum();
        let attempt = tokio::select! {
            _ = cancel.cancelled() => Attempt::Done(Outcome::Interrupted),
            attempt = request(&client, &chat, key.as_deref(), messages, &emit, &mut reason) => attempt,
        };
        match attempt {
            Attempt::Done(outcome) => {
                // Only a confirmed normal stop releases a held piece of a key (fail closed).
                if matches!(
                    reason.as_deref(),
                    Some("stop" | "tool_calls" | "function_call")
                ) {
                    emit(PEvent::Stopped).await;
                }
                break outcome;
            }
            Attempt::TooLong(_) if !trimmed && turns > 0 => {
                // Drop the oldest quarter (at least one) of the turns actually sent.
                let sent_from = history.len() - turns;
                let drop = turns.div_ceil(4);
                start += sent_from + drop;
                trimmed = true;
                tracing::info!(id, dropped = drop, "context too long, retrying");
            }
            Attempt::TooLong(why) => {
                // The sizes, so the user knows what to trim even when the body is withheld.
                emit(PEvent::Error(format!(
                    "the model refused the request as too long (~{sent} tokens sent, window {}, \
                     {} kept for the reply): {why}",
                    chat.context_window, chat.max_output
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
        let body = bounded_body(response, MAX_ERROR_BODY).await;
        // Classified on what was read, even a cut-off body: a context-limit message comes first.
        let code = error_code(&body.text);
        let mut classified = provider_message(&body.text).unwrap_or_else(|| body.text.clone());
        // An echoed key is not a reason: a key spelling `context_length` must not trigger a
        // retry. A marker, so the text either side can't join into such a phrase either.
        if let Some(key) = key.filter(|k| !k.is_empty()) {
            classified = classified.replace(key, "[key]");
        }
        let too_long = status.as_u16() == 400 && context_limit(&code, &classified.to_lowercase());
        // Its own key is masked here; every other known key, and the cut for showing, come
        // in the loop (`Runtime::redact_output`): cutting before that redaction could leave
        // the start of another provider's key that no longer matches it.
        let message = error_text(&body);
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

/// A response body read up to a cap. `whole` is false when it was longer or the read broke
/// off: such a body may be classified, never shown, since its end could be the start of a key
/// no redaction can match.
struct Body {
    text: String,
    whole: bool,
}

async fn bounded_body(response: reqwest::Response, cap: usize) -> Body {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    let whole = loop {
        match stream.next().await {
            None => break true,
            Some(Err(_)) => break false,
            Some(Ok(chunk)) => {
                let room = cap - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                // At the cap: stop reading (a stalled stream would hold the turn), and treat it
                // as cut off.
                if chunk.len() >= room {
                    break false;
                }
            }
        }
    };
    Body {
        text: String::from_utf8_lossy(&body).into_owned(),
        whole,
    }
}

/// A provider's error body as shown: the provider's message, or a note when the body can't be
/// shown whole. No key is masked here: every key reached the loop (`KeyResolved`) before the
/// request, and the loop redacts them all, longest first, before anything is shown.
fn error_text(body: &Body) -> String {
    if !body.whole {
        return "(the error body was too long or cut off; not shown)".into();
    }
    let message = provider_message(&body.text).unwrap_or_else(|| body.text.clone());
    // A backslash means escapes (or JSON nested in the message): a key could be spelled in a
    // way no redaction matches, so the details are not shown. Otherwise a key can only appear
    // as itself, which the loop always redacts.
    if message.contains('\\') {
        return "(the error's details hold escaped text; not shown)".into();
    }
    message
}

/// Runs a key lookup on a plain thread, not `spawn_blocking`: a keychain dialog nobody answers
/// must not hold up cancel, or the runtime's shutdown at quit. Dropping the receiver cancels
/// it: the thread can't be stopped, but `cancelled` tells the lookup to open no prompt.
fn on_thread<T: Send + 'static>(
    lookup: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static,
) -> tokio::sync::oneshot::Receiver<T> {
    let (send, recv) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let found = lookup(&|| send.is_closed());
        let _ = send.send(found);
    });
    recv
}

/// A key for a one-off request (`/model test`, `/model add`), resolved off the loop (the
/// keychain may block) and sent to the loop as `KeyResolved` before any request, like a chat
/// turn's: an echo of it in any later reply is then redacted.
async fn resolve_published(reference: String, tx: &mpsc::Sender<Event>) -> Result<String, String> {
    let lookup = reference.clone();
    let key = on_thread(move |cancelled| resolve_key_unless(&lookup, cancelled))
        .await
        .map_err(|_| "key lookup failed".to_string())??;
    let _ = tx
        .send(Event::KeyResolved {
            reference,
            value: Secret(key.clone()),
        })
        .await;
    Ok(key)
}

/// `/model test`: one minimal, non-streaming request. `Ok` is the round-trip time.
pub async fn ping(
    base_url: &str,
    model: &str,
    key_ref: Option<String>,
    tx: &mpsc::Sender<Event>,
) -> Result<Duration, String> {
    let key = match key_ref {
        None => None,
        Some(reference) => Some(resolve_published(reference, tx).await?),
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
    let message = error_text(&bounded_body(response, MAX_ERROR_BODY).await);
    // Whole: the loop redacts every known key, then cuts it for showing.
    Err(format!("{status}: {message}"))
}

/// `/model add` (ADR 0022): the endpoint's `GET /models`, as (name, context window when
/// the provider says), with the client chat turns use (no redirects).
pub async fn list_models(
    base_url: &str,
    key_ref: Option<String>,
    tx: &mpsc::Sender<Event>,
) -> Result<Vec<(String, Option<u64>)>, String> {
    let key = match key_ref {
        None => None,
        Some(reference) => Some(resolve_published(reference, tx).await?),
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
    // An error reads no more than any error body; only a list may be large.
    let cap = if status.is_success() {
        MAX_MODEL_LIST
    } else {
        MAX_ERROR_BODY
    };
    let body = bounded_body(response, cap).await;
    if !status.is_success() {
        // The loop then redacts every other known key and cuts it for showing.
        return Err(format!("{status}: {}", error_text(&body)));
    }
    if !body.whole {
        return Err(format!(
            "the model list is over {} MiB or was cut off",
            MAX_MODEL_LIST / 1024 / 1024
        ));
    }
    // A name holding a known key is dropped by the loop, which knows this key by now.
    parse_models(&body.text)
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
/// Whitespace is never part of a key (an env var often ends with a newline); trimmed, so no
/// trimming of text later can split a key either.
fn trimmed_key(key: String) -> String {
    key.trim().to_string()
}

pub fn resolve_key(reference: &str) -> Result<String, String> {
    resolve_key_unless(reference, &|| false)
}

/// `resolve_key` for a request that may be cancelled meanwhile (`on_thread`).
fn resolve_key_unless(reference: &str, cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    let key = if let Some(var) = reference.strip_prefix("env:") {
        std::env::var(var).map_err(|_| format!("environment variable {var} is not set"))?
    } else if let Some(name) = reference.strip_prefix("keyring:") {
        keychain_read(name, cancelled)
            .map_err(|e| format!("keychain entry roundtable/{name}: {e}"))?
    } else {
        return Err(format!("`{reference}` is not a key reference"));
    };
    let key = trimmed_key(key);
    if key.len() < MIN_KEY_LEN {
        return Err(format!(
            "the key from {reference} is shorter than {MIN_KEY_LEN} characters; refused so it \
             can always be redacted"
        ));
    }
    Ok(key)
}

/// Reads `roundtable/<name>` from the OS keychain (ADR 0043). Blocking, and only ever called
/// from a plain thread (`on_thread`): on Linux it drives
/// `zruntime::block_on`, which panics if entered from inside its own runtime.
fn keychain_read(name: &str, cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    if name.is_empty() {
        return Err("`keyring:` needs a name".into());
    }
    keychain::read(name, cancelled).and_then(utf8)
}

const NO_ENTRY: &str = "no such entry";

/// A key is text, as `keyring`'s `get_password` required.
fn utf8(secret: Vec<u8>) -> Result<String, String> {
    String::from_utf8(secret).map_err(|_| "the entry is not UTF-8 text".into())
}

/// Linux: the Secret Service, through `secret-service` 6 (`zbus` 6), the session encrypted.
/// Its async API is driven with `zruntime::block_on` (what its `blocking` wrapper does), since
/// only the async `SecretService` can be kept between lookups: the wrapper borrows the service
/// for its own lifetime.
#[cfg(target_os = "linux")]
mod keychain {
    use secret_service::{EncryptionType, Error, Item, SecretService};
    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};

    /// The kept service: one bus connection and one negotiated session, reused, so lookups
    /// leave no sessions behind and a service that scopes unlocks to a client doesn't prompt
    /// again. Dropped on any error that isn't an answer about the entry; a failure is never
    /// kept.
    static SERVICE: Mutex<Option<SecretService<'static>>> = Mutex::new(None);

    /// A search may find the entry once; none or several is an answer, not a key.
    pub(super) fn one_match(found: usize) -> Result<(), String> {
        match found {
            0 => Err(super::NO_ENTRY.into()),
            1 => Ok(()),
            _ => Err("more than one entry; keep one".into()),
        }
    }

    /// Why a lookup failed: an answer about the entry keeps the service, anything else
    /// drops it.
    #[derive(Debug)]
    pub(super) enum Fail {
        Answer(String),
        Service(Error),
    }

    pub(super) fn read(name: &str, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, String> {
        let mut kept = SERVICE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut unlock_called = false;
        let mut retried = false;
        loop {
            if kept.is_none() {
                match zruntime::block_on(SecretService::connect(EncryptionType::Dh)) {
                    Ok(service) => *kept = Some(service),
                    Err(e) if retried => return Err(e.to_string()),
                    Err(_) => {
                        retried = true;
                        continue;
                    }
                }
            }
            let Some(service) = kept.as_ref() else {
                return Err("no Secret Service connection".into());
            };
            let found = zruntime::block_on(lookup(service, name, cancelled, &mut unlock_called));
            match found {
                Ok(secret) => return Ok(secret),
                Err(Fail::Answer(why)) => return Err(why),
                Err(Fail::Service(e)) => {
                    *kept = None;
                    // Once more on a fresh connection (a stale session), unless a prompt may
                    // have shown: a cancelled turn's lookup must not open a second one.
                    if retried || unlock_called {
                        return Err(e.to_string());
                    }
                    retried = true;
                }
            }
        }
    }

    async fn lookup(
        service: &SecretService<'_>,
        name: &str,
        cancelled: &dyn Fn() -> bool,
        unlock_called: &mut bool,
    ) -> Result<Vec<u8>, Fail> {
        let attributes = HashMap::from([("service", "roundtable"), ("username", name)]);
        let found = service
            .search_items(attributes)
            .await
            .map_err(Fail::Service)?;
        one_match(found.unlocked.len() + found.locked.len()).map_err(Fail::Answer)?;
        if let Some(item) = found.locked.first() {
            // It may have waited behind another lookup's prompt while its turn was cancelled.
            if cancelled() {
                return Err(Fail::Answer("cancelled".into()));
            }
            *unlock_called = true;
            unlock(item).await?;
            return secret(item).await;
        }
        match found.unlocked.first() {
            Some(item) => secret(item).await,
            None => Err(Fail::Answer(super::NO_ENTRY.into())),
        }
    }

    /// A dismissed prompt is `locked` at once; otherwise the lock is checked again, since
    /// `unlock()` discards the service's answer and can fail on a "no prompt" reply.
    async fn unlock(item: &Item<'_>) -> Result<(), Fail> {
        let unlocked = item.unlock().await;
        if matches!(unlocked, Err(Error::Prompt)) {
            return Err(locked());
        }
        settle(unlocked, item.is_locked().await)
    }

    /// What an unlock and the lock check after it mean (ADR 0043): `locked` is an answer and
    /// keeps the service; any other failure drops it.
    pub(super) fn settle(
        unlocked: Result<(), Error>,
        still_locked: Result<bool, Error>,
    ) -> Result<(), Fail> {
        match (unlocked, still_locked) {
            (Err(Error::Prompt), _) | (Ok(()), Ok(true)) => Err(locked()),
            (_, Ok(false)) => Ok(()),
            (Ok(()), Err(e)) | (Err(e), _) => Err(Fail::Service(e)),
        }
    }

    async fn secret(item: &Item<'_>) -> Result<Vec<u8>, Fail> {
        item.get_secret().await.map_err(|e| match &e {
            // The item locked again between the unlock and the read.
            Error::Zbus(zbus::Error::MethodError(err, _, _))
                if err.as_str() == "org.freedesktop.Secret.Error.IsLocked" =>
            {
                locked()
            }
            _ => Fail::Service(e),
        })
    }

    fn locked() -> Fail {
        Fail::Answer("locked".into())
    }
}

/// macOS: the user's default keychain only, as `keyring`'s store searched it, so a duplicate
/// entry in another keychain on the search list can't change which key is sent.
#[cfg(target_os = "macos")]
mod keychain {
    use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
    use security_framework::os::macos::passwords::find_generic_password;

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    /// Lookups don't wait for each other here, so there is no late prompt to hold back.
    pub(super) fn read(name: &str, _cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, String> {
        let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)
            .map_err(|e| e.to_string())?;
        find_generic_password(Some(&[keychain]), "roundtable", name)
            .map(|(password, _)| password.to_owned())
            .map_err(|e| {
                if e.code() == NOT_FOUND {
                    super::NO_ENTRY.into()
                } else {
                    e.to_string()
                }
            })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod keychain {
    pub(super) fn read(_name: &str, _cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, String> {
        Err("`keyring:` references are not supported on this platform; use `env:`".into())
    }
}

#[cfg(test)]
mod tests;
