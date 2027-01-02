mod preview;
mod render;
mod scroll;
mod segment;
mod selection;
#[cfg(test)]
mod tests;
mod timeline;

pub(crate) use self::preview::ImagePreview;
pub use self::scroll::ScrollPos;

use self::render::RenderCursor;
use self::scroll::Layout;
use self::segment::{Segment, SegmentCache, SegmentFrame, SvgPreview, TurnDivider, body_width};
use self::timeline::Timeline;

use super::compact_detail::CompactTarget;
use super::tool_display::{
    BLANK_MARKER, MOVABLE_HINT, REPORT_INDICATOR, RenderCtx, RoleStyle, ScopeSteps, ToolLines,
    append_annotation, append_right_info, assistant_style, build_instructions_lines,
    build_scope_divider_lines, build_tool_lines, done_style, error_style, format_timestamp_now,
    hint_columns, instructions_search_text, notice_style, outcome_glyph, replace_header,
    scope_toggle_columns, search_text_for, thinking_style, truncate_to_header, user_style,
};
use super::tool_group::{CompactHover, CompactWindow};
use super::{
    BackgroundBadge, BackgroundOutcome, CompactDetail, DisplayMessage, DisplayRole, GroupEntry,
    GroupThinkingEntry, GroupToolEntry, IMAGE_PLACEHOLDER, NoticeDetail, PluginItemRole,
    ScopeDividerKind, ScopeDividerRole, ToolGroupRole, ToolRole, ToolStatus,
    code_view::SectionFlags, tool_group,
};
use crate::animation::spinner_str;
use crate::clock::format_message_timestamp;
use crate::components::keybindings::key;
use crate::herdr_reply::{Reply, ReplyLauncher};
use crate::markdown::{hr_line, plain_lines, text_to_lines, truncate_output};
use crate::render_worker::RenderWorker;
use crate::selection::{DocPos, RowPos, Selection};
use crate::splash::{ColorTransition, Splash};
use crate::svg::{MAX_SVG_BYTES, SVG_SIZE_LIMIT};
use crate::terminal_image::{self, InlineImage, PreviewSource};
use crate::theme;
use crate::update;
use crate::wrap::{Measure, row_widths, split_first_row, total_rows};
use maki_config::{ClockFormat, MermaidTheme, ThinkingLines, ToolOutputLines, UiConfig};
use maki_markdown::DiagramLang;
use ratatui_image::picker::Picker;

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

use super::progress_bar::{self, ProgressBarConfig};
use super::scrollbar::{ScrollOwner, render_vertical_scrollbar};
use super::streaming_content::{STREAMING_MAX_LINE_BYTES, StreamingContent};
use super::thinking;
use maki_agent::agent::spine::{SCOPE_CLOSE_TOOL, SCOPE_NEXT_TOOL, SCOPE_OPEN_TOOL, is_scope_tool};
use maki_agent::tools::{BASH_TOOL_NAME, TASK_TOOL_NAME};
use maki_agent::{
    BufWatch, BufferSnapshot, EventSender, ImageSource, NO_FILES_FOUND, SharedBuf, ToolDoneEvent,
    ToolOutput, ToolStartEvent,
};
use maki_lua::{ChatItem, ChatItemStatus, EventHandle, LuaCommandInfo, WARM_TOOL_CAP, WinView};
use maki_storage::id::{MakiId, SessionRef};

use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Position, Rect};

use crate::repaint::{Cadence, Dirty};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tracing::warn;

const REFLOW_MARGIN_VIEWPORTS: u32 = 1;
const SVG_PENDING: &str = "[SVG…]";
const SVG_UNAVAILABLE: &str = "SVG preview unavailable";
/// How far outside the drawn range an image keeps its encoded protocol.
const IMAGE_KEEP_MARGIN_SEGMENTS: usize = 8;
/// A click on transcript thinking expands or collapses it.
const CLICKABLE: bool = true;
const OPEN_REPLY: &str = "↗";
const NOTICE_COLLAPSED_MARK: &str = " ▸";
const NOTICE_EXPANDED_MARK: &str = " ▾";
const NOTICE_DETAIL_DIM: f32 = 0.25;
const DIVIDER_ACCENT: &str = "━━━━";
const DIVIDER_TAIL: &str = " ──";
const DIVIDER_SEPARATOR: &str = " · ";
const DIVIDER_DIM: f32 = 0.72;
pub(crate) const SCROLL_TO_BOTTOM_CHAR: &str = "▼";
/// What a plugin repeats in a dim span to make a row reach the right edge.
const FILL_CHARS: [char; 2] = [' ', '─'];
/// What a click in the transcript asks of the app.
#[derive(Debug, Clone, PartialEq)]
pub enum ClickOutcome {
    None,
    Handled,
    /// A moved row: open its task tab.
    OpenTask(String),
    /// A running row's hint: move only this call.
    MoveCall(String),
    /// A compact row: open what the call actually did.
    OpenCompact(CompactTarget),
    PreviewImage(PreviewSource),
}

#[derive(Clone, Copy)]
pub struct PromptProgress {
    pub processed: u32,
    pub total: u32,
    pub cache: u32,
}

pub struct MessagesPanel {
    messages: Vec<DisplayMessage>,
    in_progress: OnceCell<usize>,
    open_scope: OnceCell<Option<usize>>,
    streaming_thinking: StreamingContent,
    streaming_text: StreamingContent,
    pending_reply: Option<usize>,
    reply_launcher: ReplyLauncher,
    started_at: Instant,
    scroll: ScrollPos,
    auto_scroll: bool,
    viewport_height: u16,
    viewport_width: u16,
    cache: SegmentCache,
    show_scrollbar: bool,
    show_input_timeline: bool,
    timeline: Timeline,
    hl_worker: RenderWorker,
    image_picker: Option<Picker>,
    visible_images: Vec<(Rect, PreviewSource)>,
    inline_images: bool,
    image_generation: u64,
    theme_generation: u64,
    highlight_segment: Option<usize>,
    idle_splash: Splash,
    accent: ColorTransition,
    expanded_tools: HashMap<String, SectionFlags>,
    expanded_scopes: HashSet<String>,
    pointer: Option<Position>,
    /// Per-tool log of post-completion click rows, replayed on restore.
    lua_clicks: HashMap<String, Vec<usize>>,
    /// Bufs of rows that stream, kept apart from `watched_bufs` by
    /// [`Self::sync_buf`] alone.
    live_bufs: HashMap<String, BufWatch>,
    /// Bufs of finished tools we keep polling so runtime-side warm
    /// clicks stay visible. Purely local: every finished-tool click
    /// carries a restore fallback, so we never track the runtime's
    /// warm cache.
    watched_bufs: VecDeque<(String, BufWatch)>,
    tool_output_lines: ToolOutputLines,
    lua_event_handle: EventHandle,
    restore_event_tx: Option<EventSender>,
    /// Calls whose restore waits until their segment nears the viewport, so
    /// loading a long transcript costs what is on screen, not every call in
    /// it. Ids only: the item is built when it goes out, so the output of a
    /// call nobody scrolls to is never copied.
    pending_restores: HashSet<String>,
    thinking_lines: ThinkingLines,
    /// The reader's click on the live thinking, handed to its message by
    /// [`Self::flush_thinking`].
    live_thinking_expanded: bool,
    clock_format: ClockFormat,
    mermaid_theme: MermaidTheme,
    /// One re-bake per tool per generation; `snapshot_theme_gen`
    /// only bumps when colors actually land.
    rebake_requested: HashMap<String, u64>,
    prompt_progress: Option<PromptProgress>,
    /// The chat this panel shows, stamped on every restore it requests so a
    /// plugin files the call where the live one went.
    session_id: Option<SessionRef>,
    task_id: Option<Arc<str>>,
    /// Where the streaming segments start. `view` drops and rebuilds them
    /// every frame, so they always sit at the end of the cache.
    live_start: usize,
    pub compact_tools: bool,
    pub compact_lines: usize,
    hovered_compact: Option<CompactHover>,
}

impl MessagesPanel {
    pub fn new(ui_config: UiConfig, lua_event_handle: EventHandle) -> Self {
        let thinking = thinking_style();
        let assistant = assistant_style();
        let ms = ui_config.typewriter_ms_per_char;
        Self {
            messages: Vec::new(),
            in_progress: OnceCell::new(),
            open_scope: OnceCell::new(),
            streaming_thinking: StreamingContent::new(
                thinking.label,
                thinking.text_style,
                thinking.label_style(),
                ms,
            ),
            pending_reply: None,
            reply_launcher: ReplyLauncher::default(),
            streaming_text: StreamingContent::new(
                assistant.label,
                assistant.text_style,
                assistant.label_style(),
                ms,
            ),
            started_at: Instant::now(),
            scroll: ScrollPos::default(),
            auto_scroll: true,
            viewport_height: 24,
            viewport_width: crossterm::terminal::size().map_or(80, |(w, _)| w),
            cache: SegmentCache::new(),
            show_scrollbar: ui_config.scrollbar,
            show_input_timeline: ui_config.input_timeline,
            timeline: Timeline::default(),
            hl_worker: RenderWorker::new(),
            image_picker: terminal_image::picker(ui_config.inline_images),
            visible_images: Vec::new(),
            inline_images: ui_config.inline_images,
            image_generation: terminal_image::generation(),
            theme_generation: theme::generation(),
            highlight_segment: None,
            idle_splash: Splash::new(ui_config.splash_animation),
            accent: ColorTransition::new(theme::current().mode_build),
            expanded_tools: HashMap::new(),
            expanded_scopes: HashSet::new(),
            pointer: None,
            lua_clicks: HashMap::new(),
            live_bufs: HashMap::new(),
            watched_bufs: VecDeque::new(),
            tool_output_lines: ui_config.tool_output_lines,
            lua_event_handle,
            restore_event_tx: None,
            pending_restores: HashSet::new(),
            thinking_lines: ui_config.thinking_lines,
            live_thinking_expanded: false,
            clock_format: ui_config.clock_format,
            mermaid_theme: ui_config.mermaid_theme,
            rebake_requested: HashMap::new(),
            prompt_progress: None,
            session_id: None,
            task_id: None,
            live_start: 0,
            compact_tools: ui_config.compact_tools,
            compact_lines: ui_config.compact_lines,
            hovered_compact: None,
        }
    }

    pub fn set_restore_channel(&mut self, event_tx: Option<EventSender>) {
        self.restore_event_tx = event_tx;
    }

    pub(crate) fn set_chat(&mut self, session_id: MakiId, task_id: Option<Arc<str>>) {
        self.session_id = Some(SessionRef::from(session_id));
        self.task_id = task_id;
    }

    pub(crate) fn session_id(&self) -> Option<MakiId> {
        self.session_id.as_ref().map(SessionRef::id)
    }

    fn stamp_chat(&self, item: &mut maki_lua::RestoreItem) {
        item.session_id = self.session_id.clone();
        item.task_id = self.task_id.clone();
    }

    pub(crate) fn task_id(&self) -> Option<&Arc<str>> {
        self.task_id.as_ref()
    }

    /// The tail goes out now, because a loaded chat opens pinned to the bottom
    /// and the restore spinner waits for what is sent before it. A call takes
    /// at least a row, so a viewport's worth fills the screen. If the panel
    /// guessed its height short, the first frame sends the rest.
    pub(crate) fn request_restores(&mut self) {
        self.defer_restores();
        let tail: Vec<String> = self
            .tool_ids()
            .rev()
            .take(usize::from(self.viewport_height))
            .map(str::to_owned)
            .collect();
        for id in tail {
            self.pending_restores.remove(&id);
            self.send_restore(&id);
        }
    }

    pub(crate) fn defer_restores(&mut self) {
        self.pending_restores = self.tool_ids().map(str::to_owned).collect();
    }

    pub(crate) fn tool_ids(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.messages.iter().filter_map(|msg| match &msg.role {
            DisplayRole::Tool(role) => Some(role.id.as_str()),
            _ => None,
        })
    }

    fn send_restore(&self, tool_id: &str) {
        let (Some(tx), Some(mut item)) = (&self.restore_event_tx, self.lua_restore_item(tool_id))
        else {
            return;
        };
        item.reason = maki_lua::RestoreReason::Load;
        self.lua_event_handle.request_restore(item, tx.clone());
    }

    /// Hands back the index of the message, which [`Self::replace`] needs to
    /// correct it later.
    pub fn push(&mut self, msg: DisplayMessage) -> usize {
        match msg.role {
            DisplayRole::Tool(_) | DisplayRole::ToolGroup(_) => {
                self.in_progress.take();
            }
            DisplayRole::ScopeDivider(_) => {
                self.open_scope.take();
            }
            _ => {}
        }
        self.messages.push(msg);
        self.messages.len() - 1
    }

    /// Drops the whole segment cache, so keep it for one-off corrections and
    /// never for streaming. Marking the message stale is not enough: only the
    /// segments the viewport reaches get reflowed, so a fix above it would
    /// keep painting the old bubble.
    pub fn replace(&mut self, index: usize, msg: DisplayMessage) {
        let Some(slot) = self.messages.get_mut(index) else {
            return;
        };
        *slot = msg;
        self.in_progress.take();
        self.open_scope.take();
        self.cache.clear();
    }

    pub fn insert(&mut self, index: usize, msg: DisplayMessage) {
        self.in_progress.take();
        self.open_scope.take();
        self.messages.insert(index.min(self.messages.len()), msg);
        self.cache.clear();
    }

    pub fn load_messages(&mut self, msgs: Vec<DisplayMessage>) {
        self.in_progress.take();
        self.open_scope.take();
        self.messages = msgs;
        self.pending_reply = None;
        self.cache.clear();
        self.cache.discard_svgs();
        self.visible_images.clear();
        self.expanded_tools.clear();
        self.expanded_scopes.clear();
        self.pointer = None;
        self.timeline = Timeline::default();
        self.lua_clicks.clear();
        self.live_bufs.clear();
        self.watched_bufs.clear();
        self.rebake_requested.clear();
        self.pending_restores.clear();
        self.highlight_segment = None;
        self.live_thinking_expanded = false;
    }

    pub fn seal_open_group(&mut self) {
        if !self.compact_tools {
            return;
        }
        if let Some(DisplayMessage {
            role: DisplayRole::ToolGroup(g),
            ..
        }) = self.messages.last()
            && !g.sealed
            && g.entries.is_empty()
        {
            self.messages.pop();
            self.cache.clear();
            return;
        }
        if let Some(DisplayMessage {
            role: DisplayRole::ToolGroup(g),
            ..
        }) = self.messages.last_mut()
            && !g.sealed
        {
            self.in_progress.take();
            g.seal();
            g.waiting_since = None;
            if g.duration.is_none() {
                g.duration = g.started_at.map(|st| st.elapsed());
            }
            for entry in &mut g.entries {
                if let GroupEntry::Thinking(th) = entry {
                    th.active = false;
                    if th.duration.is_none() {
                        th.duration = th.started_at.map(|st| st.elapsed());
                    }
                }
            }
            let group_id = g.id.clone();
            self.rebuild_tool_segment(&group_id);
        }
    }

    pub fn ensure_active_group(&mut self) {
        if !self.compact_tools {
            return;
        }
        if let Some(DisplayMessage {
            role: DisplayRole::ToolGroup(g),
            ..
        }) = self.messages.last()
            && !g.sealed
        {
            return;
        }
        let gid = format!("compact-group-{}", self.messages.len());
        let group = ToolGroupRole {
            id: gid,
            sealed: false,
            entries: Vec::new(),
            started_at: Some(Instant::now()),
            duration: None,
            waiting_since: Some(Instant::now()),
            expanded: false,
        };
        self.messages.push(DisplayMessage::new(
            DisplayRole::ToolGroup(Box::new(group)),
            String::new(),
        ));
    }

    pub fn thinking_delta(&mut self, text: &str) {
        if self.compact_tools {
            self.flush_streaming_text();
            let mut group_id = None;
            if let Some(DisplayMessage {
                role: DisplayRole::ToolGroup(g),
                ..
            }) = self.messages.last_mut()
                && !g.sealed
            {
                group_id = Some(g.id.clone());
                let wait_start = g.waiting_since.take();
                if let Some(GroupEntry::Thinking(th)) = g.entries.last_mut() {
                    if th.active {
                        th.text.push_str(text);
                        th.tokens = th.text.len().div_ceil(4);
                    } else {
                        let start_time = wait_start
                            .or_else(|| (g.entries.len() <= 1).then_some(g.started_at).flatten())
                            .unwrap_or_else(Instant::now);
                        self.in_progress.take();
                        g.entries.push(GroupEntry::Thinking(GroupThinkingEntry {
                            id: g.entries.len(),
                            text: text.to_string(),
                            tokens: text.len().div_ceil(4),
                            active: true,
                            started_at: Some(start_time),
                            duration: None,
                        }));
                    }
                } else {
                    self.in_progress.take();
                    let start_time = wait_start.or(g.started_at).unwrap_or_else(Instant::now);
                    g.entries.push(GroupEntry::Thinking(GroupThinkingEntry {
                        id: g.entries.len(),
                        text: text.to_string(),
                        tokens: text.len().div_ceil(4),
                        active: true,
                        started_at: Some(start_time),
                        duration: None,
                    }));
                }
            }

            if let Some(gid) = group_id {
                self.rebuild_tool_segment(&gid);
            } else {
                let gid = format!("compact-group-{}", self.messages.len());
                let group = ToolGroupRole {
                    id: gid,
                    sealed: false,
                    entries: vec![GroupEntry::Thinking(GroupThinkingEntry {
                        id: 0,
                        text: text.to_string(),
                        tokens: text.len().div_ceil(4),
                        active: true,
                        started_at: Some(Instant::now()),
                        duration: None,
                    })],
                    started_at: Some(Instant::now()),
                    duration: None,
                    waiting_since: None,
                    expanded: false,
                };
                self.push(DisplayMessage::new(
                    DisplayRole::ToolGroup(Box::new(group)),
                    String::new(),
                ));
            }
            return;
        }
        self.streaming_thinking.push(text);
    }

