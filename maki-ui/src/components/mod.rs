pub(crate) mod alert_modal;
pub(crate) mod btw_modal;
pub(crate) mod code_view;
pub mod command;
pub(crate) mod compact_detail;
pub(crate) mod file_picker;
pub(crate) mod form;
pub(crate) mod help_modal;
pub(crate) mod history_picker;
pub mod inbox_panel;
pub mod input;
pub mod keybindings;
pub(crate) mod list_picker;
pub(crate) mod login_picker;
pub(crate) mod lua_float;
pub(crate) mod mcp_picker;
pub mod messages;
pub(crate) mod modal;
pub(crate) mod model_picker;
pub(crate) mod pack_review;
pub(crate) mod permission_prompt;
pub(crate) mod permissions_picker;
pub(crate) mod plan_form;
pub(crate) mod progress_bar;
pub mod queue_panel;
pub(crate) mod rewind_picker;
pub(crate) mod scrollbar;
pub(crate) mod search_modal;
pub(crate) mod split_layout;
pub mod status_bar;
pub(crate) mod streaming_content;
pub(crate) mod theme_picker;
pub(crate) mod thinking;
pub(crate) mod tool_display;
pub(crate) mod tool_group;
pub(crate) mod usage_modal;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maki_agent::AgentInput;
use maki_agent::{BufferSnapshot, TaskEnd, ToolDoneEvent, ToolInput, ToolOutput, ToolStartEvent};
use maki_lua::{ChatItemStatus, PackCommand, PackPlan};
use maki_providers::{ImageSource, Message};
use ratatui::Frame;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::OpenSession;

pub(crate) use maki_providers::IMAGE_PLACEHOLDER;

pub(crate) const CHEVRON: &str = "❯ ";
pub(crate) const ELLIPSIS: &str = "...";

pub(crate) fn chevron_span() -> ratatui::text::Span<'static> {
    ratatui::text::Span::styled(CHEVRON, crate::theme::current().tool_dim)
}

pub(crate) fn truncate_to_width(s: &str, max_w: usize) -> String {
    if s.width() <= max_w {
        return s.to_string();
    }
    if max_w <= ELLIPSIS.len() {
        return ELLIPSIS.chars().take(max_w).collect();
    }
    let target = max_w - ELLIPSIS.len();
    let mut cur_w = 0;
    let mut end_idx = 0;
    for (idx, ch) in s.char_indices() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cur_w + cw > target {
            break;
        }
        cur_w += cw;
        end_idx = idx + ch.len_utf8();
    }
    format!("{}{ELLIPSIS}", &s[..end_idx])
}

/// A field's caret: the span it paints and the display column it should land
/// on, measured from the start of its line.
pub(crate) struct Caret {
    pub col: usize,
    pub span: Span<'static>,
}

/// Cells {spans} take once painted, the way ratatui counts them: it drops
/// every grapheme holding a control char, such as a pasted newline.
pub(crate) fn painted_width(spans: &[Span]) -> usize {
    spans
        .iter()
        .flat_map(|span| span.styled_graphemes(Style::default()))
        .map(|grapheme| usize::from(grapheme.symbol.cell_width()))
        .sum()
}

/// Lays {text} out as a field line after {prefix}, the char at {cursor_byte}
/// in {caret_style} and what follows it in {tail_style}. A caret on a control
/// char or at the end is painted as a space, the only thing that shows.
pub(crate) fn field_line(
    prefix: Vec<Span<'static>>,
    text: &str,
    cursor_byte: usize,
    caret_style: Style,
    tail_style: Style,
) -> (Line<'static>, Caret) {
    let (before, rest) = text.split_at(cursor_byte);
    let mut chars = rest.chars();
    let caret_char = chars.next().filter(|c| !c.is_control()).unwrap_or(' ');
    let mut spans = prefix;
    spans.push(Span::raw(before.to_owned()));
    let col = painted_width(&spans);
    let span = Span::styled(caret_char.to_string(), caret_style);
    spans.push(span.clone());
    spans.push(Span::styled(chars.as_str().to_owned(), tail_style));
    (Line::from(spans), Caret { col, span })
}

