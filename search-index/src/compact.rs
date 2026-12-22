//! Rewrites segments without their suppressed messages and merges small ones.
use crate::{
    bits::Fields,
    build::{publish_with_routing, Done, Output, WRITERS},
    flow::{Fault, Flow, Reserved},
    part::*,
    read::*,
    routing::{HashStore, SavedHashes},
    store::*,
    Options, Outcome, Res,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::PoisonError,
};

/// Most live messages in a merged segment.
const MAX_LIVE: u64 = 65_536;
/// Parts below this weight are merged with each other, up to the second weight.
const SMALL: u64 = 16 << 20;
const MERGED: u64 = 64 << 20;

/// One part as it is moved to a new one.
struct Source {
    part: Part,
    /// Word ids of the new part.
    words: Vec<u32>,
    gaps: GapBlock,
    cards: Vec<u8>,
    card_ends: Vec<usize>,
}

impl Source {
    /// Reads a part. `alone` tells that no other one goes to the same builder.
    fn load(part: Part, b: &mut PartBuilder, alone: bool, reads: &Reads) -> Res<Self> {
        let terms = &mut b.text.terms;
        let n = part.books()?.text()?.words();
        let mut words = part.all_text(reads)?;
        if words.iter().copied().max().is_some_and(|w| w as usize >= n) {
            return Err(damaged());
        }
        if alone {
            // Common words have high numbers. Low ids keep them together in memory.
            let last = n.saturating_sub(1) as u32;
            terms.expect(n);
            part.each_word(reads, |leaf, number| {
                terms.put(last - number, leaf.term(), leaf.start())
            })?;
            words.iter_mut().for_each(|w| *w = last - *w);
        } else {
            let mut ids = vec![0; n];
            part.each_word(reads, |leaf, number| {
                ids[number as usize] = terms.intern(leaf.term())
            })?;
            words.iter_mut().for_each(|w| *w = ids[*w as usize]);
        }
        let names = part.gap_names(reads)?;
        let names = (0..names.len()).filter_map(|i| names.get(i));
        let names: Vec<u32> = names.map(|n| b.text.gaps.intern(n)).collect();
        let mut gaps = part.all_gaps(reads)?;
        for g in &mut gaps {
            g.1 = *names.get(g.1 as usize).ok_or_else(damaged)?;
        }
        let cards = part.all_cards(reads)?;
        let (mut f, mut card_ends) = (Fields(&cards), vec![]);
        for _ in 0..part.counts().docs {
            card_len(&mut f).ok_or_else(damaged)?;
            card_ends.push(cards.len() - f.0.len());
        }
        Ok(Self {
            part,
            words,
            gaps,
            cards,
            card_ends,
        })
    }

    fn card(&self, doc: u32) -> &[u8] {
        let i = doc as usize;
        let start = if i == 0 { 0 } else { self.card_ends[i - 1] };
        &self.cards[start..self.card_ends[i]]
    }

    fn key(&self, doc: u32) -> &[u8] {
        Fields(self.card(doc)).bytes().unwrap_or_default()
    }

    /// Appends source `i` of the part to a field of the new one. `cursor` advances linearly
    /// when non-aliased sources are copied in ascending order.
    fn copy(
        &self,
        i: u32,
        out: &mut crate::text::Stream,
        cursor: &mut usize,
        reads: &Reads,
    ) -> Res<()> {
        let sources = self.part.sources(reads)?;
        let a = sources.text_start[i as usize];
        let len = sources.text_len[i as usize];
        let b = a + len;
        let first = sources.gap_start[i as usize];
        let last = first + len;
        let start = out.slots() as u32;
        let mut from = *cursor;
        let jumped_back = from != usize::MAX && from > 0 && self.gaps[from - 1].0 >= first;
        if from == usize::MAX || from > self.gaps.len() || jumped_back {
            from = self.gaps.partition_point(|g| g.0 < first);
        } else {
            while from < self.gaps.len() && self.gaps[from].0 < first {
                from += 1;
            }
        }
        while from < self.gaps.len() && self.gaps[from].0 <= last {
            out.gaps
                .push((start + self.gaps[from].0 - first, self.gaps[from].1));
            from += 1;
        }
        if !jumped_back {
            *cursor = from;
        }
        out.ids
            .extend_from_slice(&self.words[a as usize..b as usize]);
        out.lens.push(len);
        Ok(())
    }
}

