use std::cmp::Reverse;
use std::collections::HashMap;

use arc_swap::ArcSwapOption;

use crossterm::event::{KeyCode, KeyEvent};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use maki_config::ClockFormat;
use maki_providers::{Model, ModelUsageRow, ProviderUsage, TokenUsage, format_tokens, model_cost};
use maki_storage::sessions::StoredTokenUsage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::components::ModalScroll;
use crate::components::keybindings::key;
use crate::components::modal::{BORDER, Modal};
use crate::components::scrollbar::render_vertical_scrollbar;
use crate::repaint::{Dirty, Watch};
use crate::theme;

const TITLE: &str = " Token usage ";
const PREFIX: &str = "  ";
const MODEL_COL_MIN: usize = 16;
const NUM_COL: usize = 7;
const COL_GAP: usize = 2;
/// Space between a quota line's columns: label, share, detail, reset.
const QUOTA_GAP: usize = 4;
const NO_USAGE_ENDPOINT: &str = "no usage endpoint for this provider";
const HIT_LABEL: &str = "hit";
const NO_RATE: &str = "-";
const PERCENT: f64 = 100.0;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

/// Live provider quota fetch, shared from the event loop. A detached task
/// drops the answer into the slot, and [`UsageModal::poll`] is what notices.
pub enum UsageFetchState {
    Loading,
    Ready(ProviderUsage),
    Unsupported,
    Error(String),
}

pub struct UsageModalContext<'a> {
    pub total: &'a TokenUsage,
    /// What the session billed, from [`maki_providers::session_cost`]. `None`
    /// means nothing here is priced, so the modal shows tokens only.
    pub total_cost: Option<f64>,
    /// What the session would have billed at the provider's published list
    /// price, shown next to `total_cost` only when `model` is subsidised.
    pub total_list_cost: Option<f64>,
    pub by_model: &'a HashMap<String, StoredTokenUsage>,
    pub model: &'a Model,
    pub fast: bool,
    pub clock_format: ClockFormat,
    pub show_cost: bool,
}

pub struct UsageModal {
    open: bool,
    scroll: ModalScroll,
    quota: Watch<UsageFetchState>,
}

impl UsageModal {
    pub fn new() -> Self {
        Self {
            open: false,
            scroll: ModalScroll::new_top(),
            quota: Watch::default(),
        }
    }

    /// Picks up a finished quota fetch. Nothing wakes the loop when the task
    /// stores its result, so an unpolled modal sits on `Loading` until the
    /// user happens to press a key.
    pub fn poll(&mut self, slot: &ArcSwapOption<UsageFetchState>) -> Dirty {
        if !self.open {
            return Dirty::NO;
        }
        self.quota.poll(slot.load_full())
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.scroll.reset();
    }

    /// Keeps the last answer: `/usage` refetches on every open, and until that
    /// lands it beats a blank panel.
    pub fn close(&mut self) {
        self.open = false;
        self.scroll.reset();
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    pub fn handle_key(&mut self, key_event: KeyEvent) {
        if key_event.code == KeyCode::Esc || key::QUIT.matches(key_event) {
            self.close();
        }
        self.scroll.handle_key(key_event);
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect, ctx: &UsageModalContext) -> Rect {
        if !self.open {
            return Rect::default();
        }

        let theme = theme::current();
        let lines = build_lines(ctx, self.quota.get(), &theme);

        let total = lines.len() as u16;
        let content_cols = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
        let modal = Modal {
            title: TITLE,
            width_percent: 60,
            min_width: content_cols + BORDER,
            max_height_percent: 70,
        };
        let (popup, inner) = modal.render(frame, area, total);
        let viewport_h = inner.height;
        self.scroll.update_dimensions(total, viewport_h);
        let scroll = self.scroll.offset();

        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), inner);

        if total > viewport_h {
            render_vertical_scrollbar(frame, inner, u32::from(total), u32::from(scroll));
        }

        let hint = Line::from(vec![
            Span::raw(" "),
            Span::styled("Ctrl+R", theme.keybind_key),
            Span::styled(" reload ", theme.tool_dim),
        ]);
        let hint_w = hint.width() as u16;
        let hint_area = Rect {
            x: popup.x + popup.width.saturating_sub(hint_w + 1),
            y: popup.y + popup.height.saturating_sub(1),
            width: hint_w,
            height: 1,
        };
        frame.render_widget(Paragraph::new(hint), hint_area);

        popup
    }
}