    pub fn text_delta(&mut self, text: &str) {
        if self.compact_tools && !text.trim().is_empty() {
            self.seal_open_group();
        }
        self.flush_thinking();
        self.streaming_text.push(text);
    }

    pub fn tool_pending(&mut self, id: String, name: &str) {
        self.in_progress.take();
        if is_scope_tool(name) {
            self.flush_streaming_text();
            self.seal_open_group();
            let role = DisplayRole::Tool(Box::new(ToolRole {
                id,
                status: ToolStatus::InProgress,
                name: Arc::from(name),
            }));
            let mut msg = DisplayMessage::new(role, String::new());
            msg.timestamp = Some(format_timestamp_now(self.clock_format));
            self.messages.push(msg);
            return;
        }
        if self.compact_tools {
            self.flush_streaming_text();
            if let Some(DisplayMessage {
                role: DisplayRole::ToolGroup(g),
                ..
            }) = self.messages.last_mut()
                && !g.sealed
            {
                let wait_start = g.waiting_since.take();
                if let Some(GroupEntry::Thinking(th)) = g.entries.last_mut() {
                    th.active = false;
                    if th.duration.is_none() {
                        th.duration = th.started_at.map(|st| st.elapsed());
                    }
                }
                let entries_count = g.entries.len();
                let g_started = g.started_at;
                if let Some(entry) = g.entries.iter_mut().find_map(|e| match e {
                    GroupEntry::Tool(t) if t.id == id => Some(t),
                    _ => None,
                }) {
                    entry.name = Arc::from(name);
                    entry.receiving_args = true;
                    if entry.started_at.is_none() {
                        let start_time = wait_start
                            .or_else(|| (entries_count <= 1).then_some(g_started).flatten())
                            .unwrap_or_else(Instant::now);
                        entry.started_at = Some(start_time);
                    }
                } else {
                    let start_time = wait_start
                        .or_else(|| g.entries.is_empty().then_some(g.started_at).flatten())
                        .unwrap_or_else(Instant::now);
                    g.entries.push(GroupEntry::Tool(Box::new(GroupToolEntry {
                        id: id.clone(),
                        name: Arc::from(name),
                        summary: String::new(),
                        raw_input: None,
                        children: Vec::new(),
                        count: 1,
                        status: ToolStatus::InProgress,
                        receiving_args: true,
                        started_at: Some(start_time),
                        duration: None,
                        detail: None,
                    })));
                }
                let gid = g.id.clone();
                self.rebuild_tool_segment(&gid);
                return;
            }

            let gid = format!("compact-group-{}", self.messages.len());
            let group = ToolGroupRole {
                id: gid,
                sealed: false,
                entries: vec![GroupEntry::Tool(Box::new(GroupToolEntry {
                    id,
                    name: Arc::from(name),
                    summary: String::new(),
                    raw_input: None,
                    children: Vec::new(),
                    count: 1,
                    status: ToolStatus::InProgress,
                    receiving_args: true,
                    started_at: Some(Instant::now()),
                    duration: None,
                    detail: None,
                }))],
                started_at: Some(Instant::now()),
                duration: None,
                waiting_since: None,
                expanded: false,
            };
            self.messages.push(DisplayMessage::new(
                DisplayRole::ToolGroup(Box::new(group)),
                String::new(),
            ));
            return;
        }
        self.flush();
        let role = DisplayRole::Tool(Box::new(ToolRole {
            id,
            status: ToolStatus::InProgress,
            name: Arc::from(name),
        }));
        let mut msg = DisplayMessage::new(role, String::new());
        msg.timestamp = Some(format_timestamp_now(self.clock_format));
        self.messages.push(msg);
    }

    pub fn tool_start(&mut self, event: ToolStartEvent) {
        self.in_progress.take();
        if is_scope_tool(&event.tool) {
            if let Some(msg) = self.find_tool_msg_mut(&event.id) {
                if let DisplayRole::Tool(t) = &mut msg.role {
                    t.name = Arc::clone(&event.tool);
                }
                msg.text = event.summary;
                msg.tool_input = event.input.map(Arc::new);
                msg.tool_raw_input = event.raw_input.map(Arc::new);
                msg.tool_output = event.output.map(Arc::new);
                msg.annotation = event.annotation;
                msg.render_header = event.render_header;
                self.rebuild_tool_segment(&event.id);
                return;
            }
            self.flush();
            self.seal_open_group();
            let mut msg = DisplayMessage::new(
                DisplayRole::Tool(Box::new(ToolRole {
                    id: event.id,
                    status: ToolStatus::InProgress,
                    name: Arc::clone(&event.tool),
                })),
                event.summary,
            );
            msg.tool_input = event.input.map(Arc::new);
            msg.tool_raw_input = event.raw_input.map(Arc::new);
            msg.tool_output = event.output.map(Arc::new);
            msg.annotation = event.annotation;
            msg.render_header = event.render_header;
            msg.timestamp = Some(format_timestamp_now(self.clock_format));
            self.messages.push(msg);
            return;
        }
        if self.compact_tools {
            if tool_group::is_background_bash(&event.tool, event.raw_input.as_ref()) {
                let mut removed_from_group = None;
                for msg in self.messages.iter_mut().rev() {
                    if let DisplayRole::ToolGroup(g) = &mut msg.role
                        && let Some(pos) = g.entries.iter().position(|e| match e {
                            GroupEntry::Tool(t) => t.id == event.id,
                            _ => false,
                        })
                    {
                        g.entries.remove(pos);
                        removed_from_group = Some(g.id.clone());
                        break;
                    }
                }

                if let Some(DisplayMessage {
                    role: DisplayRole::ToolGroup(g),
                    ..
                }) = self.messages.last()
                    && !g.sealed
                    && g.entries.is_empty()
                {
                    self.messages.pop();
                    self.cache.clear();
                } else if let Some(DisplayMessage {
                    role: DisplayRole::ToolGroup(g),
                    ..
                }) = self.messages.last_mut()
                    && !g.sealed
                {
                    if let Some(GroupEntry::Thinking(th)) = g.entries.last_mut()
                        && th.active
                    {
                        th.active = false;
                        if th.duration.is_none() {
                            th.duration = th.started_at.map(|st| st.elapsed());
                        }
                    }
                    g.seal();
                    let gid = g.id.clone();
                    self.rebuild_tool_segment(&gid);
                } else if let Some(gid) = removed_from_group {
                    self.rebuild_tool_segment(&gid);
                }

                if let Some(msg) = self.find_tool_msg_mut(&event.id) {
                    if let DisplayRole::Tool(t) = &mut msg.role {
                        t.name = Arc::clone(&event.tool);
                    }
                    msg.text = event.summary;
                    msg.tool_input = event.input.map(Arc::new);
                    msg.tool_raw_input = event.raw_input.map(Arc::new);
                    msg.tool_output = event.output.map(Arc::new);
                    msg.annotation = event.annotation;
                    msg.render_header = event.render_header;
                    self.rebuild_tool_segment(&event.id);
                    return;
                }
                self.flush();
                let mut msg = DisplayMessage::new(
                    DisplayRole::Tool(Box::new(ToolRole {
                        id: event.id,
                        status: ToolStatus::InProgress,
                        name: Arc::clone(&event.tool),
                    })),
                    event.summary,
                );
                msg.tool_input = event.input.map(Arc::new);
                msg.tool_raw_input = event.raw_input.map(Arc::new);
                msg.tool_output = event.output.map(Arc::new);
                msg.annotation = event.annotation;
                msg.render_header = event.render_header;
                msg.timestamp = Some(format_timestamp_now(self.clock_format));
                self.messages.push(msg);
                return;
            }

            let summary = tool_group::format_compact_summary(
                &event.tool,
                event.raw_input.as_ref(),
                &event.summary,
            );
            // The script's line count only arrives with the header snapshot;
            // until then the compact row keeps the full summary, count and all.
            let summary = if event.tool.as_ref() == tool_group::CODE_EXECUTION_TOOL {
                event.summary.clone()
            } else {
                summary
            };
            let mut found_group = None;
            for msg in self.messages.iter_mut().rev() {
                if let DisplayRole::ToolGroup(g) = &mut msg.role {
                    let entries_count = g.entries.len();
                    let g_started = g.started_at;
                    if let Some(entry) = g.entries.iter_mut().find_map(|e| match e {
                        GroupEntry::Tool(t) if t.id == event.id => Some(t),
                        _ => None,
                    }) {
                        entry.name = Arc::clone(&event.tool);
                        entry.summary = summary.clone();
                        entry.raw_input = event.raw_input.clone();
                        entry.receiving_args = false;
                        let detail = entry
                            .detail
                            .get_or_insert_with(|| CompactDetail::from_start(&event));
                        detail.partial_args = String::new();
                        detail.input = event.input.clone();
                        detail.raw_input = event.raw_input.clone();
                        detail.annotation = event.annotation.clone();
                        detail.render_header = event.render_header.clone();
                        if let Some(output) = &event.output {
                            detail.output = Some(Arc::new(output.clone()));
                        }
                        if entry.started_at.is_none() {
                            let wait_start = g.waiting_since.take();
                            let start_time = wait_start
                                .or_else(|| (entries_count <= 1).then_some(g_started).flatten())
                                .unwrap_or_else(Instant::now);
                            entry.started_at = Some(start_time);
                        }
                        found_group = Some(g.id.clone());
                    }
                    if found_group.is_some() {
                        g.waiting_since = None;
                        break;
                    }
                }
            }
            if let Some(gid) = found_group {
                self.rebuild_tool_segment(&gid);
                return;
            }

            self.flush_streaming_text();

            if let Some(DisplayMessage {
                role: DisplayRole::ToolGroup(g),
                ..
            }) = self.messages.last_mut()
                && !g.sealed
            {
                let wait_start = g.waiting_since.take();
                if let Some(GroupEntry::Thinking(th)) = g.entries.last_mut() {
                    th.active = false;
                    if th.duration.is_none() {
                        th.duration = th.started_at.map(|st| st.elapsed());
                    }
                }
                let start_time = wait_start
                    .or_else(|| g.entries.is_empty().then_some(g.started_at).flatten())
                    .unwrap_or_else(Instant::now);
                g.entries.push(GroupEntry::Tool(Box::new(GroupToolEntry {
                    id: event.id.clone(),
                    name: Arc::clone(&event.tool),
                    summary: summary.clone(),
                    raw_input: event.raw_input.clone(),
                    children: Vec::new(),
                    count: 1,
                    status: ToolStatus::InProgress,
                    receiving_args: false,
                    started_at: Some(start_time),
                    duration: None,
                    detail: Some(CompactDetail::from_start(&event)),
                })));
                let gid = g.id.clone();
                self.rebuild_tool_segment(&gid);
                return;
            }

            let gid = format!("compact-group-{}", self.messages.len());
            let group = ToolGroupRole {
                id: gid,
                sealed: false,
                entries: vec![GroupEntry::Tool(Box::new(GroupToolEntry {
                    id: event.id.clone(),
                    name: Arc::clone(&event.tool),
                    summary,
                    raw_input: event.raw_input.clone(),
                    children: Vec::new(),
                    count: 1,
                    status: ToolStatus::InProgress,
                    receiving_args: false,
                    started_at: Some(Instant::now()),
                    duration: None,
                    detail: Some(CompactDetail::from_start(&event)),
                }))],
                started_at: Some(Instant::now()),
                duration: None,
                waiting_since: None,
                expanded: false,
            };
            self.messages.push(DisplayMessage::new(
                DisplayRole::ToolGroup(Box::new(group)),
                String::new(),
            ));
            return;
        }
        if let Some(msg) = self.find_tool_msg_mut(&event.id) {
            if let DisplayRole::Tool(t) = &mut msg.role {
                t.name = Arc::clone(&event.tool);
            }
            msg.text = event.summary;
            msg.tool_input = event.input.map(Arc::new);
            msg.tool_raw_input = event.raw_input.map(Arc::new);
            msg.tool_output = event.output.map(Arc::new);
            msg.annotation = event.annotation;
            msg.render_header = event.render_header;
            self.rebuild_tool_segment(&event.id);
            return;
        }
        self.flush();
        let mut msg = DisplayMessage::new(
            DisplayRole::Tool(Box::new(ToolRole {
                id: event.id,
                status: ToolStatus::InProgress,
                name: Arc::clone(&event.tool),
            })),
            event.summary,
        );
        msg.tool_input = event.input.map(Arc::new);
        msg.tool_raw_input = event.raw_input.map(Arc::new);
        msg.tool_output = event.output.map(Arc::new);
        msg.annotation = event.annotation;
        msg.render_header = event.render_header;
        msg.timestamp = Some(format_timestamp_now(self.clock_format));
        self.messages.push(msg);
    }

    fn compact_tool_mut(&mut self, tool_id: &str) -> Option<&mut GroupToolEntry> {
        if !self.compact_tools {
            return None;
        }
        self.messages.iter_mut().rev().find_map(|msg| {
            let DisplayRole::ToolGroup(group) = &mut msg.role else {
                return None;
            };
            group.entries.iter_mut().find_map(|entry| match entry {
                GroupEntry::Tool(tool) if tool.id == tool_id => Some(tool.as_mut()),
                _ => None,
            })
        })
    }

    pub fn tool_args_delta(&mut self, tool_id: &str, text: &str) {
        if let Some(tool) = self.compact_tool_mut(tool_id)
            && tool.receiving_args
        {
            tool.detail
                .get_or_insert_default()
                .partial_args
                .push_str(text);
        }
    }

    pub fn tool_output(&mut self, tool_id: &str, content: &str) {
        if let Some(tool) = self.compact_tool_mut(tool_id) {
            tool.detail.get_or_insert_default().live_output = Some(content.to_owned());
            return;
        }
        let Some(msg) = self
            .messages
            .iter_mut()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
        else {
            return;
        };
        let tool_name = msg.role.tool_name().unwrap_or("");
        truncate_to_header(&mut msg.text);
        let truncated = truncate_output(content, self.tool_output_lines.get(tool_name));
        msg.truncated_lines = truncated.skipped;
        msg.text.push('\n');
        msg.text.push_str(&truncated.kept);
        msg.live_output = Some(content.to_owned());
        self.rebuild_tool_segment(tool_id);
    }

    pub fn tool_done(&mut self, event: ToolDoneEvent) {
        self.tool_done_with_scope_stats(event, None);
    }

