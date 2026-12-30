//! Terminal-safe text: escape stripping, display widths, truncation, wrapping.

use ratatui::{style::Style, text::Span};
use unicode_width::UnicodeWidthStr;

/// Display width, summed per grapheme exactly as ratatui places cells.
pub fn width(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
    graphemes(text).map(|(_, width)| width).sum()
}

fn graphemes(text: &str) -> impl Iterator<Item = (String, usize)> + '_ {
    // Ratatui exposes its grapheme iterator only through spans.
    let mut chunks = Vec::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::new()) {
        chunks.push((grapheme.symbol.to_owned(), grapheme.symbol.width()));
    }
    chunks.into_iter()
}

/// Remove escape sequences and control characters from one line, expand tabs.
pub fn sanitize(line: &str) -> String {
    let line = line.trim_end_matches(['\r', '\n']);
    // A bare carriage return redraws the line, so only the last draw matters.
    let line = line.rsplit('\r').next().unwrap_or(line);
    if !line.chars().any(unsafe_char) {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut column = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => {
                let spaces = 4 - column % 4;
                out.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            }
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI: parameters, then one final byte.
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    // OSC and friends run to BEL or ESC \.
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some('(' | ')' | '*' | '+' | '#' | '%') => {
                    chars.next();
                }
                _ => {}
            },
            c if unsafe_char(c) => {}
            c => {
                out.push(c);
                column += 1;
            }
        }
    }
    out
}

/// Control characters, and the bidi overrides that can reorder a whole row.
fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Collapse any text to one clean line.
pub fn one_line(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        for word in sanitize(line).split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

/// Truncate at the end with an ellipsis.
pub fn fit(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for (symbol, w) in graphemes(text) {
        if used + w > max - 1 {
            break;
        }
        out.push_str(&symbol);
        used += w;
    }
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

/// Truncate at the start: the tail of a path or query is the useful part.
pub fn fit_tail(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let all: Vec<_> = graphemes(text).collect();
    let mut start = all.len();
    let mut used = 0;
    while start > 0 && used + all[start - 1].1 < max {
        start -= 1;
        used += all[start].1;
    }
    let tail = all[start..].iter().map(|(symbol, _)| symbol.as_str());
    std::iter::once("…").chain(tail).collect()
}

/// Truncate, then pad to exactly `max` columns.
pub fn pad(text: &str, max: usize) -> String {
    let mut out = fit(text, max);
    let gap = max.saturating_sub(width(&out));
    out.extend(std::iter::repeat_n(' ', gap));
    out
}

pub fn pad_left(text: &str, max: usize) -> String {
    let text = fit(text, max);
    let gap = max.saturating_sub(width(&text));
    " ".repeat(gap) + &text
}

/// Word-wrap one sanitized line, keeping its indentation on continuation rows
/// and splitting words that cannot fit.
pub fn wrap(line: &str, max: usize, out: &mut Vec<String>) {
    let line = line.trim_end();
    if max == 0 {
        return;
    }
    if width(line) <= max {
        out.push(line.to_owned());
        return;
    }
    let hang = hanging_indent(line).min(max / 3);
    let mut row = String::new();
    let mut used = 0;
    // Byte and column just after the last space that follows real text.
    let mut space: Option<(usize, usize)> = None;
    let mut inked = false;
    let mut continued = false;
    for (symbol, w) in graphemes(line) {
        let blank = symbol == " ";
        if blank && continued && !inked {
            continue;
        }
        while used + w > max && used > if continued { hang } else { 0 } {
            let (tail, tail_width) = match space {
                _ if blank => (String::new(), 0),
                Some((byte, column)) => (row.split_off(byte), used - column),
                None => (String::new(), 0),
            };
            row.truncate(row.trim_end().len());
            out.push(std::mem::take(&mut row));
            row.extend(std::iter::repeat_n(' ', hang));
            row.push_str(&tail);
            used = hang + tail_width;
            inked = tail_width > 0;
            space = None;
            continued = true;
        }
        if blank && continued && !inked {
            continue;
        }
        row.push_str(&symbol);
        used += w;
        if !blank {
            inked = true;
        } else if inked {
            space = Some((row.len(), used));
        }
    }
    if !row.trim().is_empty() {
        out.push(row);
    }
}

fn hanging_indent(line: &str) -> usize {
    let body = line.trim_start_matches(' ');
    let indent = line.len() - body.len();
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    let marker = if ["- ", "* ", "+ ", "• ", "> "]
        .iter()
        .any(|m| body.starts_with(m))
    {
        2
    } else if (1..=3).contains(&digits) && body[digits..].starts_with(". ") {
        digits + 2
    } else {
        0
    };
    indent + marker
}

/// Compact duration, at most six columns until 100 days.
pub fn duration(seconds: i64) -> String {
    let s = seconds.max(0);
    let (m, h, d) = (s / 60, s / 3600, s / 86_400);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{m}m{:02}s", s % 60),
        3600..86_400 => format!("{h}h{:02}m", m % 60),
        86_400..8_640_000 => format!("{d}d{:02}h", h % 24),
        _ => format!("{d}d"),
    }
}

/// Coarse age in one unit, e.g. `3h ago`.
pub fn ago(seconds: i64) -> String {
    match seconds.max(0) {
        0..5 => "just now".into(),
        s @ 5..60 => format!("{s}s ago"),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// UTC minute; the `time` build here has no local-offset support.
pub fn timestamp(epoch: i64) -> Option<String> {
    let t = time::OffsetDateTime::from_unix_timestamp(epoch).ok()?;
    let (date, hour, minute) = (t.date(), t.hour(), t.minute());
    Some(format!("{date} {hour:02}:{minute:02} UTC"))
}
