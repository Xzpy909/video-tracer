//! Several threads for independent parts of a picture.

use std::sync::Mutex;
use std::thread;

/// Does something with each item. The order is not defined.
pub(crate) fn for_each<T: Send>(threads: usize, items: Vec<T>, work: impl Fn(T) + Sync) {
    let threads = threads.min(items.len());
    if threads <= 1 {
        return items.into_iter().for_each(work);
    }
    let items = Mutex::new(items.into_iter());
    let run = || {
        loop {
            // Not in the condition of a `while let`, which would hold the lock.
            let item = items.lock().unwrap().next();
            match item {
                Some(item) => work(item),
                None => return,
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(run);
        }
        run();
    });
}
