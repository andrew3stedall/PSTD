//! Builds a generation from an export.
use crate::{
    flow::{lock, parallel, Fault, Flow, Memory, Reserved},
    input::{is_upsert, read_shard, Export, FileSpec, Intake, ShardSpec, Sink, Table},
    pack::Finished,
    part::*,
    read::{PageCache, Reads},
    routing::{FilterKind, HashStore, PartHashes, SavedHashes, ROUTING_GROUP},
    sha::{hex, sha256, Hasher},
    store::*,
    text::{folded, hash_key},
    Options, Outcome, Res,
};
use parquet::data_type::ByteArray;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fs::File,
    io::{BufReader, Read, Seek, Write},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::Instant,
};

/// Opt-in finish times of each build role, written to stderr as one JSON line when
/// `MAIL_INDEX_TIMINGS` is set. Records only role names, counts and seconds.
struct Timings {
    start: Instant,
    marks: Option<Mutex<Vec<(&'static str, f64)>>>,
}

impl Timings {
    fn new() -> Self {
        let on = std::env::var_os("MAIL_INDEX_TIMINGS").is_some();
        Timings {
            start: Instant::now(),
            marks: on.then(Mutex::default),
        }
    }

    fn mark(&self, role: &'static str) {
        if let Some(marks) = &self.marks {
            lock(marks).push((role, self.start.elapsed().as_secs_f64()));
        }
    }

    /// Prints the first and last finish time and the count for each role, in first-seen order.
    fn report(&self) {
        let Some(marks) = &self.marks else { return };
        let mut roles: Vec<(&str, usize, f64, f64)> = vec![];
        for &(role, at) in lock(marks).iter() {
            match roles.iter_mut().find(|r| r.0 == role) {
                Some(r) => {
                    r.1 += 1;
                    r.2 = r.2.min(at);
                    r.3 = r.3.max(at);
                }
                None => roles.push((role, 1, at, at)),
            }
        }
        let fields: Vec<String> = roles
            .iter()
            .map(|(role, n, first, last)| {
                format!("\"{role}\":{{\"count\":{n},\"first\":{first:.3},\"last\":{last:.3}}}")
            })
            .collect();
        eprintln!("{{\"timings\":{{{}}}}}", fields.join(","));
    }
}

/// Default for the text in one part. Small shards are split further, so that all threads help.
pub const PART_TEXT: usize = 48 << 20;
const MIN_PART_TEXT: usize = 8 << 20;
/// Parts a shard is split into when that makes none smaller than the minimum.
const SPLIT: usize = 6;
/// Minimum shard count before adjacent small shards are deterministically grouped.
const MERGE_MIN_SHARDS: usize = 8;
/// A part ends early when its words need more memory than usual, for [`PART_TEXT`].
const MAX_WEIGHT: usize = 128 << 20;
/// Memory set aside per byte of text while a part is built.
const COST: usize = 4;
/// Weight of a message, participant or attachment apart from its text. Rows with their
/// strings and postings take about [`COST`] times as much memory.
pub const ROW: usize = 80;
/// Messages above this size reserve more, for the case that they repeat no word.
const LARGE: usize = 4 << 20;
const LARGE_COST: usize = 8;
/// Budget per worker, for [`PART_TEXT`]. Each keeps the buffers of its largest part.
const WORKER: usize = 160 << 20;

pub struct PersonIn {
    pub role: u8,
    pub name: Option<ByteArray>,
    pub smtp: Option<ByteArray>,
}

pub struct FileIn {
    pub key: ByteArray,
    pub name: Option<ByteArray>,
    pub state: u8,
    pub parts: usize,
}

pub struct DocIn {
    pub key: ByteArray,
    pub rev: ByteArray,
    pub seq: i64,
    pub upsert: bool,
    pub hash: ByteArray,
    pub scope: ByteArray,
    pub sent: Option<i64>,
    pub subject: Option<ByteArray>,
    pub people: usize,
    pub files: usize,
    /// Number of body chunks.
    pub parts: usize,
}

/// Messages of one part. Chunks are in the order of body, then attachments.
#[derive(Default)]
pub struct Batch {
    place: (usize, usize),
    pub docs: Vec<DocIn>,
    pub people: Vec<PersonIn>,
    pub files: Vec<FileIn>,
    pub chunks: Vec<ByteArray>,
    reserved: Reserved,
}

/// Digest that is equal only for the same rev, op and payload hash.
fn content(rev: &[u8], op: bool, hash: &[u8]) -> [u8; 8] {
    // With its length in front, no other rev can give the same bytes.
    let len = 8 + rev.len() + 1 + hash.len();
    let digest = if len <= 192 {
        let mut buf = [0u8; 192];
        buf[..8].copy_from_slice(&(rev.len() as u64).to_le_bytes());
        buf[8..8 + rev.len()].copy_from_slice(rev);
        buf[8 + rev.len()] = op.into();
        buf[9 + rev.len()..len].copy_from_slice(hash);
        sha256(&buf[..len])
    } else {
        let mut data = Vec::with_capacity(len);
        data.extend_from_slice(&(rev.len() as u64).to_le_bytes());
        data.extend_from_slice(rev);
        data.push(op.into());
        data.extend_from_slice(hash);
        sha256(&data)
    };
    digest[..8].try_into().expect("8 bytes")
}

/// A bitmap of key hashes plus exact 32-bit hash verification that skips non-matching
/// keys of the parent without false-positive key group reads.
pub struct KeyFilter {
    bits: Vec<u64>,
    shift: u32,
    exact: Vec<u32>,
}

impl KeyFilter {
    fn new(hashes: impl ExactSizeIterator<Item = u32>) -> Self {
        let size = (hashes.len() * 64)
            .next_power_of_two()
            .clamp(1 << 10, 1 << 31);
        let mut exact = Vec::with_capacity(hashes.len());
        let mut filter = Self {
            bits: vec![0; size / 64],
            shift: 32 - size.ilog2(),
            exact: vec![],
        };
        for h in hashes {
            let at = h >> filter.shift;
            filter.bits[at as usize / 64] |= 1 << (at % 64);
            exact.push(h);
        }
        exact.sort_unstable();
        exact.dedup();
        filter.exact = exact;
        filter
    }

