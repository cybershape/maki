use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use super::keybindings::key;
use super::modal::Modal;
use super::scrollbar::render_vertical_scrollbar;
use super::tool_display::resolve_span_style;
use super::tool_group::extract_batch_child_output;
use super::{
    CompactDetail, GroupThinkingEntry, GroupToolEntry, ModalScroll, Overlay, ToolStatus,
    hint_footer,
};
use super::{DisplayRole, GroupEntry};
use crate::chat::Chat;
use crate::highlight;
use crate::theme;
use crossterm::event::{KeyCode, KeyEvent};
use maki_agent::{BufferSnapshot, SnapshotLine, ToolInput, ToolOutput};
use maki_highlight::Highlighter;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const TITLE_PAD: &str = " ";
const SECTION_GAP: &str = "";
const DIVIDER_LABEL: &str = " ▲ input / output ▼";
const EMPTY: &str = "(empty)";
const RECEIVING: &str = "Receiving arguments…";
const RUNNING: &str = "Running…";
/// Of the centered display column, not the terminal. `max_width` already
/// picked that column out of the screen.
const WIDTH_PERCENT: u16 = 90;
const MIN_WIDTH: u16 = 48;
const MIN_HEIGHT_PERCENT: u16 = 50;
const MAX_HEIGHT_PERCENT: u16 = 80;
const H_PAD: u16 = 1;
const MULTI_HINTS: &[(&str, &str)] = &[("↑/↓", "scroll"), ("j/k", "prev/next"), ("Esc", "close")];
const SINGLE_HINTS: &[(&str, &str)] = &[("↑/↓", "scroll"), ("Esc", "close")];

/// Which row of a compact group a click opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactTarget {
    pub group_id: String,
    pub entry: usize,
    /// `Some` names a child of a `batch` row; `None` is the row itself.
    pub child: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    Tool(Box<GroupToolEntry>),
    Thinking(GroupThinkingEntry),
}

/// The call behind one compact row, opened over the transcript.
pub struct CompactDetailModal {
    items: Vec<Shown>,
    current: usize,
    scroll: ModalScroll,
    watermark_height: u16,
    rendered_area: Option<Rect>,
}

