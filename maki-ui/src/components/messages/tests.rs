use super::segment::{self, GUTTER_COLS};
use super::*;
use crate::chat::{DONE_TEXT, ERROR_TEXT};
use crate::components::scrollbar::SCROLLBAR_THUMB;
use crate::components::theme_picker::ThemePicker;
use crate::components::tool_display::{
    ASSISTANT_MARKER, BACKGROUND_INDICATOR, REPORT_INDICATOR, TOOL_INDICATOR,
};
use crate::markdown::{EXPAND_HINT, TRUNCATION_PREFIX};
use crate::repaint::expect::{OWED, QUIET};
use crate::selection::{DocPos, Selection, SelectionZone};
use crate::theme::Theme;
use crate::wrap;
use maki_agent::tools::{BASH_TOOL_NAME, GREP_TOOL_NAME, WRITE_TOOL_NAME};
use maki_agent::{
    GrepFileEntry, GrepMatchGroup, InstructionBlock, SnapshotLine, SnapshotSpan, SpanStyle,
    ToolInput, ToolOutput,
};
use maki_config::DEFAULT_THINKING_LINES;
use maki_markdown::render::CODE_BAR;
use maki_providers::{AudioMediaType, AudioSource, ImageMediaType};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui_image::{FontSize, picker::ProtocolType};
use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;
use test_case::test_case;
use tokio::sync::mpsc::unbounded_channel;

pub(super) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
const UNDECODABLE_IMAGE: &str = "invalid image";
const INDEX_HEADER: &str = "~/src/agents/maki/README.md (16 lines)";
const VIEW_WIDTH: u16 = 80;
const VIEW_HEIGHT: u16 = 24;
const DEFAULT_NAV_COLS: u16 = 2;
const GROUP_RESIZE_WIDE: u16 = 120;
const GROUP_RESIZE_NARROW: u16 = 40;
const GROUP_RESIZE_TEXT: &str =
    "检查视图调整后的分组布局，包括摘要截断、右侧信息对齐以及历史记录滚动后的重新绘制";
const GROUP_RESIZE_DURATION: Duration = Duration::from_millis(7430);
const GROUP_RESIZE_TOKENS: usize = 1234;
const GROUP_RESIZE_DURATION_TEXT: &str = "(7.43s)";

const SVG_CODE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 1"><rect width="8" height="1"/></svg>"#;

fn svg_panel(protocol: ProtocolType) -> MessagesPanel {
    let mut panel = panel_with_tools(&[]);
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(FontSize::new(8, 16));
    picker.set_protocol_type(protocol);
    panel.image_picker = Some(picker);
    panel
}

fn finish_images(panel: &mut MessagesPanel) {
    terminal_image::finish_decodes();
    assert_eq!(panel.refresh_images(), Dirty::YES);
}

#[test_case(ProtocolType::Kitty, "\u{10eeee}"; "kitty")]
#[test_case(ProtocolType::Iterm2, ";height=1;"; "iterm")]
fn svg_stream_renders_in_place_and_survives_flush(protocol: ProtocolType, marker: &str) {
    let mut panel = svg_panel(protocol);
    let open = format!("before\n```SVG\n{SVG_CODE}\n");
    panel.streaming_text.set_buffer(&open);
    let first = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&first).contains(SVG_PENDING));
    assert!(!buffer_text(&first).contains("<svg"));
    assert!(panel.cache.segments()[0].svgs.is_empty());
    let closed = format!("{open}```\nafter");
    panel.streaming_text.set_buffer(&closed);
    let pending = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&pending).contains(SVG_PENDING));
    assert!(!buffer_text(&pending).contains("<svg"));
    finish_images(&mut panel);
    let live = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let text = buffer_text(&live);
    assert!(!text.contains("<svg"));
    let (before, after) = text.split_once(marker).unwrap();
    assert!(before.contains("before"));
    assert!(after.contains("after"));
    panel.flush();
    let saved = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.messages[0].text, closed);
    assert!(buffer_text(&saved).contains(marker));
    assert!(!buffer_text(&saved).contains("<svg"));
    let clipped = render(&mut panel, VIEW_WIDTH, 3);
    let visible = buffer_text(&clipped);
    let mut rows = visible.lines();
    assert!(rows.next().unwrap().contains(marker));
    assert!(!rows.next().unwrap().contains(marker));
    assert!(rows.next().unwrap().contains("after"));
    let buffer = clipped.backend().buffer();
    let col = (0..VIEW_WIDTH)
        .find(|&x| buffer[(x, 0)].symbol().contains(marker))
        .unwrap();
    assert_eq!(
        panel.handle_click(0, col, buffer.area),
        ClickOutcome::PreviewImage(PreviewSource::Svg(SVG_CODE.into()))
    );
    assert_eq!(panel.handle_click(1, col, buffer.area), ClickOutcome::None);
    let height = panel.cache.segments()[0].height(VIEW_WIDTH);
    let resizing = render(&mut panel, GROUP_RESIZE_NARROW, VIEW_HEIGHT);
    assert!(!buffer_text(&resizing).contains("<svg"));
    assert_eq!(
        panel.cache.segments()[0].height(GROUP_RESIZE_NARROW),
        height
    );
    finish_images(&mut panel);
    let narrow = render(&mut panel, GROUP_RESIZE_NARROW, VIEW_HEIGHT);
    assert!(buffer_text(&narrow).contains(marker));
    assert!(panel.cache.segments()[0].height(GROUP_RESIZE_NARROW) < height);
}

#[test]
fn svg_preview_survives_message_refresh_but_not_source_change() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    let reply =
        |code: &str| DisplayMessage::new(DisplayRole::Assistant, format!("```svg\n{code}\n```"));
    panel.push(reply(SVG_CODE));
    panel.push(DisplayMessage::new(DisplayRole::User, String::new()));
    rebuild(&mut panel);
    finish_images(&mut panel);
    let original = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&original).contains(",U=1,"));
    panel.replace(1, DisplayMessage::new(DisplayRole::User, "updated".into()));
    let refreshed = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let output = buffer_text(&refreshed);
    assert!(output.contains('\u{10eeee}'));
    assert!(!output.contains(",U=1,"));
    assert!(output.contains("updated"));
    panel.replace(0, reply("<broken>"));
    let pending = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&pending).contains(SVG_PENDING));
    finish_images(&mut panel);
    let failed = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&failed).contains("<broken>"));
}

const MERMAID_CODE: &str = "graph TD\nA[Start] --> B[End]";
const KITTY_MARKER: char = '\u{10eeee}';

#[test]
fn mermaid_fence_renders_as_image_and_hides_source() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    let reply = format!("before\n```mermaid\n{MERMAID_CODE}\n```\nafter");
    panel.push(DisplayMessage::new(DisplayRole::Assistant, reply));
    rebuild(&mut panel);
    finish_images(&mut panel);
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let text = buffer_text(&terminal);
    let buffer = terminal.backend().buffer();
    let row = (0..VIEW_HEIGHT)
        .find(|&y| (0..VIEW_WIDTH).any(|x| buffer[(x, y)].symbol().contains(KITTY_MARKER)))
        .unwrap();
    let col = (0..VIEW_WIDTH)
        .find(|&x| buffer[(x, row)].symbol().contains(KITTY_MARKER))
        .unwrap();
    assert_eq!(
        panel.handle_click(row, col, buffer.area),
        ClickOutcome::PreviewImage(PreviewSource::Mermaid {
            source: MERMAID_CODE.into(),
            theme: panel.mermaid_theme
        })
    );
    assert_eq!(
        panel.handle_click(row, VIEW_WIDTH - 1, buffer.area),
        ClickOutcome::None
    );
    assert!(text.contains("before"));
    assert!(text.contains("after"));
    assert!(!text.contains("A[Start]"));
}

#[test]
fn mermaid_stream_shows_pending_until_closed() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    panel
        .streaming_text
        .set_buffer(&format!("```mermaid\n{MERMAID_CODE}\n"));
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(text.contains(SVG_PENDING));
    assert!(!text.contains("A[Start]"));
}

#[test]
fn mermaid_invalid_source_falls_back_to_text() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    panel.push(DisplayMessage::new(
        DisplayRole::Assistant,
        "```mermaid\nnot a diagram\n```".into(),
    ));
    rebuild(&mut panel);
    finish_images(&mut panel);
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(text.contains("not a diagram"));
    assert!(!text.contains(KITTY_MARKER));
}

#[test]
fn svg_interrupted_stream_shows_source_on_flush() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    panel.streaming_text.set_buffer("```svg\n<svg");
    let pending = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&pending).contains(SVG_PENDING));
    panel.flush();
    let saved = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&saved).contains("<svg"));
}

