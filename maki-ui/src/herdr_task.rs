use std::collections::VecDeque;
use std::sync::Arc;

use color_eyre::{Result, eyre::OptionExt};
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use futures::StreamExt;
use maki_agent::permissions::TaggedAnswer;
use maki_agent::{
    AgentEvent, AgentInput, AgentMode, Delivery, Envelope, InputSource, SessionControl,
};
use maki_config::UiConfig;
use maki_lua::InputMode;
use maki_providers::RequestOptions;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Block;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::sleep;

use crate::chat::{Chat, ChatEventResult};
use crate::components::compact_detail::CompactDetailModal;
use crate::components::input::{InputAction, InputBox, Placeholder};
use crate::components::keybindings::key;
use crate::components::messages::ClickOutcome;
use crate::components::permission_prompt::{PermissionPrompt, ProjectAnswers};
use crate::components::{
    Overlay,
    queue_panel::{self, QueueEntry},
    scrollbar,
};
use crate::repaint::{Dirty, IDLE_POLL};
use crate::terminal::TerminalGuard;
use crate::text_buffer::sanitize;
use crate::{TaskStatusReporter, appearance, color_compat, theme};

const INPUT_HINT: &str = "Enter sends guidance · Esc stops the task";
const WAIT_HINT: &str = "Opening session · Esc stops the task";

pub enum TaskTerminalEvent {
    Ready(Arc<SessionControl>, RequestOptions, AgentMode),
    Agent(Box<Envelope>),
}

struct Pane {
    chat: Chat,
    input: InputBox,
    permission: PermissionPrompt,
    replies: VecDeque<UnboundedSender<String>>,
    detail: CompactDetailModal,
    session: Option<(Arc<SessionControl>, RequestOptions, AgentMode)>,
}

impl Pane {
    fn new(mut chat: Chat, prompt: &str, config: &UiConfig) -> Self {
        chat.name = sanitize(&chat.name).replace('\n', " ");
        chat.show_user_message(prompt, Vec::new());
        Self {
            chat,
            input: InputBox::new(Default::default(), config.max_input_lines),
            permission: PermissionPrompt::new(),
            replies: VecDeque::new(),
            detail: CompactDetailModal::new(),
            session: None,
        }
    }

    fn event(&mut self, event: TaskTerminalEvent) {
        let envelope = match event {
            TaskTerminalEvent::Ready(control, opts, mode) => {
                self.session = Some((control, opts, mode));
                return;
            }
            TaskTerminalEvent::Agent(envelope) => *envelope,
        };
        let answers = envelope.subagent.and_then(|agent| agent.answer_tx);
        match envelope.event {
            AgentEvent::PermissionRequest {
                id,
                tool,
                scopes,
                reason,
            } => {
                if let Some(tx) = answers {
                    self.detail.close();
                    self.permission
                        .push(id, tool, scopes, None, ProjectAnswers::OnceOnly, reason);
                    self.replies.push_back(tx);
                }
            }
            AgentEvent::AuthRequired => {
                if let Some(tx) = answers {
                    let _ = tx.send(String::new());
                }
            }
            AgentEvent::QueueItemConsumed { text, images } => {
                self.chat.show_user_message(text, images)
            }
            AgentEvent::Retry { message, .. } => {
                self.chat.handle_event(AgentEvent::Notice { text: message });
            }
            event => {
                if let ChatEventResult::Error(message) = self.chat.handle_event(event) {
                    self.chat.fail_in_progress_with_message(message.clone());
                    self.chat.handle_event(AgentEvent::Notice { text: message });
                }
            }
        }
    }