impl CompactDetailModal {
    pub(crate) fn open_target(&mut self, chat: &mut Chat, target: CompactTarget) {
        let Some(msg) = chat
            .messages()
            .iter()
            .rfind(|m| matches!(&m.role, DisplayRole::ToolGroup(g) if g.id == target.group_id))
        else {
            return;
        };
        let DisplayRole::ToolGroup(group) = &msg.role else {
            return;
        };

        let mut items = Vec::new();
        let mut selected_idx = 0;

        for (e_idx, entry) in group.entries.iter().enumerate() {
            match entry {
                GroupEntry::Tool(tool) => {
                    let tool_idx = items.len();
                    if e_idx == target.entry && target.child.is_none() {
                        selected_idx = tool_idx;
                    }
                    items.push(Shown::Tool(tool.clone()));

                    for (c_idx, child) in tool.children.iter().enumerate() {
                        let child_target_idx = items.len();
                        if e_idx == target.entry && target.child == Some(c_idx) {
                            selected_idx = child_target_idx;
                        }
                        let mut child_entry = child.clone();
                        if child_entry.detail.is_none()
                            && let Some(parent_detail) = &tool.detail
                        {
                            let child_output = parent_detail.output.as_ref().and_then(|out| {
                                extract_batch_child_output(&out.as_display_text(), c_idx)
                            });
                            if let Some(out_str) = child_output {
                                child_entry.detail = Some(CompactDetail {
                                    raw_input: child_entry.raw_input.clone(),
                                    output: Some(Arc::new(ToolOutput::Plain(out_str.into()))),
                                    ..CompactDetail::default()
                                });
                            }
                        }
                        items.push(Shown::Tool(Box::new(child_entry)));
                    }
                }
                GroupEntry::Thinking(thinking) => {
                    let thinking_idx = items.len();
                    if e_idx == target.entry && target.child.is_none() {
                        selected_idx = thinking_idx;
                    }
                    items.push(Shown::Thinking(thinking.clone()));
                }
            }
        }

        if !items.is_empty() {
            chat.set_hovered_compact(None);
            self.open_group(items, selected_idx);
        }
    }

    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            current: 0,
            scroll: ModalScroll::new_top(),
            watermark_height: 0,
            rendered_area: None,
        }
    }

    #[cfg(test)]
    pub fn open_tool(&mut self, entry: GroupToolEntry) {
        self.open_group(vec![Shown::Tool(Box::new(entry))], 0);
    }

    #[cfg(test)]
    pub fn open_thinking(&mut self, entry: GroupThinkingEntry) {
        self.open_group(vec![Shown::Thinking(entry)], 0);
    }

    pub fn open_group(&mut self, items: Vec<Shown>, current: usize) {
        self.scroll.reset();
        self.items = items;
        self.current = if self.items.is_empty() {
            0
        } else {
            current.min(self.items.len() - 1)
        };
        self.watermark_height = 0;
        self.rendered_area = None;
    }

    pub fn is_open(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn close(&mut self) {
        self.items.clear();
        self.current = 0;
        self.scroll.reset();
        self.watermark_height = 0;
        self.rendered_area = None;
    }

    pub fn contains(&self, pos: ratatui::layout::Position) -> bool {
        self.rendered_area.is_some_and(|r| r.contains(pos))
    }

    pub fn next_item(&mut self) {
        if self.current + 1 < self.items.len() {
            self.current += 1;
            self.scroll.reset();
        }
    }

    pub fn prev_item(&mut self) {
        if self.current > 0 {
            self.current -= 1;
            self.scroll.reset();
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    pub fn handle_key(&mut self, key_event: KeyEvent) -> bool {
        if key_event.code == KeyCode::Esc
            || key_event.code == KeyCode::Enter
            || key::QUIT.matches(key_event)
        {
            self.close();
            return true;
        }
        if key_event.modifiers.is_empty() {
            match key_event.code {
                KeyCode::Char('j') => {
                    self.next_item();
                    return true;
                }
                KeyCode::Char('k') => {
                    self.prev_item();
                    return true;
                }
                _ => {}
            }
        }
        self.scroll.handle_key(key_event);
        true
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        let Some(shown) = self.items.get(self.current) else {
            self.rendered_area = None;
            return Rect::default();
        };
        let title = match shown {
            Shown::Tool(entry) => {
                if self.items.len() > 1 {
                    format!(
                        "{TITLE_PAD}{}{TITLE_PAD}({}/{})",
                        entry.name,
                        self.current + 1,
                        self.items.len()
                    )
                } else {
                    format!("{TITLE_PAD}{}{TITLE_PAD}", entry.name)
                }
            }
            Shown::Thinking(_) => {
                if self.items.len() > 1 {
                    format!(
                        "{TITLE_PAD}thinking{TITLE_PAD}({}/{})",
                        self.current + 1,
                        self.items.len()
                    )
                } else {
                    format!("{TITLE_PAD}thinking{TITLE_PAD}")
                }
            }
        };
        let modal = Modal {
            title: &title,
            width_percent: WIDTH_PERCENT,
            min_width: MIN_WIDTH,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let hints = if self.items.len() > 1 {
            MULTI_HINTS
        } else {
            SINGLE_HINTS
        };
        let padded_width = modal
            .width(area.width)
            .saturating_sub(super::modal::BORDER + H_PAD * 2);
        let lines = match shown {
            Shown::Tool(entry) => tool_lines(entry, padded_width),
            Shown::Thinking(entry) => thinking_lines(entry),
        };
        let wrapped = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total = wrapped.line_count(padded_width) as u16;

        let max_h = super::modal::percent_of(area.height, MAX_HEIGHT_PERCENT);
        let min_h = super::modal::percent_of(area.height, MIN_HEIGHT_PERCENT)
            .min(max_h)
            .max(super::modal::BORDER + 1);
        let item_h = (total + super::modal::BORDER).max(min_h).min(max_h);
        self.watermark_height = self.watermark_height.max(item_h).min(max_h).max(min_h);

        let content_h = self.watermark_height.saturating_sub(super::modal::BORDER);
        let (popup, inner) =
            modal.render_with_footer(frame, area, content_h, Some(hint_footer(hints)));
        let padded = super::modal::inset(inner, H_PAD);
        let total = wrapped.line_count(padded.width) as u16;
        self.scroll.update_dimensions(total, padded.height);
        frame.render_widget(wrapped.scroll((self.scroll.offset(), 0)), padded);
        if total > padded.height {
            render_vertical_scrollbar(
                frame,
                inner,
                u32::from(total),
                u32::from(self.scroll.offset()),
            );
        }
        self.rendered_area = Some(popup);
        popup
    }
}

impl Overlay for CompactDetailModal {
    fn is_prompting(&self) -> bool {
        self.is_open()
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close()
    }
}

fn tool_lines(entry: &GroupToolEntry, width: u16) -> Vec<Line<'static>> {
    let theme = theme::current();
    let mut lines = Vec::new();
    let detail = entry.detail.as_ref();

    if let Some(note) = detail.and_then(|d| d.annotation.as_deref()) {
        lines.push(Line::from(Span::styled(note.to_owned(), theme.tool_dim)));
        lines.push(Line::from(SECTION_GAP));
    }

    if entry.name.as_ref() == "code_execution" {
        if let Some(code) = extract_code_execution_code(entry, detail) {
            push_highlighted_code(&mut lines, code_execution_syntax(code), code);
        } else if entry.receiving_args {
            lines.push(Line::from(Span::styled(RECEIVING, theme.tool_dim)));
        } else {
            lines.push(Line::from(Span::styled(EMPTY, theme.tool_dim)));
        }
    } else {
        match detail.and_then(|d| d.input.as_ref()) {
            Some(ToolInput::Code { code, .. } | ToolInput::Script { code, .. }) => {
                push_text(&mut lines, code)
            }
            None if entry.receiving_args => {
                lines.push(Line::from(Span::styled(RECEIVING, theme.tool_dim)))
            }
            None => push_json(
                &mut lines,
                detail
                    .and_then(|d| d.raw_input.as_ref())
                    .or(entry.raw_input.as_ref()),
            ),
        }
    }

    lines.push(divider_line(width));
    push_output(&mut lines, entry, detail);
    lines
}

fn divider_line(width: u16) -> Line<'static> {
    let theme = theme::current();
    let label_w = UnicodeWidthStr::width(DIVIDER_LABEL);
    let rule_w = (width as usize).saturating_sub(label_w);
    Line::from(vec![
        Span::styled("─".repeat(rule_w), theme.horizontal_rule),
        Span::styled(DIVIDER_LABEL, theme.status_dim),
    ])
}

fn thinking_lines(entry: &GroupThinkingEntry) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if entry.text.is_empty() {
        lines.push(Line::from(Span::styled(
            if entry.active { RUNNING } else { EMPTY },
            theme::current().tool_dim,
        )));
    } else {
        push_text(&mut lines, &entry.text);
    }
    lines
}