    pub fn tool_done_with_scope_stats(
        &mut self,
        event: ToolDoneEvent,
        scope_stats: Option<String>,
    ) {
        self.in_progress.take();
        if is_scope_tool(&event.tool)
            && !event.is_error
            && self.handle_scope_tool_done(&event, scope_stats)
        {
            return;
        }
        if self.compact_tools {
            if event.backgrounded && event.tool.as_ref() == BASH_TOOL_NAME {
                let mut removed = false;
                for msg in self.messages.iter_mut().rev() {
                    if let DisplayRole::ToolGroup(g) = &mut msg.role
                        && let Some(pos) = g.entries.iter().position(|e| match e {
                            GroupEntry::Tool(t) => t.id == event.id,
                            _ => false,
                        })
                    {
                        g.entries.remove(pos);
                        let gid = g.id.clone();
                        if g.entries.is_empty() {
                            removed = true;
                        } else {
                            g.seal();
                            self.rebuild_tool_segment(&gid);
                        }
                        break;
                    }
                }
                if removed
                    && let Some(DisplayMessage {
                        role: DisplayRole::ToolGroup(g),
                        ..
                    }) = self.messages.last()
                    && !g.sealed
                    && g.entries.is_empty()
                {
                    self.messages.pop();
                    self.cache.clear();
                }
                if self.find_tool_msg(&event.id).is_none() {
                    let mut msg = DisplayMessage::new(
                        DisplayRole::Tool(Box::new(ToolRole {
                            id: event.id.clone(),
                            status: ToolStatus::InProgress,
                            name: Arc::clone(&event.tool),
                        })),
                        String::new(),
                    );
                    msg.timestamp = Some(format_timestamp_now(self.clock_format));
                    self.messages.push(msg);
                }
            } else {
                let mut found_group = None;
                for msg in self.messages.iter_mut().rev() {
                    if let DisplayRole::ToolGroup(g) = &mut msg.role
                        && let Some(entry) = g.entries.iter_mut().find_map(|e| match e {
                            GroupEntry::Tool(t) if t.id == event.id => Some(t),
                            _ => None,
                        })
                    {
                        entry.status = if event.is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Success
                        };
                        entry.receiving_args = false;
                        let detail = entry.detail.get_or_insert_with(CompactDetail::default);
                        detail.partial_args = String::new();
                        detail.output = Some(Arc::clone(&event.output));
                        detail.live_output = None;
                        if let Some(input) = entry.raw_input.as_ref()
                            && let Some(summary) =
                                tool_group::media_summary(&entry.name, input, Some(&event.output))
                        {
                            entry.summary = summary;
                            detail.render_header = None;
                        }
                        if let Some(note) = event
                            .annotation
                            .as_deref()
                            .map(str::to_owned)
                            .or_else(|| event.output.annotation())
                        {
                            append_annotation(&mut detail.annotation, &note);
                        }
                        if entry.name.as_ref() == tool_group::QUESTION_TOOL && !event.is_error {
                            entry.children = tool_group::question_children(
                                entry.raw_input.as_ref(),
                                Some(&event.output),
                            );
                        }
                        if entry.name.as_ref() == tool_group::CODE_EXECUTION_TOOL {
                            let children = tool_group::code_execution_children(Some(&event.output));
                            if !children.is_empty() {
                                entry.summary = tool_group::update_code_execution_compact_summary(
                                    &entry.summary,
                                    children.iter().map(|child| child.count).sum(),
                                );
                                entry.children = children;
                            }
                        }
                        let dur = event
                            .call
                            .as_ref()
                            .map(|c| {
                                c.duration
                                    .max(entry.started_at.map_or(Duration::ZERO, |st| st.elapsed()))
                            })
                            .or_else(|| entry.started_at.map(|st| st.elapsed()));
                        entry.duration = dur;
                        let all_done = g.entries.iter().all(|e| match e {
                            GroupEntry::Tool(t) => t.status != ToolStatus::InProgress,
                            GroupEntry::Thinking(th) => !th.active,
                        });
                        if all_done {
                            g.waiting_since = Some(Instant::now());
                        }
                        found_group = Some(g.id.clone());
                        break;
                    }
                }
                if let Some(gid) = found_group {
                    self.sync_buf(&event.id);
                    self.rebuild_tool_segment(&gid);
                    return;
                }
            }
        }
        if let Some(msg) = self.find_tool_msg_mut(&event.id) {
            if let DisplayRole::Tool(t) = &mut msg.role {
                t.status = if event.is_error {
                    ToolStatus::Error
                } else {
                    ToolStatus::Success
                };
            }
            msg.movable = false;
            if event.backgrounded && msg.background.is_none() {
                msg.background = Some(BackgroundBadge::moved(&event));
            }
        }
        let had_buf = self.sync_buf(&event.id);
        let max_output_lines = self.tool_output_lines.get(&event.tool);
        let Some(msg) = self.find_tool_msg_mut(&event.id) else {
            return;
        };
        if let Some(input) = msg.tool_raw_input.as_deref()
            && let Some(summary) =
                tool_group::media_summary(&event.tool, input, Some(&event.output))
        {
            msg.text = summary;
            msg.render_header = None;
        } else {
            truncate_to_header(&mut msg.text);
        }
        let done_annotation = event
            .annotation
            .as_deref()
            .map(str::to_owned)
            .or_else(|| event.output.annotation());
        if let Some(suffix) = &done_annotation {
            append_annotation(&mut msg.annotation, suffix);
        }