    #[inline(always)]
    pub fn may_have(&self, hash: u32) -> bool {
        let at = hash >> self.shift;
        if self.bits[at as usize / 64] >> (at % 64) & 1 == 0 {
            return false;
        }
        self.exact.binary_search(&hash).is_ok()
    }
}

// Heads ------------------------------------------------------------------------

/// Columns of a head row that decide its fate.
struct Head {
    key: ByteArray,
    rev: ByteArray,
    seq: i64,
    upsert: bool,
    content: [u8; 8],
}

fn read_heads(spec: &ShardSpec, dir: &Path, compare: bool) -> Res<Vec<Head>> {
    let table = Table::open(&spec.head, dir)?;
    let (mut key, mut rev) = (table.text("msg_key")?, table.text("rev")?);
    let (mut seq, mut op) = (table.int("source_seq")?, table.text("op")?);
    let mut hash = table.text("payload_hash")?;
    let mut out = Vec::with_capacity(spec.head.rows as usize);
    for _ in 0..spec.head.rows {
        let (rev, upsert) = (rev.get()?, is_upsert(op.get()?.data())?);
        let hash = hash.get()?;
        let content = if compare {
            content(rev.data(), upsert, hash.data())
        } else {
            [0; 8]
        };
        out.push(Head {
            key: key.get()?,
            rev,
            seq: seq.get()?,
            upsert,
            content,
        });
    }
    Ok(out)
}

/// What a delta changes in the parent, and which of its rows apply.
#[derive(Default)]
struct Changes {
    /// One flag per row of each shard. Empty when all rows apply.
    applied: Vec<Vec<bool>>,
    dead: Vec<Vec<u32>>,
    counts: Totals,
}

struct Match {
    shard: usize,
    row: usize,
    place: u32,
    live: bool,
    revision: Revision,
    states: [u64; 5],
}

/// Compares the rows of some shards with the parent.
fn resolve(
    heads: &[(usize, Vec<Head>)],
    parent: &Manifest,
    root: &Path,
    threads: usize,
    changes: &Mutex<Changes>,
) -> Res<()> {
    let mut rows: HashMap<&[u8], (usize, usize)> = HashMap::new();
    for (s, (_, heads)) in heads.iter().enumerate() {
        for (row, h) in heads.iter().enumerate() {
            if rows.insert(h.key.data(), (s, row)).is_some() {
                return Err("a message key appears twice in the export".into());
            }
        }
    }
    let hashes: Vec<u32> = rows.keys().map(|k| hash_key(k)).collect();
    let filter = KeyFilter::new(hashes.iter().copied());
    let part_count = parent.part_count();
    let mut active = vec![true; part_count];
    // For small deltas, probe parent routing packs' Key filters to skip untouched parts.
    if rows.len() <= 512 {
        let rcache = Arc::new(PageCache::default());
        let rreads = Reads::default();
        for (pack_idx, _, rentry) in parent.routings() {
            for idx in rentry.parts.iter().flatten() {
                active[*idx] = false;
            }
            let rpack = parent.open_routing(root, pack_idx, Some(rcache.clone()), &rreads)?;
            let mut hits = 0u64;
            let all_mask = if rpack.parts == 64 {
                u64::MAX
            } else {
                (1u64 << rpack.parts) - 1
            };
            for &key in rows.keys() {
                hits |= rpack.may_have(FilterKind::Key, key, &rreads)?;
                if hits == all_mask {
                    break;
                }
            }
            for (slot, maybe_idx) in rentry.parts.iter().enumerate() {
                if let Some(idx) = maybe_idx {
                    if (hits >> slot) & 1 != 0 {
                        active[*idx] = true;
                    }
                }
            }
        }
    }
    parallel(threads, part_count, |index| {
        if !active[index] {
            return Ok(());
        }
        let reads = Reads::default();
        let part = parent.open(root, index, &reads)?;
        let docs = part.counts().docs;
        let mut found = vec![];
        part.match_keys(&filter, &reads, |row| {
            if let Some(&(shard, r)) = rows.get(row.key) {
                if !part.is_dead(row.place) {
                    found.push(Match {
                        shard,
                        row: r,
                        place: row.place,
                        live: row.place < docs,
                        revision: row.revision,
                        states: [0; 5],
                    });
                }
            }
        })?;
        for m in found.iter_mut().filter(|m| m.live) {
            let docs = part.docs(&reads)?;
            let span = docs.attachments.get(m.place as usize..m.place as usize + 2);
            let &[a, b] = span.ok_or_else(crate::read::damaged)? else {
                continue;
            };
            docs.states[a as usize..b as usize]
                .iter()
                .for_each(|&s| m.states[s as usize] += 1);
        }
        let mut changes = lock(changes);
        let changes = &mut *changes;
        for m in found {
            let (number, rows) = &heads[m.shard];
            let head = &rows[m.row];
            if head.seq == m.revision.seq && head.content != m.revision.content {
                return Err("a row repeats a source_seq with other content".into());
            }
            if head.seq <= m.revision.seq {
                changes.applied[*number][m.row] = false;
                continue;
            }
            changes.dead[index].push(m.place);
            if m.live {
                changes.counts.live_messages -= 1;
                changes.counts.suppressed_messages += 1;
                changes.counts.add_states(&m.states, -1);
            } else {
                changes.counts.tombstones -= 1;
            }
        }
        Ok(())
    })
}

/// Rows of one shard in key order: lengths of key and rev, source_seq, op, key, rev.
fn sorted_rows(heads: &[Head]) -> Vec<u8> {
    let mut order: Vec<&Head> = heads.iter().collect();
    order.sort_unstable_by_key(|h| h.key.data());
    let mut out = vec![];
    for h in order {
        out.extend((h.key.len() as u32).to_le_bytes());
        out.extend((h.rev.len() as u32).to_le_bytes());
        out.extend(h.seq.to_le_bytes());
        out.push(h.upsert.into());
        out.extend_from_slice(h.key.data());
        out.extend_from_slice(h.rev.data());
    }
    out
}

// Parts ------------------------------------------------------------------------

/// Parts of a build or compaction with their place in the order and routing hashes.
pub type Done = Mutex<Vec<((usize, usize), PackEntry, SavedHashes)>>;

/// A pack on its way to the disk. Hashing and writing overlap.
pub struct Job {
    place: (usize, usize),
    finished: Finished,
    summary: Summary,
    hashes: Mutex<Option<SavedHashes>>,
    /// What to give back when the pack is published.
    reserved: Mutex<Option<Reserved>>,
    /// Whichever of the digest and the synced file comes second publishes the pack.
    state: Mutex<(Option<String>, Option<Temporary>)>,
}

/// Hands finished packs to the writers.
pub struct Output<'a> {
    pub store: &'a Store,
    pub writes: &'a Flow<'a, Arc<Job>>,
    pub memory: &'a dyn Memory,
    pub hashes: &'a HashStore<'a>,
    pub done: &'a Done,
}

