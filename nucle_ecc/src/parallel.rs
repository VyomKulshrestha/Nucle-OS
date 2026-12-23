//! Work on many strands at once.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Threads one call uses at most, however many cores there are.
pub const MAX_THREADS: usize = 16;

/// `f` over `items` on every available core, up to [`MAX_THREADS`], results
/// in input order whatever the number of threads. Work is handed out one
/// item at a time, so a few slow items do not leave the other threads idle.
/// Where threads are not available, as on `wasm32-unknown-unknown`, the
/// items are done one after the other.
pub fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    map_on(cores.min(MAX_THREADS), items, f)
}

fn map_on<T: Sync, R: Send>(threads: usize, items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = threads.min(items.len());
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { break };
                        mine.push((i, f(item)));
                    }
                    mine
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("a decoding thread panicked")).collect()
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_the_input_order_on_any_number_of_threads() {
        let items: Vec<u64> = (0..500).collect();
        let expected: Vec<u64> = items.iter().map(|x| x * x).collect();
        for threads in [0, 1, 2, 3, 16, 1000] {
            // The first items are the slowest.
            let slow_first = |&x: &u64| {
                if x < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                x * x
            };
            assert_eq!(map_on(threads, &items, slow_first), expected, "{threads} threads");
        }
        assert!(parallel_map(&[], |x: &u64| *x).is_empty());
    }
}
