use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use merman::ascii::{
    AsciiLayoutProfile, AsciiProjection, AsciiRenderOptions, AsciiResourceLimitId, AsciiTrimPolicy,
    AsciiViewportPolicy, OverflowPolicy,
};
use merman::{OperationControl, Renderer};
use unicode_width::UnicodeWidthStr;

const MAX_SOURCE_BYTES: usize = 16 * 1024;
const MAX_GRID_CELLS: usize = 64 * 1024;
const MAX_RENDER_TIME: Duration = Duration::from_millis(100);
const CACHE_ENTRIES: usize = 16;

struct Diagram {
    source: String,
    width: u16,
    text: Option<Arc<str>>,
}

pub(super) fn render(source: &str, width: u16) -> Option<Arc<str>> {
    static CACHE: Mutex<VecDeque<Diagram>> = Mutex::new(VecDeque::new());
    if width == 0 || source.len() > MAX_SOURCE_BYTES || source.trim().is_empty() {
        return None;
    }
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(hit) = cache()
        .iter()
        .find(|d| d.width == width && d.source == source)
    {
        return hit.text.clone();
    }
    let text = draw(source, usize::from(width)).map(Arc::from);
    let mut entries = cache();
    if entries.len() == CACHE_ENTRIES {
        entries.pop_front();
    }
    entries.push_back(Diagram {
        source: source.to_owned(),
        width,
        text: text.clone(),
    });
    text
}

fn draw(source: &str, width: usize) -> Option<String> {
    let renderer = Renderer::new();
    let mut request = renderer.default_ascii_request();
    let header = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))?;
    let kind = header.split([' ', '\t', ';']).next()?;
    let layout = match kind {
        "flowchart" | "graph" | "sequenceDiagram" => AsciiLayoutProfile::Compact,
        _ => AsciiLayoutProfile::Canonical,
    };
    request.options = AsciiRenderOptions::unicode().with_layout_profile(layout);
    request.resources = request
        .resources
        .with_limit(AsciiResourceLimitId::MaxGridCells, MAX_GRID_CELLS)
        .ok()?;
    request.viewport = AsciiViewportPolicy::with_max_width(width)
        .overflow(OverflowPolicy::Error)
        .trim(AsciiTrimPolicy::TrimTrailingSpaces);
    let control = OperationControl::new().with_deadline(MAX_RENDER_TIME);
    let output = renderer.render_ascii_with(source, request, control).ok()?;
    (output.projection == AsciiProjection::Diagrammatic
        && !output.text.is_empty()
        && output
            .text
            .lines()
            .all(|line| line.width() <= width && !line.contains(char::is_control)))
    .then_some(output.text)
}
