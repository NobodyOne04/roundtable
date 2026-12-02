//! The screen (ADR 0009): threads on the left, the conversation in the middle, each
//! participant's context on the right, the input and a status line at the bottom. Colours
//! come from the 16-colour palette, so light and dark terminals both work.

use pulldown_cmark::{CodeBlockKind, Event as Md, HeadingLevel, Parser, Tag, TagEnd};
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, ChatLine, Focus, LineKind};
use crate::domain::turn::Outcome;

/// Side panes only where the chat keeps at least 60 columns (ADR 0009).
use crate::app::WIDE;
const THREADS_WIDTH: u16 = 26;
const CONTEXT_WIDTH: u16 = 30;
/// The input box's most rows of text; a longer input shows its last rows.
const INPUT_MAX_ROWS: usize = 8;

/// Draws the screen; returns how many lines the chat is shown scrolled up from its newest
/// line, after clamping and following the selection, so paging can start from there.
pub fn draw(frame: &mut Frame, app: &App) -> usize {
    // The input wraps to the box and grows with its rows, up to a few; past that it shows
    // the last ones, where the cursor is. The box spans the whole width, inside its border.
    let input_lines = input_lines(&app.input, frame.area().width.saturating_sub(2) as usize);
    let input_rows = input_lines.len().clamp(1, INPUT_MAX_ROWS) as u16;
    let completions = app.completions();
    let popup_rows = completions.len().min(6) as u16;
    let [main, popup_area, input_area, status_area] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(if popup_rows > 0 { popup_rows + 2 } else { 0 }),
        Constraint::Length(input_rows + 2),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let wide = main.width >= WIDE;
    let threads_w = if wide && app.show_threads {
        THREADS_WIDTH
    } else {
        0
    };
    let context_w = if wide && app.show_context {
        CONTEXT_WIDTH
    } else {
        0
    };
    let [threads_area, chat_area, context_area] = Layout::horizontal([
        Constraint::Length(threads_w),
        Constraint::Min(60.min(main.width)),
        Constraint::Length(context_w),
    ])
    .areas(main);

    if threads_w > 0 {
        draw_threads(frame, app, threads_area);
    }
    let shown_scroll = draw_chat(frame, app, chat_area);
    if context_w > 0 {
        draw_context(frame, app, context_area);
    }
    if popup_rows > 0 {
        let items: Vec<Line> = completions
            .iter()
            .take(6)
            .enumerate()
            .map(|(i, c)| {
                let style = if i == 0 {
                    Style::new().add_modifier(Modifier::BOLD)
                } else {
                    Style::new().add_modifier(Modifier::DIM)
                };
                // A mention shows the name it is known by in the chat (ADR 0036).
                let name = c.strip_prefix('@').and_then(|id| app.display_name(id));
                match name {
                    Some(name) => Line::from(vec![
                        Span::styled(c.clone(), style),
                        Span::styled(
                            format!("  {name}"),
                            Style::new().add_modifier(Modifier::DIM),
                        ),
                    ]),
                    None => Line::styled(c.clone(), style),
                }
            })
            .collect();
        let popup = Paragraph::new(items).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::DarkGray))
                .title(" Tab completes "),
        );
        frame.render_widget(popup, popup_area);
    }

    let visible = input_lines
        .len()
        .min(input_area.height.saturating_sub(2) as usize);
    let shown = &input_lines[input_lines.len() - visible..];
    let input = Paragraph::new(
        shown
            .iter()
            .map(|l| Line::raw(l.clone()))
            .collect::<Vec<_>>(),
    )
    .block(focused(
        Block::bordered().title_bottom(if app.focus == Focus::Input {
            " Enter send · Alt-Enter new line · Esc normal mode · /help "
        } else {
            " i insert · j/k move · gg/G · o open · y copy · x cancel · ? help "
        }),
        app.focus == Focus::Input,
    ));
    frame.render_widget(input, input_area);
    // The mode, vim-style (ADR 0015): Insert while the input has the keys.
    let mode = if app.focus == Focus::Input {
        "-- INSERT --"
    } else {
        "-- NORMAL --"
    };
    let status = Paragraph::new(Line::from(vec![
        // Insert is a solid accent pill; Normal is accent text (archminimal, ADR 0009 palette).
        Span::styled(
            format!(" {mode} "),
            if app.focus == Focus::Input {
                Style::new()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            },
        ),
        Span::styled(
            format!("· {}", app.status_line()),
            Style::new().add_modifier(Modifier::DIM),
        ),
        // Plan windows at 80% or more (ADR 0014); the clock is read here, not in `App`.
        Span::styled(
            crate::domain::limits::warnings(
                &app.shown_limits(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
            )
            .iter()
            .map(|w| format!(" · {w}"))
            .collect::<String>(),
            Style::new().fg(Color::Yellow),
        ),
    ]));
    frame.render_widget(status, status_area);
    if app.focus == Focus::Input {
        // The cursor is always at the end of the input: after the last row.
        let last = shown.last().map_or(0, |l| l.width()) as u16;
        let row = visible.saturating_sub(1) as u16;
        frame.set_cursor_position(Position::new(
            (input_area.x + 1 + last).min(input_area.right().saturating_sub(2)),
            input_area.y + 1 + row,
        ));
    }
    shown_scroll
}