impl Output<'_> {
    /// Queues the packs made from one batch for writing, then hashes them.
    pub fn send(
        &self,
        place: (usize, usize),
        parts: Vec<(Finished, Summary, PartHashes)>,
        mut reserved: Reserved,
    ) -> Res<()> {
        self.memory
            .shrink(&mut reserved, parts.iter().map(|p| p.0.bytes.len()).sum());
        let count = parts.len();
        if count == 0 {
            self.memory.release(reserved);
            return Ok(());
        }
        let mut reserved = Some(reserved);
        let mut jobs = Vec::with_capacity(count);
        for (i, (finished, summary, part_hashes)) in parts.into_iter().enumerate() {
            let last = i + 1 == count;
            let saved = self.hashes.save(part_hashes)?;
            jobs.push(Arc::new(Job {
                place: (place.0, place.1 * 1024 + i),
                finished,
                summary,
                hashes: Mutex::new(Some(saved)),
                reserved: Mutex::new(if last { reserved.take() } else { None }),
                state: Mutex::default(),
            }));
        }
        jobs.iter().for_each(|job| self.writes.push(job.clone()));
        for job in jobs {
            let digest = hex(&sha256(&job.finished.bytes));
            self.advance(&job, |s| s.0 = Some(digest))?;
        }
        Ok(())
    }

    fn advance(
        &self,
        job: &Job,
        step: impl FnOnce(&mut (Option<String>, Option<Temporary>)),
    ) -> Res<()> {
        let mut state = lock(&job.state);
        step(&mut state);
        if state.0.is_none() || state.1.is_none() {
            return Ok(());
        }
        let (Some(sha256), Some(file)) = std::mem::take(&mut *state) else {
            return Ok(());
        };
        let path = format!("packs/{sha256}.pack");
        self.store.publish(file, &job.finished.bytes, &path)?;
        let footer = FooterRef {
            bytes: job.finished.footer_len,
            crc32: job.finished.footer_crc,
        };
        let entry = PackEntry {
            path,
            bytes: job.finished.bytes.len() as u64,
            sha256,
            part: Some(PartEntry::new(0, &job.summary, footer)),
            routing: None,
            pairs: None,
        };
        let saved = lock(&job.hashes)
            .take()
            .ok_or("internal error: missing hashes")?;
        lock(self.done).push((job.place, entry, saved));
        if let Some(r) = lock(&job.reserved).take() {
            self.memory.release(r);
        }
        Ok(())
    }

    /// Writes queued packs until there are no more.
    pub fn write_all(&self) -> Res<()> {
        while let Some(job) = self.writes.pop() {
            let file = self.store.write(&job.finished.bytes)?;
            self.advance(&job, |s| s.1 = Some(file))?;
        }
        Ok(())
    }
}

enum WorkItem {
    Single(Batch),
    Group {
        place: (usize, usize),
        batches: Vec<Batch>,
        reserved: Reserved,
    },
}

struct ShardReader<'a> {
    group: usize,
    applied: Option<&'a [bool]>,
    collect_heads: bool,
    heads: Vec<Head>,
    target: usize,
    flow: &'a Flow<'a, WorkItem>,
    batch: Batch,
    /// Weight of finished messages in the batch, and of the message being read. It is
    /// the size of text and [`ROW`] for each row with other columns.
    size: usize,
    doc: usize,
    /// Text of the message being read.
    text: usize,
    /// Rows in the batch before the message being read.
    start: (usize, usize, usize),
    reserved: usize,
    max_doc: usize,
}

impl ShardReader<'_> {
    fn send(&mut self) {
        let next = Batch {
            place: (self.group, self.batch.place.1 + 1),
            ..Batch::default()
        };
        let full = std::mem::replace(&mut self.batch, next);
        (self.size, self.reserved, self.start) = (0, 0, (0, 0, 0));
        self.flow.push(WorkItem::Single(full));
    }
}

/// Sink for reading one shard inside a multi-shard group without splitting mid-shard.
struct GroupShardSink<'a> {
    applied: Option<&'a [bool]>,
    collect_heads: bool,
    heads: Vec<Head>,
    flow: &'a Flow<'a, WorkItem>,
    batch: Batch,
    group_reserved: &'a mut Reserved,
    reserved: &'a mut usize,
    size: &'a mut usize,
    doc: usize,
    text: usize,
    max_doc: usize,
}

impl Sink for GroupShardSink<'_> {
    fn wants(&mut self, doc: usize) -> bool {
        (self.doc, self.text) = (0, 0);
        self.applied.is_none_or(|a| a[doc])
    }

    fn head_row(&mut self, key: &ByteArray, rev: &ByteArray, seq: i64, upsert: bool) {
        if self.collect_heads {
            self.heads.push(Head {
                key: key.clone(),
                rev: rev.clone(),
                seq,
                upsert,
                content: [0; 8],
            });
        }
    }

    fn grow(&mut self, bytes: usize) -> Res<()> {
        self.text += bytes;
        if self.text > self.max_doc {
            return Err("a message has more text than an eighth of --memory-mb".into());
        }
        self.weigh(bytes)
    }

    fn weigh(&mut self, bytes: usize) -> Res<()> {
        self.doc += bytes;
        let large = if self.doc > LARGE { self.doc } else { 0 };
        let need = (*self.size + self.doc) * COST + large * LARGE_COST;
        if need > *self.reserved {
            let more = (need - *self.reserved).max(8 << 20);
            self.flow.reserve(self.group_reserved, more)?;
            *self.reserved += more;
        }
        Ok(())
    }

    fn batch(&mut self) -> &mut Batch {
        &mut self.batch
    }

    fn added(&mut self) -> Res<()> {
        *self.size += self.doc;
        Ok(())
    }
}