/// The cell of {caret} on {row} of {area}, but only if {buf} really holds the
/// caret there. ratatui decides whether text clips, wraps or merges into its
/// neighbour, and a copy of those rules would drift. So the cell is read back,
/// and a mismatch reports nothing rather than a guess. An overlay painted over
/// the field later is not seen.
pub(crate) fn painted_caret(
    buf: &Buffer,
    area: Rect,
    caret: &Caret,
    row: usize,
) -> Option<Position> {
    let x = u16::try_from(usize::from(area.x) + caret.col).ok()?;
    let y = u16::try_from(usize::from(area.y) + row).ok()?;
    let pos = Position::new(x, y);
    let cell = buf.cell(pos).filter(|_| area.contains(pos))?;
    let style = cell.style();
    let painted = caret.span.styled_graphemes(Style::default()).next()?;
    (cell.symbol() == painted.symbol && style.patch(caret.span.style) == style).then_some(pos)
}

/// Paints a one row text field into {area} and returns the cell of its caret.
pub(crate) fn render_field(
    frame: &mut Frame,
    area: Rect,
    prefix: Vec<Span<'static>>,
    text: &str,
    cursor_byte: usize,
    caret_style: Style,
) -> Option<Position> {
    let (line, caret) = field_line(prefix, text, cursor_byte, caret_style, Style::default());
    frame.render_widget(Paragraph::new(line), area);
    painted_caret(frame.buffer_mut(), area, &caret, 0)
}

pub(crate) trait Overlay {
    fn is_open(&self) -> bool;
    fn close(&mut self);
    /// Whether it is up and answers a single key on its own, like `y` on a
    /// permission prompt. Keys typed before one opened must never answer it,
    /// so each overlay has to say.
    fn is_prompting(&self) -> bool;
    /// Modal overlays block clicks behind them. The wheel ignores this flag:
    /// `App::scroll_at` decides per overlay where it goes.
    fn is_modal(&self) -> bool {
        true
    }
    /// Override when the overlay draws something that moves on the clock
    /// alone, like a spinner or a reveal. `App::cadence` asks every overlay,
    /// so this is the only place one has to say so.
    fn cadence(&self) -> crate::repaint::Cadence {
        crate::repaint::Cadence::IDLE
    }
}

pub(crate) fn hint_line<K: AsRef<str>, V: AsRef<str>>(pairs: &[(K, V)]) -> Line<'static> {
    Line::from(hint_spans(pairs, "  "))
}

/// The same hints, sized for a bottom border: tighter gaps, and a space at
/// each end so they never touch a corner.
pub(crate) fn hint_footer<K: AsRef<str>, V: AsRef<str>>(pairs: &[(K, V)]) -> Line<'static> {
    let mut spans = hint_spans(pairs, " ");
    spans.push(Span::raw(" "));
    Line::from(spans).right_aligned()
}

fn hint_spans<K: AsRef<str>, V: AsRef<str>>(
    pairs: &[(K, V)],
    gap: &'static str,
) -> Vec<Span<'static>> {
    let t = crate::theme::current();
    let mut spans = Vec::with_capacity(pairs.len() * 3 + 1);
    for (key, desc) in pairs {
        spans.push(Span::raw(gap));
        for (i, part) in key.as_ref().split('/').enumerate() {
            if i > 0 {
                spans.push(Span::styled("/", t.tool_dim));
            }
            spans.push(Span::styled(part.to_string(), t.keybind_key));
        }
        spans.push(Span::styled(format!(" {}", desc.as_ref()), t.tool_dim));
    }
    spans
}

pub(crate) fn apply_scroll_delta(offset: u16, delta: i32) -> u16 {
    if delta > 0 {
        offset.saturating_sub(delta as u16)
    } else {
        offset.saturating_add(delta.unsigned_abs() as u16)
    }
}

