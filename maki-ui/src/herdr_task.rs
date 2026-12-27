use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
use maki_providers::{RequestOptions, format_tokens};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::sleep;
use unicode_width::UnicodeWidthStr;

use crate::app::FLASH_CANCEL;
use crate::chat::{Chat, ChatEventResult};
use crate::components::compact_detail::CompactDetailModal;
use crate::components::input::{InputAction, InputBox, Placeholder};
use crate::components::keybindings::key;
use crate::components::messages::{ClickOutcome, ImagePreview};
use crate::components::permission_prompt::{PermissionPrompt, ProjectAnswers};
use crate::components::{
    Overlay,
    queue_panel::{self, QueueEntry},
    scrollbar, status_bar, truncate_to_width,
};
use crate::repaint::{Dirty, IDLE_POLL};
use crate::terminal::TerminalGuard;
use crate::text_buffer::sanitize;
use crate::{TaskStatusReporter, appearance, color_compat, terminal_image, theme};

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
    image_preview: ImagePreview,
    session: Option<(Arc<SessionControl>, RequestOptions, AgentMode)>,
    context_size: u32,
    context_window: u32,
    last_esc: Option<Instant>,
    flash_duration: Duration,
}

impl Pane {
    fn new(mut chat: Chat, prompt: &str, config: &UiConfig, context_window: u32) -> Self {
        chat.name = sanitize(&chat.name).replace('\n', " ");
        chat.show_user_message(prompt, Vec::new());
        Self {
            chat,
            input: InputBox::new(Default::default(), config.max_input_lines),
            permission: PermissionPrompt::new(),
            replies: VecDeque::new(),
            detail: CompactDetailModal::new(),
            image_preview: ImagePreview::default(),
            session: None,
            context_size: 0,
            context_window,
            last_esc: None,
            flash_duration: config.flash_duration(),
        }
    }

    fn update_context(&mut self, size: u32, window: u32) {
        self.context_size = size;
        if window > 0 {
            self.context_window = window;
        }
    }