fn build_lines(
    ctx: &UsageModalContext,
    quota: Option<&UsageFetchState>,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    let fg = Style::new().fg(theme.foreground);

    lines.push(Line::from(Span::styled(
        format!("{PREFIX}Session total"),
        theme.keybind_section,
    )));

    lines.push(Line::from(totals_row(
        ctx.total,
        ctx.total_cost,
        ctx.total_list_cost,
        ctx.model.subsidy_source(),
        ctx.show_cost,
        theme,
    )));

    if let Some(state) = quota {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("{PREFIX}{} quota", ctx.model.provider_display_name()),
            theme.keybind_section,
        )));
        lines.extend(quota_lines(state, theme, ctx.clock_format, ctx.show_cost));
        if let Some(ready) = provider_usage(state)
            && !ready.by_model_today.is_empty()
        {
            let model_w = model_col_width(ready.by_model_today.iter().map(|row| &row.model));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                format!("{PREFIX}By model (provider, today)"),
                theme.keybind_section,
            )));
            lines.push(Line::from(provider_by_model_header(
                model_w,
                ctx.show_cost,
                theme,
            )));
            for row in &ready.by_model_today {
                lines.push(Line::from(provider_by_model_row(
                    row,
                    model_w,
                    ctx.show_cost,
                    fg,
                )));
            }
        }
    }

    if ctx.by_model.is_empty() {
        return lines;
    }

    let mut entries: Vec<(&String, &StoredTokenUsage)> = ctx.by_model.iter().collect();
    entries.sort_by_key(|(_, u)| Reverse(u.total()));

    let model_w = model_col_width(entries.iter().map(|(id, _)| id));

    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        format!("{PREFIX}Per model"),
        theme.keybind_section,
    )));
    lines.push(Line::from(header_row(model_w, ctx.show_cost, theme)));

    for (id, usage) in entries {
        let cost = ctx
            .show_cost
            .then(|| model_cost(id, usage, ctx.model, ctx.fast))
            .flatten();
        lines.push(Line::from(model_row(
            id,
            usage,
            cost,
            model_w,
            ctx.show_cost,
            fg,
            theme.status_dim,
        )));
    }

    lines
}

fn totals_row(
    total: &TokenUsage,
    cost: Option<f64>,
    list_cost: Option<f64>,
    subsidy_source: Option<&str>,
    show_cost: bool,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::raw(PREFIX),
        Span::styled(
            format!(
                "in {:<7} out {:<7} cache read {:<7} cache write {:<7} total {:<7}",
                format_tokens(total.input),
                format_tokens(total.output),
                format_tokens(total.cache_read),
                format_tokens(total.cache_creation),
                format_tokens(total.context_tokens()),
            ),
            Style::new().fg(theme.foreground),
        ),
    ];
    spans.push(Span::raw(" "));
    match hit_text(total.input, total.cache_creation, total.cache_read) {
        Some(hit) => spans.push(Span::styled(
            format!("{HIT_LABEL} {hit}"),
            Style::new().fg(theme.foreground),
        )),
        None => spans.push(Span::styled(
            format!("{HIT_LABEL} {NO_RATE}"),
            theme.status_dim,
        )),
    }
    if show_cost {
        match (cost, list_cost, subsidy_source) {
            (Some(c), Some(list), Some(source)) if list > 0.0 => {
                spans.push(Span::styled(
                    format!("  ${c:.3} (~${list:.3} {source})"),
                    theme.accent,
                ));
            }
            (Some(c), _, _) => spans.push(Span::styled(format!("  ${c:.3}"), theme.accent)),
            (None, _, _) => {}
        }
    }
    spans
}

fn model_col_width(names: impl IntoIterator<Item = impl AsRef<str>>) -> usize {
    names
        .into_iter()
        .map(|name| name.as_ref().chars().count())
        .max()
        .unwrap_or(0)
        .max(MODEL_COL_MIN)
}

/// Share of input tokens served from cache. Cache writes count as misses:
/// they cost more than uncached input, so counting them as hits would flatter
/// the rate. `None` when nothing was spent on input yet.
fn cache_hit_rate(input: u64, cache_creation: u64, cache_read: u64) -> Option<f64> {
    let total_input = input + cache_creation + cache_read;
    (total_input > 0).then_some(cache_read as f64 * PERCENT / total_input as f64)
}

fn hit_text(input: u64, cache_creation: u64, cache_read: u64) -> Option<String> {
    cache_hit_rate(input, cache_creation, cache_read).map(|rate| format!("{rate:.1}%"))
}

