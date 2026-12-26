use std::mem;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SPINNER_STRS: [&str; 10] = ["⠋ ", "⠙ ", "⠹ ", "⠸ ", "⠼ ", "⠴ ", "⠦ ", "⠧ ", "⠇ ", "⠏ "];
const SPINNER_FRAME_MS: u128 = 80;

/// How long one glyph stays up. [`crate::repaint::Cadence::SPINNER`] paints at
/// exactly this rate, so no two frames show the same glyph.
pub const SPINNER_FRAME: Duration = Duration::from_millis(SPINNER_FRAME_MS as u64);

pub fn spinner_frame(elapsed_ms: u128) -> char {
    SPINNER_FRAMES[(elapsed_ms / SPINNER_FRAME_MS) as usize % SPINNER_FRAMES.len()]
}

pub fn spinner_str(elapsed_ms: u128) -> &'static str {
    SPINNER_STRS[(elapsed_ms / SPINNER_FRAME_MS) as usize % SPINNER_STRS.len()]
}

/// Spinners need a consistent time reference. Using a static epoch avoids
/// passing Instant through every render call.
pub fn animation_elapsed_ms() -> u128 {
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    EPOCH.elapsed().as_millis()
}

const DEFAULT_MS_PER_CHAR: u64 = 4;
/// When text arrives faster than `ms_per_char`, the reveal speeds up so the
/// whole backlog would be gone in this window. A big chunk then just types
/// faster, and the screen stays at most about this far behind the stream.
const BACKLOG_WINDOW_MS: u64 = 200;

pub struct Typewriter {
    buffer: String,
    visible_byte_offset: usize,
    pending_chars: usize,
    last_tick: Instant,
    carry: f64,
    ms_per_char: u64,
}

impl Default for Typewriter {
    fn default() -> Self {
        Self::with_speed(DEFAULT_MS_PER_CHAR)
    }
}

impl Typewriter {
    pub fn new() -> Self {
        Self::with_speed(DEFAULT_MS_PER_CHAR)
    }

    pub fn with_speed(ms_per_char: u64) -> Self {
        Self {
            buffer: String::new(),
            visible_byte_offset: 0,
            pending_chars: 0,
            last_tick: Instant::now(),
            carry: 0.0,
            ms_per_char,
        }
    }

    pub fn push(&mut self, text: &str) {
        // Once the reveal catches up we stop rendering, so nothing ticks. Without
        // this the next tick would count that whole quiet gap as reveal time and
        // show the new chunk in one go.
        if self.ms_per_char > 0 && !self.is_animating() {
            self.last_tick = Instant::now();
            self.carry = 0.0;
        }
        self.buffer.push_str(text);
        if self.ms_per_char == 0 {
            self.reveal_all();
        } else {
            self.pending_chars += text.chars().count();
        }
    }

    pub fn tick(&mut self) {
        if !self.is_animating() {
            return;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick);
        self.last_tick = now;
        self.advance(elapsed);
    }

    /// A frame can last longer than one char, so counting chars per frame would
    /// type too slowly. We go by elapsed time instead and keep the leftover
    /// fraction of a char for the next tick.
    fn advance(&mut self, elapsed: Duration) {
        let base = 1.0 / self.ms_per_char as f64;
        let catch_up = self.pending_chars as f64 / BACKLOG_WINDOW_MS as f64;
        self.carry += base.max(catch_up) * elapsed.as_secs_f64() * 1_000.0;
        let step = self.carry.floor();
        self.carry -= step;
        let step = step as usize;
        if step == 0 {
            return;
        }
        if step >= self.pending_chars {
            self.reveal_all();
            return;
        }

        let pending = &self.buffer[self.visible_byte_offset..];
        if pending.len() == self.pending_chars {
            self.visible_byte_offset += step;
        } else {
            let mut chars = pending.chars();
            chars.nth(step - 1);
            self.visible_byte_offset = self.buffer.len() - chars.as_str().len();
        }
        self.pending_chars -= step;
    }

    pub fn visible(&self) -> &str {
        &self.buffer[..self.visible_byte_offset]
    }

    pub fn is_animating(&self) -> bool {
        self.pending_chars > 0
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.reveal_all();
    }

    pub fn ms_per_char(&self) -> u64 {
        self.ms_per_char
    }

    pub fn take_all(&mut self) -> String {
        let buffer = mem::take(&mut self.buffer);
        self.reveal_all();
        buffer
    }

    #[cfg(test)]
    pub(crate) fn set_buffer(&mut self, text: &str) {
        self.buffer = text.into();
        self.reveal_all();
    }

