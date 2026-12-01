//! `/compact` sizing (ADR 0021) and the token estimate it and history fitting use
//! (ADR 0005). Pure: the requests are made by `adapters::openai`.

/// Tokens of `text`, estimated: chars/3 plus one per non-ASCII char, so code, CJK and
/// emoji are not undercounted (ADR 0005). Deliberately pessimistic.
pub fn estimate(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    let non_ascii = text.chars().filter(|c| !c.is_ascii()).count() as u64;
    chars.div_ceil(3) + non_ascii
}

pub(crate) fn compact_system(id: &str) -> String {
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
pub(crate) fn chunk_room(id: &str, window: u64, summary: Option<u64>) -> Result<u64, String> {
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
pub(crate) fn compact_chunk(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_are_pessimistic_for_non_ascii() {
        assert_eq!(estimate("abcdef"), 2);
        assert_eq!(estimate("日本語"), 1 + 3);
        assert_eq!(estimate(""), 0);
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
}