fn header_row(model_w: usize, show_cost: bool, theme: &crate::theme::Theme) -> Vec<Span<'static>> {
    let h = |label: &str| Span::styled(format!("{label:>NUM_COL$}"), theme.status_dim);
    let gap = || Span::raw(" ".repeat(COL_GAP));
    let mut spans = vec![
        Span::raw(PREFIX),
        Span::styled(
            format!("{:width$}", "model", width = model_w),
            theme.status_dim,
        ),
        gap(),
        h("in"),
        gap(),
        h("out"),
        gap(),
        h("cache"),
        gap(),
        h(HIT_LABEL),
        gap(),
        h("total"),
    ];
    if show_cost {
        spans.push(gap());
        spans.push(Span::styled(format!("{:>6}", "cost"), theme.status_dim));
    }
    spans
}

fn provider_usage(state: &UsageFetchState) -> Option<&ProviderUsage> {
    if let UsageFetchState::Ready(usage) = state {
        Some(usage)
    } else {
        None
    }
}

fn provider_by_model_header(
    model_w: usize,
    show_cost: bool,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    let h = |label: &str| Span::styled(format!("{label:>NUM_COL$}"), theme.status_dim);
    let gap = || Span::raw(" ".repeat(COL_GAP));
    let mut spans = vec![
        Span::raw(PREFIX),
        Span::styled(
            format!("{:width$}", "model", width = model_w),
            theme.status_dim,
        ),
        gap(),
        h("in"),
        gap(),
        h("out"),
        gap(),
        h("total"),
    ];
    if show_cost {
        spans.push(gap());
        spans.push(Span::styled(format!("{:>7}", "spend"), theme.status_dim));
    }
    spans
}

fn provider_by_model_row(
    row: &ModelUsageRow,
    model_w: usize,
    show_cost: bool,
    fg: Style,
) -> Vec<Span<'static>> {
    let num = |v: u64| Span::styled(format!("{:>NUM_COL$}", format_tokens(v)), fg);
    let gap = || Span::raw(" ".repeat(COL_GAP));
    let mut spans = vec![
        Span::raw(PREFIX),
        Span::styled(format!("{:<width$}", row.model, width = model_w), fg),
        gap(),
        num(row.input_tokens),
        gap(),
        num(row.output_tokens),
        gap(),
        num(row.total_tokens),
    ];
    if show_cost {
        let dollars = row.spend_microdollars as f64 / 1_000_000.0;
        spans.push(gap());
        spans.push(Span::styled(format!("{dollars:>7.4}"), fg));
    }
    spans
}

fn model_row(
    id: &str,
    usage: &StoredTokenUsage,
    cost: Option<f64>,
    model_w: usize,
    show_cost: bool,
    fg: Style,
    dim: Style,
) -> Vec<Span<'static>> {
    let num = |v: u64| Span::styled(format!("{:>NUM_COL$}", format_tokens(v)), fg);
    let gap = || Span::raw(" ".repeat(COL_GAP));
    let mut spans = vec![
        Span::raw(PREFIX),
        Span::styled(format!("{id:<model_w$}"), fg),
        gap(),
        num(usage.input),
        gap(),
        num(usage.output),
        gap(),
        num(usage.cache_read),
        gap(),
        match hit_text(usage.input, usage.cache_creation, usage.cache_read) {
            Some(text) => Span::styled(format!("{text:>NUM_COL$}"), fg),
            None => Span::styled(format!("{NO_RATE:>NUM_COL$}"), dim),
        },
        gap(),
        num(usage.total()),
    ];
    if show_cost {
        spans.push(gap());
        spans.push(match cost {
            Some(c) => Span::styled(format!("{c:>6.3}"), fg),
            None => Span::styled(format!("{:>6}", "-"), dim),
        });
    }
    spans
}

impl crate::components::Overlay for UsageModal {
    fn is_prompting(&self) -> bool {
        self.is_open()
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close()
    }
}