/// Skips a card.
fn card_len(f: &mut Fields) -> Option<()> {
    let option = |f: &mut Fields| {
        f.size()
            .and_then(|n| f.take(n.saturating_sub(1)))
            .map(|_| ())
    };
    (0..3).try_for_each(|_| f.bytes().map(|_| ()))?;
    option(f)?;
    (0..f.size()?).try_for_each(|_| f.bytes().map(|_| ()))?;
    (0..f.size()?).try_for_each(|_| f.bytes().and_then(|_| option(f)))
}

/// Puts the live messages and tombstones of some parts into one.
fn merge(b: &mut PartBuilder, parts: Vec<Part>) -> Res<()> {
    const GONE: u32 = u32::MAX;
    let reads = &Reads::default();
    let alone = parts.len() == 1;
    let sources: Vec<Source> = parts
        .into_iter()
        .map(|p| Source::load(p, b, alone, reads))
        .collect::<Res<_>>()?;
    let mut order = vec![];
    for (s, source) in sources.iter().enumerate() {
        let sent = &source.part.docs(reads)?.sent;
        let live = (0..source.part.counts().docs).filter(|&d| !source.part.is_dead(d));
        order.extend(live.map(|d| (s, d, sent[d as usize])));
    }
    if sources.len() > 1 {
        order.sort_unstable_by_key(|&(s, d, sent)| {
            (sent.is_none(), Reverse(sent), sources[s].key(d))
        });
    }
    // New numbers of messages and attachments by their old ones.
    let mut docs: Vec<Vec<u32>> = vec![];
    let mut files = vec![];
    for s in &sources {
        docs.push(vec![GONE; s.part.counts().docs as usize]);
        files.push(vec![GONE; s.part.counts().attachments as usize]);
    }
    let mut gap_cursors: Vec<[usize; 4]> = vec![[usize::MAX; 4]; sources.len()];
    for &(s, d, sent) in &order {
        let source = &sources[s];
        let part = &source.part;
        let old = part.docs(reads)?;
        let (from, to) = (old.attachments[d as usize], old.attachments[d as usize + 1]);
        source.copy(
            part.field(SUBJECT) + d,
            &mut b.fields[SUBJECT],
            &mut gap_cursors[s][SUBJECT],
            reads,
        )?;
        source.copy(
            part.field(BODY) + d,
            &mut b.fields[BODY],
            &mut gap_cursors[s][BODY],
            reads,
        )?;
        for a in from..to {
            source.copy(
                part.field(NAME) + a,
                &mut b.fields[NAME],
                &mut gap_cursors[s][NAME],
                reads,
            )?;
            source.copy(
                part.field(CONTENT) + a,
                &mut b.fields[CONTENT],
                &mut gap_cursors[s][CONTENT],
                reads,
            )?;
            files[s][a as usize] = b.states.len() as u32;
            b.states.push(old.states[a as usize]);
        }
        docs[s][d as usize] = b.add_doc(sent, to - from, source.card(d));
    }
    for (s, source) in sources.iter().enumerate() {
        let part = &source.part;
        part.each_facet(reads, |name, units| {
            let map = if name[0] >= FACET_BASENAME {
                &files[s]
            } else {
                &docs[s]
            };
            let id = b.facets.intern(name);
            let new = units.iter().map(|&u| (id, map[u as usize]));
            b.pairs.extend(new.filter(|p| p.1 != GONE));
        })?;
        part.keys(0..part.key_blocks(), reads, |row| {
            if !part.is_dead(row.place) {
                let doc = docs[s].get(row.place as usize).copied();
                b.add_key(row.key, row.rev, row.revision, doc);
            }
        })?;
    }
    Ok(())
}

