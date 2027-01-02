//! Rebuilds display messages from stored sessions. Tool outputs get syntax
//! highlighted, missing outputs fall back to plain text from `ToolResult`.

use jiff::Timestamp;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

use crate::app::tasks::{TaskClock, TaskOutcome, TaskParent, TaskStatus};
use crate::components::input::Draft;
use crate::components::messages::{ClickOutcome, MessagesPanel, PromptProgress, ScrollPos};
use crate::components::tool_display::{append_annotation, format_timestamp};
use crate::components::tool_group;
#[cfg(test)]
use crate::components::tool_group::CompactHover;
use crate::components::{
    BackgroundBadge, BackgroundOutcome, CompactDetail, DisplayMessage, DisplayRole, GroupEntry,
    GroupThinkingEntry, GroupToolEntry, NoticeDetail, ScopeDividerKind, ScopeDividerRole,
    ToolGroupRole, ToolRole, ToolStatus,
};
use crate::markdown::{truncate_lines, truncate_output};

use crate::selection::{DocPos, RowPos, Selection};
use maki_agent::agent::spine::{SCOPE_CLOSE_TOOL, SCOPE_NEXT_TOOL, SCOPE_OPEN_TOOL};
use maki_agent::tools::schema::TOOLCALL_REASON_FIELD;
use maki_agent::tools::{MAIN_TASK_ID, ToolInvocation, ToolRegistry};
use maki_agent::types::ALLOWED_BY;
use maki_agent::{
    AgentEvent, BufferSnapshot, ClosedScope, DisplayItem, DoneReason, SessionControl, SharedBuf,
    SpineState, SteerKind, ToolDoneEvent, ToolOutput, ToolStartEvent, TurnTiming, display_order,
    observation_detail, tool_retry_prompt,
};
use maki_config::{ClockFormat, ToolOutputLines, UiConfig, in_herdr_terminal};
use maki_lua::{ChatItem, ChatItemStatus, LuaCommandInfo, WinView};
use maki_providers::{
    ContentBlock, ImageSource, Message, ReplyStats, RequestOptions, Role, TokenUsage, format_tokens,
};
use maki_storage::id::MakiId;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use crate::repaint::{Cadence, Dirty};

pub(crate) const DONE_TEXT: &str = "Done!";
pub(crate) const ERROR_TEXT: &str = "Error";
pub(crate) const CANCELLED_TEXT: &str = "Cancelled";
const COMPACTING_TEXT: &str = "Compacting...";
pub(crate) const LOST_TEXT: &str = "Lost";
/// One notice per streak: a wedged model can spend twenty nudges, and twenty
/// identical bubbles bury the conversation they are about.
const NUDGE_TEXT: &str = "Model stalled after tool calls, nudging...";
const REWRITTEN_PREFIX: &str = "A plugin rewrote this message. The model got:";
const DROPPED_PREFIX: &str = "A plugin kept this message from the model:";
const CONTINUED_PREFIX: &str = "A plugin kept the agent going:";
const COMPACT_DEFERRED_PREFIX: &str =
    "A plugin paused an automatic compaction. The model was told:";
const COMPACT_CONTINUED_PREFIX: &str = "A plugin told the model after the compaction:";
pub(crate) const INBOX_DROPPED_SUFFIX: &str =
    " queued message(s) dropped: the subagent finished first";

pub enum ChatEventResult {
    Continue,
    Done,
    Error(String),
}

/// A call this chat's agent started that has not reported done.
pub(crate) struct RunningCall {
    pub(crate) id: String,
    pub(crate) tool: Arc<str>,
}

pub struct Chat {
    pub name: String,
    /// The task's short description beside its codename, when it had one.
    pub description: Option<String>,
    /// The plugin that opened this task with `maki.agent.session`. A tool task
    /// has none: it lives for one turn of the main chat and is swept with it,
    /// while a plugin task answers only to its plugin and to Esc in its tab.
    pub(crate) plugin: Option<Arc<str>>,
    /// A plugin task between runs: its run ended, its session did not. Kept
    /// by [`Self::track_run`] from the runs' own events.
    pub(crate) idle: bool,
    /// Its run waits on expired credentials for the user's Enter. Any later
    /// event of the run, or the chat's end, lifts it, so it never goes stale.
    pub(crate) auth_parked: bool,
    /// Shows a call moved off its turn. The call is out until its final
    /// result, whatever its runs do in between, so it never reads idle.
    pub(crate) backs_moved_call: bool,
    /// The moved call `/tasks` lists this task under.
    pub(crate) parent: Option<TaskParent>,
    pub(crate) clock: Option<TaskClock>,
    pub context_size: u32,
    pub model_id: Option<String>,
    /// A subagent's own settings; `None` on the main chat, which reads the
    /// session's.
    pub opts: Option<RequestOptions>,
    /// A running subagent's control, whose inbox takes messages typed in its
    /// chat. Taken when the chat finishes, since nothing would drain it after
    /// that.
    pub(crate) control: Option<Arc<SessionControl>>,
    /// Where a subagent's permission answers go. It lives until the chat
    /// finishes, not the turn, so a subagent moved off its turn can still be
    /// answered.
    pub(crate) answer_tx: Option<UnboundedSender<String>>,
    /// Parked while another chat is in front, see `App::set_active_chat`.
    pub(crate) draft: Draft,
    pending_turn_usage: Option<String>,
    /// Wall-clock and token counters for the current user turn, filled from
    /// each live `TurnComplete` and rendered once on `Done`/`Error`.
    pending_turn_stats: ReplyStats,
    scope_turn_stats: Option<ReplyStats>,
    messages_panel: MessagesPanel,
    /// The ending and the index of the bubble announcing it, so a later, better
    /// informed outcome can fix that bubble instead of appending a second one.
    finish: Option<(TaskOutcome, usize)>,
    /// Candidates only: a row can stop running without a `ToolDone` (a cancel,
    /// a retry), so [`Self::running_calls`] checks each against its row.
    running_calls: Vec<RunningCall>,
}

impl Chat {
    /// A chat belongs to one session for life: every path that changes
    /// `App::state.session` rebuilds the chats after the swap. `task_id` is
    /// `None` for the main chat, the subagent's `tool_use_id` otherwise.
    pub fn new(
        session_id: MakiId,
        task_id: Option<&str>,
        name: String,
        ui_config: UiConfig,
        lua_event_handle: maki_lua::EventHandle,
    ) -> Self {
        let mut messages_panel = MessagesPanel::new(ui_config, lua_event_handle);
        messages_panel.set_chat(session_id, task_id.map(Arc::from));
        Self {
            name,
            description: None,
            plugin: None,
            idle: false,
            auth_parked: false,
            backs_moved_call: false,
            parent: None,
            clock: None,
            context_size: 0,
            model_id: None,
            opts: None,
            control: None,
            answer_tx: None,
            draft: Draft::default(),
            pending_turn_usage: None,
            pending_turn_stats: ReplyStats::default(),
            scope_turn_stats: None,
            messages_panel,
            finish: None,
            running_calls: Vec::new(),
        }
    }

    pub(crate) fn reset_turn_stats(&mut self) {
        self.pending_turn_stats = ReplyStats::default();
    }

    /// The handle `maki.task` addresses a task by, see `app::tasks`.
    pub(crate) fn task_id(&self) -> Option<&Arc<str>> {
        self.messages_panel.task_id()
    }

    pub(crate) fn request_restores(&mut self) {
        self.messages_panel.request_restores();
    }

    pub(crate) fn defer_restores(&mut self) {
        self.messages_panel.defer_restores();
    }

    pub(crate) fn task_id_or_main(&self) -> Arc<str> {
        self.task_id()
            .map_or_else(|| Arc::from(MAIN_TASK_ID), Arc::clone)
    }

    pub(crate) fn task_status(&self) -> TaskStatus {
        match self.finish {
            Some((outcome, _)) => outcome.into(),
            None if self.idle && !self.backs_moved_call => TaskStatus::Idle,
            None => TaskStatus::Working,
        }
    }

    /// A plugin task that still answers to its plugin. Its session lives in
    /// the Lua host, so neither a rewind nor a reload of the chrome ends it.
    pub(crate) fn is_live_plugin_task_of(&self, session: MakiId) -> bool {
        self.plugin.is_some()
            && !self.is_finished()
            && self.messages_panel.session_id() == Some(session)
    }

    /// A run is working from any event of its own to its `Done` or `Error`.
    /// A run woken by a moved call's result opens without a prompt, so no
    /// single event marks the start. What trails a run, its transcript, its
    /// close and frozen renders, says nothing either way. Only a plugin task
    /// goes idle, but any run's own event means it no longer waits on auth.
    pub(crate) fn track_run(&mut self, event: &AgentEvent) {
        let idle = match event {
            AgentEvent::Done { .. } | AgentEvent::Error { .. } => true,
            AgentEvent::SubagentHistory { .. }
            | AgentEvent::StreamClosed
            | AgentEvent::ToolSnapshot { .. }
            | AgentEvent::ToolHeaderSnapshot { .. }
            | AgentEvent::LiveToolBuf { .. } => return,
            _ => false,
        };
        self.auth_parked = false;
        if self.plugin.is_some() {
            self.idle = idle;
        }
    }

    pub fn set_pending_turn_usage(&mut self, usage: String) {
        self.pending_turn_usage = Some(usage);
    }

    pub fn set_restore_channel(&mut self, event_tx: Option<maki_agent::EventSender>) {
        self.messages_panel.set_restore_channel(event_tx);
    }

    pub fn handle_event(&mut self, event: AgentEvent) -> ChatEventResult {
        self.handle_event_with_start(event, None)
    }

    pub(crate) fn handle_event_with_start(
        &mut self,
        event: AgentEvent,
        started_at: Option<Instant>,
    ) -> ChatEventResult {
        match event {
            AgentEvent::ThinkingDelta { text } => {
                self.messages_panel.clear_prompt_progress();
                self.messages_panel.thinking_delta(&text);
            }
            AgentEvent::TextDelta { text } => {
                self.messages_panel.clear_prompt_progress();
                self.messages_panel.text_delta(&text);
            }
            AgentEvent::ToolPending { id, name } => self.messages_panel.tool_pending(id, &name),
            AgentEvent::ToolArgsDelta { id, text } => {
                self.messages_panel.tool_args_delta(&id, &text)
            }
            AgentEvent::ToolStart(e) => {
                if !self.running_calls.iter().any(|call| call.id == e.id) {
                    self.running_calls.push(RunningCall {
                        id: e.id.clone(),
                        tool: Arc::clone(&e.tool),
                    });
                }
                self.messages_panel.tool_start(*e);
            }
            AgentEvent::ToolOutput { id, content } => {
                self.messages_panel.tool_output(&id, &content)
            }
            AgentEvent::ToolDone(e) => {
                self.running_calls.retain(|call| call.id != e.id);
                let tool = e.tool.as_ref();
                if tool == SCOPE_OPEN_TOOL {
                    if e.is_error && !self.messages_panel.has_open_scope() {
                        self.scope_turn_stats = None;
                    } else if !e.is_error {
                        self.scope_turn_stats.get_or_insert_default();
                    }
                    self.messages_panel.tool_done(*e);
                } else if (tool == SCOPE_CLOSE_TOOL || tool == SCOPE_NEXT_TOOL) && !e.is_error {
                    let is_next = tool == SCOPE_NEXT_TOOL;
                    let scope_stats = self.scope_turn_stats.take().and_then(|stats| {
                        stats_line(&stats, self.messages_panel.open_scope_thinking_ms())
                    });
                    self.messages_panel
                        .tool_done_with_scope_stats(*e, scope_stats);
                    if is_next {
                        self.scope_turn_stats = Some(ReplyStats::default());
                    }
                } else {
                    self.messages_panel.tool_done(*e);
                }
            }
            AgentEvent::TurnComplete(turn) => {
                self.pending_turn_stats.observe(turn.timing, turn.usage);
                let opens_scope = !self.messages_panel.has_open_scope()
                    && turn
                        .message
                        .tool_uses()
                        .any(|(_, name, _)| name == SCOPE_OPEN_TOOL);
                if self.messages_panel.has_open_scope() || opens_scope {
                    self.scope_turn_stats
                        .get_or_insert_default()
                        .observe(turn.timing, turn.usage);
                }
                for block in turn.message.content {
                    if let ContentBlock::Image { source } = block {
                        self.messages_panel.flush();
                        self.messages_panel.push_reply(DisplayMessage::with_images(
                            DisplayRole::Assistant,
                            String::new(),
                            vec![source],
                        ));
                    }
                }
            }
            AgentEvent::ToolResultsSubmitted { .. } => {
                if let Some(usage) = self.pending_turn_usage.take() {
                    self.messages_panel.set_turn_usage_on_last_tool(usage);
                }
            }
            AgentEvent::AutoCompacting { .. } => {}
            AgentEvent::CompactionStarted => {
                self.messages_panel.flush();
                self.messages_panel.push(DisplayMessage::new(
                    DisplayRole::Assistant,
                    COMPACTING_TEXT.into(),
                ));
            }
            AgentEvent::CompactionDone {
                context_size_before,
                context_size_after,
                duration_ms,
                has_open_scope,
                plugin,
                ..
            } => {
                self.messages_panel.flush();
                if !has_open_scope && self.messages_panel.has_open_scope() {
                    self.scope_turn_stats = None;
                    self.messages_panel.close_open_scope();
                }
                let source = plugin.map(|name| format!(" ({name})")).unwrap_or_default();
                self.messages_panel.push(DisplayMessage::new(
                    DisplayRole::Notice,
                    format!(
                        "Compacted in {:.1}s{source} · context {} → {} tokens",
                        Duration::from_millis(duration_ms).as_secs_f64(),
                        format_tokens(context_size_before),
                        format_tokens(context_size_after),
                    ),
                ));
            }
            // The App takes these before they reach a chat.
            AgentEvent::QueueItemConsumed { .. }
            | AgentEvent::PermissionRequest { .. }
            | AgentEvent::AuthRequired
            | AgentEvent::Retry { .. } => {}
            AgentEvent::QueueDrained | AgentEvent::RunStarted { .. } => {}
            AgentEvent::ToolMovable { id, movable } => {
                self.messages_panel.set_tool_movable(&id, movable);
            }
            // Parts belong to `/tasks`, which the App keeps, never to a transcript.
            AgentEvent::ToolParts { .. } => {}
            AgentEvent::Done { reason, .. } => {
                self.finish_turn(reason == DoneReason::EndTurn, started_at);
                return ChatEventResult::Done;
            }
            AgentEvent::Error { message, .. } => {
                self.finish_turn(false, started_at);
                return ChatEventResult::Error(message);
            }
            AgentEvent::Steered { kind, text } => {
                let prefix = match kind {
                    SteerKind::MessageRewritten => REWRITTEN_PREFIX,
                    SteerKind::MessageDropped => DROPPED_PREFIX,
                    SteerKind::Continued => CONTINUED_PREFIX,
                    SteerKind::CompactDeferred => COMPACT_DEFERRED_PREFIX,
                    SteerKind::CompactContinued => COMPACT_CONTINUED_PREFIX,
                };
                self.messages_panel.flush();
                self.messages_panel.push(DisplayMessage::new(
                    DisplayRole::Assistant,
                    format!("{prefix}\n\n{text}"),
                ));
            }
            AgentEvent::AllowedByPlugin { id, plugin } => self
                .messages_panel
                .annotate_tool(&id, &format!("{ALLOWED_BY} {plugin}")),
            AgentEvent::ToolSnapshot {
                id,
                snapshot,
                theme_gen,
            } => {
                self.messages_panel.tool_snapshot(&id, snapshot, theme_gen);
            }
            AgentEvent::ToolHeaderSnapshot {
                id,
                snapshot,
                theme_gen,
            } => {
                self.messages_panel
                    .tool_header_snapshot(&id, snapshot, theme_gen);
            }
            AgentEvent::Nudge => {
                self.messages_panel.flush();
                if self.messages_panel.last_message_text() != NUDGE_TEXT {
                    self.messages_panel.push(DisplayMessage::new(
                        DisplayRole::Assistant,
                        NUDGE_TEXT.into(),
                    ));
                }
            }
            AgentEvent::Notice { text } => {
                self.messages_panel.flush();
                self.messages_panel
                    .push(DisplayMessage::new(DisplayRole::Notice, text));
            }
            AgentEvent::ObservationLine {
                text,
                detail,
                markdown,
                end,
            } => {
                self.messages_panel.flush();
                self.messages_panel.push(task_notice(
                    text,
                    detail.map(|text| NoticeDetail { text, markdown }),
                    end.map(BackgroundOutcome::from),
                ));
            }
            AgentEvent::SubagentHistory { .. } | AgentEvent::StreamClosed => {}
            AgentEvent::LiveToolBuf { id, body } => {
                self.messages_panel.register_live_buf(id, body);
            }
            AgentEvent::PromptProgress {
                processed,
                total,
                cache,
            } => {
                self.messages_panel
                    .set_prompt_progress((processed < total).then_some(PromptProgress {
                        processed,
                        total,
                        cache,
                    }));
            }
        }
        ChatEventResult::Continue
    }

