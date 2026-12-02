use super::*;
use crate::agent::PEvent;
use crate::app::{Effect, Event};
use crate::app::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn plain(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn input_wraps_by_display_width() {
    assert_eq!(input_lines("", 10), ["> "]);
    assert_eq!(input_lines("hi", 10), ["> hi"]);
    // Exactly full: the cursor goes on a fresh row.
    assert_eq!(input_lines("12345678", 10), ["> 12345678", ""]);
    assert_eq!(input_lines("123456789", 10), ["> 12345678", "9"]);
    assert_eq!(input_lines("ab\ncd", 10), ["> ab", "cd"]);
    assert_eq!(input_lines("ab\n", 10), ["> ab", ""]);
    // Wide characters take two columns and never split across rows.
    assert_eq!(input_lines("日本語です", 7), ["> 日本", "語です"]);
    // A joined emoji is one grapheme: it moves to the next row whole.
    assert_eq!(input_lines("abc👩‍💻", 6), ["> abc", "👩‍💻"]);
    // A width of zero still makes progress.
    assert_eq!(input_lines("ab", 0).len(), 5);
}

#[test]
fn markdown_keeps_the_text_and_marks_its_structure() {
    let lines = markdown(
        "# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n\n3. three\n4. four\n\n```rust\nlet x = 1;\n```",
    );
    assert_eq!(
        plain(&lines),
        [
            "Title",
            "Some bold and code.",
            "• one",
            "• two",
            "3. three",
            "4. four",
            "  rust",
            "  let x = 1;"
        ]
    );
    let bold = &lines[1].spans[1];
    assert_eq!(bold.content, "bold");
    assert!(bold.style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn helpers() {
    assert_eq!(bar(0.5, 4), "██░░");
    assert_eq!(short(41_200), "41k");
    assert_eq!(clip("a long title here", 6), "a lon…");
}

#[test]
fn paging_moves_the_view_even_with_a_line_selected() {
    let mut app = App::default();
    for n in 0..40 {
        app.note(format!("line {n}"), false);
    }
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    // Draws as the loop does, feeding back where the chat was shown; returns the title.
    let draw = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        let mut shown = 0;
        terminal.draw(|frame| shown = draw(frame, app)).unwrap();
        app.update(Event::Viewport(shown));
        terminal.backend().buffer().content[..60]
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    app.update(key(KeyCode::Esc));
    assert!(!draw(&mut app).contains("scrolled up"));
    app.update(key(KeyCode::PageUp));
    assert!(draw(&mut app).contains("scrolled up 10 lines"));
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    assert!(draw(&mut app).contains("scrolled up 20 lines"));
    // Moving the selection brings it back into view.
    app.update(key(KeyCode::Char('G')));
    assert!(!draw(&mut app).contains("scrolled up"));
    // The selection above the view, then PgUp: further up, never back down.
    for _ in 0..25 {
        app.update(key(KeyCode::Char('k')));
    }
    let before = draw(&mut app);
    let up = |t: &str| {
        t.split("scrolled up ")
            .nth(1)
            .and_then(|r| r.split(' ').next()?.parse::<u16>().ok())
            .unwrap_or(0)
    };
    app.update(key(KeyCode::PageUp));
    assert!(up(&draw(&mut app)) > up(&before), "{before}");
    // gg then PgDn before any redraw: the PgDn is not lost.
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::PageDown));
    let top = up(&draw(&mut app));
    assert!(top > 0, "drawn once: at the top");
    assert_eq!(
        up(&draw(&mut app)),
        top - 10,
        "the PgDn is applied once the top is known"
    );
    app.update(key(KeyCode::Char('G')));
    draw(&mut app);
    // At the top after gg, PgDn comes down at once.
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    let top = up(&draw(&mut app));
    app.update(key(KeyCode::PageDown));
    assert_eq!(up(&draw(&mut app)), top - 10);
}

#[test]
fn a_chat_longer_than_u16_rows_still_shows_its_newest_line() {
    let mut app = App::default();
    for n in 0..70_000 {
        app.note(format!("line {n}"), false);
    }
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::NONE,
    )));
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("line 69999"), "the newest line is on screen");
    assert!(!text.contains("scrolled up"));
    // From the very top, PgDn moves ten rows, not thousands.
    let mut shown = 0;
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    app.update(key(KeyCode::Char('g')));
    app.update(key(KeyCode::Char('g')));
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    terminal.draw(|frame| shown = draw(frame, &app)).unwrap();
    app.update(Event::Viewport(shown));
    app.update(key(KeyCode::PageDown));
    terminal.draw(|frame| shown = draw(frame, &app)).unwrap();
    let top_row: String = terminal.backend().buffer().content[60..120]
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(top_row.contains("line 10 "), "{top_row}");
    // One entry alone past u16::MAX rows: its last line still shows at the bottom.
    let mut app = App::default();
    let huge: Vec<String> = (0..70_000).map(|n| format!("row {n}")).collect();
    app.note(huge.join("\n"), false);
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(
        text.contains("row 69999"),
        "the end of the huge entry is on screen"
    );
}