        match event.output.as_ref() {
            ToolOutput::Plain(text) | ToolOutput::Markdown(text) | ToolOutput::ReadDir(text)
                if msg.render_snapshot.is_none() =>
            {
                if had_buf && !event.backgrounded {
                    // The plugin streamed a body buf but no snapshot ever
                    // landed: this is the raw llm_output glitch users report.
                    warn!(
                        tool_id = %event.id,
                        tool = %event.tool,
                        is_error = event.is_error,
                        "live buf had no snapshot at tool_done; falling back to llm_output"
                    );
                }
                let tr = truncate_output(&text.text, max_output_lines);
                msg.truncated_lines = tr.skipped;
                if !tr.kept.is_empty() {
                    msg.text = format!("{}\n{}", msg.text, tr.kept);
                }
            }
            ToolOutput::GrepResult { entries } if entries.is_empty() => {
                msg.text = format!("{}\n{NO_FILES_FOUND}", msg.text);
            }
            _ => {}
        }
        let has_instructions = event
            .output
            .instructions()
            .is_some_and(|blocks| !blocks.is_empty());
        msg.tool_output = Some(event.output);
        msg.live_output = None;
        self.rebuild_tool_segment(&event.id);
        if has_instructions
            && let Some(idx) = self
                .cache
                .find_by_tool_id(&segment::instruction_id(&event.id))
            && let Some(msg_idx) = self.cache.instruction_owner(idx)
        {
            self.rebuild_instructions(idx, msg_idx);
        }
    }

    /// Ends a row that no `ToolDone` will reach.
    pub fn settle_tool(&mut self, tool_id: &str, status: ToolStatus) {
        self.in_progress.take();
        self.update_tool(tool_id, |msg| {
            if let DisplayRole::Tool(tool) = &mut msg.role {
                tool.status = status;
            }
        });
        self.sync_buf(tool_id);
    }

    /// A plugin's own item: it starts running, and its title may track
    /// progress while it runs. It is not a tool call, so a turn settling or
    /// an Esc leaves it alone.
    pub fn plugin_item_start(&mut self, item: &ChatItem) {
        if let Some(index) = self.plugin_item_index(&item.id) {
            let Some(msg) = self.messages.get_mut(index) else {
                return;
            };
            if let DisplayRole::PluginItem(role) = &mut msg.role {
                role.status = ChatItemStatus::Running;
                role.name = Arc::clone(&item.label);
            }
            msg.text = item.title.clone();
            self.reflow_msg_segment(index);
            return;
        }
        self.flush();
        let msg = DisplayMessage::new(
            DisplayRole::PluginItem(Box::new(PluginItemRole {
                id: item.id.to_string(),
                status: ChatItemStatus::Running,
                name: Arc::clone(&item.label),
            })),
            item.title.clone(),
        );
        self.messages.push(msg);
    }

    /// Closes a plugin's item. A terminal call for an id the transcript
    /// never showed creates the item already closed, so a job that finished
    /// before its running call reached the screen still gets a row.
    pub fn plugin_item_finish(&mut self, item: &ChatItem) {
        if self.plugin_item_index(&item.id).is_none() {
            self.flush();
            let msg = DisplayMessage::new(
                DisplayRole::PluginItem(Box::new(PluginItemRole {
                    id: item.id.to_string(),
                    status: item.status,
                    name: Arc::clone(&item.label),
                })),
                item.detail.clone().unwrap_or_else(|| item.title.clone()),
            );
            self.messages.push(msg);
            return;
        }
        let index = self
            .plugin_item_index(&item.id)
            .expect("the item was found");
        let Some(msg) = self.messages.get_mut(index) else {
            return;
        };
        if let DisplayRole::PluginItem(role) = &mut msg.role {
            role.status = item.status;
            role.name = Arc::clone(&item.label);
        }
        msg.text = item.detail.clone().unwrap_or_else(|| item.title.clone());
        self.reflow_msg_segment(index);
    }

    fn plugin_item_index(&self, id: &str) -> Option<usize> {
        self.messages
            .iter()
            .rposition(|m| matches!(&m.role, DisplayRole::PluginItem(item) if item.id == id))
    }

    /// Draws a message that changed in place again, so its row shows the new
    /// text. A message the transcript has not drawn yet needs no redraw: the
    /// next draw builds it from the message.
    fn reflow_msg_segment(&mut self, msg_index: usize) {
        if let Some(seg_idx) = self.cache.find_by_msg_index(msg_index) {
            self.reflow_text_segment(seg_idx, self.viewport_width);
        }
    }

    pub fn set_tool_movable(&mut self, tool_id: &str, movable: bool) {
        self.update_tool(tool_id, |msg| msg.movable = movable);
    }

    pub fn set_tool_background(&mut self, tool_id: &str, badge: BackgroundBadge) {
        self.update_tool(tool_id, |msg| msg.background = Some(badge));
        self.sync_buf(tool_id);
    }

    pub fn set_background_outcome(&mut self, tool_id: &str, outcome: BackgroundOutcome) {
        self.update_tool(tool_id, |msg| {
            if let Some(badge) = &mut msg.background {
                badge.outcome = Some(outcome);
            }
        });
        self.sync_buf(tool_id);
    }

    pub fn has_background_badge(&self, tool_id: &str) -> bool {
        self.find_tool_msg(tool_id)
            .is_some_and(|m| m.background.is_some())
    }

    pub fn background_badges(&self) -> Vec<BackgroundBadge> {
        self.messages
            .iter()
            .filter_map(|m| m.background.clone())
            .collect()
    }

    /// A copy of the tool's row, for a task tab that shows the same call.
    pub fn tool_message(&self, tool_id: &str) -> Option<DisplayMessage> {
        self.find_tool_msg(tool_id).cloned()
    }

    pub fn tool_name(&self, tool_id: &str) -> Option<Arc<str>> {
        match &self.find_tool_msg(tool_id)?.role {
            DisplayRole::Tool(tool) => Some(Arc::clone(&tool.name)),
            _ => None,
        }
    }

    /// The buf a running tool streams into, live or still watched.
    pub fn live_buf(&self, tool_id: &str) -> Option<Arc<SharedBuf>> {
        self.live_bufs
            .get(tool_id)
            .or_else(|| {
                self.watched_bufs
                    .iter()
                    .find_map(|(id, watch)| (id == tool_id).then_some(watch))
            })
            .map(|watch| Arc::clone(watch.buf()))
    }

    pub fn update_tool_summary(&mut self, tool_id: &str, summary: &str) {
        self.update_tool(tool_id, |msg| msg.text = summary.to_owned());
    }

    pub fn annotate_tool(&mut self, tool_id: &str, note: &str) {
        self.update_tool(tool_id, |msg| append_annotation(&mut msg.annotation, note));
    }

    pub fn has_tool(&self, tool_id: &str) -> bool {
        self.find_tool_msg(tool_id).is_some()
    }

    pub fn tool_snapshot(
        &mut self,
        tool_id: &str,
        snapshot: BufferSnapshot,
        theme_gen: Option<u64>,
    ) {
        self.store_snapshot(tool_id, snapshot, false, theme_gen);
    }

    pub fn tool_header_snapshot(
        &mut self,
        tool_id: &str,
        snapshot: BufferSnapshot,
        theme_gen: Option<u64>,
    ) {
        self.store_snapshot(tool_id, snapshot, true, theme_gen);
    }

    /// A subagent stamps its own cumulative usage on the task header, and that
    /// header is usually the last tool of the turn, so an existing stamp wins.
    pub fn set_turn_usage_on_last_tool(&mut self, usage: String) {
        let last_tool = self.messages.iter().rev().find_map(|msg| match &msg.role {
            DisplayRole::Tool(tool) => Some((tool.id.clone(), msg.turn_usage.is_none())),
            _ => None,
        });
        if let Some((id, unstamped)) = last_tool
            && unstamped
        {
            self.set_tool_turn_usage(&id, usage);
        }
    }

    pub fn set_tool_turn_usage(&mut self, tool_id: &str, usage: String) {
        self.update_tool(tool_id, |msg| msg.turn_usage = Some(usage));
    }

    fn rebuild_instructions(&mut self, seg_idx: usize, msg_idx: usize) {
        let Some(blocks) = self.messages[msg_idx]
            .tool_output
            .as_deref()
            .and_then(ToolOutput::instructions)
            .filter(|b| !b.is_empty())
        else {
            return;
        };
        let seg = &self.cache.segments()[seg_idx];
        let expanded = seg
            .tool_id
            .as_ref()
            .and_then(|id| self.expanded_tools.get(id))
            .is_some_and(|exp| exp.output);
        let tl = build_instructions_lines(
            blocks,
            body_width(seg.inner_width(self.viewport_width)),
            expanded,
        );
        self.cache
            .update_tool(seg_idx, tl, &self.hl_worker)
            .msg_index = Some(msg_idx);
        let Some(spacer) = self.cache.get_mut(seg_idx - 1) else {
            return;
        };
        if spacer.lines().is_empty() {
            spacer.set_lines(vec![Line::default()]);
        }
    }

    fn update_tool(&mut self, tool_id: &str, update_msg: impl FnOnce(&mut DisplayMessage)) {
        let Some(msg) = self.find_tool_msg_mut(tool_id) else {
            return;
        };
        update_msg(msg);
        self.rebuild_tool_segment(tool_id);
    }

    pub fn stream_reset(&mut self) {
        self.streaming_thinking.clear();
        self.streaming_text.clear();
        self.live_thinking_expanded = false;
        self.cancel_in_progress();
    }

    pub fn fail_in_progress_with_message(&mut self, message: String) {
        self.fail_in_progress_except(message, &HashSet::new());
    }

    pub fn fail_in_progress_except(&mut self, message: String, excluded: &HashSet<String>) {
        let mut ids = Vec::new();
        let mut collect = |id: &String, name: &Arc<str>, status| {
            if status == ToolStatus::InProgress && !excluded.contains(id) {
                ids.push((id.clone(), Arc::clone(name)));
            }
        };
        for msg in &self.messages {
            match &msg.role {
                DisplayRole::Tool(t) => collect(&t.id, &t.name, t.status),
                DisplayRole::ToolGroup(g) => {
                    for entry in &g.entries {
                        if let GroupEntry::Tool(t) = entry {
                            collect(&t.id, &t.name, t.status);
                        }
                    }
                }
                _ => {}
            }
        }
        for (id, tool) in ids {
            self.tool_done(ToolDoneEvent {
                call: None,
                id,
                tool,
                output: Arc::new(ToolOutput::Plain(message.clone().into())),
                is_error: true,
                annotation: None,
                written_path: None,
                backgrounded: false,
            });
        }
    }

    pub fn cancel_in_progress(&mut self) {
        self.pending_reply = None;
        self.in_progress.take();
        let affected_ids: Vec<String> = self
            .messages
            .iter_mut()
            .filter_map(|msg| {
                if let DisplayRole::Tool(t) = &mut msg.role
                    && t.status == ToolStatus::InProgress
                {
                    t.status = ToolStatus::Error;
                    Some(t.id.clone())
                } else {
                    None
                }
            })
            .collect();

        for id in &affected_ids {
            // The stale-run_id filter drops these tools' ToolDone events,
            // so their bufs settle here.
            self.sync_buf(id);
            self.rebuild_tool_segment(id);
        }

        if self.compact_tools {
            if let Some(DisplayMessage {
                role: DisplayRole::ToolGroup(g),
                ..
            }) = self.messages.last()
                && !g.sealed
                && g.entries.is_empty()
            {
                self.messages.pop();
                self.cache.clear();
            }
            let mut affected_groups = Vec::new();
            let mut cancelled_tools = Vec::new();
            for msg in &mut self.messages {
                if let DisplayRole::ToolGroup(g) = &mut msg.role {
                    let mut changed = false;
                    for entry in &mut g.entries {
                        match entry {
                            GroupEntry::Tool(t) if t.status == ToolStatus::InProgress => {
                                t.status = ToolStatus::Error;
                                t.receiving_args = false;
                                if let Some(detail) = &mut t.detail {
                                    detail.partial_args = String::new();
                                }
                                t.duration = t.started_at.map(|start| start.elapsed());
                                for child in &mut t.children {
                                    if child.status == ToolStatus::InProgress {
                                        child.status = ToolStatus::Error;
                                        child.duration = child.duration.or_else(|| {
                                            child.started_at.map(|start| start.elapsed())
                                        });
                                    }
                                }
                                cancelled_tools.push(t.id.clone());
                                changed = true;
                            }
                            GroupEntry::Thinking(th) if th.active => {
                                th.active = false;
                                if th.duration.is_none() {
                                    th.duration = th.started_at.map(|st| st.elapsed());
                                }
                                changed = true;
                            }
                            _ => {}
                        }
                    }
                    if !g.sealed {
                        g.seal();
                        g.waiting_since = None;
                        if g.duration.is_none() {
                            g.duration = g.started_at.map(|st| st.elapsed());
                        }
                        changed = true;
                    }
                    if changed {
                        affected_groups.push(g.id.clone());
                    }
                }
            }
            for id in cancelled_tools {
                self.sync_buf(&id);
            }
            for gid in affected_groups {
                self.rebuild_tool_segment(&gid);
            }
        }
    }

    pub fn in_progress_count(&self) -> usize {
        *self.in_progress.get_or_init(|| {
            self.messages
                .iter()
                .map(|m| match &m.role {
                    DisplayRole::Tool(t) if t.status == ToolStatus::InProgress => 1,
                    DisplayRole::ToolGroup(g) => g
                        .entries
                        .iter()
                        .filter(|e| match e {
                            GroupEntry::Tool(t) => t.status == ToolStatus::InProgress,
                            GroupEntry::Thinking(th) => th.active,
                        })
                        .count(),
                    _ => 0,
                })
                .sum()
        })
    }

    pub fn current_turn_thinking_ms(&self) -> Option<u64> {
        let mut sum_ms = 0u64;
        let mut has_thinking = false;
        for msg in self.messages.iter().rev() {
            if matches!(msg.role, DisplayRole::Notice | DisplayRole::ReplyStats) {
                break;
            }
            if let DisplayRole::ToolGroup(g) = &msg.role {
                collect_group_thinking_ms(g, &mut has_thinking, &mut sum_ms);
            }
        }
        if has_thinking { Some(sum_ms) } else { None }
    }

    pub fn open_scope_thinking_ms(&self) -> Option<u64> {
        let start_idx = self.messages.iter().rposition(|m| {
            matches!(
                &m.role,
                DisplayRole::ScopeDivider(div)
                    if matches!(div.kind, ScopeDividerKind::Start { closed: false, .. })
            )
        })?;
        let mut sum_ms = 0u64;
        let mut has_thinking = false;
        for msg in &self.messages[start_idx + 1..] {
            if let DisplayRole::ToolGroup(g) = &msg.role {
                collect_group_thinking_ms(g, &mut has_thinking, &mut sum_ms);
            }
        }
        if has_thinking { Some(sum_ms) } else { None }
    }

    #[cfg(test)]
    pub fn toggle_expansion(&mut self, tool_id: &str) -> bool {
        let Some(seg) = self
            .cache
            .segments()
            .iter()
            .find(|s| s.tool_id.as_deref() == Some(tool_id))
        else {
            return false;
        };
        let exp = self
            .expanded_tools
            .get(tool_id)
            .copied()
            .unwrap_or_default();
        if !seg.truncation.any() && !exp.any() {
            return false;
        }
        let tool_id = tool_id.to_owned();
        let entry = self.expanded_tools.entry(tool_id.clone()).or_default();
        entry.script = !entry.script;
        entry.output = !entry.output;
        self.rebuild_tool_segment(&tool_id);
        true
    }

    #[cfg(test)]
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn messages(&self) -> &[DisplayMessage] {
        &self.messages
    }

    #[cfg(test)]
    pub fn message_at(&self, index: usize) -> Option<&DisplayMessage> {
        self.messages.get(index)
    }

    pub fn has_user_message(&self) -> bool {
        !self.cache.user_segments.is_empty()
            || self.messages[self.cache.msg_count()..]
                .iter()
                .any(|m| m.role == DisplayRole::User)
    }

    pub fn last_message_text(&self) -> &str {
        self.messages.last().map(|m| m.text.as_str()).unwrap_or("")
    }

    #[cfg(test)]
    pub fn last_message_is_plan(&self) -> bool {
        self.messages.last().is_some_and(|m| m.plan_path.is_some())
    }

    pub fn last_message_role(&self) -> Option<&DisplayRole> {
        self.messages.last().map(|m| &m.role)
    }

    #[cfg(test)]
    pub fn rebake_requested_gen(&self, tool_id: &str) -> Option<u64> {
        self.rebake_requested.get(tool_id).copied()
    }

    #[cfg(test)]
    pub fn snapshot_gen_of(&self, tool_id: &str) -> Option<u64> {
        self.current_snapshot_gen(tool_id)
    }

    #[cfg(test)]
    pub fn streaming_text_is_empty(&self) -> bool {
        self.streaming_text.is_empty()
    }

    #[cfg(test)]
    pub fn streaming_thinking_is_empty(&self) -> bool {
        self.streaming_thinking.is_empty()
    }

    #[cfg(test)]
    pub fn tool_turn_usage(&self, tool_id: &str) -> Option<&str> {
        self.messages.iter().rev().find_map(|msg| match &msg.role {
            DisplayRole::Tool(tool) if tool.id == tool_id => msg.turn_usage.as_deref(),
            _ => None,
        })
    }

    pub fn set_prompt_progress(&mut self, progress: Option<PromptProgress>) {
        self.prompt_progress = progress;
    }

    pub fn clear_prompt_progress(&mut self) {
        self.prompt_progress = None;
    }

    fn flush_streaming_text(&mut self) {
        if !self.streaming_text.is_empty() {
            let text = self.streaming_text.take_all();
            if !text.trim().is_empty() {
                self.push_reply(DisplayMessage::new(DisplayRole::Assistant, text));
            }
        }
    }

    pub(crate) fn push_reply(&mut self, msg: DisplayMessage) {
        if msg.images.is_empty()
            || self.pending_reply.is_none()
            || !matches!(self.last_message_role(), Some(DisplayRole::Assistant))
        {
            self.pending_reply = Some(self.messages.len());
        }
        self.messages.push(msg);
    }

    pub(crate) fn finish_reply(
        &mut self,
        finished_at: Option<u64>,
        elapsed: Option<Duration>,
    ) -> bool {
        let (Some(index), Some(now)) = (self.pending_reply.take(), finished_at) else {
            return false;
        };
        let Some([msg, tail @ ..]) = self.messages.get_mut(index..) else {
            return false;
        };
        if !matches!(msg.role, DisplayRole::Assistant)
            || !tail.iter().all(|m| match m.role {
                DisplayRole::Assistant => !m.images.is_empty(),
                DisplayRole::Notice | DisplayRole::PluginItem(_) => true,
                _ => false,
            })
        {
            return false;
        }
        msg.created_at = Some(now);
        msg.turn_elapsed = elapsed;
        if index < self.cache.msg_count()
            && let Some(seg) = self.cache.find_by_msg_index(index)
        {
            if let Some(spacer) = seg.checked_sub(1).and_then(|i| self.cache.get_mut(i)) {
                spacer.divider = turn_divider(
                    index,
                    msg,
                    self.clock_format,
                    spacer.inner_width(self.viewport_width),
                );
                self.cache.dim_progress_before(seg, &self.messages);
            } else {
                self.cache.clear();
            }
        }
        true
    }

    pub fn flush(&mut self) {
        self.seal_open_group();
        self.flush_thinking();
        self.prompt_progress = None;
        self.flush_streaming_text();
    }

    fn layout(&self) -> Layout<'_> {
        Layout::new(&self.cache, self.viewport_width)
    }

    /// Positive scrolls up. Clamping is immediate rather than deferred to the
    /// next `view`, so scrolling back up starts from the bottom row and not
    /// from wherever an overscroll left the position.
    pub fn scroll(&mut self, delta: i32) {
        let rows = delta.unsigned_abs();
        let layout = self.layout();
        let moved = if delta >= 0 {
            layout.retreat(self.scroll, rows)
        } else {
            layout.advance(self.scroll, rows)
        };
        let clamped = moved.min(layout.bottom(self.viewport_height));
        self.scroll_to(clamped);
    }

    /// Always unpins, and the next `view` re-pins if this lands on the
    /// bottom line.
    fn scroll_to(&mut self, pos: ScrollPos) {
        self.scroll = pos;
        self.auto_scroll = false;
    }

    pub fn auto_scroll(&self) -> bool {
        self.auto_scroll
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll_to(ScrollPos::default());
    }

    pub fn enable_auto_scroll(&mut self) {
        self.auto_scroll = true;
    }

    pub fn scroll_to_segment(&mut self, segment_index: usize) {
        if self
            .cache
            .get(segment_index)
            .is_some_and(|s| s.hidden_by_scope)
        {
            self.toggle_scope(segment_index);
        }
        self.scroll_to(ScrollPos {
            seg: segment_index,
            row: 0,
        });
    }

    /// Backs `maki.fn.winrestview`, the one caller that still speaks in
    /// document rows.
    pub fn scroll_to_row(&mut self, doc_row: u32) {
        self.scroll_to(self.layout().at_row(doc_row));
    }

    pub fn restore_scroll(&mut self, scroll: ScrollPos, auto_scroll: bool) {
        self.scroll = scroll;
        self.auto_scroll = auto_scroll;
    }

    pub fn set_highlight_segment(&mut self, idx: Option<usize>) {
        self.highlight_segment = idx;
    }

    pub fn half_page(&self) -> i32 {
        self.viewport_height as i32 / 2
    }

    pub fn page(&self) -> i32 {
        self.viewport_height.max(1) as i32
    }

    pub fn set_accent(&mut self, color: ratatui::style::Color) {
        self.accent.set(color);
    }

    /// {col} is the screen column, for the right-aligned move hint.
    pub fn handle_click(&mut self, row: u16, col: u16, area: Rect) -> ClickOutcome {
        if !self.auto_scroll && self.is_scroll_to_bottom_hit(row, col, area) {
            self.enable_auto_scroll();
            return ClickOutcome::Handled;
        }
        if let Some((_, source)) = self
            .visible_images
            .iter()
            .find(|(rect, _)| rect.contains((col, row).into()))
        {
            return ClickOutcome::PreviewImage(source.clone());
        }
        if let Some(reply) = self.reply_at(Position::new(col, row), self.message_viewport(area)) {
            self.reply_launcher.open(reply);
            return ClickOutcome::Handled;
        }
        if let Some((index, _)) =
            self.scope_toggle_at(Position::new(col, row), self.message_viewport(area))
            && let Some(anchor) = self.toggle_scope(index)
        {
            let offset = u32::from(row - area.y);
            self.reflow_run((0..anchor).rev(), offset, self.viewport_width);
            self.scroll = self.layout().retreat(
                ScrollPos {
                    seg: anchor,
                    row: 0,
                },
                offset,
            );
            self.resolve_scroll(false);
            return ClickOutcome::Handled;
        }
        match self.compact_hit_at(row, col, area, true) {
            Some((index, CompactHover::Toggle(id))) => {
                let DisplayRole::ToolGroup(group) = &mut self.messages[index].role else {
                    return ClickOutcome::None;
                };
                group.expanded = !group.expanded;
                if group.sealed && group.expanded && self.auto_scroll {
                    self.scroll_to(self.layout().advance(self.scroll, u32::from(row - area.y)));
                }
                self.hovered_compact = None;
                self.rebuild_tool_segment(&id);
                ClickOutcome::Handled
            }
            Some((_, CompactHover::Row(target))) => ClickOutcome::OpenCompact(target),
            None => self
                .tool_target_at(row, col, area)
                .unwrap_or_else(|| self.toggle_click(row, area)),
        }
    }

    pub fn hover_messages(&mut self, pointer: Option<Position>, area: Rect) {
        let pointer = self.timeline.hover(pointer);
        self.pointer = pointer;
        let compact = pointer.and_then(|pos| self.compact_hover_at(pos.y, pos.x, area));
        self.set_hovered_compact(compact);
    }

    fn compact_hover_at(&self, row: u16, col: u16, area: Rect) -> Option<CompactHover> {
        self.compact_hit_at(row, col, area, false)
            .map(|(_, hit)| hit)
    }

    #[cfg(test)]
    fn compact_target_at(&self, row: u16, area: Rect) -> Option<CompactTarget> {
        match self.compact_hover_at(row, area.x, area)? {
            CompactHover::Row(target) => Some(target),
            CompactHover::Toggle(_) => None,
        }
    }

    fn compact_hit_at(
        &self,
        row: u16,
        col: u16,
        area: Rect,
        click: bool,
    ) -> Option<(usize, CompactHover)> {
        if !self.compact_tools || !(area.y..area.bottom()).contains(&row) {
            return None;
        }
        let pos = self.layout().advance(self.scroll, u32::from(row - area.y));
        if pos.seg >= self.live_start {
            return None;
        }
        let seg = self.cache.get(pos.seg)?;
        let index = seg.msg_index?;
        let DisplayRole::ToolGroup(group) = &self.messages.get(index)?.role else {
            return None;
        };
        let line_idx = seg.source_line_at(pos.row, self.viewport_width)?;
        let line = seg.lines().get(line_idx)?;
        let column = col.checked_sub(area.x + seg.left_cols(area.width));
        if line_idx == 0 {
            return tool_group::toggle_columns(line)?
                .contains(&column?)
                .then(|| (index, CompactHover::Toggle(group.id.clone())));
        }
        let target = CompactWindow::new(group, self.compact_lines).target(line_idx - 1)?;
        if click {
            if let Some(child_idx) = target.child {
                let GroupEntry::Tool(tool) = group.entries.get(target.entry)? else {
                    return None;
                };
                if !tool_group::child_has_detail(tool, tool.children.get(child_idx)?) {
                    return None;
                }
            }
            let hovered =
                matches!(&self.hovered_compact, Some(CompactHover::Row(row)) if row == &target);
            let columns = if hovered {
                tool_group::compact_interactive_columns(line)?
            } else {
                tool_group::compact_icon_columns(line)?
            };
            if !columns.contains(&column?) {
                return None;
            }
        }
        Some((index, CompactHover::Row(target)))
    }

    pub fn set_hovered_compact(&mut self, target: Option<CompactHover>) -> bool {
        if self.hovered_compact == target {
            return false;
        }
        let old_group = self
            .hovered_compact
            .as_ref()
            .map(|t| t.group_id().to_owned());
        let new_group = target.as_ref().map(|t| t.group_id().to_owned());
        self.hovered_compact = target;
        if let Some(ref gid) = old_group {
            self.rebuild_tool_segment(gid);
        }
        if let Some(ref gid) = new_group
            && old_group.as_ref() != Some(gid)
        {
            self.rebuild_tool_segment(gid);
        }
        true
    }

    #[cfg(test)]
    pub fn hovered_compact(&self) -> Option<&CompactHover> {
        self.hovered_compact.as_ref()
    }

    /// The click a row takes when it targets no task, for a moved row whose
    /// task is gone.
    pub fn toggle_click(&mut self, row: u16, area: Rect) -> ClickOutcome {
        if self.toggle_at(row, area) {
            ClickOutcome::Handled
        } else {
            ClickOutcome::None
        }
    }

    fn reply_arrow_at(&self, point: Position, area: Rect) -> Option<(usize, Rect)> {
        if !area.contains(point) {
            return None;
        }
        let pos = self
            .layout()
            .advance(self.scroll, u32::from(point.y - area.y));
        let seg = self.cache.get(pos.seg)?;
        let index = seg.msg_index?;
        if !matches!(self.messages.get(index)?.role, DisplayRole::ReplyStats)
            || pos.row + 1 != seg.text_height(area.width)
        {
            return None;
        }
        let mut end = 0;
        row_widths(seg.lines().last()?, seg.body_width(area.width), |width| {
            end = width
        });
        let width = OPEN_REPLY.cell_width();
        let x = area.x + seg.left_cols(area.width) + end.checked_sub(width)?;
        let rect = Rect::new(x, point.y, width, 1);
        rect.contains(point).then_some((index, rect))
    }

    fn reply_at(&self, point: Position, area: Rect) -> Option<Reply> {
        let (index, _) = self.reply_arrow_at(point, area)?;
        let before = &self.messages[..index];
        let start = before.iter().rposition(|msg| {
            matches!(msg.role, DisplayRole::Assistant) && msg.created_at.is_some()
        })?;
        Reply::from_messages(&before[start..])
    }

    /// A moved row opens its task from anywhere on it. On a running row only
    /// the hint moves that one call, so the rest of the row keeps its clicks.
    fn tool_target_at(&self, row: u16, col: u16, area: Rect) -> Option<ClickOutcome> {
        if area.height == 0 {
            return None;
        }
        let pos = self
            .layout()
            .advance(self.scroll, u32::from(row.saturating_sub(area.y)));
        if pos.seg >= self.live_start {
            return None;
        }
        let seg = self.cache.get(pos.seg)?;
        let tool_id = seg.tool_id.as_deref()?;
        let msg = self.find_tool_msg(tool_id)?;
        if let Some(badge) = &msg.background {
            return Some(ClickOutcome::OpenTask(badge.id.clone()));
        }
        let col = col.checked_sub(area.x + seg.left_cols(area.width))?;
        (pos.row == 0 && hint_columns(seg.lines().first()?)?.contains(&col))
            .then(|| ClickOutcome::MoveCall(tool_id.to_owned()))
    }

    fn toggle_at(&mut self, row: u16, area: Rect) -> bool {
        if area.height == 0 {
            return false;
        }
        let pos = self
            .layout()
            .advance(self.scroll, u32::from(row.saturating_sub(area.y)));
        let width = self.viewport_width;
        if pos.seg >= self.live_start {
            return self.try_toggle_live_thinking(pos);
        }
        let Some(seg) = self.cache.get(pos.seg) else {
            return false;
        };
        if !seg.images.is_empty() && pos.row >= seg.text_height(width) {
            return false;
        }
        let Some(tool_id) = seg.tool_id.as_deref() else {
            return self.try_toggle_cached_thinking(pos.seg, width)
                || self.try_toggle_cached_notice(pos.seg, width);
        };
        // A moved row unfolds in its task's tab, not here.
        if self
            .find_tool_msg(tool_id)
            .is_some_and(|msg| msg.background.is_some())
        {
            return false;
        }

        if self.has_snapshot(tool_id)
            && let Some(chat) = self.session_id()
        {
            let buf_row = seg
                .source_line_at(pos.row, width)
                .map_or(0, |l| seg.buf_row(l));
            if self.tool_in_progress(tool_id) {
                self.lua_event_handle
                    .request_click(chat, tool_id.to_owned(), buf_row);
                return true;
            }
            // Recorded even when the warm path serves the click: theme
            // rebake and session restore replay the full sequence.
            self.lua_clicks
                .entry(tool_id.to_owned())
                .or_default()
                .push(buf_row);
            let item = self.lua_restore_item(tool_id).map(|mut item| {
                item.clicks = self.lua_clicks[tool_id].clone();
                item
            });
            let Some(tx) = self.restore_event_tx.clone() else {
                return true;
            };
            let eh = &self.lua_event_handle;
            // Watching the buf means a runtime-side warm click would be
            // visible here, so try the fast path; the fallback item lets
            // the runtime degrade to restore+replay if its cache is cold.
            // Without the buf only a fresh restore can show the result.
            match (self.watching(tool_id), item) {
                (true, Some(item)) => {
                    eh.request_click_with_fallback(chat, tool_id.to_owned(), buf_row, item, tx);
                }
                (true, None) => eh.request_click(chat, tool_id.to_owned(), buf_row),
                (false, Some(item)) => eh.request_restore(item, tx),
                (false, None) => {}
            }
            return true;
        }

        let exp = self
            .expanded_tools
            .get(tool_id)
            .copied()
            .unwrap_or_default();
        if !seg.truncation.any() && !exp.any() {
            return false;
        }
        let tool_id = tool_id.to_owned();
        let truncation = seg.truncation;

        let entry = self.expanded_tools.entry(tool_id.clone()).or_default();
        if truncation.output || entry.output {
            entry.output = !entry.output;
        } else if truncation.script || entry.script {
            entry.script = !entry.script;
        }
        self.rebuild_tool_segment(&tool_id);
        true
    }

    /// Drains the highlight worker, every live tool buffer and the finished
    /// image decodes. These used to run inside [`Self::view`], which is why a
    /// running tool had to claim it was animating: it was the only way to keep
    /// them fed.
    pub fn tick(&mut self) -> Dirty {
        let mut dirty = self.drain_highlights() | self.poll_live_bufs() | self.refresh_images();
        if let Some(error) = self.reply_launcher.poll_error() {
            self.push(DisplayMessage::new(DisplayRole::Notice, error));
            dirty = Dirty::YES;
        }
        if self.show_idle_splash() {
            dirty |= self.idle_splash.poll_update(update::latest_version());
        }
        dirty
    }

    pub fn cadence(&self) -> Cadence {
        let smooth = self.streaming_text.is_animating()
            || self.accent.is_animating()
            || (self.streaming_thinking.is_animating()
                && thinking::reveals_text(self.thinking_lines, self.live_thinking_expanded));
        let compact_animating = self.compact_tools
            && self
                .messages
                .last()
                .is_some_and(|m| matches!(&m.role, DisplayRole::ToolGroup(g) if !g.sealed));
        let has_open_scope = self.has_open_scope();
        let moved_spinner = self
            .cache
            .animated()
            .any(|seg| !seg.spinner_lines.is_empty());
        Cadence::any([
            // A running tool draws a spinner, and so may a moved row. Its
            // output arriving is data, and `tick` reports that separately.
            Cadence::when(
                self.in_progress_count() > 0
                    || compact_animating
                    || has_open_scope
                    || moved_spinner,
                Cadence::SPINNER,
            ),
            // A moved row's elapsed time only changes once a second, and it
            // may tick for hours.
            self.elapsed_due().map_or(Cadence::IDLE, Cadence::clock),
            Cadence::when(smooth, Cadence::SMOOTH),
            Cadence::when(self.show_idle_splash(), self.idle_splash.cadence()),
        ])
    }

    fn show_idle_splash(&self) -> bool {
        self.messages.is_empty()
            && self.streaming_thinking.is_empty()
            && self.streaming_text.is_empty()
    }

    /// A resume can come back to a terminal whose font size changed while we
    /// were suspended, and the picker caches those cell metrics, so rebuild it
    /// and drop every protocol encoded against the old ones.
    fn refresh_images(&mut self) -> Dirty {
        let generation = terminal_image::generation();
        if generation == self.image_generation {
            return self.cache.poll_images();
        }
        self.image_generation = generation;
        self.cache.discard_svgs();
        self.visible_images.clear();
        let had_picker = self.image_picker.is_some();
        self.image_picker = terminal_image::picker(self.inline_images);
        if had_picker != self.image_picker.is_some() {
            self.cache.mark_all_stale();
        }
        self.cache.release_images_outside(0..0);
        Dirty::YES
    }

    /// Rebuilding an encoded protocol costs a decode, a resize and, on kitty, a
    /// retransmit of megabytes. Releasing exactly at the viewport edge would
    /// make a one row scroll thrash, so segments just outside keep theirs.
    fn release_images_outside(&mut self, last_drawn: usize) {
        let keep = self.scroll.seg.saturating_sub(IMAGE_KEEP_MARGIN_SEGMENTS)
            ..last_drawn.saturating_add(IMAGE_KEEP_MARGIN_SEGMENTS + 1);
        self.cache.release_images_outside(keep);
    }

    pub fn view(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        has_selection: bool,
        images_visible: bool,
        lua_commands: &[LuaCommandInfo],
    ) {
        self.visible_images.clear();
        self.viewport_height = area.height;
        let width = self.transcript_width(area);
        let theme_gen = theme::generation();
        let theme_changed = self.theme_generation != theme_gen;
        let needs_reflow = self.viewport_width != width || theme_changed;
        if needs_reflow {
            self.viewport_width = width;
            self.theme_generation = theme_gen;
        }
        if theme_changed {
            self.rebake_stale_snapshots(theme_gen);
        }

        // Last frame's streaming segments go first. Otherwise a message that
        // `flush` just committed would be built after them and show up twice.
        let mut live_svgs = self.cache.take_live_svgs(self.live_start);
        self.cache.truncate(self.live_start);
        if self.show_idle_splash() {
            let accent = self.accent.resolve();
            self.idle_splash
                .render(area, frame.buffer_mut(), accent, lua_commands);
            return;
        }

        if needs_reflow {
            self.cache.mark_all_stale();
            let thinking = thinking_style();
            let assistant = assistant_style();
            self.streaming_thinking.set_style(
                thinking.label,
                thinking.text_style,
                thinking.label_style(),
            );
            self.streaming_text.set_style(
                assistant.label,
                assistant.text_style,
                assistant.label_style(),
            );
        }
        self.rebuild_line_cache(&mut live_svgs);
        let compact_animating = self.compact_tools
            && self
                .messages
                .last()
                .is_some_and(|m| matches!(&m.role, DisplayRole::ToolGroup(g) if !g.sealed));
        if self.in_progress_count() > 0
            || compact_animating
            || self.cache.animated().next().is_some()
        {
            if self.compact_tools
                && let Some(gid) = self.messages.iter().rev().find_map(|m| match &m.role {
                    DisplayRole::ToolGroup(g) if !g.sealed => Some(g.id.clone()),
                    _ => None,
                })
            {
                self.rebuild_tool_segment(&gid);
            }
            self.update_spinners();
        }
        if self.has_open_scope() {
            self.rebuild_open_scope_segment();
        }

        self.rebuild_live_segments(width, live_svgs);

        if self.auto_scroll && !has_selection {
            let rows = u32::from(self.viewport_height) * (1 + REFLOW_MARGIN_VIEWPORTS);
            self.reflow_run((0..self.cache.len()).rev(), rows, width);
        } else {
            self.reflow_viewport(width);
        }
        self.resolve_scroll(has_selection);

        let viewport = self.message_viewport(area);
        let images_visible = images_visible && !self.timeline.is_hovered();
        let mut cursor = RenderCursor::new(self.scroll.row, viewport);

        let mut last_drawn = self.scroll.seg;
        for i in self.scroll.seg..self.cache.len() {
            if cursor.past_bottom() {
                break;
            }
            let seg = self.cache.for_render(i);
            if seg.hidden_by_scope {
                continue;
            }
            let highlight = self.highlight_segment == Some(i);
            let style = if seg.is_user {
                Some(theme::current().user_bg)
            } else if seg.tool_id.is_some() {
                Some(theme::current().tool_bg)
            } else {
                None
            };
            cursor.render_message(
                seg,
                style,
                highlight,
                self.image_picker.as_ref().filter(|_| images_visible),
                &mut self.visible_images,
                frame,
            );
            for image in &mut seg.images {
                cursor.render_image(
                    image,
                    self.image_picker.as_ref(),
                    images_visible,
                    &mut self.visible_images,
                    frame,
                );
            }
            if !seg.images.is_empty() || !seg.svgs.is_empty() {
                self.cache.track_images(i);
            }
            last_drawn = i;
        }
        self.release_images_outside(last_drawn);
        if let Some(pointer) = self.pointer
            && let Some((_, rect)) = self
                .scope_toggle_at(pointer, viewport)
                .or_else(|| self.reply_arrow_at(pointer, viewport))
        {
            frame.buffer_mut().set_style(
                rect,
                theme::current().accent.add_modifier(Modifier::UNDERLINED),
            );
        }

        if !self.auto_scroll {
            self.render_scroll_to_bottom(frame, area);
        }

        if let Some(pp) = self.prompt_progress
            && pp.total > 0
        {
            let ratio = pp.processed as f64 / pp.total as f64;
            let bar_width = (width as f64 * 0.1).round() as u16;
            let label = " Processing ";
            let label_width = label.len() as u16;
            let total_width = label_width + bar_width;
            let bar_x = area.x + width.saturating_sub(total_width + u16::from(width >= 1));
            let bar_y = area.y + area.height.saturating_sub(1);
            let bar_area = Rect::new(bar_x, bar_y, total_width, 1);
            let theme = theme::current();
            progress_bar::render(
                frame,
                bar_area,
                &ProgressBarConfig {
                    ratio,
                    style: theme.progress_bar,
                    unfilled_style: theme.status_dim,
                    cache_ratio: pp.cache as f64 / pp.total as f64,
                    cache_style: theme.tool_success,
                    label: Some(label),
                    label_style: Some(theme.tool_dim),
                    bar_width,
                },
            );
        }

        if width < area.width {
            self.render_timeline(frame, Rect { width, ..area });
        }
        if self.show_scrollbar {
            let (total_rows, top) = self.cache.scrollbar_rows(width, self.scroll.seg);
            if total_rows > u32::from(area.height) {
                render_vertical_scrollbar(
                    frame,
                    area,
                    ScrollOwner::Messages,
                    total_rows,
                    top.saturating_add(u32::from(self.scroll.row)),
                );
            }
        }
    }

    pub(crate) fn message_viewport(&self, mut area: Rect) -> Rect {
        area.width = self.viewport_width;
        if !self.auto_scroll {
            area.height = area.height.saturating_sub(1);
        }
        area
    }

    pub fn is_scroll_to_bottom_hit(&self, row: u16, col: u16, area: Rect) -> bool {
        if area.height == 0 || area.width == 0 {
            return false;
        }
        let target_row = area.bottom().saturating_sub(1);
        let center_col = area.x + area.width / 2;
        row == target_row
            && col >= center_col.saturating_sub(1)
            && col <= center_col.saturating_add(1)
    }

    fn render_scroll_to_bottom(&self, frame: &mut Frame, area: Rect) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let target_row = area.bottom().saturating_sub(1);
        let center_col = area.x + area.width / 2;
        let style = Style::reset()
            .fg(crate::theme::current().foreground)
            .bg(crate::theme::current().background);
        let buf = frame.buffer_mut();
        for col in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((col, target_row)) {
                cell.reset();
                cell.set_char(' ');
                cell.set_style(style);
            }
        }
        if let Some(cell) = buf.cell_mut((center_col, target_row)) {
            cell.reset();
            cell.set_symbol(SCROLL_TO_BOTTOM_CHAR);
            cell.set_style(style);
        }
    }

    /// Same order and spacers as `rebuild_line_cache` builds once they flush,
    /// so a [`ScrollPos`] still points at the same text after the flush.
    fn rebuild_live_segments(&mut self, width: u16, mut svgs: Vec<SvgPreview>) {
        self.live_start = self.cache.len();
        // Live segments draw with the same gutter (and optional scope frame) as
        // flushed messages, so markdown/tables/code must be laid out at the body
        // width, not the full pane width.
        let seg_frame = SegmentFrame::for_scope(self.has_open_scope());
        let body = body_width(seg_frame.inner_width(width));
        if !self.streaming_thinking.is_empty() {
            let collapsed = thinking::collapsed_view(
                thinking::tail_rows(self.thinking_lines, self.live_thinking_expanded),
                self.streaming_thinking.line_count(),
                CLICKABLE,
                |rows| {
                    self.streaming_thinking
                        .render_tail(rows, body)
                        .map(<[_]>::to_vec)
                },
            );
            let drawn_collapsed = collapsed.is_some();
            let seg = if let Some(lines) = collapsed {
                Segment::with_lines(lines, None)
            } else {
                self.streaming_thinking.tick_visible();
                Segment::live(self.streaming_thinking.shared_lines(body))
            };
            self.push_live_segment(
                seg,
                drawn_collapsed,
                thinking_style().gutter(),
                seg_frame,
                Vec::new(),
            );
        }
        if !self.streaming_text.is_empty() {
            let text = self.streaming_text.tick_visible();
            let seg = self
                .image_picker
                .as_ref()
                .and_then(|_| svg_lines(text, body, &mut svgs, true, self.mermaid_theme))
                .map_or_else(
                    || Segment::live(self.streaming_text.shared_lines(body)),
                    |lines| Segment::with_lines(lines, None),
                );
            self.push_live_segment(seg, false, assistant_style().gutter(), seg_frame, svgs);
        }
        // One blank framed row below the content lets an open box float. Live
        // only, so a closed box keeps exactly its flushed rows.
        if seg_frame == SegmentFrame::ScopeBox {
            self.cache.push(Segment::framed_spacer(seg_frame));
        }
    }

    fn push_live_segment(
        &mut self,
        mut seg: Segment,
        collapsed: bool,
        gutter: Span<'static>,
        frame: SegmentFrame,
        svgs: Vec<SvgPreview>,
    ) {
        self.cache.push_spacer_if_needed(frame);
        seg.gutter = Some(gutter);
        seg.frame = frame;
        seg.truncation.output = collapsed;
        seg.svgs = svgs;
        self.cache.push(seg);
    }

    pub fn scroll_pos(&self) -> ScrollPos {
        self.scroll
    }

    /// Where a click at `rel_row` rows into the viewport lands, as a place a
    /// resize cannot move.
    pub fn doc_pos_at(&self, rel_row: u16, col: u16) -> DocPos {
        let pos = self.layout().advance(self.scroll, u32::from(rel_row));
        DocPos {
            seg: pos.seg,
            row: pos.row,
            col,
        }
    }

    /// Walks at most a viewport worth of segments, so a live selection costs
    /// O(viewport) per frame rather than O(transcript).
    pub fn project_row(&self, pos: DocPos) -> RowPos {
        let at = ScrollPos {
            seg: pos.seg,
            row: pos.row,
        };
        if at < self.scroll {
            return RowPos::Above;
        }
        let rows = self.layout().rows_from(self.scroll, at);
        if rows >= u32::from(self.viewport_height) {
            RowPos::Below
        } else {
            RowPos::At(rows as u16)
        }
    }

    /// Backs `maki.fn.winsaveview`. The clamp matters: a pinned or restored
    /// scroll position can sit past the end until the next `view` resolves it
    /// against the current line count.
    pub fn win_view(&self) -> WinView {
        let layout = self.layout();
        let bottom = layout.bottom(self.viewport_height);
        WinView {
            scroll_top: layout.doc_row(layout.clamp(self.scroll.min(bottom))),
            line_count: layout.total_rows(),
            height: self.viewport_height,
            auto_scroll: self.auto_scroll,
        }
    }

    /// Built on demand rather than retained: a plain-text copy of the whole
    /// transcript, sitting beside the rendered one, was the second largest
    /// thing the panel held. Entry `i` must describe segment `i`, because
    /// `SearchAction::Select` feeds the index straight back to
    /// [`Self::scroll_to_segment`].
    pub fn segment_search_texts(&self) -> Vec<String> {
        self.cache
            .segments()
            .iter()
            .map(|seg| {
                let Some(msg) = seg.msg_index.and_then(|i| self.messages.get(i)) else {
                    return String::new();
                };
                match (&msg.role, seg.tool_id.as_deref()) {
                    (DisplayRole::Tool(tool), Some(id)) if tool.id == id => search_text_for(msg),
                    (DisplayRole::Tool(_), Some(_)) => msg
                        .tool_output
                        .as_deref()
                        .and_then(ToolOutput::instructions)
                        .map(instructions_search_text)
                        .unwrap_or_default(),
                    (_, None) => message_search_text(msg),
                    _ => String::new(),
                }
            })
            .collect()
    }

    pub fn extract_selection_text(&mut self, sel: &Selection, msg_area: Rect) -> String {
        let (start, end) = sel.normalized();
        for idx in start.seg..end.seg.saturating_add(1).min(self.cache.len()) {
            let seg = &self.cache.segments()[idx];
            if !seg.hidden_by_scope && seg.deferred_tool() {
                self.reflow_segment(idx, self.viewport_width);
            }
        }
        selection::extract_selection_text(&self.cache, self.viewport_width, sel, msg_area)
    }

    fn tool_in_progress(&self, tool_id: &str) -> bool {
        self.messages
            .iter()
            .rev()
            .find_map(|m| match &m.role {
                DisplayRole::Tool(t) if t.id == tool_id => Some(t.status),
                _ => None,
            })
            .is_some_and(|s| s == ToolStatus::InProgress)
    }

    fn watching(&self, tool_id: &str) -> bool {
        self.watched_bufs.iter().any(|(id, _)| id == tool_id)
    }

    fn stop_watching(&mut self, tool_id: &str) {
        self.watched_bufs.retain(|(id, _)| id != tool_id);
    }

    /// Files {id}'s buf by what its row is now, after flushing its last
    /// lines: in `live_bufs` while the row [streams](DisplayMessage::streams),
    /// else last in the capped watched set. Whatever changes whether a row
    /// streams calls this, so a buf is live exactly while its call writes
    /// to it: none outlives its call, and no cap evicts one still in use.
    /// Returns whether {id} had a buf.
    fn sync_buf(&mut self, id: &str) -> bool {
        let watch = self.live_bufs.remove(id).or_else(|| {
            let pos = self
                .watched_bufs
                .iter()
                .position(|(watched, _)| watched == id)?;
            self.watched_bufs.remove(pos).map(|(_, watch)| watch)
        });
        let Some(mut watch) = watch else {
            return false;
        };
        if let Some(snapshot) = watch.changed() {
            self.store_snapshot(id, snapshot, false, None);
        }
        if self.find_tool_msg(id).is_some_and(DisplayMessage::streams) {
            self.live_bufs.insert(id.to_owned(), watch);
        } else {
            self.watched_bufs.push_back((id.to_owned(), watch));
            if self.watched_bufs.len() > WARM_TOOL_CAP {
                self.watched_bufs.pop_front();
            }
        }
        true
    }

    fn has_snapshot(&self, tool_id: &str) -> bool {
        self.messages
            .iter()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
            .is_some_and(|m| m.render_snapshot.is_some())
    }

    fn lua_restore_item(&self, tool_id: &str) -> Option<maki_lua::RestoreItem> {
        let msg = self
            .messages
            .iter()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))?;
        self.restore_item_for(msg, self.theme_generation)
    }

    fn restore_item_for(
        &self,
        msg: &DisplayMessage,
        theme_gen: u64,
    ) -> Option<maki_lua::RestoreItem> {
        let mut item = crate::chat::restore_item_for(msg, self.tool_output_lines, theme_gen)?;
        self.stamp_chat(&mut item);
        Some(item)
    }

    /// Re-restores every snapshot still painted with old-theme colors.
    /// Replies carry a generation so stale ones can't overwrite fresher colors.
    fn rebake_stale_snapshots(&mut self, current_gen: u64) {
        let Some(tx) = self.restore_event_tx.clone() else {
            return;
        };
        let eh = &self.lua_event_handle;
        self.rebake_requested.retain(|_, g| *g >= current_gen);
        let mut requested = Vec::new();
        for msg in &self.messages {
            let DisplayRole::Tool(role) = &msg.role else {
                continue;
            };
            if !self.should_request_rebake(
                &role.id,
                msg.snapshot_is_stale(current_gen),
                current_gen,
            ) {
                continue;
            }
            if let Some(mut item) = self.restore_item_for(msg, current_gen) {
                item.clicks = self.lua_clicks.get(&role.id).cloned().unwrap_or_default();
                eh.request_restore(item, tx.clone());
                requested.push(role.id.clone());
            }
        }
        for id in requested {
            // The watched buf still carries old-theme lines; clicks in
            // the rebake window must go through restore, not warm.
            self.stop_watching(&id);
            self.rebake_requested.insert(id, current_gen);
        }
    }

    fn should_request_rebake(&self, tool_id: &str, stale: bool, current_gen: u64) -> bool {
        stale && self.rebake_requested.get(tool_id) != Some(&current_gen)
    }

    /// Live snapshots (`None`) get the panel's current generation.
    /// Re-bake replies are monotonic: drop if something newer landed.
    fn resolve_snapshot_gen(&self, tool_id: &str, incoming: Option<u64>) -> Option<u64> {
        let Some(incoming_gen) = incoming else {
            return Some(self.theme_generation);
        };
        match self.current_snapshot_gen(tool_id) {
            Some(applied) if applied > incoming_gen => None,
            _ => Some(incoming_gen),
        }
    }

    fn current_snapshot_gen(&self, tool_id: &str) -> Option<u64> {
        self.messages
            .iter()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
            .map(|m| m.snapshot_theme_gen)
    }

    fn store_snapshot(
        &mut self,
        tool_id: &str,
        snapshot: BufferSnapshot,
        is_header: bool,
        theme_gen: Option<u64>,
    ) {
        if theme_gen.is_some() {
            self.stop_watching(tool_id);
        }
        if self.compact_tools {
            let group_id = self.messages.iter_mut().rev().find_map(|msg| {
                let DisplayRole::ToolGroup(group) = &mut msg.role else {
                    return None;
                };
                let entry = group.entries.iter_mut().find_map(|entry| match entry {
                    GroupEntry::Tool(tool) if tool.id == tool_id => Some(tool),
                    _ => None,
                })?;
                if is_header {
                    if entry.name.as_ref() != TASK_TOOL_NAME {
                        let header = snapshot.first_line_text();
                        if !header.is_empty() {
                            entry.summary = header;
                        }
                    }
                    entry
                        .detail
                        .get_or_insert_with(CompactDetail::default)
                        .render_header = Some(snapshot.clone());
                    return Some(group.id.clone());
                }
                entry
                    .detail
                    .get_or_insert_with(CompactDetail::default)
                    .render_snapshot = Some(snapshot.clone());
                if entry.name.as_ref() == tool_group::QUESTION_TOOL
                    && entry.children.is_empty()
                    && let Some(detail) = &entry.detail
                    && let Some(output) = &detail.output
                {
                    entry.children =
                        tool_group::question_children(entry.raw_input.as_ref(), Some(output));
                }
                if entry.name.as_ref() == tool_group::CODE_EXECUTION_TOOL {
                    let output = entry.detail.as_ref().and_then(|d| d.output.as_deref());
                    let mut children = tool_group::code_execution_children(output);
                    for child in &mut children {
                        // Merged rows shift indices, so match by name and
                        // reason instead of position.
                        let previous = entry.children.iter().find(|old| {
                            old.name == child.name
                                && tool_group::child_reason(old) == tool_group::child_reason(child)
                        });
                        child.started_at = previous.and_then(|old| old.started_at);
                        if child.status == ToolStatus::InProgress {
                            child.started_at.get_or_insert_with(Instant::now);
                        }
                    }
                    if entry.status == ToolStatus::Error {
                        for child in &mut children {
                            if child.status == ToolStatus::InProgress {
                                child.status = ToolStatus::Error;
                            }
                        }
                    }
                    if !children.is_empty() {
                        entry.summary = tool_group::update_code_execution_compact_summary(
                            &entry.summary,
                            children.iter().map(|child| child.count).sum(),
                        );
                        entry.children = children;
                    }
                    return Some(group.id.clone());
                }
                if entry.name.as_ref() != tool_group::BATCH_TOOL {
                    return Some(group.id.clone());
                }
                let mut children = tool_group::batch_children(&snapshot, entry.raw_input.as_ref());
                for (index, child) in children.iter_mut().enumerate() {
                    let previous = entry
                        .children
                        .get(index)
                        .filter(|old| old.name == child.name);
                    child.started_at = previous.and_then(|old| old.started_at);
                    if child.status == ToolStatus::InProgress {
                        child.started_at.get_or_insert_with(Instant::now);
                    } else if child.duration.is_none() {
                        child.duration = previous
                            .and_then(|old| old.duration)
                            .or_else(|| child.started_at.map(|start| start.elapsed()));
                    }
                }
                if entry.status == ToolStatus::Error {
                    for child in &mut children {
                        if child.status == ToolStatus::InProgress {
                            child.status = ToolStatus::Error;
                        }
                    }
                }
                if !children.is_empty() {
                    if entry.duration.is_none() && entry.status != ToolStatus::InProgress {
                        entry.duration = children.iter().filter_map(|child| child.duration).max();
                    }
                    entry.children = children;
                    entry.summary = tool_group::update_batch_compact_summary(
                        &entry.summary,
                        entry.children.len(),
                    );
                }
                Some(group.id.clone())
            });
            if let Some(group_id) = group_id {
                self.rebuild_tool_segment(&group_id);
                return;
            }
        }
        let Some(applied_gen) = self.resolve_snapshot_gen(tool_id, theme_gen) else {
            return;
        };
        if let Some(msg) = self.find_tool_msg_mut(tool_id) {
            if is_header {
                replace_header(&mut msg.text, &snapshot.first_line_text());
                msg.render_header = Some(snapshot);
            } else {
                truncate_to_header(&mut msg.text);
                msg.render_snapshot = Some(snapshot);
            }
            msg.snapshot_theme_gen = applied_gen;
            self.rebuild_tool_segment(tool_id);
        } else {
            warn!(
                tool_id,
                is_header, "snapshot dropped: no tool message with this id"
            );
        }
    }

    fn find_tool_msg(&self, tool_id: &str) -> Option<&DisplayMessage> {
        self.messages
            .iter()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
    }

    fn find_tool_msg_mut(&mut self, tool_id: &str) -> Option<&mut DisplayMessage> {
        self.messages
            .iter_mut()
            .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
    }

    fn rctx_for(&self, frame: SegmentFrame) -> RenderCtx<'_> {
        RenderCtx {
            started_at: self.started_at,
            width: body_width(frame.inner_width(self.viewport_width)),
            tool_output_lines: &self.tool_output_lines,
        }
    }

    /// A buf that comes before its row stays live until the row settles it,
    /// see [`Self::sync_buf`]. A part's tab registers the same buf again on
    /// every report.
    pub fn register_live_buf(&mut self, id: String, body: Arc<SharedBuf>) {
        self.stop_watching(&id);
        self.live_bufs.insert(id.clone(), BufWatch::new(body));
        if self.find_tool_msg(&id).is_some() {
            self.sync_buf(&id);
        }
    }

    /// Snapshots are baked at the last width `view` saw, and a resize
    /// invalidates every segment anyway (see `width_changed` in `view`), so
    /// polling ahead of the frame that reflows them is safe.
    fn poll_live_bufs(&mut self) -> Dirty {
        let updated: Vec<_> = self
            .live_bufs
            .iter_mut()
            .chain(
                self.watched_bufs
                    .iter_mut()
                    .map(|(id, watch)| (&*id, watch)),
            )
            .filter_map(|(id, watch)| watch.changed().map(|snapshot| (id.clone(), snapshot)))
            .collect();
        let dirty = Dirty::from(!updated.is_empty());
        for (tool_id, snapshot) in updated {
            self.store_snapshot(&tool_id, snapshot, false, None);
        }
        dirty
    }

    fn build_tool_segment_lines(
        msg: &DisplayMessage,
        status: ToolStatus,
        rctx: &RenderCtx,
        exp: SectionFlags,
    ) -> ToolLines {
        let mut tl = build_tool_lines(msg, status, rctx, exp);
        if let Some(header) = tl.lines.first_mut() {
            let running = status == ToolStatus::InProgress;
            let hint = (msg.movable && running).then_some(MOVABLE_HINT);
            let usage = msg
                .turn_usage
                .as_deref()
                .filter(|_| msg.timestamp.is_some());
            append_right_info(header, hint, usage, msg.timestamp.as_deref(), rctx.width);
        }
        if let Some(base) = tl.snapshot_base {
            shrink_fills(&mut tl.lines[base..], rctx.width);
        }
        tl
    }

    fn flush_thinking(&mut self) {
        if self.streaming_thinking.is_empty() {
            return;
        }
        let mut msg =
            DisplayMessage::new(DisplayRole::Thinking, self.streaming_thinking.take_all());
        msg.thinking_expanded = mem::take(&mut self.live_thinking_expanded);
        self.messages.push(msg);
    }

    fn try_toggle_live_thinking(&mut self, pos: ScrollPos) -> bool {
        // Thinking is always the first live segment, so it sits right after
        // the spacer that separates it from whatever came before.
        let thinking_seg = self.live_start + usize::from(self.live_start > 0);
        if pos.seg != thinking_seg || self.streaming_thinking.is_empty() {
            return false;
        }
        let drawn_collapsed = self.cache.get(pos.seg).is_some_and(|s| s.truncation.output);
        if !thinking::click_toggles(self.live_thinking_expanded, drawn_collapsed) {
            return false;
        }
        self.live_thinking_expanded = !self.live_thinking_expanded;
        true
    }

    fn try_toggle_cached_thinking(&mut self, seg_idx: usize, width: u16) -> bool {
        let Some(seg) = self.cache.get(seg_idx) else {
            return false;
        };
        let drawn_collapsed = seg.truncation.output;
        let Some(msg) = seg
            .msg_index
            .and_then(|idx| self.messages.get_mut(idx))
            .filter(|m| matches!(m.role, DisplayRole::Thinking))
        else {
            return false;
        };
        if !thinking::click_toggles(msg.thinking_expanded, drawn_collapsed) {
            return false;
        }
        msg.thinking_expanded = !msg.thinking_expanded;
        self.reflow_text_segment(seg_idx, width);
        true
    }

    fn open_scope_index(&self) -> Option<usize> {
        *self.open_scope.get_or_init(|| {
            self.messages.iter().rposition(|msg| {
                matches!(&msg.role, DisplayRole::ScopeDivider(div)
                if matches!(div.kind, ScopeDividerKind::Start { closed: false, .. }))
            })
        })
    }

    pub fn active_scope_goal(&self) -> Option<&str> {
        let DisplayRole::ScopeDivider(div) = &self.messages[self.open_scope_index()?].role else {
            return None;
        };
        match &div.kind {
            ScopeDividerKind::Start { goal, .. } => Some(goal),
            _ => None,
        }
    }

    pub fn has_open_scope(&self) -> bool {
        self.open_scope_index().is_some()
    }

    fn mark_last_open_scope_closed(&mut self, before: usize) -> Option<String> {
        let start_idx = self.messages[..before].iter().rposition(|m| {
            matches!(
                &m.role,
                DisplayRole::ScopeDivider(div)
                    if matches!(div.kind, ScopeDividerKind::Start { closed: false, .. })
            )
        })?;
        let DisplayRole::ScopeDivider(start_div) = &mut self.messages[start_idx].role else {
            return None;
        };
        let ScopeDividerKind::Start { closed, .. } = &mut start_div.kind else {
            return None;
        };
        *closed = true;
        self.open_scope.take();
        Some(start_div.scope_id.clone())
    }

    pub fn close_open_scope(&mut self) {
        let Some(scope_id) = self.mark_last_open_scope_closed(self.messages.len()) else {
            return;
        };
        self.messages.push(DisplayMessage::new(
            DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                scope_id,
                kind: ScopeDividerKind::End {
                    outcome: String::new(),
                    stats_line: None,
                    replayed: false,
                },
            })),
            String::new(),
        ));
        self.cache.clear();
    }

    fn handle_scope_tool_done(
        &mut self,
        event: &ToolDoneEvent,
        scope_stats: Option<String>,
    ) -> bool {
        let Some(idx) = self
            .messages
            .iter()
            .rposition(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == event.id))
        else {
            return false;
        };
        let tool = event.tool.as_ref();
        if tool == SCOPE_OPEN_TOOL {
            self.open_scope.take();
            let goal = scope_string_arg(
                self.messages[idx].tool_raw_input.as_deref(),
                "goal",
                &self.messages[idx].text,
            );
            self.messages[idx] = DisplayMessage::new(
                DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                    scope_id: event.id.clone(),
                    kind: ScopeDividerKind::Start {
                        goal,
                        started_at: Some(Instant::now()),
                        closed: false,
                    },
                })),
                String::new(),
            );
            self.cache.clear();
            return true;
        }
        if tool == SCOPE_CLOSE_TOOL || tool == SCOPE_NEXT_TOOL {
            let outcome = extract_scope_outcome(&self.messages[idx], event);
            let next_goal = (tool == SCOPE_NEXT_TOOL).then(|| {
                scope_string_arg(
                    self.messages[idx].tool_raw_input.as_deref(),
                    "goal",
                    &self.messages[idx].text,
                )
            });
            let Some(scope_id) = self.mark_last_open_scope_closed(idx) else {
                return false;
            };

            self.messages[idx] = DisplayMessage::new(
                DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                    scope_id,
                    kind: ScopeDividerKind::End {
                        outcome,
                        stats_line: scope_stats,
                        replayed: false,
                    },
                })),
                String::new(),
            );
            if let Some(goal) = next_goal {
                let next_start = DisplayMessage::new(
                    DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                        scope_id: event.id.clone(),
                        kind: ScopeDividerKind::Start {
                            goal,
                            started_at: Some(Instant::now()),
                            closed: false,
                        },
                    })),
                    String::new(),
                );
                self.messages.insert(idx + 1, next_start);
            }
            self.cache.clear();
            return true;
        }
        false
    }

    fn scope_divider(&self, index: usize) -> Option<&ScopeDividerRole> {
        let msg = self.cache.get(index)?.msg_index?;
        match &self.messages.get(msg)?.role {
            DisplayRole::ScopeDivider(div) => Some(div),
            _ => None,
        }
    }

    fn scope_toggle_at(&self, pointer: Position, area: Rect) -> Option<(usize, Rect)> {
        if !area.contains(pointer) {
            return None;
        }
        let pos = self
            .layout()
            .advance(self.scroll, u32::from(pointer.y - area.y));
        if pos.row != 0 {
            return None;
        }
        self.scope_divider(pos.seg)?;
        let columns = scope_toggle_columns(self.cache.get(pos.seg)?.lines().first()?)?;
        let rect = Rect::new(
            area.x + columns.start,
            pointer.y,
            columns.end - columns.start,
            1,
        );
        rect.contains(pointer).then_some((pos.seg, rect))
    }

    fn toggle_scope(&mut self, index: usize) -> Option<usize> {
        let (start, id) = (0..=index).rev().find_map(|i| {
            let div = self.scope_divider(i)?;
            matches!(div.kind, ScopeDividerKind::Start { closed: true, .. })
                .then_some((i, &div.scope_id))
        })?;
        let end = (index..self.cache.len()).find(|&i| {
            self.scope_divider(i).is_some_and(|div| {
                &div.scope_id == id && matches!(div.kind, ScopeDividerKind::End { .. })
            })
        })?;
        let id = id.clone();
        let collapse = self.expanded_scopes.remove(&id);
        if !collapse {
            self.expanded_scopes.insert(id);
        }
        self.cache.set_scope_hidden(end, collapse);
        self.visible_images.clear();
        self.reflow_text_segment(start, self.viewport_width);
        self.reflow_text_segment(end, self.viewport_width);
        Some(if collapse { start } else { end })
    }

    fn scope_lines(&self, div: &ScopeDividerRole, index: usize) -> Vec<Line<'static>> {
        let adjacent = match div.kind {
            ScopeDividerKind::Start { closed: false, .. } => None,
            ScopeDividerKind::Start { closed: true, .. } => self.messages.get(index + 1),
            ScopeDividerKind::End { .. } => self.messages[..index].last(),
        };
        let steps = if adjacent.is_none_or(|msg| matches!(msg.role, DisplayRole::ScopeDivider(_))) {
            ScopeSteps::Unavailable
        } else if self.expanded_scopes.contains(&div.scope_id) {
            ScopeSteps::Expanded
        } else {
            ScopeSteps::Collapsed
        };
        build_scope_divider_lines(
            div,
            steps,
            self.viewport_width,
            self.started_at.elapsed().as_millis(),
        )
    }

    fn rebuild_open_scope_segment(&mut self) {
        let Some(msg_idx) = self.open_scope_index() else {
            return;
        };
        let DisplayRole::ScopeDivider(div) = &self.messages[msg_idx].role else {
            return;
        };
        let Some(seg_idx) = self.cache.find_by_msg_index(msg_idx) else {
            return;
        };
        let lines = self.scope_lines(div, msg_idx);
        if let Some(seg) = self.cache.get_mut(seg_idx) {
            seg.set_lines(lines);
        }
    }

    fn try_toggle_cached_notice(&mut self, seg_idx: usize, width: u16) -> bool {
        let msg_index = self.cache.get(seg_idx).and_then(|seg| seg.msg_index);
        let Some(msg) = msg_index
            .and_then(|idx| self.messages.get_mut(idx))
            .filter(|m| matches!(m.role, DisplayRole::Notice) && m.detail.is_some())
        else {
            return false;
        };
        msg.detail_expanded = !msg.detail_expanded;
        self.reflow_text_segment(seg_idx, width);
        true
    }

    fn elapsed_due(&self) -> Option<Duration> {
        self.cache.animated().filter_map(Segment::elapsed_due).min()
    }

    fn update_spinners(&mut self) {
        let elapsed = self.started_at.elapsed().as_millis();
        let spinner_span = Span::styled(spinner_str(elapsed), theme::current().spinner);
        let (frame, style) = tool_group::busy_spinner_frame(elapsed);
        let group_spinner_span = Span::styled(format!("{frame} "), style);
        self.cache.update_animations(|seg| {
            let is_group = seg
                .msg_index
                .and_then(|index| self.messages.get(index))
                .is_some_and(|msg| matches!(&msg.role, DisplayRole::ToolGroup(_)));
            seg.update_spinners(if is_group {
                &group_spinner_span
            } else {
                &spinner_span
            });
            seg.update_elapsed();
        });
    }

    fn drain_highlights(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        while let Some(result) = self.hl_worker.try_recv() {
            if let Some(seg) = self.cache.get_mut(result.seg_idx)
                && seg.matches_pending_highlight(result.id)
            {
                seg.apply_highlight_result(result.lines);
                dirty = Dirty::YES;
            }
        }
        dirty
    }

    fn rebuild_tool_segment(&mut self, id: &str) {
        if let Some(idx) = self.cache.find_by_tool_id(id)
            && !self.cache.segments()[idx].deferred_tool()
        {
            self.reflow_segment(idx, self.viewport_width);
        }
    }

    fn rebuild_line_cache(&mut self, live_svgs: &mut Vec<SvgPreview>) {
        if !self.cache.needs_rebuild(self.messages.len()) {
            return;
        }
        let start = self.cache.msg_count();
        let mut in_scope = self.messages[..start]
            .iter()
            .rev()
            .find_map(|m| match &m.role {
                DisplayRole::ScopeDivider(div) => Some(matches!(
                    div.kind,
                    ScopeDividerKind::Start { closed: false, .. }
                )),
                _ => None,
            })
            .unwrap_or(false);
        for i in start..self.messages.len() {
            let msg = &self.messages[i];

            if let DisplayRole::ScopeDivider(div) = &msg.role {
                match &div.kind {
                    ScopeDividerKind::Start { .. } => {
                        self.cache.push_spacer_if_needed(SegmentFrame::Inset);
                        in_scope = true;
                    }
                    ScopeDividerKind::End { .. } => {
                        let prev_is_start = i.checked_sub(1).is_some_and(|prev| {
                            matches!(
                                &self.messages[prev].role,
                                DisplayRole::ScopeDivider(prev_div)
                                    if matches!(prev_div.kind, ScopeDividerKind::Start { .. })
                            )
                        });
                        if in_scope && !prev_is_start {
                            self.cache.push_spacer_if_needed(SegmentFrame::ScopeBox);
                        }
                        in_scope = false;
                        if !self.expanded_scopes.contains(&div.scope_id) {
                            self.cache.set_scope_hidden(self.cache.len(), true);
                        }
                    }
                }
                let lines = self.scope_lines(div, i);
                self.cache.push(Segment::with_lines(lines, Some(i)));
                continue;
            }

            let seg_frame = SegmentFrame::for_scope(in_scope);
            let msg_width = seg_frame.inner_width(self.viewport_width);
            if let DisplayRole::Tool(t) = &msg.role {
                self.cache.push_spacer_if_needed(seg_frame);
                let mut seg = Segment::with_tool(t.id.clone());
                seg.frame = seg_frame;
                seg.msg_index = Some(i);
                seg.stale = true;
                let seg_idx = self.cache.len();
                self.cache.push(seg);
                let instructions = msg
                    .tool_output
                    .as_deref()
                    .and_then(ToolOutput::instructions)
                    .is_some_and(|blocks| !blocks.is_empty());
                self.cache
                    .reserve_instructions(&t.id, seg_frame, instructions.then_some(i));
                if t.status == ToolStatus::InProgress {
                    self.reflow_segment(seg_idx, self.viewport_width);
                }
            } else if let DisplayRole::ToolGroup(g) = &msg.role {
                let tl = tool_group::build_tool_group_lines(
                    g,
                    msg_width,
                    self.started_at.elapsed().as_millis(),
                    self.compact_lines,
                    self.hovered_compact.as_ref(),
                );
                let id = g.id.clone();
                self.cache.push_spacer_if_needed(seg_frame);
                let mut seg = Segment::with_tool(id);
                seg.msg_index = Some(i);
                seg.frame = seg_frame;
                seg.apply_highlight(tl, &self.hl_worker, self.cache.len());
                self.cache.push(seg);
            } else {
                let mut seg = Segment::with_lines(Vec::new(), Some(i));
                if matches!(msg.role, DisplayRole::Assistant) && msg.plan_path.is_none() {
                    seg.svgs = self
                        .cache
                        .take_svgs(Some(i))
                        .unwrap_or_else(|| mem::take(live_svgs));
                }
                let view = message_view(
                    msg,
                    self.image_picker.as_ref().map(|_| &mut seg.svgs),
                    self.thinking_lines,
                    self.clock_format,
                    self.mermaid_theme,
                    msg_width,
                );
                if let Some(divider) = turn_divider(i, msg, self.clock_format, msg_width) {
                    if matches!(msg.role, DisplayRole::Assistant) {
                        self.cache
                            .dim_progress_before(self.cache.len(), &self.messages);
                    }
                    let mut spacer = Segment::framed_spacer(seg_frame);
                    spacer.divider = Some(divider);
                    self.cache.push(spacer);
                } else {
                    self.cache.push_spacer_if_needed(seg_frame);
                }
                seg.set_lines(view.lines);
                seg.is_user = matches!(msg.role, DisplayRole::User);
                seg.gutter = view.gutter;
                seg.frame = seg_frame;
                seg.truncation.output = view.collapsed;
                seg.set_images(message_images(msg));
                self.cache.push(seg);
            }
        }
        self.cache.mark_built(self.messages.len());
    }

    /// Clamps the scroll position against the document end and applies the
    /// bottom pin.
    fn resolve_scroll(&mut self, has_selection: bool) {
        let bottom = self.layout().bottom(self.viewport_height);
        self.scroll = self.layout().clamp(self.scroll.min(bottom));
        if !has_selection {
            if self.scroll >= bottom {
                self.auto_scroll = true;
            }
            if self.auto_scroll {
                self.scroll = bottom;
            }
        }
    }

    /// Re-lays out the stale segments the viewport plus its margin reaches.
    /// The scroll position names a segment, so reflowing cannot slide the
    /// content the reader is looking at; the window only has to cover what is
    /// on screen. Skipping the rest only costs fidelity, see
    /// [`Segment::stale`].
    ///
    /// Heights are counted after each segment is reflowed, so the window is
    /// right the first time.
    fn reflow_viewport(&mut self, width: u16) {
        let viewport = u32::from(self.viewport_height);
        let margin = viewport.saturating_mul(REFLOW_MARGIN_VIEWPORTS);
        // The first visible row sits `scroll.row` rows into the starting
        // segment, so the downward window has to clear those before it starts
        // covering the viewport.
        let below = viewport
            .saturating_add(margin)
            .saturating_add(u32::from(self.scroll.row));
        let start = self.scroll.seg.min(self.cache.len().saturating_sub(1));

        self.reflow_run(start..self.cache.len(), below, width);
        self.reflow_run((0..start).rev(), margin, width);
    }

    fn reflow_run(&mut self, indices: impl Iterator<Item = usize>, row_budget: u32, width: u16) {
        let mut rows = 0;
        for i in indices {
            if rows >= row_budget {
                return;
            }
            let Some(seg) = self.reflowed_segment(i, width) else {
                continue;
            };
            if seg.divider.is_some() {
                self.fit_divider(i, width);
            }
            rows += u32::from(self.cache.segments()[i].height(width));
            self.send_pending_restore(i);
        }
    }

    fn reflowed_segment(&mut self, index: usize, width: u16) -> Option<&Segment> {
        let seg = self.cache.get(index)?;
        if seg.hidden_by_scope {
            return None;
        }
        if seg.stale {
            self.reflow_segment(index, width);
        }
        self.cache.get(index)
    }

    fn fit_divider(&mut self, index: usize, width: u16) {
        let blank_above = (0..index).rev().find_map(|i| {
            let prev = self.reflowed_segment(i, width)?;
            (prev.height(width) > 0).then(|| prev.ends_blank(width))
        });
        let blank_below = self
            .reflowed_segment(index + 1, width)
            .is_some_and(|next| next.starts_blank(width));
        self.cache
            .set_divider_spacing(index, blank_above.unwrap_or(false), blank_below);
    }

    /// The reflow window is what the reader is about to see, which makes it
    /// the moment a held back restore becomes worth its cost.
    fn send_pending_restore(&mut self, seg_idx: usize) {
        if let Some(id) = self
            .cache
            .get(seg_idx)
            .and_then(|s| s.tool_id.as_deref())
            .and_then(|id| self.pending_restores.take(id))
        {
            self.send_restore(&id);
        }
    }

    fn reflow_segment(&mut self, seg_idx: usize, width: u16) {
        // Clear up front so a reflow that bails early (message gone, empty
        // instructions) costs one frame of old-width lines instead of
        // retrying forever.
        let Some(seg) = self.cache.get_mut(seg_idx) else {
            return;
        };
        seg.stale = false;
        if let Some(divider) = &seg.divider {
            let i = divider.msg_index;
            seg.divider = turn_divider(
                i,
                &self.messages[i],
                self.clock_format,
                seg.inner_width(width),
            );
            return;
        }
        let Some(id) = seg.tool_id.as_deref() else {
            self.reflow_text_segment(seg_idx, width);
            return;
        };
        let Some(msg_idx) = seg.msg_index else { return };
        let msg = &self.messages[msg_idx];
        let frame = seg.frame;
        let tl = match &msg.role {
            DisplayRole::Tool(t) if t.id != id => {
                self.rebuild_instructions(seg_idx, msg_idx);
                return;
            }
            DisplayRole::Tool(t) => {
                let exp = self.expanded_tools.get(id).copied().unwrap_or_default();
                Self::build_tool_segment_lines(msg, t.status, &self.rctx_for(frame), exp)
            }
            DisplayRole::ToolGroup(group) => tool_group::build_tool_group_lines(
                group,
                frame.inner_width(width),
                self.started_at.elapsed().as_millis(),
                self.compact_lines,
                self.hovered_compact.as_ref(),
            ),
            _ => return,
        };
        self.cache
            .update_tool(seg_idx, tl, &self.hl_worker)
            .set_images(message_images(msg));
    }

    fn reflow_text_segment(&mut self, seg_idx: usize, width: u16) {
        let Some(msg_idx) = self.cache.get(seg_idx).and_then(|seg| seg.msg_index) else {
            return;
        };
        let Some(msg) = self.messages.get(msg_idx) else {
            return;
        };
        if let DisplayRole::ScopeDivider(div) = &msg.role {
            let lines = self.scope_lines(div, msg_idx);
            if let Some(seg) = self.cache.get_mut(seg_idx) {
                seg.set_lines(lines);
            }
            return;
        }
        let Some(seg) = self.cache.get_mut(seg_idx) else {
            return;
        };
        let inner_width = seg.inner_width(width);
        let view = message_view(
            msg,
            self.image_picker.as_ref().map(|_| &mut seg.svgs),
            self.thinking_lines,
            self.clock_format,
            self.mermaid_theme,
            inner_width,
        );
        seg.gutter = view.gutter;
        seg.set_lines(view.lines);
        seg.truncation.output = view.collapsed;
    }
}