/// `"> " + input`, hard-wrapped to `width` columns by display width, so the cursor lands
/// exactly after the last row. A row that fills the width is followed by an empty one: the
/// cursor needs a cell after the text.
fn input_lines(input: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![];
    for line in format!("> {input}").split('\n') {
        let mut row = String::new();
        let mut used = 0;
        // By grapheme, as the terminal draws them: `👩‍💻` is one two-column cell pair.
        for g in line.graphemes(true) {
            let w = g.width();
            if used + w > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(g);
            used += w;
        }
        rows.push(row);
    }
    if rows.last().is_some_and(|r| r.width() >= width) {
        rows.push(String::new());
    }
    rows
}

/// Rounded borders; the focused pane's is cyan (the archminimal accent, palette 6), the
/// others dark grey (palette 8). Colours are ANSI, so the terminal's theme maps them.
fn focused(block: Block<'static>, focus: bool) -> Block<'static> {
    let colour = if focus { Color::Cyan } else { Color::DarkGray };
    block
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(colour))
}

fn draw_chat(frame: &mut Frame, app: &App, area: Rect) -> usize {
    let width = area.width.saturating_sub(2);
    let inner_height = area.height.saturating_sub(2) as usize;
    let selected = (app.focus == Focus::Chat)
        .then_some(app.selected_line)
        .flatten();
    // Every rendered line with its wrapped row count, measured once; `entry_start[i]` is the
    // index of entry `i`'s first line. Rows are `usize`: a long thread, or one huge entry,
    // can pass `u16::MAX` wrapped rows, more than the widget's own offset can address.
    let mut lines: Vec<(Line, usize)> = Vec::new();
    let mut entry_start = Vec::with_capacity(app.lines.len() + 1);
    for (i, line) in app.lines.iter().enumerate() {
        entry_start.push(lines.len());
        for l in chat_lines(
            line,
            selected == Some(i),
            &|who| app.display_who(who),
            &|who| speaker_colour(app, who),
        )
        .into_iter()
        .flat_map(|l| hang(l, width))
        .flat_map(|l| split_tall(l, width))
        {
            let rows = Paragraph::new(l.clone())
                .wrap(Wrap { trim: false })
                .line_count(width);
            lines.push((l, rows));
        }
    }
    entry_start.push(lines.len());
    // `row_start[k]`: the row line `k` begins at; the last item is the total.
    let mut row_start = Vec::with_capacity(lines.len() + 1);
    let mut total = 0usize;
    row_start.push(total);
    for (_, rows) in &lines {
        total += rows;
        row_start.push(total);
    }
    // Keep the newest lines in view unless scrolled back (PgUp).
    let bottom = total.saturating_sub(inner_height);
    let mut top = bottom.saturating_sub(app.scroll);
    // In Normal mode the selected line stays in view (j/k move it, ADR 0015).
    if let Some(i) = (app.focus == Focus::Chat && app.follow_selection)
        .then_some(app.selected_line)
        .flatten()
        .filter(|&i| i < app.lines.len())
    {
        let (start, end) = (row_start[entry_start[i]], row_start[entry_start[i + 1]]);
        if start < top {
            top = start;
        } else if end > top + inner_height {
            top = end.saturating_sub(inner_height).min(start);
        }
    }
    let top = top.min(bottom);
    let scrolled = bottom - top;
    let title = if scrolled > 0 {
        format!(" roundtable · scrolled up {scrolled} lines (PgDn) ")
    } else {
        " roundtable ".to_string()
    };
    // The widget gets the rendered lines from the one holding row `top` on, and an offset
    // into that line only: under `u16::MAX` unless a single line wraps that far.
    let first = row_start.partition_point(|&r| r <= top).saturating_sub(1);
    let offset = u16::try_from(top - row_start[first.min(lines.len())]).unwrap_or(u16::MAX);
    let text = if app.lines.is_empty() {
        let hint = if app.default_is_everyone() {
            "Nothing at the table yet. Type to everyone, start with @<id> for one, or /help."
        } else {
            "Nothing at the table yet. Type to Claude, start with @codex or @all, or /help."
        };
        Text::styled(hint, Style::new().add_modifier(Modifier::DIM))
    } else {
        Text::from(
            lines
                .into_iter()
                .skip(first)
                .map(|(l, _)| l)
                .collect::<Vec<_>>(),
        )
    };
    let chat = Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .scroll((offset, 0))
        .block(focused(
            Block::bordered().title(title),
            app.focus == Focus::Chat,
        ));
    frame.render_widget(chat, area);
    scrolled
}

