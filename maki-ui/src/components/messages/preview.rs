use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Margin, Rect, Size};
use ratatui::text::Line;
use ratatui_image::picker::Picker;

use super::render::draw_protocol;
use crate::components::keybindings::key;
use crate::components::modal::{BORDER, Modal};
use crate::components::{Overlay, hint_footer};
use crate::repaint::Dirty;
use crate::terminal_image::{self, InlineImage, PreviewSource};

const MARGIN: Margin = Margin::new(2, 2);
const MODAL: Modal = Modal {
    title: " Image preview ",
    width_percent: 100,
    min_width: 0,
    max_height_percent: 100,
};
const HINTS: &[(&str, &str)] = &[("Esc / click", "Close")];
const LOADING: &str = "Rendering image…";
const FAILED: &str = "Image preview unavailable";

#[derive(Default)]
pub(crate) struct ImagePreview {
    image: Option<InlineImage>,
    picker: Option<Picker>,
    generation: u64,
}

impl ImagePreview {
    pub fn open(&mut self, source: PreviewSource) {
        self.image = Some(InlineImage::preview(source));
        self.generation = terminal_image::generation();
        self.picker = terminal_image::picker(true);
    }

    pub fn poll(&mut self) -> Dirty {
        let Some(image) = &mut self.image else {
            return Dirty::NO;
        };
        if terminal_image::generation() != self.generation {
            let source = image.source().clone();
            self.open(source);
            return Dirty::YES;
        }
        image.poll()
    }

    pub fn handle_key(&mut self, event: KeyEvent) {
        if matches!(
            event.code,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')
        ) || key::QUIT.matches(event)
        {
            self.close();
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) {
        if event.kind == MouseEventKind::Down(MouseButton::Left) {
            self.close();
        }
    }

    pub fn view(&mut self, frame: &mut Frame) -> Rect {
        let Some(image) = &mut self.image else {
            return Rect::default();
        };
        let area = frame.area().inner(MARGIN);
        if area.width <= BORDER || area.height <= BORDER {
            return Rect::default();
        }
        let (popup, inner) =
            MODAL.render_with_footer(frame, area, area.height - BORDER, Some(hint_footer(HINTS)));
        let bounds = Size::new(inner.width, inner.height);
        if let Some(picker) = &self.picker {
            image.prepare_preview(picker, bounds);
        }
        if let Some(protocol) = image.protocol(bounds) {
            let size = protocol.size();
            let target = inner.centered(
                Constraint::Length(size.width),
                Constraint::Length(size.height),
            );
            draw_protocol(frame, protocol, target, 0);
        } else {
            let message = if image.failed() || self.picker.is_none() {
                FAILED
            } else {
                LOADING
            };
            frame.render_widget(
                Line::raw(message).centered(),
                inner.centered_vertically(Constraint::Length(1)),
            );
        }
        popup
    }
}

impl Overlay for ImagePreview {
    fn is_prompting(&self) -> bool {
        self.is_open()
    }

    fn is_open(&self) -> bool {
        self.image.is_some()
    }

    fn close(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use maki_providers::{ImageMediaType, ImageSource};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui_image::{
        FontSize,
        picker::{Picker, ProtocolType},
    };
    use test_case::test_case;

    use super::ImagePreview;
    use crate::components::Overlay;
    use crate::components::messages::tests::{PNG, buffer_text};
    use crate::repaint::Dirty;
    use crate::terminal_image::{self, PreviewSource};

    const WIDTH: u16 = 100;
    const SQUARE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1"/></svg>"#;

    #[test_case(ProtocolType::Kitty, "\u{10eeee}"; "kitty")]
    #[test_case(ProtocolType::Iterm2, ";height=1;"; "iterm2")]
    fn reopened_svg_draws_on_the_first_frame(protocol: ProtocolType, marker: &str) {
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(4, 8));
        picker.set_protocol_type(protocol);
        let mut preview = ImagePreview::default();
        for (height, cached) in [(24, false), (16, false), (24, true)] {
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
            preview.open(PreviewSource::Svg(SQUARE.into()));
            preview.picker = Some(picker.clone());
            terminal
                .draw(|frame| {
                    preview.view(frame);
                })
                .unwrap();
            let output = buffer_text(&terminal);
            assert_eq!(output.contains(marker), cached);
            if cached {
                assert_eq!(preview.poll(), Dirty::NO);
                assert!(!output.contains(",U=1,"));
            } else {
                terminal_image::finish_decodes();
                assert_eq!(preview.poll(), Dirty::YES);
                terminal
                    .draw(|frame| {
                        preview.view(frame);
                    })
                    .unwrap();
            }
            preview.close();
        }
    }

    #[test_case(ProtocolType::Kitty, PreviewSource::Svg(SQUARE.into()), 4, 47; "svg_kitty")]
    #[test_case(ProtocolType::Kitty, PreviewSource::Raster(ImageSource::new(ImageMediaType::Png, PNG.into())), 4, 47; "png_kitty")]
    #[test_case(ProtocolType::Iterm2, PreviewSource::Raster(ImageSource::new(ImageMediaType::Png, PNG.into())), 4, 47; "png_iterm2")]
    #[test_case(ProtocolType::Kitty, PreviewSource::Svg(SQUARE.into()), 40, 35; "oversized_preview_svg")]
    #[test_case(ProtocolType::Kitty, PreviewSource::Raster(ImageSource::new(ImageMediaType::Png, PNG.into())), 40, 35; "oversized_preview_png")]
    fn image_preview_fits_and_recenters_after_height_change(
        protocol: ProtocolType,
        source: PreviewSource,
        cell_width: u16,
        initial_rows: u16,
    ) {
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(cell_width, cell_width * 2));
        picker.set_protocol_type(protocol);
        let mut preview = ImagePreview::default();
        preview.open(source);
        preview.picker = Some(picker);
        for (height, rows) in [(53, initial_rows), (16, 10)] {
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
            let popup = Rect::new(2, 2, WIDTH - 4, height - 4);
            terminal
                .draw(|frame| assert_eq!(preview.view(frame), popup))
                .unwrap();
            terminal_image::finish_decodes();
            assert_eq!(preview.poll(), Dirty::YES);
            let frame = terminal
                .draw(|frame| assert_eq!(preview.view(frame), popup))
                .unwrap();
            let cols = rows * 2;
            let x = (WIDTH - cols) / 2;
            let y = (height - rows) / 2;
            let placement = match protocol {
                ProtocolType::Kitty => format!(",c={cols},r={rows},"),
                _ => format!(";width={cols};height=1;"),
            };
            assert!(
                frame.buffer[(x, y)].symbol().contains(&placement),
                "{placement}"
            );
        }
    }
}