/// A finished row keeps the rules and the padding painted for the terminal it
/// ended on. When the pane is narrower now, those give way first, so a row
/// wraps only when its text does not fit.
fn shrink_fills(lines: &mut [Line<'static>], width: u16) {
    let dim = theme::current().tool_dim;
    let is_fill = |span: &Span| {
        let text = span.content.as_ref();
        span.style == dim
            && FILL_CHARS
                .iter()
                .any(|&fill| text.starts_with(fill) && text.trim_start_matches(fill).is_empty())
    };
    for line in lines {
        let overflow = line.width().saturating_sub(usize::from(width));
        if overflow > 0
            && let Some(span) = line.spans.iter_mut().rfind(|span| is_fill(span))
        {
            let kept = span.width().saturating_sub(overflow).max(1);
            span.content = span.content.chars().take(kept).collect();
        }
    }
}

/// An image the message carries is all there is to see, so a terminal without
/// graphics gets an `[image]` line in its place. A tool's image already has a
/// header naming the file above it, so it needs no stand-in.
fn message_images(
    msg: &DisplayMessage,
) -> impl Iterator<Item = (ImageSource, Option<&'static str>)> + '_ {
    msg.images
        .iter()
        .map(|source| (source.clone(), Some(IMAGE_PLACEHOLDER)))
        .chain(match msg.tool_output.as_deref() {
            Some(ToolOutput::Image { source, .. }) => Some((source.clone(), None)),
            _ => None,
        })
}

fn message_style(role: &DisplayRole) -> RoleStyle {
    match role {
        DisplayRole::User => user_style(),
        DisplayRole::Assistant => assistant_style(),
        DisplayRole::Thinking => thinking_style(),
        DisplayRole::Error => error_style(),
        DisplayRole::Done => done_style(),
        DisplayRole::Notice | DisplayRole::ReplyStats => notice_style(),
        DisplayRole::PluginItem(item) => plugin_item_style(item.status),
        DisplayRole::Tool(_) | DisplayRole::ToolGroup(_) | DisplayRole::ScopeDivider(_) => {
            unreachable!()
        }
    }
}

/// A plugin item draws its own row: it is not a tool call, so it must not
/// look like one.
fn plugin_item_style(status: ChatItemStatus) -> RoleStyle {
    let (accent, text_style) = match status {
        ChatItemStatus::Running => (theme::current().tool_dim, theme::current().tool_dim),
        ChatItemStatus::Done => (theme::current().tool_success, theme::current().assistant),
        ChatItemStatus::Failed => (theme::current().tool_error, theme::current().error),
        ChatItemStatus::Cancelled => (
            theme::current().todo_cancelled,
            theme::current().todo_cancelled,
        ),
    };
    RoleStyle {
        marker: BLANK_MARKER,
        marker_style: accent,
        label: "",
        text_style,
        use_markdown: false,
    }
}

/// A plan message draws its own rule and path instead of the role label.
fn message_label(msg: &DisplayMessage, style: &RoleStyle) -> &'static str {
    if msg.plan_path.is_some() {
        ""
    } else {
        style.label
    }
}

fn message_gutter(msg: &DisplayMessage, style: &RoleStyle) -> Option<Span<'static>> {
    if msg.plan_path.is_some() {
        None
    } else if let Some(end) = msg.task_end {
        Some(outcome_glyph(end))
    } else if matches!(msg.role, DisplayRole::Notice) && msg.detail.is_some() {
        // A report carries a body but settles no task: mark it as incoming
        // information rather than leaving the gutter blank.
        Some(Span::styled(REPORT_INDICATOR, theme::current().tool_dim))
    } else {
        Some(style.gutter())
    }
}