impl Sink for ShardReader<'_> {
    fn wants(&mut self, doc: usize) -> bool {
        (self.doc, self.text) = (0, 0);
        self.start = (
            self.batch.people.len(),
            self.batch.files.len(),
            self.batch.chunks.len(),
        );
        self.applied.is_none_or(|a| a[doc])
    }

    fn head_row(&mut self, key: &ByteArray, rev: &ByteArray, seq: i64, upsert: bool) {
        if self.collect_heads {
            self.heads.push(Head {
                key: key.clone(),
                rev: rev.clone(),
                seq,
                upsert,
                content: [0; 8],
            });
        }
    }

    fn grow(&mut self, bytes: usize) -> Res<()> {
        self.text += bytes;
        if self.text > self.max_doc {
            return Err("a message has more text than an eighth of --memory-mb".into());
        }
        self.weigh(bytes)
    }

    fn weigh(&mut self, bytes: usize) -> Res<()> {
        self.doc += bytes;
        // A large message starts its own part. Its rows so far move along.
        let full = self.size + self.doc > self.target + self.target / 2;
        if self.size > 0 && (full || self.doc > LARGE) {
            let next = Batch {
                people: self.batch.people.split_off(self.start.0),
                files: self.batch.files.split_off(self.start.1),
                chunks: self.batch.chunks.split_off(self.start.2),
                ..Batch::default()
            };
            self.send();
            (self.batch.people, self.batch.files, self.batch.chunks) =
                (next.people, next.files, next.chunks);
        }
        // A part cannot be cut within a message, however many words that has.
        let large = if self.doc > LARGE { self.doc } else { 0 };
        let need = (self.size + self.doc).max(self.target) * COST + large * LARGE_COST;
        if need > self.reserved {
            let more = (need - self.reserved).max(8 << 20);
            self.flow.reserve(&mut self.batch.reserved, more)?;
            self.reserved += more;
        }
        Ok(())
    }

    fn batch(&mut self) -> &mut Batch {
        &mut self.batch
    }

    fn added(&mut self) -> Res<()> {
        self.size += self.doc;
        if self.size >= self.target {
            self.send();
        }
        Ok(())
    }
}

/// Target part size for one shard, from its Parquet metadata.
fn shard_target(spec: &ShardSpec, dir: &Path, groups: usize, part_text: usize) -> Res<usize> {
    let split = SPLIT.div_ceil(groups.max(1));
    if split <= 1 {
        return Ok(part_text);
    }
    let rows = spec.head.rows + spec.participant.rows + spec.attachment.rows;
    let total = Table::open(&spec.chunk, dir)?.size("chunk_text")? + rows as usize * ROW;
    Ok((total / split + total / 48).clamp(MIN_PART_TEXT, part_text))
}

