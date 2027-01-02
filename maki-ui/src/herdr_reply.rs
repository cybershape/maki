use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use std::{fs::Permissions, io, os::unix::fs::PermissionsExt};

use color_eyre::{Report, Result, eyre::OptionExt};
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use futures::{FutureExt, StreamExt};
use maki_agent::{ImageSource, herdr::Core};
use maki_config::{StorageConfig, UiConfig};
use maki_lua::EventHandle;
use ratatui::{layout::Rect, style::Style, widgets::Block};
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

use crate::components::{
    DisplayMessage, DisplayRole, IMAGE_PLACEHOLDER, Overlay,
    keybindings::key,
    messages::{ClickOutcome, ImagePreview, MessagesPanel},
    scrollbar,
};
use crate::repaint::{Dirty, IDLE_POLL};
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
    let lines = i32::try_from(config.mouse_scroll_lines).unwrap_or(i32::MAX);
    let mut panel = MessagesPanel::new(config, EventHandle::disconnected());
    panel.push(DisplayMessage::with_images(
        DisplayRole::Assistant,
        reply.markdown,
        reply.images,
    ));
    panel.scroll_to_top();
    let mut preview = ImagePreview::default();
    let mut events = EventStream::new();
    let mut area = Rect::default();
    let mut dirty = Dirty::YES;
    loop {
        dirty |= panel.tick() | preview.poll();
        if dirty.take() {
            terminal.draw(|frame| {
                area = frame.area();
                frame.render_widget(
                    Block::default().style(Style::new().bg(theme::current().background)),
                    area,
                );
                panel.view(frame, area, false, !preview.is_open(), &[]);
                if preview.is_open() {
                    preview.view(frame);
                }
            })?;
        }
        let event = tokio::select! {
            event = events.next() => event.ok_or_eyre("terminal input closed")??,
            _ = sleep(IDLE_POLL) => continue,
        };
        match event {
            Event::Key(event) if event.kind != KeyEventKind::Release => {
                if preview.is_open() {
                    preview.handle_key(event);
                } else if key::QUIT.matches(event) {
                    break;
                } else {
                    match event.code {
                        KeyCode::Esc | KeyCode::Char('q') => break,
                        KeyCode::Up | KeyCode::Char('k') => panel.scroll(1),
                        KeyCode::Down | KeyCode::Char('j') => panel.scroll(-1),
                        KeyCode::PageUp => panel.scroll(panel.page()),
                        KeyCode::PageDown | KeyCode::Char(' ') => panel.scroll(-panel.page()),
                        KeyCode::Home | KeyCode::Char('g') => panel.scroll_to_top(),
                        KeyCode::End | KeyCode::Char('G') => panel.enable_auto_scroll(),
                        _ => continue,
                    }
                }
            }
            Event::Mouse(event) if preview.is_open() => preview.handle_mouse(event),
            Event::Mouse(event) => match event.kind {
                MouseEventKind::ScrollUp => panel.scroll(lines),
                MouseEventKind::ScrollDown => panel.scroll(-lines),
                MouseEventKind::Down(MouseButton::Left) => {
                    if let ClickOutcome::PreviewImage(source) =
                        panel.handle_click(event.row, event.column, area)
                    {
                        preview.open(source);
                    }
                }
                _ => continue,
            },
            Event::Resize(..) => terminal_image::resize(),
            _ => continue,
        }
        dirty = Dirty::YES;
    }
    Ok(())
}
