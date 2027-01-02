use std::collections::VecDeque;
use std::io::{Cursor, IsTerminal, stdout};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use base64::{Engine, engine::general_purpose::STANDARD};
use color_eyre::eyre::{OptionExt, Result, ensure, eyre};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use maki_config::{MermaidTheme, in_herdr_terminal};
use maki_highlight::pool::{Job, job_thread};
use maki_providers::ImageSource;
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::widgets::Widget;
use ratatui_image::{
    FontSize, Resize,
    picker::{Picker, ProtocolType},
    protocol::{Protocol, kitty::Kitty},
    sliced::{SignedPosition, SlicedImage, SlicedProtocol},
};
use sha2::{Digest, Sha256};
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
const KITTY_COMPRESSION_QUERY: &[u8] =
    b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24,o=z;eJxjYGAAAAADAAE=\x1b\\";
const KITTY_COMPRESSION_OK: &[u8] = b"\x1b_Gi=32;OK\x1b\\";
const MAX_CELL_PIXELS: u16 = 512;
const DECODE_THREAD: &str = "inline-image";
const MAX_CACHED_DIAGRAMS: usize = 32;
const DIAGRAM_CACHE_BYTES: usize = 64 * 1024 * 1024;
const KITTY_BYTES_PER_PIXEL: usize = 6;
const KITTY_CHUNK_BYTES: usize = 4096;
const KITTY_PLACEHOLDER: char = '\u{10eeee}';
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CELL_SIZE: Mutex<Option<Size>> = Mutex::new(None);
static KITTY_MODE: OnceLock<KittyMode> = OnceLock::new();

#[derive(Debug, PartialEq, Eq)]
enum KittyMode {
    Plain,
    Compressed,
    Herdr,
}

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

fn probe_images(
    cell: Option<Size>,
    probe_kitty: bool,
    herdr: bool,
    query: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
) -> (Size, KittyMode) {
    let mut request = Vec::new();
    if cell.is_none() {
        request.extend_from_slice(CELL_QUERY);
    }
    if probe_kitty && !herdr {
        request.extend_from_slice(KITTY_COMPRESSION_QUERY);
    }
    let reply = if request.is_empty() {
        Vec::new()
    } else {
        query(&request).unwrap_or_default()
    };
    let cell = cell
        .or_else(|| parse_cell_reply(&reply))
        .unwrap_or(FALLBACK_CELL);
    let mode = if probe_kitty && herdr {
        KittyMode::Herdr
    } else if probe_kitty && tty_probe::find(&reply, KITTY_COMPRESSION_OK).is_some() {
        KittyMode::Compressed
    } else {
        KittyMode::Plain
    };
    (cell, mode)
}

