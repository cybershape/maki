use std::iter::once;
use unicode_width::UnicodeWidthStr;

use super::keybindings::key;
use super::modal::Modal;
use super::scrollbar::{ScrollOwner, render_vertical_scrollbar};
use super::tool_display::resolve_span_style;
use super::tool_group::{BATCH_TOOL, extract_batch_child_output};
use super::{
    CompactDetail, GroupThinkingEntry, GroupToolEntry, ModalScroll, Overlay, ToolStatus,
    hint_footer,
};
use super::{DisplayMessage, DisplayRole, GroupEntry, ToolGroupRole};
use crate::chat::Chat;
use crate::highlight;
use crate::theme;
use crossterm::event::{KeyCode, KeyEvent};
use maki_agent::{BufferSnapshot, SnapshotLine, ToolInput};
use maki_highlight::Highlighter;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use serde_json::Value;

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

enum EntryId {
    Tool(String),
    Thinking(usize),
}

struct Selection {
    group_id: String,
    entry: EntryId,
    child: Option<usize>,
}

fn find_group<'a>(messages: &'a [DisplayMessage], id: &str) -> Option<&'a ToolGroupRole> {
    messages.iter().rev().find_map(|msg| match &msg.role {
        DisplayRole::ToolGroup(group) if group.id == id => Some(group.as_ref()),
        _ => None,
    })
}

fn rows(group: &ToolGroupRole) -> impl Iterator<Item = (usize, Option<usize>)> + '_ {
    group.entries.iter().enumerate().flat_map(|(index, entry)| {
        let children = match entry {
            GroupEntry::Tool(tool) => tool.children.len(),
            GroupEntry::Thinking(_) => 0,
        };
        once(None)
            .chain((0..children).map(Some))
            .map(move |child| (index, child))
    })
}

impl Selection {
    fn position(&self, group: &ToolGroupRole) -> Option<(usize, usize)> {
        let entry = group
            .entries
            .iter()
            .position(|entry| match (&self.entry, entry) {
                (EntryId::Tool(id), GroupEntry::Tool(tool)) => *id == tool.id,
                (EntryId::Thinking(id), GroupEntry::Thinking(thinking)) => *id == thinking.id,
                _ => false,
            })?;
        let index = rows(group).position(|row| row == (entry, self.child))?;
        Some((entry, index))
    }
}

pub struct CompactDetailModal {
    selection: Option<Selection>,
    scroll: ModalScroll,
    watermark_height: u16,
    rendered_area: Option<Rect>,
}

impl CompactDetailModal {
    pub(crate) fn open_target(&mut self, chat: &mut Chat, target: CompactTarget) {
        self.open(chat.messages(), target);
        if self.is_open() {
            chat.clear_hover();
        }
    }

    pub(crate) fn open(&mut self, messages: &[DisplayMessage], target: CompactTarget) {
        let Some(group) = find_group(messages, &target.group_id) else {
            return;
        };
        let Some(entry) = group.entries.get(target.entry) else {
            return;
        };
        self.close();
        self.select(target.group_id, entry, target.child);
    }

    fn select(&mut self, group_id: String, entry: &GroupEntry, child: Option<usize>) {
        let (entry, active) = match entry {
            GroupEntry::Tool(tool) => {
                let Some(selected) = child.map_or(Some(tool.as_ref()), |i| tool.children.get(i))
                else {
                    return;
                };
                (
                    EntryId::Tool(tool.id.clone()),
                    selected.status == ToolStatus::InProgress,
                )
            }
            GroupEntry::Thinking(thinking) if child.is_none() => {
                (EntryId::Thinking(thinking.id), thinking.active)
            }
            GroupEntry::Thinking(_) => return,
        };
        self.selection = Some(Selection {
            group_id,
            entry,
            child,
        });
        self.scroll = if active {
            ModalScroll::new()
        } else {
            ModalScroll::new_top()
        };
    }

