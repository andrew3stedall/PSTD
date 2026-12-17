//! Builds a generation from an export.
use crate::{
    flow::{lock, parallel, Fault, Flow, Memory, Reserved},
    input::{is_upsert, read_shard, Export, FileSpec, ShardSpec, Sink, Table},
    pack::Finished,
    part::*,
    read::Reads,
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
};

/// Text in one part. Small shards are split further, so that all threads help.
const PART_TEXT: usize = 32 << 20;
const MIN_PART_TEXT: usize = 4 << 20;
/// Parts a shard is split into when that makes none smaller than the minimum.
const SPLIT: usize = 12;
/// A part ends early when its words need more memory than usual.
const MAX_WEIGHT: usize = 96 << 20;
/// Memory set aside per byte of text while a part is built.
const COST: usize = 4;
/// Weight of a message, participant or attachment apart from its text. Rows with their
/// strings and postings take about [`COST`] times as much memory.
pub const ROW: usize = 80;
/// Messages above this size reserve more, for the case that they repeat no word.
const LARGE: usize = 4 << 20;
const LARGE_COST: usize = 8;
/// Budget per worker. Each keeps the buffers of its largest part.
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
    parallel(threads, parent.packs.len() - 1, |index| {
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

/// Parts of a build or compaction with their place in the order.
pub type Done = Mutex<Vec<((usize, usize), PackEntry)>>;

/// A pack on its way to the disk. Hashing and writing overlap.
pub struct Job {
    place: (usize, usize),
    finished: Finished,
    summary: Summary,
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
    pub done: &'a Done,
}

impl Output<'_> {
    /// Queues the packs made from one batch for writing, then hashes them.
    pub fn send(
        &self,
        place: (usize, usize),
        parts: Vec<(Finished, Summary)>,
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
        let jobs = parts
            .into_iter()
            .enumerate()
            .map(|(i, (finished, summary))| {
                let last = i + 1 == count;
                Arc::new(Job {
                    place: (place.0, place.1 * 1024 + i),
                    finished,
                    summary,
                    reserved: Mutex::new(if last { reserved.take() } else { None }),
                    state: Mutex::default(),
                })
            });
        let jobs: Vec<Arc<Job>> = jobs.collect();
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
        };
        lock(self.done).push((job.place, entry));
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

struct ShardReader<'a> {
    shard: usize,
    applied: Option<&'a [bool]>,
    collect_heads: bool,
    heads: Vec<Head>,
    target: usize,
    flow: &'a Flow<'a, Batch>,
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
            place: (self.shard, self.batch.place.1 + 1),
            ..Batch::default()
        };
        let full = std::mem::replace(&mut self.batch, next);
        (self.size, self.reserved, self.start) = (0, 0, (0, 0, 0));
        self.flow.push(full);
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

/// Share of a shard in one part, by the sizes in its Parquet files.
/// Only splits a shard into sub-parts when there are fewer shards than `SPLIT`, so
/// multi-shard exports avoid multiplying parts and dictionaries.
fn part_size(spec: &ShardSpec, dir: &Path, shards: usize) -> Res<usize> {
    let split = SPLIT.div_ceil(shards.max(1));
    if split <= 1 {
        return Ok(PART_TEXT);
    }
    let rows = spec.head.rows + spec.participant.rows + spec.attachment.rows;
    let size = Table::open(&spec.chunk, dir)?.size("chunk_text")? + rows as usize * ROW;
    Ok((size / split).clamp(MIN_PART_TEXT, PART_TEXT))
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
        for _ in 0..parts {
            let chunk = chunks.next().ok_or("chunks are missing")?;
            analyzer.push(text(&chunk)?, &mut fields[field]);
        }
        analyzer.end(&mut fields[field]);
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
            b.add_facet(FACET_ROLE + p.role, smtp, unit);
            let at = smtp.iter().rposition(|&c| c == b'@').map_or(0, |at| at + 1);
            b.add_facet(FACET_DOMAIN + p.role, &smtp[at..], unit);
        }
    }
    b.add_facet(FACET_SCOPE, doc.scope.data(), unit);
    b.add_doc(doc.sent, files.len() as u32, card);
    b.add_key(doc.key.data(), doc.rev.data(), revision, Some(unit));
    Ok(())
}

/// Turns batches into packs until there are no more.
fn work(flow: &Flow<Batch>, out: &Output) -> Res<()> {
    let mut b = PartBuilder::default();
    let mut card = vec![];
    while let Some(batch) = flow.pop() {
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
            if b.weight() > MAX_WEIGHT && docs.len() > 1 {
                parts.push(b.finish()?);
                b.clear();
            }
        }
        drop((docs, people, files, chunks));
        // Keep the usual buffers, but not those of a huge message.
        let huge = b.weight() > MAX_WEIGHT / 4 * 5;
        if !b.is_empty() {
            parts.push(b.finish()?);
        }
        if huge {
            b = PartBuilder::default();
        }
        out.send(place, parts, reserved)?;
    }
    Ok(())
}

