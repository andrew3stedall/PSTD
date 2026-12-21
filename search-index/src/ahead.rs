//! Does the coming work of a search on extra threads.
//!
//! A search visits parts in a fixed order, and most of its time goes to waiting for one
//! read after another. Extra threads search the parts behind the current one, so that many
//! reads wait at the same time. The search still takes the results in its own order and
//! uses only those that it would have computed itself: hits, counted reads and errors are
//! the same with any number of threads.
use crate::{
    flow::lock,
    read::{Reads, Stop},
    Res,
};
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Condvar, Mutex, PoisonError,
    },
    thread::{Builder, Scope},
};

/// Searches that may have all their extra threads at the same time. Others get what is left.
const FULL_SEARCHES: usize = 8;

/// The extra threads that all searches share.
#[derive(Default)]
pub(crate) struct Crew {
    /// Most extra threads of one search.
    each: usize,
    busy: AtomicUsize,
}

impl Crew {
    pub fn new(each: usize) -> Self {
        Self {
            each,
            busy: AtomicUsize::new(0),
        }
    }

    fn hire(&self) -> Option<Hired<'_>> {
        let most = self.each * FULL_SEARCHES;
        self.busy
            .fetch_update(Relaxed, Relaxed, |n| (n < most).then_some(n + 1))
            .ok()
            .map(|_| Hired(self))
    }
}

/// Gives the place of an extra thread back.
struct Hired<'a>(&'a Crew);

impl Drop for Hired<'_> {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Relaxed);
    }
}

/// The work of one search. Places number the parts in the order of the search.
pub(crate) trait Work: Sync {
    /// Decides how much of a part is searched. Results for another one are not used.
    type Cutoff: Copy + PartialEq + Send;
    type Found: Send;
    fn places(&self) -> usize;
    /// Routing packs that can rule out the part, each with the part's bit in the mask.
    fn routes(&self, place: usize) -> &[(usize, usize)];
    /// Whether the search ends before this place.
    fn beyond(&self, place: usize, cutoff: Self::Cutoff) -> bool;
    fn route(&self, route: usize, reads: &Reads) -> Res<u64>;
    fn search(&self, place: usize, cutoff: Self::Cutoff, reads: &Reads) -> Res<Self::Found>;
}

/// The result of one piece of work and the reads it took.
type Output<T> = (Res<T>, Reads);
/// The same for a part, with the cutoff it was searched for.
type Searched<W> = (<W as Work>::Cutoff, Output<<W as Work>::Found>);

enum Slot<T> {
    Busy,
    Done(T),
}

enum Job<C> {
    Route(usize),
    Search(usize, C),
}

struct State<W: Work> {
    cutoff: W::Cutoff,
    routes: HashMap<usize, Slot<Output<u64>>>,
    parts: HashMap<usize, Slot<Searched<W>>>,
    /// Masks of the routing packs, once known. The outer `None` means that nobody has
    /// started on the pack.
    masks: Vec<Option<Option<u64>>>,
    /// First place that nobody has started on, and the first that may need a routing pack.
    next: usize,
    look: usize,
    /// Routing packs and parts that the search has used.
    used: (usize, usize),
    waiting: bool,
}

/// One search and its extra threads.
pub(crate) struct Ahead<'a, W: Work> {
    work: &'a W,
    crew: &'a Crew,
    state: Mutex<State<W>>,
    /// Wakes extra threads.
    more: Condvar,
    /// Wakes the search.
    done: Condvar,
    stop: Stop,
    helpers: AtomicUsize,
}

impl<'a, W: Work> Ahead<'a, W> {
    pub fn new(work: &'a W, crew: &'a Crew, routes: usize, cutoff: W::Cutoff) -> Self {
        Self {
            work,
            crew,
            state: Mutex::new(State {
                cutoff,
                routes: HashMap::new(),
                parts: HashMap::new(),
                masks: vec![None; routes],
                next: 0,
                look: 0,
                used: (0, 0),
                waiting: false,
            }),
            more: Condvar::new(),
            done: Condvar::new(),
            stop: Stop::default(),
            helpers: AtomicUsize::new(0),
        }
    }

    /// Tells what the search has found so far.
    pub fn set_cutoff(&self, cutoff: W::Cutoff) {
        if self.crew.each > 0 {
            lock(&self.state).cutoff = cutoff;
        }
    }