    pub fn scroll(&mut self, delta: i32) {
        self.messages_panel.scroll(delta);
    }

    pub(crate) fn scroll_timeline(&mut self, pos: Position, delta: i32) -> bool {
        self.messages_panel.scroll_timeline(pos, delta)
    }

    pub(crate) fn click_timeline(&mut self, pos: Position) -> bool {
        self.messages_panel.click_timeline(pos)
    }

    pub fn scroll_to_row(&mut self, doc_row: u32) {
        self.messages_panel.scroll_to_row(doc_row);
    }

    pub fn half_page(&self) -> i32 {
        self.messages_panel.half_page()
    }

    pub fn page(&self) -> i32 {
        self.messages_panel.page()
    }

    pub fn win_view(&self) -> WinView {
        self.messages_panel.win_view()
    }

    pub fn auto_scroll(&self) -> bool {
        self.messages_panel.auto_scroll()
    }

    pub fn scroll_to_top(&mut self) {
        self.messages_panel.scroll_to_top();
    }

    pub fn enable_auto_scroll(&mut self) {
        self.messages_panel.enable_auto_scroll();
    }

    pub fn scroll_to_segment(&mut self, segment_index: usize) {
        self.messages_panel.scroll_to_segment(segment_index);
    }

    pub fn restore_scroll(&mut self, scroll: ScrollPos, auto_scroll: bool) {
        self.messages_panel.restore_scroll(scroll, auto_scroll);
    }

    pub fn set_highlight_segment(&mut self, idx: Option<usize>) {
        self.messages_panel.set_highlight_segment(idx);
    }

    pub fn set_accent(&mut self, color: Color) {
        self.messages_panel.set_accent(color);
    }

    pub fn tick(&mut self) -> Dirty {
        self.messages_panel.tick()
    }

    pub fn cadence(&self) -> Cadence {
        self.messages_panel.cadence()
    }

    pub fn view(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        has_selection: bool,
        images_visible: bool,
        lua_commands: &[LuaCommandInfo],
    ) {
        self.messages_panel
            .view(frame, area, has_selection, images_visible, lua_commands);
    }

    pub fn scroll_pos(&self) -> ScrollPos {
        self.messages_panel.scroll_pos()
    }

    pub fn doc_pos_at(&self, rel_row: u16, col: u16) -> DocPos {
        self.messages_panel.doc_pos_at(rel_row, col)
    }

    pub fn project_row(&self, pos: DocPos) -> RowPos {
        self.messages_panel.project_row(pos)
    }

    pub fn segment_search_texts(&self) -> Vec<String> {
        self.messages_panel.segment_search_texts()
    }

    pub fn extract_selection_text(&mut self, sel: &Selection, msg_area: Rect) -> String {
        self.messages_panel.extract_selection_text(sel, msg_area)
    }

    pub fn messages(&self) -> &[DisplayMessage] {
        self.messages_panel.messages()
    }

    pub fn active_scope(&self) -> Option<&str> {
        self.messages_panel.active_scope_goal()
    }

    pub fn handle_click(&mut self, row: u16, col: u16, area: Rect) -> ClickOutcome {
        self.messages_panel.handle_click(row, col, area)
    }

    pub fn is_scroll_to_bottom_hit(&self, row: u16, col: u16, area: Rect) -> bool {
        self.messages_panel.is_scroll_to_bottom_hit(row, col, area)
    }

    pub fn toggle_click(&mut self, row: u16, area: Rect) -> ClickOutcome {
        self.messages_panel.toggle_click(row, area)
    }

    pub(crate) fn hover_messages(&mut self, pointer: Option<Position>, area: Rect) {
        self.messages_panel.hover_messages(pointer, area);
    }

    pub(crate) fn clear_hover(&mut self) {
        self.hover_messages(None, Rect::default());
    }

    #[cfg(test)]
    pub(crate) fn hovered_compact(&self) -> Option<&CompactHover> {
        self.messages_panel.hovered_compact()
    }

    #[cfg(test)]
    pub fn set_compact_tools(&mut self, compact: bool) {
        self.messages_panel.compact_tools = compact;
    }

    pub fn has_tool(&self, tool_id: &str) -> bool {
        self.messages_panel.has_tool(tool_id)
    }

    pub fn tool_snapshot(
        &mut self,
        tool_id: &str,
        snapshot: BufferSnapshot,
        theme_gen: Option<u64>,
    ) {
        self.messages_panel
            .tool_snapshot(tool_id, snapshot, theme_gen);
    }

    pub fn tool_header_snapshot(
        &mut self,
        tool_id: &str,
        snapshot: BufferSnapshot,
        theme_gen: Option<u64>,
    ) {
        self.messages_panel
            .tool_header_snapshot(tool_id, snapshot, theme_gen);
    }

    pub fn stream_reset(&mut self) {
        self.messages_panel.stream_reset();
    }

    fn finish_turn(&mut self, completed: bool, started_at: Option<Instant>) {
        self.messages_panel.flush();
        let now = Timestamp::now().as_millisecond() as u64;
        let marked = self
            .messages_panel
            .finish_reply(completed.then_some(now), started_at.map(|t| t.elapsed()));
        if let Some(line) = stats_line(
            &self.pending_turn_stats,
            self.messages_panel.current_turn_thinking_ms(),
        ) {
            self.messages_panel
                .push(stats_message(line, (!marked).then_some(now)));
        }
        self.reset_turn_stats();
    }

    pub fn flush(&mut self) {
        self.messages_panel.flush();
    }

    pub fn cancel_in_progress(&mut self) {
        self.messages_panel.cancel_in_progress();
    }

    pub fn fail_in_progress_with_message(&mut self, message: String) {
        self.messages_panel.fail_in_progress_with_message(message);
    }

    pub fn fail_in_progress_except(&mut self, message: String, excluded: &HashSet<String>) {
        self.messages_panel
            .fail_in_progress_except(message, excluded);
    }

    pub fn push(&mut self, msg: DisplayMessage) {
        self.messages_panel.push(msg);
    }

    /// Ends the task before its work says so, after a stop or a loss. Rows
    /// still in progress would never hear back, so they are cancelled here.
    pub(crate) fn end_early(&mut self, outcome: TaskOutcome, text: &str) {
        self.flush();
        self.cancel_in_progress();
        self.mark_finished(outcome, text);
    }

    /// Like [`Self::mark_finished`], but the latest word wins. A part's tab
    /// only mirrors reports, and a report that lands after its call ended
    /// knows better than the call did.
    pub(crate) fn end_as(&mut self, outcome: TaskOutcome, text: &str) {
        match self.finish {
            Some((previous, _)) if previous == outcome => {}
            Some((_, bubble)) => {
                self.finish = Some((outcome, bubble));
                self.messages_panel
                    .replace(bubble, DisplayMessage::new(outcome.role(), text.into()));
            }
            None => self.mark_finished(outcome, text),
        }
    }

    pub(crate) fn finish_outcome(&self) -> Option<TaskOutcome> {
        self.finish.map(|(outcome, _)| outcome)
    }

    pub(crate) fn backfill_assistant_from_history(&mut self, messages: &[Message]) {
        self.messages_panel.flush();
        if self
            .messages_panel
            .messages()
            .iter()
            .any(|msg| matches!(msg.role, DisplayRole::Assistant))
        {
            return;
        }
        for msg in messages {
            if !matches!(msg.role, Role::Assistant) {
                continue;
            }
            for block in &msg.content {
                if let ContentBlock::Text { text } = block
                    && !text.is_empty()
                {
                    let display = DisplayMessage::new(DisplayRole::Assistant, text.clone());
                    if let Some((outcome, bubble)) = self.finish {
                        self.messages_panel.insert(bubble, display);
                        self.finish = Some((outcome, bubble + 1));
                    } else {
                        self.messages_panel.push(display);
                    }
                }
            }
        }
    }

    pub(crate) fn tool_ids(&self) -> impl Iterator<Item = &str> {
        self.messages_panel.tool_ids()
    }

    /// The call this tab is a part of, see [`TaskParent::Part`].
    pub(crate) fn part_of(&self) -> Option<&Arc<str>> {
        match &self.parent {
            Some(TaskParent::Part(call)) => Some(call),
            _ => None,
        }
    }

    /// The call whose receipt the model holds for this task. A batch child
    /// goes by its batch, since only the batch has a receipt.
    pub(crate) fn receipt(&self) -> Option<&Arc<str>> {
        self.parent
            .as_ref()
            .map(TaskParent::call)
            .or(self.task_id())
    }

    /// Ends the transcript with the bubble [`TaskOutcome::role`] picks. A chat
    /// only ever grows one ending, but a caller who knows more than the one who
    /// got here first rewrites it in place. See [`TaskOutcome::refines`].
    pub(crate) fn mark_finished(&mut self, outcome: TaskOutcome, text: &str) {
        if let Some((previous, bubble)) = self.finish {
            if outcome.refines(previous) {
                self.finish = Some((outcome, bubble));
                self.messages_panel
                    .replace(bubble, DisplayMessage::new(outcome.role(), text.into()));
            }
            return;
        }
        self.messages_panel.flush();
        self.answer_tx = None;
        self.auth_parked = false;
        if let Some(clock) = &mut self.clock {
            clock.stop();
        }
        let undelivered = self.control.take().map_or(0, |control| control.len());
        if undelivered > 0 {
            self.messages_panel.push(DisplayMessage::new(
                DisplayRole::Error,
                format!("{undelivered}{INBOX_DROPPED_SUFFIX}"),
            ));
        }
        let bubble = self
            .messages_panel
            .push(DisplayMessage::new(outcome.role(), text.into()));
        self.finish = Some((outcome, bubble));
    }