// The whole build --------------------------------------------------------------

/// Threads that write and sync. They mostly wait for the disk.
pub const WRITERS: usize = 4;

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
        self.threads.min(self.memory / WORKER).max(1)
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

    let fault = Fault::default();
    let shards = export.shards.len();
    let readers = (opt.threads / 4)
        .clamp(1, opt.memory.div_ceil(512 << 20))
        .min(shards)
        .max(1);
    let workers = opt.workers();
    let flow = Flow::new(opt.memory, readers, &fault);
    let writes = Flow::new(0, workers, &fault);
    let done = Done::default();
    let out = Output {
        store: &store,
        writes: &writes,
        memory: &flow,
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
    std::thread::scope(|s| {
        let read = || {
            fault.guard(|| {
                while !fault.is_set() {
                    let shard = next.fetch_add(1, Ordering::Relaxed);
                    let Some(spec) = export.shards.get(shard) else {
                        break;
                    };
                    let target = part_size(spec, input, shards)?;
                    let mut sink = ShardReader {
                        shard,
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
                            place: (shard, 0),
                            ..Batch::default()
                        },
                        size: 0,
                        doc: 0,
                        text: 0,
                        start: (0, 0, 0),
                        reserved: 0,
                        max_doc: opt.memory / 8,
                    };
                    read_shard(spec, input, &mut sink)?;
                    if !sink.batch.docs.is_empty() {
                        sink.send();
                    }
                    if bootstrap {
                        runs.add(sorted_rows(&sink.heads))?;
                    }
                }
                Ok(())
            });
            flow.producer_done();
            if bootstrap && readers_left.fetch_sub(1, Ordering::AcqRel) == 1 && !fault.is_set() {
                fault.guard(|| {
                    *lock(&digest) = runs.digest()?;
                    Ok(())
                });
            }
        };
        for _ in 0..readers {
            s.spawn(read);
        }
        for _ in 0..=readers {
            s.spawn(|| {
                fault.guard(|| {
                    while let Some(f) = files.get(next_file.fetch_add(1, Ordering::Relaxed)) {
                        f.verify(&f.locate(input)?, || fault.is_set())?;
                    }
                    Ok(())
                });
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
        for _ in 0..workers {
            s.spawn(|| {
                fault.guard(|| work(&flow, &out));
                writes.producer_done();
            });
        }
        for _ in 0..WRITERS {
            s.spawn(|| fault.guard(|| out.write_all()));
        }
    });
    fault.result()?;
    let mut parts = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    if let (Some(parent), true) = (&export.parent, parts.is_empty()) {
        return Ok(Outcome {
            built: false,
            manifest: parent.clone(),
        });
    }
    parts.sort_unstable_by_key(|p| p.0);
    let mut counts = changes.counts;
    let mut packs: Vec<PackEntry> = vec![];
    if let Some(parent) = parent {
        packs.extend(parent.packs.into_iter().filter(|p| p.part.is_some()));
    }
    let mut segment = packs
        .iter()
        .filter_map(|p| Some(p.part.as_ref()?.segment + 1))
        .max()
        .unwrap_or(0);
    let mut shard = None;
    for ((s, _), mut entry) in parts {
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
        packs.push(entry);
    }
    let manifest = Manifest {
        version: 1,
        run: export.run,
        parent: export.parent,
        policy_epoch: export.policy_epoch,
        source_watermark: export.watermark,
        analyzer: AnalyzerId::current(),
        work_digest: digest.into_inner().unwrap_or_else(PoisonError::into_inner),
        counts,
        packs,
    };
    Ok(Outcome {
        built: true,
        manifest: publish(&store, manifest, &dead)?,
    })
}

/// Adds the state pack, sets the number of segments and commits.
pub fn publish(store: &Store, mut manifest: Manifest, dead: &[Vec<u32>]) -> Res<String> {
    let state = state_pack(&mut manifest.packs, dead);
    let digest = hex(&sha256(&state));
    let path = format!("packs/{digest}.pack");
    store.publish(store.write(&state)?, &state, &path)?;
    let mut segments: Vec<u64> = manifest.parts().map(|p| p.1.segment).collect();
    segments.sort_unstable();
    segments.dedup();
    manifest.counts.segments = segments.len() as u64;
    manifest.packs.push(PackEntry {
        path,
        bytes: state.len() as u64,
        sha256: digest,
        part: None,
    });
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
        dead: vec![vec![]; parent.packs.len() - 1],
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
