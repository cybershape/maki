use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use tokio::time::Instant as TokioInstant;

use crate::error::{REPETITION_MIN_CHARS, REPETITION_TIMEOUT};

const NGRAM_CHARS: usize = 24;
const HISTORY_CAP: usize = 8192;
const CHECK_BATCH_CHARS: usize = 200;
const MIN_NOVEL_PER_BATCH: usize = 60;
const HASH_BASE: u64 = 0x9e37_79b1_85eb_ca87;
const TOP_POWER: u64 = HASH_BASE.wrapping_pow((NGRAM_CHARS - 1) as u32);

/// Tracks whether an active output channel has stalled into a sustained
/// repetition loop (Hermes-style minimum length guard combined with
/// whitespace-normalized n-gram novelty stall detection).
pub(crate) struct RepetitionWatch {
    timeout: Duration,
    min_chars: usize,
    window: VecDeque<u64>,
    rolling_hash: u64,
    prev_was_space: bool,
    seen: HashSet<u64>,
    order: VecDeque<u64>,
    batch_chars: usize,
    novel_in_batch: usize,
    stalled_since: Option<TokioInstant>,
    stalled_chars: usize,
}

impl Default for RepetitionWatch {
    fn default() -> Self {
        Self::new(REPETITION_TIMEOUT, REPETITION_MIN_CHARS)
    }
}

impl RepetitionWatch {
    pub(crate) fn new(timeout: Duration, min_chars: usize) -> Self {
        Self {
            timeout,
            min_chars,
            window: VecDeque::with_capacity(NGRAM_CHARS),
            rolling_hash: 0,
            prev_was_space: false,
            seen: HashSet::new(),
            order: VecDeque::new(),
            batch_chars: 0,
            novel_in_batch: 0,
            stalled_since: None,
            stalled_chars: 0,
        }
    }

    pub(crate) fn observe(&mut self, delta: &str, now: TokioInstant) -> bool {
        if delta.is_empty() {
            return false;
        }
        for ch in delta.chars() {
            self.batch_chars += 1;
            if let Some(normalized) = self.normalize_char(ch)
                && let Some(hash) = self.push_ngram(normalized)
                && self.record_hash(hash)
            {
                self.novel_in_batch += 1;
                if self.novel_in_batch >= MIN_NOVEL_PER_BATCH {
                    self.stalled_since = None;
                    self.stalled_chars = 0;
                }
            }
            if self.batch_chars >= CHECK_BATCH_CHARS {
                if self.novel_in_batch >= MIN_NOVEL_PER_BATCH {
                    self.stalled_since = None;
                    self.stalled_chars = 0;
                } else {
                    self.stalled_since.get_or_insert(now);
                    self.stalled_chars += self.batch_chars;
                }
                self.batch_chars = 0;
                self.novel_in_batch = 0;
            }
        }
        self.stalled_chars >= self.min_chars
            && self
                .stalled_since
                .is_some_and(|at| now.saturating_duration_since(at) >= self.timeout)
    }

    fn normalize_char(&mut self, ch: char) -> Option<char> {
        if ch.is_ascii_whitespace() {
            if self.prev_was_space {
                return None;
            }
            self.prev_was_space = true;
            Some(' ')
        } else {
            self.prev_was_space = false;
            Some(ch)
        }
    }

    fn push_ngram(&mut self, ch: char) -> Option<u64> {
        let code = (ch as u64).wrapping_add(1);
        if self.window.len() == NGRAM_CHARS {
            let evicted = self.window.pop_front()?;
            self.rolling_hash = self
                .rolling_hash
                .wrapping_sub(evicted.wrapping_mul(TOP_POWER));
        }
        self.rolling_hash = self.rolling_hash.wrapping_mul(HASH_BASE).wrapping_add(code);
        self.window.push_back(code);
        (self.window.len() == NGRAM_CHARS).then_some(self.rolling_hash)
    }