    fn reveal_all(&mut self) {
        self.visible_byte_offset = self.buffer.len();
        self.pending_chars = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const MS_PER_CHAR: u64 = 4;
    const IDLE_GAP: Duration = Duration::from_secs(1);

    #[test]
    fn spinner_wraps_around() {
        let first = spinner_frame(0);
        let wrapped = spinner_frame(SPINNER_FRAME_MS * SPINNER_FRAMES.len() as u128);
        assert_eq!(first, wrapped);
        assert_ne!(first, spinner_frame(SPINNER_FRAME_MS));
    }

    #[test]
    fn push_animates_and_empty_push_is_noop() {
        let mut tw = Typewriter::new();
        tw.push("");
        assert!(!tw.is_animating());
        assert!(tw.is_empty());

        tw.push("hello world, this is a longer string");
        assert_eq!(tw.visible(), "");
        assert!(tw.is_animating());
    }

    #[test]
    fn set_buffer_makes_everything_visible() {
        let mut tw = Typewriter::new();
        tw.set_buffer("héllo 🌍");
        assert_eq!(tw.visible(), "héllo 🌍");
        assert!(!tw.is_animating());
    }

    #[test]
    fn push_leaves_an_in_flight_reveal_alone() {
        let mut tw = Typewriter::with_speed(MS_PER_CHAR);
        tw.push("aaaaaaaaaa");
        tw.advance(Duration::from_millis(9));
        tw.push("bbb");
        assert_eq!(tw.visible(), "aa");
        assert!(tw.is_animating());
    }

    #[test]
    fn unicode_pushes_reveal_one_scalar_per_step() {
        let mut tw = Typewriter::with_speed(MS_PER_CHAR);
        let step = Duration::from_millis(MS_PER_CHAR);
        tw.push("中é");
        tw.advance(step);
        tw.push("🦀e");
        tw.push("\u{301}");
        assert_eq!(tw.visible(), "中");

        for expected in ["中é", "中é🦀", "中é🦀e", "中é🦀e\u{301}"] {
            assert!(tw.is_animating());
            tw.advance(step);
            assert_eq!(tw.visible(), expected);
        }
        assert!(!tw.is_animating());
    }

    #[test_case(Typewriter::clear, "" ; "clear")]
    #[test_case(|tw| assert_eq!(tw.take_all(), "中🦀"), "" ; "take_all")]
    #[test_case(|tw| tw.set_buffer("é"), "é" ; "set_buffer")]
    fn reset_discards_pending_unicode(reset: fn(&mut Typewriter), prefix: &str) {
        let mut tw = Typewriter::with_speed(MS_PER_CHAR);
        let step = Duration::from_millis(MS_PER_CHAR);
        tw.push("中🦀");
        tw.advance(step);
        reset(&mut tw);
        assert_eq!(tw.visible(), prefix);
        assert!(!tw.is_animating());

        tw.push("🌍ab");
        tw.advance(step * 2);
        assert_eq!(tw.visible(), format!("{prefix}🌍a"));
        assert!(tw.is_animating());
        tw.advance(step);
        assert_eq!(tw.visible(), format!("{prefix}🌍ab"));
        assert!(!tw.is_animating());
    }

    #[test]
    fn push_restarts_the_clock_only_when_idle() {
        let mut tw = Typewriter::with_speed(MS_PER_CHAR);
        let stale = Instant::now() - IDLE_GAP;

        tw.last_tick = stale;
        tw.push("abc");
        assert!(
            tw.last_tick > stale,
            "the idle gap must not count as reveal time"
        );

        tw.last_tick = stale;
        tw.push("def");
        assert_eq!(
            tw.last_tick, stale,
            "a chunk landing mid reveal must not stall it"
        );
    }

    #[test_case(3,   &[9],     2 ; "base_rate_on_a_small_backlog")]
    #[test_case(100, &[9],     4 ; "catch_up_on_a_big_backlog")]
    #[test_case(3,   &[3, 3],  1 ; "fractions_carry_across_ticks")]
    #[test_case(3,   &[1_000], 3 ; "stops_at_the_end")]
    fn advance_reveals_by_rate(chunk_len: usize, ticks_ms: &[u64], expected_len: usize) {
        let mut tw = Typewriter::with_speed(MS_PER_CHAR);
        tw.push(&"a".repeat(chunk_len));
        for &ms in ticks_ms {
            tw.advance(Duration::from_millis(ms));
        }
        assert_eq!(tw.visible().len(), expected_len);
    }

    #[test]
    fn extend_preserves_visible_and_animates_new() {
        let mut tw = Typewriter::new();
        tw.set_buffer("ab");
        tw.push("cdefghijklmnop");
        assert_eq!(tw.visible(), "ab");
        assert!(tw.is_animating());
    }

    #[test]
    fn zero_speed_sequential_pushes_multibyte() {
        let mut tw = Typewriter::with_speed(0);
        tw.push("a");
        tw.push("é");
        tw.push("中");
        tw.push("🦀");
        assert_eq!(tw.visible(), "aé中🦀");
        assert!(!tw.is_animating());
    }

    #[test]
    fn take_all_resets_byte_offset() {
        let mut tw = Typewriter::with_speed(0);

        tw.push("日本語");
        assert_eq!(tw.visible(), "日本語");
        let taken = tw.take_all();
        assert_eq!(taken, "日本語");
        assert!(tw.is_empty());
        assert_eq!(tw.visible(), "");

        tw.push("ok");
        assert_eq!(tw.visible(), "ok");
    }

    #[test]
    fn set_buffer_then_push_multibyte() {
        let mut tw = Typewriter::with_speed(0);
        tw.set_buffer("àá");
        tw.push("â🎉ã");
        assert_eq!(tw.visible(), "àáâ🎉ã");
    }

    #[test]
    fn repeated_take_all_push_cycles() {
        let mut tw = Typewriter::with_speed(0);
        for _ in 0..3 {
            tw.push("🎵test🎵");
            assert_eq!(tw.visible(), "🎵test🎵");
            tw.take_all();
            assert_eq!(tw.visible(), "");
        }
    }
}