#[test]
fn g_shows_the_end_of_a_last_reply_taller_than_the_pane() {
    let mut app = App::default();
    app.note("first".into(), false);
    let tall: Vec<String> = (0..50).map(|n| format!("row {n}")).collect();
    app.note(tall.join("\n"), false);
    let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    app.update(key('k'));
    app.update(key('G'));
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("row 49"), "the reply's end, not its start");
    assert!(!text.contains("scrolled up"));
}

#[test]
fn one_unbroken_line_past_u16_rows_shows_its_end() {
    let mut app = App::default();
    app.note(format!("{}END", "a".repeat(58 * 70_000)), false);
    let screen = render(&app, 60, 12);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("END"));
}

#[test]
fn g_in_a_huge_thread_list_shows_the_picked_thread() {
    let mut app = App::default();
    app.update(Event::Threads(
        (0..70_000)
            .map(|n| crate::app::ThreadRow {
                id: format!("{n}"),
                title: format!("thread {n}"),
                day: "2026-11-25".into(),
                elsewhere: false,
            })
            .collect(),
    ));
    app.update(Event::Resize(130));
    let key = |c| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Char('h')));
    app.update(key(KeyCode::Char('G')));
    let screen = render(&app, 130, 14);
    let text: String = screen.buffer().content.iter().map(|c| c.symbol()).collect();
    assert!(text.contains("thread 69999"));
}

fn render(app: &App, width: u16, height: u16) -> TestBackend {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            draw(frame, app);
        })
        .unwrap();
    terminal.backend().clone()
}

#[test]
fn draws_the_completion_popup_and_a_scrolled_view() {
    let mut app = App::default();
    for c in "/mo".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    insta::assert_snapshot!("popup", render(&app, 60, 12));
    let mut app = App::default();
    for n in 0..12 {
        app.note(format!("line {n}"), false);
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::PageUp,
        KeyModifiers::NONE,
    )));
    insta::assert_snapshot!("scrolled", render(&app, 60, 9));
}

#[test]
fn draws_three_panes_when_wide_and_one_when_narrow() {
    let mut app = App::default();
    app.update(Event::Threads(vec![
        crate::app::ThreadRow {
            id: "01A".into(),
            title: "fix the login bug".into(),
            day: "2026-11-25".into(),
            elsewhere: false,
        },
        crate::app::ThreadRow {
            id: "01B".into(),
            title: "review in another repo".into(),
            day: "2026-11-24".into(),
            elsewhere: true,
        },
    ]));
    for c in "@claude check with codex".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    let asked = app.update(Event::Asked {
        ask: 1,
        caller: "claude".into(),
        to: "codex".into(),
        prompt: "is the **fix** right?\nline two".into(),
        kind: "ASK".into(),
        request: String::new(),
    });
    // The loop writes the ask, then the ask is acknowledged and dispatched (ADR 0035).
    let saved = asked.iter().find_map(|e| match e {
        Effect::Record { link, .. } => Some(link.key),
        _ => None,
    });
    app.update(Event::AskSaved(saved.expect("the ask is recorded")));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Message("Yes, `ok`.".into()),
    ));
    // Esc to Normal mode, k up to the handoff, Enter expands it (ADR 0015).
    app.update(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    let handoff = app
        .lines
        .iter()
        .position(|l| l.kind == crate::app::LineKind::Handoff)
        .unwrap();
    while app.selected_line != Some(handoff) {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    insta::assert_snapshot!("wide", render(&app, 130, 14));
    insta::assert_snapshot!("narrow", render(&app, 80, 14));
}

#[test]
fn draws_the_empty_table() {
    insta::assert_snapshot!(render(&App::default(), 60, 8));
}

#[test]
fn draws_a_conversation_scrolled_to_the_newest_line() {
    let mut app = App::default();
    for c in "@all review the plan".chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    app.update(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Tool("cat CLAUDE.md".into()),
    ));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Message("Looks fine.".into()),
    ));
    app.update(Event::Agent(
        "codex".into(),
        PEvent::Done(Outcome::Complete),
    ));
    app.update(Event::Agent(
        "claude".into(),
        PEvent::TextDelta("Two notes:\n1. a".into()),
    ));
    insta::assert_snapshot!(render(&app, 60, 10));
}

/// The screen and where the cursor ended up.
fn render_with_cursor(app: &App, width: u16, height: u16) -> (TestBackend, (u16, u16)) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            draw(frame, app);
        })
        .unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    (terminal.backend().clone(), (cursor.x, cursor.y))
}

