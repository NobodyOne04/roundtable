//! `/log` (ADR 0024): the whole thread as Markdown, built from the transcript, never from
//! the screen, so it copies cleanly in an editor.

use crate::domain::transcript::{EventLine, Kind, Party, day_of};

/// One rendered piece of the thread: a message, a tool line, an error. `/handoff`
/// (ADR 0020) checks each against who it came from and went to, by identity too: a
/// repointed model keeps its id but is not the one that saw the thread.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub text: String,
    pub from: Party,
    pub to: Vec<Party>,
    /// A message (yours or a model's), as opposed to a tool line or an error.
    pub message: bool,
}

/// The thread as Markdown. `offset_at` gives the local UTC offset in seconds at a Unix second,
/// so each time is shifted by its own offset (the loop passes the real one; tests a constant).
pub fn render(title: &str, events: &[EventLine], offset_at: impl Fn(i64) -> i64) -> String {
    let local = |ts: u64| ts.saturating_add_signed(offset_at((ts / 1000) as i64) * 1000);
    let mut out = format!(
        "# {title} · {}\n",
        events
            .first()
            .map_or_else(String::new, |e| day_of(local(e.ts)))
    );
    for entry in entries(events, &offset_at) {
        out += &entry.text;
    }
    out
}

/// The thread's entries in order, as `render` writes them (without its title line).
pub fn entries(events: &[EventLine], offset_at: impl Fn(i64) -> i64) -> Vec<Entry> {
    let local = |ts: u64| ts.saturating_add_signed(offset_at((ts / 1000) as i64) * 1000);
    // Who a message or an ask actually reached: a delivery sent to that exact destination,
    // caused by it (its `parent`; `turn` is the conversation's root, ADR 0010). Being named as a recipient is not enough: a delivery can be refused
    // (a disabled model, a blocked ask), and `/handoff` must not count that as seen.
    let delivered: std::collections::HashSet<(u64, &str, Option<&str>)> = events
        .iter()
        .filter(|e| e.kind == Kind::Delivery && e.payload["status"] == "sent")
        // Older transcripts have no `parent` on a delivery: its `turn` was then the message.
        .filter_map(|e| e.parent.or(e.turn).map(|parent| (parent, e)))
        .flat_map(|(parent, e)| {
            e.to.iter()
                .map(move |p| (parent, p.id.as_str(), p.identity.as_deref()))
        })
        .collect();
    let mut list = vec![];
    for e in events {
        let mut out = String::new();
        let mut message = true;
        let text = |key: &str| e.payload[key].as_str().unwrap_or("").trim_end().to_string();
        let to: Vec<&str> = e.to.iter().map(|p| p.id.as_str()).collect();
        let when = clock(local(e.ts));
        match e.kind {
            Kind::Msg if e.from.id == "user" => {
                out += &format!("\n## you · {when}\n\n{}\n", text("text"));
            }
            // A reply to another model: the answer to its `ask`.
            Kind::Msg if !to.is_empty() && to != ["user"] => {
                // An unfinished answer says so: interrupted or failed, with its partial text.
                let mut status = match e.payload["status"].as_str() {
                    Some("complete") | None => String::new(),
                    Some(other) => format!(" ({other})"),
                };
                if e.payload["draft"] == true {
                    status.push_str(" (draft)");
                }
                out += &format!(
                    "\n> {} → {}{status} · {when}\n>\n{}",
                    e.from.id,
                    to.join(", "),
                    quote(&text("text"))
                );
            }
            Kind::Msg => {
                let status = match e.payload["status"].as_str() {
                    Some("complete") | None => String::new(),
                    Some(other) => format!(" ({other})"),
                };
                out += &format!("\n## {}{status} · {when}\n\n{}\n", e.from.id, text("text"));
            }
            // A REPLY (ADR 0035): a router refusal has no message of its own; every other reply
            // is already the answer's message, so it is not listed twice.
            Kind::Handoff if e.payload["type"] == "REPLY" => {
                if e.payload["status"] != "refused" && e.payload["queued"] != true {
                    // Its answer is already a message above, or it is bookkeeping: not listed.
                    continue;
                } else {
                    out += &format!(
                        "\n> {} → {} (reply {}) · {when}\n>\n{}",
                        e.from.id,
                        to.join(", "),
                        e.payload["status"].as_str().unwrap_or("?"),
                        quote(&text("text"))
                    );
                }
            }
            Kind::Handoff => {
                let blocked = match e.payload["reason"].as_str() {
                    Some(why) => format!(" · blocked: {why}"),
                    None => String::new(),
                };
                // A NOTE starts nothing: not to be read as an ask (ADR 0035).
                let what = if e.payload["type"] == "NOTE" {
                    "note"
                } else {
                    "ask"
                };
                out += &format!(
                    "\n> {} → {} ({what}){blocked} · {when}\n>\n{}",
                    e.from.id,
                    to.join(", "),
                    quote(&text("prompt"))
                );
            }
            Kind::ToolCall => {
                message = false;
                out += &format!("\n`[{}: {}]`\n", e.from.id, text("summary"));
            }
            Kind::Error => {
                message = false;
                out += &format!("\n> ! {}: {}\n", e.from.id, text("text"));
            }
            // A dialogue that ended without its caller's conclusion (ADR 0039).
            Kind::Settle if e.payload.get("dialogue").is_some() => {
                message = false;
                out += &format!(
                    "\n> {}: no conclusion ({}) · {when}\n",
                    to.join(", "),
                    e.payload["reason"].as_str().unwrap_or("?")
                );
            }
            // What a model was told about the table (ADR 0039).
            Kind::Brief => {
                message = false;
                out += &format!(
                    "\n> roundtable → {} (what it was told) · {when}\n>\n{}",
                    to.join(", "),
                    quote(&text("text"))
                );
            }
            // Bookkeeping lines: deliveries, settles, approvals, registry notes.
            _ => continue,
        }
        // A message from the user, or an ask, reached only the recipients a delivery proves.
        let reached = match e.kind {
            Kind::Msg if e.from.id == "user" => true,
            Kind::Handoff => e.payload["type"] != "REPLY",
            _ => false,
        };
        // A model's answer to another model is never proof that the asker saw it: a draft is
        // withheld, and a reply may never reach the asker's next prompt (ADR 0039, 0020).
        let to = if e.kind == Kind::Msg && e.from.id != "user" && !to.is_empty() && to != ["user"] {
            vec![]
        } else if reached {
            e.to.iter()
                .filter(|p| delivered.contains(&(e.seq, p.id.as_str(), p.identity.as_deref())))
                .cloned()
                .collect()
        } else {
            e.to.clone()
        };
        list.push(Entry {
            text: out,
            from: e.from.clone(),
            to,
            message,
        });
    }
    list
}

