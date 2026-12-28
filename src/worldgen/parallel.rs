//! Spreading independent generation work over threads.
//!
//! The result never depends on which thread does what, so a World comes out
//! the same on any computer.

use anyhow::Result;
use std::cell::Cell;
use std::sync::{atomic::{AtomicUsize, Ordering::Relaxed}, Mutex};

pub const MAXIMUM_THREADS: usize = 8;

thread_local! {
    static WORKER_SLOT: Cell<usize> = const { Cell::new(0) };
}

/// This thread's number within its job, from 1; 0 outside of one.
pub fn worker_slot() -> usize { WORKER_SLOT.with(Cell::get) }

/// Threads for one job: two cores stay free for the running Worlds and the
/// network, and more than eight gain little.
fn threads(items: usize) -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(2).clamp(1, MAXIMUM_THREADS).min(items)
}

/// Runs `work` for every item, in no particular order. Stops handing out
/// items after the first error and returns it.
pub fn try_for_each<T: Send>(items: Vec<T>, work: impl Fn(T) -> Result<()> + Sync) -> Result<()> {
    let threads = threads(items.len());
    if threads <= 1 { return items.into_iter().try_for_each(work); }
    let items = Mutex::new(items.into_iter());
    let failure = Mutex::new(None);
    std::thread::scope(|scope| {
        for slot in 1..=threads {
            let (items, failure, work) = (&items, &failure, &work);
            scope.spawn(move || { WORKER_SLOT.set(slot); loop {
                let Some(item) = items.lock().expect("generation work poisoned").next() else { return; };
                if let Err(error) = work(item) {
                    failure.lock().expect("generation work poisoned").get_or_insert(error);
                    items.lock().expect("generation work poisoned").by_ref().for_each(drop);
                    return;
                }
            } });
        }
    });
    failure.into_inner().expect("generation work poisoned").map_or(Ok(()), Err)
}

/// `(0..count).map(work)` on several threads, results in order. A thread
/// takes `run` neighbouring indexes at a time.
pub fn map<R: Send>(count: usize, run: usize, work: impl Fn(usize) -> R + Sync) -> Vec<R> {
    let threads = threads(count);
    if threads <= 1 { return (0..count).map(work).collect(); }
    let next = AtomicUsize::new(0);
    let mut parts: Vec<(usize, Vec<R>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (1..=threads).map(|slot| { let (next, work) = (&next, &work); scope.spawn(move || {
            WORKER_SLOT.set(slot);
            let mut parts = Vec::new();
            loop {
                let start = next.fetch_add(run, Relaxed);
                if start >= count { return parts; }
                parts.push((start, (start..(start + run).min(count)).map(work).collect()));
            }
        }) }).collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    parts.sort_unstable_by_key(|(start, _)| *start);
    parts.into_iter().flat_map(|(_, results)| results).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_keeps_the_order_and_for_each_reports_errors() {
        assert_eq!(map(1000, 16, |i| i * 2), (0..1000).map(|i| i * 2).collect::<Vec<_>>());
        let sum = AtomicUsize::new(0);
        try_for_each((0..1000).collect(), |i| { sum.fetch_add(i, Relaxed); Ok(()) }).unwrap();
        assert_eq!(sum.into_inner(), 499_500);
        assert!(try_for_each((0..1000).collect(), |i| if i == 500 { anyhow::bail!("stop") } else { Ok(()) }).is_err());
    }
}