#[test_case(24, true; "grid")]
#[test_case(100_000, false; "oversized_tile")]
fn svg_pattern_preview_or_reason_before_source(side: u32, visible: bool) {
    let mut panel = svg_panel(ProtocolType::Kitty);
    let text = format!(
        r##"```svg
<svg width="720" height="100">
<pattern id="grid" width="{side}" height="{side}" patternUnits="userSpaceOnUse">
<path d="M24 0H0V24" fill="none" stroke="white"/>
</pattern>
<rect width="720" height="100" fill="url(#grid)"/>
</svg>
```"##
    );
    panel.push(DisplayMessage::new(DisplayRole::Assistant, text.clone()));
    rebuild(&mut panel);
    finish_images(&mut panel);
    let output = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert_eq!(panel.messages[0].text, text);
    assert_eq!(output.contains(KITTY_MARKER), visible);
    if visible {
        assert!(!output.contains("<pattern"));
        assert!(!output.contains(SVG_UNAVAILABLE));
    } else {
        let (hint, _) = output.split_once("<pattern").unwrap();
        assert!(hint.contains(SVG_UNAVAILABLE));
        assert!(hint.contains(crate::svg::TILE_LIMIT));
    }
}

#[test]
fn svg_multiple_blocks_keep_wrapped_text_and_invalid_code() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    let block = format!("```svg\n{SVG_CODE}\n```");
    let text = format!(
        "{}\n{block}\n```svg\n<broken>\n```\n{block}\ntail",
        "a".repeat(VIEW_WIDTH as usize)
    );
    panel.push(DisplayMessage::new(DisplayRole::Assistant, text));
    rebuild(&mut panel);
    finish_images(&mut panel);
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let output = buffer_text(&terminal);
    let (first, rest) = output.split_once(",U=1,").unwrap();
    let (middle, last) = rest.split_once("<broken>").unwrap();
    assert_eq!(first.lines().count(), 4);
    assert!(!rest.contains(",U=1,"));
    assert!(middle.contains(KITTY_MARKER));
    assert!(middle.contains(SVG_UNAVAILABLE));
    assert!(middle.contains(crate::svg::INVALID_SVG));
    assert!(last.split_once(KITTY_MARKER).unwrap().1.contains("tail"));
    assert!(!output.contains("<svg"));
}

#[test_case(false, DisplayRole::Assistant; "no_graphics")]
#[test_case(true, DisplayRole::User; "user_input")]
fn svg_code_stays_visible(graphics: bool, role: DisplayRole) {
    let mut panel = svg_panel(ProtocolType::Kitty);
    if !graphics {
        panel.image_picker = None;
    }
    panel.push(DisplayMessage::new(
        role,
        format!("```svg\n{SVG_CODE}\n```"),
    ));
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(panel.cache.segments()[0].svgs.is_empty());
    assert!(buffer_text(&terminal).contains("<svg"));
}

#[test_case(false ; "live")]
#[test_case(true ; "loaded")]
fn tool_images_survive_snapshot_rebuilds(loaded: bool) {
    const TOOL_ID: &str = "image_tool";
    const CAPTION: &str = "image caption";
    const SAME_IMAGE: &str = "a rebuild must reuse the image, not decode it again";
    const NO_FALLBACK_ROW: &str = "the header names the image, so an undrawable one takes no row";

    let source = ImageSource::new(ImageMediaType::Png, Arc::from(UNDECODABLE_IMAGE));
    let mut panel = panel_with_tools(&[(TOOL_ID, BASH_TOOL_NAME)]);
    // No picker, so nothing is ever decoded and the test never touches the
    // decode thread. What it watches is the segment keeping its image across
    // rebuilds, without leaving anything behind in the transcript.
    panel.image_picker = None;
    rebuild(&mut panel);
    panel.tool_done(ToolDoneEvent {
        call: None,
        output: Arc::new(ToolOutput::Image {
            source: source.clone(),
            text: CAPTION.into(),
        }),
        ..done(TOOL_ID)
    });
    if loaded {
        panel.load_messages(panel.messages.clone());
        rebuild(&mut panel);
    }
    panel.tool_snapshot(TOOL_ID, BufferSnapshot::plain_text(CAPTION.into()), None);
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let index = panel.cache.find_by_tool_id(TOOL_ID).unwrap();
    let segment = panel.cache.get(index).unwrap();
    assert_eq!(segment.images.len(), 1);
    assert!(segment.images[0].matches_raster(&source), "{SAME_IMAGE}");
    assert_eq!(
        image_fallback(segment, &terminal),
        (0, false),
        "{NO_FALLBACK_ROW}"
    );
}

#[test_case(false ; "regular")]
#[test_case(true ; "compact")]
fn media_read_replaces_a_provisional_line_range(compact: bool) {
    const ID: &str = "audio-tool";
    const PATH: &str = "clip";
    const DATA: &str = "YXVkaW8=";
    const SUMMARY: &str = "clip audio/wav 5B 50ms";
    let mut panel = panel_with_tools(&[]);
    panel.compact_tools = compact;
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({"path": PATH, "limit": 2})),
        summary: format!("{PATH}:1-2"),
        ..start(ID, "read")
    });
    panel.tool_done(ToolDoneEvent {
        tool: "read".into(),
        output: Arc::new(ToolOutput::Audio {
            source: AudioSource::new(AudioMediaType::Wav, Arc::from(DATA), 50),
            text: format!("[audio: {SUMMARY}]"),
        }),
        ..done(ID)
    });
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let screen = buffer_text(&terminal);
    assert!(screen.contains(PATH), "{screen}");
    assert!(!screen.contains(":1-2"));
    assert!(!screen.contains(DATA));
    if !compact {
        assert!(screen.contains(SUMMARY), "{screen}");
    }
}

#[test_case(false; "pasted")]
#[test_case(true; "tool_result")]
fn only_visible_raster_cells_open_an_image_preview(tool: bool) {
    const ID: &str = "image_tool";
    let source = ImageSource::new(ImageMediaType::Png, PNG.into());
    let mut panel = svg_panel(ProtocolType::Kitty);
    if tool {
        panel.tool_start(start(ID, BASH_TOOL_NAME));
        panel.tool_done(ToolDoneEvent {
            call: None,
            output: Arc::new(ToolOutput::Image {
                source: source.clone(),
                text: String::new(),
            }),
            ..done(ID)
        });
    } else {
        panel.push(DisplayMessage::with_images(
            DisplayRole::User,
            String::new(),
            vec![source.clone()],
        ));
    }
    rebuild(&mut panel);
    finish_images(&mut panel);
    let mut terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let area = terminal.backend().buffer().area;
    let row = (0..VIEW_HEIGHT)
        .find(|&y| {
            terminal.backend().buffer()[(0, y)]
                .symbol()
                .contains(KITTY_MARKER)
        })
        .unwrap();
    assert_eq!(
        panel.handle_click(row, 0, area),
        ClickOutcome::PreviewImage(PreviewSource::Raster(source))
    );
    assert!(!matches!(
        panel.handle_click(row, 1, area),
        ClickOutcome::PreviewImage(_)
    ));
    terminal
        .draw(|f| panel.view(f, area, false, false, &[]))
        .unwrap();
    assert!(!buffer_text(&terminal).contains(KITTY_MARKER));
    assert!(!matches!(
        panel.handle_click(row, 0, area),
        ClickOutcome::PreviewImage(_)
    ));
}

#[test_case(true; "release_pending")]
#[test_case(false; "release_decoded")]
fn image_decode_resumes_after_leaving_the_keep_margin(pending: bool) {
    let mut panel = svg_panel(ProtocolType::Kitty);
    panel.push(DisplayMessage::with_images(
        DisplayRole::User,
        String::new(),
        vec![ImageSource::new(ImageMediaType::Png, PNG.into())],
    ));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    if !pending {
        finish_images(&mut panel);
        assert_eq!(panel.refresh_images(), Dirty::NO);
    }
    for _ in 0..usize::from(VIEW_HEIGHT) + IMAGE_KEEP_MARGIN_SEGMENTS {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            THINKING_TEXT.into(),
        ));
    }
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    terminal_image::finish_decodes();
    assert_eq!(panel.refresh_images(), Dirty::NO);
    panel.scroll_to_top();
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    finish_images(&mut panel);
    let frame = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&frame).contains(KITTY_MARKER));
    let view = panel.win_view();
    assert_eq!(
        panel.cache.scrollbar_rows(VIEW_WIDTH, 0),
        (view.line_count, 0)
    );
}

#[test]
fn pasted_image_falls_back_to_text() {
    const PROMPT: &str = "what is in this picture";
    const FALLBACK_ROW: &str = "nothing else names this image, so it must announce itself";

    let mut panel = panel_with_tools(&[]);
    panel.image_picker = None;
    panel.push(DisplayMessage::with_images(
        DisplayRole::User,
        PROMPT.into(),
        vec![ImageSource::new(
            ImageMediaType::Png,
            Arc::from(UNDECODABLE_IMAGE),
        )],
    ));
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let segment = panel.cache.get(0).unwrap();
    assert_eq!(
        image_fallback(segment, &terminal),
        (1, true),
        "{FALLBACK_ROW}"
    );
}

/// Rows the image adds on top of the text, and whether the `[image]` line made
/// it to the screen. The same fallback feeds both, so they have to agree. The
/// panel lays text out one column short of the terminal, the scrollbar owns it.
fn image_fallback(segment: &Segment, terminal: &ratatui::Terminal<TestBackend>) -> (u16, bool) {
    let width = terminal.backend().buffer().area.width - 1;
    (
        segment.height(width) - segment.text_height(width),
        buffer_text(terminal).contains(IMAGE_PLACEHOLDER),
    )
}

fn snap_line(text: &str) -> SnapshotLine {
    SnapshotLine {
        spans: vec![SnapshotSpan {
            text: text.into(),
            style: SpanStyle::Default,
        }],
    }
}

fn start(id: &str, tool: &str) -> ToolStartEvent {
    ToolStartEvent {
        id: id.into(),
        tool: tool.into(),
        summary: id.into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
    }
}

fn panel_with_tools(ids: &[(&str, &'static str)]) -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for &(id, tool) in ids {
        panel.tool_start(start(id, tool));
    }
    panel
}

fn done(id: &str) -> ToolDoneEvent {
    ToolDoneEvent {
        call: None,
        id: id.into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    }
}

fn finish_with_live_buf(
    panel: &mut MessagesPanel,
    id: &str,
    text: &str,
    is_error: bool,
) -> Arc<maki_agent::SharedBuf> {
    let buf = Arc::new(maki_agent::SharedBuf::new());
    buf.set_lines(vec![snap_line(text)]);
    panel.register_live_buf(id.into(), Arc::clone(&buf));
    let mut ev = start(id, BASH_TOOL_NAME);
    ev.raw_input = Some(serde_json::json!({ "command": "true" }));
    panel.tool_start(ev);
    panel.tool_done(ToolDoneEvent {
        call: None,
        is_error,
        ..done(id)
    });
    buf
}

#[test_case(false, ToolStatus::Success ; "success_updates_start_to_success")]
#[test_case(true,  ToolStatus::Error   ; "error_updates_start_to_error")]
fn tool_done_updates_start_status(is_error: bool, expected: ToolStatus) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "bash"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });

    assert_eq!(panel.messages.len(), 1);
    assert!(matches!(&panel.messages[0].role, DisplayRole::Tool(t) if t.status == expected));
    assert!(panel.messages[0].text.contains("output"));
}

#[test_case(
    WRITE_TOOL_NAME,
    ToolOutput::WriteCode { path: "src/main.rs".into(), byte_count: 42, lines: vec!["fn main() {}".into()] },
    Some("42 bytes")
    ; "write_bytes"
)]
#[test_case(
    "grep",
    grep_output(2),
    Some("2 matches in 2 files")
    ; "grep_files"
)]
fn tool_done_sets_annotation(tool: &'static str, output: ToolOutput, expected: Option<&str>) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", tool));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: tool.into(),
        output: Arc::new(output),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert_eq!(panel.messages[0].annotation.as_deref(), expected);
}

#[test_case("line\n".repeat(200).as_str(), Some("2m timeout · 200 lines") ; "merges_start_and_output_annotations")]
#[test_case("ok",                           Some("2m timeout · 1 line") ; "merges_start_and_short_output")]
fn tool_done_annotation_merge(output: &str, expected: Option<&str>) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let mut event = start("t1", BASH_TOOL_NAME);
    event.annotation = Some("2m timeout".into());
    panel.tool_start(event);
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain(output.into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert_eq!(panel.messages[0].annotation.as_deref(), expected);
}

fn grep_output(n_files: usize) -> ToolOutput {
    ToolOutput::GrepResult {
        entries: (0..n_files)
            .map(|i| GrepFileEntry {
                path: format!("{i}.rs"),
                groups: vec![GrepMatchGroup::single(1, "")],
            })
            .collect(),
    }
}

#[test]
fn tool_done_grep_shows_matches() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", GREP_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: GREP_TOOL_NAME.into(),
        output: Arc::new(grep_output(2)),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    let text = &panel.messages[0].text;
    assert!(!text.contains('\n'), "grep body should not be in msg.text");
    assert!(panel.messages[0].tool_output.is_some());
}

#[test]
fn tool_start_flushes_streaming_text() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer("partial response");

    panel.tool_start(start("t1", "read"));

    assert!(panel.streaming_text.is_empty());
    assert_eq!(panel.messages[0].role, DisplayRole::Assistant);
    assert!(matches!(panel.messages[1].role, DisplayRole::Tool(_)));
}

#[test]
fn a_flush_leaves_one_copy_of_the_text() {
    const STREAMED: &str = "one two three";

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.text_delta(STREAMED);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    panel.flush();
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let text = buffer_text(&terminal);

    assert_eq!(text.matches(STREAMED).count(), 1, "{text}");
}

#[test_case(101 ; "screenshot_width")]
#[test_case(41 ; "narrow_width")]
#[test_case(18 ; "odd_content_width")]
fn chinese_wrapping_survives_flush_resize_and_copy(width: u16) {
    const BODY: &str = "我会新增 `progress.md`，在 `AGENTS.md` 中加入修改前回顾决策、提交时记录决策的要求，并补记本次扫码登录调整，然后一起提交并推送当前改动。";
    const VISIBLE: &str = "我会新增 progress.md，在 AGENTS.md 中加入修改前回顾决策、提交时记录决策的要求，并补记本次扫码登录调整，然后一起提交并推送当前改动。";
    const HEIGHT: u16 = 24;

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(BODY);
    let live = render(&mut panel, width, HEIGHT).backend().buffer().clone();
    panel.flush();
    let finished = render(&mut panel, width, HEIGHT).backend().buffer().clone();
    assert_eq!(finished, live);

    render(&mut panel, VIEW_WIDTH, HEIGHT);
    let resized = render(&mut panel, width, HEIGHT).backend().buffer().clone();
    assert_eq!(resized, finished);
    let area = Rect::new(0, 0, width, HEIGHT);
    let total = panel.layout().total_rows();
    let selection = make_sel(&panel, area, (0, 0), (total - 1, width - 2));
    assert_eq!(panel.extract_selection_text(&selection, area), VISIBLE);
}

#[test]
fn thinking_delta_separate_from_text() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.thinking_delta("reasoning");
    assert_eq!(panel.streaming_thinking.buffer(), "reasoning");
    assert!(panel.streaming_text.is_empty());

    panel.text_delta("output");
    assert!(panel.streaming_thinking.is_empty());
    assert_eq!(panel.streaming_text.buffer(), "output");
    assert_eq!(panel.messages[0].role, DisplayRole::Thinking);
    assert_eq!(panel.messages[0].text, "reasoning");
}

#[test]
fn scroll_up_pins_viewport_during_streaming() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"a\n".repeat(30));
    render(&mut panel, 80, 10);

    panel.scroll(1);
    panel.scroll(1);
    render(&mut panel, 80, 10);
    let pinned = panel.scroll;

    panel.text_delta("b\nb\nb\n");
    render(&mut panel, 80, 10);

    assert!(!panel.auto_scroll);
    assert_eq!(panel.scroll, pinned);
}

#[test]
fn streaming_table_borders_align_while_text_keeps_arriving() {
    const WIDTH: u16 = 80;
    const HEIGHT: u16 = 40;
    const TABLE: &str = "| 应用或场景 | 查到的情况 |\n| --- | --- |\n| 系统录音机「高品质音质」 | 我们在这台平板上查到的是两颗物理麦克风。底层开了四路 ADC，每两路对应同一个麦克风位置。 |\n| 腾讯会议、飞书、微信等视频通话 | 小米明确说平板 7 的通话工具箱能开启降噪。网上有商家声称四麦一起做会议降噪，但没给出应用、模式或实测依据。 |\n| 系统相机 | 这台平板的系统配置把原厂相机列在 support_audiozoom 下。标准版相机在录像时实际启用几颗，尚无实测。 |";
    const TRAILING: &str = "\n\n表格已经接收完了，后面的文字还在继续流式输出。\n";
    const WRAPPED: &str = "streaming table rows must not be re-wrapped at paint time";

    let config = UiConfig {
        typewriter_ms_per_char: 0,
        ..UiConfig::default()
    };
    let mut panel = MessagesPanel::new(config, EventHandle::disconnected_for_test());
    panel.text_delta(TABLE);
    panel.text_delta(TRAILING);
    let terminal = render(&mut panel, WIDTH, HEIGHT);

    let rows = buffer_text(&terminal);
    let mut border_cols: Vec<Vec<usize>> = Vec::new();
    for (y, row) in rows.lines().enumerate() {
        if !row.contains('│') {
            continue;
        }
        let mut cols = Vec::new();
        for x in 0..WIDTH {
            let cell = &terminal.backend().buffer()[(x, y as u16)];
            if cell.symbol() == "│" {
                cols.push(usize::from(x));
            }
        }
        border_cols.push(cols);
    }
    assert!(border_cols.len() >= 5, "table rows must be on screen");
    let first = &border_cols[0];
    for cols in &border_cols[1..] {
        assert_eq!(cols, first, "{WRAPPED}");
    }
}

fn render_sel(
    panel: &mut MessagesPanel,
    width: u16,
    height: u16,
    has_selection: bool,
) -> ratatui::Terminal<TestBackend> {
    let backend = TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            panel.view(f, f.area(), has_selection, true, &[]);
        })
        .unwrap();
    terminal
}

fn render(panel: &mut MessagesPanel, width: u16, height: u16) -> ratatui::Terminal<TestBackend> {
    render_sel(panel, width, height, false)
}

fn rebuild(panel: &mut MessagesPanel) {
    render(panel, 80, 24);
}

#[test]
fn ctrl_d_to_bottom_re_enables_auto_scroll() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"a\n".repeat(30));
    render(&mut panel, 80, 10);
    assert!(panel.auto_scroll);

    let half = panel.half_page();
    panel.scroll(half);
    render(&mut panel, 80, 10);
    assert!(!panel.auto_scroll);

    panel.scroll(-half);
    render(&mut panel, 80, 10);
    assert!(panel.auto_scroll);
}

#[test]
fn unknown_tool_id_is_noop() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_output("ghost", "data");
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "orphan".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert!(panel.messages.is_empty());
}

#[test]
fn fail_in_progress_except_preserves_excluded_tool() {
    let mut panel = panel_with_tools(&[("agent", "task"), ("shell", "bash")]);
    let excluded = HashSet::from(["shell".to_string()]);

    panel.fail_in_progress_except("missing completion".into(), &excluded);

    assert_eq!(panel.in_progress_count(), 1);
    assert_eq!(msg_status(&panel, "agent"), ToolStatus::Error);
    assert_eq!(msg_status(&panel, "shell"), ToolStatus::InProgress);
    assert!(panel.messages[0].text.contains("missing completion"));
}

#[test]
fn in_progress_tracking() {
    let mut panel = panel_with_tools(&[("t1", "bash"), ("t2", "read")]);
    assert_eq!(panel.in_progress_count(), 2);

    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("ok".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert_eq!(panel.in_progress_count(), 1);

    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t2".into(),
        tool: "read".into(),
        output: Arc::new(ToolOutput::Plain("ok".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert_eq!(panel.in_progress_count(), 0);
}

fn has_scrollbar_thumb(terminal: &ratatui::Terminal<TestBackend>) -> bool {
    let buf = terminal.backend().buffer();
    (0..buf.area.height).any(|y| {
        buf.cell((buf.area.width - 1, y))
            .is_some_and(|c: &ratatui::buffer::Cell| c.symbol() == SCROLLBAR_THUMB)
    })
}

#[test_case(true, true, DEFAULT_NAV_COLS ; "both")]
#[test_case(true, false, 1 ; "timeline_only")]
#[test_case(false, true, 0 ; "scrollbar_only")]
#[test_case(false, false, 0 ; "neither")]
fn input_timeline_and_scrollbar_are_independent(
    input_timeline: bool,
    scrollbar: bool,
    reserved: u16,
) {
    let config = UiConfig {
        input_timeline,
        scrollbar,
        ..UiConfig::default()
    };
    let mut panel = MessagesPanel::new(config, EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, "first input".into()));
    panel.push(DisplayMessage::new(
        DisplayRole::Assistant,
        "line\n".repeat(usize::from(VIEW_HEIGHT)),
    ));
    panel.push(DisplayMessage::new(DisplayRole::User, "last input".into()));
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.viewport_width, VIEW_WIDTH - reserved);
    assert_eq!(has_scrollbar_thumb(&terminal), scrollbar);
    assert!(!buffer_text(&terminal).contains("first input"));

    let pos = Position::new(VIEW_WIDTH - 1 - u16::from(scrollbar), VIEW_HEIGHT / 2 - 1);
    panel.hover_messages(Some(pos), view_area());
    assert_eq!(view_text(&mut panel).contains("1 / 2"), input_timeline);
    assert_eq!(panel.click_timeline(pos), input_timeline);
    assert_eq!(
        view_text(&mut panel).contains("first input"),
        input_timeline
    );
}

#[test_case(20, VIEW_HEIGHT ; "narrow")]
#[test_case(VIEW_WIDTH, 2 ; "short")]
fn input_timeline_releases_space_and_hover_on_resize(width: u16, height: u16) {
    let mut panel = panel_with_tools(&[]);
    panel.push(DisplayMessage::new(DisplayRole::User, "first".into()));
    rebuild(&mut panel);
    let pos = Position::new(VIEW_WIDTH - DEFAULT_NAV_COLS, (VIEW_HEIGHT - 1) / 2);
    panel.hover_messages(Some(pos), view_area());
    assert!(panel.timeline.is_hovered());
    render(&mut panel, width, height);
    assert_eq!(panel.viewport_width, width);
    assert!(!panel.timeline.is_hovered());
    assert!(!panel.click_timeline(pos));
}

#[test]
fn input_timeline_clears_the_gap_beside_the_preview_and_restores_text_on_leave() {
    let mut panel = panel_with_tools(&[]);
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        "x".repeat(usize::from(VIEW_WIDTH * VIEW_HEIGHT)),
    ));
    let original = view_text(&mut panel);
    let pos = Position::new(VIEW_WIDTH - DEFAULT_NAV_COLS, (VIEW_HEIGHT - 1) / 2);
    panel.hover_messages(Some(pos), view_area());
    assert!(view_text(&mut panel).contains("│ ━━━━━"));
    panel.hover_messages(None, view_area());
    assert_eq!(view_text(&mut panel), original);
}

#[test]
fn input_timeline_rebuilds_after_transcript_edits() {
    let mut panel = panel_with_tools(&[]);
    let user = |text: &str| DisplayMessage::new(DisplayRole::User, text.into());
    panel.load_messages(vec![user("first"), user("last")]);
    rebuild(&mut panel);
    panel.insert(1, user("middle"));
    panel.replace(
        0,
        DisplayMessage::new(DisplayRole::Assistant, "reply".into()),
    );
    rebuild(&mut panel);
    let pos = Position::new(VIEW_WIDTH - DEFAULT_NAV_COLS, VIEW_HEIGHT / 2 - 1);
    panel.hover_messages(Some(pos), view_area());
    let preview = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(preview.contains("1 / 2"));
    assert_eq!(preview.matches("middle").count(), 2);
    panel.load_messages(Vec::new());
    rebuild(&mut panel);
    assert!(!panel.click_timeline(pos));
    assert_eq!(panel.viewport_width, VIEW_WIDTH);
}

#[test_case(40, true  ; "rendered_when_content_overflows")]
#[test_case(1,  false ; "hidden_when_content_fits")]
fn scrollbar_visibility(line_count: usize, expected: bool) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel
        .streaming_text
        .set_buffer(&"line\n".repeat(line_count));
    let terminal = render(&mut panel, 80, 10);
    assert_eq!(has_scrollbar_thumb(&terminal), expected);
}

fn seg_text(panel: &MessagesPanel, tool_id: &str) -> String {
    panel
        .cache
        .segments()
        .iter()
        .find(|s| s.tool_id.as_deref() == Some(tool_id))
        .unwrap()
        .lines()
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect()
}

fn msg_status(panel: &MessagesPanel, tool_id: &str) -> ToolStatus {
    panel
        .messages
        .iter()
        .rfind(|m| matches!(&m.role, DisplayRole::Tool(t) if t.id == tool_id))
        .map(|m| match &m.role {
            DisplayRole::Tool(t) => t.status,
            _ => unreachable!(),
        })
        .unwrap()
}

fn has_seg(panel: &MessagesPanel, tool_id: &str) -> bool {
    panel
        .cache
        .segments()
        .iter()
        .any(|s| s.tool_id.as_deref() == Some(tool_id))
}

#[test]
fn events_before_cache_built_render_correctly() {
    let mut panel = panel_with_tools(&[("t1", "bash"), ("t2", "bash")]);
    panel.tool_output("t1", "early output");
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t2".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("result".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);
    assert!(seg_text(&panel, "t1").contains("early output"));
    assert_eq!(msg_status(&panel, "t2"), ToolStatus::Success);
    assert!(seg_text(&panel, "t2").contains("result"));
}

fn bash_code_start(panel: &mut MessagesPanel, id: &str, code: &str) {
    panel.tool_start(ToolStartEvent {
        id: id.into(),
        tool: BASH_TOOL_NAME.into(),
        summary: code.into(),
        annotation: None,
        input: Some(ToolInput::Code {
            language: "bash".into(),
            code: code.into(),
        }),
        raw_input: None,
        output: None,
        render_header: None,
    });
}

#[test]
fn bash_live_output_with_code_input() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    bash_code_start(&mut panel, "t1", "echo hello");
    rebuild(&mut panel);

    panel.tool_output("t1", "streaming");
    assert!(seg_text(&panel, "t1").contains("streaming"));

    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("done".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    let text = seg_text(&panel, "t1");
    assert!(text.contains("echo hello") && text.contains("done"));
    assert_eq!(msg_status(&panel, "t1"), ToolStatus::Success);
}

#[test_case(true  ; "after_cache_built")]
#[test_case(false ; "before_cache_built")]
fn cancel_in_progress_marks_pending_as_error(cache_built: bool) {
    let mut panel = panel_with_tools(&[("t1", "bash"), ("t2", "read")]);
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("ok".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    if cache_built {
        rebuild(&mut panel);
    }

    panel.cancel_in_progress();

    assert_eq!(panel.in_progress_count(), 0);
    assert_eq!(panel.cadence(), Cadence::IDLE);
    assert_eq!(msg_status(&panel, "t1"), ToolStatus::Success);
    assert_eq!(msg_status(&panel, "t2"), ToolStatus::Error);
}

const THINKING_TEXT: &str = "a long chain of reasoning";
const TAIL_ROWS: usize = DEFAULT_THINKING_LINES;
const STEP_COUNT: usize = 10;
const HIGHLIGHTED_CODE: &str = "fn main() {}";
const HIGHLIGHT_DEADLINE: Duration = Duration::from_secs(60);

/// Only `view` advances a typewriter, and thinking collapsed to its header
/// never draws the text, so its reveal can never finish. Believing it would
/// hold the loop at full frame rate for as long as the model reasons.
#[test_case(ThinkingLines::Never   => Cadence::SMOOTH ; "expanded_thinking_reveals")]
#[test_case(ThinkingLines::Tail(3) => Cadence::SMOOTH ; "the_tail_reveals")]
#[test_case(ThinkingLines::Tail(0) => Cadence::IDLE   ; "header_only_reveals_nothing")]
fn thinking_animates_only_while_it_is_on_screen(thinking_lines: ThinkingLines) -> Cadence {
    let mut panel = thinking_panel(thinking_lines);

    panel.thinking_delta(THINKING_TEXT);

    assert!(
        panel.streaming_thinking.is_animating(),
        "the typewriter is mid-reveal, it just has nowhere to draw"
    );
    panel.cadence()
}

/// A waiting tool used to claim the whole screen was animating, which is what
/// pinned the loop at full frame rate. It draws one spinner glyph, so the
/// glyph rate is all it may ask for. Text arriving beside it earns the smooth
/// budget.
#[test_case(false => Cadence::SPINNER ; "waiting_tool_only_spins")]
#[test_case(true  => Cadence::SMOOTH  ; "streaming_text_beside_it_wins")]
fn cadence_while_a_tool_is_in_progress(text_streaming: bool) -> Cadence {
    let mut panel = panel_with_tools(&[("t1", BASH_TOOL_NAME)]);
    if text_streaming {
        panel.text_delta("an answer arriving while the tool still runs");
    }
    assert_eq!(
        panel.in_progress_count(),
        1,
        "the spinner source has to be live or this proves nothing"
    );
    panel.cadence()
}

/// Without the `show_idle_splash` gate the splash keeps asking for smooth
/// frames for the rest of the session, long after the first message pushed it
/// off screen.
#[test]
fn splash_stops_driving_cadence_once_a_message_exists() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    assert_eq!(
        panel.cadence(),
        Cadence::SMOOTH,
        "the starfield drifts while the splash is the only thing drawn"
    );

    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_done(done("t1"));

    assert_eq!(panel.cadence(), Cadence::IDLE, "the splash is gone");
}

/// `drain_highlights` moved out of `view`, so `tick` is the only thing feeding
/// the worker now. The wait is the worker's own round trip, not a sleep: the
/// loop ends the moment the result lands, and the deadline only turns a broken
/// drain into a failure instead of a hang.
#[test]
fn tick_drains_the_highlight_worker() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(ToolOutput::ReadCode {
            path: "file.rs".into(),
            start_line: 1,
            lines: vec![HIGHLIGHTED_CODE.into()],
            total_lines: 1,
            instructions: None,
        }),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);

    let deadline = Instant::now() + HIGHLIGHT_DEADLINE;
    while panel.tick() == Dirty::NO {
        assert!(
            Instant::now() < deadline,
            "a highlighted tool stays unstyled until some unrelated repaint"
        );
        std::thread::yield_now();
    }

    assert!(
        seg_text(&panel, "t1").contains(HIGHLIGHTED_CODE),
        "the applied result replaces the highlight range in place"
    );
}

#[test]
fn new_tool_after_in_place_update() {
    let mut panel = panel_with_tools(&[("t1", "bash")]);
    rebuild(&mut panel);
    panel.tool_output("t1", "streaming data");

    panel.tool_start(start("t2", "read"));
    rebuild(&mut panel);

    assert!(seg_text(&panel, "t1").contains("streaming data"));
    assert!(has_seg(&panel, "t2"));
}

#[test]
fn tool_done_after_cancel_in_progress_does_not_underflow() {
    let mut panel = panel_with_tools(&[("t1", "bash"), ("t2", "read")]);
    panel.cancel_in_progress();
    assert_eq!(panel.in_progress_count(), 0);

    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "bash".into(),
        output: Arc::new(ToolOutput::Plain("late".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    assert_eq!(panel.in_progress_count(), 0);
    assert_eq!(msg_status(&panel, "t1"), ToolStatus::Success);
}

#[test]
fn selection_freezes_viewport_during_auto_scroll() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"a\n".repeat(30));
    render(&mut panel, 80, 10);
    assert!(panel.auto_scroll);
    let scroll_before = panel.scroll;
    assert!(scroll_before > ScrollPos::default());

    panel.streaming_text.set_buffer(&"a\n".repeat(35));
    render_sel(&mut panel, 80, 10, true);
    assert_eq!(panel.scroll, scroll_before);
    assert!(panel.auto_scroll);

    render_sel(&mut panel, 80, 10, false);
    assert!(panel.scroll > scroll_before);
    assert!(panel.auto_scroll);
}

fn seg_search(panel: &MessagesPanel, tool_id: &str) -> String {
    let idx = panel
        .cache
        .segments()
        .iter()
        .position(|s| s.tool_id.as_deref() == Some(tool_id))
        .unwrap();
    panel.segment_search_texts().swap_remove(idx)
}

#[test]
fn search_text_grep_result_includes_structured_output() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "grep"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "grep".into(),
        output: Arc::new(grep_output(2)),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);
    let text = seg_search(&panel, "t1");
    assert!(text.contains("0.rs:") && text.contains("1.rs:"));
}

#[test]
fn search_text_diff_output_includes_hunks() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "edit"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "edit".into(),
        output: Arc::new(ToolOutput::Diff {
            path: "src/main.rs".into(),
            before: "old\n".into(),
            after: "new\n".into(),
            summary: "1 edit".into(),
        }),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);
    let text = seg_search(&panel, "t1");
    assert!(text.contains("- old") && text.contains("+ new"));
}

#[test]
fn search_text_bash_with_code_input() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    bash_code_start(&mut panel, "t1", "echo hello");
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("hello".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);
    let text = seg_search(&panel, "t1");
    assert!(text.contains("echo hello") && text.contains("hello"));
}

#[test]
fn search_text_instruction_segment_indexes_its_own_blocks() {
    const PATH: &str = "agents.md";
    const BODY: &str = "follow style guide";

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(read_code_with_instructions(vec![InstructionBlock {
            path: PATH.into(),
            content: BODY.into(),
        }])),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);

    let text = seg_search(&panel, &segment::instruction_id("t1"));
    assert!(
        text.starts_with(&format!("load> {PATH}")),
        "the instruction segment searches under its own header, got: {text}"
    );
    assert!(text.contains(BODY), "got: {text}");
    assert!(
        !seg_search(&panel, "t1").contains(BODY),
        "the parent tool renders the code, not the instructions it carried"
    );
}

#[test_case("fix src/__init__.py" ; "underscores")]
#[test_case("--- a/x\n+++ b/x\n- old\n+ new" ; "pasted_diff")]
#[test_case("    indented\n# not a heading" ; "indentation_and_hash")]
fn user_message_shows_as_typed(text: &str) {
    let message = DisplayMessage::new(DisplayRole::User, text.into());
    let rows: Vec<String> = build_message_lines(
        &message,
        &user_style(),
        maki_config::ClockFormat::Hour24,
        VIEW_WIDTH,
        VIEW_WIDTH,
    )
    .iter()
    .map(|row| row.to_string())
    .collect();
    assert_eq!(rows.join("\n"), text);
}

#[test]
fn search_text_includes_role_label() {
    let md = "# Heading\n\nSome **bold** text";
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, "hello".into()));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, md.into()));
    panel.push(DisplayMessage::new(DisplayRole::Thinking, "hmm".into()));
    rebuild(&mut panel);
    let texts = panel.segment_search_texts();
    assert_eq!(texts[0], "❯ hello");
    assert_eq!(texts[2], format!("{ASSISTANT_MARKER}{md}"));
    assert_eq!(texts[4], format!("{ASSISTANT_MARKER}thinking> hmm"));
}

#[test]
fn user_message_renders_with_user_bg_and_chevron() {
    crate::theme::set(crate::theme::load_by_name("dracula").unwrap());
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, "my query".into()));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, "answer".into()));
    let terminal = render(&mut panel, 80, 24);
    let buf = terminal.backend().buffer();

    let user_bg = crate::theme::current().user_bg.bg;
    assert!(user_bg.is_some(), "user_bg should have a background color");

    assert!(panel.cache.get(0).unwrap().is_user);

    let chevron_cell = buf.cell((1, 0)).unwrap();
    assert_eq!(chevron_cell.symbol(), "❯");
    assert_eq!(chevron_cell.style().bg, user_bg);

    let text_cell = buf.cell((3, 0)).unwrap();
    assert_eq!(text_cell.symbol(), "m");
    assert_eq!(text_cell.style().bg, user_bg);

    let trailing_cell = buf.cell((50, 0)).unwrap();
    assert_eq!(trailing_cell.style().bg, user_bg);

    let spacer_cell = buf.cell((1, 1)).unwrap();
    assert_ne!(spacer_cell.style().bg, user_bg);

    let assistant_cell = buf.cell((1, 2)).unwrap();
    assert_ne!(assistant_cell.style().bg, user_bg);
}

#[test_case(0 ; "today")]
#[test_case(2 ; "past_date")]
fn user_clock_is_above_the_tinted_prompt(days_ago: u64) {
    const PROMPT: &str = "my query";
    let mut panel = panel_with_tools(&[]);
    const DAY_MS: u64 = 86_400_000;
    let stamp = jiff::Timestamp::now().as_millisecond() as u64 - days_ago * DAY_MS;
    let mut msg = DisplayMessage::new(DisplayRole::User, PROMPT.into());
    msg.created_at = Some(stamp);
    panel.push(msg);
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let clock = format_message_timestamp(stamp, panel.clock_format);
    assert_eq!(clock.contains('-'), days_ago > 0);
    assert_eq!(row_of(&terminal, &format!("{clock}{DIVIDER_TAIL}")), 1);
    assert_eq!(row_of(&terminal, PROMPT), 3);
    assert!(
        style_of(&terminal, PROMPT)
            .add_modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(
        terminal.backend().buffer()[(1, 1)].fg,
        theme::current().user.fg.unwrap()
    );
    assert_eq!(buffer_text(&terminal).matches(&clock).count(), 1);
}

#[test_case("compact tools模式，流式接收", "compact tools模", "式，流式接收" ; "mixed_chinese_and_english")]
#[test_case("compact tools👩‍💻继续", "compact tools👩‍💻", "继续" ; "emoji_at_boundary")]
#[test_case("compact tools模  继续", "compact tools模", "  继续" ; "spaces_at_boundary")]
#[test_case("line one\nline two", "line one", "line two" ; "multiline")]
fn user_message_wraps_at_full_body_width(text: &str, head: &str, tail: &str) {
    let mut panel = panel_with_tools(&[]);
    let mut msg = DisplayMessage::new(DisplayRole::User, text.into());
    msg.timestamp = Some("6:52 PM".into());
    panel.push(msg);
    let width = head.cell_width() + GUTTER_COLS + 2;
    let expected = Buffer::with_lines([format!(" ❯ {head} "), format!("   {tail}")]);
    let terminal = render(&mut panel, width, VIEW_HEIGHT);
    let buffer = terminal.backend().buffer();
    let start = row_of(&terminal, USER_MARKER_TEXT);
    for y in 0..expected.area.height {
        for x in 0..width {
            assert_eq!(buffer[(x, y + start)].symbol(), expected[(x, y)].symbol());
        }
    }
}

#[test_case(false ; "live")]
#[test_case(true ; "already_flushed")]
fn turn_dividers_keep_one_blank_row_on_each_side_on_resize(flush_first: bool) {
    const PROMPT: &str = "ask";
    const REPLY: &str = "done";
    const ELAPSED: Duration = Duration::from_secs(84);
    let mut panel = panel_with_tools(&[]);
    panel.clock_format = ClockFormat::Hour24;
    let now = jiff::Timestamp::now().as_millisecond() as u64;
    let mut msg = DisplayMessage::new(DisplayRole::User, PROMPT.into());
    msg.timestamp = Some("12:34:56".into());
    panel.push(msg);
    panel.streaming_text.set_buffer(REPLY);
    if flush_first {
        panel.flush();
    }
    let live = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let prompt_row = row_of(&live, PROMPT);
    let reply_row = row_of(&live, REPLY) + 2;
    assert_eq!(reply_row, prompt_row + 4);
    assert_eq!(buffer_text(&live).matches(DIVIDER_ACCENT).count(), 1);
    panel.flush();
    assert!(panel.finish_reply(Some(now), Some(ELAPSED)));
    const CLOCK_ONLY_WIDTH: u16 = 18;
    for width in [VIEW_WIDTH, CLOCK_ONLY_WIDTH, 8, GROUP_RESIZE_WIDE] {
        let terminal = render(&mut panel, width, VIEW_HEIGHT);
        let text = buffer_text(&terminal);
        assert_eq!(row_of(&terminal, PROMPT), prompt_row);
        assert_eq!(row_of(&terminal, REPLY), reply_row);
        let rows: Vec<_> = text.lines().collect();
        let dividers = [prompt_row, reply_row].map(|body| {
            let row = usize::from(body - 2);
            assert!(rows[row - 1].trim().is_empty(), "{text}");
            assert!(rows[row].contains(DIVIDER_ACCENT), "{text}");
            assert!(rows[row + 1].trim().is_empty(), "{text}");
            rows[row]
        });
        let tail_col = |line: &str| line.split_once(DIVIDER_TAIL).map(|(s, _)| s.cell_width());
        assert_eq!(tail_col(dividers[0]), tail_col(dividers[1]));
        assert_eq!(dividers[1].contains("1m24s · "), width >= VIEW_WIDTH);
        assert_eq!(
            dividers[1].contains(DIVIDER_TAIL),
            width >= CLOCK_ONLY_WIDTH
        );
        assert_eq!(
            terminal.backend().buffer()[(1, reply_row - 2)].fg,
            theme::current().assistant_prefix.fg.unwrap()
        );
    }
    let area = Rect::new(0, 0, GROUP_RESIZE_WIDE, VIEW_HEIGHT);
    let sel = make_sel(
        &panel,
        area,
        (prompt_row.into(), 0),
        (reply_row.into(), VIEW_WIDTH),
    );
    assert_eq!(
        panel.extract_selection_text(&sel, area),
        format!("{PROMPT}\n\n{REPLY}")
    );
}

#[test]
fn turn_divider_reuses_a_blank_first_row_when_the_gutter_is_hidden() {
    const BODY: &str = "ok";
    let mut panel = panel_with_tools(&[]);
    let mut msg = DisplayMessage::new(DisplayRole::User, format!(" \n{BODY}"));
    msg.created_at = Some(0);
    panel.push(msg);
    let terminal = render(&mut panel, GUTTER_COLS + 2, VIEW_HEIGHT);
    assert_eq!(row_of(&terminal, BODY), row_of(&terminal, "━") + 2);
}

#[test_case(DisplayRole::User ; "prompt")]
#[test_case(DisplayRole::Assistant ; "reply")]
fn turn_divider_reuses_a_blank_row_at_the_end_of_tool_output(role: DisplayRole) {
    const ID: &str = "call";
    const OUTPUT: &str = "tool result";
    const BODY: &str = "next message";
    let mut panel = panel_with_tools(&[(ID, BASH_TOOL_NAME)]);
    panel.tool_done(done(ID));
    let mut msg = DisplayMessage::new(role, format!("\n{BODY}"));
    msg.created_at = Some(0);
    panel.push(msg);

    for trailing in [Some("  "), None, Some("")] {
        let mut lines = vec![snap_line(OUTPUT)];
        lines.extend(trailing.map(snap_line));
        panel.tool_snapshot(ID, BufferSnapshot::from_arc(Arc::new(lines)), None);
        let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
        let divider = row_of(&terminal, DIVIDER_ACCENT);
        assert_eq!(divider, row_of(&terminal, OUTPUT) + 2);
        assert_eq!(row_of(&terminal, BODY), divider + 2);
    }
}

#[test_case(false ; "expanded")]
#[test_case(true ; "compact")]
fn long_reply_only_marks_the_start_after_tool_progress(compact: bool) {
    const PROGRESS: &str = "checking";
    const REPLY: &str = "result";
    const LAST: &str = "last line";
    const ID: &str = "t1";
    let mut panel = panel_with_tools(&[]);
    panel.compact_tools = compact;
    panel.text_delta(PROGRESS);
    panel.tool_start(start(ID, BASH_TOOL_NAME));
    panel.tool_done(done(ID));
    panel.text_delta(&format!(
        "{REPLY}\n{}{LAST}",
        "body\n".repeat(usize::from(VIEW_HEIGHT))
    ));
    panel.flush();
    assert!(panel.finish_reply(Some(0), None));
    let bottom = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&bottom).contains(LAST));
    assert!(!buffer_text(&bottom).contains(DIVIDER_ACCENT));
    panel.scroll_to_top();
    let top = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(row_of(&top, DIVIDER_ACCENT) + 2, row_of(&top, REPLY));
    assert!(
        style_of(&top, PROGRESS)
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert!(!style_of(&top, REPLY).add_modifier.contains(Modifier::DIM));
}

#[test]
fn theme_switch_recolors_compact_title_and_prompt_progress() {
    const ID: &str = "call";
    let mut panel = panel_with_tools(&[]);
    panel.compact_tools = true;
    panel.tool_start(start(ID, BASH_TOOL_NAME));
    panel.tool_done(done(ID));
    panel.text_delta("finished");
    panel.set_prompt_progress(Some(PromptProgress {
        processed: 2,
        cache: 1,
        total: 4,
    }));

    for name in ["dracula", "ayu_light", "system"] {
        let mut picker = ThemePicker::new();
        picker.open();
        picker.handle_paste(name);
        assert_eq!(theme::current_theme_name(), name);
        let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
        let theme = theme::current();
        let title = style_of(&terminal, "Worked for");
        assert_eq!(title.fg, Some(theme.foreground), "{name}");
        assert_eq!(
            title.bg,
            Some(theme.tool_bg.bg.unwrap_or(Color::Reset)),
            "{name}"
        );

        let buf = terminal.backend().buffer();
        let row = row_of(&terminal, "Processing");
        let mut colors = (0..buf.area.width)
            .map(|x| &buf[(x, row)])
            .filter(|cell| cell.symbol() == "━")
            .map(|cell| cell.fg);
        assert_eq!(colors.next(), theme.tool_success.fg, "{name}");
        assert_eq!(colors.next_back(), theme.status_dim.fg, "{name}");
    }
}

#[test_case(false, "output" ; "standalone_tool")]
#[test_case(true, "Worked for" ; "compact_group")]
fn progress_and_tools_dim_together_when_reply_finishes(compact: bool, label: &str) {
    const ID: &str = "call";
    const PROGRESS: &str = "checking";
    const REPLY: &str = "finished";
    let mut panel = panel_with_tools(&[]);
    panel.compact_tools = compact;
    panel.push(DisplayMessage::new(DisplayRole::User, FIRST_TEXT.into()));
    panel.text_delta(PROGRESS);
    panel.tool_start(start(ID, BASH_TOOL_NAME));
    let running = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(
        !style_of(&running, PROGRESS)
            .add_modifier
            .contains(Modifier::DIM)
    );
    panel.tool_done(done(ID));
    panel.text_delta(REPLY);
    let streaming = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    panel.flush();
    let before = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(panel.finish_reply(Some(0), None));
    let after = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    for text in [PROGRESS, label] {
        let style = style_of(&streaming, text);
        assert!(!style.add_modifier.contains(Modifier::DIM));
        assert_eq!(style_of(&before, text), style);
        assert_eq!(style_of(&after, text), style.add_modifier(Modifier::DIM));
    }
    for text in [FIRST_TEXT, REPLY] {
        assert_eq!(style_of(&after, text), style_of(&before, text));
    }
    if compact {
        assert!(style_of(&after, "✓").add_modifier.contains(Modifier::DIM));
        assert_eq!(style_of(&after, "1 tool"), style_of(&before, "1 tool"));
    }
}

#[test]
fn replayed_reply_dims_scope_and_hidden_steps_only_in_its_turn() {
    const ID: &str = "scope";
    const STEPS: &str = "checking";
    const OUTCOME: &str = "verified";
    const REPLY: &str = "answer";
    let mut panel = compact_panel();
    let mut messages = vec![
        DisplayMessage::new(DisplayRole::Assistant, FIRST_TEXT.into()),
        DisplayMessage::new(DisplayRole::User, FOLLOW_UP_TEXT.into()),
    ];
    messages.extend(replayed_scope(ID, STEPS, OUTCOME));
    let mut reply = DisplayMessage::new(DisplayRole::Assistant, REPLY.into());
    reply.created_at = Some(0);
    messages.push(reply);
    panel.load_messages(messages);
    let area = view_area();
    let folded = render(&mut panel, area.width, area.height);
    for text in ["Scope", OUTCOME] {
        assert!(style_of(&folded, text).add_modifier.contains(Modifier::DIM));
    }
    for text in [FIRST_TEXT, FOLLOW_UP_TEXT, "╭", "▾", REPLY] {
        assert!(!style_of(&folded, text).add_modifier.contains(Modifier::DIM));
    }
    let show = scope_control(&folded, "▾");
    panel.handle_click(show.y, show.x, area);
    let expanded = render(&mut panel, area.width, area.height);
    assert!(
        style_of(&expanded, STEPS)
            .add_modifier
            .contains(Modifier::DIM)
    );
}

#[test_case("**first**", VIEW_WIDTH ; "markdown_and_image")]
#[test_case("**first**", 22 ; "wrapped_stats")]
#[test_case("", VIEW_WIDTH ; "image_only")]
fn reply_arrow_targets_its_own_finished_output(text: &str, width: u16) {
    const STATS: &str = "◷ 9.0s / 0.2s · ↑ 300 ↓ 125 · » 14 t/s · t₁ 1.0s · ⛁ 0%";
    let mut panel = panel_with_tools(&[]);
    let image = ImageSource::new(ImageMediaType::Png, Arc::from(PNG));
    panel.streaming_text.set_buffer(text);
    panel.flush();
    panel.push_reply(DisplayMessage::with_images(
        DisplayRole::Assistant,
        String::new(),
        vec![image.clone()],
    ));
    panel.push(DisplayMessage::new(DisplayRole::Notice, "unrelated".into()));
    assert!(panel.finish_reply(Some(0), None));
    panel.push(DisplayMessage::new(DisplayRole::ReplyStats, STATS.into()));
    panel.streaming_text.set_buffer("second");
    panel.flush();
    assert!(panel.finish_reply(Some(1), None));
    panel.push(DisplayMessage::new(DisplayRole::ReplyStats, STATS.into()));
    let terminal = render(&mut panel, width, VIEW_HEIGHT);
    let buf = terminal.backend().buffer();
    let area = panel.message_viewport(buf.area);
    let mut arrows = area
        .positions()
        .filter(|&pos| buf[pos].symbol() == OPEN_REPLY);
    let first = arrows.next().unwrap();
    let underlined = |panel: &mut MessagesPanel, pointer| {
        panel.hover_messages(pointer, buf.area);
        let terminal = render(panel, width, VIEW_HEIGHT);
        terminal.backend().buffer()[first]
            .modifier
            .contains(Modifier::UNDERLINED)
    };
    assert!(underlined(&mut panel, Some(first)));
    assert!(!underlined(
        &mut panel,
        Some(Position::new(first.x - 1, first.y))
    ));
    let reply = panel.reply_at(first, area).unwrap();
    assert_eq!(reply.markdown, text);
    assert_eq!(reply.images, [image]);
    assert!(
        panel
            .reply_at(Position::new(first.x - 1, first.y), area)
            .is_none()
    );
    let second = panel.reply_at(arrows.next().unwrap(), area).unwrap();
    assert_eq!(second.markdown, "second");
    assert!(second.images.is_empty());
    assert!(arrows.next().is_none());
}

#[test]
fn turn_stats_notice_renders_right_aligned_timestamp_for_today() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let now_ms = jiff::Timestamp::now().as_millisecond() as u64;
    let mut msg = DisplayMessage::new(
        DisplayRole::Notice,
        "◷ 1m15s / 0s · ↑ 1.1m ↓ 634 · » 8 t/s · t₁ 11s · ⛁ 97%".into(),
    );
    msg.created_at = Some(now_ms);
    panel.push(msg);
    let terminal = render(&mut panel, 80, 24);
    let buf = terminal.backend().buffer();

    let expected_ts = crate::clock::format_message_timestamp(now_ms, panel.clock_format);
    let row0: String = (0..buf.area.width)
        .filter_map(|x| buf.cell((x, 0)).map(|c| c.symbol()))
        .collect();

    assert!(row0.contains("◷ 1m15s / 0s · ↑ 1.1m ↓ 634 · » 8 t/s · t₁ 11s · ⛁ 97%"));
    assert!(row0.trim_end().ends_with(&expected_ts));
}

#[test]
fn turn_stats_notice_renders_date_and_time_for_past_date() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let past_ms =
        (jiff::Timestamp::now().as_millisecond() as u64).saturating_sub(2 * 86_400 * 1000);
    let mut msg = DisplayMessage::new(
        DisplayRole::Notice,
        "◷ 9.0s / 0.2s · ↑ 300 ↓ 125 · » 14 t/s · t₁ 1.0s · ⛁ 0%".into(),
    );
    msg.created_at = Some(past_ms);
    panel.push(msg);
    let terminal = render(&mut panel, 90, 24);
    let buf = terminal.backend().buffer();

    let expected_ts = crate::clock::format_message_timestamp(past_ms, panel.clock_format);
    assert!(
        expected_ts.contains('-'),
        "past date timestamp must contain year-month-day"
    );

    let row0: String = (0..buf.area.width)
        .filter_map(|x| buf.cell((x, 0)).map(|c| c.symbol()))
        .collect();

    assert!(row0.contains("◷ 9.0s / 0.2s · ↑ 300 ↓ 125 · » 14 t/s · t₁ 1.0s · ⛁ 0%"));
    assert!(row0.trim_end().ends_with(&expected_ts));
}

#[test]
fn set_tool_turn_usage_updates_exact_tool_and_keeps_annotation() {
    const MODEL: &str = "anthropic/claude-sonnet-4-20250514";
    const USAGE: &str = "1.2k↑ 345↓";

    let mut panel = panel_with_tools(&[("t1", "task"), ("t2", "task")]);
    panel.annotate_tool("t1", MODEL);

    panel.set_tool_turn_usage("t1", USAGE.into());

    assert_eq!(panel.tool_turn_usage("t1"), Some(USAGE));
    assert_eq!(panel.tool_turn_usage("t2"), None);
    assert_eq!(panel.messages[0].annotation.as_deref(), Some(MODEL));
}

#[test]
fn win_view_clamps_a_restored_offset_past_the_end() {
    const LINES: u16 = 15;
    const HEIGHT: u16 = 10;

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel
        .streaming_text
        .set_buffer(&"a\n".repeat(LINES as usize));
    render(&mut panel, 80, HEIGHT);

    panel.restore_scroll(
        ScrollPos {
            seg: usize::MAX,
            row: u16::MAX,
        },
        true,
    );

    let view = panel.win_view();
    assert_eq!(view.scroll_top, u32::from(LINES - HEIGHT));
    assert_eq!(view.line_count, u32::from(LINES));
    assert_eq!(view.height, HEIGHT);
    assert!(view.auto_scroll);
}

/// Enough follows the tall segment that the bottom pin does not clamp the
/// scroll position back into range on its own.
const TAIL_MSGS: usize = 20;
const WIDE: u16 = 200;

fn push_tail_msgs(panel: &mut MessagesPanel) {
    for i in 0..TAIL_MSGS {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("tail {i}"),
        ));
    }
}

fn top_row_text(terminal: &ratatui::Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    (0..buf.area.width)
        .filter_map(|x| buf.cell((x, 0)).map(|c| c.symbol()))
        .collect::<String>()
        .trim()
        .to_owned()
}

fn assert_scroll_draws(panel: &MessagesPanel, terminal: &ratatui::Terminal<TestBackend>) {
    let scroll = panel.scroll;
    let height = panel
        .cache
        .get(scroll.seg)
        .map_or(0, |s| s.height(WIDE - 1));
    assert!(
        scroll.row < height,
        "{scroll:?} sits past the {height} rows of its segment"
    );
    assert!(
        !top_row_text(terminal).is_empty(),
        "the top of the viewport drew nothing"
    );
}

/// A segment can shrink under a stored scroll row: re-wrapping it wider is one
/// way, collapsing it back to a header is another. `Layout` reads a row past a
/// segment's end as "nothing left here" while `RenderCursor` carries the excess
/// into every segment below it, so leaving the row out of range draws an empty
/// transcript that only scrolling down escapes.
#[test]
fn a_wider_wrap_keeps_the_scroll_inside_its_segment() {
    const NARROW: u16 = 40;
    const HEIGHT: u16 = 10;
    const LINES: usize = 60;
    const LINE_WIDTH: usize = 150;
    /// Deep into the tall segment, but short of the messages that follow it.
    const DEEP_SCROLL: i32 = -200;

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let text = (0..LINES)
        .map(|i| format!("line{i:02} {}", "w".repeat(LINE_WIDTH)))
        .collect::<Vec<_>>()
        .join("\n");
    panel.push(DisplayMessage::new(DisplayRole::Assistant, text));
    push_tail_msgs(&mut panel);
    render(&mut panel, NARROW, HEIGHT);
    panel.scroll_to_top();
    render(&mut panel, NARROW, HEIGHT);
    panel.scroll(DEEP_SCROLL);
    render(&mut panel, NARROW, HEIGHT);

    let terminal = render(&mut panel, WIDE, HEIGHT);
    assert_scroll_draws(&panel, &terminal);
}

#[test]
fn collapsing_a_tool_keeps_the_scroll_inside_its_segment() {
    const HEIGHT: u16 = 24;
    const OUTPUT_LINES: usize = 400;
    const DEEP_SCROLL: i32 = -300;

    let mut panel = panel_with_long_tool(OUTPUT_LINES);
    push_tail_msgs(&mut panel);
    let area = Rect::new(0, 0, WIDE, HEIGHT);
    assert!(panel.toggle_at(area.y, area), "expand");
    render(&mut panel, WIDE, HEIGHT);
    panel.scroll_to_top();
    render(&mut panel, WIDE, HEIGHT);
    panel.scroll(DEEP_SCROLL);
    render(&mut panel, WIDE, HEIGHT);

    assert!(panel.toggle_at(area.y, area), "collapse");
    let terminal = render(&mut panel, WIDE, HEIGHT);
    assert_scroll_draws(&panel, &terminal);
}
/// `scroll` clamps as it moves, so an overscroll banks no rows: the wheel
/// answers on the first tick back up instead of eating three dead ones.
#[test]
fn overscrolling_down_banks_no_rows() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"a\n".repeat(15));
    render(&mut panel, 80, 10);
    let bottom = panel.scroll;

    panel.scroll(-3);
    assert_eq!(panel.scroll, bottom, "there is nothing below the bottom");

    panel.scroll(1);
    assert_eq!(
        panel.scroll,
        ScrollPos {
            row: bottom.row - 1,
            ..bottom
        }
    );
}

#[test]
fn tool_start_upgrades_pending_in_place() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_pending("t1".into(), "bash");
    assert_eq!(panel.messages.len(), 1);
    assert_eq!(panel.in_progress_count(), 1);

    let mut event = start("t1", BASH_TOOL_NAME);
    event.annotation = Some("note".into());
    panel.tool_start(event);

    assert_eq!(panel.messages.len(), 1);
    assert_eq!(panel.in_progress_count(), 1);
    assert_eq!(panel.messages[0].text, "t1");
    assert_eq!(panel.messages[0].annotation.as_deref(), Some("note"));
}

fn chat_item(
    id: &str,
    label: &str,
    title: &str,
    status: ChatItemStatus,
    detail: Option<&str>,
) -> ChatItem {
    ChatItem {
        id: id.into(),
        label: label.into(),
        title: title.into(),
        status,
        detail: detail.map(str::to_owned),
    }
}

/// A closing call carries the label and, without a detail, the new title, so a
/// finished row never keeps its stale progress text or its old label.
#[test]
fn a_closed_plugin_item_updates_label_and_text() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.plugin_item_start(&chat_item(
        "job-1",
        "monitor",
        "cargo test",
        ChatItemStatus::Running,
        None,
    ));
    panel.plugin_item_finish(&chat_item(
        "job-1",
        "ci",
        "cargo test done",
        ChatItemStatus::Done,
        None,
    ));

    assert_eq!(panel.messages.len(), 1);
    let DisplayRole::PluginItem(role) = &panel.messages[0].role else {
        panic!("expected a plugin item row");
    };
    assert_eq!(role.status, ChatItemStatus::Done);
    assert_eq!(&*role.name, "ci", "the label follows the closing call");
    assert_eq!(
        panel.messages[0].text, "cargo test done",
        "the title replaces the progress text without a detail"
    );

    panel.plugin_item_finish(&chat_item(
        "job-1",
        "ci",
        "cargo test done",
        ChatItemStatus::Failed,
        Some("exit 1"),
    ));
    let DisplayRole::PluginItem(role) = &panel.messages[0].role else {
        panic!("expected a plugin item row");
    };
    assert_eq!(role.status, ChatItemStatus::Failed);
    assert_eq!(
        panel.messages[0].text, "exit 1",
        "a detail wins over the title"
    );
}

#[test]
fn stream_reset_clears_streaming_and_fails_tools() {
    let mut panel = panel_with_tools(&[("t1", "bash")]);
    panel.streaming_thinking.set_buffer("partial thinking");
    panel.streaming_text.set_buffer("partial text");
    rebuild(&mut panel);

    panel.stream_reset();

    assert!(panel.streaming_thinking.is_empty());
    assert!(panel.streaming_text.is_empty());
    assert_eq!(panel.in_progress_count(), 0);
    assert_eq!(msg_status(&panel, "t1"), ToolStatus::Error);
}

/// Selections live per segment, so the tests that think in document rows
/// convert through the same walker the panel uses.
fn doc_at(panel: &MessagesPanel, row: u32, col: u16) -> DocPos {
    let pos = panel.layout().at_row(row);
    DocPos {
        seg: pos.seg,
        row: pos.row,
        col,
    }
}

fn seg_start_row(panel: &MessagesPanel, seg: usize) -> u32 {
    panel.layout().doc_row(ScrollPos { seg, row: 0 })
}

fn make_sel(
    panel: &MessagesPanel,
    area: Rect,
    anchor: (u32, u16),
    cursor: (u32, u16),
) -> Selection {
    let mut sel = Selection::start(
        doc_at(panel, anchor.0, anchor.1),
        area,
        SelectionZone::Messages,
    );
    sel.update(doc_at(panel, cursor.0, cursor.1));
    sel
}

fn panel_with_msgs(texts: &[&str], width: u16, height: u16) -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for &text in texts {
        panel.push(DisplayMessage::new(DisplayRole::Assistant, text.into()));
    }
    render(&mut panel, width, height);
    panel
}

#[test]
fn extract_partial_column_selection() {
    let mut panel = panel_with_msgs(&["Hello world"], 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let world_start = 1 + GUTTER_COLS + "Hello ".len() as u16;
    let sel = make_sel(&panel, area, (0, world_start), (0, world_start + 4));
    let text = panel.extract_selection_text(&sel, area);
    assert_eq!(text, "world");
}

#[test]
fn extract_skips_out_of_range_segments() {
    let mut panel = panel_with_msgs(&["seg0", "seg1", "seg2"], 80, 24);
    let mid = panel.layout().total_rows() / 2;
    let area = Rect::new(0, 0, 80, 24);
    let sel = make_sel(&panel, area, (mid, 0), (mid, 79));
    let text = panel.extract_selection_text(&sel, area);
    assert!(text.contains("seg1"));
    assert!(!text.contains("seg0"));
    assert!(!text.contains("seg2"));
}

#[test]
fn extract_off_screen_rows_via_temp_buffer() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let text = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    panel.push(DisplayMessage::new(DisplayRole::Assistant, text));
    render(&mut panel, 80, 5);

    let total = panel.layout().total_rows();
    assert!(total > 5, "content must exceed viewport");
    let sel_area = Rect::new(0, 0, 80, total as u16);
    let sel = make_sel(&panel, sel_area, (1, 0), (total - 1, 79));

    let extracted = panel.extract_selection_text(&sel, sel_area);
    assert!(!extracted.contains("line 0"), "first line excluded");
    assert!(extracted.contains("line 1") && extracted.contains("line 19"));
}

#[test]
fn extract_mixed_fully_enclosed_and_partial() {
    let mut panel = panel_with_msgs(&["full segment", "partial here"], 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let seg1_start = seg_start_row(&panel, 2);
    let partial_end = 1 + GUTTER_COLS + "partial".len() as u16 - 1;
    let sel = make_sel(&panel, area, (0, 0), (seg1_start, partial_end));
    let text = panel.extract_selection_text(&sel, area);
    assert!(text.contains("full segment"));
    assert!(text.contains("partial"));
}

#[test_case(&["line-0\nline-1\nline-2\nline-3"], "line-0", "line-3" ; "single_segment")]
#[test_case(&["seg-A-text", "seg-B-text"],      "seg-A-text", "seg-B-text" ; "across_segments")]
fn extract_partial_col_symmetric(msgs: &[&str], expect_start: &str, expect_end: &str) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for &text in msgs {
        panel.push(DisplayMessage::new(DisplayRole::Assistant, text.into()));
    }
    render(&mut panel, 80, 24);
    let total = panel.layout().total_rows();
    let area = Rect::new(0, 0, 80, 24);
    let down = make_sel(&panel, area, (0, GUTTER_COLS), (total - 1, 79));
    let up = make_sel(&panel, area, (total - 1, 79), (0, GUTTER_COLS));
    let text_down = panel.extract_selection_text(&down, area);
    let text_up = panel.extract_selection_text(&up, area);
    assert!(text_down.contains(expect_start));
    assert!(text_down.contains(expect_end));
    assert_eq!(text_down, text_up, "direction should not affect result");
}

#[test_case("```\n{L}\n```", (0, 1)  ; "wrapped_code_block")]
#[test_case("short\n{L}",   (0, 0)  ; "wrapped_long_line")]
fn extract_wrapped_no_soft_breaks(template: &str, anchor: (u32, u16)) {
    let long = "x".repeat(200);
    let msg = template.replace("{L}", &long);
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::Assistant, msg));
    render(&mut panel, 40, 30);
    let total = panel.layout().total_rows();
    let area = Rect::new(0, 0, 40, 30);
    let sel = make_sel(&panel, area, anchor, (total - 1, 39));
    let text = panel.extract_selection_text(&sel, area);
    assert!(
        text.contains(&long),
        "wrapped line must be copied without newlines: {text:?}"
    );
}

#[test]
fn extract_partial_last_line_truncated() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(
        DisplayRole::Assistant,
        "first\nABCDEFGHIJKLMNOP".into(),
    ));
    render(&mut panel, 80, 24);
    let total = panel.layout().total_rows();
    let area = Rect::new(0, 0, 80, 24);
    let sel = make_sel(&panel, area, (0, 0), (total - 1, 1 + GUTTER_COLS + 3));
    let text = panel.extract_selection_text(&sel, area);
    assert_eq!(text.lines().last().unwrap(), "ABCD");
}

fn panel_with_long_tool(line_count: usize) -> MessagesPanel {
    let body = (0..line_count)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(ToolStartEvent {
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        summary: "cmd".into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
    });
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain(body.into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    render(&mut panel, 80, 24);
    panel
}

#[test]
fn toggle_expand_collapse_truncated_tool() {
    let mut panel = panel_with_long_tool(200);
    let area = Rect::new(0, 0, 80, 24);
    assert!(seg_text(&panel, "t1").contains("click to expand"));

    assert!(panel.toggle_at(area.y, area));
    render(&mut panel, 80, 24);
    assert!(!seg_text(&panel, "t1").contains("click to expand"));

    assert!(panel.toggle_at(area.y, area));
    render(&mut panel, 80, 24);
    assert!(seg_text(&panel, "t1").contains("click to expand"));
}

#[test]
fn extract_selection_copies_visible_content_only() {
    let mut panel = panel_with_long_tool(200);
    let area = Rect::new(0, 0, 80, 24);
    let total = panel.layout().total_rows();
    let sel = make_sel(&panel, area, (0, 0), (total - 1, 79));
    let text = panel.extract_selection_text(&sel, area);
    assert!(
        !text.contains("line 50"),
        "truncated line should not be copied"
    );
}

/// A segment far above the viewport is never reflowed, so its lines stay
/// wrapped for the old width. The copy path must still yield the whole
/// message: sizing the buffer from a height measured at another width used to
/// clip every off-screen line it copied.
#[test]
fn copy_after_resize_keeps_offscreen_text() {
    const MSGS: usize = 30;
    let body = "x".repeat(60);

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for i in 0..MSGS {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("m{i:02}{body}"),
        ));
    }
    render(&mut panel, 80, 10);
    render(&mut panel, 40, 10);

    let area = Rect::new(0, 0, 40, 10);
    let sel = make_sel(&panel, area, (0, 0), (panel.layout().total_rows() - 1, 39));

    let text = panel.extract_selection_text(&sel, area);
    assert!(
        text.contains(&format!("m00{body}")),
        "off-screen message was truncated in the copy: {text:?}"
    );
}

#[test]
fn toggle_returns_false_for_non_expandable() {
    let mut panel = panel_with_long_tool(3);
    let area = Rect::new(0, 0, 80, 24);
    assert!(!panel.toggle_at(area.y, area));
}

fn panel_with_grep_tool(match_count: usize) -> MessagesPanel {
    let entries = vec![GrepFileEntry {
        path: "src/main.rs".into(),
        groups: (1..=match_count)
            .map(|i| GrepMatchGroup::single(i, format!("match_{i}")))
            .collect(),
    }];
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(ToolStartEvent {
        id: "t1".into(),
        tool: GREP_TOOL_NAME.into(),
        summary: "grep pattern".into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
    });
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: GREP_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::GrepResult { entries }),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    render(&mut panel, 80, 24);
    panel
}

#[test]
fn toggle_expand_collapse_grep_tool() {
    let mut panel = panel_with_grep_tool(8);
    let area = Rect::new(0, 0, 80, 24);
    assert!(seg_text(&panel, "t1").contains("click to expand"));

    assert!(panel.toggle_at(area.y, area));
    render(&mut panel, 80, 24);
    assert!(!seg_text(&panel, "t1").contains("click to expand"));

    assert!(panel.toggle_at(area.y, area));
    render(&mut panel, 80, 24);
    assert!(seg_text(&panel, "t1").contains("click to expand"));
}

pub(super) fn buffer_text(terminal: &ratatui::Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if let Some(cell) = buf.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
        text.push('\n');
    }
    text
}

#[test]
fn streaming_with_cached_segments_shows_end_on_auto_scroll() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        "a\n".repeat(20).trim().into(),
    ));
    panel.streaming_text.set_buffer(
        &(0..50)
            .map(|i| format!("stream_{i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );

    let terminal = render(&mut panel, 80, 10);
    assert!(panel.auto_scroll);

    let screen = buffer_text(&terminal);
    assert!(screen.contains("stream_49"), "should show end");
    assert!(!screen.contains("stream_0 "), "should not show beginning");
}

#[test]
fn search_text_includes_truncated_bash_output() {
    let full_output = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    bash_code_start(&mut panel, "t1", "echo lines");
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain(full_output.clone().into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);
    assert!(seg_search(&panel, "t1").contains(&full_output));
}

fn instruction_blocks() -> Vec<InstructionBlock> {
    vec![InstructionBlock {
        path: "agents.md".into(),
        content: "follow style guide".into(),
    }]
}

fn read_code_with_instructions(blocks: Vec<InstructionBlock>) -> ToolOutput {
    ToolOutput::ReadCode {
        path: "file.rs".into(),
        start_line: 1,
        lines: vec!["fn main() {}".into()],
        total_lines: 1,
        instructions: Some(blocks),
    }
}

fn prev_segment_is_spacer(panel: &MessagesPanel, tool_id: &str) -> bool {
    let idx = panel.cache.find_by_tool_id(tool_id).unwrap();
    panel.cache.get(idx - 1).unwrap().tool_id.is_none()
}

fn done_with_instructions(id: &str) -> ToolDoneEvent {
    ToolDoneEvent {
        call: None,
        id: id.into(),
        tool: "read".into(),
        output: Arc::new(read_code_with_instructions(instruction_blocks())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    }
}

fn scrolled_tool(panel: &MessagesPanel) -> Option<&str> {
    panel.cache.get(panel.scroll.seg)?.tool_id.as_deref()
}

/// Without this, a tool finishing beside slower siblings pulls the scroll off
/// the segment the user parked it on.
#[test]
fn a_late_instruction_segment_keeps_the_scroll_on_its_segment() {
    const HEIGHT: u16 = 10;
    const SLOW_TOOL: &str = "t2";

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_start(start(SLOW_TOOL, BASH_TOOL_NAME));
    push_tail_msgs(&mut panel);
    render(&mut panel, 80, HEIGHT);

    let target = panel.cache.find_by_tool_id(SLOW_TOOL).unwrap();
    panel.scroll_to_segment(target);
    render(&mut panel, 80, HEIGHT);
    assert_eq!(
        scrolled_tool(&panel),
        Some(SLOW_TOOL),
        "the scroll must start on the slow tool"
    );

    panel.tool_done(done_with_instructions("t1"));
    render(&mut panel, 80, HEIGHT);

    assert_eq!(scrolled_tool(&panel), Some(SLOW_TOOL));
}

/// The scroll can be nudged back after the fact, the search highlight and the
/// selection anchors cannot. This fails the day the cache stops growing only
/// at the end.
#[test]
fn a_late_instruction_segment_moves_no_index() {
    const SLOW_TOOL: &str = "t2";

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_start(start(SLOW_TOOL, BASH_TOOL_NAME));
    push_tail_msgs(&mut panel);
    render(&mut panel, 80, 10);

    let before_len = panel.cache.len();
    let before_idx = panel.cache.find_by_tool_id(SLOW_TOOL).unwrap();

    panel.tool_done(done_with_instructions("t1"));
    render(&mut panel, 80, 10);

    assert_eq!(before_len, panel.cache.len(), "the cache must not grow");
    assert_eq!(
        Some(before_idx),
        panel.cache.find_by_tool_id(SLOW_TOOL),
        "a later segment must keep its index"
    );
    assert!(prev_segment_is_spacer(
        &panel,
        &segment::instruction_id("t1")
    ));
}

#[test]
fn instruction_segment_has_spacer_before_it() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(read_code_with_instructions(instruction_blocks())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);

    let inst_id = segment::instruction_id("t1");
    assert!(prev_segment_is_spacer(&panel, &inst_id));
}

fn seg_line_count(panel: &MessagesPanel, tool_id: &str) -> usize {
    panel
        .cache
        .segments()
        .iter()
        .find(|s| s.tool_id.as_deref() == Some(tool_id))
        .unwrap()
        .lines()
        .len()
}

#[test]
fn toggle_instruction_segment_expands_and_collapses() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let blocks = vec![InstructionBlock {
        path: "agents.md".into(),
        content: "x\n".repeat(100),
    }];
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(read_code_with_instructions(blocks)),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    rebuild(&mut panel);

    let inst_id = segment::instruction_id("t1");
    let collapsed = seg_line_count(&panel, &inst_id);

    panel.toggle_expansion(&inst_id);
    assert!(seg_line_count(&panel, &inst_id) > collapsed);

    panel.toggle_expansion(&inst_id);
    assert_eq!(seg_line_count(&panel, &inst_id), collapsed);
}

#[test]
fn handle_click_returns_nothing_when_no_segment_at_row() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(23, 0, area), ClickOutcome::None);
}

#[test_case(|end, _| end - 1         => true  ; "its_last_row")]
#[test_case(|end, height| end - height => true ; "its_header")]
#[test_case(|end, height| end - height - 1 => false ; "spacer_above_it")]
#[test_case(|end, _| end             => false ; "empty_rows_below")]
fn only_the_collapsed_view_expands_streaming_thinking(click_row: fn(u32, u32) -> u32) -> bool {
    let mut panel = thinking_panel(ThinkingLines::Tail(TAIL_ROWS));
    panel.push(DisplayMessage::new(DisplayRole::User, "hi".into()));
    panel.streaming_thinking.set_buffer(&steps(STEP_COUNT));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let collapsed_height = panel
        .cache
        .get(panel.cache.len() - 1)
        .unwrap()
        .height(VIEW_WIDTH - 1) as u32;
    assert_eq!(
        collapsed_height,
        TAIL_ROWS as u32 + 1,
        "header plus the tail"
    );
    let row = click_row(panel.layout().total_rows(), collapsed_height);
    panel.handle_click(row as u16, 0, Rect::new(0, 0, VIEW_WIDTH, VIEW_HEIGHT))
        == ClickOutcome::Handled
}

#[test]
fn handle_click_on_done_tool_records_click_row() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.set_chat(MakiId::generate(), None);
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    panel.tool_snapshot(
        "t1",
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("rendered")])),
        None,
    );
    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert_eq!(panel.lua_clicks.get("t1").map(Vec::len), Some(1));
}

#[test]
fn handle_click_on_running_tool_forwards_live_without_recording() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.set_chat(MakiId::generate(), None);
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_snapshot(
        "t1",
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("streaming")])),
        None,
    );
    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert!(panel.lua_clicks.is_empty());
}

#[test]
fn handle_click_returns_toggled_for_truncated_tool_without_snapshot() {
    let mut panel = panel_with_long_tool(200);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
}

#[test]
fn handle_click_non_tool_segment_returns_nothing() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        "user message".into(),
    ));
    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::None);
}

#[test]
fn tool_done_removes_live_buf_and_snapshots_dirty() {
    let buf = Arc::new(maki_agent::SharedBuf::new());
    buf.set_lines(vec![snap_line("dirty content")]);

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.register_live_buf("t1".into(), Arc::clone(&buf));
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });

    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "dirty content"
    );
}

/// The handler's buf must supersede the `start` preview: the UI keeps only
/// the last registered buf per tool_use_id.
#[test]
fn second_register_live_buf_replaces_first() {
    let preview = Arc::new(maki_agent::SharedBuf::new());
    preview.set_lines(vec![snap_line("preview")]);
    let handler = Arc::new(maki_agent::SharedBuf::new());
    handler.set_lines(vec![snap_line("handler")]);

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.register_live_buf("t1".into(), Arc::clone(&preview));
    panel.register_live_buf("t1".into(), Arc::clone(&handler));
    let _ = panel.poll_live_bufs();

    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "handler"
    );
}

/// Every finished-tool click on a watched buf carries the full recorded
/// click list as a restore fallback: the runtime serves it warm when it
/// can and restores otherwise, so the UI never guesses runtime state.
#[test_case(false ; "success")]
#[test_case(true ; "error_finish")]
fn handle_click_on_watched_tool_sends_click_with_fallback(is_error: bool) {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    finish_with_live_buf(&mut panel, "t1", "body", is_error);
    assert!(panel.watching("t1"));

    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    let recorded = panel.lua_clicks["t1"].clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(probe.try_recv(), Some(("click_fallback", recorded)));
    assert_eq!(probe.try_recv(), None);
}

#[test]
fn tool_done_moves_live_buf_to_watched_polled_but_not_animating() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let buf = finish_with_live_buf(&mut panel, "t1", "before", false);
    assert!(panel.watching("t1"));
    assert_eq!(
        panel.cadence(),
        Cadence::IDLE,
        "a finished tool must not leave a spinner running"
    );

    buf.set_lines(vec![snap_line("after")]);
    assert_eq!(panel.poll_live_bufs(), Dirty::YES, "{OWED}");
    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "after"
    );
}

#[test]
fn watched_fifo_evicts_oldest_which_stops_polling_and_restores_with_recorded_clicks() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    let buf = finish_with_live_buf(&mut panel, "t0", "before", false);

    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert_eq!(panel.lua_clicks.get("t0").map(Vec::len), Some(1));
    assert_eq!(
        probe.try_recv(),
        Some(("click_fallback", panel.lua_clicks["t0"].clone()))
    );

    for i in 1..=WARM_TOOL_CAP {
        finish_with_live_buf(&mut panel, &format!("t{i}"), "body", false);
    }
    assert_eq!(panel.watched_bufs.len(), WARM_TOOL_CAP);
    assert!(!panel.watching("t0"));

    buf.set_lines(vec![snap_line("after-eviction")]);
    assert_eq!(
        panel.poll_live_bufs(),
        Dirty::NO,
        "evicted buf must no longer be polled"
    );
    let msg = panel.find_tool_msg_mut("t0").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "before",
        "evicted buf must no longer be polled"
    );

    render(&mut panel, 80, 24);
    panel.scroll_to_top();
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    let recorded = panel.lua_clicks["t0"].clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(probe.try_recv(), Some(("restore", recorded)));
    assert_eq!(probe.try_recv(), None);
}

#[test]
fn tool_done_without_live_buf_is_not_watched_and_click_restores() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    let mut ev = start("t1", BASH_TOOL_NAME);
    ev.raw_input = Some(serde_json::json!({ "command": "true" }));
    panel.tool_start(ev);
    panel.tool_snapshot(
        "t1",
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("body")])),
        None,
    );
    panel.tool_done(done("t1"));
    assert!(!panel.watching("t1"));

    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert_eq!(
        probe.try_recv(),
        Some(("restore", panel.lua_clicks["t1"].clone()))
    );
    assert_eq!(probe.try_recv(), None);
}

/// The stale-run_id filter drops ToolDone events after a cancel, so the
/// cancel path itself must retire live bufs: no spinner left running, and
/// the tool stays clickable through the warm path.
#[test]
fn cancel_in_progress_retires_live_buf_to_watched() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    let buf = Arc::new(maki_agent::SharedBuf::new());
    buf.set_lines(vec![snap_line("body")]);
    let mut ev = start("t1", BASH_TOOL_NAME);
    ev.raw_input = Some(serde_json::json!({ "command": "true" }));
    panel.tool_start(ev);
    panel.register_live_buf("t1".into(), Arc::clone(&buf));

    panel.cancel_in_progress();
    assert_eq!(
        panel.cadence(),
        Cadence::IDLE,
        "cancel must not leave a tool marked in progress"
    );
    assert!(panel.watching("t1"));

    buf.set_lines(vec![snap_line("after-cancel")]);
    // The tool hands that same repaint to the host as its reply body, and the
    // stale-run_id filter drops it. Taking a body must not cost the screen the
    // last thing a cancelled tool painted.
    let _dropped_reply = buf.take();
    assert_eq!(panel.poll_live_bufs(), Dirty::YES, "{OWED}");
    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "after-cancel"
    );

    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert_eq!(probe.try_recv(), Some(("click", vec![])));
    assert_eq!(probe.try_recv(), None);
}

/// A restore reply supersedes the old live view: the buf must stop
/// being watched so its stale content can't overwrite the fresh
/// snapshot, and later clicks must go through restore.
#[test]
fn restore_reply_stops_watching_buf() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    let buf = finish_with_live_buf(&mut panel, "t1", "old-theme", false);
    assert!(panel.watching("t1"));

    let baked_gen = panel.snapshot_gen_of("t1").unwrap();
    panel.tool_snapshot(
        "t1",
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("rebaked")])),
        Some(baked_gen),
    );
    assert!(!panel.watching("t1"));

    buf.set_lines(vec![snap_line("stale-mutation")]);
    assert_eq!(
        panel.poll_live_bufs(),
        Dirty::NO,
        "unwatched buf must no longer be polled"
    );
    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "rebaked",
        "unwatched buf must not overwrite the restored snapshot"
    );

    render(&mut panel, 80, 24);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(panel.handle_click(area.y, 0, area), ClickOutcome::Handled);
    assert_eq!(
        probe.try_recv(),
        Some(("restore", panel.lua_clicks["t1"].clone()))
    );
    assert_eq!(probe.try_recv(), None);
}

/// Requesting a rebake already stops watching: clicks inside the
/// request/reply window must restore (with the new theme) instead of
/// mutating the old-theme buf.
#[test]
fn rebake_request_stops_watching_buf() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let (tx, _rx) = unbounded_channel();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(EventSender::new(tx, 0)));
    finish_with_live_buf(&mut panel, "t1", "old-theme", false);
    assert!(panel.watching("t1"));

    let next_gen = panel.snapshot_gen_of("t1").unwrap() + 1;
    panel.rebake_stale_snapshots(next_gen);
    assert!(!panel.watching("t1"));
    assert_eq!(probe.try_recv(), Some(("restore", vec![])));
    assert_eq!(probe.try_recv(), None);
}

const REBAKE_TASK_ID: &str = "toolu_sub";

/// A rebake replays one call for its colors. The plugin behind it only sees
/// the item, so the item has to say which chat it is and that nothing but
/// the buf is wanted, or a stateful tool (the todo panel) would treat a
/// years-old call as news from the main chat.
#[test]
fn rebake_stamps_the_chat_and_asks_for_a_rerender() {
    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let session_id = MakiId::generate();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(session_id, Some(Arc::from(REBAKE_TASK_ID)));
    panel.set_restore_channel(Some(test_event_sender()));
    finish_with_live_buf(&mut panel, "t1", "old-theme", false);

    panel.rebake_stale_snapshots(panel.snapshot_gen_of("t1").unwrap() + 1);

    let item = probe
        .try_recv_restore_item()
        .expect("rebake requests a restore");
    assert_eq!(item.session_id.map(|s| s.id()), Some(session_id));
    assert_eq!(item.task_id.as_deref(), Some(REBAKE_TASK_ID));
    assert_eq!(item.reason, maki_lua::RestoreReason::Rerender);
}

#[test]
fn live_buf_streams_across_clean_polls() {
    let buf = Arc::new(maki_agent::SharedBuf::new());
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.register_live_buf("t1".into(), Arc::clone(&buf));

    buf.append(snap_line("first"));
    assert_eq!(panel.poll_live_bufs(), Dirty::YES);
    assert_eq!(panel.poll_live_bufs(), Dirty::NO, "{QUIET}");

    buf.append(snap_line("second"));
    assert_eq!(panel.poll_live_bufs(), Dirty::YES);

    let msg = panel.find_tool_msg_mut("t1").unwrap();
    let snapshot = msg.render_snapshot.as_ref().unwrap();
    assert_eq!(snapshot.lines.len(), 2);
}

#[test]
fn tool_done_without_live_buf_preserves_existing_snapshot() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_snapshot(
        "t1",
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("pre-existing")])),
        None,
    );
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });

    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert_eq!(
        msg.render_snapshot.as_ref().unwrap().first_line_text(),
        "pre-existing"
    );
}

#[test]
fn tool_done_clean_live_buf_does_not_snapshot() {
    let buf = Arc::new(maki_agent::SharedBuf::new());

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.register_live_buf("t1".into(), Arc::clone(&buf));
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });

    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert!(
        msg.render_snapshot.is_none(),
        "clean (never-written) live buf should not produce a snapshot"
    );
}

const REQUEST_RECORDED_MSG: &str = "a fired re-bake records the requested generation";
const NOT_RESTAMPED_MSG: &str =
    "the re-bake walk must not optimistically stamp the displayed generation";
const NO_REQUEST_MSG: &str = "snapshot-free message must not trigger a re-bake request";
const SUPERSEDED_DROP_MSG: &str =
    "a re-bake reply older than the applied generation must be dropped (monotonic)";

fn bash_tool_with_snapshot(id: &str) -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start(id, BASH_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: id.into(),
        tool: BASH_TOOL_NAME.into(),
        output: Arc::new(ToolOutput::Plain("output".into())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    panel.tool_snapshot(
        id,
        BufferSnapshot::from_arc(Arc::new(vec![snap_line("rendered")])),
        None,
    );
    panel
}

fn rendered_snapshot() -> BufferSnapshot {
    BufferSnapshot::from_arc(Arc::new(vec![snap_line("rendered")]))
}

#[test]
fn rebake_walk_requests_without_stamping_displayed_generation() {
    let mut panel = bash_tool_with_snapshot("t1");
    panel.find_tool_msg_mut("t1").unwrap().tool_raw_input =
        Some(Arc::new(serde_json::json!({ "command": "echo" })));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, "plain".into()));
    panel.set_restore_channel(Some(test_event_sender()));

    let baked_gen = panel.snapshot_gen_of("t1").unwrap();
    let next_gen = baked_gen + 1;
    panel.rebake_stale_snapshots(next_gen);

    assert_eq!(
        panel.snapshot_gen_of("t1"),
        Some(baked_gen),
        "{NOT_RESTAMPED_MSG}"
    );
    assert_eq!(
        panel.rebake_requested_gen("t1"),
        Some(next_gen),
        "{REQUEST_RECORDED_MSG}"
    );
    assert_eq!(panel.messages[1].snapshot_theme_gen, 0, "{NO_REQUEST_MSG}");
}

#[test]
fn superseded_rebake_reply_is_dropped() {
    let mut panel = bash_tool_with_snapshot("t1");
    let baked = panel.snapshot_gen_of("t1").unwrap();
    let newer = baked + 3;
    panel.tool_snapshot("t1", rendered_snapshot(), Some(newer));
    panel.tool_snapshot("t1", rendered_snapshot(), Some(baked + 1));
    assert_eq!(
        panel.snapshot_gen_of("t1"),
        Some(newer),
        "{SUPERSEDED_DROP_MSG}"
    );
}

fn test_event_sender() -> maki_agent::EventSender {
    let (tx, _rx) = unbounded_channel();
    maki_agent::EventSender::new(tx, 0)
}

fn drain_restore_ids(probe: &maki_lua::test_support::RequestProbe) -> Vec<String> {
    std::iter::from_fn(|| probe.try_recv_restore_item())
        .map(|item| item.tool_use_id)
        .collect()
}

/// A loaded transcript restores the screen it opens on, and every other call
/// once it nears the viewport, so how long a load takes never depends on how
/// many calls the session made.
#[test]
fn loaded_restores_wait_until_their_call_nears_the_viewport() {
    const CALLS: usize = VIEW_HEIGHT as usize * 8;

    let (eh, probe) = maki_lua::test_support::probed_event_handle();
    let mut panel = MessagesPanel::new(UiConfig::default(), eh);
    panel.set_chat(MakiId::generate(), None);
    panel.set_restore_channel(Some(test_event_sender()));
    let ids: Vec<String> = (0..CALLS).map(|i| format!("t{i}")).collect();
    for id in &ids {
        let mut ev = start(id, BASH_TOOL_NAME);
        ev.raw_input = Some(serde_json::json!({ "command": "true" }));
        panel.tool_start(ev);
        panel.tool_done(done(id));
    }
    panel.load_messages(panel.messages.clone());
    let (first, last) = (&ids[0], &ids[CALLS - 1]);

    panel.request_restores();
    let mut sent = drain_restore_ids(&probe);
    assert!(
        sent.contains(last),
        "the screen a chat opens on goes at once"
    );

    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    sent.extend(drain_restore_ids(&probe));
    assert!(!sent.contains(first), "the top is far off screen");

    panel.scroll_to_top();
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    sent.extend(drain_restore_ids(&probe));
    assert!(
        sent.contains(first),
        "scrolling up restores what comes into view"
    );
    assert_eq!(
        sent.iter().collect::<HashSet<_>>().len(),
        sent.len(),
        "a call is restored once"
    );
}

fn restored_tools(calls: usize) -> MessagesPanel {
    let mut panel = panel_with_tools(&[]);
    for i in 0..calls {
        let id = format!("read-{i}");
        panel.tool_start(start(&id, "read"));
        panel.tool_done(done_with_instructions(&id));
    }
    let messages = mem::take(&mut panel.messages);
    panel.load_messages(messages);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    panel
}

#[test_case(100)]
#[test_case(1000)]
fn restored_tools_render_only_near_the_viewport(calls: usize) {
    let mut panel = restored_tools(calls);
    let rendered = panel
        .cache
        .segments()
        .iter()
        .filter(|seg| seg.tool_id.is_some() && !seg.lines().is_empty())
        .count();
    assert!(rendered > 0 && rendered <= usize::from(VIEW_HEIGHT) * 2);
    assert_eq!(panel.scroll, panel.layout().bottom(VIEW_HEIGHT));
    assert_no_stale_segment_in_the_viewport(&panel);
    let target = format!("read-{}", calls / 2);
    let inst = segment::instruction_id(&target);
    assert!(seg_text(&panel, &target).is_empty());
    assert!(seg_text(&panel, &inst).is_empty());
    let idx = panel.cache.find_by_tool_id(&inst).unwrap();
    assert!(panel.segment_search_texts()[idx].contains("follow style guide"));
    panel.scroll_to_segment(idx);
    render(&mut panel, GROUP_RESIZE_NARROW, VIEW_HEIGHT);
    assert_eq!(scrolled_tool(&panel), Some(inst.as_str()));
    assert!(seg_text(&panel, &inst).contains("agents.md"));
    assert!(seg_text(&panel, &target).contains("fn main()"));
    assert!(seg_text(&panel, "read-0").is_empty());
    assert_no_stale_segment_in_the_viewport(&panel);
    panel.scroll_to_top();
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(seg_text(&panel, "read-0").contains("fn main()"));
    assert_no_stale_segment_in_the_viewport(&panel);
}

#[test]
fn copy_across_deferred_tools_includes_their_output_and_instructions() {
    const CALLS: usize = 40;
    let mut panel = restored_tools(CALLS);
    let area = Rect::new(0, 0, VIEW_WIDTH, VIEW_HEIGHT);
    let sel = make_sel(
        &panel,
        area,
        (0, 0),
        (panel.layout().total_rows() - 1, VIEW_WIDTH - 1),
    );
    let text = panel.extract_selection_text(&sel, area);
    assert_eq!(text.matches("fn main()").count(), CALLS);
    assert_eq!(text.matches("agents.md").count(), CALLS);
}

const RAW_INPUT_SET_MSG: &str = "tool_raw_input must be set from event payload";
const HEADER_GEN_MSG: &str = "header snapshot must stamp the provided generation";
const LIVE_PANEL_GEN_MSG: &str = "live snapshot (None gen) must stamp with panel theme_generation";
const REBAKE_NOOP_MSG: &str = "rebake without channel must be a no-op (no requested gen)";

#[test_case(false ; "fresh_start")]
#[test_case(true  ; "upgrade_from_pending")]
fn tool_start_propagates_raw_input(pre_pending: bool) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    if pre_pending {
        panel.tool_pending("t1".into(), BASH_TOOL_NAME);
    }
    let mut event = start("t1", BASH_TOOL_NAME);
    event.raw_input = Some(serde_json::json!({"command": "echo"}));
    panel.tool_start(event);

    let raw = panel
        .find_tool_msg_mut("t1")
        .unwrap()
        .tool_raw_input
        .as_ref();
    assert!(raw.is_some(), "{RAW_INPUT_SET_MSG}");
    assert_eq!(
        raw.unwrap().as_ref(),
        &serde_json::json!({"command": "echo"}),
        "{RAW_INPUT_SET_MSG}"
    );
}

#[test]
fn header_snapshot_stamps_gen_on_top_level() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_header_snapshot("t1", rendered_snapshot(), Some(5));

    assert_eq!(panel.snapshot_gen_of("t1"), Some(5), "{HEADER_GEN_MSG}");
    let msg = panel.find_tool_msg_mut("t1").unwrap();
    assert!(msg.render_header.is_some(), "render_header must be set");
}

/// A headless session stores no tool outputs, so a reopened failed call has
/// its error only in the row text. The header must keep it, and a body view
/// must replace it, or a tail view of a long error draws it twice.
#[test]
fn restored_row_text_stays_until_a_body_view_lands() {
    const ERROR_BODY: &str = "error: path not found";
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.find_tool_msg_mut("t1").unwrap().text = format!("t1\n{ERROR_BODY}");

    panel.tool_header_snapshot("t1", rendered_snapshot(), Some(1));
    assert_eq!(
        panel.find_tool_msg_mut("t1").unwrap().text,
        format!("rendered\n{ERROR_BODY}")
    );

    panel.tool_snapshot("t1", rendered_snapshot(), Some(1));
    assert_eq!(panel.find_tool_msg_mut("t1").unwrap().text, "rendered");
}

#[test]
fn live_snapshot_uses_panel_generation() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let expected_gen = theme::generation();
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_snapshot("t1", rendered_snapshot(), None);

    assert_eq!(
        panel.snapshot_gen_of("t1"),
        Some(expected_gen),
        "{LIVE_PANEL_GEN_MSG}"
    );
}

#[test]
fn rebake_without_channel_is_noop() {
    let mut panel = bash_tool_with_snapshot("t1");
    panel.find_tool_msg_mut("t1").unwrap().tool_raw_input =
        Some(Arc::new(serde_json::json!({"command": "echo"})));
    let baked_gen = panel.snapshot_gen_of("t1").unwrap();

    panel.rebake_stale_snapshots(baked_gen + 1);

    assert!(
        panel.rebake_requested_gen("t1").is_none(),
        "{REBAKE_NOOP_MSG}"
    );
}

fn thinking_panel(thinking_lines: ThinkingLines) -> MessagesPanel {
    let config = UiConfig {
        thinking_lines,
        ..UiConfig::default()
    };
    MessagesPanel::new(config, EventHandle::disconnected_for_test())
}

fn steps(count: usize) -> String {
    (1..=count)
        .map(|n| format!("- {}", step(n)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn step(n: usize) -> String {
    format!("step {n:02}")
}

fn collapsed_header(line_count: usize) -> String {
    format!(
        "{}{TRUNCATION_PREFIX} ({line_count} lines)",
        thinking_style().label
    )
}

/// Streaming thinking goes in through `set_buffer` so the typewriter has
/// already revealed all of it; flushed thinking is a cached message.
fn add_thinking(panel: &mut MessagesPanel, text: &str, flushed: bool) {
    if flushed {
        panel.thinking_delta(text);
        panel.flush();
    } else {
        panel.streaming_thinking.set_buffer(text);
    }
}

/// The thinking segment is the only one these panels hold.
fn thinking_rows(panel: &MessagesPanel) -> Vec<String> {
    panel
        .cache
        .get(0)
        .unwrap()
        .lines()
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

fn view_text(panel: &mut MessagesPanel) -> String {
    buffer_text(&render(panel, VIEW_WIDTH, VIEW_HEIGHT))
}

fn view_area() -> Rect {
    Rect::new(0, 0, VIEW_WIDTH, VIEW_HEIGHT)
}

#[test_case(false ; "streaming")]
#[test_case(true  ; "cached")]
fn default_collapses_to_header_and_last_rows(flushed: bool) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    add_thinking(&mut panel, &steps(STEP_COUNT), flushed);
    let text = view_text(&mut panel);

    assert!(text.contains(&collapsed_header(STEP_COUNT)), "{text}");
    assert!(text.contains(EXPAND_HINT), "{text}");
    for n in STEP_COUNT - TAIL_ROWS + 1..=STEP_COUNT {
        assert!(text.contains(&step(n)), "tail row {n} missing: {text}");
    }
    assert!(
        !text.contains(&step(STEP_COUNT - TAIL_ROWS)),
        "rows above the tail must stay hidden: {text}"
    );
    assert_eq!(thinking_rows(&panel).len(), TAIL_ROWS + 1);
}

#[test_case(false ; "streaming")]
#[test_case(true  ; "cached")]
fn click_expands_then_collapses_thinking(flushed: bool) {
    let mut panel = thinking_panel(ThinkingLines::Tail(TAIL_ROWS));
    add_thinking(&mut panel, &steps(STEP_COUNT), flushed);
    view_text(&mut panel);

    assert!(
        panel.handle_click(0, 0, view_area()) == ClickOutcome::Handled,
        "collapsed thinking expands"
    );
    let expanded = view_text(&mut panel);
    assert!(expanded.contains(&step(1)), "{expanded}");
    assert!(!expanded.contains(TRUNCATION_PREFIX), "{expanded}");

    assert!(
        panel.handle_click(0, 0, view_area()) == ClickOutcome::Handled,
        "expanded thinking collapses"
    );
    let collapsed = view_text(&mut panel);
    assert!(
        collapsed.contains(&collapsed_header(STEP_COUNT)),
        "{collapsed}"
    );
    assert!(!collapsed.contains(&step(1)), "{collapsed}");
}

#[test_case(false ; "streaming")]
#[test_case(true  ; "cached")]
fn never_collapsing_shows_everything_and_ignores_clicks(flushed: bool) {
    let mut panel = thinking_panel(ThinkingLines::Never);
    add_thinking(&mut panel, &steps(STEP_COUNT), flushed);
    let text = view_text(&mut panel);

    assert!(
        text.contains(&step(1)) && text.contains(&step(STEP_COUNT)),
        "{text}"
    );
    assert!(!text.contains(TRUNCATION_PREFIX), "{text}");
    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::None);
}

#[test_case(false ; "streaming")]
#[test_case(true  ; "cached")]
fn zero_rows_collapses_to_the_header(flushed: bool) {
    let mut panel = thinking_panel(ThinkingLines::Tail(0));
    add_thinking(&mut panel, &steps(STEP_COUNT), flushed);
    let text = view_text(&mut panel);

    assert_eq!(
        thinking_rows(&panel),
        [format!("{} {EXPAND_HINT}", collapsed_header(STEP_COUNT))]
    );
    assert!(!text.contains(&step(STEP_COUNT)), "{text}");
}

/// Collapsing would hide a single row, which is not worth a click.
#[test_case(false ; "streaming")]
#[test_case(true  ; "cached")]
fn thinking_that_fits_is_shown_in_full_and_not_clickable(flushed: bool) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    add_thinking(&mut panel, &steps(TAIL_ROWS + 1), flushed);
    let text = view_text(&mut panel);

    assert!(
        text.contains(&step(1)) && text.contains(&step(TAIL_ROWS + 1)),
        "{text}"
    );
    assert!(!text.contains(TRUNCATION_PREFIX), "{text}");
    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::None);
}

#[test]
fn collapsed_tail_rewraps_on_resize() {
    const NARROW: u16 = 40;
    let mut panel = thinking_panel(ThinkingLines::Tail(TAIL_ROWS));
    add_thinking(&mut panel, &"word ".repeat(80), true);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let wide = thinking_rows(&panel);

    render(&mut panel, NARROW, VIEW_HEIGHT);
    let narrow = thinking_rows(&panel);

    assert_eq!(narrow.len(), TAIL_ROWS + 1);
    assert_ne!(wide, narrow, "the tail must be rebuilt for the new width");
    assert!(
        narrow
            .iter()
            .skip(1)
            .all(|row| row.chars().count() < usize::from(NARROW)),
        "{narrow:?}"
    );
}

#[test]
fn expanded_live_thinking_stays_expanded_after_the_flush() {
    let mut panel = thinking_panel(ThinkingLines::Tail(TAIL_ROWS));
    add_thinking(&mut panel, &steps(STEP_COUNT), false);
    view_text(&mut panel);
    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::Handled);

    panel.flush();
    let text = view_text(&mut panel);

    assert!(text.contains(&step(1)), "{text}");
    assert!(
        !panel.live_thinking_expanded,
        "the next stream starts collapsed"
    );
}

#[test]
fn stream_reset_clears_thinking_expand_state() {
    let mut panel = thinking_panel(ThinkingLines::Tail(0));
    panel.streaming_thinking.set_buffer("secret reasoning");
    render(&mut panel, 80, 10);
    assert!(
        panel.handle_click(0, 0, view_area()) == ClickOutcome::Handled,
        "clicking collapsed thinking should toggle expand"
    );
    assert!(panel.live_thinking_expanded);
    panel.stream_reset();
    assert!(
        !panel.live_thinking_expanded,
        "stream_reset must restore the collapsed default so it does not leak into retries"
    );
    panel.streaming_thinking.set_buffer("fresh reasoning");
    let terminal = render(&mut panel, 80, 10);
    let text = buffer_text(&terminal);
    assert!(
        text.contains(&collapsed_header(1)),
        "new stream after reset should collapse again; got: {text}"
    );
    assert!(
        !text.contains("fresh reasoning"),
        "new stream must stay hidden; got: {text}"
    );
}

#[test]
fn height_measures_the_width_asked_for_even_while_stale() {
    let mut seg = Segment::with_lines(vec![Line::from("x".repeat(80))], None);
    // Measure once so the cache holds a height for the pre-resize width.
    assert_eq!(seg.height(80), 1, "80 chars at width 80 fits on one line");

    // Staleness is about content, not geometry, and every caller has to see
    // the same number or the copy path clips what the screen paints.
    seg.stale = true;
    assert_eq!(
        seg.height(40),
        2,
        "a stale segment must report what its lines really draw as"
    );
}

const ROW_WALK_WIDTH: u16 = 10;

/// Rows at width 10: `a` on 0, `bbb...` on 1-3, `c` on 4, `ddd...` on 5-6.
fn wrapped_segment() -> Segment {
    let seg = Segment::with_lines(
        vec![
            Line::from("a"),
            Line::from("b".repeat(25)),
            Line::from("c"),
            Line::from("d".repeat(15)),
        ],
        None,
    );
    assert_eq!(seg.height(ROW_WALK_WIDTH), 7, "fixture must wrap as above");
    seg
}

/// The copy path draws a chunk at the row the cursor reports, so a seek landing
/// in the middle of a wrapped line has to back up to that line's first row. Off
/// by one there and the whole chunk lands on the wrong rows.
#[test_case(0 => Some((0, 0..1)) ; "row_of_its_own")]
#[test_case(1 => Some((1, 1..4)) ; "first_row_of_a_wrapped_line")]
#[test_case(3 => Some((1, 1..4)) ; "last_row_backs_up_to_the_line_start")]
#[test_case(7 => None ; "past_the_last_row")]
fn row_walk_seeks_to_the_line_covering_a_row(row: u16) -> Option<(usize, Range<u16>)> {
    let seg = wrapped_segment();
    let mut walk = seg.rows_from(row, ROW_WALK_WIDTH);
    let line = walk.line()?;
    Some((line, walk.next_chunk(1)?.1))
}

/// Chunking is only invisible to the copy path if the pieces tile the segment:
/// contiguous rows, each source line in exactly one piece, every row down to
/// the last covered. No row budget may change that, not even one too small to
/// fit the tallest line.
#[test_case(1 ; "one_row_at_a_time")]
#[test_case(2 ; "budget_shorter_than_the_tallest_line")]
#[test_case(7 ; "budget_taller_than_the_segment")]
fn row_walk_tiles_the_segment(max_rows: u16) {
    let seg = wrapped_segment();
    let mut walk = seg.rows_from(0, ROW_WALK_WIDTH);
    let mut covered = 0..0;
    let mut lines = 0;
    while let Some((chunk, rows)) = walk.next_chunk(max_rows) {
        assert_eq!(rows.start, covered.end, "chunks must be contiguous");
        assert_eq!(
            wrap::total_rows(chunk, ROW_WALK_WIDTH),
            rows.end - rows.start,
            "a chunk must report the rows its lines really draw as"
        );
        lines += chunk.len();
        covered = rows;
    }
    assert_eq!(covered.end, seg.height(ROW_WALK_WIDTH), "every row covered");
    assert_eq!(lines, seg.lines().len(), "every line covered once");
}

/// The copy path sizes its buffer from `height` and then re-wraps the lines
/// itself, so a height left over from the old width used to clip every off
/// screen line it copied.
#[test]
fn resize_leaves_the_document_a_fresh_panel_would_build() {
    const WIDE: u16 = 120;
    const NARROW: u16 = 40;
    const HEIGHT: u16 = 10;

    let body = "x".repeat(120);
    let texts: Vec<String> = (0..40).map(|i| format!("m{i:02} {body}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();

    let mut resized = panel_with_msgs(&texts, WIDE, HEIGHT);
    render(&mut resized, NARROW, HEIGHT);
    assert!(
        resized.cache.segments().iter().any(|s| s.stale),
        "the test needs segments the reflow window never reached"
    );

    let total = resized.layout().total_rows();
    assert_eq!(
        total,
        panel_with_msgs(&texts, NARROW, HEIGHT)
            .layout()
            .total_rows(),
        "stale segments must be measured at the width on screen"
    );

    let area = Rect::new(0, 0, NARROW, HEIGHT);
    let sel = make_sel(&resized, area, (0, 0), (total - 1, NARROW - 1));
    let text = resized.extract_selection_text(&sel, area);
    assert!(
        text.contains(texts[0]),
        "off-screen message was truncated in the copy: {text:?}"
    );
}

#[test]
fn resize_reflows_only_viewport_segments() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    // 30 messages, each ~60 chars beyond the label — enough to exceed
    // viewport (10) + reflow margin (1 * 10 = 10 lines) so top segments
    // stay out of the reflow range when auto-scrolled to the bottom.
    for i in 0..30 {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("message {i:02} {}", "x".repeat(60)),
        ));
    }
    render(&mut panel, 80, 10);
    let seg_count_before = panel.cache.len();
    assert!(seg_count_before > 0);

    render(&mut panel, 40, 10);

    // Cache preserved — no nuke
    assert_eq!(
        panel.cache.len(),
        seg_count_before,
        "resize must not clear the segment cache"
    );

    let segs = panel.cache.segments();

    // Bottom segments (near the auto-scrolled viewport) are reflowed
    let bottom_fresh = segs
        .iter()
        .filter(|s| s.msg_index.is_some())
        .rev()
        .take(5)
        .all(|s| !s.stale);
    assert!(
        bottom_fresh,
        "viewport segments should be reflowed to new width"
    );

    // Top segments (far above the viewport) remain width-stale
    let top_stale = segs
        .iter()
        .filter(|s| s.msg_index.is_some())
        .take(5)
        .all(|s| s.stale);
    assert!(
        top_stale,
        "off-viewport segments should stay width-stale after resize"
    );
}

fn msg_seg_text(panel: &MessagesPanel, msg_idx: usize) -> String {
    panel
        .cache
        .segments()
        .iter()
        .find(|s| s.msg_index == Some(msg_idx) && s.tool_id.is_none())
        .unwrap()
        .lines()
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect()
}

#[test]
fn reflow_rebuilds_collapsed_thinking_instead_of_only_stamping() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.thinking_lines = ThinkingLines::Tail(0);
    panel.push(DisplayMessage::new(
        DisplayRole::Thinking,
        "one\ntwo".to_string(),
    ));
    render(&mut panel, 80, 10);
    assert!(
        msg_seg_text(&panel, 0).contains("(2 lines)"),
        "indicator should report the initial line count"
    );

    // Change what the indicator renders, then mark it stale the way a theme
    // change does. Clearing the flag without rebuilding keeps the old spans.
    panel.messages[0].text = "one\ntwo\nthree\nfour".to_string();
    panel.cache.mark_all_stale();
    render(&mut panel, 80, 10);

    assert!(
        msg_seg_text(&panel, 0).contains("(4 lines)"),
        "stale collapsed-thinking segment must be rebuilt, not just stamped; got: {}",
        msg_seg_text(&panel, 0)
    );
}

#[test]
fn reflow_runs_without_a_width_or_scroll_change() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for i in 0..5 {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("message {i}"),
        ));
    }
    render(&mut panel, 80, 10);

    // Segments go stale between frames without either trigger firing.
    panel.cache.mark_all_stale();
    render(&mut panel, 80, 10);

    assert!(
        panel.cache.segments().iter().all(|s| !s.stale),
        "visible segments must be reflowed even when width and scroll_top are unchanged"
    );
}

#[test]
fn resize_reflows_tool_segment_and_keeps_instruction_segment() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(read_code_with_instructions(instruction_blocks())),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    render(&mut panel, 80, 10);

    // Tool + spacer + instruction segments are built up front.
    let seg_count = panel.cache.len();
    assert!(seg_count >= 3);

    render(&mut panel, 40, 10);

    // The instruction segment already exists, so reflowing the tool segment
    // updates it in place rather than re-inserting (exercises the to_reflow
    // index path through `rebuild_tool_segment` and the upsert).
    assert_eq!(
        panel.cache.len(),
        seg_count,
        "reflow must reuse the existing instruction segment, not re-insert"
    );
    // The viewport auto-scrolls to the bottom, where the tool and instruction
    // segments sit, so neither stays stale after the resize.
    assert!(
        panel.cache.segments().iter().all(|s| !s.stale),
        "tool and instruction segments in the viewport must be reflowed, not left stale"
    );
}

#[test_case("", "─", "" => true ; "a_rule")]
#[test_case("head", " ", "3 lines" => true ; "a_padded_row")]
#[test_case("", "x", "" => false ; "long_text_still_wraps")]
fn a_row_painted_wide_takes_one_row_when_narrow(head: &str, fill: &str, slot: &str) -> bool {
    const ID: &str = "t1";
    let cols = usize::from(body_width(SegmentFrame::Inset.inner_width(WIDE - 1)));
    let fill = fill.repeat(cols - head.len() - slot.len());
    let spans = [head, &fill, slot].map(|text| SnapshotSpan {
        text: text.into(),
        style: SpanStyle::Named("dim".into()),
    });
    let snapshot = BufferSnapshot::from_arc(Arc::new(vec![SnapshotLine {
        spans: spans.into(),
    }]));
    let mut panel = panel_with_tools(&[(ID, BASH_TOOL_NAME)]);
    panel.tool_done(done(ID));
    panel.tool_snapshot(ID, snapshot, None);

    render(&mut panel, WIDE, VIEW_HEIGHT);
    assert!(
        seg_text(&panel, ID).ends_with(&format!("{head}{fill}{slot}")),
        "the row keeps its full width while it fits"
    );

    render(&mut panel, NARROW_WIDTH, VIEW_HEIGHT);
    assert!(seg_text(&panel, ID).ends_with(slot), "the text stays");
    let seg = panel.cache.find_by_tool_id(ID).unwrap();
    let row = panel.cache.get(seg).unwrap().lines().last().unwrap();
    wrap::Measure::new(body_width(NARROW_WIDTH - 1)).rows(row) == 1
}

#[test]
fn big_widen_keeps_no_stale_segment_in_the_viewport() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for i in 0..40 {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("message {i:02} {}", "x".repeat(150)),
        ));
    }
    render(&mut panel, 80, 30);
    render(&mut panel, 240, 30);

    // 3x widen: content shrinks and the bottom pin pulls up, so a single
    // pre-reflow pass would leave stale segments in the viewport.
    assert_no_stale_segment_in_the_viewport(&panel);
    assert!(
        panel.cache.segments().iter().any(|s| s.stale),
        "off-viewport segments must stay stale so the test exercises convergence"
    );
}

/// The scroll position sits inside its segment, so a downward reflow window
/// measured from that segment's start can be consumed entirely by rows above
/// the first visible one, leaving the screen full of segments still wrapped at
/// the old width.
#[test]
fn resize_low_in_a_tall_segment_leaves_no_stale_segment_in_the_viewport() {
    const VIEWPORT_HEIGHT: u16 = 10;
    const TALL_LINES: usize = 100;

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let tall = (0..TALL_LINES)
        .map(|i| format!("line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    panel.push(DisplayMessage::new(DisplayRole::Assistant, tall));
    for i in 0..8 {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("tail {i} {}", "x".repeat(60)),
        ));
    }
    render(&mut panel, 80, VIEWPORT_HEIGHT);

    // Five rows from the bottom of the tall first segment: the rest of the
    // viewport is filled by the segments after it.
    panel.scroll_to_row(TALL_LINES as u32 - 5);
    render(&mut panel, 80, VIEWPORT_HEIGHT);
    assert!(
        !panel.auto_scroll(),
        "the test must start anchored deep inside the tall segment"
    );

    render(&mut panel, 40, VIEWPORT_HEIGHT);

    assert_no_stale_segment_in_the_viewport(&panel);
}

/// Wrapped messages with the viewport parked mid-transcript, away from the
/// bottom pin that would otherwise do the positioning for us.
fn panel_scrolled_to_the_middle() -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    for i in 0..40 {
        panel.push(DisplayMessage::new(
            DisplayRole::Assistant,
            format!("message {i:02} {}", "x".repeat(60)),
        ));
    }
    render(&mut panel, 80, 10);
    panel.scroll_to_segment(panel.cache.len() / 2);
    render(&mut panel, 80, 10);
    assert!(
        !panel.auto_scroll(),
        "the test must start anchored, not pinned"
    );
    panel
}

/// The headline claim of scrolling in `(segment, row)`: a resize is not a
/// scroll, at any width.
#[test_case(40  ; "narrow")]
#[test_case(120 ; "widen")]
fn resize_does_not_move_the_scroll_position(width: u16) {
    let mut panel = panel_scrolled_to_the_middle();
    let before = panel.scroll_pos();

    render(&mut panel, width, 10);

    assert_eq!(
        panel.scroll_pos(),
        before,
        "a resize must leave the viewport where the reader put it"
    );
    assert!(
        !panel.auto_scroll(),
        "an anchored mid-transcript resize must not flip to the bottom pin"
    );
}

#[test]
fn winsaveview_round_trips_through_winrestview() {
    let mut panel = panel_scrolled_to_the_middle();
    let pos = panel.scroll_pos();

    let saved = panel.win_view();
    panel.scroll_to_top();
    panel.scroll_to_row(saved.scroll_top);

    assert_eq!(panel.scroll_pos(), pos);
}

const THEME_CODE: &str = "fn main() { let x = 1; }";
const THEME_CODE_KEYWORDS: [&str; 3] = ["fn", "main", "let"];

fn code_span_styles(panel: &MessagesPanel, tool_id: &str) -> Vec<(String, Style)> {
    panel
        .cache
        .segments()
        .iter()
        .find(|s| s.tool_id.as_deref() == Some(tool_id))
        .unwrap()
        .lines()
        .iter()
        .flat_map(|l| l.spans.iter())
        .filter(|s| THEME_CODE_KEYWORDS.contains(&s.content.trim()))
        .map(|s| (s.content.to_string(), s.style))
        .collect()
}

fn drain_highlight_worker(panel: &mut MessagesPanel) {
    let deadline = Instant::now() + HIGHLIGHT_DEADLINE;
    while panel.tick() == Dirty::NO {
        assert!(
            Instant::now() < deadline,
            "the highlight worker never delivered a result"
        );
        std::thread::yield_now();
    }
    render(panel, 80, 20);
}

/// The unit test above only proves two generations make two keys. This is the
/// wiring: drop `theme_gen` at a call site and the old palette gets spliced
/// straight back in with no test to catch it.
#[test]
fn theme_switch_repaints_highlighted_code() {
    theme::set(theme::load_by_name("dracula").unwrap());
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", "read"));
    panel.tool_done(ToolDoneEvent {
        call: None,
        id: "t1".into(),
        tool: "read".into(),
        output: Arc::new(ToolOutput::ReadCode {
            path: "file.rs".into(),
            start_line: 1,
            lines: vec![THEME_CODE.into()],
            total_lines: 1,
            instructions: None,
        }),
        is_error: false,
        annotation: None,
        written_path: None,
        backgrounded: false,
    });
    render(&mut panel, 80, 20);
    drain_highlight_worker(&mut panel);
    let dracula = code_span_styles(&panel, "t1");
    assert!(!dracula.is_empty(), "no highlighted keywords to compare");

    theme::set(theme::load_by_name("tokyonight").unwrap());
    render(&mut panel, 80, 20);
    drain_highlight_worker(&mut panel);

    assert_ne!(
        dracula,
        code_span_styles(&panel, "t1"),
        "a theme switch must re-highlight, not splice old-palette lines back"
    );
}

const FIRST_TEXT: &str = "run the migration";
const FOLLOW_UP_TEXT: &str = "and then deploy";
const STALE_BUBBLE_MSG: &str = "the superseded bubble must disappear from the viewport";
const UNTOUCHED_MSG: &str = "a rejected replace must leave the transcript untouched";

fn row_of(terminal: &ratatui::Terminal<TestBackend>, text: &str) -> u16 {
    let buf = terminal.backend().buffer();
    for y in 0..buf.area.height {
        let row: String = (0..buf.area.width)
            .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol()))
            .collect();
        if row.contains(text) {
            return y;
        }
    }
    panic!("{text} was never rendered");
}

fn style_of(terminal: &ratatui::Terminal<TestBackend>, text: &str) -> Style {
    let buf = terminal.backend().buffer();
    let y = row_of(terminal, text);
    let row: String = (0..buf.area.width)
        .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol()))
        .collect();
    let col = row.find(text).expect("row_of found the text");
    buf[(row[..col].chars().count() as u16, y)].style()
}

const USER_BG_THEME: &str = r##"
[palette]
background = "#000000"
surface = "#1d2021"
assistant_fg = "#111111"
user_fg = "#eeeeee"
[ui]
assistant = { fg = "assistant_fg" }
user_text = { fg = "user_fg" }
user_bg = { bg = "surface" }
"##;

#[test]
fn user_message_uses_user_bg_and_user_text() {
    crate::theme::set(Theme::from_toml(USER_BG_THEME).unwrap());
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        "hello\nworld".into(),
    ));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, "reply".into()));
    let terminal = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let buf = terminal.backend().buffer();
    let user_bg = Color::Rgb(0x1d, 0x20, 0x21);
    let user_fg = Color::Rgb(0xee, 0xee, 0xee);
    let assistant_fg = Color::Rgb(0x11, 0x11, 0x11);
    let last_text_col = panel.viewport_width - 2;
    for row in [row_of(&terminal, "hello"), row_of(&terminal, "world")] {
        assert_eq!(buf[(1, row)].bg, user_bg);
        assert_eq!(buf[(last_text_col, row)].bg, user_bg);
        assert_ne!(buf[(VIEW_WIDTH - DEFAULT_NAV_COLS, row)].bg, user_bg);
    }
    assert_eq!(style_of(&terminal, "hello").fg, Some(user_fg));
    assert_eq!(style_of(&terminal, "reply").fg, Some(assistant_fg));
    let reply_row = row_of(&terminal, "reply");
    assert_ne!(buf[(last_text_col, reply_row)].bg, user_bg);
}

/// `Chat::mark_finished` corrects a bubble long after it was drawn, with the
/// transcript still growing in between. Unless `replace` throws the baked
/// segments away, the viewport keeps painting a green "Done!" the message
/// vector no longer holds.
#[test]
fn replace_repaints_the_corrected_bubble_in_place() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, FIRST_TEXT.into()));
    let bubble = panel.push(DisplayMessage::new(DisplayRole::Done, DONE_TEXT.into()));
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        FOLLOW_UP_TEXT.into(),
    ));
    let done_style = style_of(&render(&mut panel, 80, 24), DONE_TEXT);

    panel.replace(
        bubble,
        DisplayMessage::new(DisplayRole::Error, ERROR_TEXT.into()),
    );

    let rendered = render(&mut panel, 80, 24);
    let text = buffer_text(&rendered);
    let texts: Vec<&str> = panel.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, [FIRST_TEXT, ERROR_TEXT, FOLLOW_UP_TEXT]);
    assert!(text.contains(ERROR_TEXT), "got: {text}");
    assert!(text.contains(FOLLOW_UP_TEXT), "got: {text}");
    assert!(!text.contains(DONE_TEXT), "{STALE_BUBBLE_MSG}: {text}");
    assert_ne!(
        style_of(&rendered, ERROR_TEXT),
        done_style,
        "the corrected bubble kept the success styling"
    );
}

#[test]
fn replace_past_the_end_is_a_noop() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::Done, DONE_TEXT.into()));
    rebuild(&mut panel);

    panel.replace(
        panel.message_count(),
        DisplayMessage::new(DisplayRole::Error, ERROR_TEXT.into()),
    );

    assert_eq!(panel.message_count(), 1, "{UNTOUCHED_MSG}");
    let text = buffer_text(&render(&mut panel, 80, 10));
    assert!(text.contains(DONE_TEXT), "{UNTOUCHED_MSG}: {text}");
    assert!(!text.contains(ERROR_TEXT), "{UNTOUCHED_MSG}: {text}");
}

/// Walks the viewport the way `view` does: from the scroll position, not from
/// the top of the document.
fn assert_no_stale_segment_in_the_viewport(panel: &MessagesPanel) {
    let start = panel.scroll_pos();
    let last = panel
        .layout()
        .advance(start, u32::from(panel.viewport_height).saturating_sub(1));
    let width = panel.viewport_width;
    for (i, seg) in panel
        .cache
        .segments()
        .iter()
        .enumerate()
        .take(last.seg + 1)
        .skip(start.seg)
    {
        assert!(
            !seg.stale,
            "segment {i} is stale but overlaps the viewport at width {width}"
        );
    }
}

/// `view` draws the streaming tail in the order `rebuild_line_cache` will push
/// it, so the flush at the end of a turn is a no-op for the scroll position.
/// Without that the view yanks to the bottom the moment the turn ends.
#[test]
fn scroll_position_survives_a_flush() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, "go".into()));
    panel.streaming_text.set_buffer(
        &(0..60)
            .map(|i| format!("stream_{i:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    render(&mut panel, 80, 10);
    panel.scroll(2);
    let before = buffer_text(&render(&mut panel, 80, 10));

    panel.flush();

    assert_eq!(
        buffer_text(&render(&mut panel, 80, 10)),
        before,
        "the flush moved the content under the viewport"
    );
}

fn panel_with_snapshot_tools(count: usize) -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.set_chat(MakiId::generate(), None);
    for i in 0..count {
        let id = format!("t{i}");
        panel.tool_start(start(&id, BASH_TOOL_NAME));
        panel.tool_done(done(&id));
        panel.tool_snapshot(
            &id,
            BufferSnapshot::from_arc(Arc::new(vec![snap_line(&format!("out {i}"))])),
            None,
        );
    }
    panel
}

/// A click arrives as a screen row, so it only means something relative to
/// the scroll position. Counted from the top of the document it would land on
/// the first segment, and on yet another one after a resize.
#[test]
fn a_click_on_the_top_row_reaches_the_scrolled_segment() {
    const TARGET: &str = "t2";

    let mut panel = panel_with_snapshot_tools(10);
    render(&mut panel, 80, 10);
    panel.scroll_to_segment(panel.cache.find_by_tool_id(TARGET).unwrap());

    for width in [80, 40] {
        render(&mut panel, width, 10);
        let area = Rect::new(0, 0, width, 10);
        assert!(
            panel.handle_click(area.y, 0, area) == ClickOutcome::Handled,
            "no click at width {width}"
        );
    }

    assert_eq!(panel.lua_clicks.get(TARGET).map(Vec::len), Some(2));
    assert_eq!(panel.lua_clicks.len(), 1, "no other tool was clicked");
}

/// A document row used to be a `u16`, so a long session silently clamped: the
/// scrollbar and `winsaveview` both reported a transcript far shorter than it
/// was, and the bottom pin wrapped around to the wrong segment.
#[test]
fn transcript_past_u16_max_rows_keeps_its_document_rows() {
    const MSGS: usize = 700;
    const LINES: usize = 100;

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let body = (0..LINES)
        .map(|i| format!("line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    for _ in 0..MSGS {
        panel.push(DisplayMessage::new(DisplayRole::Error, body.clone()));
    }
    render(&mut panel, 80, 10);

    let view = panel.win_view();
    assert!(
        view.line_count > u32::from(u16::MAX),
        "the transcript has to pass the old clamp: {}",
        view.line_count
    );
    assert_eq!(view.scroll_top, view.line_count - u32::from(view.height));
    assert_eq!(
        panel.scroll_pos().seg,
        panel.cache.len() - 1,
        "the bottom pin must land in the last segment, not wrap"
    );
}

fn first_row_of(panel: &MessagesPanel, needle: &str, col: u16) -> DocPos {
    let seg = panel
        .segment_search_texts()
        .iter()
        .position(|text| text.contains(needle))
        .unwrap_or_else(|| panic!("no segment holds {needle}"));
    DocPos { seg, row: 0, col }
}

/// A message above the selection re-wraps, which moves every document row
/// below it. Anchored to segments the copy does not notice; anchored to rows
/// it would silently return different text.
#[test]
fn selection_survives_a_resize() {
    const ALPHA: &str = "alpha";
    const BETA: &str = "beta";

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::Assistant, "x".repeat(200)));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, ALPHA.into()));
    panel.push(DisplayMessage::new(DisplayRole::Assistant, BETA.into()));
    render(&mut panel, 80, 24);

    let wide = Rect::new(0, 0, 80, 24);
    let mut sel = Selection::start(
        first_row_of(&panel, ALPHA, GUTTER_COLS),
        wide,
        SelectionZone::Messages,
    );
    sel.update(first_row_of(&panel, BETA, wide.width - 1));

    let before = panel.extract_selection_text(&sel, wide);
    assert!(
        before.contains(ALPHA) && before.contains(BETA),
        "the selection must span both messages to start with: {before:?}"
    );

    render(&mut panel, 40, 24);

    assert_eq!(
        panel.extract_selection_text(&sel, Rect::new(0, 0, 40, 24)),
        before,
        "the reflow above the selection dragged the copy with it"
    );
}

fn panel_with_sealed_groups(tools: usize, thinking: usize, groups: usize) -> MessagesPanel {
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    for group in 0..groups {
        let entries = (0..thinking)
            .map(|id| {
                GroupEntry::Thinking(GroupThinkingEntry {
                    id,
                    text: GROUP_RESIZE_TEXT.into(),
                    tokens: GROUP_RESIZE_TOKENS,
                    active: false,
                    started_at: None,
                    duration: Some(GROUP_RESIZE_DURATION),
                })
            })
            .chain((0..tools).map(|id| {
                GroupEntry::Tool(Box::new(GroupToolEntry {
                    id: format!("tool-{group}-{id}"),
                    name: BASH_TOOL_NAME.into(),
                    summary: GROUP_RESIZE_TEXT.into(),
                    raw_input: None,
                    children: Vec::new(),
                    count: 1,
                    status: ToolStatus::Success,
                    receiving_args: false,
                    started_at: None,
                    duration: Some(GROUP_RESIZE_DURATION),
                    detail: None,
                }))
            }))
            .collect();
        panel.push(DisplayMessage::new(
            DisplayRole::ToolGroup(Box::new(ToolGroupRole {
                id: format!("group-{group}"),
                sealed: true,
                entries,
                started_at: None,
                duration: None,
                waiting_since: None,
                expanded: true,
            })),
            String::new(),
        ));
    }
    panel
}

#[test_case(1, 0; "single_tool")]
#[test_case(0, 1; "single_thinking")]
#[test_case(2, 0; "multiple_tools")]
#[test_case(0, 2; "multiple_thinking")]
#[test_case(1, 1; "mixed")]
fn resize_reflows_sealed_groups(tools: usize, thinking: usize) {
    for (from, to) in [
        (GROUP_RESIZE_WIDE, GROUP_RESIZE_NARROW),
        (GROUP_RESIZE_NARROW, GROUP_RESIZE_WIDE),
    ] {
        let mut panel = panel_with_sealed_groups(tools, thinking, 1);
        render(&mut panel, from, VIEW_HEIGHT);
        let count = panel.cache.len();
        let resized = render(&mut panel, to, VIEW_HEIGHT);
        let mut fresh = panel_with_sealed_groups(tools, thinking, 1);
        let expected = render(&mut fresh, to, VIEW_HEIGHT);

        assert_eq!(panel.cache.len(), count);
        assert_eq!(
            panel.cache.segments()[0].lines(),
            fresh.cache.segments()[0].lines()
        );
        assert_eq!(resized.backend().buffer(), expected.backend().buffer());
        assert!(matches!(&panel.messages[0].role, DisplayRole::ToolGroup(g) if g.sealed));
        for line in panel.cache.segments()[0]
            .lines()
            .iter()
            .rev()
            .take(tools + thinking)
        {
            assert_eq!(line.width(), usize::from(to - 2));
            assert!(!line.to_string().contains(GROUP_RESIZE_DURATION_TEXT));
        }
    }
}

#[test_case(GROUP_RESIZE_WIDE, GROUP_RESIZE_NARROW; "narrower")]
#[test_case(GROUP_RESIZE_NARROW, GROUP_RESIZE_WIDE; "wider")]
fn resize_reflows_sealed_groups_when_scrolled_into_view(from: u16, to: u16) {
    const GROUPS: usize = 30;
    const HEIGHT: u16 = 10;

    let mut panel = panel_with_sealed_groups(1, 1, GROUPS);
    render(&mut panel, from, HEIGHT);
    let count = panel.cache.len();
    let original = panel.cache.segments()[0].lines().to_vec();
    render(&mut panel, to, HEIGHT);
    assert!(panel.cache.segments()[0].stale);
    assert_eq!(panel.cache.segments()[0].lines(), original);

    panel.scroll_to_top();
    let resized = render(&mut panel, to, HEIGHT);
    let mut fresh = panel_with_sealed_groups(1, 1, GROUPS);
    render(&mut fresh, to, HEIGHT);
    fresh.scroll_to_top();
    let expected = render(&mut fresh, to, HEIGHT);

    assert!(!panel.cache.segments()[0].stale);
    assert_eq!(panel.cache.len(), count);
    assert_eq!(
        panel.cache.segments()[0].lines(),
        fresh.cache.segments()[0].lines()
    );
    assert_eq!(resized.backend().buffer(), expected.backend().buffer());
}

#[test_case("start")]
#[test_case("done")]
#[test_case("cancel")]
fn compact_tool_args_only_accumulate_while_receiving(end: &str) {
    let config = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(config, EventHandle::disconnected_for_test());
    panel.tool_pending("a".into(), "bash");
    panel.tool_pending("b".into(), "read");
    panel.tool_args_delta("a", r#"{"cmd": "#);
    panel.tool_args_delta("b", "{");
    panel.tool_args_delta("a", r#""雪"#);
    let partial = |panel: &mut MessagesPanel, id: &str| {
        panel
            .compact_tool_mut(id)
            .unwrap()
            .detail
            .as_ref()
            .unwrap()
            .partial_args
            .clone()
    };
    assert_eq!(partial(&mut panel, "a"), r#"{"cmd": "雪"#);
    assert_eq!(partial(&mut panel, "b"), "{");
    match end {
        "start" => panel.tool_start(start("a", "bash")),
        "done" => panel.tool_done(done("a")),
        "cancel" => panel.cancel_in_progress(),
        _ => unreachable!(),
    }
    panel.tool_args_delta("a", "late");
    assert!(partial(&mut panel, "a").is_empty());
}

#[test]
fn compact_tools_groups_consecutive_tools() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.tool_pending("call-1".into(), "edit");
    panel.tool_start(start("call-1", "edit"));
    panel.tool_done(ToolDoneEvent {
        call: Some(Box::new(maki_agent::CallRecord {
            input: serde_json::Value::Null,
            duration: std::time::Duration::from_millis(7430),
        })),
        ..done("call-1")
    });

    panel.tool_pending("call-2".into(), "bash");
    panel.tool_start(start("call-2", "bash"));
    panel.tool_done(ToolDoneEvent {
        call: Some(Box::new(maki_agent::CallRecord {
            input: serde_json::Value::Null,
            duration: std::time::Duration::from_millis(15900),
        })),
        is_error: true,
        ..done("call-2")
    });

    assert_eq!(panel.messages.len(), 1);
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    assert_eq!(g.entries.len(), 2);
    assert!(!g.sealed);

    let GroupEntry::Tool(t1) = &g.entries[0] else {
        panic!()
    };
    assert_eq!(t1.name.as_ref(), "edit");
    assert_eq!(t1.status, ToolStatus::Success);
    assert_eq!(t1.duration, Some(std::time::Duration::from_millis(7430)));

    let GroupEntry::Tool(t2) = &g.entries[1] else {
        panic!()
    };
    assert_eq!(t2.name.as_ref(), "bash");
    assert_eq!(t2.status, ToolStatus::Error);
    assert_eq!(t2.duration, Some(std::time::Duration::from_millis(15900)));
}

#[test]
fn compact_tools_text_delta_seals_group() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.tool_start(start("call-1", "edit"));
    panel.tool_done(done("call-1"));

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(!g.sealed);

    panel.text_delta("Here is the answer");
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(g.sealed);

    // Next tool starts a new group separated by the output
    panel.tool_start(start("call-2", "bash"));
    assert_eq!(panel.messages.len(), 3);
    assert_eq!(panel.messages[1].role, DisplayRole::Assistant);
    assert_eq!(panel.messages[1].text, "Here is the answer");
    let DisplayRole::ToolGroup(g2) = &panel.messages[2].role else {
        panic!()
    };
    assert_eq!(g2.id, "compact-group-2");
    assert!(!g2.sealed);
}

#[test]
fn compact_tools_merges_thinking_and_tool() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.thinking_delta("I need to run a test");
    panel.tool_start(start("call-1", "bash"));
    panel.tool_done(done("call-1"));

    assert_eq!(panel.messages.len(), 1);
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert_eq!(g.entries.len(), 2);
    assert!(
        matches!(&g.entries[0], GroupEntry::Thinking(th) if th.text == "I need to run a test" && !th.active)
    );
    assert!(matches!(&g.entries[1], GroupEntry::Tool(t) if t.name.as_ref() == "bash"));
}

#[test]
fn compact_failure_settles_only_pending_non_excluded_calls() {
    const STALLED: &str = "stream stalled";
    let mut panel = compact_panel();
    panel.tool_start(start("done", BASH_TOOL_NAME));
    panel.tool_done(done("done"));
    panel.tool_pending("stalled".into(), BASH_TOOL_NAME);
    panel.tool_pending("shell".into(), BASH_TOOL_NAME);
    let excluded = HashSet::from(["shell".to_owned()]);

    panel.fail_in_progress_except(STALLED.into(), &excluded);

    let [msg] = panel.messages.as_slice() else {
        panic!("expected one tool group");
    };
    let DisplayRole::ToolGroup(group) = &msg.role else {
        panic!("expected a tool group");
    };
    let [
        GroupEntry::Tool(done),
        GroupEntry::Tool(stalled),
        GroupEntry::Tool(shell),
    ] = group.entries.as_slice()
    else {
        panic!("expected one row per call");
    };
    assert_eq!(done.status, ToolStatus::Success);
    assert_eq!(stalled.status, ToolStatus::Error);
    assert!(!stalled.receiving_args);
    assert!(stalled.duration.is_some());
    assert!(
        matches!(stalled.detail.as_ref().and_then(|d| d.output.as_deref()),
        Some(ToolOutput::Plain(text)) if text.text == STALLED)
    );
    assert_eq!(shell.status, ToolStatus::InProgress);
    assert!(shell.receiving_args);
    assert!(shell.duration.is_none());
}

#[test]
fn compact_tools_cancel_in_progress() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.tool_pending("call-1".into(), BASH_TOOL_NAME);
    assert_eq!(panel.in_progress_count(), 1);

    panel.cancel_in_progress();
    assert_eq!(panel.in_progress_count(), 0);

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(g.sealed);
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!()
    };
    assert_eq!(t.status, ToolStatus::Error);
    assert!(!t.receiving_args);
    assert!(t.duration.is_some());
}

#[test_case(true; "compact")]
#[test_case(false; "standalone")]
fn resting_panel_resumes_and_stops_tracking_tool_animation(compact: bool) {
    const ID: &str = "waiting";
    let mut panel = panel_with_tools(&[]);
    panel.compact_tools = compact;
    panel.push(DisplayMessage::new(DisplayRole::User, THINKING_TEXT.into()));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.cadence(), Cadence::IDLE);
    if compact {
        panel.thinking_delta(THINKING_TEXT);
        assert_eq!(panel.in_progress_count(), 1);
        panel.seal_open_group();
        assert_eq!(panel.in_progress_count(), 0);
    }
    panel.tool_pending(ID.into(), BASH_TOOL_NAME);
    assert_eq!(panel.cadence(), Cadence::SPINNER);
    panel.tool_start(start(ID, BASH_TOOL_NAME));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.cache.animated().count(), 1);
    panel.tool_done(done(ID));
    panel.flush();
    assert_eq!(panel.in_progress_count(), 0);
    assert_eq!(panel.cache.animated().count(), 0);
    assert_eq!(panel.cadence(), Cadence::IDLE);
    panel.tool_start(start(ID, BASH_TOOL_NAME));
    panel.load_messages(Vec::new());
    assert_eq!(panel.in_progress_count(), 0);
    assert_eq!(panel.cache.animated().count(), 0);
}

#[test_case(true; "compact_uses_dots")]
#[test_case(false; "expanded_uses_spinner")]
fn spinner_updates_preserve_display_mode(compact: bool) {
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: compact,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    panel.tool_start(start("batch-1", "batch"));
    if let DisplayRole::ToolGroup(group) = &mut panel.messages[0].role {
        let GroupEntry::Tool(batch) = &mut group.entries[0] else {
            panic!()
        };
        let mut child = (**batch).clone();
        child.name = "read".into();
        batch.children.push(child);
    }
    panel.rebuild_line_cache(&mut Vec::new());
    panel.update_spinners();
    let mut indicators = 0;
    for segment in panel.cache.segments() {
        if !compact
            && segment.gutter_spins()
            && let Some(gutter) = &segment.gutter
        {
            assert!(
                ["⠋ ", "⠙ ", "⠹ ", "⠸ ", "⠼ ", "⠴ ", "⠦ ", "⠧ ", "⠇ ", "⠏ "]
                    .contains(&gutter.content.as_ref())
            );
            indicators += 1;
        }
        for &(line, span) in &segment.spinner_lines {
            let indicator = &segment.lines()[line].spans[span];
            if compact {
                assert!(
                    tool_group::BUSY_FRAMES
                        .iter()
                        .any(|frame| indicator.content.as_ref() == format!("{frame} "))
                );
            } else {
                assert!(
                    ["⠋ ", "⠙ ", "⠹ ", "⠸ ", "⠼ ", "⠴ ", "⠦ ", "⠧ ", "⠇ ", "⠏ "]
                        .contains(&indicator.content.as_ref())
                );
            }
            indicators += 1;
        }
    }
    assert_eq!(indicators, if compact { 3 } else { 1 });
}

#[test_case(false, false; "live")]
#[test_case(true, false; "restored")]
#[test_case(false, true; "cancelled")]
fn compact_batch_children_follow_snapshots(restored: bool, cancelled: bool) {
    const TOOL_ID: &str = "batch-1";
    const CHILD_SUMMARY: &str = "src/main.rs";
    const CHILD_DURATION_TEXT: &str = "(1.23s)";
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    panel.tool_start(start(TOOL_ID, "batch"));
    let snapshot = |style: &str| {
        BufferSnapshot::from_arc(Arc::new(vec![
            SnapshotLine {
                spans: vec![
                    SnapshotSpan {
                        text: "● ".into(),
                        style: SpanStyle::Named(style.into()),
                    },
                    SnapshotSpan {
                        text: "read> ".into(),
                        style: SpanStyle::Named("tool_prefix".into()),
                    },
                    SnapshotSpan {
                        text: CHILD_SUMMARY.into(),
                        style: SpanStyle::Default,
                    },
                    SnapshotSpan {
                        text: " (1234ms)".into(),
                        style: SpanStyle::Named("batch_duration_ms".into()),
                    },
                ],
            },
            snap_line("  output body"),
        ]))
    };
    let live = Arc::new(SharedBuf::new());
    if restored {
        panel.tool_done(done(TOOL_ID));
        panel.seal_open_group();
        if let DisplayRole::ToolGroup(group) = &mut panel.messages[0].role {
            group.started_at = None;
            group.duration = None;
            if let GroupEntry::Tool(batch) = &mut group.entries[0] {
                batch.started_at = None;
                batch.duration = None;
            }
        }
        panel.tool_snapshot(TOOL_ID, snapshot("tool_success"), Some(1));
    } else {
        live.set_lines(snapshot("spinner").lines.as_ref().clone());
        panel.register_live_buf(TOOL_ID.into(), Arc::clone(&live));
        let _ = panel.poll_live_bufs();
        if !cancelled {
            live.set_lines(snapshot("tool_success").lines.as_ref().clone());
        }
        if cancelled {
            panel.cancel_in_progress();
        } else {
            panel.tool_done(done(TOOL_ID));
            panel.seal_open_group();
        }
    }
    let DisplayRole::ToolGroup(group) = &panel.messages[0].role else {
        panic!()
    };
    let GroupEntry::Tool(batch) = &group.entries[0] else {
        panic!()
    };
    assert_eq!(batch.summary, "1 tool");
    assert_eq!(batch.children.len(), 1);
    assert_eq!(batch.children[0].name.as_ref(), "read");
    assert_eq!(batch.children[0].summary, CHILD_SUMMARY);
    assert_eq!(
        batch.children[0].duration,
        Some(Duration::from_millis(1234))
    );
    if restored {
        assert_eq!(batch.duration, Some(Duration::from_millis(1234)));
        assert_eq!(group.total_duration(), Duration::from_millis(1234));
    }
    assert_eq!(
        batch.children[0].status,
        if cancelled {
            ToolStatus::Error
        } else {
            ToolStatus::Success
        }
    );
    assert!(!panel.live_bufs.contains_key(TOOL_ID));

    toggle_first_compact_group(&mut panel, view_area());
    let target = panel.compact_target_at(2, view_area()).expect("child row");
    let seg_idx = panel.cache.find_by_tool_id(&target.group_id).unwrap();
    let shows_duration = |panel: &MessagesPanel| {
        panel.cache.get(seg_idx).unwrap().lines()[2]
            .to_string()
            .ends_with(CHILD_DURATION_TEXT)
    };
    assert_eq!(target.child, Some(0));
    assert!(!shows_duration(&panel));
    assert!(panel.set_hovered_compact(Some(CompactHover::Row(target))));
    assert!(shows_duration(&panel));
    assert!(panel.set_hovered_compact(None));
    assert!(!shows_duration(&panel));
}

#[test]
fn compact_batch_children_formats_toolcall_reason() {
    const TOOL_ID: &str = "batch-1";
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    let mut start_ev = start(TOOL_ID, "batch");
    start_ev.raw_input = Some(serde_json::json!({
        "tool_calls": [
            {
                "tool": "read",
                "parameters": {
                    "path": "src/main.rs",
                    "offset": 10,
                    "limit": 20,
                    "toolcall_reason": "reading main"
                }
            }
        ],
        "toolcall_reason": "batch read"
    }));
    panel.tool_start(start_ev);
    let snapshot = BufferSnapshot::from_arc(Arc::new(vec![SnapshotLine {
        spans: vec![
            SnapshotSpan {
                text: "● ".into(),
                style: SpanStyle::Named("tool_success".into()),
            },
            SnapshotSpan {
                text: "read> ".into(),
                style: SpanStyle::Named("tool_prefix".into()),
            },
            SnapshotSpan {
                text: "src/main.rs:10-29".into(),
                style: SpanStyle::Default,
            },
        ],
    }]));
    panel.tool_snapshot(TOOL_ID, snapshot, Some(1));
    let DisplayRole::ToolGroup(group) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(batch) = &group.entries[0] else {
        panic!("expected GroupEntry::Tool");
    };
    assert_eq!(batch.summary, "batch read · 1 tool");
    assert_eq!(batch.children.len(), 1);
    assert_eq!(batch.children[0].name.as_ref(), "read");
    assert_eq!(
        batch.children[0].summary,
        "reading main · src/main.rs:10-29"
    );
}

#[test]
fn compact_code_execution_children_come_from_state() {
    const TOOL_ID: &str = "ce-1";
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    let mut start_ev = start(TOOL_ID, "code_execution");
    start_ev.summary = "run script · 3 lines".into();
    start_ev.raw_input = Some(serde_json::json!({
        "code": "await gather(read({ path: 'src/main.rs' }), bash({ command: 'cargo check' }))",
        "toolcall_reason": "run script"
    }));
    panel.tool_start(start_ev);
    let mut done_ev = done(TOOL_ID);
    done_ev.tool = "code_execution".into();
    done_ev.output = Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
        text: "out".into(),
        instructions: None,
        state: Some(serde_json::json!({
            "calls": [
                {
                    "tool": "read",
                    "params": { "path": "src/main.rs", "toolcall_reason": "reading main" },
                    "status": "success",
                    "duration_ms": 120
                },
                {
                    "tool": "bash",
                    "params": { "command": "cargo check" },
                    "status": "error",
                    "duration_ms": 30
                }
            ]
        })),
        loaded_tools: Vec::new(),
        duration_ms: None,
    }));
    panel.tool_done(done_ev);
    panel.seal_open_group();
    let DisplayRole::ToolGroup(group) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(entry) = &group.entries[0] else {
        panic!("expected GroupEntry::Tool");
    };
    assert_eq!(entry.summary, "run script · 3 lines · 2 tools");
    assert_eq!(entry.children.len(), 2);
    assert_eq!(entry.children[0].name.as_ref(), "read");
    assert_eq!(entry.children[0].summary, "reading main · src/main.rs");
    assert_eq!(entry.children[0].status, ToolStatus::Success);
    assert_eq!(entry.children[1].name.as_ref(), "bash");
    assert_eq!(entry.children[1].status, ToolStatus::Error);
}

#[test]
fn compact_code_execution_merges_reasonless_children_but_counts_all_calls() {
    const TOOL_ID: &str = "ce-merge";
    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    let mut start_ev = start(TOOL_ID, "code_execution");
    start_ev.summary = "run script".into();
    panel.tool_start(start_ev);
    let mut done_ev = done(TOOL_ID);
    done_ev.tool = "code_execution".into();
    done_ev.output = Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
        text: "out".into(),
        instructions: None,
        state: Some(serde_json::json!({
            "calls": [
                {
                    "tool": "bash",
                    "params": { "command": "cargo check" },
                    "status": "success",
                    "duration_ms": 100
                },
                {
                    "tool": "bash",
                    "params": { "command": "cargo test" },
                    "status": "success",
                    "duration_ms": 50
                }
            ]
        })),
        loaded_tools: Vec::new(),
        duration_ms: None,
    }));
    panel.tool_done(done_ev);
    panel.seal_open_group();
    let DisplayRole::ToolGroup(group) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(entry) = &group.entries[0] else {
        panic!("expected GroupEntry::Tool");
    };
    assert_eq!(entry.summary, "run script · 2 tools");
    assert_eq!(entry.children.len(), 1);
    assert_eq!(entry.children[0].count, 2);
    assert_eq!(
        entry.children[0].duration,
        Some(std::time::Duration::from_millis(150))
    );
}

#[test]
fn compact_tools_state_text_transitions() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    // 1. Pending: receiving args
    panel.tool_pending("call-1".into(), "edit");
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let tl1 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h1: String = tl1.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h1.contains("Receiving tool arguments…"));

    // 2. Start: calling
    panel.tool_start(start("call-1", "edit"));
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let tl2 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h2: String = tl2.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h2.contains("Running… · 1 tool"));

    panel.tool_done(done("call-1"));
    panel.seal_open_group();
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let tl3 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    assert_eq!(tl3.lines.len(), 1);
    assert!(tl3.lines[0].to_string().ends_with("1 hidden"));
    let h3: String = tl3.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h3.contains("Worked for"));

    // 4. Multiple tools completed: worked for
    let mut group2 = ToolGroupRole {
        id: "group-2".into(),
        sealed: true,
        entries: vec![
            GroupEntry::Tool(Box::new(GroupToolEntry {
                id: "c1".into(),
                name: Arc::from("edit"),
                summary: "a.rs".into(),
                raw_input: None,
                children: Vec::new(),
                count: 1,
                status: ToolStatus::Success,
                receiving_args: false,
                started_at: None,
                duration: Some(std::time::Duration::from_millis(100)),
                detail: None,
            })),
            GroupEntry::Tool(Box::new(GroupToolEntry {
                id: "c2".into(),
                name: Arc::from("bash"),
                summary: "test".into(),
                raw_input: None,
                children: Vec::new(),
                count: 1,
                status: ToolStatus::Success,
                receiving_args: false,
                started_at: None,
                duration: Some(std::time::Duration::from_millis(200)),
                detail: None,
            })),
        ],
        started_at: None,
        duration: None,
        waiting_since: None,
        expanded: false,
    };
    let tl4 =
        tool_group::build_tool_group_lines(&group2, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h4: String = tl4.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h4.contains("Worked for 300ms"));

    // 5. Mixed with thinking: worked for
    group2.entries.insert(
        0,
        GroupEntry::Thinking(GroupThinkingEntry {
            id: 0,
            text: "think".into(),
            tokens: 10,
            active: false,
            started_at: None,
            duration: None,
        }),
    );
    let tl5 =
        tool_group::build_tool_group_lines(&group2, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h5: String = tl5.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h5.contains("Worked for 300ms"));
}

#[test]
fn compact_tools_waiting_for_response_on_ensure_active_group() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());
    panel.ensure_active_group();

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(!g.sealed);
    let tl = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h: String = tl.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h.contains("Waiting for a response…"));

    // Tool finishes but group unsealed -> waiting for response...
    panel.tool_pending("c1".into(), "edit");
    panel.tool_start(start("c1", "edit"));
    panel.tool_done(done("c1"));

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(!g.sealed);
    let tl2 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h2: String = tl2.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h2.contains("Waiting for a response…"));
    assert!(!h2.contains("Worked for"));

    // Next tool arrives
    panel.tool_pending("c2".into(), "bash");
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(!g.sealed);
    let tl3 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h3: String = tl3.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h3.contains("Receiving tool arguments…"));

    // Sealed via text delta
    panel.tool_start(start("c2", "bash"));
    panel.tool_done(done("c2"));
    panel.text_delta("all done");

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    assert!(g.sealed);
    let tl4 = tool_group::build_tool_group_lines(g, 80, 0, tool_group::DEFAULT_COMPACT_LINES, None);
    let h4: String = tl4.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(h4.contains("Worked for"));
}

#[test]
fn compact_tools_ensure_active_group_popped_when_text_starts_first() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.ensure_active_group();
    assert_eq!(panel.messages.len(), 1);

    // Text output arrives before any tools/thinking -> empty group popped
    panel.text_delta("I am going to help you");
    assert_eq!(panel.messages.len(), 0);

    // Tool call arrives -> flushed text message sits ahead of the tool group
    panel.tool_pending("call-1".into(), "edit");
    assert_eq!(panel.messages.len(), 2);
    assert_eq!(panel.messages[0].role, DisplayRole::Assistant);
    assert_eq!(panel.messages[0].text, "I am going to help you");
    assert!(matches!(panel.messages[1].role, DisplayRole::ToolGroup(_)));
}

#[test]
fn compact_tools_groups_separated_by_output_and_consecutive_tools_merged() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.ensure_active_group();
    // Turn 1: text output then tool
    panel.text_delta("first output");
    panel.tool_start(start("t1", "batch"));
    panel.tool_done(done("t1"));

    // Turn 2: tool without text output -> merges into group 1
    panel.tool_start(start("t2", "batch"));
    panel.tool_done(done("t2"));

    // Turn 3: text output seals group 1, then tool starts group 2
    panel.text_delta("second output");
    panel.tool_start(start("t3", "batch"));
    panel.tool_done(done("t3"));

    // Turn 4: thinking and tool merge into group 2
    panel.thinking_delta("generating visuals");
    panel.tool_start(start("t4", "batch"));

    // Assert the layout: [Assistant, ToolGroup 1, Assistant, ToolGroup 2]
    assert_eq!(panel.messages.len(), 4);

    assert_eq!(panel.messages[0].role, DisplayRole::Assistant);
    assert_eq!(panel.messages[0].text, "first output");

    let DisplayRole::ToolGroup(g1) = &panel.messages[1].role else {
        panic!("expected ToolGroup 1");
    };
    assert!(g1.sealed);
    assert_eq!(g1.entries.len(), 2);

    assert_eq!(panel.messages[2].role, DisplayRole::Assistant);
    assert_eq!(panel.messages[2].text, "second output");

    let DisplayRole::ToolGroup(g2) = &panel.messages[3].role else {
        panic!("expected ToolGroup 2");
    };
    assert!(!g2.sealed);
    assert_eq!(g2.entries.len(), 3);
}

#[test]
fn compact_tools_cancel_in_progress_drops_empty_waiting_group() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.ensure_active_group();
    assert_eq!(panel.messages.len(), 1);

    panel.cancel_in_progress();
    assert_eq!(panel.messages.len(), 0);
}

#[test_case("index", None, INDEX_HEADER, INDEX_HEADER ; "index_uses_header")]
#[test_case(TASK_TOOL_NAME, Some(serde_json::json!({"name": "Hawk", "description": "find middleware"})), "Hawk: find middleware", "Hawk · find middleware" ; "task_keeps_compact_title")]
fn compact_tools_header_snapshot_updates_group_entry_summary(
    tool: &str,
    raw_input: Option<serde_json::Value>,
    header: &str,
    expected: &str,
) {
    const TOOL_ID: &str = "tool-1";

    let mut panel = MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    );
    panel.tool_start(ToolStartEvent {
        raw_input,
        ..start(TOOL_ID, tool)
    });
    panel.tool_done(done(TOOL_ID));
    panel.seal_open_group();
    toggle_first_compact_group(&mut panel, view_area());

    panel.tool_header_snapshot(TOOL_ID, BufferSnapshot::plain_text(header.into()), Some(1));

    let DisplayRole::ToolGroup(group) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(entry) = &group.entries[0] else {
        panic!("expected GroupEntry::Tool");
    };
    assert_eq!(entry.summary, expected);
    assert!(
        panel.cache.segments()[0].lines()[1]
            .to_string()
            .contains(expected)
    );
}

#[test]
fn compact_tools_thinking_and_tool_include_waiting_time() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());
    panel.ensure_active_group();

    // 1. Simulate 2s wait before thinking arrives
    if let DisplayRole::ToolGroup(g) = &mut panel.messages[0].role {
        g.waiting_since = Some(Instant::now() - Duration::from_millis(2000));
    }
    panel.thinking_delta("deep thought");
    panel.tool_pending("c1".into(), "bash");

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let GroupEntry::Thinking(th) = &g.entries[0] else {
        panic!()
    };
    assert!(th.duration.unwrap() >= Duration::from_millis(2000));

    // 2. Tool 1 finishes, starts waiting for response
    panel.tool_start(start("c1", "bash"));
    panel.tool_done(done("c1"));

    // 3. Simulate 1.5s wait before second thinking arrives mid-group
    if let DisplayRole::ToolGroup(g) = &mut panel.messages[0].role {
        g.waiting_since = Some(Instant::now() - Duration::from_millis(1500));
    }
    panel.thinking_delta("another thought");
    panel.seal_open_group();

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let GroupEntry::Thinking(th2) = &g.entries[2] else {
        panic!()
    };
    assert!(th2.duration.unwrap() >= Duration::from_millis(1500));
}

#[test]
fn compact_tools_direct_tool_call_includes_waiting_time() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());
    panel.ensure_active_group();

    // Simulate 3s wait before direct tool call arrives without thinking
    if let DisplayRole::ToolGroup(g) = &mut panel.messages[0].role {
        g.waiting_since = Some(Instant::now() - Duration::from_millis(3000));
    }
    panel.tool_pending("c1".into(), "read");
    panel.tool_start(start("c1", "read"));
    panel.tool_done(done("c1"));

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!()
    };
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!()
    };
    assert!(t.duration.unwrap() >= Duration::from_millis(3000));
}

const LEFT_PAD_MSG: &str = "leftmost column must be blank padding";
const MESSAGE_START_CHAR: &str = "❯";
const COMPACT_GROUP_START_CHAR: &str = "✓";

#[test]
fn messages_panel_renders_with_left_padding() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(DisplayRole::User, "hello".into()));
    let terminal = render(&mut panel, 80, 10);
    let buf = terminal.backend().buffer();

    for y in 0..buf.area.height {
        assert_eq!(buf[(0, y)].symbol(), " ", "{LEFT_PAD_MSG}");
    }
    assert_eq!(buf[(1, 0)].symbol(), MESSAGE_START_CHAR);
}

#[test]
fn compact_tool_group_renders_aligned_with_panel_left_padding() {
    let config = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(config, EventHandle::disconnected_for_test());
    let group = ToolGroupRole {
        id: "compact-group-0".into(),
        sealed: true,
        entries: vec![GroupEntry::Tool(Box::new(GroupToolEntry {
            id: "call-1".into(),
            name: Arc::from("bash"),
            summary: "ls".into(),
            raw_input: None,
            children: Vec::new(),
            count: 1,
            status: ToolStatus::Success,
            receiving_args: false,
            started_at: None,
            duration: Some(Duration::from_millis(100)),
            detail: None,
        }))],
        started_at: None,
        duration: Some(Duration::from_secs(1)),
        waiting_since: None,
        expanded: false,
    };
    panel.push(DisplayMessage::new(
        DisplayRole::ToolGroup(Box::new(group)),
        String::new(),
    ));
    let terminal = render(&mut panel, 80, 10);
    let buf = terminal.backend().buffer();

    assert_eq!(buf[(0, 0)].symbol(), " ", "{LEFT_PAD_MSG}");
    assert_eq!(buf[(1, 0)].symbol(), COMPACT_GROUP_START_CHAR);
}

const MOVABLE_ID: &str = "t1";
const NARROW_WIDTH: u16 = 24;
const RECEIPT: &str = "Moved to the background. Last 2 lines: Running unittests";
const STREAMED: &str = "streamed output";
const COMMAND: &str = "cargo test";
const NEW_COMMAND: &str = "cargo test --workspace";
const CLICK_HINT: &str = "click to open";
const ELAPSED_MINUTE: &str = "1m";
const ELAPSED_SECS: u64 = 72;
const NOTICE_TEXT: &str = "Background bash finished: cargo test";
const NOTICE_DETAIL: &str = "all 8175 tests passed";

fn movable_panel(movable: bool) -> MessagesPanel {
    let mut panel = panel_with_tools(&[(MOVABLE_ID, BASH_TOOL_NAME)]);
    panel.messages[0].timestamp = None;
    panel.set_tool_movable(MOVABLE_ID, movable);
    panel
}

fn header_line<'a>(panel: &'a MessagesPanel, id: &str) -> &'a Line<'static> {
    let index = panel.cache.find_by_tool_id(id).unwrap();
    &panel.cache.get(index).unwrap().lines()[0]
}

fn header_gutter(panel: &MessagesPanel, id: &str) -> Span<'static> {
    let index = panel.cache.find_by_tool_id(id).unwrap();
    panel.cache.get(index).unwrap().gutter.clone().unwrap()
}

fn header_text(panel: &MessagesPanel, id: &str) -> String {
    header_line(panel, id)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn backgrounded_done(receipt: &str) -> ToolDoneEvent {
    ToolDoneEvent {
        output: Arc::new(ToolOutput::Plain(receipt.into())),
        backgrounded: true,
        ..done(MOVABLE_ID)
    }
}

fn moved_panel() -> MessagesPanel {
    let mut panel = panel_with_tools(&[(MOVABLE_ID, BASH_TOOL_NAME)]);
    panel.tool_done(backgrounded_done(RECEIPT));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    panel
}

#[test_case(VIEW_WIDTH, true ; "room_for_hint")]
#[test_case(NARROW_WIDTH, false ; "no_room_drops_hint")]
fn movable_hint_is_right_aligned_and_never_shifts_header(width: u16, shown: bool) {
    let mut plain = movable_panel(false);
    let mut movable = movable_panel(true);
    render(&mut plain, width, VIEW_HEIGHT);
    render(&mut movable, width, VIEW_HEIGHT);

    let plain_header = header_text(&plain, MOVABLE_ID);
    let movable_header = header_text(&movable, MOVABLE_ID);
    assert!(movable_header.starts_with(&plain_header));
    assert_eq!(movable_header == plain_header, !shown);
    assert_eq!(movable_header.ends_with(MOVABLE_HINT), shown);
    let hint_end = hint_columns(header_line(&movable, MOVABLE_ID)).map(|cols| cols.end);
    assert_eq!(hint_end, shown.then_some(width - GUTTER_COLS - 3));
}

#[test]
fn movable_hint_disappears_after_tool_done() {
    let mut panel = movable_panel(true);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(hint_columns(header_line(&panel, MOVABLE_ID)).is_some());

    panel.tool_done(done(MOVABLE_ID));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(hint_columns(header_line(&panel, MOVABLE_ID)).is_none());
    assert!(!panel.messages[0].movable);
}

/// The hint's columns are the body's own, so the panel's offset and the
/// gutter both shift them.
#[test]
fn clicking_the_hint_counts_from_the_panels_left_edge() {
    const PANEL_X: u16 = 4;
    let mut panel = movable_panel(true);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let cols = hint_columns(header_line(&panel, MOVABLE_ID)).unwrap();
    let area = Rect {
        x: PANEL_X,
        ..view_area()
    };
    let offset = PANEL_X + 1 + GUTTER_COLS;

    for col in [cols.start, cols.end - 1] {
        assert_eq!(
            panel.handle_click(0, col + offset, area),
            ClickOutcome::MoveCall(MOVABLE_ID.into())
        );
    }
    assert_eq!(
        panel.handle_click(0, cols.start + offset - 1, area),
        ClickOutcome::None
    );
}

#[test]
fn clicking_a_moved_row_opens_its_task() {
    let mut panel = moved_panel();
    assert_eq!(
        panel.handle_click(0, 0, view_area()),
        ClickOutcome::OpenTask(MOVABLE_ID.into())
    );
}

/// Its body moved to the task's tab, so there is nothing left to unfold.
#[test]
fn a_moved_row_takes_no_toggle() {
    let mut panel = moved_panel();
    assert_eq!(panel.toggle_click(0, view_area()), ClickOutcome::None);
}

/// The row keeps the lines that say what runs, from the move on. The colored
/// command can land after the move, so the row keeps following the buf.
#[test]
fn a_moved_row_keeps_its_head_and_follows_it() {
    let buf = Arc::new(maki_agent::SharedBuf::new());
    buf.set_lines_with_head(vec![snap_line(COMMAND), snap_line(STREAMED)], 1);
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start(MOVABLE_ID, BASH_TOOL_NAME));
    panel.register_live_buf(MOVABLE_ID.into(), Arc::clone(&buf));
    panel.tool_done(backgrounded_done(RECEIPT));

    let text = view_text(&mut panel);
    assert!(text.contains(COMMAND), "{text}");
    assert!(!text.contains(RECEIPT), "{text}");
    assert!(!text.contains(STREAMED), "{text}");
    assert!(text.contains(BACKGROUND_INDICATOR.trim()), "{text}");
    assert!(!text.contains(TOOL_INDICATOR.trim()), "{text}");
    assert!(text.contains(CLICK_HINT), "{text}");

    buf.set_lines_with_head(vec![snap_line(NEW_COMMAND), snap_line(STREAMED)], 1);
    assert_eq!(panel.tick(), Dirty::YES);
    assert!(view_text(&mut panel).contains(NEW_COMMAND));
}

/// A long moved call outlives many quick calls after it, and those must not
/// evict it from what the panel polls before its outcome lands. A move that
/// races Esc lands on a row Esc already ended, and streams again all the same.
#[test_case(false ; "moved_while_running")]
#[test_case(true ; "moved_after_esc")]
fn a_moved_row_follows_its_buf_until_its_outcome(esc_first: bool) {
    let buf = Arc::new(maki_agent::SharedBuf::new());
    buf.set_lines_with_head(vec![snap_line(COMMAND)], 1);
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start(MOVABLE_ID, BASH_TOOL_NAME));
    panel.register_live_buf(MOVABLE_ID.into(), Arc::clone(&buf));
    if esc_first {
        panel.cancel_in_progress();
    }
    panel.tool_done(backgrounded_done(RECEIPT));
    for i in 0..=WARM_TOOL_CAP {
        finish_with_live_buf(&mut panel, &format!("quick{i}"), STREAMED, false);
    }

    buf.set_lines_with_head(vec![snap_line(NEW_COMMAND)], 1);
    assert_eq!(panel.poll_live_bufs(), Dirty::YES);
    let snapshot = panel
        .find_tool_msg(MOVABLE_ID)
        .unwrap()
        .render_snapshot
        .as_ref();
    assert_eq!(
        snapshot.map(BufferSnapshot::text).as_deref(),
        Some(NEW_COMMAND)
    );

    panel.set_background_outcome(MOVABLE_ID, BackgroundOutcome::Done);
    assert!(!panel.live_bufs.contains_key(MOVABLE_ID));
}

fn unstruck_cancelled(theme: &Theme) -> Style {
    theme.todo_cancelled.remove_modifier(Modifier::CROSSED_OUT)
}

#[test_case(None, BACKGROUND_INDICATOR, |t| t.tool_dim ; "running")]
#[test_case(Some(BackgroundOutcome::Done), TOOL_INDICATOR, |t| t.tool_success ; "done")]
#[test_case(Some(BackgroundOutcome::Error), TOOL_INDICATOR, |t| t.tool_error ; "error")]
#[test_case(Some(BackgroundOutcome::Cancelled), TOOL_INDICATOR, unstruck_cancelled ; "cancelled")]
#[test_case(Some(BackgroundOutcome::Lost), TOOL_INDICATOR, unstruck_cancelled ; "lost")]
fn badge_outcome_switches_indicator(
    outcome: Option<BackgroundOutcome>,
    glyph: &str,
    style: fn(&Theme) -> Style,
) {
    let mut panel = moved_panel();
    if let Some(outcome) = outcome {
        panel.set_background_outcome(MOVABLE_ID, outcome);
    }
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let indicator = header_gutter(&panel, MOVABLE_ID);
    assert_eq!(indicator.content, glyph);
    assert_eq!(indicator.style, style(&theme::current()));
    assert_eq!(
        header_text(&panel, MOVABLE_ID).contains(CLICK_HINT),
        outcome.is_none()
    );
}

#[test]
fn moved_row_shows_elapsed_since_the_move() {
    let mut panel = moved_panel();
    panel.set_tool_background(
        MOVABLE_ID,
        BackgroundBadge {
            id: MOVABLE_ID.into(),
            started_at: Instant::now().checked_sub(Duration::from_secs(ELAPSED_SECS)),
            outcome: None,
        },
    );
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(header_text(&panel, MOVABLE_ID).contains(ELAPSED_MINUTE));
}

const COMPACT_OUTPUT: &str = "listed two files";
const COMPACT_THINKING: &str = "the build fails on the unused import";
const TITLE_OPENS_NOTHING: &str = "the group title is not a call";

fn compact_panel() -> MessagesPanel {
    MessagesPanel::new(
        UiConfig {
            compact_tools: true,
            ..Default::default()
        },
        EventHandle::disconnected_for_test(),
    )
}

#[test]
fn compact_row_click_names_the_call_and_skips_the_title() {
    let mut panel = compact_panel();
    let mut start_ev = start("call-1", BASH_TOOL_NAME);
    start_ev.raw_input = Some(serde_json::json!({ "command": "ls" }));
    panel.tool_start(start_ev);
    panel.thinking_delta(COMPACT_THINKING);
    panel.tool_done(ToolDoneEvent {
        output: Arc::new(ToolOutput::Plain(COMPACT_OUTPUT.into())),
        ..done("call-1")
    });
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    assert_eq!(
        panel.compact_target_at(0, view_area()),
        None,
        "{TITLE_OPENS_NOTHING}"
    );
    let tool = panel.compact_target_at(1, view_area()).expect("tool row");
    assert_eq!(tool.entry, 0);
    assert_eq!(tool.child, None);
    let thinking = panel
        .compact_target_at(2, view_area())
        .expect("thinking row");
    assert_eq!(thinking.entry, 1);
    assert_eq!(thinking.child, None);
    assert_eq!(panel.handle_click(1, 0, view_area()), ClickOutcome::None);
    assert_eq!(
        panel.handle_click(1, 4, view_area()),
        ClickOutcome::OpenCompact(tool)
    );
}

#[test]
fn compact_batch_child_click_names_the_child() {
    let mut panel = compact_panel();
    let mut start_ev = start("batch-1", "batch");
    start_ev.raw_input = Some(serde_json::json!({
        "tool_calls": [{ "tool": "read", "parameters": { "path": "src/main.rs" } }]
    }));
    panel.tool_start(start_ev);
    panel.tool_snapshot(
        "batch-1",
        BufferSnapshot::from_arc(Arc::new(vec![SnapshotLine {
            spans: vec![
                SnapshotSpan {
                    text: "● ".into(),
                    style: SpanStyle::Named("tool_success".into()),
                },
                SnapshotSpan {
                    text: "read> ".into(),
                    style: SpanStyle::Named("tool_prefix".into()),
                },
                SnapshotSpan {
                    text: "src/main.rs".into(),
                    style: SpanStyle::Default,
                },
            ],
        }])),
        None,
    );
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let child = panel.compact_target_at(2, view_area()).expect("child row");
    assert_eq!(child.entry, 0);
    assert_eq!(child.child, Some(0));
    assert_eq!(panel.handle_click(2, 0, view_area()), ClickOutcome::None);
    assert_eq!(
        panel.handle_click(2, 7, view_area()),
        ClickOutcome::OpenCompact(child)
    );
}

#[test]
fn compact_code_execution_child_hovers_duration_but_cannot_open() {
    const TOOL_ID: &str = "ce-1";
    const CHILD_DURATION_TEXT: &str = "(120ms)";
    let mut panel = compact_panel();
    let mut start_ev = start(TOOL_ID, "code_execution");
    start_ev.raw_input = Some(serde_json::json!({ "code": "await read({ path: 'src/main.rs' })" }));
    panel.tool_start(start_ev);
    panel.tool_done(ToolDoneEvent {
        tool: "code_execution".into(),
        output: Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
            text: "out".into(),
            instructions: None,
            state: Some(serde_json::json!({
                "calls": [{
                    "tool": "read",
                    "params": { "path": "src/main.rs" },
                    "status": "success",
                    "duration_ms": 120
                }]
            })),
            loaded_tools: Vec::new(),
            duration_ms: None,
        })),
        ..done(TOOL_ID)
    });
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let child = panel.compact_target_at(2, view_area()).expect("child row");
    assert_eq!(child.child, Some(0));
    let seg_idx = panel.cache.find_by_tool_id(&child.group_id).unwrap();
    assert!(panel.set_hovered_compact(Some(CompactHover::Row(child.clone()))));
    let hovered_row = panel.cache.get(seg_idx).unwrap().lines()[2].clone();
    assert!(hovered_row.to_string().ends_with(CHILD_DURATION_TEXT));
    assert!(!hovered_row.to_string().contains('✓'));
    assert!(
        !hovered_row.spans[2]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_ne!(
        panel.handle_click(2, 7, view_area()),
        ClickOutcome::OpenCompact(child)
    );

    let parent = panel.compact_target_at(1, view_area()).expect("parent row");
    assert_eq!(parent.child, None);
    assert_eq!(
        panel.handle_click(1, 4, view_area()),
        ClickOutcome::OpenCompact(parent)
    );
}

#[test]
fn hovering_compact_row_switches_icon_to_open_symbol_and_reverts() {
    let mut panel = compact_panel();
    let mut start_ev = start("call-1", BASH_TOOL_NAME);
    start_ev.raw_input = Some(serde_json::json!({ "command": "ls" }));
    panel.tool_start(start_ev);
    panel.tool_done(ToolDoneEvent {
        output: Arc::new(ToolOutput::Plain(COMPACT_OUTPUT.into())),
        ..done("call-1")
    });
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let target = panel.compact_target_at(1, view_area()).expect("target");

    let seg_idx = panel.cache.find_by_tool_id(&target.group_id).unwrap();
    let line_before = &panel.cache.get(seg_idx).unwrap().lines()[1];
    assert_eq!(line_before.spans[1].content, "✓ ");

    let changed = panel.set_hovered_compact(Some(CompactHover::Row(target.clone())));
    assert!(changed);
    let line_hovered = &panel.cache.get(seg_idx).unwrap().lines()[1];
    assert_eq!(line_hovered.spans[1].content, tool_group::COMPACT_OPEN_ICON);
    assert_eq!(line_hovered.spans[1].style, theme::current().accent);

    assert!(!panel.set_hovered_compact(Some(CompactHover::Row(target.clone()))));

    assert_eq!(
        panel.handle_click(1, 7, view_area()),
        ClickOutcome::OpenCompact(target.clone())
    );
    assert_eq!(
        panel.handle_click(1, 4, view_area()),
        ClickOutcome::OpenCompact(target.clone())
    );

    let cleared = panel.set_hovered_compact(None);
    assert!(cleared);
    let line_after = &panel.cache.get(seg_idx).unwrap().lines()[1];
    assert_eq!(line_after.spans[1].content, "✓ ");
    assert_eq!(line_after.spans[1].style, theme::current().tool_success);

    assert_eq!(panel.handle_click(1, 7, view_area()), ClickOutcome::None);
    assert_eq!(
        panel.handle_click(1, 4, view_area()),
        ClickOutcome::OpenCompact(target)
    );
}

fn panel_with_active_group(tools: usize, thinking: usize, limit: usize) -> MessagesPanel {
    let mut panel = panel_with_sealed_groups(tools, thinking, 1);
    panel.compact_lines = limit;
    let DisplayRole::ToolGroup(group) = &mut panel.messages[0].role else {
        panic!()
    };
    group.sealed = false;
    group.expanded = false;
    panel
}

fn toggle_first_compact_group(panel: &mut MessagesPanel, area: Rect) {
    render(panel, area.width, area.height);
    let seg = &panel.cache.segments()[0];
    let col =
        seg.left_cols(area.width) + tool_group::toggle_columns(&seg.lines()[0]).unwrap().start;
    assert_eq!(panel.handle_click(0, col, area), ClickOutcome::Handled);
}

#[test_case(0; "header_only")]
#[test_case(3; "custom_window")]
#[test_case(10; "default_window")]
fn compact_header_toggles_rows_and_sealing_resets_expansion(limit: usize) {
    const TOTAL: usize = 15;
    let mut panel = panel_with_active_group(TOTAL, 0, limit);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let area = view_area();
    let seg = &panel.cache.segments()[0];
    assert_eq!(seg.lines().len(), limit + 1);
    let header = &seg.lines()[0];
    assert!(
        header
            .to_string()
            .ends_with(&format!(" · {} hidden", TOTAL - limit))
    );
    let col = seg.left_cols(area.width) + tool_group::toggle_columns(header).unwrap().start;
    if limit > 0 {
        assert_eq!(
            panel.compact_target_at(1, area).unwrap().entry,
            TOTAL - limit
        );
        assert_eq!(
            panel.compact_target_at(limit as u16, area).unwrap().entry,
            TOTAL - 1
        );
    }
    assert_eq!(panel.handle_click(0, col - 1, area), ClickOutcome::None);
    let hover = panel.compact_hover_at(0, col, area);
    assert!(matches!(hover, Some(CompactHover::Toggle(_))));
    panel.set_hovered_compact(hover);
    let label = panel.cache.segments()[0].lines()[0].spans.last().unwrap();
    assert!(label.style.add_modifier.contains(Modifier::UNDERLINED));
    assert_eq!(panel.handle_click(0, col, area), ClickOutcome::Handled);
    assert_eq!(panel.compact_target_at(1, area).unwrap().entry, 0);
    assert_eq!(
        panel.compact_target_at(TOTAL as u16, area).unwrap().entry,
        TOTAL - 1
    );
    assert!(panel.hovered_compact().is_none());
    panel.seal_open_group();
    let area = Rect::new(0, 0, VIEW_WIDTH, TOTAL as u16 / 2);
    let folded = buffer_text(&render(&mut panel, area.width, area.height));
    assert!(folded.contains(&format!("{TOTAL} hidden")));
    assert_eq!(panel.cache.segments()[0].lines().len(), 1);
    toggle_first_compact_group(&mut panel, area);
    let expanded = buffer_text(&render(&mut panel, area.width, area.height));
    assert!(expanded.contains(&format!("{TOTAL} shown")));
    assert_eq!(panel.cache.segments()[0].lines().len(), TOTAL + 1);
    toggle_first_compact_group(&mut panel, area);
    assert_eq!(
        buffer_text(&render(&mut panel, area.width, area.height)),
        folded
    );
}

#[test_case(VIEW_WIDTH; "normal")]
#[test_case(NARROW_WIDTH; "narrow")]
#[test_case(12; "shorter_than_tool_name")]
fn compact_window_keeps_scroll_stable_on_batch_completion(width: u16) {
    const HEIGHT: u16 = 10;
    const LIMIT: usize = 3;
    const CALL: &str = "sandbox";
    let mut panel = compact_panel();
    panel.compact_lines = LIMIT;
    panel.push(DisplayMessage::new(
        DisplayRole::User,
        (0..VIEW_HEIGHT)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    ));
    for id in ["a", "b", "c"] {
        panel.tool_start(start(id, BASH_TOOL_NAME));
        panel.tool_done(done(id));
    }
    let before = render(&mut panel, width, HEIGHT);
    let scroll = panel.scroll_pos();
    let check = |panel: &mut MessagesPanel| {
        let after = render(panel, width, HEIGHT);
        assert!(panel.auto_scroll());
        assert_eq!(panel.scroll_pos(), scroll);
        let seg = panel.cache.segments().last().unwrap();
        assert_eq!(seg.text_height(width), LIMIT as u16 + 1);
        assert!(tool_group::toggle_columns(&seg.lines()[0]).is_some());
        for y in 0..HEIGHT - LIMIT as u16 - 1 {
            for x in 0..width {
                assert_eq!(
                    before.backend().buffer()[(x, y)],
                    after.backend().buffer()[(x, y)]
                );
            }
        }
    };
    let mut event = start(CALL, tool_group::CODE_EXECUTION_TOOL);
    event.summary = GROUP_RESIZE_TEXT.into();
    panel.tool_start(event);
    check(&mut panel);
    panel.tool_done(ToolDoneEvent {
        tool: tool_group::CODE_EXECUTION_TOOL.into(),
        output: Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
            state: Some(serde_json::json!({"calls": [
                {"tool":"glob", "status":"success"},
                {"tool":"read", "status":"success", "annotation":"20 of 300 lines"},
                {"tool":"read", "status":"success", "annotation":"25 of 372 lines"},
                {"tool":"mdserver__search_documents", "status":"success", "duration_ms":100}
            ]})),
            ..String::new().into()
        })),
        ..done(CALL)
    });
    check(&mut panel);
    let area = Rect::new(0, 0, width, HEIGHT);
    let parent = panel.compact_target_at(HEIGHT - 3, area).unwrap();
    assert_eq!((parent.entry, parent.child), (3, None));
    let child = panel.compact_target_at(HEIGHT - 2, area).unwrap();
    assert_eq!((child.entry, child.child), (3, Some(1)));
    if width == VIEW_WIDTH {
        let lines = panel.cache.segments().last().unwrap().lines();
        assert!(lines[0].to_string().ends_with("4 hidden"));
        assert!(lines[2].to_string().contains("read ×2 · 45/672 lines"));
    }
    let hover = panel.compact_hover_at(HEIGHT - 1, 2, area);
    panel.set_hovered_compact(hover);
    check(&mut panel);
    panel.seal_open_group();
    render(&mut panel, width, HEIGHT);
    let lines = panel.cache.segments().last().unwrap().lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].to_string().ends_with("7 hidden"));
}

#[test_case(1, 0; "keeps_parent_only")]
#[test_case(2, 1; "keeps_last_child")]
#[test_case(3, 2; "keeps_two_children")]
fn compact_window_preserves_batch_child_targets(limit: usize, visible_children: usize) {
    const CHILDREN: usize = 4;
    let mut panel = panel_with_active_group(1, 1, limit);
    let DisplayRole::ToolGroup(group) = &mut panel.messages[0].role else {
        panic!()
    };
    let GroupEntry::Tool(tool) = &mut group.entries[1] else {
        panic!()
    };
    let child = tool.as_ref().clone();
    tool.name = tool_group::BATCH_TOOL.into();
    tool.children = vec![child; CHILDREN];
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let area = view_area();
    let parent = panel.compact_target_at(1, area).unwrap();
    assert_eq!((parent.entry, parent.child), (1, None));
    for idx in 0..visible_children {
        let row = idx as u16 + 2;
        let target = panel.compact_target_at(row, area).unwrap();
        assert_eq!(
            (target.entry, target.child),
            (1, Some(CHILDREN - visible_children + idx))
        );
        let hover = panel.compact_hover_at(row, 9, area);
        panel.set_hovered_compact(hover);
        assert_eq!(
            panel.handle_click(row, 9, area),
            ClickOutcome::OpenCompact(target)
        );
    }
    assert_eq!(panel.cache.segments()[0].lines().len(), limit + 1);
}

fn notice_panel(detail: Option<&str>) -> MessagesPanel {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let mut notice = DisplayMessage::new(DisplayRole::Notice, NOTICE_TEXT.into());
    notice.detail = detail.map(|text| NoticeDetail {
        text: text.into(),
        markdown: false,
    });
    panel.push(notice);
    panel
}

#[test]
fn notice_detail_expands_then_collapses_on_click() {
    let mut panel = notice_panel(Some(NOTICE_DETAIL));
    assert!(!view_text(&mut panel).contains(NOTICE_DETAIL));

    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::Handled);
    assert!(view_text(&mut panel).contains(NOTICE_DETAIL));

    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::Handled);
    assert!(!view_text(&mut panel).contains(NOTICE_DETAIL));
}

#[test_case(None, None ; "plain_notice")]
#[test_case(Some(BackgroundOutcome::Error), Some(|t: &Theme| t.tool_error) ; "failed_task")]
#[test_case(Some(BackgroundOutcome::Done), Some(|t: &Theme| t.tool_success) ; "done_task")]
fn a_task_notice_opens_with_its_ending_dot(
    task_end: Option<BackgroundOutcome>,
    style: Option<fn(&Theme) -> Style>,
) {
    let mut panel = notice_panel(None);
    panel.messages[0].task_end = task_end;
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let gutter = panel.cache.get(0).unwrap().gutter.clone();
    let dot = gutter
        .filter(|gutter| gutter.content == TOOL_INDICATOR)
        .map(|gutter| gutter.style);
    assert_eq!(dot, style.map(|style| style(&theme::current())));
}

/// A mid-task report settles no task but carries a body, so it draws the
/// report icon instead of a blank gutter.
#[test]
fn a_report_notice_shows_the_report_icon() {
    let mut panel = notice_panel(Some(NOTICE_DETAIL));
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);

    let gutter = panel.cache.get(0).unwrap().gutter.clone().unwrap();
    assert_eq!(gutter.content, REPORT_INDICATOR);
    assert_eq!(gutter.style, theme::current().tool_dim);
}

#[test]
fn long_report_stays_on_one_line_and_keeps_its_expand_arrow() {
    const NARROW_WIDTH: u16 = 24;
    let mut panel = notice_panel(Some(NOTICE_DETAIL));
    panel.messages[0].text = GROUP_RESIZE_TEXT.into();

    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let narrow = buffer_text(&render(&mut panel, NARROW_WIDTH, VIEW_HEIGHT));
    let rows: Vec<_> = narrow
        .lines()
        .map(str::trim_end)
        .filter(|row| !row.is_empty())
        .collect();
    let [preview] = rows.as_slice() else {
        panic!("the collapsed report should fit on one row: {rows:?}");
    };
    assert!(
        preview.trim_start().starts_with(REPORT_INDICATOR),
        "{preview}"
    );
    assert!(preview.ends_with(NOTICE_COLLAPSED_MARK), "{preview}");

    let area = Rect::new(0, 0, NARROW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.handle_click(0, 0, area), ClickOutcome::Handled);
    let expanded = buffer_text(&render(&mut panel, NARROW_WIDTH, VIEW_HEIGHT));
    assert!(
        expanded
            .lines()
            .next()
            .unwrap()
            .trim_end()
            .ends_with(NOTICE_EXPANDED_MARK)
    );
    let detail: String = expanded.lines().skip(1).map(str::trim).collect();
    assert_eq!(detail, NOTICE_DETAIL);
}

/// Shell output is not markdown: a diff's `-` lines would turn into bullets.
#[test_case(false, "- removed line", "- removed line" ; "plain_output_stays_as_written")]
#[test_case(true, "```\nlet answer = 42;\n```", &format!("{CODE_BAR}let answer = 42;") ; "markdown_reply_renders_its_code_block")]
fn notice_detail_follows_its_format(markdown: bool, text: &str, expected_row: &str) {
    let detail = NoticeDetail {
        text: text.into(),
        markdown,
    };
    let rows: Vec<String> = notice_detail_lines(&detail, VIEW_WIDTH)
        .map(|row| row.to_string())
        .collect();
    assert!(rows.iter().any(|row| row == expected_row), "{rows:?}");
}

#[test]
fn notice_without_detail_does_not_toggle() {
    let mut panel = notice_panel(None);
    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert_eq!(panel.handle_click(0, 0, view_area()), ClickOutcome::None);
}

#[test]
fn scrollbar_sits_on_the_theme_window_background() {
    let dracula = crate::BUNDLED_THEMES
        .iter()
        .find(|e| e.name == "dracula")
        .unwrap()
        .toml;
    crate::theme::set(crate::theme::Theme::from_toml(dracula).unwrap());

    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"line\n".repeat(40));
    let backend = TestBackend::new(80, 10);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            ratatui::widgets::Widget::render(
                ratatui::widgets::Block::new()
                    .style(ratatui::style::Style::new().bg(crate::theme::current().background)),
                f.area(),
                f.buffer_mut(),
            );
            panel.view(f, f.area(), false, true, &[]);
        })
        .unwrap();

    let theme = crate::theme::current();
    let buf = terminal.backend().buffer();
    for y in 0..buf.area.height {
        let c = buf.cell((buf.area.width - 1, y)).unwrap();
        assert_eq!(
            c.bg, theme.background,
            "the scrollbar column must sit on the theme bg, not the terminal's"
        );
    }
}

#[test]
fn compact_tools_background_bash_seals_group_and_renders_standalone() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.tool_pending("c1".into(), "read");
    panel.tool_start(start("c1", "read"));
    panel.tool_done(done("c1"));

    panel.tool_pending("c2".into(), "bash");
    let mut ev_bg = start("c2", "bash");
    ev_bg.raw_input = Some(serde_json::json!({"command": "cargo test", "background": true}));
    panel.tool_start(ev_bg);
    panel.tool_done(ToolDoneEvent {
        backgrounded: true,
        ..done("c2")
    });

    panel.tool_pending("c3".into(), "read");
    panel.tool_start(start("c3", "read"));
    panel.tool_done(done("c3"));

    assert_eq!(panel.messages.len(), 3);

    let DisplayRole::ToolGroup(g1) = &panel.messages[0].role else {
        panic!("expected ToolGroup in messages[0]");
    };
    assert!(g1.sealed);
    assert_eq!(g1.entries.len(), 1);
    assert!(matches!(&g1.entries[0], GroupEntry::Tool(t) if t.id == "c1"));

    let DisplayRole::Tool(t) = &panel.messages[1].role else {
        panic!("expected Tool in messages[1]");
    };
    assert_eq!(t.id, "c2");
    assert_eq!(t.name.as_ref(), "bash");
    assert!(panel.messages[1].background.is_some());

    let DisplayRole::ToolGroup(g2) = &panel.messages[2].role else {
        panic!("expected ToolGroup in messages[2]");
    };
    assert!(!g2.sealed);
    assert_eq!(g2.entries.len(), 1);
    assert!(matches!(&g2.entries[0], GroupEntry::Tool(t) if t.id == "c3"));
}

#[test]
fn compact_tools_background_bash_with_empty_group_drops_empty_group() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.ensure_active_group();
    panel.tool_pending("c1".into(), "bash");
    let mut ev = start("c1", "bash");
    ev.raw_input = Some(serde_json::json!({"command": "sleep 10", "background": true}));
    panel.tool_start(ev);

    assert_eq!(panel.messages.len(), 1);
    let DisplayRole::Tool(t) = &panel.messages[0].role else {
        panic!("expected standalone Tool in messages[0]");
    };
    assert_eq!(t.id, "c1");
    assert_eq!(t.name.as_ref(), "bash");
}

#[test]
fn compact_tools_background_bash_preserves_prior_thinking() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.thinking_delta("running task in background");
    panel.tool_pending("c1".into(), "bash");
    let mut ev = start("c1", "bash");
    ev.raw_input = Some(serde_json::json!({"command": "cargo check", "background": true}));
    panel.tool_start(ev);

    assert_eq!(panel.messages.len(), 2);
    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup in messages[0]");
    };
    assert!(g.sealed);
    assert_eq!(g.entries.len(), 1);
    assert!(matches!(&g.entries[0], GroupEntry::Thinking(th) if !th.active));

    let DisplayRole::Tool(t) = &panel.messages[1].role else {
        panic!("expected standalone Tool in messages[1]");
    };
    assert_eq!(t.id, "c1");
    assert_eq!(t.name.as_ref(), "bash");
}

#[test]
fn compact_tools_consecutive_background_bash_renders_individual_standalone_rows() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    let mut ev1 = start("c1", "bash");
    ev1.raw_input = Some(serde_json::json!({"command": "cmd1", "background": true}));
    panel.tool_start(ev1);

    let mut ev2 = start("c2", "bash");
    ev2.raw_input = Some(serde_json::json!({"command": "cmd2", "background": true}));
    panel.tool_start(ev2);

    panel.tool_start(start("c3", "read"));

    assert_eq!(panel.messages.len(), 3);
    assert!(matches!(&panel.messages[0].role, DisplayRole::Tool(t) if t.id == "c1"));
    assert!(matches!(&panel.messages[1].role, DisplayRole::Tool(t) if t.id == "c2"));
    let DisplayRole::ToolGroup(g) = &panel.messages[2].role else {
        panic!("expected ToolGroup in messages[2]");
    };
    assert_eq!(g.entries.len(), 1);
}

#[test]
fn compact_tools_dynamically_backgrounded_bash_in_tool_done_extracts_standalone() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    panel.tool_start(start("c1", "bash"));
    panel.tool_done(ToolDoneEvent {
        backgrounded: true,
        ..done("c1")
    });

    assert_eq!(panel.messages.len(), 1);
    let DisplayRole::Tool(t) = &panel.messages[0].role else {
        panic!("expected standalone Tool in messages[0]");
    };
    assert_eq!(t.id, "c1");
    assert!(panel.messages[0].background.is_some());
}

#[test]
fn compact_tools_question_populates_children_after_done() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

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
        ]
    });
    let mut start_ev = start("q1", "question");
    start_ev.raw_input = Some(q_input);
    panel.tool_start(start_ev);

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!("expected Tool entry");
    };
    assert!(t.children.is_empty());

    let output = ToolOutput::Plain(maki_agent::TextOutput {
        text: "Breakfast: eggs, toast\nTaste: savory".into(),
        instructions: None,
        state: Some(serde_json::json!({
            "answers": [["eggs", "toast"], ["savory"]]
        })),
        loaded_tools: Vec::new(),
        duration_ms: None,
    });
    panel.tool_done(ToolDoneEvent {
        id: "q1".into(),
        tool: "question".into(),
        output: Arc::new(output),
        is_error: false,
        annotation: None,
        written_path: None,
        call: None,
        backgrounded: false,
    });

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!("expected Tool entry");
    };
    assert_eq!(t.children.len(), 2);
    assert_eq!(t.children[0].name.as_ref(), "Breakfast:");
    assert_eq!(t.children[0].summary, "eggs, toast");
    assert_eq!(t.children[0].status, ToolStatus::Success);
    assert_eq!(t.children[1].name.as_ref(), "Taste:");
    assert_eq!(t.children[1].summary, "savory");
    assert_eq!(t.children[1].status, ToolStatus::Success);
}

#[test]
fn compact_tools_question_dismissed_leaves_children_empty() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    let q_input = serde_json::json!({
        "questions": [{ "question": "Proceed?", "header": "Confirm" }]
    });
    let mut start_ev = start("q1", "question");
    start_ev.raw_input = Some(q_input);
    panel.tool_start(start_ev);

    let output = ToolOutput::Plain(maki_agent::TextOutput {
        text: "(question dismissed by user)".into(),
        instructions: None,
        state: Some(serde_json::json!({ "dismissed": true })),
        loaded_tools: Vec::new(),
        duration_ms: None,
    });
    panel.tool_done(ToolDoneEvent {
        id: "q1".into(),
        tool: "question".into(),
        output: Arc::new(output),
        is_error: false,
        annotation: None,
        written_path: None,
        call: None,
        backgrounded: false,
    });

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!("expected Tool entry");
    };
    assert!(t.children.is_empty());
}

#[test]
fn compact_tools_question_error_leaves_children_empty() {
    let ui_cfg = UiConfig {
        compact_tools: true,
        ..Default::default()
    };
    let mut panel = MessagesPanel::new(ui_cfg, EventHandle::disconnected_for_test());

    let q_input = serde_json::json!({
        "questions": [{ "question": "Proceed?", "header": "Confirm" }]
    });
    let mut start_ev = start("q1", "question");
    start_ev.raw_input = Some(q_input);
    panel.tool_start(start_ev);

    let output = ToolOutput::Plain(maki_agent::TextOutput {
        text: "error occurred".into(),
        instructions: None,
        state: None,
        loaded_tools: Vec::new(),
        duration_ms: None,
    });
    panel.tool_done(ToolDoneEvent {
        id: "q1".into(),
        tool: "question".into(),
        output: Arc::new(output),
        is_error: true,
        annotation: None,
        written_path: None,
        call: None,
        backgrounded: false,
    });

    let DisplayRole::ToolGroup(g) = &panel.messages[0].role else {
        panic!("expected ToolGroup");
    };
    let GroupEntry::Tool(t) = &g.entries[0] else {
        panic!("expected Tool entry");
    };
    assert_eq!(t.status, ToolStatus::Error);
    assert!(t.children.is_empty());
}

const GUTTER_TEST_WIDTH: u16 = 40;
const GUTTER_TEST_HEIGHT: u16 = 12;
const GUTTER_INDENT: &str = "  ";
const LONG_PROSE: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi";

fn transcript_rows(panel: &mut MessagesPanel, width: u16, height: u16) -> Vec<String> {
    let terminal = render(panel, width, height);
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..panel.viewport_width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .filter(|row| !row.trim().is_empty())
        .collect()
}

fn screen_rows(panel: &mut MessagesPanel) -> Vec<String> {
    transcript_rows(panel, GUTTER_TEST_WIDTH, GUTTER_TEST_HEIGHT)
        .iter()
        .map(|row| row.strip_prefix(' ').unwrap_or(row).to_owned())
        .collect()
}

const USER_MARKER_TEXT: &str = "❯ ";

#[test_case(DisplayRole::User, USER_MARKER_TEXT ; "user")]
#[test_case(DisplayRole::Assistant, ASSISTANT_MARKER ; "assistant")]
#[test_case(DisplayRole::Error, GUTTER_INDENT ; "error")]
fn wrapped_prose_hangs_behind_the_marker(role: DisplayRole, marker: &str) {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(role, LONG_PROSE.into()));
    let rows = screen_rows(&mut panel);
    assert!(rows.len() > 1, "prose must wrap: {rows:?}");
    assert!(rows[0].starts_with(&format!("{marker}alpha")), "{rows:?}");
    for row in &rows[1..] {
        let body = row.strip_prefix(GUTTER_INDENT).expect("blank gutter");
        assert!(!body.starts_with(' '), "{rows:?}");
    }
}

#[test]
fn streaming_text_lays_out_like_the_flushed_message() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(LONG_PROSE);
    let streaming = screen_rows(&mut panel);
    panel.flush();
    assert_eq!(screen_rows(&mut panel), streaming);
}

#[test]
fn thinking_starting_with_heading_keeps_markdown() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.push(DisplayMessage::new(
        DisplayRole::Thinking,
        "# Plan\n- a".into(),
    ));
    let terminal = render(&mut panel, GUTTER_TEST_WIDTH, GUTTER_TEST_HEIGHT);
    let rows: Vec<String> = buffer_text(&terminal)
        .lines()
        .map(|r| r.strip_prefix(' ').unwrap_or(r).to_owned())
        .collect();
    let label = thinking_style().label;
    assert!(
        rows[0].starts_with(&format!("{ASSISTANT_MARKER}{label}Plan")),
        "{rows:?}"
    );
    assert!(
        rows[1].starts_with(&format!("{GUTTER_INDENT}• a")),
        "{rows:?}"
    );
    let x = (rows[0].find("Plan").unwrap() + 1) as u16;
    let cell = terminal.backend().buffer().cell((x, 0)).unwrap();
    assert_eq!(cell.fg, theme::current().heading.fg.unwrap());
}

#[test]
fn tool_output_wraps_behind_the_gutter_and_copies_without_it() {
    const TOKEN: &str = "abcdefghij";
    let output = format!("{TOKEN} ").repeat(12);
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.tool_start(start("t1", BASH_TOOL_NAME));
    panel.tool_done(ToolDoneEvent {
        output: Arc::new(ToolOutput::Plain(output.trim_end().into())),
        ..done("t1")
    });
    let rows = screen_rows(&mut panel);
    let output_rows: Vec<&String> = rows.iter().filter(|r| r.contains(TOKEN)).collect();
    assert!(output_rows.len() > 1, "output should wrap: {rows:?}");
    for row in output_rows {
        assert!(row.starts_with(GUTTER_INDENT), "{row:?}");
    }

    let area = Rect::new(0, 0, GUTTER_TEST_WIDTH, GUTTER_TEST_HEIGHT);
    let sel = make_sel(
        &panel,
        area,
        (0, 0),
        (u32::from(GUTTER_TEST_HEIGHT) - 1, GUTTER_TEST_WIDTH - 1),
    );
    let copied = panel.extract_selection_text(&sel, area);
    assert!(
        copied.lines().all(|l| !l.starts_with(' ')),
        "copy kept the gutter: {copied:?}"
    );
}

#[test]
fn scroll_to_bottom_indicator_shows_when_scrolled_up_and_clicking_resets() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    panel.streaming_text.set_buffer(&"line\n".repeat(30));
    let width = 80;
    let height = 10;
    let terminal = render(&mut panel, width, height);
    assert!(panel.auto_scroll);
    let center_col = width / 2;
    let bottom_row = height - 1;
    let cell_at_bottom = &terminal.backend().buffer()[(center_col, bottom_row)];
    assert_ne!(cell_at_bottom.symbol(), super::SCROLL_TO_BOTTOM_CHAR);

    panel.scroll(5);
    let terminal = render(&mut panel, width, height);
    assert!(!panel.auto_scroll);
    let cell_at_bottom = &terminal.backend().buffer()[(center_col, bottom_row)];
    assert_eq!(cell_at_bottom.symbol(), super::SCROLL_TO_BOTTOM_CHAR);
    assert_eq!(cell_at_bottom.fg, theme::current().foreground);
    assert_eq!(cell_at_bottom.bg, theme::current().background);
    assert_eq!(cell_at_bottom.modifier, ratatui::style::Modifier::empty());

    let cell_at_left = &terminal.backend().buffer()[(0, bottom_row)];
    assert_eq!(cell_at_left.symbol(), " ");
    let cell_at_right = &terminal.backend().buffer()[(width - 2, bottom_row)];
    assert_eq!(cell_at_right.symbol(), " ");

    let area = Rect::new(0, 0, width, height);
    assert!(panel.is_scroll_to_bottom_hit(bottom_row, center_col, area));
    assert!(panel.is_scroll_to_bottom_hit(bottom_row, center_col - 1, area));
    assert!(panel.is_scroll_to_bottom_hit(bottom_row, center_col + 1, area));
    assert!(!panel.is_scroll_to_bottom_hit(bottom_row, center_col + 2, area));
    assert!(!panel.is_scroll_to_bottom_hit(bottom_row - 1, center_col, area));

    let outcome = panel.handle_click(bottom_row, 0, area);
    assert_ne!(outcome, ClickOutcome::Handled);
    assert!(!panel.auto_scroll);

    let outcome = panel.handle_click(bottom_row, center_col, area);
    assert_eq!(outcome, ClickOutcome::Handled);
    assert!(panel.auto_scroll);

    let terminal = render(&mut panel, width, height);
    let cell_at_bottom = &terminal.backend().buffer()[(center_col, bottom_row)];
    assert_ne!(cell_at_bottom.symbol(), super::SCROLL_TO_BOTTOM_CHAR);
}

#[test]
fn scope_renders_open_three_sided_box_and_closes_into_split_rounded_box() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let width = 80;
    let height = 24;
    let area = Rect::new(0, 0, width, height);
    let rows_at = |p: &mut MessagesPanel| transcript_rows(p, width, height);

    panel.push(DisplayMessage::new(DisplayRole::User, "fix parser".into()));

    panel.tool_pending("s1".into(), "scope_open");
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "goal": "run parser tests" })),
        ..start("s1", "scope_open")
    });
    panel.tool_done(ToolDoneEvent {
        tool: "scope_open".into(),
        output: Arc::new(ToolOutput::Plain("opened".into())),
        ..done("s1")
    });

    assert_eq!(panel.active_scope_goal(), Some("run parser tests"));
    assert!(!buffer_text(&render(&mut panel, width, height)).contains("Hide steps"));

    panel.text_delta("running test suite");
    panel.tool_pending("b1".into(), BASH_TOOL_NAME);
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "command": "cargo test" })),
        summary: "cargo test".into(),
        ..start("b1", BASH_TOOL_NAME)
    });
    panel.tool_done(ToolDoneEvent {
        output: Arc::new(ToolOutput::Plain("all green".into())),
        ..done("b1")
    });

    let open_rows = rows_at(&mut panel);
    assert!(
        open_rows[0].starts_with(" ❯ fix parser"),
        "non-scope messages must keep left padding: {:?}",
        open_rows[0]
    );
    let open_top = open_rows
        .iter()
        .find(|r| r.starts_with("╭─ Scope · run parser tests"))
        .expect("open scope top border");
    assert!(open_top.ends_with("─╮"), "{open_top:?}");
    assert!(
        open_top.contains("00:"),
        "expected live duration while open: {open_top:?}"
    );
    assert!(
        open_rows
            .iter()
            .any(|r| r.starts_with("│ ") && r.ends_with(" │") && r.contains("running test suite")),
        "inner text must be framed inside open box: {open_rows:?}"
    );
    assert!(
        !open_rows.iter().any(|r| r.starts_with("╰")),
        "open scope must leave bottom unclosed: {open_rows:?}"
    );

    let stats_summary = "◷ 4m58s / 2m57s · ↑ 769.4k ↓ 6.6k · » 22 t/s · t₁ 8.0s · ⛁ 90%";
    panel.tool_pending("s2".into(), "scope_close");
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "outcome": "tests pass" })),
        ..start("s2", "scope_close")
    });
    panel.tool_done_with_scope_stats(
        ToolDoneEvent {
            tool: "scope_close".into(),
            output: Arc::new(ToolOutput::Plain(maki_agent::TextOutput {
                text: "Closed work scope.".into(),
                instructions: None,
                state: Some(serde_json::json!({
                    "outcome": "tests pass",
                    "stopped_bg": 1
                })),
                loaded_tools: Vec::new(),
                duration_ms: None,
            })),
            ..done("s2")
        },
        Some(stats_summary.into()),
    );

    assert_eq!(panel.active_scope_goal(), None);

    let folded = render(&mut panel, width, height);
    let show = scope_control(&folded, "▾");
    assert!(!buffer_text(&folded).contains("running test suite"));
    assert_eq!(
        panel.handle_click(show.y, show.x, area),
        ClickOutcome::Handled
    );
    let closed_rows = rows_at(&mut panel);
    let closed_top = closed_rows
        .iter()
        .find(|r| r.starts_with("╭─ Scope · run parser tests"))
        .expect("closed scope top border");
    assert!(closed_top.ends_with("─╮"), "{closed_top:?}");
    assert!(
        !closed_top.contains("00:") && !closed_top.contains("stopped 1 bg"),
        "closed top border must omit timing and metadata: {closed_top:?}"
    );
    assert!(
        closed_rows
            .iter()
            .any(|r| r.starts_with("├") && r.ends_with("┤")),
        "expected horizontal split inside closed box: {closed_rows:?}"
    );
    assert!(
        closed_rows
            .iter()
            .any(|r| r.starts_with("│ ") && r.ends_with(" │") && r.contains("tests pass")),
        "expected outcome under divider: {closed_rows:?}"
    );
    assert!(
        closed_rows
            .iter()
            .any(|r| r.starts_with("│ ") && r.ends_with(" │") && r.contains(stats_summary)),
        "expected scope stats summary in lower half: {closed_rows:?}"
    );
    assert!(
        closed_rows
            .iter()
            .any(|r| r.starts_with("╰") && r.ends_with("╯")),
        "expected closed bottom border: {closed_rows:?}"
    );

    let closed_term = render(&mut panel, width, height);
    let div_row = buffer_text(&closed_term)
        .lines()
        .position(|r| r.contains("Scope · run parser tests"))
        .unwrap() as u16;
    let buf = closed_term.backend().buffer();
    let t = theme::current();
    let row_cells: Vec<_> = (0..width).map(|x| &buf[(x, div_row)]).collect();
    let scope_x = (0..width)
        .find(|&x| buf[(x, div_row)].symbol() == "S")
        .expect("Scope cell");
    let goal_x = (scope_x + "Scope · ".len() as u16) as usize;
    assert_eq!(row_cells[scope_x as usize].fg, t.panel_title.fg.unwrap());
    assert_eq!(row_cells[goal_x].fg, t.assistant.fg.unwrap());
    assert_eq!(panel.handle_click(div_row, 0, area), ClickOutcome::None);
    assert!(
        rows_at(&mut panel)
            .iter()
            .any(|r| r.contains("running test suite")),
        "clicking closed scope header must not collapse inner messages"
    );
    let hide = scope_control(&closed_term, "▴");
    assert_eq!(
        panel.handle_click(hide.y, hide.x - 1, area),
        ClickOutcome::None
    );
    assert_eq!(
        panel.handle_click(hide.y, hide.x, area),
        ClickOutcome::Handled
    );
    let folded = render(&mut panel, width, height);
    let content = buffer_text(&folded);
    assert!(content.contains("Scope · run parser tests"));
    assert!(content.contains("▾ Show steps"));
    assert!(content.contains("tests pass"));
    assert!(content.contains(stats_summary));
    assert!(!content.contains('├'));
    assert!(!content.contains("running test suite"));
    assert!(!content.contains("cargo test"));
    let sel = make_sel(
        &panel,
        area,
        (0, 0),
        (panel.layout().total_rows() - 1, width - 1),
    );
    let copied = panel.extract_selection_text(&sel, area);
    assert!(copied.contains("tests pass"));
    assert!(copied.contains(stats_summary));
    assert!(!copied.contains("running test suite"));
    let show = scope_control(&folded, "▾");
    assert_eq!(
        panel.handle_click(show.y, show.x, area),
        ClickOutcome::Handled
    );
    assert_eq!(rows_at(&mut panel), closed_rows);
}

fn scope_control(term: &ratatui::Terminal<TestBackend>, arrow: &str) -> Position {
    let buf = term.backend().buffer();
    buf.area
        .positions()
        .find(|&pos| buf[pos].symbol() == arrow)
        .expect("scope control")
}

fn replayed_scope(id: &str, steps: &str, outcome: &str) -> [DisplayMessage; 3] {
    let divider = |kind| {
        DisplayMessage::new(
            DisplayRole::ScopeDivider(Box::new(ScopeDividerRole {
                scope_id: id.into(),
                kind,
            })),
            String::new(),
        )
    };
    [
        divider(ScopeDividerKind::Start {
            goal: GROUP_RESIZE_TEXT.into(),
            started_at: None,
            closed: true,
        }),
        DisplayMessage::new(DisplayRole::Assistant, steps.into()),
        divider(ScopeDividerKind::End {
            outcome: outcome.into(),
            stats_line: None,
            replayed: true,
        }),
    ]
}

#[test]
fn open_scope_cache_tracks_message_replacement_and_insertion() {
    let [mut open, step, _] = replayed_scope("scope", "body", "done");
    let DisplayRole::ScopeDivider(div) = &mut open.role else {
        unreachable!()
    };
    let ScopeDividerKind::Start { closed, .. } = &mut div.kind else {
        unreachable!()
    };
    *closed = false;
    let mut panel = panel_with_tools(&[]);
    assert!(!panel.has_open_scope());
    panel.push(open.clone());
    assert_eq!(panel.active_scope_goal(), Some(GROUP_RESIZE_TEXT));
    panel.insert(0, step.clone());
    assert_eq!(panel.active_scope_goal(), Some(GROUP_RESIZE_TEXT));
    panel.replace(1, step);
    assert!(!panel.has_open_scope());
    panel.load_messages(vec![open]);
    assert!(panel.has_open_scope());
    panel.close_open_scope();
    assert!(!panel.has_open_scope());
}

#[test]
fn hidden_tool_is_deferred_until_search_reveals_it() {
    const SCOPE: &str = "hidden";
    const CALL: &str = "read__inst";
    let [open, _, close] = replayed_scope(SCOPE, "", "read complete");
    let mut panel = panel_with_tools(&[(CALL, "read")]);
    panel.tool_done(done_with_instructions(CALL));
    let tool = panel.messages.pop().unwrap();
    panel.load_messages(vec![open, tool, close]);

    render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(seg_text(&panel, CALL).is_empty());
    let idx = panel.cache.find_by_tool_id(CALL).unwrap();
    assert!(panel.segment_search_texts()[idx].contains("fn main()"));
    panel.scroll_to_segment(idx);
    let visible = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(visible.contains("fn main()"));
    assert!(visible.contains("agents.md"));
}

#[test]
fn scope_next_folds_the_previous_scope_and_its_compact_group_independently() {
    let mut panel = compact_panel();
    for (id, tool, goal) in [
        ("s1", "scope_open", "first"),
        ("s2", "scope_next", "second"),
    ] {
        panel.tool_start(ToolStartEvent {
            raw_input: Some(serde_json::json!({"goal": goal, "outcome": "done"})),
            ..start(id, tool)
        });
        panel.tool_done(ToolDoneEvent {
            tool: tool.into(),
            ..done(id)
        });
        panel.thinking_delta(goal);
    }
    let area = view_area();
    let folded = render(&mut panel, area.width, area.height);
    assert_eq!(panel.active_scope_goal(), Some("second"));
    assert!(!buffer_text(&folded).contains("1 hidden"));
    let show = scope_control(&folded, "▾");
    panel.handle_click(show.y, show.x, area);
    let text = buffer_text(&render(&mut panel, area.width, area.height));
    let (row, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("1 hidden"))
        .unwrap();
    let col = line.split_once("1 hidden").unwrap().0.chars().count();
    assert_eq!(
        panel.handle_click(row as u16, col as u16, area),
        ClickOutcome::Handled
    );
    let text = buffer_text(&render(&mut panel, area.width, area.height));
    assert!(text.contains("1 shown"));
    assert!(text.contains("Hide steps"));
}

#[test_case(false; "collapsed")]
#[test_case(true; "expanded")]
fn replayed_scope_pads_both_sides_of_the_outcome(expanded: bool) {
    let mut panel = panel_with_msgs(&[], VIEW_WIDTH, VIEW_HEIGHT);
    panel.load_messages(replayed_scope("one", "step", "first line\nlast line").into());
    if expanded {
        panel.expanded_scopes.insert("one".into());
    }
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    let rows: Vec<_> = text.lines().collect();
    let first = rows
        .iter()
        .position(|row| row.contains("first line"))
        .unwrap();
    let blank = format!("│{}│", " ".repeat(usize::from(VIEW_WIDTH) - 2));
    assert_eq!(rows[first - 1], blank);
    assert!(rows[first + 1].contains("last line"));
    assert_eq!(rows[first + 2], blank);
    assert!(rows[first + 3].starts_with('╰'));
}

#[test]
fn scope_without_steps_has_no_toggle() {
    let [start, _, end] = replayed_scope("empty", "", "result only");
    let mut panel = panel_with_msgs(&[], VIEW_WIDTH, VIEW_HEIGHT);
    panel.load_messages(vec![start, end]);
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(text.contains("result only"));
    assert!(!text.contains("Hide steps"));
    assert!(!text.contains("Show steps"));
}

#[test_case(26; "arrow_only")]
#[test_case(VIEW_WIDTH; "full_label")]
fn scope_toggle_survives_reflow_and_search_reveals_only_the_match(width: u16) {
    let mut panel = panel_with_msgs(&[], width, VIEW_HEIGHT);
    let history = Vec::from_iter(
        replayed_scope("one", "first step", "first result")
            .into_iter()
            .chain(replayed_scope("two", "second step", "second result")),
    );
    panel.load_messages(history.clone());
    let area = Rect::new(0, 0, width, VIEW_HEIGHT);
    let show = scope_control(&render(&mut panel, width, VIEW_HEIGHT), "▾");
    assert_eq!(
        panel.handle_click(show.y, show.x, area),
        ClickOutcome::Handled
    );
    panel.cache.clear();
    let hide = scope_control(&render(&mut panel, width, VIEW_HEIGHT), "▴");
    assert_eq!(hide.x, show.x);
    assert_eq!(
        panel.handle_click(hide.y, hide.x, area),
        ClickOutcome::Handled
    );
    panel.cache.clear();
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert_eq!(text.matches("Show steps").count(), 2);
    assert!(!text.contains("first step"));
    assert!(!text.contains("second step"));
    assert!(text.contains("first result") && text.contains("second result"));
    let found = panel
        .segment_search_texts()
        .iter()
        .position(|text| text.contains("second step"))
        .unwrap();
    panel.scroll_to_segment(found);
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert!(!text.contains("first step"));
    assert!(text.contains("second step"));
    panel.load_messages(history);
    let text = buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT));
    assert_eq!(text.matches("Show steps").count(), 2);
}

#[test_case(true; "pinned")]
#[test_case(false; "scrolled")]
fn scope_toggle_anchors_the_result_after_long_steps(pinned: bool) {
    let mut panel = panel_with_msgs(&[], VIEW_WIDTH, VIEW_HEIGHT);
    let long = "many rows\n".repeat(usize::from(VIEW_HEIGHT) * 2);
    panel.push(DisplayMessage::new(DisplayRole::Assistant, long.clone()));
    for msg in replayed_scope("long", &long, "first result line\nlast result line") {
        panel.push(msg);
    }
    panel.expanded_scopes.insert("long".into());
    if !pinned {
        panel.push(DisplayMessage::new(DisplayRole::Assistant, long));
        rebuild(&mut panel);
        let end = panel.cache.find_by_msg_index(3).unwrap();
        panel.scroll_to_segment(end);
        panel.scroll(i32::from(VIEW_HEIGHT / 2));
    }
    let area = Rect::new(0, 0, VIEW_WIDTH, VIEW_HEIGHT);
    let expanded = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let hide = scope_control(&expanded, "▴");
    panel.handle_click(hide.y, hide.x, area);
    let folded = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    let (rows, top) = panel.cache.scrollbar_rows(VIEW_WIDTH, panel.scroll.seg);
    let view = panel.win_view();
    assert_eq!(rows, view.line_count);
    assert_eq!(top + u32::from(panel.scroll.row), view.scroll_top);
    assert_eq!(scope_control(&folded, "▾"), hide);
    assert!(buffer_text(&folded).contains("last result line"));
    assert_eq!(panel.auto_scroll(), pinned);
    panel.handle_click(hide.y, hide.x, area);
    assert_eq!(
        buffer_text(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT)),
        buffer_text(&expanded)
    );
    if !pinned {
        let last = area.bottom() - 1;
        panel.scroll(i32::from(last - hide.y));
        rebuild(&mut panel);
        assert_eq!(panel.handle_click(last, hide.x, area), ClickOutcome::None);
    }
}

#[test]
fn scope_hides_inline_svg_and_preview_target() {
    let mut panel = svg_panel(ProtocolType::Kitty);
    let svg = format!("```svg\n{SVG_CODE}\n```");
    panel.load_messages(replayed_scope("svg", &svg, "diagram ready").into());
    panel.expanded_scopes.insert("svg".into());
    rebuild(&mut panel);
    finish_images(&mut panel);
    let hide = scope_control(&render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT), "▴");
    assert!(!panel.visible_images.is_empty());
    let area = Rect::new(0, 0, VIEW_WIDTH, VIEW_HEIGHT);
    panel.handle_click(hide.y, hide.x, area);
    let folded = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(panel.visible_images.is_empty());
    assert!(buffer_text(&folded).contains("diagram ready"));
    let show = scope_control(&folded, "▾");
    panel.handle_click(show.y, show.x, area);
    let restored = render(&mut panel, VIEW_WIDTH, VIEW_HEIGHT);
    assert!(buffer_text(&restored).contains(KITTY_MARKER));
    assert!(!panel.visible_images.is_empty());
    assert_eq!(panel.refresh_images(), Dirty::NO);
}

#[test]
fn close_open_scope_on_compaction_completes_box_border_without_divider() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let (width, height) = (80, 30);
    let rows_at = |p: &mut MessagesPanel| transcript_rows(p, width, height);

    panel.tool_pending("s1".into(), "scope_open");
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "goal": "debug server" })),
        ..start("s1", "scope_open")
    });
    panel.tool_done(ToolDoneEvent {
        tool: "scope_open".into(),
        output: Arc::new(ToolOutput::Plain("opened".into())),
        ..done("s1")
    });
    panel.text_delta("checking logs");
    panel.flush();

    panel.close_open_scope();
    panel.push(DisplayMessage::new(
        DisplayRole::Notice,
        "Compacted in 0.5s · context 100k → 10k tokens".into(),
    ));
    panel.push(DisplayMessage::new(DisplayRole::User, "continue".into()));

    assert_eq!(panel.active_scope_goal(), None);
    let rows = rows_at(&mut panel);
    let top = rows
        .iter()
        .find(|r| r.starts_with("╭─ Scope · debug server"))
        .expect("closed top border");
    assert!(top.ends_with("▾ Show steps ╮"), "{top:?}");
    assert!(!rows.iter().any(|row| row.contains("checking logs")));
    assert!(
        !top.contains("00:"),
        "closed top must drop live timer: {top:?}"
    );
    assert!(
        !rows.iter().any(|r| r.starts_with("├") && r.ends_with("┤")),
        "compaction closure must not draw empty inner divider: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with("╰") && r.ends_with("╯")),
        "expected closed bottom border: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with(" ❯ continue")),
        "post-compaction messages must render outside scope box: {rows:?}"
    );
    let area = Rect::new(0, 0, width, height);
    let show = scope_control(&render(&mut panel, width, height), "▾");
    panel.handle_click(show.y, show.x, area);
    let expanded = render(&mut panel, width, height);
    assert!(buffer_text(&expanded).contains("checking logs"));
    let hide = scope_control(&expanded, "▴");
    panel.handle_click(hide.y, hide.x, area);
    assert_eq!(rows_at(&mut panel), rows);
}

#[test]
fn open_scope_floats_on_blank_frame_row_and_closed_box_pads_outcome() {
    let mut panel = MessagesPanel::new(UiConfig::default(), EventHandle::disconnected_for_test());
    let (width, height) = (80, 24);
    let rows_at = |p: &mut MessagesPanel| transcript_rows(p, width, height);
    let blank_framed = |row: &str| {
        row.strip_prefix("│ ")
            .and_then(|inner| inner.strip_suffix(" │"))
            .is_some_and(|inner| inner.trim().is_empty())
    };

    panel.tool_pending("s1".into(), "scope_open");
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "goal": "float the box" })),
        ..start("s1", "scope_open")
    });
    panel.tool_done(ToolDoneEvent {
        tool: "scope_open".into(),
        output: Arc::new(ToolOutput::Plain("opened".into())),
        ..done("s1")
    });
    panel.tool_pending("b1".into(), BASH_TOOL_NAME);
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "command": "cargo test" })),
        summary: "cargo test".into(),
        ..start("b1", BASH_TOOL_NAME)
    });

    let open_rows = rows_at(&mut panel);
    assert!(
        blank_framed(open_rows.last().expect("open box rows")),
        "running box must end on a blank framed row: {open_rows:?}"
    );

    panel.text_delta("streaming reply");
    let streaming_rows = rows_at(&mut panel);
    assert!(
        blank_framed(streaming_rows.last().expect("streaming rows")),
        "live text must keep the floating row: {streaming_rows:?}"
    );
    panel.flush();

    panel.tool_pending("s2".into(), "scope_close");
    panel.tool_start(ToolStartEvent {
        raw_input: Some(serde_json::json!({ "outcome": "tests pass" })),
        ..start("s2", "scope_close")
    });
    panel.tool_done(ToolDoneEvent {
        tool: "scope_close".into(),
        output: Arc::new(ToolOutput::Plain("closed".into())),
        ..done("s2")
    });

    let show = scope_control(&render(&mut panel, width, height), "▾");
    panel.handle_click(show.y, show.x, Rect::new(0, 0, width, height));
    let closed_rows = rows_at(&mut panel);
    let split = closed_rows
        .iter()
        .position(|r| r.starts_with('├') && r.ends_with('┤'))
        .expect("closed split border");
    assert!(
        blank_framed(&closed_rows[split + 1]),
        "outcome must start one blank row below the split: {closed_rows:?}"
    );
    assert!(
        closed_rows[split + 2].contains("tests pass"),
        "outcome follows the padding row: {closed_rows:?}"
    );
    let bottom = closed_rows
        .iter()
        .position(|r| r.starts_with('╰') && r.ends_with('╯'))
        .expect("closed bottom border");
    assert!(
        !blank_framed(&closed_rows[bottom - 1]),
        "closed box must not keep the running floating row: {closed_rows:?}"
    );
}