    pub fn new() -> Self {
        Self {
            selection: None,
            scroll: ModalScroll::new_top(),
            watermark_height: 0,
            rendered_area: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.selection.is_some()
    }

    pub fn close(&mut self) {
        self.selection = None;
        self.watermark_height = 0;
        self.rendered_area = None;
    }

    pub fn contains(&self, pos: ratatui::layout::Position) -> bool {
        self.rendered_area.is_some_and(|r| r.contains(pos))
    }

    fn navigate(&mut self, messages: &[DisplayMessage], step: isize) {
        let Some(selected) = &self.selection else {
            return;
        };
        let Some(group) = find_group(messages, &selected.group_id) else {
            return;
        };
        let Some((_, index)) = selected.position(group) else {
            return;
        };
        if let Some((entry, child)) = index
            .checked_add_signed(step)
            .and_then(|i| rows(group).nth(i))
        {
            self.select(group.id.clone(), &group.entries[entry], child);
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    pub fn scroll_to(&mut self, offset: u16) {
        self.scroll.scroll_to(offset);
    }

    pub fn handle_key(&mut self, key_event: KeyEvent, messages: &[DisplayMessage]) -> bool {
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
                    self.navigate(messages, 1);
                    return true;
                }
                KeyCode::Char('k') => {
                    self.navigate(messages, -1);
                    return true;
                }
                _ => {}
            }
        }
        self.scroll.handle_key(key_event);
        true
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect, messages: &[DisplayMessage]) -> Rect {
        let Some(selected) = &self.selection else {
            return Rect::default();
        };
        let Some((group, (entry, index))) = find_group(messages, &selected.group_id)
            .and_then(|group| Some((group, selected.position(group)?)))
        else {
            self.close();
            return Rect::default();
        };
        let total_items = rows(group).count();
        let entry = &group.entries[entry];
        let child = selected.child;
        let name = match entry {
            GroupEntry::Thinking(_) => "thinking",
            GroupEntry::Tool(tool) => &child.map_or(tool.as_ref(), |i| &tool.children[i]).name,
        };
        let title = if total_items > 1 {
            format!("{TITLE_PAD}{name}{TITLE_PAD}({}/{total_items})", index + 1)
        } else {
            format!("{TITLE_PAD}{name}{TITLE_PAD}")
        };
        let modal = Modal {
            title: &title,
            width_percent: WIDTH_PERCENT,
            min_width: MIN_WIDTH,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let hints = if total_items > 1 {
            MULTI_HINTS
        } else {
            SINGLE_HINTS
        };
        let padded_width = modal
            .width(area.width)
            .saturating_sub(super::modal::BORDER + H_PAD * 2);
        let lines = match entry {
            GroupEntry::Thinking(thinking) => thinking_lines(thinking),
            GroupEntry::Tool(tool) => match child {
                None => tool_lines(tool, padded_width),
                Some(i) => {
                    let child = &tool.children[i];
                    let output = if child.detail.is_none() && tool.name.as_ref() == BATCH_TOOL {
                        tool.detail
                            .as_ref()
                            .and_then(|d| d.output.as_ref())
                            .and_then(|out| extract_batch_child_output(&out.as_display_text(), i))
                    } else {
                        None
                    };
                    tool_lines_with_output(child, padded_width, output.as_deref())
                }
            },
        };
        let wrapped = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total = u16::try_from(wrapped.line_count(padded_width)).unwrap_or(u16::MAX);

        let max_h = super::modal::percent_of(area.height, MAX_HEIGHT_PERCENT);
        let min_h = super::modal::percent_of(area.height, MIN_HEIGHT_PERCENT)
            .min(max_h)
            .max(super::modal::BORDER + 1);
        let item_h = total
            .saturating_add(super::modal::BORDER)
            .max(min_h)
            .min(max_h);
        self.watermark_height = self.watermark_height.max(item_h).min(max_h).max(min_h);

        let content_h = self.watermark_height.saturating_sub(super::modal::BORDER);
        let (popup, inner) =
            modal.render_with_footer(frame, area, content_h, Some(hint_footer(hints)));
        let padded = super::modal::inset(inner, H_PAD);
        self.scroll.update_dimensions(total, padded.height);
        frame.render_widget(wrapped.scroll((self.scroll.offset(), 0)), padded);
        if total > padded.height {
            render_vertical_scrollbar(
                frame,
                inner,
                ScrollOwner::CompactDetail,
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
    tool_lines_with_output(entry, width, None)
}

fn tool_lines_with_output(
    entry: &GroupToolEntry,
    width: u16,
    child_output: Option<&str>,
) -> Vec<Line<'static>> {
    let theme = theme::current();
    let mut lines = Vec::new();
    let detail = entry.detail.as_ref();
    let raw_input = detail
        .and_then(|d| d.raw_input.as_ref())
        .or(entry.raw_input.as_ref());
    let code = detail
        .and_then(|d| d.input.as_ref())
        .map(|input| match input {
            ToolInput::Code { code, .. } | ToolInput::Script { code, .. } => code.as_str(),
        });

    if let Some(note) = detail.and_then(|d| d.annotation.as_deref()) {
        lines.push(Line::from(Span::styled(note.to_owned(), theme.tool_dim)));
        lines.push(Line::from(SECTION_GAP));
    }

    if entry.receiving_args {
        if let Some(partial) = detail
            .map(|d| &d.partial_args)
            .filter(|args| !args.is_empty())
        {
            push_text(&mut lines, partial);
        } else {
            lines.push(Line::from(Span::styled(RECEIVING, theme.tool_dim)));
        }
    } else if entry.name.as_ref() == "code_execution" {
        if let Some(code) = code.or_else(|| raw_input.and_then(extract_code_execution_code)) {
            push_highlighted_code(&mut lines, code_execution_syntax(code), code);
        } else {
            lines.push(Line::from(Span::styled(EMPTY, theme.tool_dim)));
        }
    } else if let Some(code) = code {
        push_text(&mut lines, code);
    } else {
        push_json(&mut lines, raw_input);
    }

    lines.push(divider_line(width));
    if let Some(output) = child_output {
        push_text(&mut lines, output);
    } else {
        push_output(&mut lines, entry, detail);
    }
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
    let live = detail
        .and_then(|d| d.live_output.as_deref())
        .filter(|text| !text.is_empty());
    let snapshot = detail
        .and_then(|d| d.render_snapshot.as_ref())
        .filter(|s| !s.lines.is_empty());
    let running = entry.status == ToolStatus::InProgress;
    if (!running || (live.is_none() && snapshot.is_none()))
        && let Some(output) = detail.and_then(|d| d.output.as_ref())
    {
        let text = output.as_display_text();
        if !text.is_empty() {
            push_text(lines, &text);
            return;
        }
    }
    if let Some(text) = live {
        push_text(lines, text);
    } else if let Some(snapshot) = snapshot {
        push_snapshot(lines, snapshot);
    } else {
        lines.push(Line::from(Span::styled(
            if running { RUNNING } else { EMPTY },
            theme::current().tool_dim,
        )));
    }
}

fn push_json(lines: &mut Vec<Line<'static>>, value: Option<&Value>) {
    match value {
        Some(value) => match serde_json::to_string_pretty(value) {
            Ok(text) => push_text(lines, &text),
            Err(_) => lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim))),
        },
        None => lines.push(Line::from(Span::styled(EMPTY, theme::current().tool_dim))),
    }
}