/// Parts to merge into one, with the place and segment of the result.
struct Task {
    place: usize,
    parts: Vec<usize>,
    weight: u64,
}

/// What happens to the segments: the tasks, and the new segment of every part that stays.
struct Plan {
    tasks: Vec<Task>,
    /// New segment by old one.
    segments: BTreeMap<u64, u64>,
}

fn plan(manifest: &Manifest, small: u64) -> Option<Plan> {
    let mut segments: BTreeMap<u64, (u64, u64, Vec<usize>)> = BTreeMap::new();
    for (i, (_, part)) in manifest.parts().enumerate() {
        let s = segments.entry(part.segment).or_default();
        s.0 += part.live();
        s.1 += part.messages - part.live();
        s.2.push(i);
    }
    let merge_small = segments.values().filter(|s| s.0 < small).count() > 1;
    let mut work: Vec<(u64, u64)> = segments
        .iter()
        .filter(|(_, s)| s.1 > 0 || merge_small && s.0 < small)
        .map(|(&number, s)| (s.0, number))
        .collect();
    // Each segment goes to the first group with room for it, the largest first.
    work.sort_unstable_by_key(|&(live, number)| (Reverse(live), number));
    let mut groups: Vec<(u64, Vec<u64>)> = vec![];
    for (live, number) in work {
        match groups.iter_mut().find(|g| g.0 + live <= MAX_LIVE) {
            Some(g) => {
                g.0 += live;
                g.1.push(number);
            }
            None => groups.push((live, vec![number])),
        }
    }
    groups.retain(|g| g.1.len() > 1 || segments[&g.1[0]].1 > 0);
    if groups.is_empty() {
        return None;
    }
    let mut plan = Plan {
        tasks: vec![],
        segments: BTreeMap::new(),
    };
    for (_, numbers) in groups {
        let target = numbers.iter().copied().min().unwrap_or_default();
        plan.segments.extend(numbers.iter().map(|&n| (n, target)));
        let mut light = vec![];
        for &i in numbers.iter().flat_map(|n| &segments[n].2) {
            let Some(part) = &manifest.packs[i].part else {
                continue;
            };
            if part.weight < SMALL {
                light.push((part.newest.is_none(), Reverse(part.newest), i, part.weight));
            } else if part.live() < part.messages {
                plan.tasks.push(Task {
                    place: i,
                    parts: vec![i],
                    weight: part.weight,
                });
            }
        }
        // Neighbours in time go together.
        light.sort_unstable();
        let mut open: Option<Task> = None;
        for (_, _, i, weight) in light {
            match &mut open {
                Some(t) if t.weight + weight <= MERGED => {
                    t.parts.push(i);
                    t.weight += weight;
                }
                _ => plan.tasks.extend(open.replace(Task {
                    place: i,
                    parts: vec![i],
                    weight,
                })),
            }
        }
        plan.tasks.extend(open);
    }
    // A lone part without suppressed messages stays as it is.
    plan.tasks.retain(|t| {
        let clean = |&i: &usize| {
            manifest.packs[i]
                .part
                .as_ref()
                .is_some_and(|p| p.live() == p.messages)
        };
        t.parts.len() > 1 || !t.parts.iter().all(clean)
    });
    Some(plan)
}