fn quota_lines(
    state: &UsageFetchState,
    theme: &crate::theme::Theme,
    clock: ClockFormat,
    show_cost: bool,
) -> Vec<Line<'static>> {
    let fg = Style::new().fg(theme.foreground);
    let dim = theme.status_dim;
    match state {
        UsageFetchState::Loading => {
            vec![Line::from(Span::styled(format!("{PREFIX}loading…"), dim))]
        }
        UsageFetchState::Unsupported => vec![Line::from(Span::styled(
            format!("{PREFIX}{NO_USAGE_ENDPOINT}"),
            dim,
        ))],
        UsageFetchState::Error(msg) => {
            vec![Line::from(Span::styled(format!("{PREFIX}{msg}"), dim))]
        }
        UsageFetchState::Ready(usage) => {
            let mut out = Vec::with_capacity(usage.limits.len() + 1);
            if let Some(plan) = &usage.plan {
                out.push(Line::from(Span::styled(
                    format!("{PREFIX}plan: {plan}"),
                    fg,
                )));
            }
            let tz = TimeZone::system();
            let label_w = usage
                .limits
                .iter()
                .map(|l| l.label.chars().count())
                .max()
                .unwrap_or(0);
            // The share column is as wide as the widest share any row of the
            // list renders, and rows without one pad across it: a quota line
            // that only carries a detail (credits with no percentage, say)
            // still reads its detail under the rows that share a percentage.
            // The share number keeps its {pct:>3} padding so "used" stays a
            // column of its own down the list, whatever the digit count.
            let share_w = usage
                .limits
                .iter()
                .filter_map(|l| {
                    l.percentage
                        .map(|p| format!("{p:>3}% used").chars().count())
                })
                .max()
                .unwrap_or(0);
            let pad = |n: usize| Span::raw(" ".repeat(n));
            for limit in &usage.limits {
                let mut spans = vec![Span::styled(
                    format!("{PREFIX}{:<label_w$}", limit.label),
                    fg,
                )];
                if let Some(pct) = limit.percentage {
                    spans.push(pad(QUOTA_GAP));
                    spans.push(Span::styled(format!("{pct:>3}%"), theme.accent));
                    spans.push(Span::styled(" used", dim));
                }
                let detail = limit
                    .detail
                    .as_deref()
                    .filter(|d| show_cost || !d.contains('$'));
                let share_pad = limit
                    .percentage
                    .map(|p| QUOTA_GAP + share_w - format!("{p:>3}% used").chars().count())
                    .unwrap_or(if share_w > 0 {
                        QUOTA_GAP + share_w + QUOTA_GAP
                    } else {
                        QUOTA_GAP
                    });
                // Only rows that continue past the share column carry the
                // pad, so a share-only line ends at "used" without trailing
                // spaces widening the modal.
                if detail.is_some() || limit.reset_at.is_some() {
                    spans.push(pad(share_pad));
                }
                if let Some(detail) = detail {
                    spans.push(Span::styled(detail.to_owned(), dim));
                }
                if let Some(ms) = limit.reset_at {
                    // A row without a detail is already parked in the detail
                    // column by the share pad; the reset rides there rather
                    // than taking a second gap past it.
                    if detail.is_some() {
                        spans.push(pad(QUOTA_GAP));
                    }
                    spans.push(Span::styled(
                        format!("Resets {}", format_reset(ms, &tz, clock)),
                        dim,
                    ));
                }
                out.push(Line::from(spans));
            }
            out
        }
    }
}

fn format_reset(epoch_ms: u64, tz: &TimeZone, clock: ClockFormat) -> String {
    let secs = (epoch_ms / 1000) as i64;
    let Ok(ts) = Timestamp::from_second(secs) else {
        return epoch_ms.to_string();
    };
    let delta = secs - Timestamp::now().as_second();
    if (1..DAY).contains(&delta) {
        return relative(delta);
    }
    let zoned = ts.to_zoned(tz.clone());
    let clock = crate::clock::hm(clock);
    let fmt = if delta < WEEK {
        format!("%a {clock}")
    } else {
        format!("%b %-d, {clock}")
    };
    zoned.strftime(&fmt).to_string()
}