    /// Takes back an ending the turn wrote for a task that outlived it. Its
    /// bubble stays as the record of that Esc. The next event naming the task
    /// brings back the senders the ending dropped.
    pub(crate) fn reopen(&mut self) {
        self.finish = None;
        if let Some(clock) = &mut self.clock {
            clock.resume();
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finish.is_some()
    }

    /// A moved call's task has no inbox, a finished one nothing to read it.
    pub(crate) fn takes_messages(&self) -> bool {
        self.control.is_some() && !self.is_finished()
    }

    pub fn update_tool_summary(&mut self, tool_id: &str, summary: &str) {
        self.messages_panel.update_tool_summary(tool_id, summary);
    }

    pub fn update_tool_model(&mut self, tool_id: &str, model: &str) {
        self.messages_panel.annotate_tool(tool_id, model);
    }

    /// A plugin-owned transcript item: `running` creates or re-titles a
    /// spinner item, a terminal status closes it, creating the row when its
    /// running call never reached the transcript.
    pub(crate) fn apply_chat_item(&mut self, item: &ChatItem) {
        match item.status {
            ChatItemStatus::Running => self.messages_panel.plugin_item_start(item),
            ChatItemStatus::Done | ChatItemStatus::Failed | ChatItemStatus::Cancelled => {
                self.messages_panel.plugin_item_finish(item);
            }
        }
    }

    pub fn set_tool_turn_usage(&mut self, tool_id: &str, usage: String) {
        self.messages_panel.set_tool_turn_usage(tool_id, usage);
    }

    /// The calls still running now, oldest first.
    pub(crate) fn running_calls(&mut self) -> &[RunningCall] {
        let panel = &self.messages_panel;
        self.running_calls.retain(|call| {
            panel.tool_message(&call.id).is_some_and(|msg| {
                matches!(&msg.role, DisplayRole::Tool(t) if t.status == ToolStatus::InProgress)
            })
        });
        &self.running_calls
    }

    pub(crate) fn tool_message(&self, tool_id: &str) -> Option<DisplayMessage> {
        self.messages_panel.tool_message(tool_id)
    }

    pub(crate) fn live_buf(&self, tool_id: &str) -> Option<Arc<SharedBuf>> {
        self.messages_panel.live_buf(tool_id)
    }

    pub(crate) fn tool_name(&self, tool_id: &str) -> Option<Arc<str>> {
        self.messages_panel.tool_name(tool_id)
    }

    pub(crate) fn register_live_buf(&mut self, tool_id: String, buf: Arc<SharedBuf>) {
        self.messages_panel.register_live_buf(tool_id, buf);
    }

    pub(crate) fn settle_tool(&mut self, tool_id: &str, status: ToolStatus) {
        self.messages_panel.settle_tool(tool_id, status);
    }

    pub(crate) fn set_tool_background(&mut self, tool_id: &str, badge: BackgroundBadge) {
        self.messages_panel.set_tool_background(tool_id, badge);
    }

    pub(crate) fn set_background_outcome(&mut self, tool_id: &str, outcome: BackgroundOutcome) {
        self.messages_panel.set_background_outcome(tool_id, outcome);
    }

    pub(crate) fn has_background_badge(&self, tool_id: &str) -> bool {
        self.messages_panel.has_background_badge(tool_id)
    }

    pub(crate) fn background_badges(&self) -> Vec<BackgroundBadge> {
        self.messages_panel.background_badges()
    }

    pub fn load_messages(&mut self, msgs: Vec<DisplayMessage>) {
        self.running_calls.clear();
        self.messages_panel.load_messages(msgs);
    }

    /// Whether the transcript already shows what the subagent was asked.
    pub(crate) fn has_user_message(&self) -> bool {
        self.messages_panel.has_user_message()
    }

    pub fn push_user_message(&mut self, text: impl Into<String>) {
        let mut msg = DisplayMessage::new(DisplayRole::User, text.into());
        msg.created_at = Some(Timestamp::now().as_millisecond() as u64);
        self.messages_panel.push(msg);
    }

    /// Flush, push, and re-pin scroll in one shot to avoid
    /// the one-frame hop where the bubble briefly lands in the wrong row.
    pub fn show_user_message(&mut self, text: impl Into<String>, images: Vec<ImageSource>) {
        self.flush();
        let mut msg = DisplayMessage::with_images(DisplayRole::User, text.into(), images);
        msg.created_at = Some(Timestamp::now().as_millisecond() as u64);
        self.messages_panel.push(msg);
        self.messages_panel.ensure_active_group();
        self.enable_auto_scroll();
    }

    pub fn ensure_active_group(&mut self) {
        self.messages_panel.ensure_active_group();
    }

    pub fn shell_tool_start(&mut self, event: ToolStartEvent) {
        self.messages_panel.tool_start(event);
    }

    pub fn shell_tool_output(&mut self, id: &str, content: &str) {
        self.messages_panel.tool_output(id, content);
    }

    pub fn shell_tool_done(&mut self, event: ToolDoneEvent) {
        self.messages_panel.tool_done(event);
    }

    #[cfg(test)]
    pub fn message_count(&self) -> usize {
        self.messages_panel.message_count()
    }

    #[cfg(test)]
    pub fn message_at(&self, index: usize) -> Option<&DisplayMessage> {
        self.messages_panel.message_at(index)
    }

    #[cfg(test)]
    pub fn in_progress_count(&self) -> usize {
        self.messages_panel.in_progress_count()
    }

    #[cfg(test)]
    pub fn last_message_text(&self) -> &str {
        self.messages_panel.last_message_text()
    }

    #[cfg(test)]
    pub fn last_message_is_plan(&self) -> bool {
        self.messages_panel.last_message_is_plan()
    }

    #[cfg(test)]
    pub fn last_message_role(&self) -> Option<&DisplayRole> {
        self.messages_panel.last_message_role()
    }

    #[cfg(test)]
    pub fn streaming_text_is_empty(&self) -> bool {
        self.messages_panel.streaming_text_is_empty()
    }

    #[cfg(test)]
    pub fn streaming_thinking_is_empty(&self) -> bool {
        self.messages_panel.streaming_thinking_is_empty()
    }

    #[cfg(test)]
    pub fn tool_turn_usage(&self, tool_id: &str) -> Option<&str> {
        self.messages_panel.tool_turn_usage(tool_id)
    }
}

/// The reason stored on a call that has no header of its own.
fn toolcall_reason(input: &serde_json::Value) -> Option<String> {
    let reason = input.get(TOOLCALL_REASON_FIELD)?.as_str()?.trim();
    (!reason.is_empty()).then(|| reason.to_owned())
}

pub fn history_to_display(
    messages: &[Message],
    tool_outputs: &HashMap<String, Arc<ToolOutput>>,
    tool_output_lines: &ToolOutputLines,
    compact_tools: bool,
    clock_format: ClockFormat,
) -> Vec<DisplayMessage> {
    let results = build_tool_results_map(messages);
    let spine = SpineState::from_messages(messages);
    let closed_by_open_id: HashMap<&str, &ClosedScope> = spine
        .closed
        .iter()
        .map(|s| (s.open_call_id.as_str(), s))
        .collect();
    let closed_by_close_id: HashMap<&str, &ClosedScope> = spine
        .closed
        .iter()
        .map(|s| (s.close_call_id.as_str(), s))
        .collect();
    let active = spine.active_scope(ToolRegistry::global());
    let active_open_id = active.map(|a| a.open_call_id.as_str());
    let mut display = Vec::new();

    let seal_last_group = |display: &mut Vec<DisplayMessage>| {
        if let Some(DisplayMessage {
            role: DisplayRole::ToolGroup(g),
            ..
        }) = display.last_mut()
        {
            g.seal();
        }
    };
    let mut prompt_at = None;
    let mut items = display_order(messages).into_iter().peekable();
    while let Some(item) = items.next() {
        let msg = match item {
            DisplayItem::Message(msg) => msg,
            DisplayItem::ObservationLine { index, text } => {
                seal_last_group(&mut display);
                let message = &messages[index];
                display.push(task_notice(
                    text.to_owned(),
                    observation_detail(message).map(|text| NoticeDetail {
                        text: text.to_owned(),
                        markdown: message.markdown,
                    }),
                    message.answered().map(|settled| settled.end.into()),
                ));
                continue;
            }
        };
        if msg.is_context_update() || msg.is_observation() {
            continue;
        }
        match msg.role {
            Role::User => {
                if msg.display_text.as_deref() == Some("") {
                    if let Some(prompt) = tool_retry_prompt(msg) {
                        seal_last_group(&mut display);
                        display.push(DisplayMessage::new(DisplayRole::Notice, prompt.to_owned()));
                    }
                    continue;
                }
                let (text, images) = user_content(msg);
                if text.is_some() || !images.is_empty() {
                    seal_last_group(&mut display);
                    let mut dmsg = DisplayMessage::with_images(
                        DisplayRole::User,
                        text.unwrap_or_default(),
                        images,
                    );
                    prompt_at = msg.created_at;
                    dmsg.created_at = msg.created_at;
                    display.push(dmsg);
                }
            }
            Role::Assistant => {
                let first = display.len();
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } if !text.is_empty() => {
                            seal_last_group(&mut display);
                            display.push(DisplayMessage::new(DisplayRole::Assistant, text.clone()));
                        }
                        ContentBlock::Image { source } => {
                            seal_last_group(&mut display);
                            display.push(DisplayMessage::with_images(
                                DisplayRole::Assistant,
                                String::new(),
                                vec![source.clone()],
                            ));
                        }
                        ContentBlock::Thinking {
                            thinking,
                            duration_ms,
                            ..
                        } if !thinking.is_empty() => {
                            if compact_tools {
                                let entry = GroupThinkingEntry {
                                    id: display
                                        .last()
                                        .and_then(|m| match &m.role {
                                            DisplayRole::ToolGroup(g) => Some(g.entries.len()),
                                            _ => None,
                                        })
                                        .unwrap_or(0),
                                    text: thinking.clone(),
                                    tokens: thinking.len().div_ceil(4),
                                    active: false,
                                    started_at: None,
                                    duration: duration_ms.map(std::time::Duration::from_millis),
                                };
                                if let Some(DisplayMessage {
                                    role: DisplayRole::ToolGroup(g),
                                    ..
                                }) = display.last_mut()
                                    && !g.sealed
                                {
                                    g.entries.push(GroupEntry::Thinking(entry));
                                    continue;
                                }
                                let group = ToolGroupRole {
                                    id: format!("compact-group-{}", display.len()),
                                    sealed: false,
                                    entries: vec![GroupEntry::Thinking(entry)],
                                    started_at: None,
                                    duration: None,
                                    waiting_since: None,
                                    expanded: false,
                                };
                                display.push(DisplayMessage::new(
                                    DisplayRole::ToolGroup(Box::new(group)),
                                    String::new(),
                                ));
                                continue;
                            }
                            display
                                .push(DisplayMessage::new(DisplayRole::Thinking, thinking.clone()));
                        }
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            let static_name = name.as_str();
                            if (static_name == SCOPE_CLOSE_TOOL || static_name == SCOPE_NEXT_TOOL)
                                && let Some(closed) = closed_by_close_id.get(id.as_str())
                            {
                                seal_last_group(&mut display);
                                display.push(DisplayMessage::new(
                                    DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                                        scope_id: closed.open_call_id.clone(),
                                        kind: ScopeDividerKind::End {
                                            outcome: closed.outcome.clone(),
                                            stats_line: None,
                                            replayed: true,
                                        },
                                    })),
                                    String::new(),
                                ));
                                if static_name == SCOPE_CLOSE_TOOL {
                                    continue;
                                }
                            }
                            if (static_name == SCOPE_OPEN_TOOL || static_name == SCOPE_NEXT_TOOL)
                                && (closed_by_open_id.contains_key(id.as_str())
                                    || active_open_id == Some(id.as_str()))
                            {
                                seal_last_group(&mut display);
                                let goal = input
                                    .get("goal")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .unwrap_or_default()
                                    .to_owned();
                                let closed = closed_by_open_id.contains_key(id.as_str());
                                let started_at = active
                                    .filter(|a| a.open_call_id == *id)
                                    .map(|a| restored_instant_from_ms(a.started_at_ms));
                                display.push(DisplayMessage::new(
                                    DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                                        scope_id: id.clone(),
                                        kind: ScopeDividerKind::Start {
                                            goal,
                                            started_at,
                                            closed,
                                        },
                                    })),
                                    String::new(),
                                ));
                                continue;
                            }
                            let reg = ToolRegistry::global();
                            let tool_call: Option<Box<dyn ToolInvocation>> =
                                reg.get(name).and_then(|entry| entry.try_parse(input));
                            // A registry tool's header already leads with the
                            // reason. MCP and `tool_search` have none, and no
                            // schema of their own declares the field, so the
                            // stored value is the one we asked the model for.
                            let stored = tool_outputs.get(id.as_str());
                            let is_bg_bash = tool_group::is_background_bash(name, Some(input));
                            let grouped = compact_tools && !is_bg_bash;
                            let summary =
                                tool_group::media_summary(name, input, stored.map(Arc::as_ref))
                                    .unwrap_or_else(|| {
                                        let header = if tool_call.is_none() {
                                            toolcall_reason(input)
                                        } else {
                                            None
                                        }
                                        .unwrap_or_else(|| reg.resolve_header(name, input));
                                        if grouped {
                                            tool_group::format_compact_summary(
                                                name,
                                                Some(input),
                                                &header,
                                            )
                                        } else {
                                            header
                                        }
                                    });
                            let (status, result_text) = results
                                .get(id.as_str())
                                .map(|(err, text)| {
                                    let s = if *err {
                                        ToolStatus::Error
                                    } else {
                                        ToolStatus::Success
                                    };
                                    (s, (!text.is_empty()).then_some(*text))
                                })
                                .unwrap_or((ToolStatus::Success, None));
                            let plain_result = result_text.filter(|_| stored.is_none());
                            let mut annotation = match stored {
                                Some(output) => output.annotation(),
                                None => plain_result.and_then(ToolOutput::plain_annotation),
                            };
                            if let Some(ta) =
                                tool_call.as_deref().and_then(|tc| tc.start_annotation())
                            {
                                append_annotation(&mut annotation, &ta);
                            }
                            if grouped {
                                let is_question = static_name == tool_group::QUESTION_TOOL;
                                let children = if is_question && status != ToolStatus::Error {
                                    tool_group::question_children(Some(input), stored.map(|o| &**o))
                                } else {
                                    Vec::new()
                                };
                                let live_output = result_text
                                    .filter(|_| {
                                        stored.is_none_or(|output| !output.has_display_text())
                                    })
                                    .map(str::to_owned);
                                let entry = GroupToolEntry {
                                    id: id.clone(),
                                    name: Arc::from(static_name),
                                    summary,
                                    raw_input: Some(input.clone()),
                                    children,
                                    count: 1,
                                    status,
                                    receiving_args: false,
                                    started_at: None,
                                    duration: stored.and_then(|o| o.duration()),
                                    detail: Some(CompactDetail {
                                        output: stored.cloned(),
                                        annotation,
                                        live_output,
                                        truncated_lines: plain_result.map_or(0, |text| {
                                            truncate_lines(text, tool_output_lines.get(static_name))
                                                .skipped
                                        }),
                                        ..CompactDetail::default()
                                    }),
                                };
                                if let Some(DisplayMessage {
                                    role: DisplayRole::ToolGroup(g),
                                    ..
                                }) = display.last_mut()
                                    && !g.sealed
                                {
                                    g.entries.push(GroupEntry::Tool(Box::new(entry)));
                                    continue;
                                }
                                let group = ToolGroupRole {
                                    id: format!("compact-group-{}", display.len()),
                                    sealed: false,
                                    entries: vec![GroupEntry::Tool(Box::new(entry))],
                                    started_at: None,
                                    duration: None,
                                    waiting_since: None,
                                    expanded: false,
                                };
                                display.push(DisplayMessage::new(
                                    DisplayRole::ToolGroup(Box::new(group)),
                                    String::new(),
                                ));
                                continue;
                            }
                            if is_bg_bash {
                                seal_last_group(&mut display);
                            }
                            let (text, truncated_lines, tool_output) =
                                if let Some(result) = plain_result {
                                    let tr =
                                        truncate_output(result, tool_output_lines.get(static_name));
                                    (
                                        format!("{summary}\n{}", tr.kept),
                                        tr.skipped,
                                        Some(Arc::new(ToolOutput::Plain(result.into()))),
                                    )
                                } else {
                                    (summary, 0, stored.cloned())
                                };
                            display.push(DisplayMessage {
                                role: DisplayRole::Tool(Box::new(ToolRole {
                                    id: id.clone(),
                                    status,
                                    name: static_name.into(),
                                })),
                                text,
                                images: Vec::new(),
                                tool_input: None,
                                tool_raw_input: Some(Arc::new(input.clone())),
                                tool_output,
                                live_output: None,
                                annotation,
                                plan_path: None,
                                timestamp: tool_clock(msg, clock_format),
                                turn_usage: None,
                                truncated_lines,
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
                            });
                        }
                        _ => {}
                    }
                }
                let continued = matches!(items.peek(), Some(DisplayItem::Message(next))
                    if next.display_text.as_deref() == Some("") || next.role == Role::Assistant);
                if let Some(end) = msg.created_at
                    && !msg.has_tool_calls()
                    && !continued
                    && let Some(reply) = display[first..]
                        .iter_mut()
                        .find(|m| matches!(m.role, DisplayRole::Assistant))
                {
                    reply.created_at = Some(end);
                    reply.turn_elapsed = prompt_at
                        .take()
                        .and_then(|start| end.checked_sub(start))
                        .map(Duration::from_millis);
                    if let Some(stats) = &msg.reply_stats
                        && let Some(line) = stats_line(stats, None)
                    {
                        display.push(stats_message(line, None));
                    }
                }
            }
        }
    }
    seal_last_group(&mut display);
    display
}

