//! Mouse input. The renderer records what it drew and where in `Regions`;
//! events are resolved against that record, so no layout is computed twice.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::{Action, App, Mode, Tab};

/// Rows per wheel notch. Short panes move less, to keep some context.
const WHEEL_ROWS: u16 = 3;

/// Narrowest side-by-side pane: room for the agent column and all tab labels.
const MIN_PANE: u16 = 40;

/// A chosen divider position, kept as a proportion of the width it was chosen
/// at, so it survives terminal resizes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Split {
    left: u16,
    total: u16,
}

impl Split {
    fn new(left: u16, total: u16) -> Self {
        let left = Self::clamp(left, total);
        Self { left, total }
    }

    /// Width of the left pane when both panes and the divider span `total`.
    pub fn left(self, total: u16) -> u16 {
        let (left, chosen) = (u32::from(self.left), u32::from(self.total.max(1)));
        let scaled = (left * u32::from(total) + chosen / 2) / chosen;
        Self::clamp(u16::try_from(scaled).unwrap_or(u16::MAX), total)
    }

    fn clamp(left: u16, total: u16) -> u16 {
        left.min(total.saturating_sub(MIN_PANE + 1)).max(MIN_PANE)
    }
}

/// What a left click does. Jobs and sessions are named by ID rather than by
/// row, so a refresh between drawing and clicking cannot redirect a click.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    /// Same as pressing this key.
    Key(KeyCode),
    Job(String),
    Tab(Tab),
    /// A choice in the session picker.
    Session(Option<String>),
    /// A row on the session page: select it, or open it if already selected.
    Browse(String),
    /// Open a session from the session page.
    Open(String),
    /// Close the open overlay.
    Dismiss,
    /// Swallow the click.
    Inert,
}

/// What the wheel scrolls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pane {
    Jobs,
    Detail,
    /// The session picker.
    Sessions,
    /// The session page.
    Browser,
}

/// The interactive areas of the last frame. Later entries lie on top.
#[derive(Debug, Default)]
pub struct Regions {
    targets: Vec<(Rect, Target)>,
    panes: Vec<(Rect, Pane)>,
    /// The divider, and the body it divides.
    divider: Option<(Rect, Rect)>,
}

impl Regions {
    pub fn clear(&mut self) {
        self.targets.clear();
        self.panes.clear();
        self.divider = None;
    }

    pub fn target(&mut self, area: Rect, target: Target) {
        self.targets.push((area, target));
    }

    pub fn pane(&mut self, area: Rect, pane: Pane) {
        self.panes.push((area, pane));
    }

    pub fn divider(&mut self, rule: Rect, body: Rect) {
        self.divider = Some((rule, body));
    }

    /// Replace everything beneath an overlay, so nothing can click through it.
    pub fn overlay(&mut self, screen: Rect, panel: Rect) {
        self.clear();
        self.target(screen, Target::Dismiss);
        self.target(panel, Target::Inert);
    }

    fn target_at(&self, at: Position) -> Option<&Target> {
        topmost(&self.targets, at).map(|(_, target)| target)
    }

    fn pane_at(&self, at: Position) -> Option<(Rect, Pane)> {
        topmost(&self.panes, at).copied()
    }
}

fn topmost<T>(regions: &[(Rect, T)], at: Position) -> Option<&(Rect, T)> {
    regions.iter().rev().find(|(area, _)| area.contains(at))
}