fn push_snapshot(lines: &mut Vec<Line<'static>>, snapshot: &BufferSnapshot) {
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

fn extract_code_execution_code(raw: &Value) -> Option<&str> {
    raw.get("code")
        .and_then(Value::as_str)
        .or_else(|| raw.get("parameters")?.get("code")?.as_str())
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
    use crate::components::{DisplayMessage, ToolGroupRole, key as key_ev};
    use maki_agent::{BufferSnapshot, ToolOutput};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::Arc;
    use test_case::test_case;

    const GROUP: &str = "group";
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

    fn open_entries(entries: Vec<GroupEntry>) -> (CompactDetailModal, [DisplayMessage; 1]) {
        let group = ToolGroupRole {
            id: GROUP.into(),
            sealed: false,
            entries,
            started_at: None,
            duration: None,
            waiting_since: None,
            expanded: false,
        };
        let messages = [DisplayMessage::new(
            DisplayRole::ToolGroup(Box::new(group)),
            String::new(),
        )];
        let mut modal = CompactDetailModal::new();
        modal.open(
            &messages,
            CompactTarget {
                group_id: GROUP.into(),
                entry: 0,
                child: None,
            },
        );
        (modal, messages)
    }

    fn single_tool(entry: GroupToolEntry) -> (CompactDetailModal, [DisplayMessage; 1]) {
        open_entries(vec![GroupEntry::Tool(Box::new(entry))])
    }

    fn draw(modal: &mut CompactDetailModal, messages: &[DisplayMessage], height: u16) -> String {
        let backend = TestBackend::new(SCREEN, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                modal.view(frame, frame.area(), messages);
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

    fn render_popup(
        modal: &mut CompactDetailModal,
        messages: &[DisplayMessage],
        height: u16,
    ) -> Rect {
        let backend = TestBackend::new(SCREEN, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut popup = Rect::default();
        terminal
            .draw(|frame| {
                popup = modal.view(frame, frame.area(), messages);
            })
            .unwrap();
        popup
    }

    #[test]
    fn popup_shows_the_call_and_shrinks_to_it() {
        let (mut modal, messages) = single_tool(tool(CompactDetail {
            raw_input: Some(serde_json::json!({ "command": "cargo build" })),
            output: Some(Arc::new(ToolOutput::Plain(OUTPUT_TEXT.into()))),
            ..CompactDetail::default()
        }));
        let text = draw(&mut modal, &messages, 30);
        assert!(text.contains("bash"), "{text}");
        assert!(text.contains("cargo build"), "{text}");
        assert!(text.contains(OUTPUT_TEXT), "{text}");
        assert!(text.contains("close"), "{text}");
        assert!(text.lines().any(|line| line.trim().is_empty()));
    }

    #[test_case("bash", serde_json::json!({"command": "echo hello"}), "echo hello" ; "history_json")]
    #[test_case("code_execution", serde_json::json!({"code": "print(42)"}), "print(42)" ; "history_code")]
    #[test_case("code_execution", serde_json::json!({"parameters": {"code": "print(42)"}}), "print(42)" ; "nested_code")]
    fn popup_uses_entry_input_and_falls_back_for_empty_output(
        name: &str,
        input: Value,
        expected: &str,
    ) {
        let mut entry = tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain("".into()))),
            live_output: Some(OUTPUT_TEXT.into()),
            ..CompactDetail::default()
        });
        entry.name = Arc::from(name);
        entry.raw_input = Some(input);
        let (mut modal, messages) = single_tool(entry);
        let text = draw(&mut modal, &messages, 30);
        assert!(text.contains(expected), "{text}");
        assert!(text.contains(OUTPUT_TEXT), "{text}");
        if name == "code_execution" {
            assert!(!text.contains("\"code\""), "{text}");
        }
    }

    #[test]
    fn popup_scrolls_a_snapshot_taller_than_the_screen() {
        let lines = (0..80)
            .map(|n| maki_agent::SnapshotLine::plain(format!("row {n}")))
            .collect();
        let (mut modal, messages) = single_tool(tool(CompactDetail {
            render_snapshot: Some(BufferSnapshot::from_arc(Arc::new(lines))),
            ..CompactDetail::default()
        }));
        let top = draw(&mut modal, &messages, 16);
        assert!(top.contains("row 0"), "{top}");
        assert!(!top.contains("row 30"), "{top}");
        for _ in 0..6 {
            modal.scroll.scroll(-1);
        }
        let scrolled = draw(&mut modal, &messages, 16);
        assert!(scrolled.contains("row 4"), "{scrolled}");
        assert!(!scrolled.contains("row 0"), "{scrolled}");
    }

    #[test]
    fn popup_takes_ninety_percent_of_the_display_column() {
        let (mut modal, messages) = single_tool(tool(CompactDetail::default()));
        let text = draw(&mut modal, &messages, 20);
        let widest = text
            .lines()
            .map(|line| line.trim().chars().count())
            .max()
            .unwrap_or(0);
        assert_eq!(widest, SCREEN as usize * 90 / 100, "{text}");
    }

    #[test]
    fn popup_wraps_a_line_wider_than_the_screen() {
        let (mut modal, messages) = single_tool(tool(CompactDetail {
            live_output: Some(LONG_LINE.repeat(6)),
            ..CompactDetail::default()
        }));
        let text = draw(&mut modal, &messages, 20);
        assert!(text.lines().any(|line| line.contains("abcdefghij")));
        assert!(
            text.lines()
                .all(|line| line.chars().count() <= SCREEN as usize)
        );
    }

    #[test]
    fn esc_closes() {
        let (mut modal, messages) = open_entries(vec![GroupEntry::Thinking(GroupThinkingEntry {
            id: 0,
            text: "reasoning".into(),
            tokens: 1,
            active: false,
            started_at: None,
            duration: None,
        })]);
        assert!(modal.is_open());
        assert!(modal.handle_key(key_ev(KeyCode::Esc), &messages), "{CLOSE}");
        assert!(!modal.is_open(), "{CLOSE}");
    }

    #[test]
    fn j_and_k_navigate_between_items() {
        let mut t1 = tool(CompactDetail::default());
        t1.name = Arc::from("tool1");
        let mut t2 = tool(CompactDetail::default());
        t2.id = "call-2".into();
        t2.name = Arc::from("tool2");
        let th = GroupThinkingEntry {
            id: 0,
            text: "thinking block".into(),
            tokens: 1,
            active: false,
            started_at: None,
            duration: None,
        };

        let (mut modal, messages) = open_entries(vec![
            GroupEntry::Tool(Box::new(t1)),
            GroupEntry::Tool(Box::new(t2)),
            GroupEntry::Thinking(th),
        ]);

        let view1 = draw(&mut modal, &messages, 20);
        assert!(view1.contains("tool1 (1/3)"), "{view1}");

        // j goes to next item
        assert!(modal.handle_key(key_ev(KeyCode::Char('j')), &messages));
        let view2 = draw(&mut modal, &messages, 20);
        assert!(view2.contains("tool2 (2/3)"), "{view2}");

        // j goes to thinking
        assert!(modal.handle_key(key_ev(KeyCode::Char('j')), &messages));
        let view3 = draw(&mut modal, &messages, 20);
        assert!(view3.contains("thinking (3/3)"), "{view3}");

        // j at end stays at end
        assert!(modal.handle_key(key_ev(KeyCode::Char('j')), &messages));
        assert!(draw(&mut modal, &messages, 20).contains("thinking (3/3)"));

        // k goes to previous item
        assert!(modal.handle_key(key_ev(KeyCode::Char('k')), &messages));
        let view4 = draw(&mut modal, &messages, 20);
        assert!(view4.contains("tool2 (2/3)"), "{view4}");

        // k goes back to first item
        assert!(modal.handle_key(key_ev(KeyCode::Char('k')), &messages));
        let view5 = draw(&mut modal, &messages, 20);
        assert!(view5.contains("tool1 (1/3)"), "{view5}");

        // k at beginning stays at beginning
        assert!(modal.handle_key(key_ev(KeyCode::Char('k')), &messages));
        assert!(draw(&mut modal, &messages, 20).contains("tool1 (1/3)"));
    }

    #[test]
    fn content_has_horizontal_padding() {
        let mut t = tool(CompactDetail {
            raw_input: Some(serde_json::json!({ "command": "cargo check" })),
            ..CompactDetail::default()
        });
        t.name = Arc::from("bash");
        let (mut modal, messages) = single_tool(t);

        let text = draw(&mut modal, &messages, 20);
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
        let (mut modal, messages) = single_tool(tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(full_text.into()))),
            ..CompactDetail::default()
        }));

        let text = draw(&mut modal, &messages, 20);
        assert!(text.contains("output line 0"), "{text}");
        assert_eq!(modal.scroll.offset(), 0);

        // Drawing a second time must still stay at top
        let text2 = draw(&mut modal, &messages, 20);
        assert!(text2.contains("output line 0"), "{text2}");
        assert_eq!(modal.scroll.offset(), 0);
    }

    #[test_case(ToolStatus::InProgress, "last visible line", "line 1" ; "running_snapshot")]
    #[test_case(ToolStatus::Success, "line 1", "last visible line" ; "final_output")]
    fn output_shows_live_snapshot_until_completion(
        status: ToolStatus,
        visible: &str,
        hidden: &str,
    ) {
        let snapshot_lines = vec![
            SnapshotLine::plain("... (5 hidden)".to_string()),
            SnapshotLine::plain("last visible line".to_string()),
        ];
        let mut entry = tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(
                "line 1\nline 2\nline 3\nline 4\nline 5\nlast line".into(),
            ))),
            render_snapshot: Some(BufferSnapshot::from_arc(Arc::new(snapshot_lines))),
            ..CompactDetail::default()
        });
        entry.status = status;
        let (mut modal, messages) = single_tool(entry);
        let text = draw(&mut modal, &messages, 25);
        assert!(text.contains(visible), "{text}");
        assert!(!text.contains(hidden), "{text}");
    }

    #[test]
    fn popup_has_minimum_height_of_fifty_percent() {
        let (mut modal, messages) = single_tool(tool(CompactDetail::default()));
        let popup = render_popup(&mut modal, &messages, 40);
        assert_eq!(popup.height, 20);
    }

    #[test]
    fn popup_height_watermark_non_decreasing_on_switch() {
        let short1 = tool(CompactDetail::default());
        let tall_output = (0..26)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut tall = tool(CompactDetail {
            output: Some(Arc::new(ToolOutput::Plain(tall_output.into()))),
            ..CompactDetail::default()
        });
        tall.id = "call-2".into();
        let mut short2 = tool(CompactDetail::default());
        short2.id = "call-3".into();

        let (mut modal, messages) = open_entries(vec![
            GroupEntry::Tool(Box::new(short1)),
            GroupEntry::Tool(Box::new(tall)),
            GroupEntry::Tool(Box::new(short2)),
        ]);

        let p1 = render_popup(&mut modal, &messages, 40);
        assert_eq!(p1.height, 20);

        // Switch to tall item: height increases
        assert!(modal.handle_key(key_ev(KeyCode::Char('j')), &messages));
        let p2 = render_popup(&mut modal, &messages, 40);
        assert!(p2.height > 20);
        let tall_height = p2.height;

        // Switch to short item: height does not decrease
        assert!(modal.handle_key(key_ev(KeyCode::Char('j')), &messages));
        let p3 = render_popup(&mut modal, &messages, 40);
        assert_eq!(p3.height, tall_height);

        // Switch back to first short item: height stays at watermark
        assert!(modal.handle_key(key_ev(KeyCode::Char('k')), &messages));
        assert!(modal.handle_key(key_ev(KeyCode::Char('k')), &messages));
        let p4 = render_popup(&mut modal, &messages, 40);
        assert_eq!(p4.height, tall_height);

        // Close and reopen: watermark resets back to 50%
        modal.close();
        modal.open(
            &messages,
            CompactTarget {
                group_id: GROUP.into(),
                entry: 0,
                child: None,
            },
        );
        let p5 = render_popup(&mut modal, &messages, 40);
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

        let (mut modal, messages) = single_tool(tool(CompactDetail::default()));

        // Not rendered yet
        assert!(!modal.contains(Position::new(10, 10)));

        let popup = render_popup(&mut modal, &messages, 40);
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
