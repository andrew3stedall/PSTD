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

/// Runs a search. `take` gets the matches of each part in order and returns the cutoff for
/// the parts after it.
pub(crate) fn run<W: Work>(
    work: &W,
    crew: &Crew,
    routes: usize,
    mut cutoff: W::Cutoff,
    reads: &Reads,
    mut take: impl FnMut(W::Found) -> Res<W::Cutoff>,
) -> Res<()> {
    let ahead = Ahead::new(work, crew, routes, cutoff);
    let mut masks = vec![None; routes];
    std::thread::scope(|scope| {
        let _end = End(&ahead);
        'places: for place in 0..work.places() {
            if work.beyond(place, cutoff) {
                break;
            }
            for &(route, bit) in work.routes(place) {
                let mask = match masks[route] {
                    Some(mask) => mask,
                    None => *masks[route].insert(ahead.route(scope, route, reads)?),
                };
                if mask >> bit & 1 == 0 {
                    continue 'places;
                }
            }
            cutoff = take(ahead.search(scope, place, cutoff, reads)?)?;
            if crew.each > 0 {
                lock(&ahead.state).cutoff = cutoff;
            }
        }
        Ok(())
    })
}

/// One search and its extra threads.
struct Ahead<'a, W: Work> {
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
    fn new(work: &'a W, crew: &'a Crew, routes: usize, cutoff: W::Cutoff) -> Self {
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

    /// The mask of a routing pack. The search asks for each pack once.
    fn route<'s>(&'s self, scope: &'s Scope<'s, '_>, route: usize, reads: &Reads) -> Res<u64> {
        if self.crew.each == 0 {
            return self.work.route(route, reads);
        }
        let ready = self.wait(|s| match s.routes.get(&route) {
            Some(Slot::Busy) => None,
            Some(Slot::Done(_)) => Some(s.routes.remove(&route)),
            None => {
                s.masks[route] = Some(None);
                Some(None)
            }
        });
        let (mask, own) = match ready {
            Some(Slot::Done(output)) => output,
            _ => {
                let own = Reads::default();
                (self.work.route(route, &own), own)
            }
        };
        let mask = mask?;
        reads.absorb(&own);
        let reach = {
            let mut s = lock(&self.state);
            s.masks[route] = Some(Some(mask));
            s.used.0 += 1;
            self.reach(&s).1
        };
        self.grow(scope, reach);
        Ok(mask)
    }

    /// The matches of the part at `place`, for the current cutoff.
    fn search<'s>(
        &'s self,
        scope: &'s Scope<'s, '_>,
        place: usize,
        cutoff: W::Cutoff,
        reads: &Reads,
    ) -> Res<W::Found> {
        if self.crew.each == 0 {
            return self.work.search(place, cutoff, reads);
        }
        let ready = self.wait(|s| match s.parts.get(&place) {
            Some(Slot::Busy) => None,
            Some(Slot::Done(_)) => Some(s.parts.remove(&place)),
            None => {
                s.next = s.next.max(place + 1);
                Some(None)
            }
        });
        let (found, own) = match ready {
            Some(Slot::Done((of, output))) if of == cutoff => output,
            _ => {
                let own = Reads::default();
                (self.work.search(place, cutoff, &own), own)
            }
        };
        let found = found?;
        reads.absorb_part(&own);
        let reach = {
            let mut s = lock(&self.state);
            s.used.1 += 1;
            self.reach(&s).1
        };
        self.grow(scope, reach);
        Ok(found)
    }

    /// Waits while an extra thread is busy with what the search needs now.
    fn wait<T>(&self, mut look: impl FnMut(&mut State<W>) -> Option<T>) -> T {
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
    fn grow<'s>(&'s self, scope: &'s Scope<'s, '_>, reach: usize) {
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
struct End<'a, 'b, W: Work>(&'a Ahead<'b, W>);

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Parts with numbers for matches. The search wants the first ones from `cutoff` up.
    struct Fake {
        routes: Vec<Vec<(usize, usize)>>,
        seed: u64,
        /// Place that fails, or panics.
        bad: Option<(usize, bool)>,
        started: AtomicUsize,
    }

    impl Fake {
        fn new(places: usize, seed: u64) -> Self {
            Self {
                routes: (0..places).map(|p| vec![(p / 8, p % 8)]).collect(),
                seed,
                bad: None,
                started: AtomicUsize::new(0),
            }
        }

        fn random(&self, at: usize) -> u64 {
            (at as u64 + 1)
                .wrapping_mul(self.seed | 1)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                >> 40
        }
    }

    impl Work for Fake {
        type Cutoff = Option<usize>;
        type Found = Vec<usize>;

        fn places(&self) -> usize {
            self.routes.len()
        }

        fn routes(&self, place: usize) -> &[(usize, usize)] {
            &self.routes[place]
        }

        fn beyond(&self, place: usize, cutoff: Option<usize>) -> bool {
            cutoff.is_some_and(|c| place > c)
        }

        fn route(&self, route: usize, reads: &Reads) -> Res<u64> {
            reads.add(1, 1000 + route as u64);
            std::thread::sleep(Duration::from_micros(self.random(route) % 200));
            Ok(self.random(route + 1000))
        }

        fn search(&self, place: usize, cutoff: Option<usize>, reads: &Reads) -> Res<Vec<usize>> {
            self.started.fetch_add(1, Relaxed);
            // Known cutoffs change the reads.
            reads.add(2 + cutoff.map_or(0, |c| c as u64), place as u64);
            std::thread::sleep(Duration::from_micros(self.random(place) % 300));
            match self.bad {
                Some((p, false)) if p == place => Err(format!("place {p}").into()),
                Some((p, true)) if p == place => panic!(),
                _ => Ok(vec![place; self.random(place + 5000) as usize % 3]),
            }
        }
    }

    /// Everything a caller can see of a search that wants `limit` matches.
    fn outcome(
        work: &Fake,
        crew: &Crew,
        limit: usize,
    ) -> (Vec<usize>, Option<String>, Option<[u64; 2]>) {
        let (reads, mut all) = (Reads::default(), vec![]);
        let routes = work.places().div_ceil(8);
        let result = run(work, crew, routes, None, &reads, |mut found| {
            all.append(&mut found);
            // Parts up to 3 places behind the last match still count.
            Ok(all.get(limit - 1).map(|&last| last + 3))
        });
        let error = result.err().map(|e| e.to_string());
        // A failed search does not report its reads.
        let counted = [reads.count.get(), reads.bytes.get()];
        let counted = error.is_none().then_some(counted);
        (all, error, counted)
    }

    #[test]
    fn threads_do_not_change_the_result() {
        for seed in 1..40 {
            let mut work = Fake::new(seed as usize * 5, seed);
            if seed % 5 == 0 {
                work.bad = Some((seed as usize * 3, false));
            }
            for limit in [1, 7, 1000] {
                let want = outcome(&work, &Crew::default(), limit);
                for each in [1, 4, 16] {
                    let crew = Crew::new(each);
                    assert_eq!(outcome(&work, &crew, limit), want);
                    assert_eq!(crew.busy.load(Relaxed), 0);
                }
            }
        }
    }

    #[test]
    fn a_panic_reaches_the_search() {
        let mut work = Fake::new(64, 3);
        for place in 0..64 {
            work.bad = Some((place, true));
            let crew = Crew::new(8);
            let got = catch_unwind(AssertUnwindSafe(|| outcome(&work, &crew, 1000).1));
            // The search panics itself, hears of it, or a routing pack ruled the part out.
            assert!(!matches!(got, Ok(Some(e)) if e != "internal error"));
            assert_eq!(crew.busy.load(Relaxed), 0);
        }
    }

    #[test]
    fn a_short_search_starts_little() {
        let mut work = Fake::new(1000, 1);
        work.routes = vec![vec![]; 1000];
        let used = {
            outcome(&work, &Crew::default(), 1);
            work.started.swap(0, Relaxed)
        };
        outcome(&work, &Crew::new(64), 1);
        assert!(work.started.load(Relaxed) <= 3 * used);
    }

    #[test]
    fn searches_share_the_threads() {
        let crew = Crew::new(2);
        let hired: Vec<_> = std::iter::from_fn(|| crew.hire()).collect();
        assert_eq!(hired.len(), 2 * FULL_SEARCHES);
        let work = Fake::new(50, 9);
        assert_eq!(
            outcome(&work, &crew, 1000),
            outcome(&work, &Crew::default(), 1000)
        );
    }
}