    fn render_title(&self, frame: &mut Frame, area: Rect) {
        let t = theme::current();
        if self.context_window == 0 {
            frame.render_widget(Line::styled(self.chat.name.as_str(), t.panel_title), area);
            return;
        }
        let (pct, mut full_spans) =
            status_bar::context_bar_spans(self.context_size, self.context_window);
        let size = format_tokens(self.context_size).to_uppercase();
        let window = format_tokens(self.context_window).to_uppercase();
        let label = format!(" {size}/{window} ({pct:.1}%)");
        full_spans.push(Span::styled(label.as_str(), t.status_dim));
        let full_width = full_spans
            .iter()
            .map(|span| span.content.width())
            .sum::<usize>();
        let compact = format!(" {size}/{window} ({pct:.1}%)");
        let compact_width = compact.width();
        let avail = usize::from(area.width);
        let (meter_spans, meter_width) = if full_width <= avail {
            (full_spans, full_width)
        } else if compact_width <= avail {
            (vec![Span::styled(compact, t.status_dim)], compact_width)
        } else {
            frame.render_widget(Line::styled(self.chat.name.as_str(), t.panel_title), area);
            return;
        };
        let [title_area, meter_area] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(meter_width as u16)])
                .areas(area);
        let title_text = truncate_to_width(self.chat.name.as_str(), usize::from(title_area.width));
        frame.render_widget(Line::styled(title_text, t.panel_title), title_area);
        frame.render_widget(Line::from(meter_spans), meter_area);
    }

    fn is_esc_armed(&self) -> bool {
        self.last_esc
            .is_some_and(|t| t.elapsed() < self.flash_duration)
    }

    fn clear_expired_esc(&mut self) -> Dirty {
        if self
            .last_esc
            .is_some_and(|t| t.elapsed() >= self.flash_duration)
        {
            self.last_esc = None;
            return Dirty::YES;
        }
        Dirty::NO
    }

    fn handle_esc(&mut self) -> bool {
        if self.is_esc_armed() {
            self.last_esc = None;
            return true;
        }
        self.last_esc = Some(Instant::now());
        false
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
                    self.last_esc = None;
                    self.detail.close();
                    self.image_preview.close();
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
                match &event {
                    AgentEvent::TurnComplete(tc) => {
                        let size = tc.context_size.unwrap_or_else(|| {
                            tc.usage.context_tokens().min(u32::MAX as u64) as u32
                        });
                        self.update_context(size, tc.context_window);
                    }
                    AgentEvent::AutoCompacting {
                        context_size,
                        context_window,
                    } => self.update_context(*context_size, *context_window),
                    AgentEvent::CompactionDone {
                        context_size_after,
                        context_window,
                        ..
                    } => self.update_context(*context_size_after, *context_window),
                    _ => {}
                }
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
            self.last_esc = None;
            if let Some(answer) = self.permission.handle_key(key)
                && let Some(tx) = self.replies.pop_front()
            {
                let _ = tx.send(TaggedAnswer::new(&answer.id, answer.answer).encode());
            }
        } else if self.image_preview.is_open() {
            self.last_esc = None;
            self.image_preview.handle_key(key);
        } else if self.detail.is_open() {
            self.last_esc = None;
            self.detail.handle_key(key, self.chat.messages());
        } else if key::QUIT.matches(key) {
            return true;
        } else if key.code == KeyCode::Esc {
            self.input.buffer.deselect();
            return self.handle_esc();
        } else {
            self.last_esc = None;
            if key::SCROLL_PAGE_UP.matches(key) {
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
            } else if let InputAction::Submit = self.input.handle_key(key, InputMode::Insert) {
                self.submit(Delivery::NextTurn);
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
        self.render_title(frame, title);
        if self.detail.is_open() || self.image_preview.is_open() || self.permission.is_open() {
            self.chat.clear_hover();
        }
        self.chat.view(
            frame,
            log,
            false,
            config.inline_images && !self.detail.is_open() && !self.image_preview.is_open(),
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
            let hint = if self.is_esc_armed() {
                Line::styled(FLASH_CANCEL, t.status_notice)
            } else if self.session.is_some() {
                Line::raw(INPUT_HINT)
            } else {
                Line::raw(WAIT_HINT)
            };
            self.input.view(
                frame,
                bottom,
                Placeholder::SubagentQueue,
                t.input_border,
                Some(hint),
            )
        };
        if self.image_preview.is_open() {
            self.image_preview.view(frame);
        } else if self.detail.is_open() {
            self.detail.view(frame, area, self.chat.messages());
        } else if let Some(caret) = caret {
            frame.set_cursor_position(caret);
        }
        [log, bottom]
    }

    fn mouse(&mut self, event: MouseEvent, [log, bottom]: [Rect; 2], lines: i32) {
        if self.image_preview.is_open() {
            self.image_preview.handle_mouse(event);
            return;
        }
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
                    if self.permission.is_open() || !self.chat.scroll_timeline(pos, delta) {
                        self.chat.scroll(delta);
                    }
                } else if !self.permission.is_open() {
                    self.input.scroll(delta);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if self.detail.is_open() => {
                self.last_esc = None;
                if !self.detail.contains(pos) {
                    self.detail.close();
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if log.contains(pos) && !self.permission.is_open() =>
            {
                self.last_esc = None;
                if self.chat.click_timeline(pos) {
                    return;
                }
                if self
                    .chat
                    .is_scroll_to_bottom_hit(event.row, event.column, log)
                {
                    self.chat.enable_auto_scroll();
                } else {
                    match self.chat.handle_click(event.row, event.column, log) {
                        ClickOutcome::PreviewImage(source) => self.image_preview.open(source),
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
                self.last_esc = None;
                self.input.handle_click(bottom, event.row, event.column)
            }
            MouseEventKind::Moved => {
                let over_log =
                    log.contains(pos) && !self.detail.is_open() && !self.permission.is_open();
                self.chat.hover_messages(over_log.then_some(pos), log);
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
    context_window: u32,
) -> Result<()> {
    let (_guard, mut terminal) = TerminalGuard::init_for_task(max_log_bytes)?;
    color_compat::init();
    appearance::init(ui_config.theme.as_ref());
    terminal_image::init(ui_config.inline_images);
    if let Some(pair) = &ui_config.theme
        && let Err(err) = theme::apply_configured(pair)
    {
        tracing::warn!(%err, "could not apply task theme");
    }
    scrollbar::set_enabled(ui_config.scrollbar);
    let mut keys = EventStream::new();
    let mut pane = Pane::new(chat, prompt, ui_config, context_window);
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
        dirty |= pane.chat.tick()
            | pane.image_preview.poll()
            | pane.input.poll_decor().into()
            | pane.clear_expired_esc();
        if dirty.take() {
            terminal.draw(|frame| areas = pane.view(frame, ui_config))?;
        }
        let cadence = pane.chat.cadence();
        tokio::select! {
            ev = events.recv() => {
                pane.event(ev.ok_or_eyre("task event stream closed")?);
                #[allow(clippy::disallowed_methods)]
                while let Ok(ev) = events.try_recv() { pane.event(ev); }
                dirty = Dirty::YES;
            },
            event = keys.next() => {
                match event.ok_or_eyre("terminal input closed")?? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => if pane.key(key) { return Ok(()); },
                    Event::Paste(text) if pane.permission.is_open() => pane.permission.handle_paste(&text),
                    Event::Paste(text) if !pane.detail.is_open() && !pane.image_preview.is_open() => { pane.input.handle_paste(&text); }
                    Event::Mouse(event) => pane.mouse(event, areas, lines),
                    Event::Resize(..) => terminal_image::resize(),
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
    use super::{INPUT_HINT, Pane, TaskTerminalEvent, WAIT_HINT};
    use crate::app::FLASH_CANCEL;
    use crate::app::tests::subagent_info;
    use crate::chat::Chat;
    use crate::repaint::Dirty;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use maki_agent::{
        AgentEvent, AgentMode, EndReason, Envelope, TurnCompleteEvent, TurnTiming,
        permissions::{PermissionAnswer, TaggedAnswer},
    };
    use maki_config::{ToolKey, UiConfig};
    use maki_lua::EventHandle;
    use maki_providers::{Message, TokenUsage};
    use maki_storage::id::MakiId;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc::unbounded_channel;

    fn test_pane() -> (Pane, UiConfig) {
        let config = UiConfig {
            flash_duration_ms: 60_000,
            ..UiConfig::default()
        };
        let chat = Chat::new(
            MakiId::generate(),
            None,
            "Lynx · inspect · responses/default [high]".into(),
            config.clone(),
            EventHandle::disconnected_for_test(),
        );
        (Pane::new(chat, "initial task", &config, 0), config)
    }

    fn render_text(pane: &mut Pane, config: &UiConfig) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| {
                pane.view(frame, config);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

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
        let mut pane = Pane::new(chat, "initial task", &config, 0);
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

    #[test]
    fn double_esc_confirms_stop_and_single_esc_shows_hint() {
        let (mut pane, config) = test_pane();
        pane.event(TaskTerminalEvent::Ready(
            subagent_info("task-1", "Lynx").control,
            Default::default(),
            AgentMode::Build,
        ));
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

        assert!(render_text(&mut pane, &config).contains(INPUT_HINT));
        assert!(!pane.key(esc));
        assert!(pane.is_esc_armed());
        let armed_screen = render_text(&mut pane, &config);
        assert!(armed_screen.contains(FLASH_CANCEL));
        assert!(!armed_screen.contains(INPUT_HINT));

        // Another key disarms the pending Esc.
        assert!(!pane.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)));
        assert!(!pane.is_esc_armed());
        assert!(render_text(&mut pane, &config).contains(INPUT_HINT));

        // First Esc arms, second within flash_duration stops the task.
        assert!(!pane.key(esc));
        assert!(pane.is_esc_armed());
        assert!(pane.key(esc));
    }

    #[test]
    fn stale_esc_expires_without_stopping() {
        let (mut pane, config) = test_pane();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert!(!pane.key(esc));
        assert_eq!(pane.clear_expired_esc(), Dirty::NO);

        pane.last_esc = Instant::now().checked_sub(pane.flash_duration + Duration::from_secs(1));
        assert!(!pane.is_esc_armed());
        assert_eq!(pane.clear_expired_esc(), Dirty::YES);
        assert_eq!(pane.clear_expired_esc(), Dirty::NO);
        assert!(render_text(&mut pane, &config).contains(WAIT_HINT));

        pane.last_esc = Instant::now().checked_sub(pane.flash_duration + Duration::from_secs(1));
        assert!(!pane.key(esc));
        assert!(pane.is_esc_armed());
    }

    fn render_width(pane: &mut Pane, config: &UiConfig, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
        terminal
            .draw(|frame| {
                pane.view(frame, config);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.width)
            .map(|x| buf[(x, 0)].symbol())
            .collect::<String>()
    }

    #[test]
    fn title_shows_context_usage_and_updates_on_turn_and_compaction() {
        const INITIAL_WINDOW: u32 = 450_000;
        const TURN_SIZE: u32 = 225_000;
        const COMPACTED_SIZE: u32 = 45_000;
        const SERVED_WINDOW: u32 = 1_000_000;
        let (mut pane, config) = test_pane();
        pane.context_window = INITIAL_WINDOW;

        let initial = render_width(&mut pane, &config, 100);
        assert!(
            initial.contains("[░░░░░░░░░░] 0/450.0K (0.0%)"),
            "{initial:?}"
        );

        pane.event(TaskTerminalEvent::Agent(Box::new(Envelope {
            run_id: 1,
            subagent: None,
            event: AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
                message: Message::user(String::new()),
                usage: TokenUsage::default(),
                model: "proxy/group/gpt-astra".into(),
                context_size: Some(TURN_SIZE),
                context_window: INITIAL_WINDOW,
                timing: TurnTiming::default(),
            })),
        })));
        let after_turn = render_width(&mut pane, &config, 100);
        assert!(
            after_turn.contains("[█████░░░░░] 225.0K/450.0K (50.0%)"),
            "{after_turn:?}"
        );

        let narrow = render_width(&mut pane, &config, 28);
        assert!(narrow.contains("225.0K/450.0K (50.0%)"), "{narrow:?}");
        assert!(!narrow.contains('█'), "{narrow:?}");

        pane.event(TaskTerminalEvent::Agent(Box::new(Envelope {
            run_id: 1,
            subagent: None,
            event: AgentEvent::CompactionDone {
                context_size_before: TURN_SIZE,
                context_size_after: COMPACTED_SIZE,
                context_window: SERVED_WINDOW,
                summary: "summary".into(),
                duration_ms: 100,
                has_open_scope: false,
                plugin: None,
            },
        })));
        let after_compact = render_width(&mut pane, &config, 100);
        assert!(
            after_compact.contains("45.0K/1.0M (4.5%)"),
            "{after_compact:?}"
        );
    }
}
