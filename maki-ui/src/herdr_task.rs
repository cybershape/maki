use std::collections::VecDeque;
use std::sync::Arc;

use color_eyre::Result;
use color_eyre::eyre::OptionExt;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use maki_agent::permissions::{PermissionAnswer, TaggedAnswer};
use maki_agent::{
    AgentEvent, AgentInput, AgentMode, Delivery, Envelope, InputSource, SessionControl,
};
use maki_providers::RequestOptions;
use ratatui::layout::{Constraint, Layout};
use ratatui::widgets::{Block, Paragraph, Wrap};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use unicode_width::UnicodeWidthStr;

use crate::terminal::TerminalGuard;
use crate::text_buffer::{TextBuffer, sanitize};

const INPUT_HINT: &str = "Enter sends guidance · Esc stops the task";
const WAIT_HINT: &str = "Opening session · Esc stops the task";
const ANSWER_HINT: &str = "Enter yes or no to answer";
const TRANSCRIPT_LINES: usize = 512;

pub enum TaskTerminalEvent {
    Ready(Arc<SessionControl>, RequestOptions),
    Agent(Box<Envelope>),
}

struct Pane {
    transcript: VecDeque<String>,
    input: TextBuffer,
    session: Option<(Arc<SessionControl>, RequestOptions)>,
    asks: VecDeque<(String, UnboundedSender<String>, String)>,
}

impl Pane {
    fn append(&mut self, text: &str) {
        let text = sanitize(text);
        for (index, line) in text.split('\n').enumerate() {
            if index == 0
                && let Some(last) = self.transcript.back_mut()
            {
                last.push_str(line);
            } else {
                self.transcript.push_back(line.to_owned());
            }
        }
        while self.transcript.len() > TRANSCRIPT_LINES {
            self.transcript.pop_front();
        }
    }

    fn event(&mut self, event: TaskTerminalEvent) {
        let envelope = match event {
            TaskTerminalEvent::Agent(envelope) => *envelope,
            TaskTerminalEvent::Ready(control, opts) => {
                self.session = Some((control, opts));
                return;
            }
        };
        let answers = envelope.subagent.and_then(|agent| agent.answer_tx);
        match envelope.event {
            AgentEvent::TextDelta { text } => self.append(&text),
            AgentEvent::ToolStart(call) => {
                self.append(&format!("\n{} {}\n", call.tool, call.summary))
            }
            AgentEvent::ToolDone(call) if call.is_error => {
                self.append(&format!("\n{}\n", call.output.as_text()))
            }
            AgentEvent::PermissionRequest {
                id,
                tool,
                scopes,
                reason,
            } => {
                if let Some(tx) = answers {
                    let prompt = format!(
                        "Allow {tool} {}? {}",
                        scopes.join(", "),
                        reason.unwrap_or_default()
                    );
                    self.append(&format!("\n{prompt}\n"));
                    self.asks.push_back((id, tx, sanitize(&prompt)));
                }
            }
            AgentEvent::AuthRequired => {
                if let Some(tx) = answers {
                    let _ = tx.send(String::new());
                }
            }
            AgentEvent::Retry { message, .. } | AgentEvent::Notice { text: message } => {
                self.append(&format!("\n{message}\n"))
            }
            AgentEvent::TurnComplete(_) => self.append("\n"),
            _ => {}
        }
    }

    fn submit(&mut self) -> Result<()> {
        let text = self.input.value().trim();
        if let Some((id, tx, _)) = self.asks.front() {
            let answer = match text {
                "yes" => PermissionAnswer::AllowOnce,
                "no" => PermissionAnswer::Deny,
                _ => return Ok(()),
            };
            tx.send(TaggedAnswer::new(id, answer).encode()).ok();
            self.asks.pop_front();
        } else if let Some((control, opts)) = &self.session
            && !text.is_empty()
        {
            let mut input = AgentInput::from_defaults(
                text.to_owned(),
                AgentMode::Build,
                Vec::new(),
                Default::default(),
                InputSource::Tui,
            );
            input.thinking = opts.thinking;
            input.fast = opts.fast;
            control.send(input, Delivery::NextTurn)?;
            self.append(&format!("\nYou: {text}\n"));
        } else {
            return Ok(());
        }
        self.input.clear();
        Ok(())
    }
}