fn push_output(
    lines: &mut Vec<Line<'static>>,
    entry: &GroupToolEntry,
    detail: Option<&CompactDetail>,
) {
    let Some(detail) = detail else {
        lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
        return;
    };
    if let Some(output) = &detail.output {
        let text = output.as_display_text();
        if !text.is_empty() {
            push_text(lines, &text);
            return;
        }
    }
    if let Some(snapshot) = &detail.render_snapshot {
        push_snapshot(lines, snapshot);
        return;
    }
    if let Some(output) = &detail.output {
        push_output_value(lines, output);
        return;
    }
    if let Some(live) = &detail.live_output {
        push_text(lines, live);
        return;
    }
    if entry.status == ToolStatus::InProgress {
        lines.push(Line::from(Span::styled(RUNNING, theme::current().tool_dim)));
        return;
    }
    lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
}

fn push_output_value(lines: &mut Vec<Line<'static>>, output: &Arc<ToolOutput>) {
    let text = output.as_display_text();
    if text.is_empty() {
        lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
    } else {
        push_text(lines, &text);
    }
}

fn push_json(lines: &mut Vec<Line<'static>>, value: Option<&serde_json::Value>) {
    match value {
        Some(value) => match serde_json::to_string_pretty(value) {
            Ok(text) => push_text(lines, &text),
            Err(_) => lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim))),
        },
        None => lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim))),
    }
}