/// Starts with the marker and label the reader sees, so a query for "❯" or
/// "thinking>" lands on them too. A blank marker trims down to nothing, and
/// collapsed thinking draws its header from the same label, so neither needs
/// a case of its own.
fn message_search_text(msg: &DisplayMessage) -> String {
    if let DisplayRole::ScopeDivider(div) = &msg.role {
        return match &div.kind {
            ScopeDividerKind::Start { goal, .. } => format!("scope {goal}"),
            ScopeDividerKind::End {
                outcome,
                stats_line,
                ..
            } => match stats_line {
                Some(stats) => format!("{outcome} {stats}"),
                None => outcome.clone(),
            },
        };
    }
    if let DisplayRole::PluginItem(item) = &msg.role {
        return format!("{}{}", item.name, msg.text);
    }
    let style = message_style(&msg.role);
    let marker = if message_gutter(msg, &style).is_some() {
        style.marker.trim_start()
    } else {
        ""
    };
    format!("{marker}{}{}", message_label(msg, &style), msg.text)
}

fn svg_lines(
    text: &str,
    body: u16,
    svgs: &mut Vec<SvgPreview>,
    streaming: bool,
    mermaid_theme: MermaidTheme,
) -> Option<Vec<Line<'static>>> {
    if !text.contains("```") {
        svgs.clear();
        return None;
    }
    let style = assistant_style();
    let render = |part: &str| {
        text_to_lines(
            part,
            "",
            style.text_style,
            style.label_style(),
            body,
            streaming.then_some(STREAMING_MAX_LINE_BYTES),
        )
    };
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut row = 0u16;
    let mut count = 0;
    for (range, lang, code) in maki_markdown::streaming_diagram_fences(text) {
        let preview = match code {
            None if !streaming => break,
            None => Ok(None),
            Some("") => Err("Empty SVG"),
            Some(code) if code.len() > MAX_SVG_BYTES => Err(SVG_SIZE_LIMIT),
            Some(code) => {
                let matches = |svg: &SvgPreview| match lang {
                    DiagramLang::Svg => svg.image.matches_svg(code),
                    DiagramLang::Mermaid => svg.image.matches_mermaid(code, mermaid_theme),
                };
                if !svgs.get(count).is_some_and(matches) {
                    svgs.truncate(count);
                    let image = match lang {
                        DiagramLang::Svg => InlineImage::svg(code),
                        DiagramLang::Mermaid => InlineImage::mermaid(code, mermaid_theme),
                    };
                    svgs.push(SvgPreview { image, row: None });
                }
                let svg = &mut svgs[count];
                count += 1;
                svg.row = None;
                if let Some(reason) = svg.image.failure_reason() {
                    Err(reason)
                } else {
                    Ok(Some(svg))
                }
            }
        };
        if preview.is_err() && matches!(lang, DiagramLang::Mermaid) {
            continue;
        }
        let before = text[offset..range.start].trim_matches('\n');
        if !before.is_empty() {
            if offset != 0 {
                lines.push(Line::default());
                row = row.saturating_add(1);
            }
            let part = render(before);
            row = row.saturating_add(total_rows(&part, body));
            lines.extend(part);
        }
        match preview {
            Err(reason) => {
                let hint = Line::styled(
                    format!("{SVG_UNAVAILABLE} · {reason}"),
                    theme::current().tool_dim,
                );
                row = row.saturating_add(Measure::new(body).rows(&hint));
                lines.push(hint);
                let source = render(text[range.clone()].trim_matches('\n'));
                row = row.saturating_add(total_rows(&source, body));
                lines.extend(source);
            }
            Ok(Some(svg)) if svg.image.height() > 0 => {
                svg.row = Some(row);
                let height = svg.image.height();
                lines.resize(lines.len() + usize::from(height), Line::default());
                row = row.saturating_add(height);
            }
            Ok(_) => {
                let pending = Line::styled(SVG_PENDING, theme::current().tool_dim);
                row = row.saturating_add(Measure::new(body).rows(&pending));
                lines.push(pending);
            }
        }
        offset = range.end;
    }
    svgs.truncate(count);
    if offset == 0 {
        return None;
    }
    let rest = text[offset..].trim_start_matches('\n');
    if !rest.is_empty() {
        lines.push(Line::default());
        lines.extend(render(rest));
    }
    Some(lines)
}