    /// The mask of a routing pack. The search asks for each pack once.
    pub fn route<'s>(&'s self, scope: &'s Scope<'s, '_>, route: usize, reads: &Reads) -> Res<u64> {
        if self.crew.each == 0 {
            return self.work.route(route, reads);
        }
        let ready = self.take(|s| match s.routes.remove(&route) {
            Some(Slot::Done(v)) => Some(Some(v)),
            Some(Slot::Busy) => {
                s.routes.insert(route, Slot::Busy);
                None
            }
            None => {
                s.masks[route] = Some(None);
                Some(None)
            }
        });
        let (mask, own) = ready.unwrap_or_else(|| {
            let own = Reads::default();
            (self.work.route(route, &own), own)
        });
        let mask = mask?;
        reads.absorb(&own);
        {
            let mut s = lock(&self.state);
            s.masks[route] = Some(Some(mask));
            s.used.0 += 1;
        }
        self.grow(scope);
        Ok(mask)
    }

    /// The matches of the part at `place`, for the current cutoff.
    pub fn search<'s>(
        &'s self,
        scope: &'s Scope<'s, '_>,
        place: usize,
        cutoff: W::Cutoff,
        reads: &Reads,
    ) -> Res<W::Found> {
        if self.crew.each == 0 {
            return self.work.search(place, cutoff, reads);
        }
        let ready = self.take(|s| match s.parts.remove(&place) {
            Some(Slot::Done(v)) => Some(Some(v)),
            Some(Slot::Busy) => {
                s.parts.insert(place, Slot::Busy);
                None
            }
            None => {
                s.next = s.next.max(place + 1);
                Some(None)
            }
        });
        let (found, own) = match ready {
            Some((of, output)) if of == cutoff => output,
            _ => {
                let own = Reads::default();
                (self.work.search(place, cutoff, &own), own)
            }
        };
        let found = found?;
        reads.absorb_part(&own);
        lock(&self.state).used.1 += 1;
        self.grow(scope);
        Ok(found)
    }

    /// Waits while an extra thread is busy with what the search needs now.
    fn take<T>(&self, mut look: impl FnMut(&mut State<W>) -> Option<T>) -> T {
        let mut s = lock(&self.state);
        loop {
            if let Some(v) = look(&mut s) {
                s.waiting = false;
                return v;
            }
            s.waiting = true;
            s = self.done.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// How many routing packs and parts to have started or ready. A search that goes on
    /// looks further ahead, so one that ends early has done little for nothing.
    fn reach(&self, s: &State<W>) -> (usize, usize) {
        let most = self.crew.each;
        (s.used.0.min(most), (s.used.0 + s.used.1).min(most))
    }

    /// Lets the extra threads go on after the search used a result, with one more if they
    /// may look further ahead than there are threads.
    fn grow<'s>(&'s self, scope: &'s Scope<'s, '_>) {
        let reach = self.reach(&lock(&self.state)).1;
        self.more.notify_one();
        if self.helpers.load(Relaxed) >= reach {
            return;
        }
        let Some(hired) = self.crew.hire() else {
            return;
        };
        let run = move || {
            let _hired = hired;
            self.help();
        };
        // Without another thread the search does the work itself.
        if Builder::new().spawn_scoped(scope, run).is_ok() {
            self.helpers.fetch_add(1, Relaxed);
        }
    }

    fn help(&self) {
        loop {
            let job = {
                let mut s = lock(&self.state);
                loop {
                    if self.stop.is_set() {
                        return;
                    }
                    if let Some(job) = self.claim(&mut s) {
                        break job;
                    }
                    s = self.more.wait(s).unwrap_or_else(PoisonError::into_inner);
                }
            };
            let reads = Reads::until(&self.stop);
            match job {
                Job::Route(route) => {
                    let mask = guard(|| self.work.route(route, &reads));
                    let mut s = lock(&self.state);
                    if let Ok(mask) = mask {
                        s.masks[route] = Some(Some(mask));
                    }
                    s.routes.insert(route, Slot::Done((mask, reads)));
                    self.finished(&s);
                    // The parts of this pack can go on now.
                    self.more.notify_all();
                }
                Job::Search(place, cutoff) => {
                    let found = guard(|| self.work.search(place, cutoff, &reads));
                    let mut s = lock(&self.state);
                    s.parts.insert(place, Slot::Done((cutoff, (found, reads))));
                    self.finished(&s);
                }
            }
        }
    }

    fn finished(&self, s: &State<W>) {
        if s.waiting {
            self.done.notify_one();
        }
    }

    /// The next work to start, parts before routing packs.
    fn claim(&self, s: &mut State<W>) -> Option<Job<W::Cutoff>> {
        let (n, reach) = (self.work.places(), self.reach(s));
        while s.next < n && !self.work.beyond(s.next, s.cutoff) {
            let place = s.next;
            let bits = self.work.routes(place).iter();
            let mut passes = Some(true);
            for &(route, bit) in bits {
                match s.masks[route].flatten() {
                    Some(mask) if mask >> bit & 1 == 0 => {
                        passes = Some(false);
                        break;
                    }
                    Some(_) => {}
                    None => passes = None,
                }
            }
            match passes {
                Some(false) => s.next += 1,
                Some(true) if s.parts.len() < reach.1 => {
                    s.next += 1;
                    s.parts.insert(place, Slot::Busy);
                    return Some(Job::Search(place, s.cutoff));
                }
                _ => break,
            }
        }
        s.look = s.look.max(s.next);
        while s.routes.len() < reach.0 && s.look < n && !self.work.beyond(s.look, s.cutoff) {
            for &(route, _) in self.work.routes(s.look) {
                if s.masks[route].is_none() {
                    s.masks[route] = Some(None);
                    s.routes.insert(route, Slot::Busy);
                    return Some(Job::Route(route));
                }
            }
            s.look += 1;
        }
        None
    }
}

/// Stops the extra threads of a search when it ends in any way.
pub(crate) struct End<'a, 'b, W: Work>(pub &'a Ahead<'b, W>);

impl<W: Work> Drop for End<'_, '_, W> {
    fn drop(&mut self) {
        // Under the lock, so that no thread misses it on its way to sleep.
        let _state = lock(&self.0.state);
        self.0.stop.set();
        self.0.more.notify_all();
    }
}

/// Malformed input can make a decoder panic. The search must hear about that.
fn guard<T>(work: impl FnOnce() -> Res<T>) -> Res<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("internal error".into()))
}