fn push_snapshot(lines: &mut Vec<Line<'static>>, snapshot: &BufferSnapshot) {
    if snapshot.lines.is_empty() {
        lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
        return;
    }
    for line in snapshot.lines.iter() {
        lines.push(snapshot_line(line));
    }
}

fn snapshot_line(line: &SnapshotLine) -> Line<'static> {
    Line::from(
        line.spans
            .iter()
            .map(|span| Span::styled(span.text.clone(), resolve_span_style(&span.style)))
            .collect::<Vec<_>>(),
    )
}

fn push_text(lines: &mut Vec<Line<'static>>, text: &str) {
    let style = theme::current().tool;
    if text.is_empty() {
        lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
        return;
    }
    for line in text.lines() {
        lines.push(Line::from(Span::styled(line.to_owned(), style)));
    }
}

fn code_execution_syntax(code: &str) -> &'static str {
    let looks_js = code.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("const ")
            || trimmed.starts_with("let ")
            || trimmed.starts_with("var ")
            || trimmed.starts_with("function ")
            || trimmed.starts_with("async function ")
            || trimmed.starts_with("console.")
    }) || code.contains("console.log(")
        || code.contains(" => ")
        || code.contains("Promise.");
    if looks_js { "javascript" } else { "python" }
}

fn extract_code_execution_code<'a>(
    entry: &'a GroupToolEntry,
    detail: Option<&'a CompactDetail>,
) -> Option<&'a str> {
    if entry.name.as_ref() != "code_execution" {
        return None;
    }
    if let Some(ToolInput::Code { code, .. } | ToolInput::Script { code, .. }) =
        detail.and_then(|d| d.input.as_ref())
    {
        return Some(code);
    }
    let raw = detail
        .and_then(|d| d.raw_input.as_ref())
        .or(entry.raw_input.as_ref())?;
    raw.get("code")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            raw.get("parameters")
                .and_then(|p| p.get("code"))
                .and_then(serde_json::Value::as_str)
        })
}