pub fn is_ctrl(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT)
}

pub(crate) struct ModalScroll {
    offset: u16,
    max_offset: u16,
    viewport_h: u16,
    auto_scroll: bool,
    top_pinned: bool,
}

impl ModalScroll {
    pub fn new() -> Self {
        Self {
            offset: 0,
            max_offset: 0,
            viewport_h: 0,
            auto_scroll: true,
            top_pinned: false,
        }
    }

    pub fn new_top() -> Self {
        Self {
            auto_scroll: false,
            top_pinned: true,
            ..Self::new()
        }
    }

    pub fn reset(&mut self) {
        if self.top_pinned {
            *self = Self::new_top();
        } else {
            let auto_scroll = self.auto_scroll;
            *self = Self::new();
            self.auto_scroll = auto_scroll;
        }
    }

    pub fn offset(&self) -> u16 {
        self.offset
    }

    pub fn update_dimensions(&mut self, total: u16, viewport_h: u16) {
        self.viewport_h = viewport_h;
        self.max_offset = total.saturating_sub(viewport_h);
        if self.top_pinned {
            self.clamp();
        } else if self.auto_scroll {
            self.offset = self.max_offset;
        } else {
            self.clamp();
            if self.offset >= self.max_offset {
                self.auto_scroll = true;
            }
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        self.offset = apply_scroll_delta(self.offset, delta);
        self.clamp();
        if !self.top_pinned {
            self.auto_scroll = self.offset >= self.max_offset;
        }
    }

    pub fn scroll_to(&mut self, offset: u16) {
        self.offset = offset.min(self.max_offset);
        self.auto_scroll = self.offset >= self.max_offset;
    }

    pub fn handle_key(&mut self, key_event: KeyEvent) -> bool {
        use keybindings::key;
        match key_event.code {
            KeyCode::Up => self.scroll(1),
            KeyCode::Down => self.scroll(-1),
            _ if key::SCROLL_HALF_UP.matches(key_event) => self.scroll(self.half_page()),
            _ if key::SCROLL_HALF_DOWN.matches(key_event) => self.scroll(-self.half_page()),
            _ if key::SCROLL_PAGE_UP.matches(key_event) => self.scroll(self.page()),
            _ if key::SCROLL_PAGE_DOWN.matches(key_event) => self.scroll(-self.page()),
            _ if key::SCROLL_LINE_UP.matches(key_event) => self.scroll(1),
            _ if key::SCROLL_LINE_DOWN.matches(key_event) => self.scroll(-1),
            _ if key::SCROLL_TOP.matches(key_event) => {
                self.offset = 0;
                self.auto_scroll = false;
            }
            _ if key::SCROLL_BOTTOM.matches(key_event) => {
                self.auto_scroll = true;
                self.offset = self.max_offset;
            }
            _ => return false,
        }
        true
    }

    fn half_page(&self) -> i32 {
        (self.viewport_h / 2).max(1) as i32
    }

    fn page(&self) -> i32 {
        self.viewport_h.max(1) as i32
    }

    fn clamp(&mut self) {
        self.offset = self.offset.min(self.max_offset);
    }
}

use std::path::PathBuf;

pub enum Action {
    SendMessage(Box<AgentInput>),
    ManualExit,
    ShellCommand {
        id: String,
        command: String,
        visible: bool,
    },
    CancelAgent {
        run_id: u64,
    },
    CancelSubagent {
        tool_use_id: String,
    },
    /// Esc in a plugin task's tab: closes the plugin session behind it.
    CancelPluginTask {
        id: String,
        /// Read at the stop: a rewind drops the tab before this runs.
        plugin: Arc<str>,
    },
    /// The history under this runtime changed (reset, load, rewind), so the
    /// agent has to be respawned on it.
    RestartAgent(Vec<Message>),
    /// A copy of this session, to run beside it and take the focus.
    OpenFork(Box<OpenSession>),
    ChangeModel(String),
    /// The session's context window cap moved; re-derive its model slot.
    ReapplyModel,
    /// A providers.toml model row changed, so every session resolves again.
    RebuildModel,
    RefreshProvider {
        slug: String,
    },
    AssignCompaction(String),
    UnassignCompaction(String),
    /// A combo was created, removed, or its effort changed in the picker.
    CombosChanged,
    RefreshModels,
    RefreshUsage,
    Compact(Option<String>),
    ToggleMcp(String, bool),
    OpenEditor(PathBuf),
    /// A URL to open in the user's browser, e.g. a provider's keys page.
    OpenUrl(String),
    EditInputInEditor,
    Btw(String),
    PreparePack(PackCommand),
    Suspend,
}

const ERROR_DISPLAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExitRequest {
    #[default]
    None,
    Success,
    Error,
    Reload,
    Pack(PackPlan),
}

impl ExitRequest {
    pub fn code(&self) -> i32 {
        match self {
            Self::None | Self::Success | Self::Reload | Self::Pack(_) => 0,
            Self::Error => 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Status {
    Idle,
    Streaming,
    Error { message: String, since: Instant },
}

impl Status {
    pub fn error(message: String) -> Self {
        Self::Error {
            message,
            since: Instant::now(),
        }
    }

    pub fn is_error_expired(&self) -> bool {
        matches!(self, Self::Error { since, .. } if since.elapsed() >= ERROR_DISPLAY)
    }
}

impl PartialEq for Status {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Idle, Self::Idle)
                | (Self::Streaming, Self::Streaming)
                | (Self::Error { .. }, Self::Error { .. })
        )
    }
}

pub struct RetryInfo {
    pub attempt: u32,
    pub message: String,
    pub deadline: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ToolStatus {
    InProgress,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct DisplayMessage {
    pub role: DisplayRole,
    pub text: String,
    pub images: Vec<ImageSource>,
    pub tool_input: Option<Arc<ToolInput>>,
    pub tool_raw_input: Option<Arc<serde_json::Value>>,
    pub tool_output: Option<Arc<ToolOutput>>,
    pub live_output: Option<String>,
    pub annotation: Option<String>,
    pub plan_path: Option<String>,
    pub timestamp: Option<String>,
    pub turn_usage: Option<String>,
    pub truncated_lines: usize,
    pub render_snapshot: Option<BufferSnapshot>,
    pub render_header: Option<BufferSnapshot>,
    pub snapshot_theme_gen: u64,
    /// Only a click sets it, so thinking starts the way `ui.thinking_lines`
    /// says however the message got here.
    pub thinking_expanded: bool,
    /// A running row a Ctrl+B press would move now.
    pub movable: bool,
    /// Set once the call moved: the row keeps its receipt and follows the task.
    pub background: Option<BackgroundBadge>,
    /// The full body behind a one-line notice, shown when the row expands.
    pub detail: Option<NoticeDetail>,
    /// Whether [`Self::detail`] is shown. Only a click sets it, so a notice
    /// starts collapsed however it got here.
    pub detail_expanded: bool,
    /// On a notice that answers a background task: how the task ended.
    pub task_end: Option<BackgroundOutcome>,
    /// Wall clock (epoch ms) when the message was created.
    pub created_at: Option<u64>,
    pub turn_elapsed: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeDetail {
    pub text: String,
    pub markdown: bool,
}

/// How a moved call's row tracks its background task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundBadge {
    pub id: String,
    /// `None` after a restore: the row shows a neutral marker.
    pub started_at: Option<Instant>,
    pub outcome: Option<BackgroundOutcome>,
}

impl BackgroundBadge {
    /// The badge {receipt} puts on its row. It counts from the call's start,
    /// as the call's own marks do, not from the move.
    pub fn moved(receipt: &ToolDoneEvent) -> Self {
        let now = Instant::now();
        Self {
            id: receipt.id.clone(),
            started_at: Some(now.checked_sub(receipt.ran_for()).unwrap_or(now)),
            outcome: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundOutcome {
    Done,
    Error,
    Cancelled,
    /// The task died with the maki that ran it and never reported back.
    Lost,
}

impl From<TaskEnd> for BackgroundOutcome {
    fn from(end: TaskEnd) -> Self {
        match end {
            TaskEnd::Finished => Self::Done,
            TaskEnd::Failed => Self::Error,
            TaskEnd::Cancelled => Self::Cancelled,
            TaskEnd::Lost => Self::Lost,
        }
    }
}

impl DisplayMessage {
    pub fn new(role: DisplayRole, text: String) -> Self {
        Self {
            role,
            text,
            images: Vec::new(),
            tool_input: None,
            tool_raw_input: None,
            tool_output: None,
            live_output: None,
            annotation: None,
            plan_path: None,
            timestamp: None,
            turn_usage: None,
            truncated_lines: 0,
            render_snapshot: None,
            render_header: None,
            snapshot_theme_gen: 0,
            thinking_expanded: false,
            movable: false,
            background: None,
            detail: None,
            detail_expanded: false,
            task_end: None,
            created_at: None,
            turn_elapsed: None,
        }
    }

    pub fn with_images(role: DisplayRole, text: String, images: Vec<ImageSource>) -> Self {
        let text = if text.trim().is_empty() && !images.is_empty() {
            IMAGE_PLACEHOLDER.into()
        } else {
            text
        };
        Self {
            images,
            ..Self::new(role, text)
        }
    }

    pub fn plan(text: String, plan_path: String) -> Self {
        Self {
            role: DisplayRole::Assistant,
            text,
            images: Vec::new(),
            tool_input: None,
            tool_raw_input: None,
            tool_output: None,
            live_output: None,
            annotation: None,
            plan_path: Some(plan_path),
            timestamp: None,
            turn_usage: None,
            truncated_lines: 0,
            render_snapshot: None,
            render_header: None,
            snapshot_theme_gen: 0,
            thinking_expanded: false,
            movable: false,
            background: None,
            detail: None,
            detail_expanded: false,
            task_end: None,
            created_at: None,
            turn_elapsed: None,
        }
    }

    pub fn snapshot_is_stale(&self, current_gen: u64) -> bool {
        (self.render_snapshot.is_some() || self.render_header.is_some())
            && self.snapshot_theme_gen != current_gen
    }

    /// Whether its call still writes to the buf the row draws: a moved call
    /// until its badge has an outcome, any other one while it runs.
    pub fn streams(&self) -> bool {
        match (&self.background, &self.role) {
            (Some(badge), _) => badge.outcome.is_none(),
            (None, DisplayRole::Tool(tool)) => tool.status == ToolStatus::InProgress,
            (None, _) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolRole {
    pub id: String,
    pub status: ToolStatus,
    pub name: Arc<str>,
}

#[derive(Debug, Clone)]
pub struct GroupToolEntry {
    pub id: String,
    pub name: Arc<str>,
    pub summary: String,
    pub raw_input: Option<Value>,
    pub children: Vec<GroupToolEntry>,
    /// How many calls this row stands for. Merged code_execution children
    /// carry more than one; every other row is a single call.
    pub count: usize,
    pub status: ToolStatus,
    pub receiving_args: bool,
    pub started_at: Option<Instant>,
    pub duration: Option<Duration>,
    /// What the compact row collapses. A click opens it; the row itself stays
    /// one line. `None` on a batch child, which has no call of its own.
    pub detail: Option<CompactDetail>,
}

/// The call a compact row stands for, kept so a click can show it in full.
#[derive(Debug, Clone, Default)]
pub struct CompactDetail {
    pub partial_args: String,
    pub input: Option<ToolInput>,
    pub raw_input: Option<Value>,
    pub output: Option<Arc<ToolOutput>>,
    pub annotation: Option<String>,
    pub render_header: Option<BufferSnapshot>,
    pub render_snapshot: Option<BufferSnapshot>,
    pub live_output: Option<String>,
    pub truncated_lines: usize,
}

impl PartialEq for CompactDetail {
    fn eq(&self, other: &Self) -> bool {
        self.partial_args == other.partial_args
            && self.input == other.input
            && self.raw_input == other.raw_input
            && self.annotation == other.annotation
            && self.render_header == other.render_header
            && self.render_snapshot == other.render_snapshot
            && self.live_output == other.live_output
            && self.truncated_lines == other.truncated_lines
            && match (&self.output, &other.output) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl PartialEq for GroupToolEntry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.summary == other.summary
            && self.raw_input == other.raw_input
            && self.children == other.children
            && self.count == other.count
            && self.status == other.status
            && self.receiving_args == other.receiving_args
            && self.started_at == other.started_at
            && self.duration == other.duration
            && self.detail == other.detail
    }
}

impl CompactDetail {
    pub fn from_start(event: &ToolStartEvent) -> Self {
        Self {
            input: event.input.clone(),
            raw_input: event.raw_input.clone(),
            output: event.output.clone().map(Arc::new),
            annotation: event.annotation.clone(),
            render_header: event.render_header.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupThinkingEntry {
    pub id: usize,
    pub text: String,
    pub tokens: usize,
    pub active: bool,
    pub started_at: Option<Instant>,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GroupEntry {
    Tool(Box<GroupToolEntry>),
    Thinking(GroupThinkingEntry),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolGroupRole {
    pub id: String,
    pub sealed: bool,
    pub entries: Vec<GroupEntry>,
    pub started_at: Option<Instant>,
    pub duration: Option<Duration>,
    pub waiting_since: Option<Instant>,
    pub expanded: bool,
}

impl ToolGroupRole {
    pub(crate) fn seal(&mut self) {
        self.sealed = true;
        self.expanded = false;
    }

    pub fn total_duration(&self) -> Duration {
        if let Some(dur) = self.duration {
            return dur;
        }
        let tool_sum: Duration = self
            .entries
            .iter()
            .filter_map(|e| match e {
                GroupEntry::Tool(t) => t.duration.or_else(|| t.started_at.map(|st| st.elapsed())),
                GroupEntry::Thinking(th) => {
                    th.duration.or_else(|| th.started_at.map(|st| st.elapsed()))
                }
            })
            .sum();
        if !tool_sum.is_zero() {
            return tool_sum;
        }
        self.started_at.map_or(Duration::ZERO, |st| st.elapsed())
    }

    pub fn waiting_duration(&self) -> Option<Duration> {
        self.waiting_since.map(|ws| ws.elapsed()).or_else(|| {
            if self.entries.is_empty() {
                self.started_at.map(|st| st.elapsed())
            } else {
                None
            }
        })
    }
}

/// An item a plugin owns, e.g. a job it started. It is not a tool call: it
/// outlives the turn that started it, so a turn settling or the user
/// pressing Esc leaves it alone.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginItemRole {
    pub id: String,
    pub status: ChatItemStatus,
    pub name: Arc<str>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScopeDividerKind {
    Start {
        goal: String,
        started_at: Option<Instant>,
        closed: bool,
    },
    End {
        outcome: String,
        stats_line: Option<String>,
        replayed: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScopeDividerRole {
    pub scope_id: String,
    pub kind: ScopeDividerKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DisplayRole {
    User,
    Assistant,
    Thinking,
    Tool(Box<ToolRole>),
    ToolGroup(Box<ToolGroupRole>),
    PluginItem(Box<PluginItemRole>),
    ScopeDivider(Box<ScopeDividerRole>),
    Error,
    Done,
    /// One dim line about what the host told the model on the user's behalf.
    Notice,
    ReplyStats,
}

impl DisplayRole {
    pub fn tool_name(&self) -> Option<&str> {
        match self {
            DisplayRole::Tool(t) => Some(&t.name),
            _ => None,
        }
    }
}

#[cfg(test)]
use maki_providers::FactSources;

#[cfg(test)]
pub(crate) const TEST_CONTEXT_WINDOW: u32 = 200_000;

#[cfg(test)]
pub(crate) fn test_model() -> maki_providers::Model {
    maki_providers::Model {
        id: "test-model".into(),
        name: None,
        provider: std::sync::Arc::<str>::from("responses"),
        combo: None,
        family: maki_providers::ModelFamily::Gpt,
        supports_tool_examples_override: None,
        thinking_override: None,
        use_developer_message: false,
        supports_vision_override: Some(true),
        supports_fast_override: None,
        supports_deferred_tools_override: None,
        max_output_tokens: Some(8192),
        turn_output_tokens: None,
        sources: FactSources::default(),
        context_window: TEST_CONTEXT_WINDOW,
        thinking_fields: None,
    }
}

/// Every symbol in the buffer, row by row, for `assert!(screen.contains(..))`.
#[cfg(test)]
pub(crate) fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
    buf.content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

#[cfg(test)]
pub(crate) fn key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent {
        code,
        modifiers: crossterm::event::KeyModifiers::NONE,
        kind: crossterm::event::KeyEventKind::Press,
        state: crossterm::event::KeyEventState::NONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maki_agent::{SnapshotLine, SnapshotSpan, SpanStyle};
    use ratatui::widgets::Widget;
    use test_case::test_case;

    const SNAPSHOT_GEN: u64 = 7;
    const FIELD_PREFIX: &str = "❯ ";
    const FIELD_AREA: Rect = Rect::new(5, 7, 10, 3);
    const FIELD_SCREEN: Rect = Rect::new(0, 0, 40, 20);

    fn field_cell(col: u16, row: u16) -> Option<Position> {
        Some(Position::new(FIELD_AREA.x + col, FIELD_AREA.y + row))
    }

    fn snapshot() -> BufferSnapshot {
        BufferSnapshot::from_arc(Arc::new(vec![SnapshotLine {
            spans: vec![SnapshotSpan {
                text: "baked".into(),
                style: SpanStyle::Default,
            }],
        }]))
    }

    #[test_case(false, false, false => false ; "no_snapshot_never_stale")]
    #[test_case(true,  false, true  => false ; "has_snapshot_matching_gen_fresh")]
    #[test_case(true,  false, false => true  ; "has_snapshot_mismatched_gen_stale")]
    fn snapshot_is_stale_cases(has_body: bool, has_header: bool, gen_match: bool) -> bool {
        let mut msg = DisplayMessage::new(DisplayRole::Assistant, "hi".into());
        msg.snapshot_theme_gen = SNAPSHOT_GEN;
        if has_body {
            msg.render_snapshot = Some(snapshot());
        }
        if has_header {
            msg.render_header = Some(snapshot());
        }
        let current_gen = if gen_match {
            SNAPSHOT_GEN
        } else {
            SNAPSHOT_GEN + 1
        };
        msg.snapshot_is_stale(current_gen)
    }

    #[test_case(10, 3, 7   ; "scroll_up")]
    #[test_case(10, -3, 13 ; "scroll_down")]
    #[test_case(0, 5, 0    ; "clamp_underflow")]
    fn apply_scroll_delta_cases(offset: u16, delta: i32, expected: u16) {
        assert_eq!(apply_scroll_delta(offset, delta), expected);
    }

    #[test_case("abc", 1 => ("❯ abc".to_string(), 3, "b".to_string()) ; "ascii_mid_text")]
    #[test_case("abc", 3 => ("❯ abc ".to_string(), 5, " ".to_string()) ; "ascii_at_the_end")]
    #[test_case("", 0 => ("❯  ".to_string(), 2, " ".to_string()) ; "empty_text")]
    #[test_case("a漢b", 4 => ("❯ a漢b".to_string(), 5, "b".to_string()) ; "after_a_wide_char")]
    #[test_case("a漢b", 1 => ("❯ a漢b".to_string(), 3, "漢".to_string()) ; "on_a_wide_char")]
    #[test_case("ab\ncd", 5 => ("❯ abcd ".to_string(), 6, " ".to_string()) ; "after_a_newline")]
    #[test_case("ab\n", 3 => ("❯ ab ".to_string(), 4, " ".to_string()) ; "after_a_trailing_newline")]
    #[test_case("ab\ncd", 2 => ("❯ ab cd".to_string(), 4, " ".to_string()) ; "on_a_newline")]
    #[test_case("ｶﾞx", 6 => ("❯ ｶﾞx".to_string(), 5, "x".to_string()) ; "after_a_halfwidth_voiced_mark")]
    fn field_line_places_the_caret(text: &str, cursor_byte: usize) -> (String, usize, String) {
        let (line, caret) = field_line(
            vec![Span::raw(FIELD_PREFIX)],
            text,
            cursor_byte,
            Style::new().reversed(),
            Style::default(),
        );
        let painted: String = line
            .spans
            .iter()
            .flat_map(|span| span.styled_graphemes(Style::default()))
            .map(|grapheme| grapheme.symbol)
            .collect();
        (painted, caret.col, caret.span.content.to_string())
    }

    fn painted_caret_in(text: &str, cursor_byte: usize, width: u16) -> Option<Position> {
        let area = Rect {
            width,
            ..FIELD_AREA
        };
        let mut buf = Buffer::empty(FIELD_SCREEN);
        let (line, caret) = field_line(
            vec![Span::raw(FIELD_PREFIX)],
            text,
            cursor_byte,
            Style::new().reversed(),
            Style::default(),
        );
        Paragraph::new(line).render(area, &mut buf);
        painted_caret(&buf, area, &caret, 0)
    }

    #[test_case("abc", 1, 10 => field_cell(3, 0) ; "mid_text")]
    #[test_case("abc", 3, 10 => field_cell(5, 0) ; "end_of_text_space")]
    #[test_case("a漢b", 4, 10 => field_cell(5, 0) ; "after_a_wide_char")]
    #[test_case("ｶﾞx", 6, 10 => field_cell(5, 0) ; "after_a_halfwidth_voiced_mark")]
    #[test_case("abcdefghij", 8, 10 => None ; "clipped_past_the_right_edge")]
    #[test_case("xxxxxx漢", 6, 9 => None ; "wide_caret_cut_by_the_edge")]
    #[test_case("a\u{301}b", 1, 10 => None ; "zero_width_caret_merges_into_its_neighbour")]
    fn painted_caret_reports_only_what_ratatui_painted(
        text: &str,
        cursor_byte: usize,
        width: u16,
    ) -> Option<Position> {
        painted_caret_in(text, cursor_byte, width)
    }

    #[test_case("abcdef", 10 => "abcdef" ; "fits_within_width")]
    #[test_case("中文测试", 8 => "中文测试" ; "wide_chars_fit_exact_width")]
    #[test_case("abcdefghij", 7 => "abcd..." ; "ascii_truncated")]
    #[test_case("中文测试ab", 7 => "中文..." ; "wide_chars_fill_display_width")]
    #[test_case("中文测试ab", 6 => "中..." ; "wide_char_boundary_stops_before_overflow")]
    #[test_case("a中文bcdef", 6 => "a中..." ; "mixed_ascii_and_wide")]
    #[test_case("abcdef", 2 => ".." ; "narrow_width_clips_ellipsis")]
    #[test_case("abcdef", 0 => "" ; "zero_width")]
    fn truncate_to_width_cases(input: &str, max_width: usize) -> String {
        truncate_to_width(input, max_width)
    }
}
