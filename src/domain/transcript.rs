//! Transcript data (ADR 0010): who sent what, the event kinds and lines, the UTC day of a
//! timestamp, and key redaction. No I/O: `infra::transcript` reads and writes the files.

use serde::{Deserialize, Serialize};

/// Who sent or received an event. `identity` names the exact destination (ADR 0010);
/// `None` for the user and the router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Msg,
    ToolCall,
    ToolResult,
    Handoff,
    Delivery,
    Settle,
    Approval,
    Error,
    Status,
    /// What a participant was told about the table (ADR 0039).
    Brief,
}

/// An event before it is written; the thread assigns `seq` and `ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub turn: Option<u64>,
    pub parent: Option<u64>,
    pub from: Party,
    pub to: Vec<Party>,
    pub kind: Kind,
    pub payload: serde_json::Value,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
}

/// One line of `events.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventLine {
    pub seq: u64,
    /// Unix milliseconds.
    pub ts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    pub from: Party,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<Party>,
    pub kind: Kind,
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<u64>,
}

/// Tokens and cost of one participant.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tally {
    pub input: u64,
    pub output: u64,
    pub cost_usd: f64,
    /// Some of it was estimated by roundtable (ADR 0005).
    pub estimated: bool,
}

impl Tally {
    pub fn add(&mut self, other: &Tally) {
        self.input += other.input;
        self.output += other.output;
        self.cost_usd += other.cost_usd;
        self.estimated |= other.estimated;
    }
}

