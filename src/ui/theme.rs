//! One restrained palette for dark terminals. Indexed colors, because tmux and
//! many SSH sessions do not advertise truecolor.

use ratatui::style::{Color, Modifier, Style};

use crate::app::Activity;

const fn fg(index: u8) -> Style {
    Style::new().fg(Color::Indexed(index))
}

pub const TEXT: Style = fg(252);
pub const STRONG: Style = fg(255).add_modifier(Modifier::BOLD);
pub const MUTED: Style = fg(247);
pub const DIM: Style = fg(244);
pub const RULE: Style = fg(239);
pub const ACCENT: Style = fg(116);
pub const ACCENT_STRONG: Style = ACCENT.add_modifier(Modifier::BOLD);
pub const TAB: Style = ACCENT_STRONG.add_modifier(Modifier::UNDERLINED);
pub const LIVE: Style = fg(114);
pub const WAIT: Style = fg(179);
pub const DONE: Style = fg(109);
pub const FAIL: Style = fg(203);
pub const CODE: Style = fg(180);

pub const BAR: Style = Style::new().bg(Color::Indexed(236));
pub const SELECTED: Style = Style::new().bg(Color::Indexed(238));
/// Applied over the dashboard while an overlay is open.
pub const BACKDROP: Style = Style::new()
    .fg(Color::Indexed(240))
    .bg(Color::Reset)
    .remove_modifier(Modifier::BOLD.union(Modifier::UNDERLINED));

/// Glyph and color for a job status. The glyph alone separates the states, so
/// meaning never depends on color.
pub fn status(status: &str) -> (&'static str, Style) {
    match status.to_ascii_lowercase().as_str() {
        "running" => ("●", LIVE),
        _ if waiting(status) => ("○", WAIT),
        "canceling" | "cancelling" => ("■", WAIT),
        "done" | "success" | "succeeded" | "completed" | "complete" => ("✓", DONE),
        "cancelled" | "canceled" | "stopped" | "killed" => ("■", DIM),
        "attention" => ("!", WAIT),
        "" => ("?", DIM),
        _ if failed(status) => ("✕", FAIL),
        _ => ("?", MUTED),
    }
}

/// Glyph, word and color for what a session is doing.
pub fn activity(activity: Activity) -> (&'static str, &'static str, Style) {
    match activity {
        Activity::Running => ("●", "running", LIVE),
        Activity::Live => ("◇", "live", ACCENT),
        Activity::Recent => ("·", "recent", MUTED),
        Activity::Dormant => ("○", "dormant", WAIT),
        Activity::Idle => (" ", "idle", DIM),
    }
}

pub fn waiting(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "queued" | "pending" | "starting"
    )
}

pub fn failed(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "failed" | "failure" | "timeout" | "timed_out" | "crashed" | "lost" | "orphaned"
    )
}
