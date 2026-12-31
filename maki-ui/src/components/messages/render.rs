use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::{
    Image,
    picker::Picker,
    sliced::{SignedPosition, SlicedImage, SlicedProtocol},
};

use crate::terminal_image::{
    EncodedImage, IMAGE_TOP_PADDING, InlineImage, PreviewSource, inline_bounds,
};
use crate::theme;
use crate::wrap;

use super::segment::Segment;

const FRAME_LEFT: &str = "│ ";
const FRAME_RIGHT: &str = " │";
const KITTY_PLACEMENT: &str = ",U=1,";

struct RowChrome<'a> {
    left_inset: u16,
    right_inset: u16,
    frame_cols: u16,
    gutter_cols: u16,
    marker: Option<&'a Span<'static>>,
}

pub(super) struct RenderCursor {
    skip: u16,
    y: u16,
    bottom: u16,
    viewport: Rect,
}

impl RenderCursor {
    /// `skip` is the number of rows to drop from the first segment drawn, not
    /// a document offset.
    pub fn new(skip: u16, viewport: Rect) -> Self {
        Self {
            skip,
            y: viewport.y,
            bottom: viewport.y + viewport.height,
            viewport,
        }
    }

    pub fn past_bottom(&self) -> bool {
        self.y >= self.bottom
    }

    /// `visible` is false while an overlay covers the transcript. The encoded
    /// protocol is kept either way: releasing it here would re-decode and
    /// re-transmit every image each time a permission prompt opens and closes.
    pub fn render_image(
        &mut self,
        image: &mut InlineImage,
        picker: Option<&Picker>,
        visible: bool,
        visible_images: &mut Vec<(Rect, PreviewSource)>,
        frame: &mut Frame,
    ) {
        if self.past_bottom() {
            return;
        }
        // Ask for the pixels before measuring: an image with no fallback row is
        // zero rows tall until its protocol lands, and the check below reads
        // zero rows as scrolled past, so it would never get around to asking.
        if let Some(picker) = picker.filter(|_| visible) {
            image.prepare(picker, inline_bounds(self.viewport.width));
        }
        let height = image.height();
        if self.skip >= height {
            self.skip -= height;
            return;
        }
        let Some(protocol) = image.protocol(inline_bounds(self.viewport.width)) else {
            let fallback = image.fallback().map(Line::from);
            self.render(
                fallback.as_slice(),
                height,
                Style::default(),
                RowChrome {
                    left_inset: 0,
                    right_inset: 0,
                    frame_cols: 0,
                    gutter_cols: 0,
                    marker: None,
                },
                frame,
            );
            return;
        };
        self.y += IMAGE_TOP_PADDING.saturating_sub(self.skip);
        self.skip = self.skip.saturating_sub(IMAGE_TOP_PADDING);
        if self.past_bottom() {
            return;
        }
        let visible_rows = protocol
            .size()
            .height
            .saturating_sub(self.skip)
            .min(self.bottom.saturating_sub(self.y));
        let area = Rect::new(self.viewport.x, self.y, self.viewport.width, visible_rows);
        if visible && !area.is_empty() {
            draw_protocol(frame, protocol, area, self.skip);
            let drawn = Rect {
                width: protocol.size().width.min(area.width),
                ..area
            };
            visible_images.push((drawn, image.source().clone()));
        }
        self.skip = 0;
        self.y += visible_rows;
    }