fn relative(seconds: i64) -> String {
    let hrs = seconds / HOUR;
    let mins = (seconds % HOUR) / 60;
    if hrs > 0 {
        format!("in {hrs} hr {mins} min")
    } else {
        format!("in {mins} min")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{buffer_text, test_model};
    use crate::repaint::expect::{OWED, QUIET};
    use crossterm::event::KeyModifiers;
    use maki_providers::UsageLimit;
    use std::sync::Arc;
    use test_case::test_case;

    const RECORDED_COST: f64 = 0.123;
    const RECORDED_TEXT: &str = "0.123";
    /// 1M input tokens at the test model's $3/1M: what the modal would print if
    /// it re-priced the counters.
    const REPRICED_TEXT: &str = "3.000";
    const ONE_MILLION: u64 = 1_000_000;
    const ONE_MILLION_TEXT: &str = "1.0m";
    const UNKNOWN_MODEL: &str = "a-model-no-table-has-ever-heard-of";
    const NO_COST_TEXT: &str = "-";
    const CACHED_INPUT: u64 = 100;
    const CACHED_READ: u64 = 300;
    /// [`CACHED_READ`] of [`CACHED_INPUT`] + [`CACHED_READ`].
    const CACHE_HIT_TEXT: &str = "75.0%";

    fn line_texts(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test_case(key(KeyCode::Esc, KeyModifiers::NONE) ; "esc_closes")]
    #[test_case(key(KeyCode::Char('c'), KeyModifiers::CONTROL) ; "ctrl_c_closes")]
    fn handle_key_closes(k: KeyEvent) {
        let mut modal = UsageModal::new();
        modal.toggle();
        assert!(modal.is_open());
        modal.handle_key(k);
        assert!(!modal.is_open());
    }

    #[test]
    fn toggle_open_close() {
        let mut modal = UsageModal::new();
        assert!(!modal.is_open());
        modal.toggle();
        assert!(modal.is_open());
        modal.toggle();
        assert!(!modal.is_open());
    }

    #[test]
    fn handle_key_ignores_arbitrary() {
        let mut modal = UsageModal::new();
        modal.toggle();
        modal.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(modal.is_open());
    }

    #[test]
    fn quota_ready_lines_include_labels_and_percentages() {
        let theme = crate::theme::current();
        let usage = ProviderUsage {
            plan: Some("lite".into()),
            limits: vec![
                UsageLimit {
                    label: "Current session".into(),
                    percentage: Some(16),
                    reset_at: Some(0),
                    detail: None,
                },
                UsageLimit {
                    label: "Usage credits".into(),
                    percentage: Some(4),
                    reset_at: None,
                    detail: Some("$2.33 spent".into()),
                },
            ],
            by_model_today: vec![],
        };
        let lines = quota_lines(
            &UsageFetchState::Ready(usage),
            &theme,
            ClockFormat::Hour24,
            true,
        );
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|s| s.content.contains("plan: lite"))
        );
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|s| s.content.contains("Current session"))
        );
        assert!(lines[1].spans.iter().any(|s| s.content.contains("16%")));
        assert!(lines[1].spans.iter().any(|s| s.content.contains("used")));
        assert!(
            lines[2]
                .spans
                .iter()
                .any(|s| s.content.contains("Usage credits"))
        );
        assert!(lines[2].spans.iter().any(|s| s.content.contains("4%")));
        assert!(
            lines[2]
                .spans
                .iter()
                .any(|s| s.content.contains("$2.33 spent"))
        );
    }

    /// The detail column is shared by every row of one provider's quota: a
    /// row without a percentage pads across the share column, so its detail
    /// lands under the rows that carry one, right of the widest label. A row
    /// that ends at its share leaves no trailing pad behind, which would
    /// widen the modal for nothing.
    #[test]
    fn quota_rows_share_their_detail_column_with_or_without_a_percentage() {
        let theme = crate::theme::current();
        let usage = ProviderUsage {
            plan: None,
            limits: vec![
                UsageLimit {
                    label: "Monthly allowance".into(),
                    percentage: Some(63),
                    reset_at: None,
                    detail: Some("$9.50 spent of $15.00".into()),
                },
                UsageLimit {
                    label: "Credit packs".into(),
                    percentage: None,
                    reset_at: None,
                    detail: Some("$0.00 spent this cycle, $10.50 left".into()),
                },
                UsageLimit {
                    label: "Window".into(),
                    percentage: Some(100),
                    reset_at: None,
                    detail: None,
                },
            ],
            by_model_today: vec![],
        };
        let lines = quota_lines(
            &UsageFetchState::Ready(usage),
            &theme,
            ClockFormat::Hour24,
            true,
        );
        let rows = line_texts(&lines);

        assert!(
            rows[1].starts_with(&format!("{PREFIX}Credit packs")),
            "{rows:?}"
        );
        let detail_a = rows[0].find("$9.50 spent of $15.00").unwrap();
        let detail_b = rows[1].find("$0.00 spent this cycle").unwrap();
        assert_eq!(detail_a, detail_b, "{rows:?}");
        // The share keeps its {pct:>3} padding, so the number reads one cell
        // into the column: a visible gap plus one before the digits.
        assert_eq!(
            rows[0].find("Monthly allowance     63%"),
            Some(PREFIX.len()),
            "{rows:?}"
        );
        assert!(rows[1].ends_with("$10.50 left"), "{rows:?}");
        assert!(rows[2].ends_with("100% used"), "{rows:?}");
    }

    /// A reset with nothing after the share sits in the detail column: the
    /// share pad already parked it there, so session-and-week style rows line
    /// their Resets up with the credits row's detail instead of overshooting
    /// the whole column by a gap.
    #[test]
    fn quota_resets_of_detail_less_rows_own_the_detail_column() {
        let theme = crate::theme::current();
        let usage = ProviderUsage {
            plan: None,
            limits: vec![
                UsageLimit {
                    label: "Current session".into(),
                    percentage: Some(14),
                    reset_at: Some(0),
                    detail: None,
                },
                UsageLimit {
                    label: "Usage credits".into(),
                    percentage: Some(2),
                    reset_at: None,
                    detail: Some("$2.33 spent".into()),
                },
            ],
            by_model_today: vec![],
        };
        let rows = line_texts(&quota_lines(
            &UsageFetchState::Ready(usage),
            &theme,
            ClockFormat::Hour24,
            true,
        ));

        assert_eq!(
            rows[0].find("Resets"),
            rows[1].find("$2.33 spent"),
            "{rows:?}"
        );
    }

    #[test]
    fn quota_ready_lines_hide_cost_detail_when_show_cost_is_false() {
        let theme = crate::theme::current();
        let usage = ProviderUsage {
            plan: Some("lite".into()),
            limits: vec![UsageLimit {
                label: "Usage credits".into(),
                percentage: Some(4),
                reset_at: None,
                detail: Some("$2.33 spent".into()),
            }],
            by_model_today: vec![],
        };
        let lines = quota_lines(
            &UsageFetchState::Ready(usage),
            &theme,
            ClockFormat::Hour24,
            false,
        );
        assert_eq!(lines.len(), 2);
        assert!(lines[1].spans.iter().any(|s| s.content.contains("4%")));
        assert!(
            !lines[1]
                .spans
                .iter()
                .any(|s| s.content.contains("$2.33 spent"))
        );
    }

    #[test]
    fn quota_non_terminal_states_render_single_line() {
        let theme = crate::theme::current();
        let clock = ClockFormat::Hour24;
        assert_eq!(
            quota_lines(&UsageFetchState::Loading, &theme, clock, true).len(),
            1
        );
        let unsupported = quota_lines(&UsageFetchState::Unsupported, &theme, clock, true);
        assert_eq!(unsupported.len(), 1);
        assert!(
            unsupported[0]
                .spans
                .iter()
                .any(|s| s.content.contains(NO_USAGE_ENDPOINT))
        );
        let err = quota_lines(&UsageFetchState::Error("nope".into()), &theme, clock, true);
        assert_eq!(err.len(), 1);
        assert!(err[0].spans.iter().any(|s| s.content.contains("nope")));
    }

    fn stored(cost: Option<f64>) -> StoredTokenUsage {
        StoredTokenUsage {
            input: ONE_MILLION,
            cost,
            ..Default::default()
        }
    }

    fn modal_rows(
        total: &TokenUsage,
        total_cost: Option<f64>,
        by_model: &HashMap<String, StoredTokenUsage>,
        model: &Model,
    ) -> Vec<String> {
        let ctx = UsageModalContext {
            total,
            total_cost,
            total_list_cost: None,
            by_model,
            model,
            fast: false,
            clock_format: ClockFormat::Hour24,
            show_cost: true,
        };
        line_texts(&build_lines(&ctx, None, &crate::theme::current()))
    }

    /// A recorded cost is what the turn was billed, and re-pricing its tokens
    /// restates the bill every time a provider moves its rates (DeepSeek moves
    /// them twice a day). A model the tables cannot resolve shows nothing,
    /// since charging it the selected model's rates invents a bill.
    #[test]
    fn model_rows_show_what_was_recorded_and_never_todays_price() {
        let model = test_model();
        let total = TokenUsage {
            input: 2 * ONE_MILLION,
            ..Default::default()
        };
        let by_model = HashMap::from([
            (model.id.clone(), stored(Some(RECORDED_COST))),
            (UNKNOWN_MODEL.to_string(), stored(None)),
        ]);

        let rows = modal_rows(&total, Some(RECORDED_COST), &by_model, &model);
        let row = |id: &str| {
            rows.iter()
                .find(|t| t.contains(id))
                .unwrap_or_else(|| panic!("no row for {id}: {rows:?}"))
                .clone()
        };

        let recorded_row = row(&model.id);
        assert!(recorded_row.contains(RECORDED_TEXT), "{recorded_row}");
        assert!(!recorded_row.contains(REPRICED_TEXT), "{recorded_row}");

        let unknown_row = row(UNKNOWN_MODEL);
        assert!(unknown_row.contains(NO_COST_TEXT), "{unknown_row}");
        assert!(!unknown_row.contains(REPRICED_TEXT), "{unknown_row}");
    }

    /// The session's bill arrives already computed, from the turns that paid it.
    /// These counters would price to [`REPRICED_TEXT`] against the selected
    /// model, so a modal doing its own arithmetic prints a different number,
    /// and "$0.000" for a session nothing priced.
    #[test_case(Some(RECORDED_COST) => Some(RECORDED_TEXT.to_string()) ; "prints_the_bill_it_was_handed")]
    #[test_case(None                => None                            ; "unpriced_session_shows_tokens_only")]
    fn totals_row_never_re_prices_the_counters(total_cost: Option<f64>) -> Option<String> {
        let model = test_model();
        assert!(!model.pricing.is_zero(), "the fallback must be tempting");
        let total = TokenUsage {
            input: ONE_MILLION,
            ..Default::default()
        };

        let rows = modal_rows(&total, total_cost, &HashMap::new(), &model);
        // With no breakdown, the totals row is the only one carrying counters.
        let totals = rows
            .iter()
            .find(|t| t.contains(ONE_MILLION_TEXT))
            .unwrap_or_else(|| panic!("no totals row: {rows:?}"));
        totals
            .split_once('$')
            .map(|(_, cost)| cost.trim().to_string())
    }

    #[test_case(100, 300, 0, Some(75.0) ; "reads_are_hits")]
    #[test_case(100, 300, 100, Some(60.0) ; "writes_are_misses")]
    #[test_case(100, 0, 0, Some(0.0) ; "no_hits")]
    #[test_case(0, 0, 0, None ; "nothing_reported")]
    fn cache_hit_rate_counts_writes_as_misses(
        input: u64,
        cache_read: u64,
        cache_creation: u64,
        expected: Option<f64>,
    ) {
        assert_eq!(cache_hit_rate(input, cache_creation, cache_read), expected);
    }

    #[test]
    fn hit_rate_shows_per_model_and_in_the_session_total() {
        let model = test_model();
        let cached = TokenUsage {
            input: CACHED_INPUT,
            cache_read: CACHED_READ,
            ..Default::default()
        };
        let usage = StoredTokenUsage {
            input: CACHED_INPUT,
            cache_read: CACHED_READ,
            ..Default::default()
        };
        let by_model = HashMap::from([(model.id.clone(), usage)]);
        let rows = modal_rows(&cached, None, &by_model, &model);

        let totals = rows
            .iter()
            .find(|line| line.contains("cache write"))
            .unwrap_or_else(|| panic!("no totals row: {rows:?}"));
        assert!(
            totals.contains(&format!("hit {CACHE_HIT_TEXT}")),
            "{totals}"
        );

        let model_row = rows
            .iter()
            .find(|line| line.contains(&model.id))
            .unwrap_or_else(|| panic!("no model row: {rows:?}"));
        assert!(model_row.contains(CACHE_HIT_TEXT), "{model_row}");
    }
    #[test]
    fn show_cost_false_hides_all_cost_and_spend_data() {
        let model = test_model();
        let total = TokenUsage {
            input: ONE_MILLION,
            ..Default::default()
        };
        let by_model = HashMap::from([(model.id.clone(), stored(Some(RECORDED_COST)))]);
        let ctx = UsageModalContext {
            total: &total,
            total_cost: Some(RECORDED_COST),
            total_list_cost: None,
            by_model: &by_model,
            model: &model,
            fast: false,
            clock_format: ClockFormat::Hour24,
            show_cost: false,
        };
        let provider_usage = UsageFetchState::Ready(ProviderUsage {
            plan: None,
            limits: vec![],
            by_model_today: vec![ModelUsageRow {
                model: "test-model".into(),
                input_tokens: 100,
                output_tokens: 200,
                total_tokens: 300,
                spend_microdollars: 50000,
            }],
        });
        let rows = line_texts(&build_lines(
            &ctx,
            Some(&provider_usage),
            &crate::theme::current(),
        ));
        for row in &rows {
            assert!(!row.contains('$'), "row should not contain '$': {row}");
            assert!(
                !row.contains("cost"),
                "header should not contain 'cost': {row}"
            );
            assert!(
                !row.contains("spend"),
                "header should not contain 'spend': {row}"
            );
        }
    }

    fn slot(state: UsageFetchState) -> ArcSwapOption<UsageFetchState> {
        ArcSwapOption::from_pointee(state)
    }

    fn render(modal: &mut UsageModal) -> String {
        render_rows(modal, &HashMap::new())
    }

    fn render_rows(modal: &mut UsageModal, by_model: &HashMap<String, StoredTokenUsage>) -> String {
        let backend = ratatui::backend::TestBackend::new(120, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let model = test_model();
        let ctx = UsageModalContext {
            total: &TokenUsage::default(),
            total_cost: None,
            total_list_cost: None,
            by_model,
            model: &model,
            fast: false,
            clock_format: ClockFormat::Hour24,
            show_cost: true,
        };
        terminal
            .draw(|f| {
                modal.view(f, f.area(), &ctx);
            })
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    /// The hit column made rows wider than the 70 inner columns a 60% popup
    /// leaves on a 120-column terminal, so the last column was cut off. The
    /// popup has to grow to the widest line instead of clipping it.
    #[test]
    fn a_wide_row_still_reaches_the_last_column() {
        let mut modal = UsageModal::new();
        modal.toggle();
        let model = test_model();
        let by_model = HashMap::from([(model.id.clone(), stored(Some(RECORDED_COST)))]);

        let text = render_rows(&mut modal, &by_model);
        assert!(text.contains(RECORDED_TEXT), "cost column clipped: {text}");
    }

    /// Nothing wakes the loop when the fetch stores its answer, so the modal
    /// has to notice on its own, and exactly once: the slot keeps holding the
    /// same `Arc` for as long as the modal stays open, and a poll that cannot
    /// tell "still there" from "just arrived" repaints on every tick. A closed
    /// modal is not on screen, so it must not pick anything up.
    #[test]
    fn poll_owes_a_frame_only_for_a_value_the_open_modal_has_not_seen() {
        let slot = slot(UsageFetchState::Loading);
        let mut modal = UsageModal::new();

        assert_eq!(
            modal.poll(&slot),
            Dirty::NO,
            "a closed modal ignores the slot"
        );
        assert!(modal.quota.get().is_none());

        modal.toggle();
        assert_eq!(modal.poll(&slot), Dirty::YES, "{OWED}");
        assert_eq!(modal.poll(&slot), Dirty::NO, "{QUIET}");

        slot.store(Some(Arc::new(UsageFetchState::Unsupported)));
        assert_eq!(
            modal.poll(&slot),
            Dirty::YES,
            "a refetch owes a frame, whatever it holds"
        );
    }

    /// `view` renders what the modal owns, never the shared slot. Reading the
    /// slot mid render is what forced the old loop to paint constantly. Closing
    /// keeps the last answer, so a reopen has something to show while the
    /// refetch is on its way, and owes no frame for what is already drawn.
    #[test]
    fn quota_reaches_the_screen_only_after_a_poll_and_survives_a_reopen() {
        let slot = slot(UsageFetchState::Unsupported);
        let mut modal = UsageModal::new();
        modal.toggle();

        assert!(
            !render(&mut modal).contains(NO_USAGE_ENDPOINT),
            "an unpolled quota must not appear on screen"
        );
        assert_eq!(modal.poll(&slot), Dirty::YES, "{OWED}");
        assert!(render(&mut modal).contains(NO_USAGE_ENDPOINT));

        modal.close();
        modal.toggle();
        assert_eq!(modal.poll(&slot), Dirty::NO, "{QUIET}");
        assert!(
            render(&mut modal).contains(NO_USAGE_ENDPOINT),
            "a reopened modal still shows the last answer it saw"
        );
    }

    #[test]
    fn relative_formats_future_windows() {
        assert_eq!(relative(30), "in 0 min");
        assert_eq!(relative(120), "in 2 min");
        assert_eq!(relative(3 * HOUR + 36 * 60), "in 3 hr 36 min");
        assert_eq!(relative(5 * HOUR), "in 5 hr 0 min");
    }
}