    fn record_hash(&mut self, hash: u64) -> bool {
        if !self.seen.insert(hash) {
            return false;
        }
        if self.order.len() == HISTORY_CAP
            && let Some(evicted) = self.order.pop_front()
        {
            self.seen.remove(&evicted);
        }
        self.order.push_back(hash);
        true
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const WATCH_TIMEOUT: Duration = Duration::from_secs(60);
    const LOOP_TIGHT: &str = "for(const x of results)console.log(x);` }));";
    const LOOP_SPACED: &str = "for(const x of results)console.log(x);` })); ";
    const SHORT_LOOP: &str = "abc123 ";
    const UNICODE_LOOP: &str = "重复输出测试片段，请检查状态。";

    #[test_case(&[LOOP_TIGHT, LOOP_SPACED] ; "whitespace_jitter_loop")]
    #[test_case(&[SHORT_LOOP] ; "short_exact_loop")]
    #[test_case(&[UNICODE_LOOP] ; "unicode_loop")]
    fn detects_sustained_repetition_across_loop_bodies(chunks: &[&str]) {
        let start = TokioInstant::now();
        let mut watch = RepetitionWatch::new(WATCH_TIMEOUT, REPETITION_MIN_CHARS);

        // First burst introduces the loop body and accumulates >= REPETITION_MIN_CHARS stalled chars.
        let mut fed = 0;
        let mut i = 0;
        let mut tripped = false;
        while fed < REPETITION_MIN_CHARS * 2 {
            let chunk = chunks[i % chunks.len()];
            fed += chunk.chars().count();
            i += 1;
            tripped |= watch.observe(chunk, start + Duration::from_secs(1));
        }
        assert!(!tripped, "must not trip before the timeout elapses");

        // Continuing at 59s must still wait out the full minute.
        assert!(!watch.observe(chunks[0], start + Duration::from_secs(59)));

        // Crossing 60s trips immediately.
        assert!(watch.observe(chunks[0], start + Duration::from_secs(61)));
    }

    #[test]
    fn noisy_loop_with_occasional_stray_token_still_trips() {
        let start = TokioInstant::now();
        let mut watch = RepetitionWatch::new(WATCH_TIMEOUT, REPETITION_MIN_CHARS);
        for _ in 0..15 {
            assert!(!watch.observe(LOOP_TIGHT, start + Duration::from_secs(1)));
        }
        // A stray single-token mutation mid-loop creates fewer than MIN_NOVEL_PER_BATCH hashes.
        assert!(!watch.observe(
            "for(const y of results)console.log(y);` }));",
            start + Duration::from_secs(30)
        ));
        for _ in 0..6 {
            assert!(!watch.observe(LOOP_TIGHT, start + Duration::from_secs(31)));
        }
        assert!(watch.observe(LOOP_TIGHT, start + Duration::from_secs(61)));
    }

    #[test]
    fn structured_rows_with_unique_ids_never_trip() {
        let start = TokioInstant::now();
        let mut watch = RepetitionWatch::new(WATCH_TIMEOUT, REPETITION_MIN_CHARS);
        for i in 0..200 {
            let row = format!("| row_{i:04} | value_{i:04} | status_ok |\n");
            let now = start + Duration::from_secs(i);
            assert!(!watch.observe(&row, now), "false positive at row {i}");
        }
    }

    #[test]
    fn recovery_with_novel_content_resets_stall_timer() {
        let start = TokioInstant::now();
        let mut watch = RepetitionWatch::new(WATCH_TIMEOUT, REPETITION_MIN_CHARS);
        for _ in 0..15 {
            assert!(!watch.observe(LOOP_TIGHT, start + Duration::from_secs(1)));
        }
        let fresh = "function summarizeMetrics(entries) { return entries.reduce((acc, item) => acc + item.latencyMs, 0); }";
        assert!(!watch.observe(fresh, start + Duration::from_secs(55)));
        // Resuming repetition right after genuine progress starts a fresh 60s window.
        for _ in 0..12 {
            assert!(!watch.observe(LOOP_TIGHT, start + Duration::from_secs(65)));
        }
        assert!(watch.observe(LOOP_TIGHT, start + Duration::from_secs(125)));
    }

    #[test]
    fn pure_whitespace_spam_is_caught() {
        let start = TokioInstant::now();
        let mut watch = RepetitionWatch::new(WATCH_TIMEOUT, REPETITION_MIN_CHARS);
        let spaces = " ".repeat(250);
        assert!(!watch.observe(&spaces, start + Duration::from_secs(1)));
        assert!(!watch.observe(&spaces, start + Duration::from_secs(2)));
        assert!(watch.observe(&spaces, start + Duration::from_secs(61)));
    }
}