fn push_highlighted_code(lines: &mut Vec<Line<'static>>, lang: &str, code: &str) {
    if code.is_empty() {
        lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim)));
        return;
    }
    let mut hl = Highlighter::for_token(lang);
    for line in code.lines() {
        let with_nl = format!("{line}\n");
        let spans: Vec<Span<'static>> = highlight::highlight_line(&mut hl, &with_nl)
            .into_iter()
            .filter(|span| !span.content.is_empty())
            .collect();
        if spans.is_empty() {
            lines.push(Line::default());
        } else {
            lines.push(Line::from(spans));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::key as key_ev;
    use maki_agent::{BufferSnapshot, ToolOutput};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const CLOSE: &str = "esc closes the popup";
    const OUTPUT_TEXT: &str = "compiled 12 crates";
    const LONG_LINE: &str = "abcdefghijklmnopqrstuvwxyz";
    const SCREEN: u16 = 60;

    fn tool(detail: CompactDetail) -> GroupToolEntry {
        GroupToolEntry {
            id: "call-1".into(),
            name: "bash".into(),
            summary: "cargo build".into(),
            raw_input: None,
            children: Vec::new(),
            count: 1,
            status: ToolStatus::Success,
            receiving_args: false,
            started_at: None,
            duration: None,
            detail: Some(detail),
        }
    }

    fn draw(modal: &mut CompactDetailModal, height: u16) -> String {
        let backend = TestBackend::new(SCREEN, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                modal.view(frame, frame.area());
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_owned())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_popup(modal: &mut CompactDetailModal, height: u16) -> Rect {
        let backend = TestBackend::new(SCREEN, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut popup = Rect::default();
        terminal
            .draw(|frame| {
                popup = modal.view(frame, frame.area());
            })
            .unwrap();
        popup
    }

    #[test]
    fn popup_shows_the_call_and_shrinks_to_it() {
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail {
            raw_input: Some(serde_json::json!({ "command": "cargo build" })),
            output: Some(Arc::new(ToolOutput::Plain(OUTPUT_TEXT.into()))),
            ..CompactDetail::default()
        }));
        let text = draw(&mut modal, 30);
        assert!(text.contains("bash"), "{text}");
        assert!(text.contains("cargo build"), "{text}");
        assert!(text.contains(OUTPUT_TEXT), "{text}");
        assert!(text.contains("close"), "{text}");
        assert!(text.lines().any(|line| line.trim().is_empty()));
    }

    #[test]
    fn popup_scrolls_a_snapshot_taller_than_the_screen() {
        let lines = (0..80)
            .map(|n| maki_agent::SnapshotLine::plain(format!("row {n}")))
            .collect();
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail {
            render_snapshot: Some(BufferSnapshot::from_arc(Arc::new(lines))),
            ..CompactDetail::default()
        }));
        let top = draw(&mut modal, 16);
        assert!(top.contains("row 0"), "{top}");
        assert!(!top.contains("row 30"), "{top}");
        for _ in 0..6 {
            modal.scroll.scroll(-1);
        }
        let scrolled = draw(&mut modal, 16);
        assert!(scrolled.contains("row 4"), "{scrolled}");
        assert!(!scrolled.contains("row 0"), "{scrolled}");
    }

    #[test]
    fn popup_takes_ninety_percent_of_the_display_column() {
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail::default()));
        let text = draw(&mut modal, 20);
        let widest = text
            .lines()
            .map(|line| line.trim().chars().count())
            .max()
            .unwrap_or(0);
        assert_eq!(widest, SCREEN as usize * 90 / 100, "{text}");
    }

    #[test]
    fn popup_wraps_a_line_wider_than_the_screen() {
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail {
            live_output: Some(LONG_LINE.repeat(6)),
            ..CompactDetail::default()
        }));
        let text = draw(&mut modal, 20);
        assert!(text.lines().any(|line| line.contains("abcdefghij")));
        assert!(
            text.lines()
                .all(|line| line.chars().count() <= SCREEN as usize)
        );
    }

    #[test]
    fn esc_closes() {
        let mut modal = CompactDetailModal::new();
        modal.open_thinking(GroupThinkingEntry {
            id: 0,
            text: "reasoning".into(),
            tokens: 1,
            active: false,
            started_at: None,
            duration: None,
        });
        assert!(modal.is_open());
        assert!(modal.handle_key(key_ev(KeyCode::Esc)), "{CLOSE}");
        assert!(!modal.is_open(), "{CLOSE}");
    }

    #[test]
    fn j_and_k_navigate_between_items() {
        let mut modal = CompactDetailModal::new();
        let mut t1 = tool(CompactDetail::default());
        t1.name = Arc::from("tool1");
        let mut t2 = tool(CompactDetail::default());
        t2.name = Arc::from("tool2");
        let th = GroupThinkingEntry {
            id: 0,
            text: "thinking block".into(),
            tokens: 1,
            active: false,
            started_at: None,
            duration: None,
        };

        modal.open_group(
            vec![
                Shown::Tool(Box::new(t1)),
                Shown::Tool(Box::new(t2)),
                Shown::Thinking(th),
            ],
            0,
        );

        let view1 = draw(&mut modal, 20);
        assert!(view1.contains("tool1 (1/3)"), "{view1}");

        // j goes to next item
        assert!(modal.handle_key(key_ev(KeyCode::Char('j'))));
        let view2 = draw(&mut modal, 20);
        assert!(view2.contains("tool2 (2/3)"), "{view2}");

        // j goes to thinking
        assert!(modal.handle_key(key_ev(KeyCode::Char('j'))));
        let view3 = draw(&mut modal, 20);
        assert!(view3.contains("thinking (3/3)"), "{view3}");

        // j at end stays at end
        assert!(modal.handle_key(key_ev(KeyCode::Char('j'))));
        assert_eq!(modal.current, 2);

        // k goes to previous item
        assert!(modal.handle_key(key_ev(KeyCode::Char('k'))));
        let view4 = draw(&mut modal, 20);
        assert!(view4.contains("tool2 (2/3)"), "{view4}");

        // k goes back to first item
        assert!(modal.handle_key(key_ev(KeyCode::Char('k'))));
        let view5 = draw(&mut modal, 20);
        assert!(view5.contains("tool1 (1/3)"), "{view5}");

        // k at beginning stays at beginning
        assert!(modal.handle_key(key_ev(KeyCode::Char('k'))));
        assert_eq!(modal.current, 0);
    }

    #[test]
    fn content_has_horizontal_padding() {
        let mut modal = CompactDetailModal::new();
        let mut t = tool(CompactDetail {
            raw_input: Some(serde_json::json!({ "command": "cargo check" })),
            ..CompactDetail::default()
        });
        t.name = Arc::from("bash");
        modal.open_tool(t);

        let text = draw(&mut modal, 20);
        // Find a line that has borders
        let border_line = text
            .lines()
            .find(|l| l.contains("cargo check"))
            .expect("cargo check line");
        // With H_PAD = 1, inside border there is padding space before the content
        assert!(
            border_line.starts_with("       │   \"command\"")
                || border_line.contains("│   \"command\""),
            "{border_line}"
        );
    }

    #[test]
    fn modal_defaults_to_top_when_scroll_needed() {
        let lines: Vec<_> = (0..100).map(|n| format!("output line {n}")).collect();
        let full_text = lines.join("\n");
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(full_text.into()))),
            ..CompactDetail::default()
        }));

        let text = draw(&mut modal, 20);
        assert!(text.contains("output line 0"), "{text}");
        assert_eq!(modal.scroll.offset(), 0);

        // Drawing a second time must still stay at top
        let text2 = draw(&mut modal, 20);
        assert!(text2.contains("output line 0"), "{text2}");
        assert_eq!(modal.scroll.offset(), 0);
    }

    #[test]
    fn output_prefers_full_output_over_truncated_snapshot() {
        let mut modal = CompactDetailModal::new();
        let snapshot_lines = vec![
            SnapshotLine::plain("... (5 hidden)".to_string()),
            SnapshotLine::plain("last visible line".to_string()),
        ];
        modal.open_tool(tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(
                "line 1\nline 2\nline 3\nline 4\nline 5\nlast line".into(),
            ))),
            render_snapshot: Some(BufferSnapshot::from_arc(Arc::new(snapshot_lines))),
            ..CompactDetail::default()
        }));

        let text = draw(&mut modal, 25);
        assert!(!text.contains("hidden"), "{text}");
        assert!(text.contains("line 1"), "{text}");
        assert!(text.contains("last line"), "{text}");
    }

    #[test]
    fn popup_has_minimum_height_of_fifty_percent() {
        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail::default()));
        let popup = render_popup(&mut modal, 40);
        assert_eq!(popup.height, 20);
    }

    #[test]
    fn popup_height_watermark_non_decreasing_on_switch() {
        let mut modal = CompactDetailModal::new();
        let short1 = tool(CompactDetail::default());
        let tall_output = (0..26)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tall = tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(tall_output.into()))),
            ..CompactDetail::default()
        });
        let short2 = tool(CompactDetail::default());

        modal.open_group(
            vec![
                Shown::Tool(Box::new(short1.clone())),
                Shown::Tool(Box::new(tall)),
                Shown::Tool(Box::new(short2)),
            ],
            0,
        );

        let p1 = render_popup(&mut modal, 40);
        assert_eq!(p1.height, 20);

        // Switch to tall item: height increases
        assert!(modal.handle_key(key_ev(KeyCode::Char('j'))));
        let p2 = render_popup(&mut modal, 40);
        assert!(p2.height > 20);
        let tall_height = p2.height;

        // Switch to short item: height does not decrease
        assert!(modal.handle_key(key_ev(KeyCode::Char('j'))));
        let p3 = render_popup(&mut modal, 40);
        assert_eq!(p3.height, tall_height);

        // Switch back to first short item: height stays at watermark
        assert!(modal.handle_key(key_ev(KeyCode::Char('k'))));
        assert!(modal.handle_key(key_ev(KeyCode::Char('k'))));
        let p4 = render_popup(&mut modal, 40);
        assert_eq!(p4.height, tall_height);

        // Close and reopen: watermark resets back to 50%
        modal.close();
        modal.open_tool(short1);
        let p5 = render_popup(&mut modal, 40);
        assert_eq!(p5.height, 20);
    }

    #[test]
    fn code_execution_input_highlights_python_without_json() {
        let mut entry = tool(CompactDetail {
            raw_input: Some(serde_json::json!({
                "code": "def solve():\n    return 42",
                "toolcall_reason": "run script"
            })),
            ..CompactDetail::default()
        });
        entry.name = Arc::from("code_execution");

        let lines = tool_lines(&entry, SCREEN);
        let full_text = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(full_text.contains("def solve():"), "{full_text}");
        assert!(full_text.contains("return 42"), "{full_text}");
        assert!(full_text.contains(DIVIDER_LABEL), "{full_text}");
        assert!(!full_text.contains("toolcall_reason"), "{full_text}");
        assert!(!full_text.contains("{\"code\":"), "{full_text}");

        let def_span = lines
            .iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.content.as_ref() == "def")
            .expect("def span");
        assert_ne!(def_span.style, theme::current().tool);
    }

    #[test]
    fn code_execution_input_empty_and_receiving() {
        let mut empty_entry = tool(CompactDetail::default());
        empty_entry.name = Arc::from("code_execution");
        let empty_lines = tool_lines(&empty_entry, SCREEN);
        let empty_text = empty_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(empty_text.contains(EMPTY), "{empty_text}");
        assert!(empty_text.contains(DIVIDER_LABEL), "{empty_text}");

        let mut receiving_entry = tool(CompactDetail::default());
        receiving_entry.name = Arc::from("code_execution");
        receiving_entry.receiving_args = true;
        let receiving_lines = tool_lines(&receiving_entry, SCREEN);
        let receiving_text = receiving_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(receiving_text.contains(RECEIVING), "{receiving_text}");
        assert!(receiving_text.contains(DIVIDER_LABEL), "{receiving_text}");
    }

    #[test]
    fn contains_checks_rendered_area() {
        use ratatui::layout::Position;

        let mut modal = CompactDetailModal::new();
        modal.open_tool(tool(CompactDetail::default()));

        // Not rendered yet
        assert!(!modal.contains(Position::new(10, 10)));

        let popup = render_popup(&mut modal, 40);
        assert!(popup.width > 0 && popup.height > 0);

        // Inside popup
        assert!(modal.contains(Position::new(popup.x, popup.y)));
        assert!(modal.contains(Position::new(popup.x + 1, popup.y + 1)));
        assert!(modal.contains(Position::new(
            popup.x + popup.width - 1,
            popup.y + popup.height - 1
        )));

        // Outside popup
        if popup.x > 0 {
            assert!(!modal.contains(Position::new(0, popup.y)));
        }
        if popup.y > 0 {
            assert!(!modal.contains(Position::new(popup.x, 0)));
        }
        assert!(!modal.contains(Position::new(popup.x + popup.width + 1, popup.y)));
        assert!(!modal.contains(Position::new(popup.x, popup.y + popup.height + 1)));

        // After close
        modal.close();
        assert!(!modal.contains(Position::new(popup.x + 1, popup.y + 1)));
    }
}
