use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use unicode_segmentation::UnicodeSegmentation;

use super::MessagesPanel;
use crate::components::modal::{BORDER, clear_area};
use crate::components::scrollbar;
use crate::theme;
use crate::wrap::split_first_row;

const MIN_WIDTH: u16 = 24;
pub(super) const NAV_COLS: u16 = 2;
const TICK_WIDTH: u16 = 5;
const PREVIEW_WIDTH: u16 = 54;
const PREVIEW_ROWS: u16 = 3;
const PREVIEW_PADDING: u16 = 1;

#[derive(Default)]
pub(super) struct Timeline {
    track: Rect,
    first: usize,
    hovered: Option<u16>,
}

impl Timeline {
    fn tick(&self, y: u16) -> Rect {
        let width = self
            .hovered
            .map_or(1, |row| TICK_WIDTH.saturating_sub(row.abs_diff(y)).max(1));
        Rect::new(self.track.right() - width, y, width, 1)
    }

    fn input_at(&self, pos: Position) -> Option<usize> {
        if !(self.track.y..self.track.bottom()).contains(&pos.y) || !self.tick(pos.y).contains(pos)
        {
            return None;
        }
        Some(self.first + usize::from(pos.y - self.track.y))
    }

    pub(super) fn hover(&mut self, pointer: Option<Position>) -> Option<Position> {
        self.hovered = pointer.filter(|&p| self.input_at(p).is_some()).map(|p| p.y);
        pointer.filter(|_| self.hovered.is_none())
    }

    pub(super) fn is_hovered(&self) -> bool {
        self.hovered.is_some()
    }
}

impl MessagesPanel {
    pub(super) fn transcript_width(&mut self, area: Rect) -> u16 {
        if area.width < MIN_WIDTH
            || area.height <= BORDER
            || !scrollbar::is_enabled()
            || !self.has_user_message()
        {
            self.timeline = Timeline::default();
            return area.width;
        }
        area.width - NAV_COLS
    }

    pub(crate) fn click_timeline(&mut self, pos: Position) -> bool {
        let Some(index) = self.timeline.input_at(pos) else {
            return false;
        };
        if let Some(&segment) = self.cache.user_segments.get(index) {
            self.timeline.hovered = None;
            self.scroll_to_segment(segment);
        }
        true
    }

    pub(crate) fn scroll_timeline(&mut self, pos: Position, delta: i32) -> bool {
        let timeline = &mut self.timeline;
        let max = self
            .cache
            .user_segments
            .len()
            .saturating_sub(usize::from(timeline.track.height));
        if max == 0 || timeline.input_at(pos).is_none() {
            return false;
        }
        timeline.first = timeline
            .first
            .saturating_add_signed((delta as isize).saturating_neg())
            .min(max);
        timeline.hovered = Some(pos.y);
        true
    }

    pub(super) fn render_timeline(&mut self, frame: &mut Frame, area: Rect) {
        let users = &self.cache.user_segments;
        let count = users.len();
        let current = if self.auto_scroll {
            count.saturating_sub(1)
        } else {
            users
                .partition_point(|&seg| seg <= self.scroll.seg)
                .saturating_sub(1)
        };
        let timeline = &mut self.timeline;
        let height = count.min(usize::from(area.height)) as u16;
        let x = area.right() - NAV_COLS;
        if timeline.hovered.is_none()
            || timeline.track.x != x
            || timeline.track.y < area.y
            || timeline.track.bottom() > area.bottom()
            || timeline.first + usize::from(timeline.track.height) > count
        {
            timeline.hovered = None;
            timeline.track = Rect::new(x, area.y + (area.height - height) / 2, 1, height);
            timeline.first = current
                .saturating_sub(usize::from(height / 2))
                .min(count - usize::from(height));
        }

        if let Some(y) = timeline.hovered {
            let index = timeline.first + usize::from(y - timeline.track.y);
            if let Some(msg) = self.cache.get(users[index]).and_then(|seg| seg.msg_index) {
                render_preview(frame, area, y, index, count, &self.messages[msg].text);
            }
        }
        let t = theme::current();
        for pos in timeline.track.positions() {
            let tick = timeline.tick(pos.y);
            let active = timeline.first + usize::from(pos.y - timeline.track.y) == current;
            let (symbol, style) = if timeline.hovered == Some(pos.y) {
                ('━', t.bold.fg(t.foreground))
            } else if active {
                ('━', t.accent)
            } else if tick.width > 1 {
                ('─', t.tool_dim)
            } else {
                ('╶', t.tool_dim)
            };
            if tick.width > 1 {
                clear_area(frame, tick);
            }
            for cell in tick.positions() {
                frame.buffer_mut()[cell]
                    .set_char(symbol)
                    .set_style(style.bg(t.background));
            }
        }
    }
}

fn render_preview(frame: &mut Frame, area: Rect, row: u16, index: usize, count: usize, text: &str) {
    let right = area.right() - NAV_COLS - TICK_WIDTH;
    let width = PREVIEW_WIDTH.min(right - area.x);
    let body = width - BORDER - 2 * PREVIEW_PADDING;
    let rows = PREVIEW_ROWS.min(area.height - BORDER);
    let lines = preview_lines(text, body, rows);
    let height = lines.len() as u16 + BORDER;
    let top = row
        .saturating_sub(height / 2)
        .clamp(area.y, area.bottom() - height);
    let popup = Rect::new(right - width, top, width, height);
    let t = theme::current();
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(t.panel_border)
        .padding(Padding::horizontal(PREVIEW_PADDING))
        .title(format!(" {} / {count} ", index + 1))
        .title_style(t.panel_title)
        .style(Style::new().bg(t.background).fg(t.foreground));
    let left = popup.x.saturating_sub(1).max(area.x);
    let backdrop = Rect::new(left, top, area.right() - NAV_COLS - left, height);
    clear_area(frame, backdrop);
    frame
        .buffer_mut()
        .set_style(backdrop, Style::new().bg(t.background));
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn preview_lines(text: &str, width: u16, rows: u16) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for grapheme in text.trim().graphemes(true) {
        let newline = grapheme.contains('\n');
        let symbol = if grapheme.contains(char::is_control) {
            " "
        } else {
            grapheme
        };
        let cells = symbol.cell_width();
        if newline || used + cells > width {
            if lines.len() + 1 == usize::from(rows) {
                let (prefix, _, _) = split_first_row(&line, width - 1);
                line.truncate(prefix.len());
                line.push('…');
                break;
            }
            lines.push(Line::from(line));
            line = String::new();
            used = 0;
            if newline {
                continue;
            }
        }
        line.push_str(symbol);
        used += cells;
    }
    lines.push(Line::from(line));
    lines
}

#[cfg(test)]
mod tests {
    use super::preview_lines;
    use test_case::test_case;

    #[test_case("测试项目", &["测试", "项目"] ; "cjk")]
    #[test_case("测试项目 A", &["测试", "项…"] ; "truncated_wide_character")]
    #[test_case("a\r\nbe\u{301}cd\ne", &["a", "be\u{301}c…"] ; "combining_mark")]
    #[test_case("**hi**", &["**hi", "**"] ; "literal_markdown")]
    fn input_timeline_wraps_preview(text: &str, expected: &[&str]) {
        let lines = preview_lines(text, 4, 2);
        assert_eq!(
            lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
            expected
        );
    }
}