struct MessageView {
    lines: Vec<Line<'static>>,
    gutter: Option<Span<'static>>,
    /// Thinking drawn collapsed, which is what makes a click on it expand it.
    collapsed: bool,
}

/// A non-Tool message's lines at the body width of `width`, with the gutter
/// they sit behind.
fn message_view(
    msg: &DisplayMessage,
    svgs: Option<&mut Vec<SvgPreview>>,
    mode: ThinkingLines,
    clock_format: ClockFormat,
    mermaid_theme: MermaidTheme,
    width: u16,
) -> MessageView {
    let style = message_style(&msg.role);
    let gutter = message_gutter(msg, &style);
    let body = if gutter.is_some() {
        body_width(width)
    } else {
        width
    };
    if let DisplayRole::PluginItem(item) = &msg.role {
        let label = format!("{}  ", item.name);
        return MessageView {
            lines: plain_lines(
                &msg.text,
                &label,
                style.text_style,
                theme::current().tool_dim,
            ),
            gutter,
            collapsed: false,
        };
    }
    if matches!(msg.role, DisplayRole::Thinking)
        && let Some(lines) = thinking::collapsed_view(
            thinking::tail_rows(mode, msg.thinking_expanded),
            thinking::line_count(&msg.text),
            CLICKABLE,
            |rows| thinking::render_tail(&msg.text, rows, body, style.text_style, None),
        )
    {
        return MessageView {
            lines,
            gutter,
            collapsed: true,
        };
    }
    let mut lines = if matches!(msg.role, DisplayRole::Assistant)
        && msg.plan_path.is_none()
        && let Some(svgs) = svgs
        && let Some(lines) = svg_lines(&msg.text, body, svgs, false, mermaid_theme)
    {
        lines
    } else if matches!(msg.role, DisplayRole::Notice)
        && msg.detail.is_some()
        && msg.task_end.is_none()
    {
        let mut remaining = body.saturating_sub(NOTICE_COLLAPSED_MARK.cell_width());
        let preview_end = msg
            .text
            .grapheme_indices(true)
            .take_while(|(_, grapheme)| {
                let cells = grapheme.cell_width();
                if grapheme.contains(['\r', '\n']) || cells > remaining {
                    return false;
                }
                remaining -= cells;
                true
            })
            .last()
            .map_or(0, |(index, grapheme)| index + grapheme.len());
        let preview = msg.text[..preview_end].trim_end().to_owned();
        vec![Line::styled(preview, style.text_style)]
    } else {
        build_message_lines(msg, &style, clock_format, body, width)
    };
    if matches!(msg.role, DisplayRole::Notice)
        && let Some(detail) = &msg.detail
    {
        push_notice_detail(&mut lines, detail, msg.detail_expanded, body);
    }
    MessageView {
        lines,
        gutter,
        collapsed: false,
    }
}