#[test]
fn a_long_prompt_wraps_and_keeps_the_cursor_in_view() {
    let mut app = App::default();
    let prompt = "please review the writer lock and tell me whether a crash mid-turn leaves the marker behind";
    for c in prompt.chars() {
        app.update(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }
    let (screen, cursor) = render_with_cursor(&app, 60, 12);
    insta::assert_snapshot!("long_input", screen);
    // "> " + 91 characters in 58 columns: 58 on the first row, 35 on the second.
    assert_eq!(cursor, (36, 9));
}

#[test]
fn a_tall_prompt_shows_its_last_rows() {
    let mut app = App::default();
    let text = (1..=12)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.update(Event::Paste(text));
    let (screen, cursor) = render_with_cursor(&app, 60, 16);
    insta::assert_snapshot!("tall_input", screen);
    assert_eq!(cursor, (8, 13));
}

#[test]
fn a_nested_reply_wraps_inside_its_indent() {
    let line = ChatLine {
        who: "    codex → claude".into(),
        text: "take the lock first, then refresh the token and retry once".into(),
        kind: LineKind::Reply(Outcome::Complete),
        expanded: false,
    };
    let rows: Vec<Line> = chat_lines(&line, false, &|w| w.to_string(), &|_| Color::Blue)
        .into_iter()
        .flat_map(|l| hang(l, 24))
        .collect();
    let shown = plain(&rows);
    assert!(shown.len() > 2, "{shown:?}");
    for row in &shown {
        assert!(row.starts_with("    ") && row.width() <= 24, "{row:?}");
    }
    // Words move down whole, and nothing is lost.
    assert!(
        shown
            .iter()
            .any(|r| r.trim_start().starts_with("take") || r.contains("› take"))
    );
    let words: String = shown.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
    assert!(words.ends_with("and retry once"), "{words}");
    // A wide grapheme after a carried word still fits inside the indent.
    let tight = Line::from(vec![
        Span::raw("    "),
        Span::raw(format!("a {}界", "b".repeat(17))),
    ]);
    for row in plain(&hang(tight, 24)) {
        assert!(row.width() <= 24, "{row:?}");
    }
    // A word that exactly fills the row stays on it when only the space after it overflows.
    let exact = Line::from(vec![
        Span::raw("    "),
        Span::raw(format!("{} next", "w".repeat(20))),
    ]);
    assert_eq!(
        plain(&hang(exact, 24))[0],
        format!("    {}", "w".repeat(20))
    );
    // Leading spaces (indented code) are no break, and no blank row is made.
    let code = Line::from(vec![
        Span::raw("    "),
        Span::raw(format!("    {}", "x".repeat(40))),
    ]);
    assert!(plain(&hang(code, 24)).iter().all(|r| !r.trim().is_empty()));
    let trailing = Line::from(vec![
        Span::raw("    "),
        Span::raw(format!("{} ", "w".repeat(20))),
    ]);
    assert_eq!(plain(&hang(trailing, 24)).len(), 1);
    // An expanded tool body wraps under itself, not under the `⎿`.
    let tool = ChatLine {
        who: "  codex".into(),
        text: "y".repeat(60),
        kind: LineKind::Tool,
        expanded: true,
    };
    let rows: Vec<Line> = chat_lines(&tool, false, &|w| w.to_string(), &|_| Color::Blue)
        .into_iter()
        .flat_map(|l| hang(l, 24))
        .collect();
    assert!(
        plain(&rows)[1..].iter().all(|r| r.starts_with("      y")),
        "{:?}",
        plain(&rows)
    );
    // Measured as the pane measures: each row is one row on screen, Japanese voicing marks too.
    let kana = Line::from(vec![Span::raw("    "), Span::raw("ｶﾞ".repeat(30))]);
    for row in hang(kana, 24) {
        assert_eq!(
            Paragraph::new(row.clone())
                .wrap(Wrap { trim: false })
                .line_count(24),
            1,
            "{row:?}"
        );
    }
    // Control characters are filtered as the pane filters them, never measured.
    let tabs = Line::from(vec![Span::raw("    "), Span::raw("a\tb\r".repeat(20))]);
    assert!(!hang(tabs, 24).is_empty());
    // A pane narrower than the indent keeps half of it, and every row still fits.
    let narrow = Line::from(vec![Span::raw(" ".repeat(12)), Span::raw("z".repeat(30))]);
    for row in plain(&hang(narrow, 12)) {
        assert!(row.width() <= 12 && row.starts_with("      z"), "{row:?}");
    }
    // An ideographic space is a break: the next word moves down whole.
    let cjk = Line::from(vec![
        Span::raw("    "),
        Span::raw(format!("{}\u{3000}{}", "a".repeat(15), "b".repeat(10))),
    ]);
    assert!(
        plain(&hang(cjk, 24))
            .iter()
            .any(|r| r.trim_start() == "b".repeat(10))
    );
    // Two spans of one style stay two spans: a character and its variation selector, kept
    // apart by the line, are not joined into a wider symbol.
    let emoji = Line::from(vec![
        Span::raw("    "),
        Span::raw("x ".repeat(12)),
        Span::raw("\u{a9}"),
        Span::raw("\u{fe0f}"),
    ]);
    for row in hang(emoji, 24) {
        assert_eq!(
            Paragraph::new(row.clone())
                .wrap(Wrap { trim: false })
                .line_count(24),
            1,
            "{row:?}"
        );
    }
    // A row at the margin (yours) is left to the pane.
    let yours = Line::from("you › a long message that the pane wraps by itself as before");
    assert_eq!(hang(yours.clone(), 10), [yours]);
}
