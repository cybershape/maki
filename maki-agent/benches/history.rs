use std::sync::Arc;

use arc_swap::ArcSwap;
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use maki_agent::{History, HistorySnapshot};
use maki_providers::Message;

const MESSAGE_BYTES: usize = 10 * 1024;
const LENGTHS: [usize; 3] = [100, 500, 1000];

fn mirrored_history(c: &mut Criterion) {
    let mut group = c.benchmark_group("mirrored_history");
    for len in LENGTHS {
        let messages: Vec<_> = (0..len)
            .map(|_| Message::user("x".repeat(MESSAGE_BYTES)))
            .collect();
        let setup = || {
            let mirror = Arc::new(ArcSwap::from_pointee(HistorySnapshot::default()));
            let history = History::new(messages.clone()).with_mirror(Arc::clone(&mirror));
            (history, mirror.load_full())
        };
        group.bench_function(BenchmarkId::new("push", len), |b| {
            b.iter_batched_ref(
                setup,
                |(history, _)| history.push(Message::user("next".into())),
                BatchSize::PerIteration,
            );
        });
        group.bench_function(BenchmarkId::new("replace", len), |b| {
            b.iter_batched_ref(
                setup,
                |(history, _)| history.replace(vec![Message::user("summary".into())]),
                BatchSize::PerIteration,
            );
        });
    }
}

criterion_group!(benches, mirrored_history);
criterion_main!(benches);