fn push_notice_detail(
    lines: &mut Vec<Line<'static>>,
    detail: &NoticeDetail,
    expanded: bool,
    width: u16,
) {
    let mark = if expanded {
        NOTICE_EXPANDED_MARK
    } else {
        NOTICE_COLLAPSED_MARK
    };
    if let Some(last) = lines.last_mut() {
        last.spans
            .push(Span::styled(mark, notice_style().text_style));
    }
    if expanded {
        lines.extend(notice_detail_lines(detail, width));
    }
}

/// Fading every span, highlights too, keeps the output quieter than the
/// conversation while it stays easy to read.
fn notice_detail_lines(detail: &NoticeDetail, width: u16) -> impl Iterator<Item = Line<'static>> {
    let text_style = theme::current().assistant;
    let lines = if detail.markdown {
        text_to_lines(&detail.text, "", text_style, text_style, width, None)
    } else {
        plain_lines(&detail.text, "", text_style, text_style)
    };
    lines.into_iter().map(|mut line| {
        for span in &mut line.spans {
            span.style = theme::dim_style(span.style, NOTICE_DETAIL_DIM);
        }
        line
    })
}

fn message_timestamp(msg: &DisplayMessage, format: ClockFormat) -> Option<String> {
    msg.timestamp.clone().or_else(|| {
        msg.created_at
            .map(|ms| format_message_timestamp(ms, format))
    })
}

fn turn_divider(
    index: usize,
    msg: &DisplayMessage,
    format: ClockFormat,
    width: u16,
) -> Option<Box<TurnDivider>> {
    let accent = match msg.role {
        DisplayRole::User => theme::current().user,
        DisplayRole::Assistant => theme::current().assistant_prefix,
        _ => return None,
    };
    let timestamp = message_timestamp(msg, format)?;
    let rule = theme::dim_style(accent, DIVIDER_DIM);
    let mut remaining = width;
    let mut suffix = Vec::new();
    let clock_width = timestamp.cell_width() + DIVIDER_TAIL.cell_width() + 1;
    if !timestamp.is_empty() && clock_width < width {
        remaining -= clock_width;
        if let Some(elapsed) = msg.turn_elapsed {
            let duration = tool_group::format_group_duration(elapsed);
            let cols = duration.cell_width() + DIVIDER_SEPARATOR.cell_width();
            if cols + DIVIDER_ACCENT.cell_width() <= remaining {
                remaining -= cols;
                suffix.push(Span::styled(duration, theme::current().timestamp));
                suffix.push(Span::styled(DIVIDER_SEPARATOR, rule));
            }
        }
        suffix.push(Span::styled(timestamp, accent));
        suffix.push(Span::styled(DIVIDER_TAIL, rule));
    }
    let (head, _, used) = split_first_row(DIVIDER_ACCENT, remaining);
    let mut line = Line::from(vec![
        Span::styled(head, accent),
        Span::styled("─".repeat(usize::from(remaining - used)), rule),
    ]);
    if !suffix.is_empty() {
        line.push_span(" ");
        line.spans.extend(suffix);
    }
    Some(Box::new(TurnDivider::new(index, line)))
}

/// Builds lines for a message, right-aligning the timestamp on the first line.
fn build_timestamped_message_lines(
    text: &str,
    timestamp: String,
    body: u16,
    text_style: Style,
    label_style: Style,
) -> Vec<Line<'static>> {
    let text = text.trim_start_matches('\n').trim_end();
    let timestamp = Span::styled(timestamp, theme::current().timestamp);
    let text_width = usize::from(body).saturating_sub(timestamp.width());
    if text_width <= 2 || timestamp.content.is_empty() {
        return plain_lines(text, "", text_style, label_style);
    }

    let mut raw_lines = text.lines();
    let (head, tail, used) = split_first_row(
        raw_lines.next().unwrap_or_default(),
        (text_width - 1) as u16,
    );
    let mut lines = vec![Line::from(vec![
        Span::styled(head.to_owned(), text_style),
        Span::raw(" ".repeat(text_width - usize::from(used))),
        timestamp,
    ])];
    for line in Some(tail)
        .filter(|s| !s.is_empty())
        .into_iter()
        .chain(raw_lines)
    {
        lines.push(Line::from(Span::styled(line.to_owned(), text_style)));
    }
    lines
}

/// Builds ratatui lines for a non-Tool message shown in full at the given
/// width. Shared by `rebuild_line_cache` (new messages) and
/// `reflow_text_segment` (stale-on-resize messages) so both paths produce
/// identical segments. Plan rules span the full `width`, prose the `body`.
fn build_message_lines(
    msg: &DisplayMessage,
    style: &RoleStyle,
    clock_format: ClockFormat,
    body: u16,
    width: u16,
) -> Vec<Line<'static>> {
    let prefix = message_label(msg, style);
    let text = if !msg.images.is_empty() && msg.text == IMAGE_PLACEHOLDER {
        ""
    } else {
        &msg.text
    };
    let mut lines = if style.use_markdown {
        text_to_lines(
            text,
            prefix,
            style.text_style,
            style.label_style(),
            body,
            None,
        )
    } else if matches!(msg.role, DisplayRole::Notice)
        && let Some(timestamp) = message_timestamp(msg, clock_format)
    {
        build_timestamped_message_lines(
            text,
            timestamp,
            body,
            style.text_style,
            style.label_style(),
        )
    } else {
        plain_lines(text, prefix, style.text_style, style.label_style())
    };
    if matches!(msg.role, DisplayRole::ReplyStats)
        && let Some(last) = lines.last_mut()
    {
        last.push_span("  ");
        last.push_span(Span::styled(OPEN_REPLY, theme::current().accent));
    }
    if let Some(pp) = &msg.plan_path {
        if !msg.text.is_empty() {
            let rule = hr_line(width, theme::current().plan_rule);
            lines.insert(0, rule.clone());
            lines.push(rule);
        } else {
            lines.clear();
        }
        if !msg.text.is_empty() {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            pp.to_owned(),
            theme::current().plan_path,
        )));
        lines.push(Line::from(Span::styled(
            format!(
                "{} to open in editor ($VISUAL / $EDITOR)",
                key::OPEN_EDITOR.label
            ),
            theme::current().tool_dim,
        )));
    }
    lines
}

fn scope_string_arg(raw_input: Option<&serde_json::Value>, key: &str, fallback: &str) -> String {
    raw_input
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.trim())
        .to_owned()
}

fn collect_group_thinking_ms(g: &ToolGroupRole, has_thinking: &mut bool, sum_ms: &mut u64) {
    for entry in &g.entries {
        if let GroupEntry::Thinking(th) = entry {
            *has_thinking = true;
            let dur = th
                .duration
                .or_else(|| th.started_at.map(|st| st.elapsed()))
                .map_or(0, |d| d.as_millis() as u64);
            *sum_ms += dur;
        }
    }
}

fn extract_scope_outcome(msg: &DisplayMessage, event: &ToolDoneEvent) -> String {
    let state = match event.output.as_ref() {
        ToolOutput::Plain(text) | ToolOutput::Markdown(text) | ToolOutput::ReadDir(text) => {
            text.state.as_ref()
        }
        _ => None,
    };
    state
        .and_then(|s| s.get("outcome"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            scope_string_arg(
                msg.tool_raw_input.as_deref(),
                "outcome",
                &event.output.as_text(),
            )
        })
}