/// Drive the keyboard and permission prompts of an already running subagent.
/// Dropping this future restores the terminal when the runner returns its result.
pub async fn interact_with_task(
    title: &str,
    prompt: &str,
    mut events: UnboundedReceiver<TaskTerminalEvent>,
    max_log_bytes: u64,
) -> Result<()> {
    let (_guard, mut terminal) = TerminalGuard::init(max_log_bytes)?;
    let mut keys = EventStream::new();
    let mut pane = Pane {
        transcript: VecDeque::new(),
        input: TextBuffer::new(String::new()),
        session: None,
        asks: VecDeque::new(),
    };
    pane.append(prompt);
    pane.append("\n\n");
    let title = sanitize(title);
    loop {
        terminal.draw(|frame| {
            let [log, input] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(frame.area());
            let visible = usize::from(log.height);
            let text = pane
                .transcript
                .iter()
                .skip(pane.transcript.len().saturating_sub(visible))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            let log_block = Block::bordered().title(title.as_str());
            let area = log_block.inner(log);
            let lines = Paragraph::new(text).wrap(Wrap { trim: false });
            let scroll = lines
                .line_count(area.width)
                .saturating_sub(usize::from(area.height));
            frame.render_widget(log_block, log);
            frame.render_widget(
                lines.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)),
                area,
            );
            let hint = if let Some((_, _, question)) = pane.asks.front() {
                format!("{question} · {ANSWER_HINT}")
            } else if pane.session.is_some() {
                INPUT_HINT.into()
            } else {
                WAIT_HINT.into()
            };
            let block = Block::bordered().title(hint);
            let area = block.inner(input);
            frame.render_widget(block, input);
            if !area.is_empty() {
                let caret = &pane.input.value()[..pane.input.cursor_byte()];
                let column = caret.rsplit('\n').next().unwrap_or_default().width();
                let column = u16::try_from(column).unwrap_or(u16::MAX);
                let scroll = column.saturating_sub(area.width - 1);
                frame.render_widget(
                    Paragraph::new(pane.input.line(pane.input.y())).scroll((0, scroll)),
                    area,
                );
                frame.set_cursor_position((area.x + (column - scroll), area.y));
            }
        })?;
        tokio::select! {
            ev = events.recv() => {
                pane.event(ev.ok_or_eyre("task event stream closed")?);
                while let Ok(ev) = events.try_recv() { pane.event(ev); }
            },
            event = keys.next() => match event.ok_or_eyre("terminal input closed")?? {
                Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                    KeyCode::Enter => pane.submit()?,
                    _ => { pane.input.handle_key(key); }
                },
                Event::Paste(text) => pane.input.insert_text(&sanitize(&text)),
                _ => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use maki_agent::permissions::{PermissionAnswer, TaggedAnswer};
    use tokio::sync::mpsc::unbounded_channel;

    use super::Pane;
    use crate::app::tests::subagent_info;
    use crate::text_buffer::TextBuffer;

    #[test]
    fn permission_answers_and_guidance_reach_separate_channels() {
        const REQUEST: &str = "permission-1";
        const GUIDANCE: &str = "check the second file";
        let agent = subagent_info("task-1", "Lynx");
        let control = agent.control.clone();
        let (answer, mut replies) = unbounded_channel();
        let mut pane = Pane {
            transcript: VecDeque::new(),
            input: TextBuffer::new(GUIDANCE.into()),
            session: Some((agent.control, agent.opts.unwrap_or_default())),
            asks: VecDeque::from([(REQUEST.into(), answer, "Allow write?".into())]),
        };
        pane.submit().unwrap();
        assert!(replies.try_recv().is_err());
        assert!(control.is_empty());
        pane.input.set_value("no");
        pane.submit().unwrap();
        assert_eq!(
            replies.try_recv().unwrap(),
            TaggedAnswer::new(REQUEST, PermissionAnswer::Deny).encode()
        );
        pane.input.set_value(GUIDANCE);
        pane.submit().unwrap();
        assert_eq!(control.texts(), [GUIDANCE]);
    }
}