fn restored_instant_from_ms(started_at_ms: Option<u64>) -> Instant {
    let now = Instant::now();
    let Some(start_ms) = started_at_ms else {
        return now;
    };
    let now_ms = u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0);
    let elapsed = Duration::from_millis(now_ms.saturating_sub(start_ms));
    now.checked_sub(elapsed).unwrap_or(now)
}

fn task_notice(
    text: String,
    detail: Option<NoticeDetail>,
    task_end: Option<BackgroundOutcome>,
) -> DisplayMessage {
    DisplayMessage {
        detail,
        task_end,
        ..DisplayMessage::new(DisplayRole::Notice, text)
    }
}

/// `ToolResult` is gone after session load, so we rebuild from
/// whatever the `DisplayMessage` kept. A rerender: the transcript was
/// already replayed once, this asks for one call's buf again.
pub(crate) fn restore_item_for(
    msg: &DisplayMessage,
    tool_output_lines: maki_config::ToolOutputLines,
    theme_gen: u64,
) -> Option<maki_lua::RestoreItem> {
    let DisplayRole::Tool(role) = &msg.role else {
        return None;
    };
    let input = msg.tool_raw_input.as_deref()?;
    let stored = msg.tool_output.as_deref()?;
    // Rust draws structured outputs like a diff in full, and a Lua snapshot
    // would swap that for a poorer text view.
    if matches!(stored, ToolOutput::Audio { .. } | ToolOutput::Image { .. })
        || stored.has_structured_display()
    {
        return None;
    }
    let output = stored.as_text();
    let state = stored.state().cloned();
    Some(maki_lua::RestoreItem {
        tool: role.name.clone(),
        tool_use_id: role.id.clone(),
        output,
        input: input.clone(),
        is_error: role.status == ToolStatus::Error,
        tool_output_lines,
        theme_gen: Some(theme_gen),
        clicks: Vec::new(),
        state,
        session_id: None,
        task_id: None,
        reason: maki_lua::RestoreReason::Rerender,
    })
}

/// Tool media travels in a user message but already renders under its tool.
fn user_content(msg: &Message) -> (Option<String>, Vec<ImageSource>) {
    let mut text = msg.user_text().map(str::to_owned);
    let mut images = Vec::new();
    for block in &msg.content {
        match block {
            ContentBlock::ToolResult { .. } => return (text, Vec::new()),
            ContentBlock::Image { source } => images.push(source.clone()),
            ContentBlock::Audio { source } => {
                let text = text.get_or_insert_default();
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&format!(
                    "[audio: {} {}ms]",
                    source.media_type.as_str(),
                    source.duration_ms
                ));
            }
            _ => {}
        }
    }
    (text, images)
}

/// Tool rows show the one clock the transcript draws, taken from the assistant
/// message that made the call. An older message without a stamp draws none.
fn tool_clock(message: &Message, format: ClockFormat) -> Option<String> {
    let at = message.created_at?;
    let at = Timestamp::from_millisecond(i64::try_from(at).ok()?).ok()?;
    Some(format_timestamp(at, format))
}

fn build_tool_results_map(messages: &[Message]) -> HashMap<&str, (bool, &str)> {
    let mut map = HashMap::new();
    for msg in messages {
        if !matches!(msg.role, Role::User) || msg.is_from_host() {
            continue;
        }
        for block in &msg.content {
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } = block
            {
                map.insert(tool_use_id.as_str(), (*is_error, content.as_str()));
            }
        }
    }
    map
}

fn stats_message(line: String, standalone_at: Option<u64>) -> DisplayMessage {
    let role = if standalone_at.is_none() && in_herdr_terminal() {
        DisplayRole::ReplyStats
    } else {
        DisplayRole::Notice
    };
    let mut msg = DisplayMessage::new(role, line);
    msg.created_at = standalone_at;
    msg
}

fn stats_line(stats: &ReplyStats, compact_thinking_ms: Option<u64>) -> Option<String> {
    let mut timing = stats.timing();
    if let Some(compact_ms) = compact_thinking_ms {
        timing.thinking_ms = compact_ms.max(timing.thinking_ms);
    }
    turn_stats_line(&stats.usage, timing)
}

/// The one-line timing and token readout a turn ends with. `None` when the
/// event carries no timing, which is how a replayed turn's reconstructed
/// `TurnComplete` arrives.
fn turn_stats_line(usage: &TokenUsage, timing: TurnTiming) -> Option<String> {
    if timing.elapsed_ms == 0 {
        return None;
    }
    let elapsed_secs = (timing.elapsed_ms as f64 / 1000.0).max(0.001);
    let tps = (usage.output as f64 / elapsed_secs).round() as u64;
    let total_input = usage.total_input();
    let cache = u128::from(usage.cache_read) * 100 / u128::from(total_input.max(1));
    let ttft = timing
        .ttft_ms
        .map_or_else(String::new, |ms| format!(" · t₁ {}", fmt_secs(ms)));
    Some(format!(
        "◷ {} / {} · ↑ {} ↓ {} · » {} t/s{} · ⛁ {}%",
        fmt_secs(timing.elapsed_ms),
        fmt_secs(timing.thinking_ms),
        format_tokens(total_input),
        format_tokens(usage.output),
        tps,
        ttft,
        cache,
    ))
}

