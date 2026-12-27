use std::io::{Cursor, IsTerminal, stdout};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base64::{Engine, engine::general_purpose::STANDARD};
use color_eyre::eyre::{Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use maki_config::MermaidTheme;
use maki_highlight::pool::{Job, job_thread};
use maki_providers::ImageSource;
use ratatui::layout::Size;
use ratatui_image::{
    FontSize, Resize,
    picker::{Picker, ProtocolType},
    protocol::Protocol,
    sliced::SlicedProtocol,
};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::oneshot::{self, Receiver};

use crate::image::{MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS, fit_area};
use crate::repaint::Dirty;
use crate::{svg, terminal, tty_probe};

pub(crate) const IMAGE_TOP_PADDING: u16 = 1;
const MAX_IMAGE_ROWS: u16 = 20;
const FALLBACK_CELL: Size = Size::new(10, 20);
const CELL_QUERY: &[u8] = b"\x1b[16t";
const CELL_REPLY: &[u8] = b"\x1b[6;";
const MAX_CELL_PIXELS: u16 = 512;
const DECODE_THREAD: &str = "inline-image";
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CELL_SIZE: Mutex<Option<Size>> = Mutex::new(None);

/// Decoding gets a thread of its own rather than the highlight one: that one
/// is single threaded to bound syntect's regex cache, and a multi-megabyte
/// decode queued ahead of the transcript's highlight jobs stalls the whole UI.
static DECODE_JOBS: LazyLock<Sender<Job>> = LazyLock::new(|| job_thread(DECODE_THREAD));

#[cfg(test)]
pub(crate) fn finish_decodes() {
    let (tx, rx) = oneshot::channel();
    DECODE_JOBS
        .send(Box::new(move || {
            let _ = tx.send(());
        }))
        .unwrap();
    rx.blocking_recv().unwrap();
}

fn cell_size(width: u16, height: u16) -> Option<Size> {
    (width.min(height) > 0 && width.max(height) <= MAX_CELL_PIXELS)
        .then_some(Size::new(width, height))
}

fn window_cell() -> Option<Size> {
    let size = crossterm::terminal::window_size().ok()?;
    cell_size(
        size.width.checked_div(size.columns)?,
        size.height.checked_div(size.rows)?,
    )
}

fn parse_cell_reply(buf: &[u8]) -> Option<Size> {
    let start = tty_probe::find(buf, CELL_REPLY)? + CELL_REPLY.len();
    let end = tty_probe::find(&buf[start..], b"t")?;
    let (height, width) = str::from_utf8(&buf[start..start + end])
        .ok()?
        .split_once(';')?;
    cell_size(width.parse().ok()?, height.parse().ok()?)
}

pub(crate) fn init(inline_images: bool) {
    let cell =
        if inline_images && stdout().is_terminal() && terminal::caps().image_protocol.is_some() {
            Some(
                window_cell()
                    .or_else(|| tty_probe::query(CELL_QUERY).and_then(|buf| parse_cell_reply(&buf)))
                    .unwrap_or(FALLBACK_CELL),
            )
        } else {
            None
        };
    *CELL_SIZE.lock().unwrap_or_else(PoisonError::into_inner) = cell;
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn resize() {
    let mut cell = CELL_SIZE.lock().unwrap_or_else(PoisonError::into_inner);
    if cell.is_some()
        && let Some(size) = window_cell()
        && *cell != Some(size)
    {
        *cell = Some(size);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn resume() {
    resize();
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    CELL_SIZE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub(crate) fn picker(inline_images: bool) -> Option<Picker> {
    if !inline_images {
        return None;
    }
    let cell = (*CELL_SIZE.lock().unwrap_or_else(PoisonError::into_inner))?;
    let protocol = terminal::caps().image_protocol?;
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(FontSize::new(cell.width, cell.height));
    picker.set_protocol_type(protocol);
    Some(picker)
}

enum ImageState {
    Idle {
        height: u16,
    },
    Pending {
        bounds: Size,
        height: u16,
        result: Receiver<Result<SlicedProtocol>>,
    },
    Ready {
        bounds: Size,
        protocol: SlicedProtocol,
    },
    Failed {
        bounds: Size,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewSource {
    Raster(ImageSource),
    Svg(Arc<str>),
    Mermaid {
        source: Arc<str>,
        theme: MermaidTheme,
    },
}

pub(crate) struct InlineImage {
    source: PreviewSource,
    state: ImageState,
    /// The line a terminal without graphics gets instead of the pixels, or
    /// `None` where the text around the image already names it. Both the row
    /// count and the row itself read this, so layout and paint cannot disagree.
    fallback: Option<&'static str>,
}

impl InlineImage {
    pub fn new(source: ImageSource, fallback: Option<&'static str>) -> Self {
        Self {
            source: PreviewSource::Raster(source),
            state: ImageState::Idle { height: 0 },
            fallback,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_prepared(source: ImageSource, picker: &Picker, width: u16) -> Result<Self> {
        let source = PreviewSource::Raster(source);
        let bounds = inline_bounds(width);
        let protocol = encode(&source, picker, bounds, Resize::default())?;
        Ok(Self {
            source,
            state: ImageState::Ready { bounds, protocol },
            fallback: None,
        })
    }

    pub fn preview(source: PreviewSource) -> Self {
        Self {
            source,
            state: ImageState::Idle { height: 0 },
            fallback: None,
        }
    }

    pub fn source(&self) -> &PreviewSource {
        &self.source
    }

    pub fn svg(code: &str) -> Self {
        Self::preview(PreviewSource::Svg(Arc::from(code)))
    }

    pub fn matches_svg(&self, code: &str) -> bool {
        matches!(&self.source, PreviewSource::Svg(source) if source.as_ref() == code)
    }

    pub fn mermaid(code: &str, theme: MermaidTheme) -> Self {
        Self::preview(PreviewSource::Mermaid {
            source: Arc::from(code),
            theme,
        })
    }

    pub fn matches_mermaid(&self, code: &str, theme: MermaidTheme) -> bool {
        matches!(&self.source, PreviewSource::Mermaid { source, theme: t } if source.as_ref() == code && *t == theme)
    }

    pub fn matches_raster(&self, source: &ImageSource) -> bool {
        matches!(&self.source, PreviewSource::Raster(old) if Arc::ptr_eq(&old.data, &source.data))
    }

    pub fn pending(&self) -> bool {
        matches!(self.state, ImageState::Pending { .. })
    }

    pub fn failed(&self) -> bool {
        matches!(self.state, ImageState::Failed { .. })
    }

    pub fn fallback(&self) -> Option<&'static str> {
        self.fallback
    }

    pub fn height(&self) -> u16 {
        let rows = match &self.state {
            ImageState::Ready { protocol, .. } => {
                protocol.size().height.saturating_add(IMAGE_TOP_PADDING)
            }
            ImageState::Pending { height, .. } | ImageState::Idle { height } => *height,
            ImageState::Failed { .. } => 0,
        };
        rows.max(u16::from(self.fallback.is_some()))
    }

    pub fn release(&mut self) {
        if !self.failed() {
            self.state = ImageState::Idle {
                height: self.height(),
            };
        }
    }

    pub fn prepare(&mut self, picker: &Picker, bounds: Size) {
        if !self.failed() {
            self.prepare_with(picker, bounds, Resize::default());
        }
    }

    pub fn prepare_preview(&mut self, picker: &Picker, bounds: Size) {
        self.prepare_with(picker, bounds, Resize::Scale(None));
    }

    fn prepare_with(&mut self, picker: &Picker, bounds: Size, resize: Resize) {
        if bounds.width == 0 || bounds.height == 0 {
            return;
        }
        match &self.state {
            ImageState::Pending { .. } => return,
            ImageState::Ready {
                bounds: encoded, ..
            }
            | ImageState::Failed { bounds: encoded }
                if *encoded == bounds =>
            {
                return;
            }
            _ => {}
        }
        let (tx, result) = oneshot::channel();
        let source = self.source.clone();
        let picker = picker.clone();
        self.state = ImageState::Pending {
            bounds,
            height: self.height(),
            result,
        };
        let _ = DECODE_JOBS.send(Box::new(move || {
            if !tx.is_closed() {
                let _ = tx.send(encode(&source, &picker, bounds, resize));
            }
        }));
    }

    pub fn poll(&mut self) -> Dirty {
        let ImageState::Pending { bounds, result, .. } = &mut self.state else {
            return Dirty::NO;
        };
        let result = match result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Closed) => {
                self.state = ImageState::Failed { bounds: *bounds };
                return Dirty::YES;
            }
        };
        self.state = match result {
            Ok(protocol) => ImageState::Ready {
                bounds: *bounds,
                protocol,
            },
            Err(error) => {
                tracing::warn!(%error, "inline image unavailable");
                ImageState::Failed { bounds: *bounds }
            }
        };
        Dirty::YES
    }

    pub fn protocol(&self, bounds: Size) -> Option<&SlicedProtocol> {
        match &self.state {
            ImageState::Ready {
                bounds: encoded,
                protocol,
            } if *encoded == bounds => Some(protocol),
            _ => None,
        }
    }
}

fn decode_raster(source: &ImageSource) -> Result<DynamicImage> {
    ensure!(
        source.data.len() <= MAX_IMAGE_BYTES.div_ceil(3) * 4,
        "Image exceeds 20MB limit"
    );
    let bytes = STANDARD.decode(source.data.as_ref())?;
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some((MAX_IMAGE_PIXELS * 4) as u64);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(
        u64::from(w) * u64::from(h) <= MAX_IMAGE_PIXELS as u64,
        "Image exceeds pixel limit"
    );
    Ok(DynamicImage::from_decoder(decoder)?)
}

pub(crate) fn inline_bounds(width: u16) -> Size {
    Size::new(width, MAX_IMAGE_ROWS)
}

fn encode(
    source: &PreviewSource,
    picker: &Picker,
    bounds: Size,
    resize: Resize,
) -> Result<SlicedProtocol> {
    let font = picker.font_size();
    let size = Size::new(
        bounds.width.min(u16::MAX / font.width),
        bounds.height.min(u16::MAX / font.height),
    );
    let image = match source {
        PreviewSource::Raster(source) => decode_raster(source)?,
        PreviewSource::Svg(source) => svg::rasterize(
            source,
            u32::from(size.width * font.width),
            u32::from(size.height * font.height),
        )?,
        PreviewSource::Mermaid { source, theme } => {
            let rendered = svg::render_mermaid(source, *theme)?;
            svg::rasterize(
                &rendered,
                u32::from(size.width * font.width),
                u32::from(size.height * font.height),
            )?
        }
    };
    let mut size = resize.size_for(&image, font, size);
    let preview = matches!(resize, Resize::Scale(_));
    if preview {
        let cell_pixels = u32::from(font.width) * u32::from(font.height);
        let (cols, rows) = fit_area(
            size.width.into(),
            size.height.into(),
            MAX_IMAGE_PIXELS as u32 / cell_pixels,
        );
        size = Size::new(cols as u16, rows as u16);
    }
    let upscale = preview && matches!(source, PreviewSource::Raster(_));
    let image = if upscale || picker.protocol_type() == ProtocolType::Iterm2 {
        resize.resize(&image, font, size, None)
    } else {
        image
    };
    let mut protocol = SlicedProtocol::new(picker, image, Some(size))?;
    if let SlicedProtocol::Sliced(rows) = &mut protocol {
        for row in rows {
            if let Protocol::ITerm2(slice) = row
                && let Some(start) = slice.data.find(";width=")
                && let Some(end) = slice.data[start..].find(";doNotMoveCursor=")
            {
                slice.data.replace_range(
                    start..start + end,
                    &format!(";width={};height=1;preserveAspectRatio=0", slice.size.width),
                );
            }
        }
    }
    Ok(protocol)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use color_eyre::eyre::Result;
    use image::{DynamicImage, ImageFormat};
    use maki_providers::{IMAGE_PLACEHOLDER, ImageMediaType, ImageSource};
    use ratatui::layout::Size;
    use ratatui_image::{
        FontSize, Resize,
        picker::{Picker, ProtocolType},
    };
    use test_case::test_case;
    use tokio::sync::oneshot;

    use super::{
        ImageState, InlineImage, MermaidTheme, encode, finish_decodes, inline_bounds,
        parse_cell_reply,
    };
    use crate::repaint::Dirty;

    const MERMAID_SOURCE: &str = "graph TD\nA-->B";

    #[test]
    fn mermaid_match_requires_source_and_theme() {
        let image = InlineImage::mermaid(MERMAID_SOURCE, MermaidTheme::Dark);
        assert!(image.matches_mermaid(MERMAID_SOURCE, MermaidTheme::Dark));
        assert!(!image.matches_mermaid(MERMAID_SOURCE, MermaidTheme::Default));
        assert!(!image.matches_mermaid("graph TD\nA-->C", MermaidTheme::Dark));
        assert!(!image.matches_svg(MERMAID_SOURCE));
    }

    const EXPECTED_IDLE: &str = "nothing to encode with, so the image must stay idle";
    const EXPECTED_PENDING: &str = "image should be pending after prepare";
    const HEIGHT_KEPT: &str = "a released image keeps its height so the scroll does not jump";
    const MALFORMED_IMAGE: &[u8] = b"not an image";
    const IMAGE_WIDTH: u16 = 4;
    const IMAGE_HEIGHT: u16 = 6;

    #[test_case(b"\x1b[6;32;14t\x1b[?62c" => Some(Size::new(14, 32)); "height_before_width")]
    #[test_case(b"\x1b[?62c" => None; "unsupported")]
    #[test_case(b"\x1b[6;0;14t" => None; "missing_pixels")]
    #[test_case(b"\x1b[6;32;14" => None; "partial")]
    #[test_case(b"\x1b[6;65535;65535t" => None; "invalid_dimensions")]
    fn terminal_cell_size(reply: &[u8]) -> Option<Size> {
        parse_cell_reply(reply)
    }

    #[test]
    fn failed_preview_retries_only_after_resize() {
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(1, 1));
        picker.set_protocol_type(ProtocolType::Kitty);
        let mut image = InlineImage::mermaid(MERMAID_SOURCE, MermaidTheme::Default);
        let bounds = Size::new(80, 40);
        let (tx, result) = oneshot::channel();
        image.state = ImageState::Pending {
            bounds,
            height: 0,
            result,
        };
        drop(tx);
        assert_eq!(image.poll(), Dirty::YES);
        image.prepare_preview(&picker, bounds);
        assert!(image.failed());
        let smaller = Size::new(40, 20);
        image.prepare_preview(&picker, smaller);
        assert!(image.pending());
        finish_decodes();
        assert_eq!(image.poll(), Dirty::YES);
        assert!(image.protocol(smaller).is_some());
    }

    #[test_case(false; "valid_png")]
    #[test_case(true; "malformed_image")]
    fn decode_result_drives_the_state_machine(malformed: bool) -> Result<()> {
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(IMAGE_WIDTH.into(), IMAGE_HEIGHT.into())
            .write_to(&mut png, ImageFormat::Png)?;
        let source = ImageSource::new(
            ImageMediaType::Png,
            STANDARD
                .encode(if malformed {
                    MALFORMED_IMAGE
                } else {
                    png.get_ref()
                })
                .into(),
        );
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(1, 1));
        picker.set_protocol_type(ProtocolType::Halfblocks);
        let mut image = InlineImage::new(source, Some(IMAGE_PLACEHOLDER));
        let bounds = inline_bounds(IMAGE_WIDTH);
        image.prepare(&picker, inline_bounds(0));
        assert!(
            matches!(image.state, ImageState::Idle { .. }),
            "{EXPECTED_IDLE}"
        );
        assert_eq!(image.height(), 1);
        image.prepare(&picker, bounds);
        assert!(
            matches!(image.state, ImageState::Pending { .. }),
            "{EXPECTED_PENDING}"
        );

        // Encode here and hand the answer over instead of waiting on the real
        // decode thread, which is how this test would start failing at 3am on a
        // loaded machine.
        let (tx, result) = oneshot::channel();
        assert!(
            tx.send(encode(&image.source, &picker, bounds, Resize::default()))
                .is_ok()
        );
        image.state = ImageState::Pending {
            bounds,
            height: 1,
            result,
        };
        assert_eq!(image.poll(), Dirty::YES);
        assert_eq!(image.poll(), Dirty::NO);
        if malformed {
            assert!(image.failed());
            image.prepare(&picker, inline_bounds(IMAGE_WIDTH + 1));
            assert!(image.failed());
            assert_eq!(image.height(), 1);
            assert!(image.protocol(bounds).is_none());
            return Ok(());
        }
        assert_eq!(image.height(), IMAGE_HEIGHT + 1);
        assert_eq!(
            image.protocol(bounds).map(|protocol| protocol.size()),
            Some(Size::new(IMAGE_WIDTH, IMAGE_HEIGHT))
        );
        image.release();
        assert_eq!(image.height(), IMAGE_HEIGHT + 1, "{HEIGHT_KEPT}");
        assert!(image.protocol(bounds).is_none());
        image.prepare(&picker, bounds);
        assert!(
            matches!(image.state, ImageState::Pending { .. }),
            "{EXPECTED_PENDING}"
        );
        Ok(())
    }
}
