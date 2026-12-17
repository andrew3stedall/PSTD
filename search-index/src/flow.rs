//! Moves work between threads within a memory budget.
use crate::Res;
use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Locks also after another thread panicked. The run then fails anyway.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The first error of a group of threads. It stops all of them.
#[derive(Default)]
pub struct Fault {
    stop: AtomicBool,
    error: Mutex<Option<Error>>,
}

impl Fault {
    pub fn set(&self, error: Error) {
        // Threads that fail because others did come second.
        if !self.stop.swap(true, Ordering::SeqCst) {
            *lock(&self.error) = Some(error);
        }
    }

    pub fn is_set(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Runs `work` and stops the other threads when it fails or panics.
    pub fn guard(&self, work: impl FnOnce() -> Res<()>) {
        match catch_unwind(AssertUnwindSafe(work)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => self.set(e),
            Err(_) => self.set("internal error, or an input file is malformed".into()),
        }
    }

    pub fn result(&self) -> Res<()> {
        match self.is_set() {
            true => Err(lock(&self.error).take().unwrap_or_else(|| "stopped".into())),
            false => Ok(()),
        }
    }
}

struct State<T> {
    queue: VecDeque<T>,
    /// Producers that may still add work.
    producers: usize,
    /// Bytes reserved now.
    used: usize,
    /// Reservations that were handed on and will be released without more input.
    active: usize,
    /// One producer may pass the limit when nothing else can free memory.
    over: bool,
}

/// A queue whose producers reserve memory before they create work.
pub struct Flow<'a, T> {
    limit: usize,
    state: Mutex<State<T>>,
    change: Condvar,
    fault: &'a Fault,
}

/// Memory reserved for one item.
#[derive(Default)]
pub struct Reserved {
    bytes: usize,
    over: bool,
}

/// Takes reservations back.
pub trait Memory: Sync {
    /// Lowers a reservation to what is still in use.
    fn shrink(&self, r: &mut Reserved, bytes: usize);
    /// Frees the reservation of a finished item.
    fn release(&self, r: Reserved);
}

impl<'a, T> Flow<'a, T> {
    pub fn new(limit: usize, producers: usize, fault: &'a Fault) -> Self {
        let queue = VecDeque::new();
        let state = State {
            queue,
            producers,
            used: 0,
            active: 0,
            over: false,
        };
        Self {
            limit,
            state: Mutex::new(state),
            change: Condvar::new(),
            fault,
        }
    }

    /// Waits for a change. Looks up now and then, as a fault does not wake anyone.
    fn wait<'g>(&self, guard: MutexGuard<'g, State<T>>) -> MutexGuard<'g, State<T>> {
        let time = Duration::from_millis(20);
        self.change
            .wait_timeout(guard, time)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// Adds `bytes` to a reservation, waiting until they fit. When only producers
    /// hold memory, waiting cannot help, so one of them goes on.
    pub fn reserve(&self, r: &mut Reserved, bytes: usize) -> Res<()> {
        let mut s = lock(&self.state);
        while !r.over && s.used + bytes > self.limit {
            if self.fault.is_set() {
                return Err("stopped".into());
            }
            if s.active == 0 && !s.over {
                (s.over, r.over) = (true, true);
                break;
            }
            s = self.wait(s);
        }
        s.used += bytes;
        r.bytes += bytes;
        Ok(())
    }

    /// Queues an item. Its reservation is released by whoever finishes it.
    pub fn push(&self, item: T) {
        let mut s = lock(&self.state);
        s.active += 1;
        s.queue.push_back(item);
        self.change.notify_all();
    }

    pub fn producer_done(&self) {
        lock(&self.state).producers -= 1;
        self.change.notify_all();
    }

    /// The next item, or `None` when all work is done or the run failed.
    pub fn pop(&self) -> Option<T> {
        let mut s = lock(&self.state);
        loop {
            if self.fault.is_set() {
                return None;
            }
            if let Some(item) = s.queue.pop_front() {
                return Some(item);
            }
            if s.producers == 0 {
                return None;
            }
            s = self.wait(s);
        }
    }
}

impl<T: Send> Memory for Flow<'_, T> {
    fn shrink(&self, r: &mut Reserved, bytes: usize) {
        let less = r.bytes.saturating_sub(bytes);
        r.bytes -= less;
        lock(&self.state).used -= less;
        self.change.notify_all();
    }

    fn release(&self, r: Reserved) {
        let mut s = lock(&self.state);
        s.used -= r.bytes;
        s.active -= 1;
        if r.over {
            s.over = false;
        }
        self.change.notify_all();
    }
}

/// Calls `work` for every number below `n` on up to `threads` threads.
pub fn parallel(threads: usize, n: usize, work: impl Fn(usize) -> Res<()> + Sync) -> Res<()> {
    let (next, fault) = (AtomicUsize::new(0), Fault::default());
    let run = || {
        fault.guard(|| {
            while !fault.is_set() {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                work(i)?;
            }
            Ok(())
        });
    };
    std::thread::scope(|s| {
        for _ in 1..threads.min(n) {
            s.spawn(run);
        }
        run();
    });
    fault.result()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_producer_passes_the_limit() {
        let fault = Fault::default();
        let flow = Flow::new(10, 1, &fault);
        let mut r = Reserved::default();
        flow.reserve(&mut r, 8).unwrap();
        flow.reserve(&mut r, 8).unwrap();
        flow.push(1);
        flow.producer_done();
        assert_eq!((flow.pop(), flow.pop()), (Some(1), None));
        flow.shrink(&mut r, 5);
        flow.release(r);
        assert_eq!(lock(&flow.state).used, 0);
    }

    #[test]
    fn first_error_wins() {
        let err = parallel(
            4,
            100,
            |i| if i == 50 { Err("fifty".into()) } else { Ok(()) },
        );
        assert_eq!(err.unwrap_err().to_string(), "fifty");
        assert!(parallel(4, 3, |i| if i > 5 { panic!() } else { Ok(()) }).is_ok());
    }
}