    fn submit(&mut self, delivery: Delivery) {
        if let Some((control, opts, mode)) = &self.session
            && let Some(submission) = self.input.submit()
        {
            let mut input = AgentInput::from_defaults(
                submission.text.clone(),
                mode.clone(),
                submission.images.clone(),
                Default::default(),
                InputSource::Tui,
            );
            input.thinking = opts.thinking;
            input.fast = opts.fast;
            if let Err(reason) = control.send(input, delivery) {
                self.input.set_input(&submission.text);
                for image in submission.images {
                    self.input.attach_image(image);
                }
                self.chat.handle_event(AgentEvent::Notice {
                    text: format!("Message not delivered: {reason}"),
                });
            }
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if self.permission.is_open() {
            if let Some(answer) = self.permission.handle_key(key)
                && let Some(tx) = self.replies.pop_front()
            {
                let _ = tx.send(TaggedAnswer::new(&answer.id, answer.answer).encode());
            }
        } else if self.detail.is_open() {
            self.detail.handle_key(key, self.chat.messages());
        } else if key::QUIT.matches(key) {
            return true;
        } else if key::SCROLL_PAGE_UP.matches(key) {
            self.chat.scroll(self.chat.page());
        } else if key::SCROLL_PAGE_DOWN.matches(key) {
            self.chat.scroll(-self.chat.page());
        } else if key::SCROLL_HALF_UP.matches(key) {
            self.chat.scroll(self.chat.half_page());
        } else if key::SCROLL_HALF_DOWN.matches(key) {
            self.chat.scroll(-self.chat.half_page());
        } else if key::SCROLL_TOP.matches(key) {
            self.chat.scroll_to_top();
        } else if key::SCROLL_BOTTOM.matches(key) {
            self.chat.enable_auto_scroll();
        } else if key::STEER.matches(key) {
            self.submit(Delivery::Interrupt);
        } else if key::UNDO.matches(key) {
            self.input.undo();
        } else {
            match self.input.handle_key(key, InputMode::Insert) {
                InputAction::Submit => self.submit(Delivery::NextTurn),
                InputAction::Passthrough(key) if key.code == KeyCode::Esc => return true,
                _ => {}
            }
        }
        false
    }

    fn view(&mut self, frame: &mut Frame, config: &UiConfig) -> [Rect; 2] {
        let area = frame.area();
        let height = if self.permission.is_open() {
            self.permission.height(area.width)
        } else {
            self.input.height(area.width)
        };
        let queue = self
            .session
            .as_ref()
            .map(|(control, _, _)| control.texts())
            .unwrap_or_default();
        let queue_height =
            queue_panel::height(queue.len()).min(area.height.saturating_sub(height) / 2);
        let [title, log, queued, bottom] = Layout::vertical([
            Constraint::Length(u16::from(area.height.saturating_sub(height) > 1)),
            Constraint::Min(0),
            Constraint::Length(queue_height),
            Constraint::Length(height),
        ])
        .areas(area);
        let t = theme::current();
        frame.render_widget(Block::default().style(Style::new().bg(t.background)), area);
        frame.render_widget(Line::styled(self.chat.name.as_str(), t.panel_title), title);
        self.chat.view(
            frame,
            log,
            false,
            config.inline_images && !self.detail.is_open(),
            &[],
        );
        let entries: Vec<_> = queue
            .into_iter()
            .map(|text| QueueEntry {
                text: text.into(),
                color: t.foreground,
                is_steer: false,
            })
            .collect();
        queue_panel::preview(frame, queued, &entries);
        let caret = if self.permission.is_open() {
            self.permission.view(frame, bottom)
        } else {
            let hint = if self.session.is_some() {
                INPUT_HINT
            } else {
                WAIT_HINT
            };
            self.input.view(
                frame,
                bottom,
                Placeholder::SubagentQueue,
                t.input_border,
                Some(Line::raw(hint)),
            )
        };
        if self.detail.is_open() {
            self.detail.view(frame, area, self.chat.messages());
        } else if let Some(caret) = caret {
            frame.set_cursor_position(caret);
        }
        [log, bottom]
    }

    fn mouse(&mut self, event: MouseEvent, [log, bottom]: [Rect; 2], lines: i32) {
        let pos = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let delta = if event.kind == MouseEventKind::ScrollUp {
                    lines
                } else {
                    -lines
                };
                if self.detail.is_open() {
                    self.detail.scroll(delta);
                } else if log.contains(pos) {
                    self.chat.scroll(delta);
                } else if !self.permission.is_open() {
                    self.input.scroll(delta);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if self.detail.is_open() => {
                if !self.detail.contains(pos) {
                    self.detail.close();
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if log.contains(pos) && !self.permission.is_open() =>
            {
                if self
                    .chat
                    .is_scroll_to_bottom_hit(event.row, event.column, log)
                {
                    self.chat.enable_auto_scroll();
                } else {
                    match self.chat.handle_click(event.row, event.column, log) {
                        ClickOutcome::OpenCompact(target) => {
                            self.detail.open_target(&mut self.chat, target)
                        }
                        ClickOutcome::OpenTask(_) => {
                            self.chat.toggle_click(event.row, log);
                        }
                        _ => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if bottom.contains(pos) && !self.permission.is_open() =>
            {
                self.input.handle_click(bottom, event.row, event.column)
            }
            MouseEventKind::Moved => {
                let target =
                    (log.contains(pos) && !self.detail.is_open() && !self.permission.is_open())
                        .then(|| self.chat.compact_target_at(event.row, log))
                        .flatten();
                self.chat.set_hovered_compact(target);
            }
            _ => {}
        }
    }
}

/// Drive the existing worker until its runner finishes or the user stops it.
pub async fn interact_with_task(
    chat: Chat,
    prompt: &str,
    mut events: UnboundedReceiver<TaskTerminalEvent>,
    max_log_bytes: u64,
    ui_config: &UiConfig,
    status: &mut TaskStatusReporter,
) -> Result<()> {
    let (_guard, mut terminal) = TerminalGuard::init_for_task(max_log_bytes)?;
    color_compat::init();
    appearance::init(ui_config.theme.as_ref());
    if let Some(pair) = &ui_config.theme
        && let Err(err) = theme::apply_configured(pair)
    {
        tracing::warn!(%err, "could not apply task theme");
    }
    scrollbar::set_enabled(ui_config.scrollbar);
    let mut keys = EventStream::new();
    let mut pane = Pane::new(chat, prompt, ui_config);
    let lines = i32::try_from(ui_config.mouse_scroll_lines).unwrap_or(i32::MAX);
    let mut areas = [Rect::default(); 2];
    let mut dirty = Dirty::YES;
    let mut queue_len = 0;
    loop {
        let pending = pane
            .session
            .as_ref()
            .map_or(0, |(control, _, _)| control.len());
        dirty |= (pending != queue_len).into();
        queue_len = pending;
        dirty |= pane.chat.tick() | pane.input.poll_decor().into();
        if dirty.take() {
            terminal.draw(|frame| areas = pane.view(frame, ui_config))?;
        }
        let cadence = pane.chat.cadence();
        tokio::select! {
            ev = events.recv() => {
                pane.event(ev.ok_or_eyre("task event stream closed")?);
                while let Ok(ev) = events.try_recv() { pane.event(ev); }
                dirty = Dirty::YES;
            },
            event = keys.next() => {
                match event.ok_or_eyre("terminal input closed")?? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => if pane.key(key) { return Ok(()); },
                    Event::Paste(text) if pane.permission.is_open() => pane.permission.handle_paste(&text),
                    Event::Paste(text) if !pane.detail.is_open() => { pane.input.handle_paste(&text); }
                    Event::Mouse(event) => pane.mouse(event, areas, lines),
                    _ => {}
                }
                dirty = Dirty::YES;
            },
            _ = sleep(cadence.frame().unwrap_or(IDLE_POLL)) => { dirty |= cadence.moves().into(); }
        }
        status.permission_pending(pane.permission.is_open());
    }
}

#[cfg(test)]
mod tests {
    use super::{Pane, TaskTerminalEvent};
    use crate::app::tests::subagent_info;
    use crate::chat::Chat;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use maki_agent::{
        AgentEvent, AgentMode, EndReason, Envelope,
        permissions::{PermissionAnswer, TaggedAnswer},
    };
    use maki_config::{ToolKey, UiConfig};
    use maki_lua::EventHandle;
    use maki_storage::id::MakiId;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn permission_answers_and_guidance_reach_separate_channels() {
        const REQUEST: &str = "permission-1";
        const GUIDANCE: &str = "check the second file";
        let mut agent = subagent_info("task-1", "Lynx");
        let control = agent.control.clone();
        let (answer, mut replies) = unbounded_channel();
        agent.answer_tx = Some(answer);
        let config = UiConfig::default();
        let chat = Chat::new(
            MakiId::generate(),
            None,
            agent.name.clone(),
            config.clone(),
            EventHandle::disconnected_for_test(),
        );
        let mut pane = Pane::new(chat, "initial task", &config);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        pane.input.set_input(GUIDANCE);
        assert!(!pane.key(key(KeyCode::Enter)));
        assert_eq!(pane.input.draft_text(), GUIDANCE);
        pane.event(TaskTerminalEvent::Ready(
            control.clone(),
            Default::default(),
            AgentMode::Build,
        ));
        pane.event(TaskTerminalEvent::Agent(Box::new(Envelope {
            run_id: 1,
            subagent: Some(agent),
            event: AgentEvent::PermissionRequest {
                id: REQUEST.into(),
                tool: ToolKey::native("write"),
                scopes: Vec::new(),
                reason: None,
            },
        })));
        assert!(!pane.key(key(KeyCode::Enter)));
        assert!(replies.try_recv().is_err());
        assert!(control.is_empty());
        assert!(!pane.key(key(KeyCode::Char('n'))));
        assert!(!pane.key(key(KeyCode::Enter)));
        assert_eq!(
            replies.try_recv().unwrap(),
            TaggedAnswer::new(REQUEST, PermissionAnswer::Deny).encode()
        );
        assert!(!pane.key(key(KeyCode::Enter)));
        assert_eq!(control.texts(), [GUIDANCE]);
        control.end(EndReason::Closed);
        pane.input.set_input(GUIDANCE);
        assert!(!pane.key(key(KeyCode::Enter)));
        assert_eq!(pane.input.draft_text(), GUIDANCE);
        assert!(pane.chat.last_message_text().contains("session closed"));
    }
}