/// A line that would wrap to more than `TALL` rows, cut into lines of at most `TALL` rows'
/// worth of text, so the widget's `u16` offset never has to reach into one line further
/// than that. Wrapping at the cuts may differ slightly from the uncut line, and the pieces
/// keep the line's style, not each span's: only for text this long.
fn split_tall(line: Line<'static>, width: u16) -> Vec<Line<'static>> {
    const TALL: usize = 1024;
    let per_piece = (width.max(1) as usize) * TALL;
    if line.width() <= per_piece {
        return vec![line];
    }
    let (style, text) = (line.style, line.to_string());
    let mut pieces = vec![];
    let (mut piece, mut used) = (String::new(), 0);
    for g in text.graphemes(true) {
        if used + g.width() > per_piece {
            pieces.push(Line::styled(std::mem::take(&mut piece), style));
            used = 0;
        }
        piece.push_str(g);
        used += g.width();
    }
    pieces.push(Line::styled(piece, style));
    pieces
}

fn draw_threads(frame: &mut Frame, app: &App, area: Rect) {
    let focus = app.focus == Focus::Threads;
    let width = area.width.saturating_sub(4) as usize;
    let rows: Vec<Line> = if app.threads.is_empty() {
        vec![Line::styled(
            "no threads yet",
            Style::new().add_modifier(Modifier::DIM),
        )]
    } else {
        app.threads
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut style = Style::new();
                if t.elsewhere {
                    style = style.add_modifier(Modifier::DIM);
                }
                if focus && i == app.thread_pick {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                Line::styled(clip(&t.title, width), style)
            })
            .collect()
    };
    // The picked thread stays in view (`G` in a long list): rows before it are skipped as
    // `usize`, never squeezed into the widget's `u16` offset.
    let inner = area.height.saturating_sub(2) as usize;
    let top = (app.thread_pick + 1).saturating_sub(inner);
    let rows: Vec<Line> = rows.into_iter().skip(top).collect();
    let block = focused(Block::bordered().title(" threads "), focus);
    frame.render_widget(Paragraph::new(rows).block(block), area);
}