/// Deterministically groups consecutive small shards when an export has many shards,
/// reducing dictionary duplication, pack fsyncs, and query fan-out without depending on
/// `--threads` or `--memory-mb`.
fn plan_groups(shards: &[ShardSpec], dir: &Path, part_text: usize) -> Res<Vec<Vec<usize>>> {
    if shards.len() < MERGE_MIN_SHARDS {
        return Ok((0..shards.len()).map(|i| vec![i]).collect());
    }
    let mut weights = Vec::with_capacity(shards.len());
    let mut total_weight = 0usize;
    for spec in shards {
        let rows = spec.head.rows + spec.participant.rows + spec.attachment.rows;
        let w = Table::open(&spec.chunk, dir)?.size("chunk_text")? + rows as usize * ROW;
        weights.push(w);
        total_weight = total_weight.saturating_add(w);
    }
    let group_limit = (total_weight / 6 + (2 << 20)).clamp(20 << 20, part_text);
    let mut groups = Vec::new();
    let mut cur = Vec::new();
    let (mut cur_docs, mut cur_weight) = (0u64, 0usize);
    for (i, (spec, &w)) in shards.iter().zip(&weights).enumerate() {
        let docs = spec.head.rows;
        if !cur.is_empty()
            && (cur_docs + docs > crate::input::MAX_DOCS || cur_weight + w > group_limit)
        {
            groups.push(std::mem::take(&mut cur));
            cur_docs = 0;
            cur_weight = 0;
        }
        cur.push(i);
        cur_docs += docs;
        cur_weight += w;
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    Ok(groups)
}

fn text(v: &ByteArray) -> Res<&str> {
    Ok(std::str::from_utf8(v.data()).map_err(|_| "column chunk_text is not UTF-8")?)
}

/// Indexes one message. Returns the number of chunks used.
fn add_doc(
    b: &mut PartBuilder,
    doc: &DocIn,
    people: &[PersonIn],
    files: &[FileIn],
    chunks: &mut impl Iterator<Item = ByteArray>,
    card: &mut Vec<u8>,
) -> Res<()> {
    use crate::bits::{put_bytes, put_varint};
    let revision = Revision {
        seq: doc.seq,
        content: content(doc.rev.data(), doc.upsert, doc.hash.data()),
    };
    if !doc.upsert {
        b.add_key(doc.key.data(), doc.rev.data(), revision, None);
        return Ok(());
    }
    let option = |card: &mut Vec<u8>, v: Option<&ByteArray>| match v {
        Some(v) => {
            put_varint(card, v.len() as u64 + 1);
            card.extend_from_slice(v.data());
        }
        None => card.push(0),
    };
    card.clear();
    put_bytes(card, doc.key.data());
    put_bytes(card, doc.rev.data());
    put_bytes(card, doc.scope.data());
    option(card, doc.subject.as_ref());
    let from = people.iter().filter(|p| p.role == 0);
    put_varint(card, from.clone().count() as u64);
    for p in from {
        let shown = p.smtp.as_ref().or(p.name.as_ref());
        put_bytes(card, shown.map_or(&[], |v| v.data()));
    }
    put_varint(card, files.len() as u64);
    for f in files {
        put_bytes(card, f.key.data());
        option(card, f.name.as_ref());
    }
    let PartBuilder {
        text: analyzer,
        fields,
        ..
    } = b;
    let subject = doc
        .subject
        .as_ref()
        .map(text)
        .transpose()?
        .unwrap_or_default();
    analyzer.source(subject, &mut fields[SUBJECT]);
    let mut add = |field: usize, parts: usize| {
        match parts {
            0 => analyzer.empty_source(&mut fields[field]),
            1 => {
                let chunk = chunks.next().ok_or("chunks are missing")?;
                analyzer.source(text(&chunk)?, &mut fields[field]);
            }
            _ => {
                for _ in 0..parts {
                    let chunk = chunks.next().ok_or("chunks are missing")?;
                    analyzer.push(text(&chunk)?, &mut fields[field]);
                }
                analyzer.end(&mut fields[field]);
            }
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    add(BODY, doc.parts)?;
    files.iter().try_for_each(|f| add(CONTENT, f.parts))?;
    let first = b.states.len() as u32;
    for (a, f) in (first..).zip(files) {
        b.states.push(f.state);
        let name = f.name.as_ref().map(text).transpose()?;
        b.text.source(name.unwrap_or_default(), &mut b.fields[NAME]);
        let Some(name) = name else { continue };
        let name = folded(name);
        b.add_facet(FACET_BASENAME, name.as_bytes(), a);
        if let Some((stem, extension)) = name.rsplit_once('.') {
            if !stem.is_empty() {
                b.add_facet(FACET_EXTENSION, extension.as_bytes(), a);
            }
        }
    }
    let unit = b.docs();
    for p in people {
        if let Some(smtp) = &p.smtp {
            let smtp = smtp.data();
            let mut add = |facet: Vec<u8>| b.add_facet(facet[0], &facet[1..], unit);
            add(address_facet(p.role, smtp));
            let at = smtp.iter().rposition(|&c| c == b'@').map_or(0, |at| at + 1);
            add(domain_facet(p.role, &smtp[at..]));
        }
    }
    b.add_facet(FACET_SCOPE, doc.scope.data(), unit);
    b.add_doc(doc.sent, files.len() as u32, card);
    b.add_key(doc.key.data(), doc.rev.data(), revision, Some(unit));
    Ok(())
}

/// Turns batches (single shards or small-shard groups) into packs until there are no more.
fn work(flow: &Flow<WorkItem>, out: &Output, max_weight: usize) -> Res<()> {
    let mut b = PartBuilder::default();
    let mut card = vec![];
    while let Some(item) = flow.pop() {
        let (place, parts, reserved) = match item {
            WorkItem::Single(batch) => {
                let Batch {
                    place,
                    docs,
                    people,
                    files,
                    chunks,
                    reserved,
                } = batch;
                let (mut person, mut file) = (0, 0);
                let mut chunks = chunks.into_iter();
                let mut parts = vec![];
                b.clear();
                for doc in &docs {
                    let (p, f) = (person + doc.people, file + doc.files);
                    add_doc(
                        &mut b,
                        doc,
                        &people[person..p],
                        &files[file..f],
                        &mut chunks,
                        &mut card,
                    )?;
                    (person, file) = (p, f);
                    if b.weight() > max_weight && docs.len() > 1 {
                        parts.push(b.finish()?);
                        b.clear();
                    }
                }
                drop((docs, people, files, chunks));
                let huge = b.weight() > max_weight / 4 * 5;
                if !b.is_empty() {
                    parts.push(b.finish()?);
                }
                if huge {
                    b = PartBuilder::default();
                }
                (place, parts, reserved)
            }
            WorkItem::Group {
                place,
                batches,
                reserved,
            } => {
                struct Cursor {
                    docs: Vec<DocIn>,
                    people: Vec<PersonIn>,
                    files: Vec<FileIn>,
                    chunks: std::vec::IntoIter<ByteArray>,
                    doc: usize,
                    person: usize,
                    file: usize,
                }
                let total_docs: usize = batches.iter().map(|bt| bt.docs.len()).sum();
                let mut cursors: Vec<Cursor> = batches
                    .into_iter()
                    .filter(|bt| !bt.docs.is_empty())
                    .map(|bt| Cursor {
                        docs: bt.docs,
                        people: bt.people,
                        files: bt.files,
                        chunks: bt.chunks.into_iter(),
                        doc: 0,
                        person: 0,
                        file: 0,
                    })
                    .collect();
                let mut parts = vec![];
                b.clear();
                while !cursors.is_empty() {
                    let mut best = 0usize;
                    for i in 1..cursors.len() {
                        let a = &cursors[i].docs[cursors[i].doc];
                        let cur = &cursors[best].docs[cursors[best].doc];
                        let a_key = (a.sent.is_none(), Reverse(a.sent), a.key.data());
                        let c_key = (cur.sent.is_none(), Reverse(cur.sent), cur.key.data());
                        if a_key < c_key {
                            best = i;
                        }
                    }
                    let c = &mut cursors[best];
                    let doc = &c.docs[c.doc];
                    let (p, f) = (c.person + doc.people, c.file + doc.files);
                    add_doc(
                        &mut b,
                        doc,
                        &c.people[c.person..p],
                        &c.files[c.file..f],
                        &mut c.chunks,
                        &mut card,
                    )?;
                    (c.person, c.file, c.doc) = (p, f, c.doc + 1);
                    if c.doc == c.docs.len() {
                        cursors.swap_remove(best);
                    }
                    if b.weight() > max_weight && total_docs > 1 {
                        parts.push(b.finish()?);
                        b.clear();
                    }
                }
                let huge = b.weight() > max_weight / 4 * 5;
                if !b.is_empty() {
                    parts.push(b.finish()?);
                }
                if huge {
                    b = PartBuilder::default();
                }
                (place, parts, reserved)
            }
        };
        out.send(place, parts, reserved)?;
    }
    Ok(())
}

// The whole build --------------------------------------------------------------

/// Threads that write and sync. They mostly sleep in fsync so more lets the filesystem
/// batch journal commits without adding CPU contention.
pub const WRITERS: usize = 8;

/// Sorted rows of the shards, in memory or in scratch files.
struct Runs<'a> {
    store: &'a Store,
    limit: usize,
    held: Mutex<(usize, Vec<Run>)>,
}

enum Run {
    Memory(std::io::Cursor<Vec<u8>>),
    Disk(BufReader<File>),
}

impl Read for Run {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Run::Memory(r) => r.read(buf),
            Run::Disk(r) => r.read(buf),
        }
    }
}

