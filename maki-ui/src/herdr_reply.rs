use std::path::Path;
use std::time::{Duration, Instant};
#[cfg(unix)]
use std::{fs::Permissions, io, os::unix::fs::PermissionsExt};

use color_eyre::{Report, Result, eyre::OptionExt};
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use futures::{FutureExt, StreamExt};
use maki_agent::{ImageSource, herdr::Core};
use maki_config::{StorageConfig, UiConfig};
use maki_lua::EventHandle;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Style, Stylize},
    text::Line,
    widgets::Block,
};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tempfile::Builder;
#[cfg(not(unix))]
use tempfile::NamedTempFile;
#[cfg(unix)]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};
use tokio::{task::JoinHandle, time::sleep};

use crate::clipboard::ClipboardState;
use crate::components::{
    DisplayMessage, DisplayRole, IMAGE_PLACEHOLDER, Overlay,
    keybindings::key,
    messages::{ClickOutcome, ImagePreview, MessagesPanel},
    scrollbar::{self, Thumbs},
};
use crate::repaint::{Dirty, IDLE_POLL};
use crate::selection::{self, Selection, SelectionZone};
use crate::terminal::TerminalGuard;
use crate::{appearance, color_compat, terminal_image, theme};

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const REPLY_SOCKET: &str = "reply.sock";
const VIEW_FLAG: &str = "--herdr-reply";
const HANDOFF_LIFETIME: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
pub(crate) struct Reply {
    pub markdown: String,
    pub images: Vec<ImageSource>,
}

impl Reply {
    pub fn from_messages(messages: &[DisplayMessage]) -> Option<Self> {
        let mut markdown = String::new();
        let mut images = Vec::new();
        for msg in messages {
            if !matches!(msg.role, DisplayRole::Assistant) {
                continue;
            }
            if msg.images.is_empty() || msg.text != IMAGE_PLACEHOLDER {
                markdown.push_str(&msg.text);
            }
            images.extend_from_slice(&msg.images);
        }
        if markdown.is_empty() && images.is_empty() {
            return None;
        }
        Some(Self { markdown, images })
    }

    #[cfg(unix)]
    async fn launch(self) -> Result<()> {
        let dir = Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
            .tempdir()?;
        let path = dir.path().join(REPLY_SOCKET);
        let listener = UnixListener::bind(&path)?;
        launch_viewer(&path).await?;
        timeout(HANDOFF_LIFETIME, async {
            let (mut stream, _) = listener.accept().await?;
            stream.write_all(&serde_json::to_vec(&self)?).await
        })
        .await??;
        Ok(())
    }

    #[cfg(not(unix))]
    async fn launch(self) -> Result<()> {
        let file = NamedTempFile::new()?;
        serde_json::to_writer(file.as_file(), &self)?;
        launch_viewer(file.path()).await?;
        tokio::spawn(async move {
            sleep(HANDOFF_LIFETIME).await;
            drop(file);
        });
        Ok(())
    }
}

