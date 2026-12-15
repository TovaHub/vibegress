//! A comparative publication microbenchmark, independent of protocol testing.
use arc_swap::ArcSwap;
use std::{
    hint::black_box,
    sync::{Arc, Barrier, RwLock},
    time::Instant,
};

fn measure(label: &str, read: impl Fn() -> Arc<u64> + Sync, write: impl Fn(Arc<u64>)) {
    let barrier = Barrier::new(5);
    let mut swaps = Vec::new();
    let start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..250_000 {
                    black_box(read());
                }
            });
        }
        barrier.wait();
        for value in 1..=10_000 {
            let state = Arc::new(value);
            let before = Instant::now();
            write(state);
            swaps.push(before.elapsed().as_nanos());
        }
    });
    let elapsed = start.elapsed();
    assert_eq!(*read(), 10_000);
    swaps.sort_unstable();
    println!(
        "{label}: {elapsed:?} for 1M reads and 10K writes, write p50/p99 {} / {} ns",
        swaps[5000], swaps[9900]
    );
}

#[test]
fn compare_publication() {
    let current = ArcSwap::from_pointee(0);
    let locked = RwLock::new(Arc::new(0));
    measure(
        "ArcSwap",
        || current.load_full(),
        |value| current.store(value),
    );
    measure(
        "RwLock",
        || locked.read().unwrap().clone(),
        |value| *locked.write().unwrap() = value,
    );
}