impl Runs<'_> {
    fn add(&self, rows: Vec<u8>) -> Res<()> {
        let spill = {
            let mut held = lock(&self.held);
            held.0 += rows.len();
            held.0 > self.limit
        };
        let run = if spill {
            let mut file = self.store.scratch()?;
            file.write_all(&rows)?;
            file.rewind()?;
            lock(&self.held).0 -= rows.len();
            Run::Disk(BufReader::with_capacity(16 << 10, file))
        } else {
            Run::Memory(std::io::Cursor::new(rows))
        };
        lock(&self.held).1.push(run);
        Ok(())
    }

    /// The work digest of all rows. Fails when a key repeats.
    fn digest(&self) -> Res<String> {
        let mut runs = std::mem::take(&mut lock(&self.held).1);
        let mut heap = BinaryHeap::new();
        for (i, run) in runs.iter_mut().enumerate() {
            heap.extend(next_row(run)?.map(|row| Reverse((row, i))));
        }
        let mut hash = Hasher::default();
        let (mut last, mut line) = (None, vec![]);
        while let Some(Reverse((row, i))) = heap.pop() {
            let (key, rev, seq, upsert) = row;
            if last.as_ref() == Some(&key) {
                return Err("a message key appears twice in the export".into());
            }
            line.clear();
            line.extend_from_slice(&key);
            line.push(0);
            line.extend_from_slice(&rev);
            let op = if upsert { "UPSERT" } else { "DELETE" };
            writeln!(line, "\0{seq}\0{op}")?;
            hash.update(&line);
            last = Some(key);
            heap.extend(next_row(&mut runs[i])?.map(|row| Reverse((row, i))));
        }
        Ok(hex(&hash.finish()))
    }
}

type Row = (Vec<u8>, Vec<u8>, i64, bool);

fn next_row(run: &mut Run) -> Res<Option<Row>> {
    let mut head = [0; 17];
    if run.read(&mut head[..1])? == 0 {
        return Ok(None);
    }
    run.read_exact(&mut head[1..])?;
    let n = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("4 bytes")) as usize;
    let (mut key, mut rev) = (vec![0; n(0)], vec![0; n(4)]);
    run.read_exact(&mut key)?;
    run.read_exact(&mut rev)?;
    let seq = i64::from_le_bytes(head[8..16].try_into()?);
    Ok(Some((key, rev, seq, head[16] == 1)))
}

impl Options {
    /// Threads that encode parts.
    pub fn workers(&self) -> usize {
        self.threads.min(self.memory / self.scaled(WORKER)).max(1)
    }

    /// A limit that is right for parts of [`PART_TEXT`], for the parts of this build.
    fn scaled(&self, limit: usize) -> usize {
        (limit as u128 * self.part_text as u128 / PART_TEXT as u128) as usize
    }
}

