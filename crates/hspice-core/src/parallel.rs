//! A minimal fork-join helper over scoped threads.

use std::sync::Mutex;

/// Runs `work` on every task with up to `threads` threads, the calling
/// thread included, and returns the results in task order.
///
/// Tasks are taken from a shared queue, so faster threads take more of
/// them. Threads that cannot be started only leave more tasks to the
/// others; with one thread or one task everything runs on the calling
/// thread.
pub(crate) fn map<T, R>(tasks: Vec<T>, threads: usize, work: impl Fn(T) -> R + Sync) -> Vec<R>
where
    T: Send,
    R: Send,
{
    map_with(tasks, threads, || (), |(), task| work(task))
}

/// [`map`] with per-thread state: each thread makes one with `init` and
/// passes it to every task it runs, so buffers are reused across tasks.
pub(crate) fn map_with<T, R, S>(
    tasks: Vec<T>,
    threads: usize,
    init: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, T) -> R + Sync,
) -> Vec<R>
where
    T: Send,
    R: Send,
{
    let count = tasks.len();
    let helpers = threads.min(count).saturating_sub(1);
    if helpers == 0 {
        let mut state = init();
        return tasks
            .into_iter()
            .map(|task| work(&mut state, task))
            .collect();
    }
    let queue = Mutex::new(tasks.into_iter().enumerate());
    let drain = || {
        let mut state = init();
        let mut done = Vec::new();
        loop {
            let next = match queue.lock() {
                Ok(mut queue) => queue.next(),
                // Another thread panicked while taking a task; it unwinds
                // through the scope, so the results no longer matter.
                Err(_) => None,
            };
            let Some((index, task)) = next else {
                return done;
            };
            done.push((index, work(&mut state, task)));
        }
    };
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..helpers)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, drain).ok())
            .collect();
        let mut results = drain();
        for handle in handles {
            // A panicking helper unwinds through `scope` instead.
            if let Ok(done) = handle.join() {
                results.extend(done);
            }
        }
        results
    });
    results.sort_unstable_by_key(|&(index, _)| index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::map;

    #[test]
    fn results_keep_task_order() {
        for threads in [1, 2, 7, 64] {
            let squares = map((0..100_u64).collect(), threads, |n| n * n);
            assert_eq!(squares, (0..100_u64).map(|n| n * n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn no_tasks_give_no_results() {
        assert_eq!(map(Vec::<u8>::new(), 4, u32::from), Vec::<u32>::new());
    }
}