pub fn compact(opt: &Options, root: &Path, digest: &str, run: &str, small: u64) -> Res<Outcome> {
    let parent = Manifest::load(root, digest)?;
    let Some(plan) = plan(&parent, small) else {
        return Ok(Outcome {
            built: false,
            manifest: digest.into(),
            attachments_cut: None,
        });
    };
    let store = Store::open(root)?;
    let fault = Fault::default();
    let flow: Flow<(&Task, Reserved)> = Flow::new(opt.memory, 1, &fault);
    let workers = opt.workers().min(plan.tasks.len()).max(1);
    let writes = Flow::new(0, workers, &fault);
    let hash_store = HashStore::new(&store, (opt.memory / 32).max(4 << 20));
    let done = Done::default();
    let out = Output {
        store: &store,
        writes: &writes,
        memory: &flow,
        hashes: &hash_store,
        done: &done,
    };
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                fault.guard(|| {
                    let mut b = PartBuilder::default();
                    while let Some((task, reserved)) = flow.pop() {
                        let open = |&i: &usize| parent.open(root, i, &Reads::default());
                        let parts = task.parts.iter().map(open).collect::<Res<Vec<_>>>()?;
                        b.clear();
                        merge(&mut b, parts)?;
                        let finished = if b.is_empty() {
                            vec![]
                        } else {
                            vec![b.finish()?]
                        };
                        out.send((task.place, 0), finished, reserved)?;
                    }
                    Ok(())
                });
                writes.producer_done();
            });
        }
        for _ in 0..WRITERS {
            s.spawn(|| fault.guard(|| out.write_all()));
        }
        fault.guard(|| {
            for task in &plan.tasks {
                let mut reserved = Reserved::default();
                flow.reserve(&mut reserved, task.weight as usize * 2 + (4 << 20))?;
                flow.push((task, reserved));
            }
            Ok(())
        });
        flow.producer_done();
    });
    fault.result()?;
    // New parts take the place of the first part they replace.
    type CompactPack = (u64, usize, PackEntry, Vec<u32>, Option<SavedHashes>);
    let mut packs: Vec<CompactPack> = vec![];
    let segment = |old: u64| plan.segments.get(&old).copied().unwrap_or(old);
    let old = |i: usize| {
        parent.packs[i]
            .part
            .as_ref()
            .map_or(0, |p| segment(p.segment))
    };
    for ((i, _), entry, saved) in done.into_inner().unwrap_or_else(PoisonError::into_inner) {
        packs.push((old(i), i, entry, vec![], Some(saved)));
    }
    let replaced: HashSet<usize> = plan
        .tasks
        .iter()
        .flat_map(|t| t.parts.iter().copied())
        .collect();
    let parent_parts = parent.part_count();
    for (i, entry) in parent.packs[..parent_parts].iter().enumerate() {
        if !replaced.contains(&i) {
            packs.push((
                old(i),
                i,
                entry.clone(),
                parent.dead(root, i, &Reads::default())?,
                None,
            ));
        }
    }
    packs.sort_unstable_by_key(|p| (p.0, p.1));
    let parent_routings: Vec<PackEntry> = parent
        .packs
        .iter()
        .filter(|p| p.routing.is_some())
        .cloned()
        .collect();
    let mut manifest = Manifest {
        run: run.into(),
        parent: Some(digest.into()),
        packs: vec![],
        ..parent
    };
    manifest.counts.suppressed_messages = 0;
    let mut dead = vec![];
    let mut old_to_new: Vec<Option<usize>> = vec![None; parent_parts];
    let mut new_indices = vec![];
    let mut new_hashes = vec![];
    for (segment, old_idx, mut entry, gone, saved) in packs {
        if let Some(part) = &mut entry.part {
            part.segment = segment;
        }
        let new_idx = manifest.packs.len();
        if let Some(saved) = saved {
            new_indices.push(new_idx);
            new_hashes.push(saved);
        } else {
            old_to_new[old_idx] = Some(new_idx);
        }
        manifest.packs.push(entry);
        dead.push(gone);
    }
    // Preserve untouched parent routing packs (remapping surviving part slots).
    for mut rpack in parent_routings {
        if let Some(r) = &mut rpack.routing {
            for slot in &mut r.parts {
                *slot = slot.and_then(|old_idx| old_to_new.get(old_idx).copied().flatten());
            }
            if r.parts.iter().any(Option::is_some) {
                manifest.packs.push(rpack);
            }
        }
    }
    Ok(Outcome {
        built: true,
        manifest: publish_with_routing(
            &store,
            manifest,
            &dead,
            &hash_store,
            &new_indices,
            &new_hashes,
            opt.threads,
        )?,
        attachments_cut: None,
    })
}
