//! Hands finished files from decoding workers to the threads that create them.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};

use crate::error::{PstdError, PstdResult};

/// Bytes that may wait before producers pause. Decoding is usually faster than
/// creating files, so this lets it finish early without holding a whole mailbox.
const MAX_WAITING_BYTES: usize = 64 * 1024 * 1024;

pub(super) trait QueuedFile: Send {
    /// Whether to write this before waiting files that are not first.
    fn goes_first(&self) -> bool;
    fn size(&self) -> usize;
    fn write(self, root: &Path) -> PstdResult<()>;
}

struct State<T> {
    first: VecDeque<T>,
    rest: VecDeque<T>,
    bytes: usize,
    /// No more files will come.
    closed: bool,
    /// Nothing will be published, so waiting files are worthless.
    failed: bool,
}

pub(super) struct FileQueue<T> {
    state: Mutex<State<T>>,
    /// Signals every change that a producer or writer may be waiting for.
    files_added: Condvar,
    space_freed: Condvar,
}

impl<T: QueuedFile> FileQueue<T> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                first: VecDeque::new(),
                rest: VecDeque::new(),
                bytes: 0,
                closed: false,
                failed: false,
            }),
            files_added: Condvar::new(),
            space_freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().expect("file queue poisoned")
    }

    /// Add a file, first waiting for space. A file above the limit waits for an
    /// empty queue instead.
    pub fn push(&self, file: T) -> PstdResult<()> {
        let size = file.size();
        let mut state = self.lock();
        while !state.failed && state.bytes > 0 && state.bytes + size > MAX_WAITING_BYTES {
            state = self.space_freed.wait(state).expect("file queue poisoned");
        }
        if state.failed {
            return Err(PstdError::OutputWrite("file writer stopped".into()));
        }
        state.bytes += size;
        if file.goes_first() {
            state.first.push_back(file);
        } else {
            state.rest.push_back(file);
        }
        drop(state);
        self.files_added.notify_one();
        Ok(())
    }

    fn next(&self) -> Option<T> {
        let mut state = self.lock();
        loop {
            if state.failed {
                return None;
            }
            let file = state.first.pop_front();
            if let Some(file) = file.or_else(|| state.rest.pop_front()) {
                state.bytes -= file.size();
                drop(state);
                self.space_freed.notify_all();
                return Some(file);
            }
            if state.closed {
                return None;
            }
            state = self.files_added.wait(state).expect("file queue poisoned");
        }
    }

    /// Create files beneath `root` until the queue is closed and empty.
    pub fn write_all(&self, root: &Path) -> PstdResult<()> {
        let stop = StopOnDrop(self);
        while let Some(file) = self.next() {
            file.write(root)?;
        }
        std::mem::forget(stop);
        Ok(())
    }

    /// Let writers finish what is waiting.
    pub fn close(&self) {
        self.lock().closed = true;
        self.files_added.notify_all();
    }

    /// Wakes everyone with a failure when dropped, so that neither an error nor a
    /// panic leaves another thread waiting. Forget it after succeeding.
    pub fn stop_on_drop(&self) -> StopOnDrop<'_, T> {
        StopOnDrop(self)
    }
}

pub(super) struct StopOnDrop<'a, T>(&'a FileQueue<T>);

impl<T> Drop for StopOnDrop<'_, T> {
    fn drop(&mut self) {
        let mut state = match self.0.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.failed = true;
        state.first.clear();
        state.rest.clear();
        drop(state);
        self.0.files_added.notify_all();
        self.0.space_freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    struct Fake<'a> {
        size: usize,
        written: &'a AtomicUsize,
        fail: bool,
    }

    impl QueuedFile for Fake<'_> {
        fn goes_first(&self) -> bool {
            self.size % 2 == 0
        }

        fn size(&self) -> usize {
            self.size
        }

        fn write(self, _: &Path) -> PstdResult<()> {
            if self.fail {
                return Err(PstdError::OutputWrite("disk full".into()));
            }
            self.written.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    #[test]
    fn closing_still_writes_waiting_files_of_any_size() {
        let written = AtomicUsize::new(0);
        let queue = FileQueue::new();
        thread::scope(|scope| {
            let writer = scope.spawn(|| queue.write_all(Path::new("")));
            for size in [0, MAX_WAITING_BYTES * 2, 1, MAX_WAITING_BYTES, 7] {
                queue
                    .push(Fake {
                        size,
                        written: &written,
                        fail: false,
                    })
                    .unwrap();
            }
            queue.close();
            writer.join().unwrap().unwrap();
        });
        assert_eq!(written.into_inner(), 5);
    }

    #[test]
    fn a_failed_writer_releases_blocked_producers() {
        let written = AtomicUsize::new(0);
        let queue = FileQueue::new();
        thread::scope(|scope| {
            let producers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| loop {
                        let pushed = queue.push(Fake {
                            size: MAX_WAITING_BYTES,
                            written: &written,
                            fail: true,
                        });
                        if pushed.is_err() {
                            break;
                        }
                    })
                })
                .collect();
            let error = queue.write_all(Path::new("")).unwrap_err();
            assert!(error.to_string().contains("disk full"));
            for producer in producers {
                producer.join().unwrap();
            }
        });
    }

    #[test]
    fn stopping_discards_waiting_files() {
        let written = AtomicUsize::new(0);
        let queue = FileQueue::new();
        queue
            .push(Fake {
                size: 1,
                written: &written,
                fail: false,
            })
            .unwrap();
        drop(queue.stop_on_drop());
        queue.write_all(Path::new("")).unwrap();
        assert_eq!(written.into_inner(), 0);
    }
}