/// `0s`, `4.5s`, `10s`, `1m30s`.
fn fmt_secs(ms: u64) -> String {
    if ms == 0 {
        return "0s".into();
    }
    if ms >= 60_000 {
        format!("{}m{}s", ms / 60_000, ms % 60_000 / 1_000)
    } else if ms >= 10_000 {
        format!("{}s", (ms + 500) / 1_000)
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{IMAGE_PLACEHOLDER, PluginItemRole};
    use crate::herdr_reply::Reply;
    use maki_agent::{
        AgentEvent, DoneReason, RunTotals, ToolDoneEvent, ToolOutput, ToolStartEvent,
        TurnCompleteEvent, TurnTiming,
    };
    use maki_config::UiConfig;
    use maki_providers::{
        AudioMediaType, AudioSource, ImageMediaType, TaskAnswer, TaskEnd, TaskSettled, TokenUsage,
    };
    use test_case::test_case;

    const IMAGE_DATA: &str = "dGVzdA==";
    const SAID_AT_MS: u64 = 1_700_003_600_000;
    const COMPACTION_SUMMARY: &str = "summary";
    const COMPACTION_THINKING: &str = "thinking";
    const COMPACTION_ERROR: &str = "compaction failed";
    const COMPACTED_ZERO: &str = "Compacted in 0.0s · context 0 → 0 tokens";
    const COMPACTED_CONTEXT: &str = "Compacted in 12.4s · context 148.0k → 23.0k tokens";
    const COMPACTION_PLUGIN: &str = "compaction";
    const COMPACTED_BY_PLUGIN: &str =
        "Compacted in 12.4s (compaction) · context 148.0k → 23.0k tokens";

    fn image() -> ImageSource {
        ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))
    }

    #[test]
    fn turn_stats_line_reads_timing_and_usage() {
        let usage = TokenUsage {
            input: 200,
            output: 725,
            cache_creation: 0,
            cache_read: 6_200,
        };
        let timing = TurnTiming {
            elapsed_ms: 10_800,
            ttft_ms: Some(4_500),
            thinking_ms: 0,
        };
        assert_eq!(
            turn_stats_line(&usage, timing).unwrap(),
            "◷ 11s / 0s · ↑ 6.4k ↓ 725 · » 67 t/s · t₁ 4.5s · ⛁ 96%"
        );
    }

    #[test]
    fn turn_stats_line_skips_timingless_events() {
        assert!(turn_stats_line(&TokenUsage::default(), TurnTiming::default()).is_none());
    }

    #[test_case(DoneReason::EndTurn, true ; "completed")]
    #[test_case(DoneReason::Cancelled, false ; "cancelled")]
    #[test_case(DoneReason::MaxTokens, false ; "truncated")]
    #[test_case(DoneReason::MaxTurns, false ; "turn_limit")]
    fn user_turn_stats_line_shown_once_when_run_finishes(reason: DoneReason, completed: bool) {
        let mut chat = chat();
        let round = |elapsed_ms, input, output| {
            AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
                message: Message::default(),
                usage: TokenUsage {
                    input,
                    output,
                    ..Default::default()
                },
                model: String::new(),
                context_size: None,
                context_window: 0,
                timing: TurnTiming {
                    elapsed_ms,
                    ttft_ms: Some(1_000),
                    thinking_ms: 100,
                },
            }))
        };
        chat.show_user_message(USER_TEXT, Vec::new());
        text_delta(&mut chat, "checking");
        chat.handle_event(round(5_000, 100, 50));
        chat.handle_event(tool_start(TASK_ID, "edit"));
        chat.handle_event(tool_done(TASK_ID, "edit", edit_output("lib.rs")));
        text_delta(&mut chat, REPLY_TEXT);
        chat.handle_event(round(4_000, 200, 75));
        assert!(notice_lines(&chat).is_empty());
        chat.handle_event(AgentEvent::Done {
            usage: TokenUsage {
                input: 300,
                output: 125,
                ..Default::default()
            },
            context_size: 0,
            context_window: 0,
            num_turns: 2,
            reason,
        });
        let notices = notice_lines(&chat);
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0],
            "◷ 9.0s / 0.2s · ↑ 300 ↓ 125 · » 14 t/s · t₁ 1.0s · ⛁ 0%"
        );
        let replies: Vec<_> = chat
            .messages()
            .iter()
            .filter(|m| matches!(m.role, DisplayRole::Assistant))
            .collect();
        assert_eq!(replies.len(), 2);
        assert!(replies[0].created_at.is_none());
        assert_eq!(replies[1].created_at.is_some(), completed);
        assert_eq!(
            matches!(
                chat.messages().last().unwrap().role,
                DisplayRole::ReplyStats
            ),
            completed && in_herdr_terminal()
        );
        assert_eq!(
            chat.messages().last().unwrap().created_at.is_some(),
            !completed
        );
    }

    #[test]
    fn scope_stats_line_sums_all_turns_inside_scope_and_resets_on_next() {
        let mut chat = chat();
        let make_turn = |tool: &str, elapsed_ms, input, output| {
            AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::ToolUse {
                        id: format!("call_{tool}"),
                        name: tool.into(),
                        input: serde_json::json!({}),
                        input_error: None,
                        thought_signature: None,
                    }]
                    .into(),
                    ..Default::default()
                },
                usage: TokenUsage {
                    input,
                    output,
                    ..Default::default()
                },
                model: String::new(),
                context_size: None,
                context_window: 0,
                timing: TurnTiming {
                    elapsed_ms,
                    ttft_ms: Some(1_000),
                    thinking_ms: 100,
                },
            }))
        };

        chat.handle_event(make_turn(SCOPE_OPEN_TOOL, 3_000, 100, 40));
        chat.handle_event(AgentEvent::ToolPending {
            id: "s1".into(),
            name: SCOPE_OPEN_TOOL.into(),
        });
        chat.handle_event(AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "s1".into(),
            tool: SCOPE_OPEN_TOOL.into(),
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: Some(serde_json::json!({ "goal": "phase 1" })),
            output: None,
            render_header: None,
        })));
        chat.handle_event(tool_done(
            "s1",
            SCOPE_OPEN_TOOL,
            ToolOutput::Plain("ok".into()),
        ));

        chat.handle_event(make_turn("bash", 4_000, 150, 60));
        chat.handle_event(make_turn(SCOPE_NEXT_TOOL, 2_000, 50, 25));
        chat.handle_event(AgentEvent::ToolPending {
            id: "s2".into(),
            name: SCOPE_NEXT_TOOL.into(),
        });
        chat.handle_event(AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "s2".into(),
            tool: SCOPE_NEXT_TOOL.into(),
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: Some(serde_json::json!({ "outcome": "phase 1 done", "goal": "phase 2" })),
            output: None,
            render_header: None,
        })));
        chat.handle_event(tool_done(
            "s2",
            SCOPE_NEXT_TOOL,
            ToolOutput::Plain(maki_agent::TextOutput {
                text: "next".into(),
                instructions: None,
                state: Some(serde_json::json!({ "outcome": "phase 1 done" })),
                loaded_tools: Vec::new(),
                duration_ms: None,
            }),
        ));

        let end_msg = (0..chat.message_count())
            .filter_map(|i| chat.message_at(i))
            .find_map(|m| match &m.role {
                DisplayRole::ScopeDivider(div) => match &div.kind {
                    ScopeDividerKind::End {
                        outcome,
                        stats_line,
                        ..
                    } => Some((outcome.clone(), stats_line.clone())),
                    _ => None,
                },
                _ => None,
            })
            .expect("closed scope end divider");
        assert_eq!(end_msg.0, "phase 1 done");
        assert_eq!(
            end_msg.1.as_deref(),
            Some("◷ 9.0s / 0.3s · ↑ 300 ↓ 125 · » 14 t/s · t₁ 1.0s · ⛁ 0%")
        );

        chat.handle_event(make_turn(SCOPE_CLOSE_TOOL, 2_000, 80, 20));
        chat.handle_event(AgentEvent::ToolPending {
            id: "s3".into(),
            name: SCOPE_CLOSE_TOOL.into(),
        });
        chat.handle_event(AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "s3".into(),
            tool: SCOPE_CLOSE_TOOL.into(),
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: Some(serde_json::json!({ "outcome": "phase 2 done" })),
            output: None,
            render_header: None,
        })));
        chat.handle_event(tool_done(
            "s3",
            SCOPE_CLOSE_TOOL,
            ToolOutput::Plain(maki_agent::TextOutput {
                text: "closed".into(),
                instructions: None,
                state: Some(serde_json::json!({ "outcome": "phase 2 done" })),
                loaded_tools: Vec::new(),
                duration_ms: None,
            }),
        ));

        let second_end = (0..chat.message_count())
            .filter_map(|i| chat.message_at(i))
            .filter_map(|m| match &m.role {
                DisplayRole::ScopeDivider(div) => match &div.kind {
                    ScopeDividerKind::End {
                        outcome,
                        stats_line,
                        ..
                    } => Some((outcome.clone(), stats_line.clone())),
                    _ => None,
                },
                _ => None,
            })
            .next_back()
            .expect("second closed scope end divider");
        assert_eq!(second_end.0, "phase 2 done");
        assert_eq!(
            second_end.1.as_deref(),
            Some("◷ 2.0s / 0.1s · ↑ 80 ↓ 20 · » 10 t/s · t₁ 1.0s · ⛁ 0%")
        );
    }

    #[test]
    fn user_turn_stats_line_sums_multiple_compact_thinking_blocks() {
        use crate::components::{GroupEntry, GroupThinkingEntry, ToolGroupRole};
        use maki_agent::DoneReason;

        let mut chat = Chat::new(
            MakiId::generate(),
            None,
            MAIN_NAME.into(),
            UiConfig {
                compact_tools: true,
                ..UiConfig::default()
            },
            maki_lua::EventHandle::disconnected_for_test(),
        );

        let group = ToolGroupRole {
            id: "group-1".into(),
            sealed: false,
            entries: vec![
                GroupEntry::Thinking(GroupThinkingEntry {
                    id: 0,
                    text: "thinking block 1".into(),
                    tokens: 10,
                    active: false,
                    started_at: None,
                    duration: Some(std::time::Duration::from_millis(3_000)),
                }),
                GroupEntry::Thinking(GroupThinkingEntry {
                    id: 1,
                    text: "thinking block 2".into(),
                    tokens: 10,
                    active: false,
                    started_at: None,
                    duration: Some(std::time::Duration::from_millis(4_500)),
                }),
            ],
            started_at: None,
            duration: None,
            waiting_since: None,
            expanded: false,
        };
        chat.push(DisplayMessage::new(
            DisplayRole::ToolGroup(Box::new(group)),
            String::new(),
        ));

        chat.handle_event(AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: Message::default(),
            usage: TokenUsage {
                input: 200,
                output: 100,
                ..Default::default()
            },
            model: String::new(),
            context_size: None,
            context_window: 0,
            timing: TurnTiming {
                elapsed_ms: 10_000,
                ttft_ms: Some(1_000),
                thinking_ms: 0,
            },
        })));

        chat.handle_event(AgentEvent::Done {
            usage: TokenUsage {
                input: 200,
                output: 100,
                ..Default::default()
            },
            context_size: 0,
            context_window: 0,
            num_turns: 1,
            reason: DoneReason::EndTurn,
        });

        let notices = notice_lines(&chat);
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("◷ 10s / 7.5s"), "got: {}", notices[0]);
    }

    fn notice_lines(chat: &Chat) -> Vec<&str> {
        (0..chat.message_count())
            .filter_map(|i| chat.message_at(i))
            .filter(|m| matches!(m.role, DisplayRole::Notice | DisplayRole::ReplyStats))
            .map(|m| m.text.as_str())
            .collect()
    }

    #[test_case(0, "0s" ; "zero")]
    #[test_case(500, "0.5s" ; "sub_second")]
    #[test_case(4_500, "4.5s" ; "fractional")]
    #[test_case(10_800, "11s" ; "whole_seconds")]
    #[test_case(65_000, "1m5s" ; "minutes")]
    fn fmt_secs_display(ms: u64, expected: &str) {
        assert_eq!(fmt_secs(ms), expected);
    }

    #[test_case(USER_TEXT, USER_TEXT ; "captioned")]
    #[test_case("", IMAGE_PLACEHOLDER ; "image_only")]
    fn history_delivers_images_without_synthetic_or_tool_attachments(text: &str, expected: &str) {
        let mut hidden = Message::synthetic(USER_TEXT.into());
        hidden.content.push(ContentBlock::Image { source: image() });
        let mut observation = Message::observation(USER_TEXT.into());
        observation
            .content
            .push(ContentBlock::Image { source: image() });
        let tool_result = Message {
            role: Role::User,
            content: vec![
                ContentBlock::tool_result(TASK_ID, USER_TEXT, false),
                ContentBlock::Image { source: image() },
            ]
            .into(),
            ..Default::default()
        };
        let assistant = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Image { source: image() }].into(),
            ..Default::default()
        };
        let display = history_to_display(
            &[
                Message::user_with_images(text.into(), vec![image()]),
                hidden,
                observation,
                tool_result,
                assistant,
            ],
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 2);
        assert_eq!(display[0].role, DisplayRole::User);
        assert_eq!(display[0].text, expected);
        assert_eq!(display[1].role, DisplayRole::Assistant);
        assert_eq!(display[1].text, IMAGE_PLACEHOLDER);
        for message in display {
            assert_eq!(message.images.len(), 1);
            assert_eq!(&*message.images[0].data, IMAGE_DATA);
        }
    }

    #[test]
    fn queued_user_images_reach_display() {
        let mut chat = chat();
        chat.show_user_message(String::new(), vec![image()]);
        let message = chat.message_at(0).unwrap();
        assert_eq!(message.role, DisplayRole::User);
        assert_eq!(message.text, IMAGE_PLACEHOLDER);
        assert_eq!(message.images.len(), 1);
        assert_eq!(&*message.images[0].data, IMAGE_DATA);
    }

    #[test_case("" ; "image_only")]
    #[test_case(REPLY_TEXT ; "streamed_text")]
    fn turn_complete_delivers_images_without_replaying_text(text: &str) {
        let mut chat = chat();
        text_delta(&mut chat, text);
        chat.handle_event(AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text { text: text.into() },
                    ContentBlock::Image { source: image() },
                ]
                .into(),
                ..Default::default()
            },
            usage: Default::default(),
            model: String::new(),
            context_size: None,
            context_window: 0,
            timing: Default::default(),
        })));
        let image_index = usize::from(!text.is_empty());
        assert_eq!(chat.message_count(), image_index + 1);
        if !text.is_empty() {
            assert_eq!(chat.message_at(0).unwrap().text, text);
            assert!(chat.message_at(0).unwrap().images.is_empty());
        }
        let message = chat.message_at(image_index).unwrap();
        assert_eq!(message.role, DisplayRole::Assistant);
        assert_eq!(message.text, IMAGE_PLACEHOLDER);
        assert_eq!(message.images.len(), 1);
        assert_eq!(&*message.images[0].data, IMAGE_DATA);
        assert!(chat.messages().iter().all(|m| m.created_at.is_none()));
        chat.finish_turn(true, None);
        assert!(chat.messages()[0].created_at.is_some());
        assert!(chat.messages()[1..].iter().all(|m| m.created_at.is_none()));
    }

    fn tool_start(id: &str, tool: &str) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: id.into(),
            tool: tool.into(),
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            render_header: None,
        }))
    }

    fn tool_done(id: &str, tool: &str, output: ToolOutput) -> AgentEvent {
        tool_done_with_written_path(id, tool, output, None)
    }

    fn tool_done_with_written_path(
        id: &str,
        tool: &str,
        output: ToolOutput,
        written_path: Option<String>,
    ) -> AgentEvent {
        AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            call: None,
            id: id.into(),
            tool: tool.into(),
            output: Arc::new(output),
            is_error: false,
            annotation: None,
            written_path,
            backgrounded: false,
        }))
    }

    fn edit_output(path: &str) -> ToolOutput {
        ToolOutput::Diff {
            path: path.into(),
            before: String::new(),
            after: String::new(),
            summary: String::new(),
        }
    }

    fn empty_outputs() -> HashMap<String, Arc<ToolOutput>> {
        HashMap::new()
    }

    const MAIN_NAME: &str = "Main";
    const SUBAGENT_NAME: &str = "research";
    const TASK_ID: &str = "toolu_01";
    const USER_TEXT: &str = "one more thing";
    const REPLY_TEXT: &str = "on it";
    const NOTICE_BODY: &str = "Background task find auth finished:\n\nok";
    const NOTICE_LINE: &str = "Background agent finished: find auth";
    const TASK_PLUGIN: &str = "monitor";

    fn chat() -> Chat {
        Chat::new(
            MakiId::generate(),
            None,
            MAIN_NAME.into(),
            UiConfig::default(),
            maki_lua::EventHandle::disconnected_for_test(),
        )
    }

    #[test]
    fn retry_notice_follows_the_closed_compact_group() {
        let mut chat = chat();
        chat.set_compact_tools(true);
        chat.handle_event(AgentEvent::ToolPending {
            id: TASK_ID.into(),
            name: "code_execution".into(),
        });
        chat.stream_reset();
        chat.handle_event(AgentEvent::Notice {
            text: NOTICE_BODY.into(),
        });
        chat.ensure_active_group();

        let [previous, notice, next] = chat.messages() else {
            panic!("expected a notice between tool groups")
        };
        assert!(matches!(&previous.role, DisplayRole::ToolGroup(group) if group.sealed));
        assert_eq!(notice.role, DisplayRole::Notice);
        assert_eq!(notice.text, NOTICE_BODY);
        assert!(notice.detail.is_none());
        assert!(matches!(&next.role, DisplayRole::ToolGroup(group) if !group.sealed));
    }

    fn subagent_chat() -> Chat {
        Chat::new(
            MakiId::generate(),
            Some(TASK_ID),
            SUBAGENT_NAME.into(),
            UiConfig::default(),
            maki_lua::EventHandle::disconnected_for_test(),
        )
    }

    fn end(chat: &mut Chat, outcome: TaskOutcome) {
        chat.mark_finished(outcome, outcome.text());
    }

    fn text_delta(chat: &mut Chat, text: &str) {
        chat.handle_event(AgentEvent::TextDelta { text: text.into() });
    }

    #[test]
    fn tool_lifecycle() {
        let mut chat = chat();
        chat.handle_event(tool_start("t1", "bash"));
        assert_eq!(chat.in_progress_count(), 1);

        chat.handle_event(tool_done("t1", "bash", ToolOutput::Plain("ok".into())));
        assert_eq!(chat.in_progress_count(), 0);
    }

    /// The call never opened a prompt, so the row is the only place the user
    /// learns something let it through. A code_execution run marks its row
    /// once per inner call, and the row needs to say it only once.
    #[test]
    fn a_call_a_plugin_allowed_is_marked_on_its_row_once() {
        const PLUGIN: &str = "automode";
        let mut chat = chat();
        chat.handle_event(tool_start("t1", "code_execution"));
        for _ in 0..2 {
            chat.handle_event(AgentEvent::AllowedByPlugin {
                id: "t1".into(),
                plugin: PLUGIN.into(),
            });
        }
        let row = chat.message_at(0).expect("the tool row");
        assert_eq!(
            row.annotation.as_deref(),
            Some(format!("{ALLOWED_BY} {PLUGIN}").as_str())
        );
    }

    #[test]
    fn history_skips_empty_text() {
        let msgs = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: String::new(),
            }]
            .into(),
            ..Default::default()
        }];
        assert!(
            history_to_display(
                &msgs,
                &empty_outputs(),
                &ToolOutputLines::default(),
                false,
                ClockFormat::Hour24,
            )
            .is_empty()
        );
    }

    #[test_case(Message::observation("build failed".into()) ; "observation")]
    #[test_case(Message::context_update("<context-update>Date is now tomorrow.</context-update>".into(), Default::default()) ; "context_update")]
    fn history_hides_host_messages_but_keeps_the_prompt(host: Message) {
        let msgs = vec![host, Message::user(USER_TEXT.into())];
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        let shown: Vec<(DisplayRole, &str)> = display
            .iter()
            .map(|d| (d.role.clone(), d.text.as_str()))
            .collect();
        assert_eq!(shown, [(DisplayRole::User, USER_TEXT)]);
    }

    /// The line is saved with the observation, so a restored session shows
    /// it as a notice row, and the body stays the model's alone. Where the
    /// row goes is `display_order`'s call.
    #[test_case(Some(NOTICE_LINE), &[(DisplayRole::User, USER_TEXT), (DisplayRole::Notice, NOTICE_LINE)] ; "labelled")]
    #[test_case(None, &[(DisplayRole::User, USER_TEXT)] ; "unlabelled")]
    fn a_restored_observation_shows_only_its_line(
        line: Option<&str>,
        expected: &[(DisplayRole, &str)],
    ) {
        let mut observation = Message::observation(NOTICE_BODY.into());
        observation.display_text = line.map(str::to_owned);
        let next = Message::user(USER_TEXT.into());
        let saved = serde_json::to_string(&[observation, next]).unwrap();
        let restored: Vec<Message> = serde_json::from_str(&saved).unwrap();

        let display = history_to_display(
            &restored,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );

        let shown: Vec<(DisplayRole, &str)> = display
            .iter()
            .map(|d| (d.role.clone(), d.text.as_str()))
            .collect();
        assert_eq!(shown, expected);
    }

    const NOTICE_OUTPUT: &str = "ok";

    /// The line already names the task, so a background result unfolds to
    /// its output alone, and its dot says how the task ended.
    #[test_case(Some(TaskEnd::Failed), NOTICE_OUTPUT, Some(BackgroundOutcome::Error) ; "a_result")]
    #[test_case(None, NOTICE_BODY, None ; "a_plain_observation")]
    fn a_restored_notice_unfolds_to_what_it_reports(
        end: Option<TaskEnd>,
        detail: &str,
        task_end: Option<BackgroundOutcome>,
    ) {
        let mut observation = Message::observation(NOTICE_BODY.into());
        observation.display_text = Some(NOTICE_LINE.into());
        observation.answers = end.map(|end| {
            TaskAnswer::Settles(TaskSettled {
                task: TASK_ID.into(),
                end,
            })
        });

        let display = history_to_display(
            &[observation],
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );

        assert_eq!(
            display[0]
                .detail
                .as_ref()
                .map(|detail| detail.text.as_str()),
            Some(detail)
        );
        assert_eq!(display[0].task_end, task_end);
    }

    fn tool_use_pair(
        tool: &str,
        input: serde_json::Value,
        result: &str,
        is_error: bool,
    ) -> Vec<Message> {
        vec![
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use("t1", tool, input)].into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", result, is_error)].into(),
                ..Default::default()
            },
        ]
    }

    #[test_case(false ; "legacy")]
    #[test_case(true ; "saved_stats")]
    fn restored_reply_stats_follow_all_content(saved: bool) {
        const STATS: &str = "◷ 5.0s / 0.5s · ↑ 300 ↓ 100 · » 20 t/s · t₁ 1.5s · ⛁ 50%";
        let mut stats = ReplyStats::default();
        for ttft_ms in [1_000, 2_000] {
            stats.observe(
                TurnTiming {
                    elapsed_ms: 2_500,
                    thinking_ms: 250,
                    ttft_ms: Some(ttft_ms),
                },
                TokenUsage {
                    input: 75,
                    cache_read: 75,
                    output: 50,
                    ..Default::default()
                },
            );
        }
        let reply = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text { text: "**".into() },
                ContentBlock::Image { source: image() },
                ContentBlock::Text {
                    text: format!("{REPLY_TEXT}**"),
                },
            ]
            .into(),
            created_at: Some(SAID_AT_MS),
            reply_stats: saved.then(|| Arc::new(stats)),
            ..Default::default()
        };
        let stored = serde_json::to_value(&reply).unwrap();
        assert_eq!(stored.get("reply_stats").is_some(), saved);
        let history = [serde_json::from_value(stored).unwrap()];
        let display = history_to_display(
            &history,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        let (content, footer) = display.split_at(reply.content.len());
        assert_eq!(footer.len(), usize::from(saved));
        if saved {
            assert_eq!(footer[0].text, STATS);
            assert_eq!(
                matches!(footer[0].role, DisplayRole::ReplyStats),
                in_herdr_terminal()
            );
            let preview = Reply::from_messages(content).unwrap();
            assert_eq!(preview.markdown, format!("**{REPLY_TEXT}**"));
            assert_eq!(preview.images, [image()]);
        }
    }

    #[test_case(false ; "expanded")]
    #[test_case(true ; "compact")]
    fn restored_turn_marks_only_the_reply_after_tools(compact: bool) {
        const ELAPSED_MS: u64 = 84_000;
        let mut prompt = Message::user(USER_TEXT.into());
        prompt.created_at = Some(SAID_AT_MS);
        let mut history = vec![prompt];
        let mut tools = tool_use_pair("edit", serde_json::json!({}), "ok", false);
        tools[0].created_at = Some(SAID_AT_MS);
        tools[0].content.push(ContentBlock::Text {
            text: "checking".into(),
        });
        history.extend(tools);
        history.push(Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: REPLY_TEXT.into(),
                },
                ContentBlock::Image { source: image() },
            ]
            .into(),
            created_at: Some(SAID_AT_MS + ELAPSED_MS),
            ..Default::default()
        });
        let display = history_to_display(
            &history,
            &empty_outputs(),
            &ToolOutputLines::default(),
            compact,
            ClockFormat::Hour24,
        );
        let marked: Vec<_> = display.iter().filter(|m| m.created_at.is_some()).collect();
        assert_eq!(marked.len(), 2);
        assert_eq!(marked[0].text, USER_TEXT);
        assert_eq!(marked[1].text, REPLY_TEXT);
        assert_eq!(
            marked[1].turn_elapsed,
            Some(Duration::from_millis(ELAPSED_MS))
        );
    }

    #[test]
    fn a_restored_tool_row_keeps_its_callers_stamp() {
        let mut msgs = tool_use_pair(
            "bash",
            serde_json::json!({"command": "ls"}),
            "output",
            false,
        );
        msgs[0].created_at = Some(SAID_AT_MS);
        let older = tool_use_pair(
            "bash",
            serde_json::json!({"command": "pwd"}),
            "older",
            false,
        );

        let display = history_to_display(
            &[
                msgs[0].clone(),
                msgs[1].clone(),
                older[0].clone(),
                older[1].clone(),
            ],
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );

        let said = tool_clock(&msgs[0], ClockFormat::Hour24);
        assert_eq!(display[0].timestamp, said);
        assert_eq!(display[1].timestamp, None, "an unstamped call has no clock");
    }

    #[test]
    fn a_restored_tool_header_shows_its_callers_stamp() {
        let mut msgs = tool_use_pair(
            "bash",
            serde_json::json!({"command": "ls"}),
            "output",
            false,
        );
        msgs[0].created_at = Some(SAID_AT_MS);
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        let mut chat = chat();
        chat.load_messages(display);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| chat.view(frame, frame.area(), false, true, &[]))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        let said = tool_clock(&msgs[0], ClockFormat::Hour24).unwrap();
        assert!(screen.contains(&said), "{screen:?}");
    }

    #[test_case(false, ToolStatus::Success ; "success")]
    #[test_case(true,  ToolStatus::Error   ; "error")]
    fn history_tool_result_status(is_error: bool, expected: ToolStatus) {
        let msgs = tool_use_pair(
            "bash",
            serde_json::json!({"command": "ls"}),
            "output",
            is_error,
        );
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 1);
        assert!(matches!(&display[0].role, DisplayRole::Tool(t) if t.status == expected));
    }

    #[test]
    fn history_media_audio_attachment_keeps_only_metadata() {
        let mut message = Message::user(USER_TEXT.to_owned());
        message.content.push(ContentBlock::Audio {
            source: AudioSource::new(AudioMediaType::Wav, Arc::from(IMAGE_DATA), 100),
        });
        let display = history_to_display(
            &[message],
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 1);
        assert_eq!(
            display[0].text,
            format!("{USER_TEXT}\n[audio: audio/wav 100ms]")
        );
        assert!(display[0].images.is_empty());
    }

    #[test_case("read", false ; "image")]
    #[test_case("view_image", false ; "legacy_image")]
    #[test_case("read", true ; "audio")]
    fn history_media_stays_on_its_tool(name: &str, audio: bool) {
        const PATH: &str = "attachment";
        const SUMMARY: &str = "inspect · attachment";
        let (output, block) = if audio {
            let source = AudioSource::new(AudioMediaType::Wav, Arc::from(IMAGE_DATA), 100);
            (
                ToolOutput::Audio {
                    source: source.clone(),
                    text: "[audio: attachment audio/wav 4B 100ms]".into(),
                },
                ContentBlock::Audio { source },
            )
        } else {
            (
                ToolOutput::Image {
                    source: image(),
                    text: "[image: attachment 4B 1x1]".into(),
                },
                ContentBlock::Image { source: image() },
            )
        };
        let input =
            serde_json::json!({"file_path": PATH, "limit": 3, "toolcall_reason": "inspect"});
        let mut messages = tool_use_pair(name, input, &output.as_text(), false);
        messages[1].content.push(block);
        let annotation = output.annotation();
        let outputs = HashMap::from([("t1".into(), Arc::new(output))]);
        let limits = ToolOutputLines::default();
        let display = history_to_display(&messages, &outputs, &limits, false, ClockFormat::Hour24);
        assert_eq!(display.len(), 1);
        assert_eq!(display[0].text, SUMMARY);
        assert_eq!(display[0].annotation, annotation);
        assert!(Arc::ptr_eq(
            display[0].tool_output.as_ref().unwrap(),
            &outputs["t1"]
        ));
        assert!(restore_item_for(&display[0], limits, RESTORE_THEME_GEN).is_none());
        let compact = history_to_display(&messages, &outputs, &limits, true, ClockFormat::Hour24);
        let DisplayRole::ToolGroup(group) = &compact[0].role else {
            panic!("expected group")
        };
        let GroupEntry::Tool(entry) = &group.entries[0] else {
            panic!("expected tool")
        };
        assert_eq!(entry.summary, SUMMARY);
        assert_eq!(entry.detail.as_ref().unwrap().annotation, annotation);
    }

    #[test]
    fn history_mixed_conversation() {
        let msgs = vec![
            Message::user("do something".into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "Sure, let me help.".into(),
                    },
                    ContentBlock::tool_use("t1", "bash", serde_json::json!({"command": "echo hi"})),
                ]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", "hi", false)].into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "Done!".into(),
                }]
                .into(),
                ..Default::default()
            },
        ];
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 4);
        assert_eq!(display[0].role, DisplayRole::User);
        assert_eq!(display[1].role, DisplayRole::Assistant);
        assert!(matches!(display[2].role, DisplayRole::Tool(_)));
        assert_eq!(display[3].role, DisplayRole::Assistant);
        assert_eq!(display[3].text, "Done!");
    }

    #[test]
    fn history_stored_output_variants_pass_through() {
        let variants: Vec<(&str, serde_json::Value, ToolOutput)> = vec![
            (
                "edit",
                serde_json::json!({"path": "a", "old_string": "x", "new_string": "y"}),
                ToolOutput::Diff {
                    path: "a".into(),
                    before: "x\n".into(),
                    after: "y\n".into(),
                    summary: "edited a".into(),
                },
            ),
            (
                "read",
                serde_json::json!({"path": "/src/main.rs"}),
                ToolOutput::ReadCode {
                    path: "/src/main.rs".into(),
                    start_line: 1,
                    lines: vec!["fn main() {}".into()],
                    total_lines: 1,
                    instructions: None,
                },
            ),
            (
                "grep",
                serde_json::json!({"pattern": "TODO"}),
                ToolOutput::GrepResult { entries: vec![] },
            ),
            (
                "todo_write",
                serde_json::json!({"todos": []}),
                ToolOutput::Plain("Todos cleared".into()),
            ),
        ];
        for (tool_name, input_json, output) in variants {
            let discriminant = std::mem::discriminant(&output);
            let msgs = tool_use_pair(tool_name, input_json, "ok", false);
            let outputs = HashMap::from([("t1".into(), Arc::new(output))]);
            let display = history_to_display(
                &msgs,
                &outputs,
                &ToolOutputLines::default(),
                false,
                ClockFormat::Hour24,
            );
            assert_eq!(
                std::mem::discriminant(display[0].tool_output.as_deref().unwrap()),
                discriminant,
                "stored {tool_name} output should pass through"
            );
        }
    }

    #[test]
    fn history_stored_write_has_annotation() {
        let write_output = ToolOutput::WriteCode {
            path: "/src/main.rs".into(),
            byte_count: 12,
            lines: vec!["fn main() {}".into()],
        };
        let msgs = tool_use_pair(
            "write",
            serde_json::json!({"path": "/src/main.rs", "content": "fn main() {}"}),
            "wrote 12 bytes",
            false,
        );
        let outputs = HashMap::from([("t1".into(), Arc::new(write_output))]);
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert!(display[0].annotation.is_some());
    }

    #[test]
    fn history_bash_output_truncated() {
        let long_output = (0..200).map(|i| format!("line {i}")).collect::<Vec<_>>();
        let joined = long_output.join("\n");
        let msgs = tool_use_pair(
            "bash",
            serde_json::json!({"command": "cmd"}),
            &joined,
            false,
        );
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        let line_count = display[0].text.lines().count();
        assert!(
            line_count < long_output.len(),
            "output should be truncated, got {line_count} lines for {} input lines",
            long_output.len()
        );
    }
    #[test]
    fn history_no_stored_output_falls_back_to_plain_text() {
        let msgs = tool_use_pair(
            "read",
            serde_json::json!({"path": "/src/main.rs"}),
            "1: fn main() {}",
            false,
        );
        let display = history_to_display(
            &msgs,
            &empty_outputs(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert!(matches!(
            display[0].tool_output.as_deref(),
            Some(ToolOutput::Plain(_))
        ));
        assert!(display[0].text.contains("fn main"));
    }

    #[test]
    fn history_to_display_thinking_blocks() {
        let msgs = vec![Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "reasoning".into(),
                    signature: None,
                    duration_ms: None,
                    reasoning_id: None,
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
                ContentBlock::RedactedThinking { data: "x".into() },
            ]
            .into(),
            ..Default::default()
        }];
        let display = history_to_display(
            &msgs,
            &HashMap::new(),
            &ToolOutputLines::default(),
            false,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 2);
        assert_eq!(display[0].role, DisplayRole::Thinking);
        assert_eq!(display[0].text, "reasoning");
        assert_eq!(display[1].role, DisplayRole::Assistant);
    }

    const RESTORE_OUTPUT: &str = "rendered output";

    fn tool_msg_with_input(tool: &str) -> DisplayMessage {
        let mut msg = DisplayMessage::new(DisplayRole::User, String::new());
        msg.role = DisplayRole::Tool(Box::new(ToolRole {
            id: "t1".into(),
            status: ToolStatus::Success,
            name: tool.into(),
        }));
        msg.tool_raw_input = Some(Arc::new(serde_json::json!({ "q": tool })));
        msg.tool_output = Some(Arc::new(ToolOutput::Plain(RESTORE_OUTPUT.into())));
        msg
    }

    const RESTORE_THEME_GEN: u64 = 7;

    #[test]
    fn restore_item_for_round_trips_fields() {
        let msg = tool_msg_with_input("bash");
        let item = restore_item_for(&msg, ToolOutputLines::default(), RESTORE_THEME_GEN)
            .expect("tool message with input and output must produce a RestoreItem");
        assert_eq!(&*item.tool, "bash");
        assert_eq!(item.tool_use_id, "t1");
        assert!(!item.is_error);
        assert_eq!(item.output, RESTORE_OUTPUT);
        assert_eq!(item.theme_gen, Some(RESTORE_THEME_GEN));
        assert_eq!(item.input, serde_json::json!({ "q": "bash" }));
    }

    #[test]
    fn restore_item_for_skips_structured_outputs_rust_renders() {
        let mut msg = tool_msg_with_input("edit");
        msg.tool_output = Some(Arc::new(edit_output("/src/main.rs")));
        assert!(restore_item_for(&msg, ToolOutputLines::default(), RESTORE_THEME_GEN).is_none());
    }

    #[test]
    fn history_structured_output_produces_no_restore_item() {
        let msgs = tool_use_pair(
            "edit",
            serde_json::json!({"path": "a", "old_string": "x", "new_string": "y"}),
            "edited a",
            false,
        );
        let outputs = HashMap::from([("t1".to_owned(), Arc::new(edit_output("a")))]);
        let tol = ToolOutputLines::default();
        let restorable = |outputs| {
            history_to_display(&msgs, outputs, &tol, false, ClockFormat::Hour24)
                .iter()
                .filter_map(|msg| restore_item_for(msg, tol, RESTORE_THEME_GEN))
                .count()
        };
        assert_eq!(
            restorable(&outputs),
            0,
            "Rust owns Diff rendering on restore"
        );
        assert_eq!(
            restorable(&empty_outputs()),
            1,
            "text-only history still restores via Lua"
        );
    }

    #[test]
    fn history_compact_tools_groups_consecutive_tools() {
        let msgs = vec![
            Message::user("run tasks".into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "thinking step".into(),
                        signature: None,
                        duration_ms: None,
                        reasoning_id: None,
                    },
                    ContentBlock::tool_use(
                        "t1",
                        "bash",
                        serde_json::json!({"command": "cargo test"}),
                    ),
                ]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", "ok", false)].into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "t2",
                    "read",
                    serde_json::json!({"path": "src/lib.rs"}),
                )]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t2", "code", false)].into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "all passed".into(),
                }]
                .into(),
                ..Default::default()
            },
        ];
        let mut out1 = ToolOutput::Plain("ok".into());
        out1.set_duration(std::time::Duration::from_millis(120));
        let mut out2 = ToolOutput::Plain("code".into());
        out2.set_duration(std::time::Duration::from_millis(30));
        let outputs = HashMap::from([
            ("t1".to_owned(), Arc::new(out1)),
            ("t2".to_owned(), Arc::new(out2)),
        ]);
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines::default(),
            true,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 3);
        assert_eq!(display[0].role, DisplayRole::User);
        let DisplayRole::ToolGroup(g) = &display[1].role else {
            panic!("expected ToolGroup in display[1]");
        };
        assert!(g.sealed);
        assert_eq!(g.entries.len(), 3);
        assert!(matches!(
            &g.entries[0],
            GroupEntry::Thinking(th) if th.text == "thinking step" && th.duration.is_none()
        ));
        assert!(
            matches!(&g.entries[1], GroupEntry::Tool(t) if t.name.as_ref() == "bash" && t.duration == Some(std::time::Duration::from_millis(120)))
        );
        assert!(
            matches!(&g.entries[2], GroupEntry::Tool(t) if t.name.as_ref() == "read" && t.duration == Some(std::time::Duration::from_millis(30)))
        );
        assert_eq!(g.total_duration(), std::time::Duration::from_millis(150));
        assert_eq!(display[2].role, DisplayRole::Assistant);
        assert_eq!(display[2].text, "all passed");
    }

    #[test]
    fn history_compact_tools_background_bash_renders_standalone_and_splits_groups() {
        let msgs = vec![
            Message::user("run build and tests".into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "thinking step".into(),
                        signature: None,
                        duration_ms: None,
                        reasoning_id: None,
                    },
                    ContentBlock::tool_use("t1", "read", serde_json::json!({"path": "src/lib.rs"})),
                ]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", "code", false)].into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "t2",
                    "bash",
                    serde_json::json!({
                        "command": "cargo test",
                        "background": true
                    }),
                )]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result(
                    "t2",
                    "Running in the background.",
                    false,
                )]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "t3",
                    "read",
                    serde_json::json!({"path": "Cargo.toml"}),
                )]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t3", "[package]", false)].into(),
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "all dispatched".into(),
                }]
                .into(),
                ..Default::default()
            },
        ];
        let outputs = HashMap::new();
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines::default(),
            true,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 5);
        assert_eq!(display[0].role, DisplayRole::User);

        let DisplayRole::ToolGroup(g1) = &display[1].role else {
            panic!("expected ToolGroup in display[1]");
        };
        assert!(g1.sealed);
        assert_eq!(g1.entries.len(), 2);
        assert!(matches!(&g1.entries[0], GroupEntry::Thinking(_)));
        assert!(matches!(&g1.entries[1], GroupEntry::Tool(t) if t.name.as_ref() == "read"));

        let DisplayRole::Tool(b) = &display[2].role else {
            panic!("expected Tool in display[2]");
        };
        assert_eq!(b.id, "t2");
        assert_eq!(b.name.as_ref(), "bash");

        let DisplayRole::ToolGroup(g2) = &display[3].role else {
            panic!("expected ToolGroup in display[3]");
        };
        assert!(g2.sealed);
        assert_eq!(g2.entries.len(), 1);
        assert!(matches!(&g2.entries[0], GroupEntry::Tool(t) if t.name.as_ref() == "read"));

        assert_eq!(display[4].role, DisplayRole::Assistant);
        assert_eq!(display[4].text, "all dispatched");
    }

    #[test]
    fn history_compact_tools_formats_calling_reason() {
        let msgs = vec![
            Message::user("inspect code".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "t1",
                    "read",
                    serde_json::json!({
                        "path": "src/main.rs",
                        "offset": 1,
                        "limit": 50,
                        "toolcall_reason": "checking entry point"
                    }),
                )]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", "fn main() {}", false)].into(),
                ..Default::default()
            },
        ];
        let outputs = HashMap::new();
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines::default(),
            true,
            ClockFormat::Hour24,
        );
        assert_eq!(display.len(), 2);
        let DisplayRole::ToolGroup(g) = &display[1].role else {
            panic!("expected ToolGroup in display[1]");
        };
        let GroupEntry::Tool(t) = &g.entries[0] else {
            panic!("expected GroupEntry::Tool");
        };
        assert_eq!(t.summary, "checking entry point · src/main.rs:1-50");
    }

    #[test]
    fn history_compact_tools_stores_batch_raw_input() {
        const BATCH_OUTPUT: &str = "## read\nfn main() {\n    run();\n}\n\nAll tools succeeded.";
        let batch_input = serde_json::json!({
            "tool_calls": [
                {
                    "tool": "read",
                    "parameters": {
                        "path": "src/main.rs",
                        "offset": 1,
                        "limit": 50,
                        "toolcall_reason": "checking entry point"
                    }
                }
            ],
            "toolcall_reason": "batching tools"
        });
        let msgs = vec![
            Message::user("inspect code".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use("t1", "batch", batch_input.clone())].into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("t1", BATCH_OUTPUT, false)].into(),
                ..Default::default()
            },
        ];
        let outputs = HashMap::new();
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines {
                other: 2,
                ..ToolOutputLines::default()
            },
            true,
            ClockFormat::Hour24,
        );
        let DisplayRole::ToolGroup(g) = &display[1].role else {
            panic!("expected ToolGroup in display[1]");
        };
        let GroupEntry::Tool(t) = &g.entries[0] else {
            panic!("expected GroupEntry::Tool");
        };
        assert_eq!(t.summary, "batching tools · 1 tool");
        assert_eq!(t.raw_input.as_ref(), Some(&batch_input));
        let detail = t.detail.as_ref().unwrap();
        assert!(detail.raw_input.is_none());
        assert_eq!(detail.live_output.as_deref(), Some(BATCH_OUTPUT));
        assert_eq!(detail.annotation.as_deref(), Some("6 lines"));
        assert_eq!(detail.truncated_lines, 4);
    }

    #[test_case(ToolOutput::Plain("saved".into()), None ; "saved_plain")]
    #[test_case(edit_output("a.rs"), None ; "saved_diff")]
    #[test_case(ToolOutput::Plain("".into()), Some(RESTORE_OUTPUT) ; "empty_plain")]
    #[test_case(ToolOutput::GrepResult { entries: vec![] }, Some(RESTORE_OUTPUT) ; "empty_grep")]
    fn history_compact_keeps_result_only_for_empty_output(
        output: ToolOutput,
        fallback: Option<&str>,
    ) {
        let messages = tool_use_pair(
            "bash",
            serde_json::json!({"command": "ls"}),
            RESTORE_OUTPUT,
            true,
        );
        let outputs = HashMap::from([("t1".into(), Arc::new(output))]);
        let display = history_to_display(
            &messages,
            &outputs,
            &ToolOutputLines::default(),
            true,
            ClockFormat::Hour24,
        );
        let DisplayRole::ToolGroup(group) = &display[0].role else {
            panic!("expected group")
        };
        let GroupEntry::Tool(entry) = &group.entries[0] else {
            panic!("expected tool")
        };
        let detail = entry.detail.as_ref().unwrap();
        assert_eq!(entry.status, ToolStatus::Error);
        assert!(Arc::ptr_eq(detail.output.as_ref().unwrap(), &outputs["t1"]));
        assert_eq!(detail.live_output.as_deref(), fallback);
    }

    #[test]
    fn history_compact_tools_preserves_question_children() {
        let q_input = serde_json::json!({
            "questions": [
                {
                    "question": "Which breakfast items?",
                    "header": "Breakfast",
                    "options": [{ "label": "eggs" }, { "label": "toast" }]
                },
                {
                    "question": "Sweet or savory?",
                    "header": "Taste",
                    "options": [{ "label": "savory" }]
                }
            ],
            "toolcall_reason": "asking breakfast"
        });
        let msgs = vec![
            Message::user("plan breakfast".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use("q1", "question", q_input.clone())].into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("q1", "done", false)].into(),
                ..Default::default()
            },
        ];
        let mut outputs = HashMap::new();
        outputs.insert(
            "q1".to_string(),
            Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
                text: "Breakfast: eggs, toast\nTaste: savory".into(),
                instructions: None,
                state: Some(serde_json::json!({
                    "answers": [["eggs", "toast"], ["savory"]]
                })),
                loaded_tools: Vec::new(),
                duration_ms: None,
            })),
        );
        let display = history_to_display(
            &msgs,
            &outputs,
            &ToolOutputLines::default(),
            true,
            ClockFormat::Hour24,
        );
        let DisplayRole::ToolGroup(g) = &display[1].role else {
            panic!("expected ToolGroup in display[1]");
        };
        let GroupEntry::Tool(t) = &g.entries[0] else {
            panic!("expected GroupEntry::Tool");
        };
        assert_eq!(t.children.len(), 2);
        assert_eq!(t.children[0].name.as_ref(), "Breakfast:");
        assert_eq!(t.children[0].summary, "eggs, toast");
        assert_eq!(t.children[1].name.as_ref(), "Taste:");
        assert_eq!(t.children[1].summary, "savory");
    }

    #[test]
    fn restore_item_for_returns_none_when_data_missing() {
        let tol = ToolOutputLines::default();

        let plain = DisplayMessage::new(DisplayRole::Assistant, "hi".into());
        assert!(restore_item_for(&plain, tol, RESTORE_THEME_GEN).is_none());

        let mut no_input = tool_msg_with_input("bash");
        no_input.tool_raw_input = None;
        assert!(restore_item_for(&no_input, tol, RESTORE_THEME_GEN).is_none());

        let mut no_output = tool_msg_with_input("bash");
        no_output.tool_output = None;
        assert!(restore_item_for(&no_output, tol, RESTORE_THEME_GEN).is_none());
    }

    fn message_rows(chat: &Chat) -> Vec<(&DisplayRole, &str)> {
        (0..chat.message_count())
            .map(|index| {
                let message = chat.message_at(index).unwrap();
                (&message.role, message.text.as_str())
            })
            .collect()
    }

    #[test_case(false ; "manual")]
    #[test_case(true ; "automatic")]
    fn compaction_started_flushes_prior_stream_once(automatic: bool) {
        let mut chat = chat();
        text_delta(&mut chat, REPLY_TEXT);
        chat.handle_event(AgentEvent::ThinkingDelta {
            text: COMPACTION_THINKING.into(),
        });
        if automatic {
            chat.handle_event(AgentEvent::AutoCompacting {
                context_size: 0,
                context_window: 0,
            });
        }

        chat.handle_event(AgentEvent::CompactionStarted);

        assert!(chat.streaming_text_is_empty());
        assert!(chat.streaming_thinking_is_empty());
        assert_eq!(
            message_rows(&chat),
            [
                (&DisplayRole::Thinking, COMPACTION_THINKING),
                (&DisplayRole::Assistant, REPLY_TEXT),
                (&DisplayRole::Assistant, COMPACTING_TEXT),
            ]
        );
    }

    #[test_case(0, 0, 0, None, COMPACTED_ZERO ; "zero")]
    #[test_case(12_400, 148_000, 23_000, None, COMPACTED_CONTEXT ; "typical_context")]
    #[test_case(12_400, 148_000, 23_000, Some(COMPACTION_PLUGIN), COMPACTED_BY_PLUGIN ; "names_the_plugin")]
    fn compaction_done_flushes_streaming_buffers(
        duration_ms: u64,
        context_size_before: u32,
        context_size_after: u32,
        plugin: Option<&str>,
        expected: &str,
    ) {
        let mut chat = chat();
        chat.handle_event(AgentEvent::CompactionStarted);
        text_delta(&mut chat, COMPACTION_SUMMARY);
        chat.handle_event(AgentEvent::ThinkingDelta {
            text: COMPACTION_THINKING.into(),
        });
        assert!(!chat.streaming_text_is_empty());
        assert!(!chat.streaming_thinking_is_empty());

        chat.handle_event(AgentEvent::CompactionDone {
            context_size_before,
            context_size_after,
            context_window: 0,
            summary: COMPACTION_SUMMARY.into(),
            duration_ms,
            has_open_scope: false,
            plugin: plugin.map(str::to_owned),
        });
        assert!(chat.streaming_text_is_empty());
        assert!(chat.streaming_thinking_is_empty());
        assert_eq!(
            message_rows(&chat),
            [
                (&DisplayRole::Assistant, COMPACTING_TEXT),
                (&DisplayRole::Thinking, COMPACTION_THINKING),
                (&DisplayRole::Assistant, COMPACTION_SUMMARY),
                (&DisplayRole::Notice, expected),
            ]
        );

        text_delta(&mut chat, REPLY_TEXT);
        chat.flush();
        assert_eq!(chat.message_count(), 5);
        assert_eq!(chat.last_message_text(), REPLY_TEXT);
        assert_eq!(chat.last_message_role(), Some(&DisplayRole::Assistant));
    }

    #[test_case(AgentEvent::Error { message: COMPACTION_ERROR.into(), auth: false, totals: RunTotals::default() } ; "error")]
    #[test_case(AgentEvent::Done { usage: Default::default(), context_size: 0, context_window: 0, num_turns: 0, reason: DoneReason::Cancelled } ; "cancelled")]
    fn interrupted_compaction_has_no_success_notice(ending: AgentEvent) {
        let mut chat = chat();
        chat.handle_event(AgentEvent::CompactionStarted);
        text_delta(&mut chat, COMPACTION_SUMMARY);

        chat.handle_event(ending);

        assert!(chat.messages().iter().all(|m| m.created_at.is_none()));
        assert!(chat.streaming_text_is_empty());
        assert_eq!(
            message_rows(&chat),
            [
                (&DisplayRole::Assistant, COMPACTING_TEXT),
                (&DisplayRole::Assistant, COMPACTION_SUMMARY),
            ]
        );
    }

    /// The transcript keeps growing after the ending, since the subagent chat
    /// stays on screen while the parent turn talks on. A fix aimed at the last
    /// message would eat whatever landed in between.
    #[test]
    fn a_correction_rewrites_the_recorded_bubble_not_the_last_one() {
        let mut chat = chat();
        end(&mut chat, TaskOutcome::Unknown);
        let ending = chat.message_count() - 1;

        chat.show_user_message(USER_TEXT, Vec::new());
        text_delta(&mut chat, REPLY_TEXT);
        chat.flush();
        let before = chat.message_count();

        end(&mut chat, TaskOutcome::Error);

        assert_eq!(chat.message_count(), before);
        let bubble = chat
            .message_at(ending)
            .expect("recorded ending still there");
        assert_eq!(bubble.text, ERROR_TEXT);
        assert_eq!(bubble.role, DisplayRole::Error);
        assert_eq!(
            chat.message_at(ending + 1).map(|m| &m.role),
            Some(&DisplayRole::User)
        );
        assert_eq!(
            chat.message_at(ending + 1).map(|m| m.text.as_str()),
            Some(USER_TEXT)
        );
        assert_eq!(chat.last_message_text(), REPLY_TEXT);
        assert_eq!(chat.last_message_role(), Some(&DisplayRole::Assistant));
    }

    /// The stream is flushed before the ending is pushed, so a reply still in
    /// the buffer keeps its place ahead of it and the recorded index points at
    /// the ending, not at the flushed text.
    #[test]
    fn a_pending_stream_lands_before_the_ending_bubble() {
        let mut chat = chat();
        text_delta(&mut chat, REPLY_TEXT);
        assert!(!chat.streaming_text_is_empty());

        end(&mut chat, TaskOutcome::Unknown);

        assert!(chat.streaming_text_is_empty());
        assert_eq!(chat.message_count(), 2);
        assert_eq!(
            chat.message_at(0).map(|m| m.text.as_str()),
            Some(REPLY_TEXT)
        );
        assert_eq!(chat.last_message_text(), DONE_TEXT);

        end(&mut chat, TaskOutcome::Error);

        assert_eq!(chat.message_count(), 2);
        assert_eq!(
            chat.message_at(0).map(|m| m.text.as_str()),
            Some(REPLY_TEXT)
        );
        assert_eq!(
            chat.message_at(0).map(|m| &m.role),
            Some(&DisplayRole::Assistant)
        );
        assert_eq!(chat.last_message_text(), ERROR_TEXT);
        assert_eq!(chat.last_message_role(), Some(&DisplayRole::Error));
    }

    /// Every order two endings can arrive in. Only the placeholder gives way,
    /// a verdict is never walked back, and no order grows a second bubble.
    #[test_case(TaskOutcome::Unknown, TaskOutcome::Done, DONE_TEXT, DisplayRole::Done, TaskStatus::Done   ; "placeholder_settles_as_done")]
    #[test_case(TaskOutcome::Unknown, TaskOutcome::Error, ERROR_TEXT, DisplayRole::Error, TaskStatus::Error ; "placeholder_corrected_to_error")]
    #[test_case(TaskOutcome::Done, TaskOutcome::Error, DONE_TEXT, DisplayRole::Done, TaskStatus::Done     ; "verdict_survives_late_error")]
    #[test_case(TaskOutcome::Error, TaskOutcome::Done, ERROR_TEXT, DisplayRole::Error, TaskStatus::Error  ; "verdict_survives_late_done")]
    #[test_case(TaskOutcome::Done, TaskOutcome::Done, DONE_TEXT, DisplayRole::Done, TaskStatus::Done      ; "repeated_verdict")]
    #[test_case(TaskOutcome::Unknown, TaskOutcome::Unknown, DONE_TEXT, DisplayRole::Done, TaskStatus::Done ; "repeated_placeholder")]
    fn a_second_ending_never_adds_a_bubble(
        first: TaskOutcome,
        second: TaskOutcome,
        text: &str,
        role: DisplayRole,
        status: TaskStatus,
    ) {
        let mut chat = chat();
        chat.show_user_message(USER_TEXT, Vec::new());
        end(&mut chat, first);
        let count = chat.message_count();

        end(&mut chat, second);

        assert_eq!(chat.message_count(), count);
        assert_eq!(chat.last_message_text(), text);
        assert_eq!(chat.last_message_role(), Some(&role));
        assert_eq!(chat.task_status(), status);
    }

    /// The shape `maki.task.list()` serializes: the main chat is not a task,
    /// and a subagent is one from the moment it starts, working until an
    /// ending lands on it.
    #[test]
    fn only_a_subagent_reports_a_task_and_its_status() {
        let main = chat();
        assert!(main.task_id().is_none());
        assert!(!main.is_finished());

        let mut sub = subagent_chat();
        assert_eq!(sub.task_id().map(|id| &**id), Some(TASK_ID));
        assert_eq!(sub.task_status(), TaskStatus::Working);
        assert!(!sub.is_finished());

        end(&mut sub, TaskOutcome::Error);

        assert!(sub.is_finished());
        assert_eq!(sub.task_status(), TaskStatus::Error);
        assert_eq!(sub.task_id().map(|id| &**id), Some(TASK_ID));
    }

    /// Once its run ends, only another run brings a task back. A woken run
    /// opens with no prompt, and what trails a run says nothing of the next.
    #[test_case(AgentEvent::TextDelta { text: USER_TEXT.into() }, TaskStatus::Working ; "a_run_streams")]
    #[test_case(AgentEvent::ObservationLine { text: USER_TEXT.into(), detail: None, markdown: false, end: None }, TaskStatus::Working ; "a_woken_run_lands_its_notice")]
    #[test_case(AgentEvent::SubagentHistory { tool_use_id: TASK_ID.into(), messages: Vec::new() }, TaskStatus::Idle ; "transcript_trails_the_run")]
    #[test_case(AgentEvent::StreamClosed, TaskStatus::Idle ; "close_trails_the_run")]
    fn only_a_run_event_brings_an_idle_task_back(event: AgentEvent, status: TaskStatus) {
        let mut sub = subagent_chat();
        sub.plugin = Some(TASK_PLUGIN.into());
        sub.track_run(&AgentEvent::Error {
            message: ERROR_TEXT.into(),
            auth: false,
            totals: RunTotals::default(),
        });
        assert_eq!(sub.task_status(), TaskStatus::Idle);

        sub.track_run(&event);

        assert_eq!(sub.task_status(), status);
    }

    const STEER_TEXT: &str = "keep going";

    #[test_case(SteerKind::MessageRewritten, REWRITTEN_PREFIX ; "message_rewritten")]
    #[test_case(SteerKind::MessageDropped, DROPPED_PREFIX ; "message_dropped")]
    #[test_case(SteerKind::Continued, CONTINUED_PREFIX ; "continued")]
    #[test_case(SteerKind::CompactDeferred, COMPACT_DEFERRED_PREFIX ; "compact_deferred")]
    #[test_case(SteerKind::CompactContinued, COMPACT_CONTINUED_PREFIX ; "compact_continued")]
    fn steered_shows_one_prefixed_assistant_message(kind: SteerKind, prefix: &str) {
        let mut chat = chat();
        chat.handle_event(AgentEvent::Steered {
            kind,
            text: STEER_TEXT.into(),
        });
        assert_eq!(chat.message_count(), 1);
        let text = chat.last_message_text();
        assert!(
            text.starts_with(prefix) && text.ends_with(STEER_TEXT),
            "{text}"
        );
        assert_eq!(chat.last_message_role(), Some(&DisplayRole::Assistant));
    }

    const TEST_ITEM_LABEL: &str = "monitor";
    const TEST_ITEM_TITLE: &str = "watch tests";
    const TEST_ITEM_DETAIL: &str = "exited (code 0)";

    fn chat_item(status: ChatItemStatus, detail: Option<String>) -> ChatItem {
        ChatItem {
            id: format!("{TEST_ITEM_LABEL}:1").into(),
            label: TEST_ITEM_LABEL.into(),
            title: TEST_ITEM_TITLE.into(),
            status,
            detail,
        }
    }

    fn item_role(chat: &Chat, index: usize) -> (&PluginItemRole, &str) {
        let msg = chat.messages_panel.message_at(index).unwrap();
        let DisplayRole::PluginItem(item) = &msg.role else {
            panic!("expected a plugin item");
        };
        (item, &msg.text)
    }

    #[test]
    fn chat_item_running_creates_its_own_row() {
        let mut chat = chat();
        chat.apply_chat_item(&chat_item(ChatItemStatus::Running, None));
        let (role, text) = item_role(&chat, 0);
        assert_eq!(&*role.name, TEST_ITEM_LABEL);
        assert_eq!(role.status, ChatItemStatus::Running);
        assert_eq!(text, TEST_ITEM_TITLE);
    }

    #[test]
    fn chat_item_done_closes_with_the_detail() {
        let mut chat = chat();
        chat.apply_chat_item(&chat_item(ChatItemStatus::Running, None));
        chat.apply_chat_item(&chat_item(
            ChatItemStatus::Done,
            Some(TEST_ITEM_DETAIL.into()),
        ));
        assert_eq!(
            chat.messages_panel.message_count(),
            1,
            "done updates in place"
        );
        let (role, text) = item_role(&chat, 0);
        assert_eq!(role.status, ChatItemStatus::Done);
        assert_eq!(text, TEST_ITEM_DETAIL);
    }

    #[test]
    fn chat_item_failed_marks_the_item_as_failed() {
        let mut chat = chat();
        chat.apply_chat_item(&chat_item(ChatItemStatus::Running, None));
        chat.apply_chat_item(&chat_item(ChatItemStatus::Failed, None));
        let (role, _) = item_role(&chat, 0);
        assert_eq!(role.status, ChatItemStatus::Failed);
    }

    #[test]
    fn a_terminal_chat_item_creates_the_row_when_running_was_never_shown() {
        let mut chat = chat();
        chat.apply_chat_item(&chat_item(
            ChatItemStatus::Done,
            Some(TEST_ITEM_DETAIL.into()),
        ));
        assert_eq!(chat.messages_panel.message_count(), 1);
        let (role, text) = item_role(&chat, 0);
        assert_eq!(role.status, ChatItemStatus::Done);
        assert_eq!(text, TEST_ITEM_DETAIL);
    }

    #[test]
    fn chat_item_cancelled_marks_the_item_as_cancelled() {
        let mut chat = chat();
        chat.apply_chat_item(&chat_item(ChatItemStatus::Running, None));
        chat.apply_chat_item(&chat_item(ChatItemStatus::Cancelled, None));
        let (role, _) = item_role(&chat, 0);
        assert_eq!(role.status, ChatItemStatus::Cancelled);
    }

    #[test_case(false, None ; "closes_ui_scope_when_compacted_away")]
    #[test_case(true, Some("investigate") ; "keeps_ui_scope_when_backend_stays_open")]
    fn compaction_done_syncs_open_scope_state(has_open_scope: bool, expected_goal: Option<&str>) {
        let mut chat = chat();
        chat.handle_event(AgentEvent::ToolPending {
            id: "s1".into(),
            name: SCOPE_OPEN_TOOL.into(),
        });
        chat.handle_event(AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: "s1".into(),
            tool: SCOPE_OPEN_TOOL.into(),
            summary: String::new(),
            annotation: None,
            input: None,
            raw_input: Some(serde_json::json!({ "goal": "investigate" })),
            output: None,
            render_header: None,
        })));
        chat.handle_event(tool_done(
            "s1",
            SCOPE_OPEN_TOOL,
            ToolOutput::Plain("ok".into()),
        ));
        assert_eq!(chat.active_scope(), Some("investigate"));

        chat.handle_event(AgentEvent::CompactionStarted);
        chat.handle_event(AgentEvent::CompactionDone {
            context_size_before: 100_000,
            context_size_after: 10_000,
            context_window: 200_000,
            summary: COMPACTION_SUMMARY.into(),
            duration_ms: 500,
            has_open_scope,
            plugin: None,
        });

        assert_eq!(chat.active_scope(), expected_goal);
        assert_eq!(chat.scope_turn_stats.is_some(), has_open_scope);
    }
}