pub fn build(opt: &Options, input: &Path, root: &Path) -> Res<Outcome> {
    let export = Export::load(input)?;
    let parent = match &export.parent {
        Some(digest) => Some(Manifest::load(root, digest)?),
        None => None,
    };
    if let Some(p) = &parent {
        if export.watermark < p.source_watermark || export.policy_epoch < p.policy_epoch {
            return Err("the delta is older than its parent".into());
        }
        if p.attachment_words != opt.attachment_words {
            return Err("--attachment-words differs from the parent index".into());
        }
    }
    let store = Store::open(root)?;
    let runs = Runs {
        store: &store,
        limit: opt.memory / 16,
        held: Mutex::default(),
    };
    let mut changes = Changes::default();
    changes.counts.add_states(&[0; 5], 1);
    if let Some(parent) = &parent {
        changes = compare(opt, &export, input, parent, root, &runs)?;
    }
    let (applied, dead) = (&changes.applied, std::mem::take(&mut changes.dead));

    let limit = Intake {
        bcc: opt.include_bcc,
        words: opt.attachment_words,
        ..Default::default()
    };
    let fault = Fault::default();
    let timings = Timings::new();
    let groups = plan_groups(&export.shards, input, opt.part_text)?;
    let readers = (opt.threads / 2)
        .clamp(1, opt.memory.div_ceil(384 << 20))
        .min(groups.len())
        .max(1);
    let verifiers = 2.min(opt.threads).max(1);
    let prefetch_threads = usize::from(groups.len() < 4 && opt.threads > 1);
    // Avoid oversubscribing CPU cores: readers and verifiers turn into workers once done,
    // while total concurrent PartBuilders stays within `opt.workers()` for the memory budget.
    let max_workers = opt.workers();
    let io_threads = readers + verifiers + readers * prefetch_threads;
    let base_workers = max_workers
        .min(opt.threads.saturating_sub(io_threads))
        .max(1);
    let extra_worker_slots = AtomicUsize::new(max_workers.saturating_sub(base_workers));
    let total_write_producers = base_workers + readers + verifiers;
    let flow = Flow::new(opt.memory, readers, &fault);
    let writes = Flow::new(0, total_write_producers, &fault);
    let hash_store = HashStore::new(&store, (opt.memory / 32).max(4 << 20));
    let done = Done::default();
    let out = Output {
        store: &store,
        writes: &writes,
        memory: &flow,
        hashes: &hash_store,
        done: &done,
    };
    let next = AtomicUsize::new(0);
    let readers_left = AtomicUsize::new(readers);
    let digest = Mutex::new(String::new());
    // Hashing keeps pace with reading. A chunk file takes longest, so it goes first.
    let next_file = AtomicUsize::new(0);
    let mut files: Vec<&FileSpec> = vec![];
    for group in export.shards.chunks(readers) {
        files.extend(group.iter().map(|s| &s.chunk));
        files.extend(
            group
                .iter()
                .flat_map(|s| [&s.head, &s.participant, &s.attachment]),
        );
    }
    let bootstrap = parent.is_none();
    #[allow(deprecated)] // fetch_update remains supported by the crate's local toolchain.
    let claim_worker = || {
        extra_worker_slots
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    };
    std::thread::scope(|s| {
        let read = || {
            fault.guard(|| {
                while !fault.is_set() {
                    let gidx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(group) = groups.get(gidx) else {
                        break;
                    };
                    if group.len() == 1 {
                        let shard = group[0];
                        let spec = &export.shards[shard];
                        let target = shard_target(spec, input, groups.len(), opt.part_text)?;
                        let mut sink = ShardReader {
                            group: gidx,
                            applied: applied.get(shard).map(|a| &a[..]),
                            collect_heads: bootstrap,
                            heads: if bootstrap {
                                Vec::with_capacity(spec.head.rows as usize)
                            } else {
                                vec![]
                            },
                            target,
                            flow: &flow,
                            batch: Batch {
                                place: (gidx, 0),
                                ..Batch::default()
                            },
                            size: 0,
                            doc: 0,
                            text: 0,
                            start: (0, 0, 0),
                            reserved: 0,
                            max_doc: opt.memory / 8,
                        };
                        read_shard(spec, input, &mut sink, prefetch_threads, &limit)?;
                        if !sink.batch.docs.is_empty() {
                            sink.send();
                        }
                        if bootstrap {
                            runs.add(sorted_rows(&sink.heads))?;
                        }
                    } else {
                        let mut group_reserved = Reserved::default();
                        let mut reserved = 0usize;
                        let mut size = 0usize;
                        let mut batches = Vec::with_capacity(group.len());
                        for &shard in group {
                            let spec = &export.shards[shard];
                            let mut sink = GroupShardSink {
                                applied: applied.get(shard).map(|a| &a[..]),
                                collect_heads: bootstrap,
                                heads: if bootstrap {
                                    Vec::with_capacity(spec.head.rows as usize)
                                } else {
                                    vec![]
                                },
                                flow: &flow,
                                batch: Batch::default(),
                                group_reserved: &mut group_reserved,
                                reserved: &mut reserved,
                                size: &mut size,
                                doc: 0,
                                text: 0,
                                max_doc: opt.memory / 8,
                            };
                            read_shard(spec, input, &mut sink, 0, &limit)?;
                            if bootstrap {
                                runs.add(sorted_rows(&sink.heads))?;
                            }
                            if !sink.batch.docs.is_empty() {
                                batches.push(sink.batch);
                            }
                        }
                        if !batches.is_empty() {
                            flow.push(WorkItem::Group {
                                place: (gidx, 0),
                                batches,
                                reserved: group_reserved,
                            });
                        } else {
                            flow.release(group_reserved);
                        }
                    }
                }
                Ok(())
            });
            timings.mark("read");
            flow.producer_done();
            if bootstrap && readers_left.fetch_sub(1, Ordering::AcqRel) == 1 && !fault.is_set() {
                fault.guard(|| {
                    *lock(&digest) = runs.digest()?;
                    Ok(())
                });
                timings.mark("digest");
            }
            if !fault.is_set() && claim_worker() {
                fault.guard(|| work(&flow, &out, opt.scaled(MAX_WEIGHT)));
                timings.mark("work");
            }
            writes.producer_done();
        };
        for _ in 0..readers {
            s.spawn(read);
        }
        for _ in 0..verifiers {
            s.spawn(|| {
                fault.guard(|| {
                    while let Some(f) = files.get(next_file.fetch_add(1, Ordering::Relaxed)) {
                        f.verify(&f.locate(input)?, || fault.is_set())?;
                    }
                    Ok(())
                });
                timings.mark("verify");
                if !fault.is_set() && claim_worker() {
                    fault.guard(|| work(&flow, &out, opt.scaled(MAX_WEIGHT)));
                    timings.mark("work");
                }
                writes.producer_done();
            });
        }
        if !bootstrap {
            s.spawn(|| {
                fault.guard(|| {
                    *lock(&digest) = runs.digest()?;
                    Ok(())
                });
            });
        }
        for _ in 0..base_workers {
            s.spawn(|| {
                fault.guard(|| work(&flow, &out, opt.scaled(MAX_WEIGHT)));
                timings.mark("work");
                writes.producer_done();
            });
        }
        for _ in 0..WRITERS {
            s.spawn(|| {
                fault.guard(|| out.write_all());
                timings.mark("write");
            });
        }
    });
    timings.mark("scope");
    fault.result()?;
    let mut parts = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    if let (Some(parent), true) = (&export.parent, parts.is_empty()) {
        return Ok(Outcome {
            built: false,
            manifest: parent.clone(),
            attachments_cut: limit.words.map(|_| limit.cut.into_inner()),
        });
    }
    parts.sort_unstable_by_key(|p| p.0);
    let mut counts = changes.counts;
    let mut packs: Vec<PackEntry> = vec![];
    let mut routings: Vec<PackEntry> = vec![];
    if let Some(parent) = parent {
        for p in parent.packs {
            if p.part.is_some() {
                packs.push(p);
            } else if p.routing.is_some() {
                routings.push(p);
            }
        }
    }
    let mut segment = packs
        .iter()
        .filter_map(|p| Some(p.part.as_ref()?.segment + 1))
        .max()
        .unwrap_or(0);
    let mut shard = None;
    let mut new_indices = Vec::with_capacity(parts.len());
    let mut new_hashes = Vec::with_capacity(parts.len());
    for ((s, _), mut entry, saved) in parts {
        if shard.is_some_and(|last| last != s) {
            segment += 1;
        }
        shard = Some(s);
        if let Some(part) = &mut entry.part {
            part.segment = segment;
            counts.live_messages += part.messages;
            counts.tombstones += part.tombstones;
            counts.add_states(&part.states, 1);
        }
        new_indices.push(packs.len());
        packs.push(entry);
        new_hashes.push(saved);
    }
    packs.extend(routings);
    let manifest = Manifest {
        version: 1,
        run: export.run,
        parent: export.parent,
        policy_epoch: export.policy_epoch,
        source_watermark: export.watermark,
        analyzer: AnalyzerId::current(),
        attachment_words: opt.attachment_words,
        work_digest: digest.into_inner().unwrap_or_else(PoisonError::into_inner),
        counts,
        packs,
    };
    let manifest = publish_with_routing(
        &store,
        manifest,
        &dead,
        &hash_store,
        &new_indices,
        &new_hashes,
        opt.threads,
    )?;
    timings.mark("publish");
    timings.report();
    Ok(Outcome {
        built: true,
        manifest,
        attachments_cut: limit.words.map(|_| limit.cut.into_inner()),
    })
}