/// The UTC date of a unix-milliseconds timestamp.
pub fn day_of(ms: u64) -> String {
    // Civil-from-days (Howard Hinnant), so no date crate is needed for one function.
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Replaces every resolved key value in `value` with `[redacted:<reference>]`, before
/// anything is written (ADR 0010): a key can come back inside a provider error or a reply.
pub fn redact(value: &mut serde_json::Value, secrets: &[(String, String)]) {
    match value {
        serde_json::Value::String(text) => {
            let clean = redact_str(text, secrets);
            *text = clean;
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| redact(v, secrets)),
        serde_json::Value::Object(map) => map.values_mut().for_each(|v| redact(v, secrets)),
        _ => {}
    }
}

/// How a key may be written in text that reached us: as is, JSON-escaped, and with `/`
/// escaped as `\/` (a provider may nest an upstream JSON error inside its message).
pub fn spellings(key: &str) -> Vec<String> {
    let mut all = vec![key.to_string()];
    if let Some(inner) = serde_json::to_string(key)
        .ok()
        .and_then(|json| json.get(1..json.len() - 1).map(str::to_string))
    {
        all.push(inner);
    }
    for i in 0..all.len() {
        all.push(all[i].replace('/', "\\/"));
    }
    all.retain(|s| !s.is_empty());
    all.sort();
    all.dedup();
    all
}

/// Every whole match of every known key, in any of its `spellings`: (start, end, reference).
fn match_spans<'a>(text: &str, secrets: &'a [(String, String)]) -> Vec<(usize, usize, &'a str)> {
    // Keys shorter than 8 are refused when resolved, so any non-empty one counts.
    let mut spans = vec![];
    for (key, reference) in secrets.iter().filter(|(key, _)| !key.is_empty()) {
        for spelling in spellings(key) {
            // Every start, overlapping ones too (`match_indices` skips them).
            let mut from = 0;
            while let Some(found) = text
                .get(from..)
                .and_then(|rest| rest.find(spelling.as_str()))
            {
                let at = from + found;
                spans.push((at, at + spelling.len(), reference.as_str()));
                from = at + text[at..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    spans
}

/// Overlapping matches merged into one span each, with the references they cover.
fn merge(mut spans: Vec<(usize, usize, &str)>) -> Vec<(usize, usize, Vec<&str>)> {
    // By start, longest first: a match inside another is absorbed by it.
    spans.sort_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
    let mut merged: Vec<(usize, usize, Vec<&str>)> = vec![];
    for (start, end, reference) in spans {
        match merged.last_mut() {
            Some(last) if end <= last.1 => {}
            Some(last) if start <= last.1 => {
                last.1 = end;
                if !last.2.contains(&reference) {
                    last.2.push(reference);
                }
            }
            _ => merged.push((start, end, vec![reference])),
        }
    }
    merged
}

/// `text` with every known key, in any of its `spellings`, replaced by
/// `[redacted:<reference>]`. Matches are found in the original text and overlapping ones are
/// merged first, so no order of replacement can leave a piece of a key behind.
pub fn redact_str(text: &str, secrets: &[(String, String)]) -> String {
    let spans = match_spans(text, secrets);
    if spans.is_empty() {
        return text.to_string();
    }
    let merged = merge(spans);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, references) in merged {
        out.push_str(&text[at..start]);
        let label = references.join(",");
        // A reference that itself holds a known key (a keyring account named after it) is not
        // shown either.
        if secrets
            .iter()
            .any(|(key, _)| !key.is_empty() && label.contains(key.as_str()))
        {
            out.push_str("[redacted]");
        } else {
            out.push_str(&format!("[redacted:{label}]"));
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// Hides known keys in streamed text before it is shown or stored. Only the longest tail
/// that could still be the start of a key is held back, so a key split across chunks never
/// shows in pieces and ordinary text is delayed as little as possible.
#[derive(Debug, Default)]
pub struct StreamRedactor {
    pending: String,
    /// The provider confirmed a normal stop (`PEvent::Stopped`): only then is a held piece of a
    /// key at the reply's end released.
    stopped: bool,
}

impl StreamRedactor {
    /// Text safe to show now, given the known `(key, reference)` pairs.
    pub fn push(&mut self, text: &str, secrets: &[(String, String)]) -> String {
        self.pending.push_str(text);
        // What to hold is decided on the raw text, before any replacement: a key that is the
        // start of a longer one is held whole until the longer one is ruled out.
        let hold = secrets
            .iter()
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, _)| held_prefix(&self.pending, key))
            .max()
            .unwrap_or(0);
        let mut cut = self.pending.len() - hold;
        // Never inside a whole key: a key that ends like it (or another key) starts would be
        // split, its head released unmatched and its tail released later.
        // Merged spans don't overlap, so one look at the span around the cut is enough.
        if let Some(&(start, ..)) = merge(match_spans(&self.pending, secrets))
            .iter()
            .find(|&&(s, e, _)| s < cut && cut < e)
        {
            cut = start;
        }
        let ready: String = self.pending.drain(..cut).collect();
        redact_str(&ready, secrets)
    }

    /// Whatever is held back, at the end of a turn (finished or not), with every whole key in
    /// it redacted; a piece of a key stays a piece, and the loop drops it unless the turn
    /// completed.
    /// The provider confirmed the reply ended normally.
    pub fn stopped(&mut self) {
        self.stopped = true;
    }

    pub fn flush(&mut self, secrets: &[(String, String)]) -> String {
        let held = std::mem::take(&mut self.pending);
        let stopped = std::mem::take(&mut self.stopped);
        // Unless the provider confirmed a normal stop, the reply may have been cut and end in
        // the start of a key: a held piece that long is not released (fail closed). A reply
        // that stopped normally keeps its words.
        let start_of_a_key = !stopped
            && secrets
                .iter()
                .any(|(key, _)| held.len() >= HELD_KEY_PIECE && key.starts_with(held.as_str()));
        if start_of_a_key {
            return "[redacted]".into();
        }
        redact_str(&held, secrets)
    }
}

/// `text` (cut at its front) without its longest start that could be the end of a known key
/// in any spelling: the counterpart of holding back a possible start of one.
pub fn strip_key_end<'a>(text: &'a str, secrets: &[(String, String)]) -> &'a str {
    let longest = secrets
        .iter()
        .filter(|(key, _)| !key.is_empty())
        .flat_map(|(key, _)| spellings(key))
        .map(|spelling| {
            (1..=spelling.len().min(text.len()))
                .rev()
                .find(|&n| {
                    text.is_char_boundary(n)
                        && spelling.is_char_boundary(spelling.len() - n)
                        && spelling.ends_with(&text[..n])
                })
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0);
    // shortcut: fewer than 4 characters are kept (at most 3 of a key's last characters may show):
    // stripping them would mangle intact text (`…odel not found` when a key ends in `m`).
    // Upgrade by keeping more context before the cut if this ever matters.
    if longest < STRIPPED_MIN {
        return text;
    }
    &text[longest..]
}

/// The shortest start `strip_key_end` removes.
const STRIPPED_MIN: usize = 4;

/// A held piece of a key at least this long is never released (`StreamRedactor::flush`).
const HELD_KEY_PIECE: usize = 8;

/// Length of the longest suffix of `text` that is a proper prefix of `key`.
fn held_prefix(text: &str, key: &str) -> usize {
    (1..key.len().min(text.len() + 1))
        .rev()
        .find(|&n| {
            text.is_char_boundary(text.len() - n)
                && key.is_char_boundary(n)
                && text.ends_with(&key[..n])
        })
        .unwrap_or(0)
}

/// The longest line of an error or report the chat shows; the rest of the line is cut.
pub const SHOWN_LINE_MAX: usize = 1000;
/// The most lines of one error the chat shows.
pub const SHOWN_LINES_MAX: usize = 40;

/// `text` as the chat shows it: at most `SHOWN_LINES_MAX` lines of at most `SHOWN_LINE_MAX`
/// characters, cuts marked with `…`. Only for text already redacted: cutting first could
/// leave the start of a key that no longer matches it.
pub fn clip_text(text: &str) -> String {
    clip(text, SHOWN_LINE_MAX, SHOWN_LINES_MAX)
}

fn clip(text: &str, width: usize, height: usize) -> String {
    let cut = |line: &str| {
        let count = line.chars().count();
        if count <= width {
            return line.to_string();
        }
        // The start and the end: a CLI's last words are often the reason.
        let tail = width * 3 / 10;
        let head: String = line.chars().take(width - tail).collect();
        let end: String = line.chars().skip(count - tail).collect();
        format!("{head}…{end}")
    };
    let all: Vec<&str> = text.split('\n').collect();
    // The first lines and the last ones: a CLI often ends with the cause.
    let (first, last) = if all.len() > height {
        let tail = height / 4;
        (&all[..height - tail], &all[all.len() - tail..])
    } else {
        (&all[..], &all[all.len()..])
    };
    let skipped = all.len() - first.len() - last.len();
    let mut lines: Vec<String> = first.iter().map(|l| cut(l)).collect();
    if skipped > 0 {
        lines.push(format!("… {skipped} more lines"));
    }
    lines.extend(last.iter().map(|l| cut(l)));
    lines.join("\n")
}

/// The `settle` that closes a crashed writer turn after `/quiet`.
pub fn settle_event() -> NewEvent {
    NewEvent {
        turn: None,
        parent: None,
        from: Party {
            id: "user".into(),
            identity: None,
        },
        to: vec![],
        kind: Kind::Settle,
        payload: serde_json::json!({ "writable": true, "status": "interrupted" }),
        tokens_in: None,
        tokens_out: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn streamed_keys_never_show_and_plain_text_is_not_held() {
        let secrets = vec![("SECRETKEY".to_string(), "env:K".to_string())];
        let mut r = StreamRedactor::default();
        assert_eq!(
            r.push("hello ", &secrets),
            "hello ",
            "nothing key-like: no delay"
        );
        let mut shown = String::new();
        for chunk in ["key is SEC", "RETK", "EY ok"] {
            shown.push_str(&r.push(chunk, &secrets));
            assert!(!shown.contains("SEC"), "a piece leaked: {shown}");
        }
        shown.push_str(&r.flush(&secrets));
        assert_eq!(shown, "key is [redacted:env:K] ok");
        let mut r = StreamRedactor::default();
        assert_eq!(r.push("ends with SECR", &secrets), "ends with ");
        assert_eq!(
            r.flush(&secrets),
            "SECR",
            "a cut-off turn still keeps its text"
        );
        // A reply that ends in eight or more characters of a key: not released.
        let long = vec![("sk-live-0123456789".to_string(), "env:K".to_string())];
        let mut r = StreamRedactor::default();
        assert_eq!(r.push("the end sk-live-01", &long), "the end ");
        assert_eq!(r.flush(&long), "[redacted]", "no confirmed stop: withheld");
        // The same ending in a reply that stopped normally: ordinary words, kept.
        let word = vec![("password-0123456789".to_string(), "env:P".to_string())];
        let mut r = StreamRedactor::default();
        assert_eq!(r.push("type your password", &word), "type your ");
        r.stopped();
        assert_eq!(
            r.flush(&word),
            "password",
            "a confirmed normal stop keeps it"
        );
        // A key that starts a longer one, split right after it: held, then the longer matches.
        let both = vec![
            ("sk-abc".to_string(), "env:S".to_string()),
            ("sk-abc-longer-01".to_string(), "env:L".to_string()),
        ];
        let mut r = StreamRedactor::default();
        let mut shown = r.push("echo sk-abc", &both);
        shown.push_str(&r.push("-longer-01 done", &both));
        shown.push_str(&r.flush(&both));
        assert_eq!(shown, "echo [redacted:env:L] done");
        // A key that ends with its own first character, pushed at the end of a chunk.
        let same = vec![("abc-XYZ-a".to_string(), "env:A".to_string())];
        for split in [vec!["x abc-XYZ-a", " done"], vec!["x abc-XYZ-a"]] {
            let mut r = StreamRedactor::default();
            let mut shown: String = split.iter().map(|c| r.push(c, &same)).collect();
            shown.push_str(&r.flush(&same));
            assert!(!shown.contains("XYZ"), "{shown}");
        }
    }

    #[test]
    fn resolved_keys_never_reach_the_transcript() {
        let secrets = vec![("sk-live-1234567890".to_string(), "env:K".to_string())];
        let mut payload = json!({
            "text": "error: invalid key sk-live-1234567890",
            "nested": [{"echo": "sk-live-1234567890"}],
            "short": "abc"
        });
        redact(&mut payload, &secrets);
        assert_eq!(payload["text"], "error: invalid key [redacted:env:K]");
        assert_eq!(payload["nested"][0]["echo"], "[redacted:env:K]");
        assert_eq!(payload["short"], "abc");
    }

    #[test]
    fn shown_text_is_clipped_after_redaction_never_through_a_key() {
        assert_eq!(clip("abcdef\nxy", 3, 10), "abc…\nxy");
        assert_eq!(clip("日本語です", 2, 10), "日本…", "characters, not bytes");
        assert_eq!(clip("short", 10, 10), "short");
        assert_eq!(
            clip("0123456789abcdefghij", 10, 10),
            "0123456…hij",
            "keeps the end"
        );
        assert_eq!(
            clip("a\nb\nc\nd", 10, 2),
            "a\nb\n… 2 more lines",
            "bounded in height"
        );
        let flood = "x\n".repeat(1_000_000);
        assert!(clip_text(&flood).lines().count() <= SHOWN_LINES_MAX + 1);
        let key = (
            "sk-other-provider-0123456789".to_string(),
            "env:B".to_string(),
        );
        let mut text = serde_json::Value::String(format!("{} {}", "x".repeat(990), key.0));
        redact(&mut text, std::slice::from_ref(&key));
        let shown = clip_text(text.as_str().unwrap());
        assert!(!shown.contains("sk-other"), "no piece of the key: {shown}");
    }

    #[test]
    fn overlapping_and_escaped_keys_leave_no_piece_behind() {
        let short = ("sk-abc".to_string(), "env:S".to_string());
        let long = ("abc-longer-0123".to_string(), "env:L".to_string());
        // The short key's end overlaps the start of the long one.
        let text = "echo sk-abc-longer-0123 done";
        let shown = redact_str(text, &[long.clone(), short.clone()]);
        assert_eq!(shown, "echo [redacted:env:S,env:L] done");
        // A key with `/` echoed inside a nested JSON message as `\/`.
        let slash = ("ab/cd-SECRET".to_string(), "env:K".to_string());
        let nested = r#"upstream: {"error":"bad key ab\/cd-SECRET"}"#;
        assert!(!redact_str(nested, &[slash]).contains("SECRET"));
        // Two echoes of one key that overlap each other.
        let k = ("aXaXa".to_string(), "env:K".to_string());
        assert_eq!(
            redact_str("x aXaXaXa y", std::slice::from_ref(&k)),
            "x [redacted:env:K] y"
        );
        let self_named = (
            "sk-name-0001".to_string(),
            "keyring:sk-name-0001".to_string(),
        );
        assert_eq!(
            redact_str("key sk-name-0001", &[self_named]),
            "key [redacted]"
        );
    }

    #[test]
    fn a_cut_front_loses_whatever_could_end_a_key() {
        let keys = vec![("sk-live-0123456789".to_string(), "env:K".to_string())];
        assert_eq!(
            strip_key_end("456789 model not found", &keys),
            " model not found"
        );
        assert_eq!(strip_key_end("unrelated text", &keys), "unrelated text");
        assert_eq!(
            strip_key_end("9 model not found", &keys),
            "9 model not found",
            "too short to strip"
        );
    }

    #[test]
    fn days_are_utc_dates() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(951_782_400_000), "2000-02-29");
        assert_eq!(day_of(1_795_525_069_792), "2026-11-24");
    }
}