    fn render(
        &mut self,
        lines: &[Line<'static>],
        h: u16,
        base: Style,
        chrome: RowChrome<'_>,
        frame: &mut Frame,
    ) {
        if self.skip >= h {
            self.skip -= h;
            return;
        }
        if self.y >= self.bottom {
            return;
        }
        let visible_h = h
            .saturating_sub(self.skip)
            .min(self.bottom.saturating_sub(self.y));
        if chrome.frame_cols > 0 {
            let border = theme::current().horizontal_rule;
            let row_count = usize::from(visible_h);
            let left_lines = vec![Line::from(Span::styled(FRAME_LEFT, border)); row_count];
            let right_lines = vec![Line::from(Span::styled(FRAME_RIGHT, border)); row_count];
            frame.render_widget(
                Paragraph::new(left_lines),
                Rect::new(
                    self.viewport.x + chrome.left_inset,
                    self.y,
                    chrome.frame_cols,
                    visible_h,
                ),
            );
            frame.render_widget(
                Paragraph::new(right_lines),
                Rect::new(
                    self.viewport.x + self.viewport.width - chrome.right_inset - chrome.frame_cols,
                    self.y,
                    chrome.frame_cols,
                    visible_h,
                ),
            );
        }
        let left_cols = chrome.left_inset + chrome.frame_cols + chrome.gutter_cols;
        let gutter_area = Rect::new(
            self.viewport.x + chrome.left_inset + chrome.frame_cols,
            self.y,
            chrome.gutter_cols,
            visible_h,
        );
        let body_width = self.viewport.width
            - chrome.left_inset
            - chrome.right_inset
            - 2 * chrome.frame_cols
            - chrome.gutter_cols;
        let seg_area = Rect::new(self.viewport.x + left_cols, self.y, body_width, visible_h);
        if chrome.gutter_cols > 0 {
            let marker = Line::from(chrome.marker.cloned().unwrap_or_default());
            frame.render_widget(Paragraph::new(marker).style(base), gutter_area);
        }
        let p = Paragraph::new(wrap::visible_lines(lines, body_width, self.skip, visible_h))
            .style(base);
        self.skip = 0;
        frame.render_widget(p, seg_area);
        self.y += visible_h;
    }

    pub fn render_message(
        &mut self,
        seg: &mut Segment,
        style: Option<Style>,
        highlight: bool,
        picker: Option<&Picker>,
        visible_images: &mut Vec<(Rect, PreviewSource)>,
        frame: &mut Frame,
    ) {
        let (top, skip) = (self.y, self.skip);
        self.render_segment(seg, style, highlight, frame);
        let Some(picker) = picker.filter(|_| !seg.svgs.is_empty()) else {
            return;
        };
        let width = seg.body_width(self.viewport.width);
        let x = self.viewport.x + seg.left_cols(self.viewport.width);
        for svg in &mut seg.svgs {
            svg.image.prepare(picker, inline_bounds(width));
            let Some(row) = svg.row else { continue };
            let y = top.saturating_add(row.saturating_sub(skip));
            let area = Rect::new(x, y, width, self.bottom.saturating_sub(y));
            Self::new(skip.saturating_sub(row), area).render_image(
                &mut svg.image,
                None,
                true,
                visible_images,
                frame,
            );
        }
    }

    /// A scrolled `Paragraph` wraps every row above the viewport before it
    /// draws anything, so a tall segment used to cost its full height on every
    /// frame. Walking to the first visible row and drawing only what fits
    /// keeps the cost at one screen.
    pub fn render_segment(
        &mut self,
        seg: &Segment,
        style: Option<Style>,
        highlight: bool,
        frame: &mut Frame,
    ) {
        let h = seg.text_height(self.viewport.width);
        if self.skip >= h {
            self.skip -= h;
            return;
        }
        let mut base = style.unwrap_or_default();
        if seg.dim_progress {
            base = base.add_modifier(Modifier::DIM);
        }
        if highlight {
            base = base.add_modifier(Modifier::REVERSED);
        }
        let width = self.viewport.width;
        let chrome = |first: bool| RowChrome {
            left_inset: seg.left_inset(width),
            right_inset: seg.right_inset(width),
            frame_cols: seg.frame_cols(width),
            gutter_cols: seg.gutter_cols(width),
            marker: seg.gutter.as_ref().filter(|_| first),
        };
        if let Some(divider) = &seg.divider {
            self.render(divider.lines(), h, base, chrome(false), frame);
            return;
        }
        if h < u16::MAX && usize::from(h) == seg.lines().len() {
            let skip = self.skip;
            self.skip = 0;
            self.render(
                &seg.lines()[usize::from(skip)..],
                h - skip,
                base,
                chrome(skip == 0),
                frame,
            );
            return;
        }
        let mut walk = seg.rows_from(self.skip, self.viewport.width);
        while self.y < self.bottom
            && let Some((lines, rows)) = walk.next_chunk(self.bottom - self.y)
        {
            // The first chunk starts at the top of the line `skip` lands in, so
            // only the rows above `skip` inside that line are left to drop.
            // `render` zeroes `skip`, so later chunks drop nothing.
            self.skip = self.skip.saturating_sub(rows.start);
            // The gutter paints from the top of what is visible, so the marker
            // only goes in while the segment's first row is on screen.
            self.render(
                lines,
                rows.end - rows.start,
                base,
                chrome(rows.start == 0 && self.skip == 0),
                frame,
            );
        }
    }
}

pub(super) fn draw_protocol(frame: &mut Frame, image: &EncodedImage, area: Rect, skip: u16) {
    let protocol = &image.protocol;
    if let SlicedProtocol::Sliced(rows) = protocol {
        // Not `SlicedImage::new`: upstream renders `.skip(skip).take(len - drop)`
        // rows into `area`, which is `skip` rows too many when an image is
        // clipped at the top and the bottom at once, so it draws past `area`
        // into the segments below. Placing each row ourselves cannot overdraw.
        for (offset, row) in rows
            .iter()
            .skip(skip as usize)
            .take(area.height as usize)
            .enumerate()
        {
            frame.render_widget(
                Image::new(row),
                Rect::new(area.x, area.y + offset as u16, area.width, 1),
            );
        }
    } else {
        let position = SignedPosition::from((0, -(skip as i16)));
        frame.render_widget(SlicedImage::new(protocol, position), area);
        let count = frame.count();
        if let SlicedProtocol::Kitty(_) = protocol
            && let Some(cell) = frame.buffer_mut().cell_mut((area.x, area.y))
        {
            let (upload, suffix) = match image.upload(count) {
                Some(upload) => (upload, cell.symbol()),
                None => (cell.symbol(), ""),
            };
            if let Some((header, payload)) = upload.split_once(KITTY_PLACEMENT) {
                let size = protocol.size();
                cell.set_symbol(&format!(
                    "{header}{KITTY_PLACEMENT}c={},r={},{payload}{suffix}",
                    size.width, size.height
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use color_eyre::eyre::Result;
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use maki_providers::{ImageMediaType, ImageSource};
    use ratatui::{
        Terminal,
        backend::{Backend, CrosstermBackend, TestBackend},
        buffer::CellWidth,
        layout::{Rect, Size},
        text::{Line, Span},
    };
    use ratatui_image::{
        FontSize,
        picker::{Picker, ProtocolType},
    };
    use test_case::test_case;

    use super::{RenderCursor, draw_protocol};
    use crate::backend::Vs16SafeBackend;
    use crate::components::messages::segment::Segment;
    use crate::terminal_image::{EncodedImage, InlineImage};

    #[test_case(0, &["maki> 我", "会新增文", "件你好末"]; "first_rows")]
    #[test_case(1, &["会新增文", "件你好末", "尾"]; "scrolled_rows")]
    fn chinese_rows_render_inside_the_viewport(skip: u16, expected: &[&str]) -> Result<()> {
        let viewport = Rect::new(2, 1, 8, 3);
        let segment = Segment::with_lines(vec![Line::from("maki> 我会新增文件你好末尾")], None);
        let mut terminal = Terminal::new(TestBackend::new(12, 5))?;
        terminal.draw(|frame| {
            RenderCursor::new(skip, viewport).render_segment(&segment, None, false, frame);
        })?;
        let buffer = terminal.backend().buffer();
        for (row, expected) in expected.iter().enumerate() {
            let mut actual = String::new();
            let mut x = viewport.x;
            while x < viewport.right() {
                let symbol = buffer[(x, viewport.y + row as u16)].symbol();
                actual.push_str(symbol);
                x += symbol.cell_width().max(1);
            }
            assert_eq!(actual.trim_end(), *expected);
        }
        for y in buffer.area.y..buffer.area.bottom() {
            for x in buffer.area.x..buffer.area.right() {
                if !viewport.contains((x, y).into()) {
                    assert_eq!(buffer[(x, y)].symbol(), " ");
                }
            }
        }
        Ok(())
    }

    const VIEWPORT: Rect = Rect::new(2, 2, 4, 2);
    const IMAGE_HEIGHT: u16 = 6;
    const TOP_SKIP: u16 = 2;
    const KITTY_RESTORE_CURSOR: &str = "\x1b[u";
    const OVERDRAW: &str = "a clipped image must not paint outside the viewport";
    const BLANK_ROW: &str = "every viewport row must get some of the image";
    const WRONG_ROW: &str = "the clipped rows must be the ones the full draw put there";
    const GUTTER_VIEWPORT: Rect = Rect::new(0, 0, 8, 4);

    #[test_case(ProtocolType::Kitty, 20, 8, 5, 0; "kitty_fallback_metrics")]
    #[test_case(ProtocolType::Kitty, 40, 4, 3, 0; "kitty_zoomed")]
    #[test_case(ProtocolType::Kitty, 20, 8, 5, 2; "kitty_first_draw_clipped")]
    #[test_case(ProtocolType::Iterm2, 20, 8, 5, 0; "iterm_fallback_metrics")]
    #[test_case(ProtocolType::Iterm2, 40, 4, 3, 0; "iterm_zoomed")]
    fn image_placement_matches_reserved_rows(
        protocol: ProtocolType,
        cell_height: u16,
        cols: u16,
        rows: u16,
        skip: u16,
    ) -> Result<()> {
        const AREA: Rect = Rect::new(0, 0, 40, 24);
        const REPLY: &str = "reply";
        const IMAGE_WIDTH: u32 = 80;
        const IMAGE_HEIGHT: u32 = 100;
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(cell_height / 2, cell_height));
        picker.set_protocol_type(protocol);
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(IMAGE_WIDTH, IMAGE_HEIGHT).write_to(&mut png, ImageFormat::Png)?;
        let source = ImageSource::new(
            ImageMediaType::Png,
            STANDARD.encode(png.into_inner()).into(),
        );
        let mut image = InlineImage::new_prepared(source, &picker, AREA.width)?;
        assert_eq!(image.height(), rows + 1);
        let mut terminal = Terminal::new(TestBackend::new(AREA.width, AREA.height))?;
        let reply = Segment::with_lines(vec![Line::from(REPLY)], None);
        let spacer = Segment::framed_spacer(reply.frame);
        let frame = terminal.draw(|frame| {
            let mut cursor = RenderCursor::new(skip, AREA);
            cursor.render_image(&mut image, Some(&picker), true, &mut Vec::new(), frame);
            cursor.render_segment(&spacer, None, false, frame);
            cursor.render_segment(&reply, None, false, frame);
        })?;
        let top = u16::from(skip == 0);
        if skip == 0 {
            assert_eq!(frame.buffer[(0, 0)].symbol(), " ");
        }
        let bottom = rows + 1 - skip;
        let first = frame.buffer[(0, top)].symbol();
        if protocol == ProtocolType::Kitty {
            assert!(first.contains(&format!(",c={cols},r={rows},")));
        } else {
            for y in top..bottom {
                assert!(
                    frame.buffer[(0, y)]
                        .symbol()
                        .contains(&format!(";width={cols};height=1;"))
                );
            }
        }
        assert_eq!(frame.buffer[(0, bottom)].symbol(), " ");
        assert_eq!(frame.buffer[(0, bottom + 1)].symbol(), &REPLY[..1]);
        Ok(())
    }

    #[test_case(false; "ordinary_kitty_reuses_upload")]
    #[test_case(true; "herdr_replays_only_the_image_returning_to_view")]
    fn compressed_kitty_uploads(herdr: bool) -> Result<()> {
        const SIZE: Size = Size::new(4, 3);
        const TOP: Rect = Rect::new(0, 0, 4, 2);
        const BOTTOM: Rect = Rect::new(0, 2, 4, 2);
        const MARKER: char = '\u{10eeee}';
        let mut rng = fastrand::Rng::with_seed(42);
        let mut pixels = RgbaImage::new(80, 120);
        rng.fill(pixels.as_mut());
        let first = EncodedImage::compressed_kitty(DynamicImage::ImageRgba8(pixels), SIZE, herdr)?;
        let second = EncodedImage::compressed_kitty(DynamicImage::new_rgb8(80, 120), SIZE, herdr)?;
        let mut terminal = Terminal::new(TestBackend::new(4, 4))?;
        let mut draw = |top: Option<(&EncodedImage, u16)>, bottom: &EncodedImage| -> Result<_> {
            let frame = terminal.draw(|frame| {
                if let Some((image, skip)) = top {
                    draw_protocol(frame, image, TOP, skip);
                }
                draw_protocol(frame, bottom, BOTTOM, 0);
            })?;
            Ok(frame.buffer.clone())
        };
        let both = draw(Some((&first, 0)), &second)?;
        let (upload, _) = both[(0, 0)].symbol().split_once(MARKER).unwrap();
        assert!(upload.contains(",U=1,c=4,r=3,f=32,o=z,"));
        assert!(upload.contains(",m=1;"));
        assert!(upload.contains(",m=0;"));
        let (other, _) = both[(0, 2)].symbol().split_once(MARKER).unwrap();
        assert!(other.contains(",U=1,"));
        assert!(other.len() < 80 * 120);
        let clipped = draw(Some((&first, 1)), &second)?;
        assert_eq!(clipped[(0, 0)], both[(0, 1)]);
        assert!(clipped[(0, 2)].symbol().starts_with(MARKER));
        let only_second = draw(None, &second)?;
        assert_eq!(only_second[(0, 2)], clipped[(0, 2)]);
        let back = draw(Some((&first, 1)), &second)?;
        if !herdr {
            assert_eq!(back[(0, 0)], clipped[(0, 0)]);
            assert_eq!(back[(0, 2)], clipped[(0, 2)]);
            return Ok(());
        }
        assert_eq!(
            back[(0, 0)].symbol().strip_prefix(upload),
            Some(both[(0, 1)].symbol())
        );
        assert_eq!(back[(0, 2)], clipped[(0, 2)]);
        let mut bytes = Vec::new();
        let mut backend = Vs16SafeBackend(CrosstermBackend::new(&mut bytes));
        backend.draw(only_second.diff(&back).into_iter())?;
        let output = String::from_utf8(bytes)?;
        assert!(output.contains(upload));
        assert_eq!(output.matches(",U=1,").count(), 1);
        let repeated = draw(Some((&first, 1)), &first)?;
        assert_eq!(repeated[(0, 0)], clipped[(0, 0)]);
        assert!(repeated[(0, 2)].symbol().starts_with(MARKER));
        Ok(())
    }

    #[test_case(ProtocolType::Iterm2; "iterm2")]
    #[test_case(ProtocolType::Kitty; "kitty")]
    #[test_case(ProtocolType::Halfblocks; "halfblocks")]
    fn image_clips_top_and_bottom(protocol: ProtocolType) -> Result<()> {
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(2, 2));
        picker.set_protocol_type(protocol);
        let pixels = RgbaImage::from_fn(8, 12, |_, y| Rgba([y as u8 * 20, 80, 160, 255]));
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(pixels).write_to(&mut png, ImageFormat::Png)?;
        let source = ImageSource::new(
            ImageMediaType::Png,
            STANDARD.encode(png.into_inner()).into(),
        );
        let mut image = InlineImage::new_prepared(source, &picker, VIEWPORT.width)?;
        assert_eq!(image.height(), IMAGE_HEIGHT + 1);
        let full_viewport = Rect {
            height: image.height(),
            ..VIEWPORT
        };
        let mut terminal = Terminal::new(TestBackend::new(8, full_viewport.bottom()))?;
        let full = terminal
            .draw(|frame| {
                RenderCursor::new(0, full_viewport).render_image(
                    &mut image,
                    Some(&picker),
                    true,
                    &mut Vec::new(),
                    frame,
                );
            })?
            .buffer
            .clone();
        let mut cursor = RenderCursor::new(TOP_SKIP, VIEWPORT);
        terminal.draw(|frame| {
            let before = frame.buffer_mut().clone();
            cursor.render_image(&mut image, Some(&picker), true, &mut Vec::new(), frame);
            let after = frame.buffer_mut();
            for y in before.area.y..before.area.bottom() {
                for x in before.area.x..before.area.right() {
                    if !VIEWPORT.contains((x, y).into()) {
                        assert_eq!(after[(x, y)], before[(x, y)], "{OVERDRAW}");
                    }
                }
            }
            for y in VIEWPORT.y..VIEWPORT.bottom() {
                assert!(
                    (VIEWPORT.x..VIEWPORT.right()).any(|x| after[(x, y)] != before[(x, y)]),
                    "{BLANK_ROW}"
                );
                for x in VIEWPORT.x..VIEWPORT.right() {
                    // Kitty packs a row into one cell and ends it by restoring
                    // the cursor to the far corner of the area it drew into, so
                    // that tail differs between a 6 row draw and a 2 row one.
                    // Everything before it describes the image.
                    if protocol == ProtocolType::Kitty && x == VIEWPORT.x {
                        assert_eq!(
                            after[(x, y)].symbol().split(KITTY_RESTORE_CURSOR).next(),
                            full[(x, y + TOP_SKIP)]
                                .symbol()
                                .split(KITTY_RESTORE_CURSOR)
                                .next(),
                            "{WRONG_ROW}"
                        );
                    } else {
                        assert_eq!(after[(x, y)], full[(x, y + TOP_SKIP)], "{WRONG_ROW}");
                    }
                }
            }
        })?;
        assert_eq!(cursor.skip, 0);
        assert_eq!(cursor.y, VIEWPORT.bottom());
        assert!(cursor.past_bottom());
        Ok(())
    }

    #[test_case(false, 0, &["● abcdef", "  ghijkl"] ; "first_row_carries_the_marker")]
    #[test_case(false, 1, &["  ghijkl"] ; "no_marker_once_the_first_row_scrolls_off")]
    #[test_case(true, 0, &["● abcdef", "  ghijkl"] ; "unwrapped_first_row")]
    #[test_case(true, 1, &["  ghijkl"] ; "unwrapped_scrolled")]
    fn gutter_shows_the_marker_on_the_first_row_only(
        unwrapped: bool,
        skip: u16,
        expected: &[&str],
    ) -> Result<()> {
        let lines = if unwrapped {
            vec![Line::raw("abcdef"), Line::raw("ghijkl")]
        } else {
            vec![Line::raw("abcdefghijkl")]
        };
        let mut seg = Segment::with_lines(lines, None);
        seg.gutter = Some(Span::raw("● "));
        let mut terminal = Terminal::new(TestBackend::new(
            GUTTER_VIEWPORT.width,
            GUTTER_VIEWPORT.height,
        ))?;
        let buf = &terminal
            .draw(|frame| {
                RenderCursor::new(skip, GUTTER_VIEWPORT).render_segment(&seg, None, false, frame);
            })?
            .buffer;
        for (y, row) in expected.iter().enumerate() {
            let drawn: String = (0..GUTTER_VIEWPORT.width)
                .map(|x| buf[(x, y as u16)].symbol())
                .collect();
            assert_eq!(drawn, *row);
        }
        Ok(())
    }
}