async fn launch_viewer(path: &Path) -> Result<()> {
    let path = path.to_str().ok_or_eyre("non-UTF-8 preview path")?;
    Core::discover()
        .launch_in_tab(vec![VIEW_FLAG.into(), path.into()])
        .await?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct ReplyLauncher(Option<JoinHandle<Result<()>>>);

impl ReplyLauncher {
    pub fn open(&mut self, reply: Reply) {
        if self.0.is_none() {
            self.0 = Some(tokio::spawn(reply.launch()));
        }
    }

    pub fn poll_error(&mut self) -> Option<String> {
        let result = self.0.as_mut()?.now_or_never()?;
        self.0 = None;
        let error = result.map_err(Report::from).and_then(|r| r).err()?;
        Some(format!("Could not open reply in Herdr: {error}"))
    }
}

struct ReplyPane {
    panel: MessagesPanel,
    preview: ImagePreview,
    selection: Option<Selection>,
    area: Rect,
    scroll_lines: i32,
}

impl ReplyPane {
    fn new(reply: Reply, config: UiConfig) -> Self {
        let scroll_lines = i32::try_from(config.mouse_scroll_lines).unwrap_or(i32::MAX);
        let mut panel = MessagesPanel::new(config, EventHandle::disconnected());
        panel.push(DisplayMessage::with_images(
            DisplayRole::Assistant,
            reply.markdown,
            reply.images,
        ));
        panel.scroll_to_top();
        Self {
            panel,
            preview: ImagePreview::default(),
            selection: None,
            area: Rect::default(),
            scroll_lines,
        }
    }

    fn view(&mut self, frame: &mut Frame) {
        self.area = frame.area();
        frame.render_widget(
            Block::default().style(Style::new().bg(theme::current().background)),
            self.area,
        );
        let (_, thumbs) = Thumbs::record(|| {
            self.panel.view(
                frame,
                self.area,
                self.selection.is_some(),
                !self.preview.is_open(),
                &[],
            );
        });
        if self.preview.is_open() {
            self.preview.view(frame);
        } else if let Some(sel) = self.selection
            && let Some(screen) = sel.to_screen(|pos| self.panel.project_row(pos))
        {
            selection::apply_highlight(frame.buffer_mut(), sel.highlight_area(), &screen, &thumbs);
        }
    }

    fn mouse(&mut self, event: MouseEvent) -> Option<String> {
        if self.preview.is_open() {
            self.preview.handle_mouse(event);
            return None;
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.panel.scroll(self.scroll_lines),
            MouseEventKind::ScrollDown => self.panel.scroll(-self.scroll_lines),
            MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::Drag(MouseButton::Left)
            | MouseEventKind::Up(MouseButton::Left) => {}
            _ => return None,
        }
        let viewport = self.panel.message_viewport(self.area);
        let row = selection::row_in_area(event.row, viewport);
        let col = selection::clamp_col(event.column, viewport);
        let pos = self.panel.doc_pos_at(row, col);
        if event.kind == MouseEventKind::Down(MouseButton::Left) {
            self.selection = None;
            if viewport.contains((event.column, event.row).into()) {
                self.selection = Some(Selection::start(pos, viewport, SelectionZone::Messages));
            } else if self
                .panel
                .is_scroll_to_bottom_hit(event.row, event.column, self.area)
            {
                self.panel.enable_auto_scroll();
            }
            return None;
        }
        let sel = self.selection.as_mut()?;
        sel.area = viewport;
        sel.update(pos);
        if event.kind == MouseEventKind::Up(MouseButton::Left) {
            let sel = self.selection.take()?;
            if !sel.is_empty() {
                return Some(self.panel.extract_selection_text(&sel, viewport));
            }
            if let ClickOutcome::PreviewImage(source) =
                self.panel.handle_click(event.row, event.column, self.area)
            {
                self.preview.open(source);
            }
        }
        None
    }
}

pub async fn view_herdr_reply(path: &Path) -> Result<()> {
    #[cfg(unix)]
    let data = timeout(HANDOFF_LIFETIME, async {
        let mut data = Vec::new();
        UnixStream::connect(path)
            .await?
            .read_to_end(&mut data)
            .await?;
        Ok::<_, io::Error>(data)
    })
    .await??;
    #[cfg(not(unix))]
    let data = tokio::fs::read(path).await?;
    let reply: Reply = serde_json::from_slice(&data)?;
    drop(data);
    let config = UiConfig {
        input_timeline: false,
        ..UiConfig::default()
    };
    let (_guard, mut terminal) =
        TerminalGuard::init_for_task(StorageConfig::default().max_log_bytes)?;
    color_compat::init();
    appearance::init(config.theme.as_ref());
    crate::highlight::refresh_syntax_theme();
    terminal_image::init(config.inline_images);
    scrollbar::set_enabled(config.scrollbar);
    let flash_duration = config.flash_duration();
    let mut flash: Option<(String, Instant)> = None;
    let mut clipboard = ClipboardState::new();
    let mut pane = ReplyPane::new(reply, config);
    let mut events = EventStream::new();
    let mut dirty = Dirty::YES;
    loop {
        dirty |= pane.panel.tick() | pane.preview.poll();
        if flash
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= flash_duration)
        {
            flash = None;
            dirty = Dirty::YES;
        }
        if dirty.take() {
            terminal.draw(|frame| {
                pane.view(frame);
                if let Some((message, _)) = &flash
                    && let Some(row) = pane.area.rows().next_back()
                {
                    frame.render_widget(
                        Line::from(message.as_str().reversed()).right_aligned(),
                        row,
                    );
                }
            })?;
        }
        let event = tokio::select! {
            event = events.next() => event.ok_or_eyre("terminal input closed")??,
            _ = sleep(IDLE_POLL) => continue,
        };
        match event {
            Event::Key(event) if event.kind != KeyEventKind::Release => {
                if pane.preview.is_open() {
                    pane.preview.handle_key(event);
                } else if key::QUIT.matches(event) {
                    break;
                } else {
                    match event.code {
                        KeyCode::Esc | KeyCode::Char('q') => break,
                        KeyCode::Up | KeyCode::Char('k') => pane.panel.scroll(1),
                        KeyCode::Down | KeyCode::Char('j') => pane.panel.scroll(-1),
                        KeyCode::PageUp => pane.panel.scroll(pane.panel.page()),
                        KeyCode::PageDown | KeyCode::Char(' ') => {
                            pane.panel.scroll(-pane.panel.page())
                        }
                        KeyCode::Home | KeyCode::Char('g') => pane.panel.scroll_to_top(),
                        KeyCode::End | KeyCode::Char('G') => pane.panel.enable_auto_scroll(),
                        _ => continue,
                    }
                    pane.selection = None;
                    flash = None;
                }
            }
            Event::Mouse(event) if event.kind != MouseEventKind::Moved => {
                flash = pane
                    .mouse(event)
                    .and_then(|text| clipboard.copy_selection(&text))
                    .map(|message| (message, Instant::now()));
            }
            Event::Resize(..) => {
                pane.selection = None;
                terminal_image::resize();
            }
            _ => continue,
        }
        dirty = Dirty::YES;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Reply, ReplyPane};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use maki_config::UiConfig;
    use ratatui::{Terminal, backend::TestBackend, style::Modifier};
    use test_case::test_case;

    const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
    const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
    const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);
    const TEXT: &str = "before **A中文Z** after";
    const SELECTED: &str = "A中文Z";

    fn pane(markdown: &str) -> (ReplyPane, Terminal<TestBackend>) {
        let reply = Reply {
            markdown: markdown.into(),
            images: Vec::new(),
        };
        let mut pane = ReplyPane::new(
            reply,
            UiConfig {
                input_timeline: false,
                mouse_scroll_lines: 2,
                ..UiConfig::default()
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 4)).unwrap();
        terminal.draw(|frame| pane.view(frame)).unwrap();
        (pane, terminal)
    }

    fn locate(terminal: &Terminal<TestBackend>, symbol: &str) -> (u16, u16) {
        let buf = terminal.backend().buffer();
        buf.pos_of(
            buf.content
                .iter()
                .position(|cell| cell.symbol() == symbol)
                .unwrap_or_else(|| panic!("missing {symbol:?} in {buf:?}")),
        )
    }

    fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test_case("A", "Z"; "forward")]
    #[test_case("Z", "A"; "backward")]
    fn drag_highlights_and_copies_rendered_text_on_release(from: &str, to: &str) {
        let (mut pane, mut terminal) = pane(TEXT);
        let start = locate(&terminal, from);
        let end = locate(&terminal, to);
        let middle = locate(&terminal, "中");
        assert_eq!(pane.mouse(mouse(DOWN, start)), None);
        assert_eq!(pane.mouse(mouse(DRAG, end)), None);
        terminal.draw(|frame| pane.view(frame)).unwrap();
        assert!(
            terminal.backend().buffer()[middle]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(pane.mouse(mouse(UP, end)).as_deref(), Some(SELECTED));
        terminal.draw(|frame| pane.view(frame)).unwrap();
        assert!(
            !terminal.backend().buffer()[middle]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(pane.mouse(mouse(UP, end)), None);
    }

    #[test]
    fn click_without_drag_does_not_copy() {
        let (mut pane, terminal) = pane(TEXT);
        let at = locate(&terminal, "A");
        pane.mouse(mouse(DOWN, at));
        assert_eq!(pane.mouse(mouse(UP, at)), None);
    }

    #[test_case("D"; "visible_text")]
    #[test_case("▼"; "bottom_button_excludes_hidden_row")]
    fn wheel_selection_keeps_offscreen_text(target: &str) {
        let (mut pane, mut terminal) = pane("```\nA\nB\nC\nD\nE\nF\n```");
        let start = locate(&terminal, "A");
        pane.mouse(mouse(DOWN, start));
        pane.mouse(mouse(MouseEventKind::ScrollDown, start));
        terminal.draw(|frame| pane.view(frame)).unwrap();
        let end = locate(&terminal, target);
        assert_eq!(pane.mouse(mouse(UP, end)).as_deref(), Some("A\nB\nC\nD"));
    }
}