impl App {
    /// Handle clicks, the wheel and dragging the divider. Other motion and
    /// buttons do nothing. Modified events are left alone because terminals use
    /// them for text selection, except that they can continue or end a drag.
    pub fn handle_mouse(&mut self, event: MouseEvent) -> Action {
        match event.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                return self.drag(event.column);
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                return Action::Redraw;
            }
            _ => {}
        }
        if !event.modifiers.is_empty() {
            return Action::None;
        }
        let at = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(at),
            MouseEventKind::ScrollUp => self.wheel(at, true),
            MouseEventKind::ScrollDown => self.wheel(at, false),
            _ => Action::None,
        }
    }

    /// Move the divider to a column. The row does not matter, so a drag may
    /// wander over anything.
    fn drag(&mut self, column: u16) -> Action {
        // Gone while an overlay is open or the terminal is too narrow.
        let Some((rule, body)) = self.regions.divider else {
            return Action::None;
        };
        let split = Split::new(column.saturating_sub(body.x), body.width);
        if self.split == Some(split) || (self.split.is_none() && column == rule.x) {
            return Action::None;
        }
        self.split = Some(split);
        Action::Redraw
    }

    fn click(&mut self, at: Position) -> Action {
        // A new press also ends a drag whose release never arrived.
        self.dragging = matches!(self.regions.divider, Some((rule, _)) if rule.contains(at));
        if self.dragging {
            return Action::Redraw;
        }
        let Some(target) = self.regions.target_at(at).cloned() else {
            return Action::None;
        };
        match target {
            Target::Key(code) => {
                // Buttons are not typing. All but the search field's own two
                // leave it, so their key acts on the page.
                if self.mode == Mode::Search && !matches!(code, KeyCode::Enter | KeyCode::Esc) {
                    self.mode = Mode::Normal;
                }
                return self.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
            }
            Target::Job(id) => {
                let Some(index) = self.visible_row(&id) else {
                    return Action::None;
                };
                self.select(index);
                // Clicking away from the search field keeps the search.
                self.mode = Mode::Normal;
            }
            Target::Tab(tab) => {
                if tab != self.tab {
                    self.set_tab(tab);
                }
                self.mode = Mode::Normal;
            }
            Target::Session(id) => {
                let Some(index) = self.sessions.iter().position(|row| row.id == id) else {
                    return Action::None;
                };
                self.session_cursor = index;
                return self.handle_session_key(KeyCode::Enter);
            }
            Target::Browse(ref id) | Target::Open(ref id) => {
                let Some(index) = self.browser.position(id) else {
                    return Action::None;
                };
                let open = index == self.browser.selected || matches!(target, Target::Open(_));
                self.browser.select(index);
                self.mode = Mode::Normal;
                if open {
                    return self.open_selected_session();
                }
            }
            Target::Dismiss => self.mode = Mode::Normal,
            Target::Inert => return Action::None,
        }
        Action::Redraw
    }

    fn wheel(&mut self, at: Position, up: bool) -> Action {
        let Some((area, pane)) = self.regions.pane_at(at) else {
            return Action::None;
        };
        let rows = usize::from((area.height / 2).clamp(1, WHEEL_ROWS));
        let moved = |top: usize, last: usize| {
            if up {
                top.saturating_sub(rows)
            } else {
                (top + rows).min(last)
            }
        };
        // The renderer stops the lists at the last full page.
        let (offset, scrolled, count) = match pane {
            Pane::Detail => {
                // Output that fits, or is followed downwards, has nowhere to go.
                if self.detail_max == 0 || (!up && self.scroll == usize::MAX) {
                    return Action::None;
                }
                let top = moved(self.scroll.min(self.detail_max), self.detail_max);
                if top == self.scroll {
                    return Action::None;
                }
                self.scroll = top;
                return Action::Redraw;
            }
            Pane::Jobs => (
                &mut self.offset,
                &mut self.list_scrolled,
                self.visible.len(),
            ),
            Pane::Sessions => (
                &mut self.session_offset,
                &mut self.sessions_scrolled,
                self.sessions.len(),
            ),
            Pane::Browser => (
                &mut self.browser.offset,
                &mut self.browser.scrolled,
                self.browser.visible.len(),
            ),
        };
        let top = moved(*offset, count.saturating_sub(1));
        if top == *offset {
            return Action::None;
        }
        *offset = top;
        *scrolled = true;
        Action::Redraw
    }
}