/// Builds and publishes `mailrt02` routing packs in groups of up to `ROUTING_GROUP` parts.
/// Skips single-part groups so tiny deltas avoid an extra pack fsync.
pub fn write_routing_packs(
    store: &Store,
    hash_store: &HashStore,
    indices: &[usize],
    saved: &[SavedHashes],
    threads: usize,
) -> Res<Vec<PackEntry>> {
    if indices.len() <= 1 {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (idx_chunk, hash_chunk) in indices
        .chunks(ROUTING_GROUP)
        .zip(saved.chunks(ROUTING_GROUP))
    {
        // Groups probe different buckets, so their false positives are independent.
        let finished = hash_store.build_group(hash_chunk, idx_chunk[0] as u64, threads)?;
        let (digest, tmp) = std::thread::scope(|s| -> Res<(String, Temporary)> {
            let bytes = &finished.bytes;
            let h = s.spawn(|| hex(&sha256(bytes)));
            let tmp = store.write(bytes)?;
            let digest = h.join().map_err(|_| "internal error")?;
            Ok((digest, tmp))
        })?;
        let path = format!("packs/{digest}.pack");
        store.publish(tmp, &finished.bytes, &path)?;
        out.push(PackEntry {
            path,
            bytes: finished.bytes.len() as u64,
            sha256: digest,
            part: None,
            routing: Some(RoutingEntry {
                parts: idx_chunk.iter().map(|&i| Some(i)).collect(),
                footer: FooterRef {
                    bytes: finished.footer_len,
                    crc32: finished.footer_crc,
                },
            }),
            pairs: None,
        });
    }
    Ok(out)
}

/// Overlaps writing new routing packs with writing the state pack, then commits the manifest.
pub fn publish_with_routing(
    store: &Store,
    mut manifest: Manifest,
    dead: &[Vec<u32>],
    hash_store: &HashStore,
    new_indices: &[usize],
    new_hashes: &[SavedHashes],
    threads: usize,
) -> Res<String> {
    let state = state_pack(&mut manifest.packs, dead);
    let (new_routings, state_entry) =
        std::thread::scope(|s| -> Res<(Vec<PackEntry>, PackEntry)> {
            let rt_handle = s
                .spawn(|| write_routing_packs(store, hash_store, new_indices, new_hashes, threads));
            let digest = hex(&sha256(&state));
            let path = format!("packs/{digest}.pack");
            store.publish(store.write(&state)?, &state, &path)?;
            let state_entry = PackEntry {
                path,
                bytes: state.len() as u64,
                sha256: digest,
                part: None,
                routing: None,
                pairs: None,
            };
            let new_routings = rt_handle.join().map_err(|_| "internal error")??;
            Ok((new_routings, state_entry))
        })?;
    manifest.packs.extend(new_routings);
    let mut segments: Vec<u64> = manifest.parts().map(|p| p.1.segment).collect();
    segments.sort_unstable();
    segments.dedup();
    manifest.counts.segments = segments.len() as u64;
    manifest.packs.push(state_entry);
    store.commit(&manifest)
}

/// Decides for every row of a delta whether it applies.
fn compare(
    opt: &Options,
    export: &Export,
    input: &Path,
    parent: &Manifest,
    root: &Path,
    runs: &Runs,
) -> Res<Changes> {
    let rows = |s: &ShardSpec| vec![true; s.head.rows as usize];
    let mut counts = parent.counts.clone();
    counts.segments = 0;
    let changes = Mutex::new(Changes {
        applied: export.shards.iter().map(rows).collect(),
        dead: vec![vec![]; parent.part_count()],
        counts,
    });
    let group = (opt.memory / (256 << 20)).clamp(1, 8);
    let numbers: Vec<usize> = (0..export.shards.len()).collect();
    for numbers in numbers.chunks(group) {
        let heads = Mutex::new(vec![]);
        parallel(opt.threads, numbers.len(), |i| {
            let shard = numbers[i];
            let rows = read_heads(&export.shards[shard], input, true)?;
            runs.add(sorted_rows(&rows))?;
            lock(&heads).push((shard, rows));
            Ok(())
        })?;
        let heads = heads.into_inner().unwrap_or_else(PoisonError::into_inner);
        resolve(&heads, parent, root, opt.threads, &changes)?;
    }
    let mut changes = changes.into_inner().unwrap_or_else(PoisonError::into_inner);
    parallel_dead(&mut changes.dead, parent, root)?;
    Ok(changes)
}

/// Adds what the parent already suppressed and sorts.
fn parallel_dead(dead: &mut [Vec<u32>], parent: &Manifest, root: &Path) -> Res<()> {
    for (i, dead) in dead.iter_mut().enumerate() {
        dead.extend(parent.dead(root, i, &Reads::default())?);
        dead.sort_unstable();
    }
    Ok(())
}