fn draw_context(frame: &mut Frame, app: &App, area: Rect) {
    let mut rows = vec![];
    // Once per draw, not per row.
    let limits = app.shown_limits();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    for r in app.context_rows() {
        let name = Style::new()
            .fg(speaker_colour(app, &r.id))
            .add_modifier(Modifier::BOLD);
        let state = Style::new().add_modifier(if r.state == "streaming" {
            Modifier::ITALIC
        } else {
            Modifier::DIM
        });
        // A full plan window blocks the CLI until it resets (ADR 0014).
        let limited = limits
            .get(&r.id)
            .and_then(|l| crate::domain::limits::blocked_until(l, now))
            .map(|until| {
                let local = |s: i64| crate::domain::limits::local_ms(s, utc_offset_at);
                crate::domain::limits::when(local(until), local(now as i64 / 1000))
            });
        // The name (ADR 0036), then the id it routes by and the model it runs.
        rows.push(Line::from(vec![
            Span::styled(r.name.clone(), name),
            Span::styled(format!(" {}", r.state), state),
        ]));
        let route = match &r.model {
            Some(model) => format!("  @{} · {model}", r.id),
            None => format!("  @{}", r.id),
        };
        rows.push(Line::styled(
            route,
            Style::new().add_modifier(Modifier::DIM),
        ));
        // Own rows: the pane is 28 columns inside. A date (a week away) doesn't fit beside
        // the label, so it goes on the next row.
        if let Some(when) = limited {
            let yellow = Style::new().fg(Color::Yellow);
            if when.len() <= 9 {
                rows.push(Line::styled(format!("  limited until {when}"), yellow));
            } else {
                rows.push(Line::styled("  limited until", yellow));
                rows.push(Line::styled(format!("    {when}"), yellow));
            }
        }
        // A bar only when the fill is knowable (ADR 0009); `?` for CLI agents.
        let fill = match r.fill {
            Some(f) => format!("{} ~{:.0}%", bar(f, 8), f * 100.0),
            None => "?".to_string(),
        };
        rows.push(Line::from(format!(
            "  {fill}  {}↑ {}↓",
            short(r.tokens.0),
            short(r.tokens.1)
        )));
        if let Some(role) = r.role {
            rows.push(Line::styled(
                format!("  {role}"),
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(" context ")
        .border_style(Style::new().fg(Color::DarkGray));
    frame.render_widget(Paragraph::new(rows).block(block), area);
}

fn bar(fraction: f64, width: usize) -> String {
    let filled = ((fraction * width as f64).round() as usize).min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

/// `41k`-style token counts.
fn short(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

fn clip(text: &str, width: usize) -> String {
    let first = text.lines().next().unwrap_or("");
    if first.chars().count() <= width {
        first.to_string()
    } else {
        let cut: String = first.chars().take(width.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// A speaker's colour: its provider's, so `claude-2` matches `claude` (ADR 0036).
fn speaker_colour(app: &App, who: &str) -> Color {
    // A sub-thread's indentation is not part of the name (ADR 0039).
    let who = who.trim_start();
    let id = who.split(' ').next().unwrap_or(who);
    match app.provider_of(id) {
        Some("claude") => Color::Magenta,
        Some("codex") => Color::Blue,
        Some(_) => Color::Green,
        None => colour(id),
    }
}

/// Stable colour per speaker, from the 16-colour palette (ADR 0009). With archminimal in
/// Ghostty these are its own colours: claude magenta, codex blue, free models green, you
/// the plain foreground, roundtable's notes dark grey.
fn colour(who: &str) -> Color {
    match who.split(' ').next() {
        Some("claude") => Color::Magenta,
        Some("codex") => Color::Blue,
        Some("roundtable") => Color::DarkGray,
        Some("you") => Color::Reset,
        Some(_) => Color::Green,
        None => Color::Reset,
    }
}

/// `label` turns a speaker's id into what the chat shows; `speaker` gives its colour
/// (ADR 0036): by provider, so two instances of one CLI share it.
pub fn chat_lines(
    line: &ChatLine,
    selected: bool,
    label: &dyn Fn(&str) -> String,
    speaker: &dyn Fn(&str) -> Color,
) -> Vec<Line<'static>> {
    let mut who = Style::new()
        .fg(speaker(&line.who))
        .add_modifier(Modifier::BOLD);
    if selected {
        who = who.add_modifier(Modifier::REVERSED);
    }
    let dim = Style::new().add_modifier(Modifier::DIM);
    // Its place in the thread (ADR 0039): the indent is every row's own first span, so the
    // pane wraps a row inside it (`hang`).
    let name = line.who.trim_start();
    let pad = &line.who[..line.who.len() - name.len()];
    let indented = |mut row: Line<'static>| {
        if !pad.is_empty() {
            row.spans.insert(0, Span::raw(pad.to_string()));
        }
        row
    };
    // Tool and handoff lines: one row until expanded (ADR 0009).
    if line.expandable() {
        let (head, marker) = match line.kind {
            LineKind::Tool => (format!("⎿ {} ran ", label(name)), "tool"),
            _ => (format!("⎿ {} ", label(name)), "handoff"),
        };
        let arrow = if line.expanded { "▾" } else { "▸" };
        let out = vec![Line::from(vec![
            Span::styled(head, who),
            Span::styled(format!("[{marker} {arrow}] "), dim),
            Span::styled(
                if line.expanded {
                    String::new()
                } else {
                    clip(&line.text, 60)
                },
                dim,
            ),
        ])];
        let mut out: Vec<Line<'static>> = out.into_iter().map(indented).collect();
        if line.expanded {
            // The body's own step is part of the indent, so a wrapped row stays under it.
            out.extend(line.text.lines().map(|row| {
                Line::from(vec![
                    Span::raw(format!("{pad}    ")),
                    Span::raw(row.to_string()),
                ])
            }));
        }
        return out;
    }
    let body = match line.kind {
        LineKind::Error => Style::new().fg(Color::Red),
        LineKind::Info => dim,
        // A tool approval card (ADR 0018): it waits on the owner.
        LineKind::Approval(_) => Style::new().fg(Color::Yellow),
        _ => Style::new(),
    };
    let suffix = match line.kind {
        LineKind::Streaming => " …",
        LineKind::Reply(Outcome::Interrupted) => " [interrupted]",
        LineKind::Reply(Outcome::Failed) => " [failed]",
        _ => "",
    };
    let head = Span::styled(format!("{} › ", label(name)), who);
    // Replies are Markdown (ADR 0009); everything else is plain text.
    let mut rows = if matches!(line.kind, LineKind::Reply(_) | LineKind::Streaming) {
        markdown(&line.text)
    } else {
        line.text
            .lines()
            .map(|row| Line::styled(row.to_string(), body))
            .collect()
    };
    if rows.is_empty() {
        rows.push(Line::default());
    }
    rows[0].spans.insert(0, head);
    if let Some(last) = rows.last_mut() {
        last.push_span(Span::styled(suffix, dim));
    }
    rows.into_iter().map(indented).collect()
}

/// An indented row (its first span only spaces) wider than `width`, wrapped inside its indent:
/// every piece starts with the indent, so a nested reply stays one block (ADR 0039). Breaks at
/// a space where it can, else inside a word. Widths are the pane's own (`CellWidth`, as its
/// wrap counts them), and only one row is buffered at a time. Any other row is left to the
/// pane.
fn hang(line: Line<'static>, width: u16) -> Vec<Line<'static>> {
    let full = match line.spans.first() {
        Some(s) if !s.content.is_empty() && s.content.chars().all(|c| c == ' ') => s.content.len(),
        _ => return vec![line],
    };
    let cell = |g: &str| usize::from(g.cell_width());
    // The pane's own graphemes: control characters filtered out, as its wrap does.
    let total: usize = line.spans[1..]
        .iter()
        .flat_map(|s| s.styled_graphemes(Style::new()))
        .map(|g| cell(g.symbol))
        .sum::<usize>()
        + full;
    if total <= width as usize {
        return vec![line];
    }
    // A pane too narrow for the whole indent keeps at most half of it for the indent.
    let pad = " ".repeat(full.min(width as usize / 2));
    let room = (width as usize).saturating_sub(pad.len()).max(1);
    // Where a row may break: whitespace as ratatui's own wrap sees it (not a no-break space),
    // and the zero-width space.
    let gap = |g: &str| {
        g == "\u{200b}" || (g.chars().all(char::is_whitespace) && g != "\u{a0}" && !g.is_empty())
    };
    // Each grapheme keeps its span (by index): pieces of one span are joined again, never
    // graphemes the line kept apart, so nothing measured changes width.
    let finish = |row: Vec<(&str, usize)>| {
        let mut spans = vec![Span::raw(pad.clone())];
        let mut last = None;
        for (g, from) in row {
            match spans.last_mut() {
                Some(span) if last == Some(from) => span.content.to_mut().push_str(g),
                _ => spans.push(Span::styled(g.to_string(), line.spans[from].style)),
            }
            last = Some(from);
        }
        Line::from(spans).style(line.style)
    };
    let mut out = vec![];
    let mut row: Vec<(&str, usize)> = vec![];
    let mut used = 0;
    for (from, span) in line.spans.iter().enumerate().skip(1) {
        for grapheme in span.styled_graphemes(Style::new()) {
            let g = grapheme.symbol;
            let w = cell(g);
            if used + w > room && used > 0 {
                if gap(g) {
                    // The separator overflows: the row ends here, and the separator goes.
                    out.push(finish(std::mem::take(&mut row)));
                    used = 0;
                    continue;
                }
                // Back to the last gap after some text: the word moves down whole. Leading
                // spaces (indented code) are not a break.
                let cut = row
                    .iter()
                    .rposition(|(c, _)| gap(c))
                    .filter(|&i| row[..i].iter().any(|(c, _)| !gap(c)))
                    .map_or(row.len(), |i| i + 1);
                let carry = row.split_off(cut);
                out.push(finish(std::mem::replace(&mut row, carry)));
                used = row.iter().map(|(c, _)| cell(c)).sum();
                // Still too wide with this grapheme: the carried piece is a row of its own.
                if used + w > room && used > 0 {
                    out.push(finish(std::mem::take(&mut row)));
                    used = 0;
                }
            }
            used += w;
            row.push((g, from));
        }
    }
    if !row.is_empty() || out.is_empty() {
        out.push(finish(row));
    }
    out
}

/// A small Markdown renderer for replies: headings and strong text bold, emphasis italic,
/// inline code and code blocks cyan, list items bulleted. Enough for chat; not a browser.
pub fn markdown(text: &str) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = vec![];
    let mut current: Vec<Span<'static>> = vec![];
    let mut styles: Vec<Style> = vec![Style::new()];
    let mut in_code = false;
    // One entry per open list: the next number for an ordered list, `None` for bullets.
    let mut lists: Vec<Option<u64>> = vec![];
    let flush = |lines: &mut Vec<Line<'static>>, current: &mut Vec<Span<'static>>| {
        lines.push(Line::from(std::mem::take(current)));
    };
    for event in Parser::new(text) {
        let style = *styles.last().unwrap_or(&Style::new());
        // Headings end their own line.
        let ends_heading = matches!(event, Md::End(TagEnd::Heading(_)));
        match event {
            Md::Start(Tag::Heading { level, .. }) => {
                let mut s = style.add_modifier(Modifier::BOLD);
                if level == HeadingLevel::H1 {
                    s = s.add_modifier(Modifier::UNDERLINED);
                }
                styles.push(s);
            }
            Md::Start(Tag::Strong) => styles.push(style.add_modifier(Modifier::BOLD)),
            Md::Start(Tag::Emphasis) => styles.push(style.add_modifier(Modifier::ITALIC)),
            Md::Start(Tag::CodeBlock(kind)) => {
                in_code = true;
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    lines.push(Line::styled(
                        format!("  {lang}"),
                        Style::new().add_modifier(Modifier::DIM),
                    ));
                }
            }
            Md::Start(Tag::List(start)) => lists.push(start),
            Md::Start(Tag::Item) => {
                let indent = "  ".repeat(lists.len().saturating_sub(1));
                let marker = match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => "• ".to_string(),
                };
                current.push(Span::raw(format!("{indent}{marker}")));
            }
            Md::End(TagEnd::Heading(_) | TagEnd::Strong | TagEnd::Emphasis) => {
                styles.pop();
            }
            Md::End(TagEnd::CodeBlock) => in_code = false,
            Md::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Md::End(TagEnd::Paragraph | TagEnd::Item) => flush(&mut lines, &mut current),
            Md::Text(t) if in_code => {
                for row in t.lines() {
                    lines.push(Line::styled(
                        format!("  {row}"),
                        Style::new().fg(Color::Cyan),
                    ));
                }
            }
            Md::Text(t) => current.push(Span::styled(t.into_string(), style)),
            Md::Code(t) => current.push(Span::styled(t.into_string(), style.fg(Color::Cyan))),
            Md::SoftBreak | Md::HardBreak => flush(&mut lines, &mut current),
            _ => {}
        }
        if ends_heading {
            flush(&mut lines, &mut current);
        }
    }
    if !current.is_empty() {
        flush(&mut lines, &mut current);
    }
    lines
}

/// The local time zone's offset from UTC at Unix second `at`, in seconds: its own, so a
/// time after a daylight-saving change is shown right.
pub fn utc_offset_at(at: i64) -> i64 {
    // SAFETY: `localtime_r` only writes into the `tm` we pass; a null result leaves it zeroed.
    unsafe {
        let at = at as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&at, &mut tm);
        tm.tm_gmtoff
    }
}

#[cfg(test)]
mod tests;
