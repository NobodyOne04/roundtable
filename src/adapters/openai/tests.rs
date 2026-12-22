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

/// ADR 0043: what a keychain read answers without a keychain to ask.
#[test]
fn keychain_answers_without_a_keychain() {
    // A bare `keyring:` is refused before any lookup, and the error names the entry.
    let err = resolve_key("keyring:").unwrap_err();
    assert!(
        err.contains("roundtable/") && err.contains("needs a name"),
        "{err}"
    );
    assert_eq!(utf8(b"sk-12345678".to_vec()).unwrap(), "sk-12345678");
    assert!(utf8(vec![0xff, 0xfe]).unwrap_err().contains("UTF-8"));
}

/// A lookup still waiting when its turn is cancelled learns of it before it could prompt.
#[test]
fn dropping_the_receiver_cancels_a_waiting_lookup() {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (tell, told) = std::sync::mpsc::channel();
    let found = on_thread(move |cancelled| {
        let before = cancelled();
        tell.send(before).unwrap();
        wait.recv().unwrap();
        tell.send(cancelled()).unwrap();
    });
    assert!(!told.recv().unwrap());
    drop(found);
    go.send(()).unwrap();
    assert!(told.recv().unwrap());
}

#[cfg(target_os = "linux")]
#[test]
fn a_keychain_search_must_find_exactly_one_entry() {
    assert_eq!(keychain::one_match(0).unwrap_err(), NO_ENTRY);
    assert!(keychain::one_match(1).is_ok());
    assert!(
        keychain::one_match(2)
            .unwrap_err()
            .contains("more than one")
    );
}

/// A dismissed prompt, or an item still locked, is an answer (`locked`) that keeps the
/// service; a failing unlock or check drops it; a "no prompt" error over an unlocked item reads.
#[cfg(target_os = "linux")]
#[test]
fn an_unlock_is_settled_by_the_check_after_it() {
    use keychain::{Fail, settle};
    use secret_service::Error;
    let answer = |r: Result<(), Fail>| matches!(r, Err(Fail::Answer(why)) if why == "locked");
    let dropped = |r: Result<(), Fail>| matches!(r, Err(Fail::Service(_)));
    assert!(answer(settle(Err(Error::Prompt), Err(Error::NoResult))));
    assert!(answer(settle(Ok(()), Ok(true))));
    assert!(settle(Ok(()), Ok(false)).is_ok());
    assert!(settle(Err(Error::NoResult), Ok(false)).is_ok());
    assert!(dropped(settle(Err(Error::NoResult), Ok(true))));
    assert!(dropped(settle(Ok(()), Err(Error::NoResult))));
}

/// A fake provider: answers each connection with the next canned response and hands
/// back the request bodies and authorization headers it got.
async fn fake(responses: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<(Value, String)>>) {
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
                        let raw = &request[split + 4..split + 4 + length];
                        let body = if raw.is_empty() {
                            Value::Null // a GET, such as /models
                        } else {
                            serde_json::from_slice(raw).unwrap()
                        };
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
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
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
            PEvent::Stopped,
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
    let body =
        "data: {\"choices\":[{\"delta\":\ndata: {\"content\":\"joined\"}}]}\n\ndata: [DONE]\n\n";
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

#[tokio::test]
async fn an_error_body_too_long_to_read_whole_is_not_shown() {
    // Over the read cap: its end could be the start of a key no redaction can match.
    let (url, server) = fake(vec![status(401, &"x".repeat(70 * 1024))]).await;
    let mut c = chat(vec![], 1000);
    c.base_url = url;
    let events = run_chat(c).await;
    assert!(
        matches!(&events[0], PEvent::Error(e) if e.contains("401") && e.contains("not shown") && !e.contains("xxxx")),
        "{:?}",
        events[0]
    );
    let _ = server.await;
}

#[tokio::test]
async fn a_context_limit_in_an_oversized_body_still_retries_with_less_history() {
    // Over the read cap (it echoes the input): not shown, but still classified.
    let refusal = status(
        400,
        &format!("maximum context length exceeded {}", "x".repeat(70 * 1024)),
    );
    let (url, server) = fake(vec![
        refusal,
        sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]),
    ])
    .await;
    let history = (0..10)
        .map(|i| (format!("question {i}"), format!("answer {i}")))
        .collect::<Vec<_>>();
    let mut c = chat(vec![], 1000);
    c.history = Arc::new(history);
    c.base_url = url;
    let events = run_chat(c).await;
    assert_eq!(
        events.last(),
        Some(&PEvent::Done(Outcome::Complete)),
        "retried with less history: {events:?}"
    );
    let got = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server saw both requests")
        .unwrap();
    assert_eq!(got.len(), 2);
}