pub(crate) fn init(inline_images: bool) {
    let cell = if inline_images
        && stdout().is_terminal()
        && let Some(protocol) = terminal::caps().image_protocol
    {
        let (cell, mode) = probe_images(
            window_cell(),
            protocol == ProtocolType::Kitty && KITTY_MODE.get().is_none(),
            terminal::caps().is_herdr() || in_herdr_terminal(),
            tty_probe::query,
        );
        KITTY_MODE.get_or_init(|| mode);
        Some(cell)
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

thread_local! {
    static DIAGRAMS: Arc<DiagramCache> = Arc::default();
}

#[derive(PartialEq, Eq)]
struct DiagramKey {
    digest: [u8; 32],
    theme: Option<MermaidTheme>,
    bounds: Size,
    cell: Size,
    protocol: ProtocolType,
    generation: u64,
}

impl DiagramKey {
    fn new(source: &PreviewSource, picker: &Picker, bounds: Size) -> Option<Self> {
        let (source, theme) = match source {
            PreviewSource::Svg(source) => (source, None),
            PreviewSource::Mermaid { source, theme } => (source, Some(*theme)),
            PreviewSource::Raster(_) => return None,
        };
        let font = picker.font_size();
        Some(Self {
            digest: Sha256::digest(source.as_bytes()).into(),
            theme,
            bounds,
            cell: Size::new(font.width, font.height),
            protocol: picker.protocol_type(),
            generation: generation(),
        })
    }

    fn encoded_bytes(&self, image: &EncodedImage) -> Option<usize> {
        if let Some(upload) = &image.herdr {
            return upload.data.len().checked_mul(2);
        }
        let protocol = &image.protocol;
        match protocol {
            SlicedProtocol::Kitty(_) => {
                let size = protocol.size();
                let width = usize::from(size.width) * usize::from(self.cell.width);
                let height = usize::from(size.height) * usize::from(self.cell.height);
                width
                    .checked_mul(height)?
                    .checked_mul(KITTY_BYTES_PER_PIXEL)?
                    .checked_add(KITTY_CHUNK_BYTES)
            }
            SlicedProtocol::Sliced(rows) => {
                let mut bytes = rows.capacity() * size_of::<Protocol>();
                for row in rows {
                    let Protocol::ITerm2(slice) = row else {
                        return None;
                    };
                    bytes += slice.data.capacity();
                }
                Some(bytes)
            }
            _ => None,
        }
    }
}

pub(crate) struct EncodedImage {
    pub protocol: SlicedProtocol,
    herdr: Option<HerdrUpload>,
}

struct HerdrUpload {
    data: Box<str>,
    next_frame: AtomicUsize,
}

impl EncodedImage {
    pub fn size(&self) -> Size {
        self.protocol.size()
    }

    pub fn upload(&self, frame: usize) -> Option<&str> {
        let upload = self.herdr.as_ref()?;
        let expected = upload
            .next_frame
            .swap(frame.wrapping_add(1), Ordering::Relaxed);
        (expected == 0 || frame > expected).then_some(&upload.data)
    }

    pub(crate) fn compressed_kitty(image: DynamicImage, size: Size, replay: bool) -> Result<Self> {
        let id = getrandom::u32()
            .map_err(|err| eyre!("Kitty image ID: {err}"))?
            .max(1);
        let protocol = SlicedProtocol::Kitty(Kitty::new(image, size, id, false, true)?);
        if !replay {
            return Ok(Self {
                protocol,
                herdr: None,
            });
        }
        let area = Rect::new(0, 0, 1, 1);
        let mut buffer = Buffer::empty(area);
        SlicedImage::new(&protocol, SignedPosition::from((0, 0))).render(area, &mut buffer);
        let (data, _) = buffer[(0, 0)]
            .symbol()
            .split_once(KITTY_PLACEHOLDER)
            .ok_or_eyre("Kitty upload missing its placeholder")?;
        Ok(Self {
            protocol,
            herdr: Some(HerdrUpload {
                data: data.into(),
                next_frame: AtomicUsize::new(0),
            }),
        })
    }
}

struct CachedDiagram {
    key: DiagramKey,
    protocol: Arc<EncodedImage>,
    bytes: usize,
}

#[derive(Default)]
struct DiagramCache(Mutex<VecDeque<CachedDiagram>>);

impl DiagramCache {
    fn get(&self, key: &DiagramKey) -> Option<Arc<EncodedImage>> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let index = entries.iter().position(|entry| entry.key == *key)?;
        let entry = entries.remove(index)?;
        let protocol = Arc::clone(&entry.protocol);
        entries.push_front(entry);
        Some(protocol)
    }

    fn get_or_render(
        &self,
        key: DiagramKey,
        render: impl FnOnce() -> Result<Arc<EncodedImage>>,
    ) -> Result<Arc<EncodedImage>> {
        if let Some(protocol) = self.get(&key) {
            return Ok(protocol);
        }
        let protocol = render()?;
        if let Some(bytes) = key.encoded_bytes(&protocol) {
            self.insert(CachedDiagram {
                key,
                protocol: Arc::clone(&protocol),
                bytes,
            });
        }
        Ok(protocol)
    }

    fn insert(&self, entry: CachedDiagram) {
        let mut used = entry.bytes;
        if used > DIAGRAM_CACHE_BYTES {
            return;
        }
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let keep = entries
            .iter()
            .take(MAX_CACHED_DIAGRAMS - 1)
            .take_while(|older| {
                used += older.bytes;
                used <= DIAGRAM_CACHE_BYTES
            })
            .count();
        entries.truncate(keep);
        entries.push_front(entry);
    }
}

enum ImageState {
    Idle {
        height: u16,
    },
    Pending {
        bounds: Size,
        height: u16,
        result: Receiver<Result<Arc<EncodedImage>>>,
    },
    Ready {
        bounds: Size,
        protocol: Arc<EncodedImage>,
    },
    Failed {
        bounds: Size,
        reason: String,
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
        let protocol = encode(&source, picker, bounds, false)?;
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
        self.failure_reason().is_some()
    }

    pub fn failure_reason(&self) -> Option<&str> {
        match &self.state {
            ImageState::Failed { reason, .. } => Some(reason),
            _ => None,
        }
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
            self.prepare_with(picker, bounds, false);
        }
    }

    pub fn prepare_preview(&mut self, picker: &Picker, bounds: Size) {
        self.prepare_with(picker, bounds, true);
    }

    fn prepare_with(&mut self, picker: &Picker, bounds: Size, preview: bool) {
        if bounds.width == 0 || bounds.height == 0 {
            return;
        }
        match &self.state {
            ImageState::Pending { .. } => return,
            ImageState::Ready {
                bounds: encoded, ..
            }
            | ImageState::Failed {
                bounds: encoded, ..
            } if *encoded == bounds => {
                return;
            }
            _ => {}
        }
        let cache = DiagramKey::new(&self.source, picker, bounds)
            .map(|key| (DIAGRAMS.with(Arc::clone), key));
        let cached = cache.as_ref().and_then(|(cache, key)| cache.get(key));
        let height = self.height();
        if let Some(protocol) = &cached
            && (preview || height == protocol.size().height.saturating_add(IMAGE_TOP_PADDING))
        {
            self.state = ImageState::Ready {
                bounds,
                protocol: Arc::clone(protocol),
            };
            return;
        }
        let (tx, result) = oneshot::channel();
        self.state = ImageState::Pending {
            bounds,
            height,
            result,
        };
        if let Some(protocol) = cached {
            let _ = tx.send(Ok(protocol));
            return;
        }
        let source = self.source.clone();
        let picker = picker.clone();
        let _ = DECODE_JOBS.send(Box::new(move || {
            if !tx.is_closed() {
                let render = || encode(&source, &picker, bounds, preview);
                let encoded = match cache {
                    Some((cache, key)) => cache.get_or_render(key, render),
                    None => render(),
                };
                let _ = tx.send(encoded);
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
                self.state = ImageState::Failed {
                    bounds: *bounds,
                    reason: "Image worker stopped".into(),
                };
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
                ImageState::Failed {
                    bounds: *bounds,
                    reason: error.to_string(),
                }
            }
        };
        Dirty::YES
    }

    pub fn protocol(&self, bounds: Size) -> Option<&EncodedImage> {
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
    preview: bool,
) -> Result<Arc<EncodedImage>> {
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
    let raster = matches!(source, PreviewSource::Raster(_));
    let scale = preview || !raster;
    let resize = if scale {
        Resize::Scale(None)
    } else {
        Resize::default()
    };
    let mut size = resize.size_for(&image, font, size);
    if scale {
        let cell_pixels = u32::from(font.width) * u32::from(font.height);
        let (cols, rows) = fit_area(
            size.width.into(),
            size.height.into(),
            MAX_IMAGE_PIXELS as u32 / cell_pixels,
        );
        size = Size::new(cols as u16, rows as u16);
    }
    if picker.protocol_type() == ProtocolType::Kitty
        && let Some(mode @ (KittyMode::Compressed | KittyMode::Herdr)) = KITTY_MODE.get()
    {
        let image = resize.resize(&image, font, size, None);
        return Ok(Arc::new(EncodedImage::compressed_kitty(
            image,
            size,
            *mode == KittyMode::Herdr,
        )?));
    }
    let image = if (preview && raster) || picker.protocol_type() == ProtocolType::Iterm2 {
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
    Ok(Arc::new(EncodedImage {
        protocol,
        herdr: None,
    }))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::ptr;
    use std::sync::Arc;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use color_eyre::eyre::Result;
    use image::{DynamicImage, ImageFormat};
    use maki_providers::{IMAGE_PLACEHOLDER, ImageMediaType, ImageSource};
    use ratatui::layout::Size;
    use ratatui_image::{
        FontSize,
        picker::{Picker, ProtocolType},
        sliced::SlicedProtocol,
    };
    use test_case::test_case;
    use tokio::sync::oneshot;

    use super::{
        CELL_QUERY, CachedDiagram, DIAGRAM_CACHE_BYTES, DiagramCache, DiagramKey, EncodedImage,
        ImageState, InlineImage, KITTY_COMPRESSION_QUERY, KittyMode, MAX_CACHED_DIAGRAMS,
        MermaidTheme, encode, finish_decodes, inline_bounds, parse_cell_reply, probe_images,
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

    #[test_case(b"\x1b_Gi=32;OK\x1b\\", KittyMode::Compressed; "compression_accepted")]
    #[test_case(b"\x1b_Gi=32;EINVAL:bad\x1b\\", KittyMode::Plain; "compression_rejected")]
    #[test_case(b"\x1b_Gi=31;OK\x1b\\", KittyMode::Plain; "unrelated_reply")]
    #[test_case(b"", KittyMode::Plain; "compression_unanswered")]
    fn kitty_compression_probe(reply: &[u8], expected: KittyMode) {
        let result = probe_images(None, true, false, |request| {
            assert_eq!(request, [CELL_QUERY, KITTY_COMPRESSION_QUERY].concat());
            Some([b"\x1b[6;32;14t", reply, b"\x1b[?62c"].concat())
        });
        assert_eq!(result, (Size::new(14, 32), expected));
    }

    #[test_case(true, true, KittyMode::Herdr; "herdr_compresses_and_replays")]
    #[test_case(false, false, KittyMode::Plain; "skip_kitty_probe")]
    fn no_kitty_probe(probe_kitty: bool, herdr: bool, expected: KittyMode) {
        let cell = Size::new(10, 18);
        let result = probe_images(Some(cell), probe_kitty, herdr, |_| unreachable!());
        assert_eq!(result, (cell, expected));
    }

    #[test_case(MAX_CACHED_DIAGRAMS, 1; "count_limit")]
    #[test_case(2, DIAGRAM_CACHE_BYTES / 2; "byte_limit")]
    fn diagram_cache_evicts_least_recently_used(limit: usize, bytes: usize) {
        let cache = DiagramCache::default();
        let source = InlineImage::svg("diagram");
        let picker = Picker::halfblocks();
        let key = |width| DiagramKey::new(source.source(), &picker, inline_bounds(width)).unwrap();
        let insert = |width, bytes| {
            cache.insert(CachedDiagram {
                key: key(width),
                protocol: Arc::new(EncodedImage {
                    protocol: SlicedProtocol::Sliced(Vec::new()),
                    herdr: None,
                }),
                bytes,
            })
        };
        for width in 1..=limit as u16 {
            insert(width, bytes);
        }
        assert!(cache.get(&key(1)).is_some());
        insert(limit as u16 + 1, bytes);
        insert(limit as u16 + 2, DIAGRAM_CACHE_BYTES + 1);
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&key(1)).is_some());
        assert!(cache.get(&key(limit as u16 + 1)).is_some());
    }

    #[test]
    fn cached_mermaid_keeps_theme_and_inline_layout() {
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(4, 8));
        picker.set_protocol_type(ProtocolType::Kitty);
        let bounds = inline_bounds(80);
        let mut first = InlineImage::mermaid(MERMAID_SOURCE, MermaidTheme::Dark);
        first.prepare(&picker, bounds);
        finish_decodes();
        assert_eq!(first.poll(), Dirty::YES);
        let mut repeated = InlineImage::mermaid(MERMAID_SOURCE, MermaidTheme::Dark);
        repeated.prepare(&picker, bounds);
        assert_eq!(repeated.height(), 0);
        assert_eq!(repeated.poll(), Dirty::YES);
        assert_eq!(repeated.height(), first.height());
        first.release();
        first.prepare(&picker, bounds);
        let original = first.protocol(bounds).unwrap();
        assert!(ptr::eq(original, repeated.protocol(bounds).unwrap()));
        let mut preview = InlineImage::preview(first.source().clone());
        preview.prepare_preview(&picker, bounds);
        assert!(ptr::eq(original, preview.protocol(bounds).unwrap()));
        let mut changed = InlineImage::mermaid(MERMAID_SOURCE, MermaidTheme::Forest);
        changed.prepare(&picker, bounds);
        finish_decodes();
        assert_eq!(changed.poll(), Dirty::YES);
        assert!(!ptr::eq(original, changed.protocol(bounds).unwrap()));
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
            tx.send(encode(&image.source, &picker, bounds, false))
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
