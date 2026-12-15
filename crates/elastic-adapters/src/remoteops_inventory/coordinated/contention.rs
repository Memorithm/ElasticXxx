//! Simulated capacity under contention. No RAM is allocated for the estimates.
use super::{Error, StrictMemoryRoundV1};
use std::num::NonZeroU64;
use std::sync::{
    atomic::{AtomicU64, Ordering::SeqCst},
    Barrier,
};
use std::thread;
use std::time::{Duration, Instant};

const WORKERS: usize = 32;
const CYCLES: u64 = 1024;
const PHYSICAL: u64 = 8 * 1_048_576;
const COMMIT: u64 = 3 * 1_048_576;

#[test]
fn mixed_demands_never_overdraw_and_restore_both_budgets() {
    let sample = serde_json::from_str(super::super::memory_pressure_tests::SAMPLE).unwrap();
    let round = StrictMemoryRoundV1::new(
        &sample,
        Instant::now(),
        Duration::from_secs(120),
        78_450_076 - PHYSICAL,
        3_364_488 - COMMIT,
    )
    .unwrap();
    let gate = Barrier::new(WORKERS);
    let [physical, commit, holds, ram_rejections, commit_rejections, failures] =
        std::array::from_fn(|_| AtomicU64::new(0));
    let kib = |v| NonZeroU64::new(v).unwrap();

    let worker = |id: u64| {
        for step in 0..CYCLES {
            let p = (1 + (13 * id + step) % 14) * 131_072;
            let c = (1 + (7 * id + 3 * step) % 9) * 65_536;
            let hold = round.try_hold(kib(p), kib(c));
            let counter = match &hold {
                Ok(_) => {
                    physical.fetch_add(p, SeqCst);
                    commit.fetch_add(c, SeqCst);
                    &holds
                }
                Err(Error::InsufficientPhysicalMemory) => &ram_rejections,
                Err(Error::InsufficientCommitHeadroom) => &commit_rejections,
                Err(_) => &failures,
            };
            counter.fetch_add(1, SeqCst);
            // Count errors instead of panicking while peers wait on a barrier.
            gate.wait();
            if id == 0 {
                let ram = physical.swap(0, SeqCst);
                let used = commit.swap(0, SeqCst);
                if ram == 0 || ram > PHYSICAL || used == 0 || used > COMMIT {
                    failures.fetch_add(1, SeqCst);
                }
            }
            gate.wait();
            drop(hold);
            gate.wait();
            if id == 0 && round.try_hold(kib(PHYSICAL), kib(COMMIT)).is_err() {
                failures.fetch_add(1, SeqCst);
            }
            gate.wait();
        }
    };
    thread::scope(|ctx| {
        for id in 0..WORKERS {
            ctx.spawn(move || worker(id as u64));
        }
    });
    let accepted = holds.into_inner();
    let ram = ram_rejections.into_inner();
    let strict = commit_rejections.into_inner();
    println!("cycles={CYCLES} workers={WORKERS} holds={accepted} physical_rejections={ram} commit_rejections={strict}");
    assert_eq!(failures.into_inner(), 0);
    assert_eq!(accepted + ram + strict, WORKERS as u64 * CYCLES);
}