#[tokio::test]
async fn a_one_off_request_publishes_its_key_before_asking() {
    // SAFETY: a variable only this test reads.
    unsafe { std::env::set_var("ROUNDTABLE_LIST_KEY", "sk-list-0001") };
    let (url, server) = fake(vec![status(401, "bad key")]).await;
    let (tx, mut rx) = mpsc::channel(8);
    let result = list_models(&url, Some("env:ROUNDTABLE_LIST_KEY".into()), &tx).await;
    let got = server.await.unwrap();
    assert_eq!(got.len(), 1, "the request reached the endpoint");
    assert_eq!(
        got[0].1, "bearer sk-list-0001",
        "the fake lower-cases headers"
    );
    assert!(matches!(&result, Err(e) if e.contains("401")), "{result:?}");
    // Sent before the request (the call awaits it first), so it is first on the channel.
    assert!(
        matches!(rx.try_recv(), Ok(Event::KeyResolved { reference, .. }) if reference == "env:ROUNDTABLE_LIST_KEY"),
        "the loop knows the key before any reply"
    );
}

#[test]
fn a_json_error_without_a_message_and_no_escapes_is_shown_as_sent() {
    let body = |text: &str| Body {
        text: text.into(),
        whole: true,
    };
    assert_eq!(
        error_text(&body(r#"{"detail":"key rejected"}"#)),
        r#"{"detail":"key rejected"}"#
    );
    assert!(error_text(&body(r#"{"detail":"key ab\/cd rejected"}"#)).contains("not shown"));
}

#[test]
fn errors_with_escaped_or_nested_text_are_not_shown() {
    let key = r#"ab/c"d\e-SECRET"#;
    let inner = serde_json::json!({ "error": format!("bad key {key}") }).to_string();
    let escaped = inner.replace('/', "\\/").replace('S', "\\u0053");
    for outer in [
        serde_json::json!({ "error": { "message": format!("upstream: {escaped}") } }),
        serde_json::json!({ "detail": escaped }),
    ] {
        let shown = error_text(&Body {
            text: outer.to_string(),
            whole: true,
        });
        assert!(
            !shown.contains("ECRET") && shown.contains("not shown"),
            "{shown}"
        );
    }
    let plain = serde_json::json!({ "error": { "message": "model gpt-x not found" } });
    assert_eq!(
        error_text(&Body {
            text: plain.to_string(),
            whole: true
        }),
        "model gpt-x not found"
    );
}

#[test]
fn whitespace_around_a_key_is_not_part_of_it() {
    assert_eq!(trimmed_key("  sk-spaced-0001\n".into()), "sk-spaced-0001");
}

#[tokio::test]
async fn a_final_too_long_refusal_says_how_big_the_request_was() {
    let refusal = || {
        status(
            400,
            &format!("maximum context length exceeded {}", "x".repeat(70 * 1024)),
        )
    };
    let (url, server) = fake(vec![refusal(), refusal()]).await;
    let history = (0..4)
        .map(|i| (format!("question {i}"), format!("answer {i}")))
        .collect::<Vec<_>>();
    let mut c = chat(vec![], 1000);
    c.history = Arc::new(history);
    c.base_url = url;
    let events = run_chat(c).await;
    assert!(
        events.iter().any(|e| matches!(e, PEvent::Error(t)
            if t.contains("tokens sent") && t.contains("window 1000") && t.contains("not shown"))),
        "{events:?}"
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
}