/// `HH:MM` of a Unix-milliseconds time.
fn clock(ms: u64) -> String {
    let minutes = ms / 60_000;
    format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
}

/// A Markdown quote of `text`, every line prefixed, ending in a newline.
fn quote(text: &str) -> String {
    text.lines()
        .map(|l| format!("> {l}\n").replace("> \n", ">\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::transcript::Party;
    use serde_json::json;

    fn event(
        seq: u64,
        from: &str,
        to: &[&str],
        kind: Kind,
        payload: serde_json::Value,
    ) -> EventLine {
        EventLine {
            seq,
            // 2026-11-25 19:41 UTC plus a minute per line.
            ts: 1_795_635_660_000 + seq * 60_000,
            turn: None,
            parent: None,
            from: Party {
                id: from.into(),
                identity: None,
            },
            to: to
                .iter()
                .map(|id| Party {
                    id: (*id).into(),
                    identity: None,
                })
                .collect(),
            kind,
            payload,
            tokens_in: None,
            tokens_out: None,
        }
    }

    #[test]
    fn a_thread_renders_as_markdown() {
        let events = [
            event(
                0,
                "user",
                &["claude"],
                Kind::Msg,
                json!({"text": "@claude review src/app.rs"}),
            ),
            event(
                1,
                "router",
                &["claude"],
                Kind::Delivery,
                json!({"status": "sent"}),
            ),
            event(
                2,
                "claude",
                &[],
                Kind::ToolCall,
                json!({"summary": "Read src/app.rs"}),
            ),
            event(
                3,
                "claude",
                &["codex"],
                Kind::Handoff,
                json!({"prompt": "Is `submit` safe?\n\nCheck the lock.", "status": "sent"}),
            ),
            event(
                4,
                "codex",
                &["claude"],
                Kind::Msg,
                json!({"text": "Yes.\nThe lock covers it.", "status": "complete"}),
            ),
            event(5, "codex", &[], Kind::Error, json!({"text": "usage limit"})),
            event(
                6,
                "claude",
                &["user"],
                Kind::Msg,
                json!({"text": "Looks fine:\n\n```rust\nfn submit() {}\n```\n", "status": "complete"}),
            ),
            event(
                7,
                "codex",
                &["user"],
                Kind::Msg,
                json!({"text": "", "status": "failed"}),
            ),
            event(
                8,
                "router",
                &[],
                Kind::Status,
                json!({"registry": "default: all"}),
            ),
        ];
        insta::assert_snapshot!(render("review", &events, |_| 0));
    }

    #[test]
    fn a_recipient_saw_a_message_only_if_its_delivery_was_sent() {
        let msg = event(1, "user", &["codex"], Kind::Msg, json!({ "text": "draft" }));
        // Refused (a disabled model): no delivery. The entry names no recipient.
        let alone = entries(std::slice::from_ref(&msg), |_| 0);
        assert!(alone[0].to.is_empty(), "{:?}", alone[0].to);
        // Sent: the delivery, caused by the message (its parent), proves it.
        let sent = |seq, turn, parent| {
            let mut d = event(
                seq,
                "router",
                &["codex"],
                Kind::Delivery,
                json!({ "status": "sent" }),
            );
            d.turn = Some(turn);
            d.parent = Some(parent);
            d
        };
        let both = entries(&[msg.clone(), sent(2, 1, 1)], |_| 0);
        let ids = |e: &Entry| e.to.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&both[0]), ["codex"]);
        // An ask in that turn reached codex: its delivery's parent is the ask, its turn the
        // root message. The ask counts as delivered; the refused message still does not.
        let mut ask = event(
            3,
            "claude",
            &["codex"],
            Kind::Handoff,
            json!({ "type": "ASK", "prompt": "q" }),
        );
        ask.turn = Some(1);
        let listed = entries(&[msg, ask, sent(4, 1, 3)], |_| 0);
        assert!(
            listed[0].to.is_empty(),
            "the message itself was never delivered"
        );
        assert_eq!(ids(&listed[1]), ["codex"]);
    }

    #[test]
    fn a_models_answer_to_another_is_never_counted_as_seen() {
        let reply = event(
            1,
            "codex",
            &["claude"],
            Kind::Msg,
            json!({ "text": "looks fine", "status": "complete" }),
        );
        assert!(entries(&[reply], |_| 0)[0].to.is_empty());
    }

    #[test]
    fn times_follow_the_offset() {
        let events = [event(0, "user", &[], Kind::Msg, json!({"text": "hi"}))];
        assert!(render("t", &events, |_| 7 * 3600).contains("## you · 02:41"));
        assert!(render("t", &events, |_| 7 * 3600).starts_with("# t · 2026-11-26"));
    }

    #[test]
    fn an_empty_thread_has_only_its_title() {
        assert_eq!(render("t", &[], |_| 0), "# t · \n");
    }
}
