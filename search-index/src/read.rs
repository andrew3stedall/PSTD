//! Reads packs in verified pages and decodes their structures on demand.
use crate::{
    bits::{unzigzag, BitReader, Decoder, Fields},
    pack::*,
    part::*,
    text::hash_key,
    Res,
};
use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    fs::File,
    ops::Range,
    os::unix::fs::FileExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex, OnceLock,
    },
};

/// Bounded, thread-safe cache of CRC-verified 4 KiB pack pages.
/// Never preloads whole packs: pages enter only after an explicit read passes CRC-32.
pub struct PageCache {
    shards: Box<[Mutex<CacheShard>; 256]>,
}

const CACHE_SHARD_CAP: usize = 32; // 256 * 32 * 4 KiB = 32 MiB max

#[derive(Default)]
struct CacheShard {
    map: HashMap<(u64, u32), Arc<[u8]>>,
    order: VecDeque<(u64, u32)>,
}

impl Default for PageCache {
    fn default() -> Self {
        Self {
            shards: Box::new(std::array::from_fn(|_| Mutex::new(CacheShard::default()))),
        }
    }
}

impl PageCache {
    #[inline]
    fn shard(&self, pack_id: u64, page: u32) -> &Mutex<CacheShard> {
        let h = pack_id
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(u64::from(page).wrapping_mul(0xd1b5_4a32_d192_ed03));
        &self.shards[((h >> 56) as usize) & 255]
    }

    pub fn get(&self, pack_id: u64, page: u32) -> Option<Arc<[u8]>> {
        let guard = self
            .shard(pack_id, page)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.map.get(&(pack_id, page)).cloned()
    }

    /// Copies a cached page directly into `dst` without cloning/dropping `Arc`.
    pub fn copy_into(&self, pack_id: u64, page: u32, dst: &mut [u8]) -> Res<bool> {
        let guard = self
            .shard(pack_id, page)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(hit) = guard.map.get(&(pack_id, page)) else {
            return Ok(false);
        };
        if hit.len() != dst.len() {
            return Err(damaged());
        }
        dst.copy_from_slice(hit);
        Ok(true)
    }

    pub fn insert(&self, pack_id: u64, page: u32, data: Arc<[u8]>) {
        let mut s = self
            .shard(pack_id, page)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (pack_id, page);
        if s.map.contains_key(&key) {
            return;
        }
        if s.map.len() >= CACHE_SHARD_CAP {
            if let Some(old) = s.order.pop_front() {
                s.map.remove(&old);
            }
        }
        s.map.insert(key, data);
        s.order.push_back(key);
    }
}

/// What the manifest says about a pack.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PackRef {
    pub bytes: u64,
    pub footer_len: u32,
    pub footer_crc: u32,
}

/// Tells threads that nobody needs their work any more.
#[derive(Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn set(&self) {
        self.0.store(true, Relaxed);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Relaxed)
    }
}

thread_local! {
    static STORAGE_READS: Cell<u64> = const { Cell::new(0) };
}

/// Reads of the current thread that the page cache could not answer.
pub fn storage_reads() -> u64 {
    STORAGE_READS.get()
}

pub fn count_storage_read() {
    STORAGE_READS.set(STORAGE_READS.get() + 1);
}

/// Opens a pack for reads all over it.
///
/// Each read asks for all it needs, so what the kernel reads beyond that is a guess. On hosts
/// with a large read-ahead (4 MiB on Snowpark Container Services) such guesses made up most
/// of the bytes read, and pushed useful pages out of the page cache.
pub fn open_pack(path: &Path) -> Res<File> {
    let file = File::open(path).map_err(|e| format!("cannot open a pack: {e}"))?;
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        use std::{ffi::c_int, os::fd::AsRawFd};
        extern "C" {
            fn posix_fadvise(fd: c_int, offset: i64, len: i64, advice: c_int) -> c_int;
        }
        const POSIX_FADV_RANDOM: c_int = 1;
        // SAFETY: the C library declares this function so, and it takes no pointers. A
        // failure only means that the kernel goes on guessing.
        unsafe { posix_fadvise(file.as_raw_fd(), 0, 0, POSIX_FADV_RANDOM) };
    }
    Ok(file)
}

/// Fills `buf` from offset `at`.
pub fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<()> {
    if read_cached(file, buf, at) {
        return Ok(());
    }
    count_storage_read();
    file.read_exact_at(buf, at)
}

/// Fills `buf` if that needs no wait for storage. File systems that cannot tell say no.
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
fn read_cached(file: &File, buf: &mut [u8], at: u64) -> bool {
    use std::{
        ffi::c_int,
        io::IoSliceMut,
        os::fd::{AsRawFd, RawFd},
    };
    extern "C" {
        fn preadv2(
            fd: RawFd,
            iov: *const IoSliceMut<'_>,
            count: c_int,
            offset: i64,
            flags: c_int,
        ) -> isize;
    }
    const RWF_NOWAIT: c_int = 8;
    let (len, Ok(at)) = (buf.len(), i64::try_from(at)) else {
        return false;
    };
    let iov = IoSliceMut::new(buf);
    // SAFETY: the C library declares this function so. `IoSliceMut` has the layout of
    // `iovec`, and the one passed covers a buffer that is borrowed for the whole call.
    let got = unsafe { preadv2(file.as_raw_fd(), &iov, 1, at, RWF_NOWAIT) };
    got == len as isize
}

#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
fn read_cached(_: &File, _: &mut [u8], _: u64) -> bool {
    false
}

/// Range reads needed by one query. Structures that other queries already loaded count
/// as well, so the numbers do not depend on timing.
#[derive(Default)]
pub struct Reads {
    pub count: Cell<u64>,
    pub bytes: Cell<u64>,
    /// Shared structures of the current part that were counted.
    seen: Cell<u32>,
    /// The pack whose checksum pages in `tables` were counted.
    table_pack: Cell<u64>,
    tables: Cell<u64>,
    stop: Option<Stop>,
}

impl Reads {
    pub fn add(&self, count: u64, bytes: u64) {
        self.count.set(self.count.get() + count);
        self.bytes.set(self.bytes.get() + bytes);
    }

    /// Counts reads whose results nobody needs after `stop`.
    pub fn until(stop: &Stop) -> Self {
        Self {
            stop: Some(stop.clone()),
            ..Self::default()
        }
    }

    /// Fails once the results are not needed any more.
    pub fn check(&self) -> Res<()> {
        match &self.stop {
            Some(stop) if stop.is_set() => Err("stopped".into()),
            _ => Ok(()),
        }
    }

    /// Adds the reads of the next part, as if they had been counted here.
    pub fn absorb_part(&self, next: &Reads) {
        self.absorb(next);
        self.seen.set(next.seen.get());
    }

    /// Adds other reads that came next.
    pub fn absorb(&self, next: &Reads) {
        self.add(next.count.get(), next.bytes.get());
        if next.table_pack.get() != 0 {
            self.table_pack.set(next.table_pack.get());
            self.tables.set(next.tables.get());
        }
    }

    /// Starts work on a part.
    pub fn enter(&self, part: &Part) {
        self.seen.set(0);
        self.add(part.cost.0, part.cost.1);
    }

    /// Counts page `t` of the checksum table of a pack once for each pack in a row.
    pub(crate) fn table_page(&self, pack: u64, t: usize, bytes: u64) {
        if self.table_pack.get() != pack {
            self.table_pack.set(pack);
            self.tables.set(0);
        }
        let seen = self.tables.get();
        if t >= 64 || seen >> t & 1 == 0 {
            self.tables
                .set(seen | 1u64.checked_shl(t as u32).unwrap_or(0));
            self.add(1, bytes);
        }
    }
}

enum SpanBuf {
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

/// A verified byte range.
pub struct Span {
    buf: SpanBuf,
    range: Range<usize>,
}

impl std::ops::Deref for Span {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let slice: &[u8] = match &self.buf {
            SpanBuf::Owned(v) => v,
            SpanBuf::Shared(v) => v,
        };
        &slice[self.range.clone()]
    }
}

pub fn damaged() -> Box<dyn std::error::Error + Send + Sync> {
    "a pack is damaged".into()
}

/// An open pack. Every page is checked against the footer before use.
pub struct Pack {
    file: File,
    pub footer: Footer,
    books: Vec<u8>,
    /// Where the checksum table starts, and its 4096-byte pages once read and checked.
    table_at: u64,
    table: Vec<OnceLock<Box<[u8]>>>,
    /// Distinct for each pack opened by the process, from 1.
    id: u64,
    cache: Option<(u64, Arc<PageCache>)>,
}

static PACKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A number for an opened pack that no other pack opened by the process has.
pub(crate) fn next_pack_id() -> u64 {
    PACKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Pack {
    pub fn open(
        path: &Path,
        want: PackRef,
        cache: Option<(u64, Arc<PageCache>)>,
        reads: &Reads,
    ) -> Res<Self> {
        let file = open_pack(path)?;
        if file.metadata()?.len() != want.bytes || u64::from(want.footer_len) > want.bytes {
            return Err(damaged());
        }
        let mut magic = [0; MAGIC.len()];
        read_at(&file, &mut magic, 0)?;
        reads.add(1, magic.len() as u64);
        if magic != *MAGIC {
            return Err("a pack has another format; build the index again".into());
        }
        // The checksum table sits before the footer. Its size follows from the total. Its
        // pages are read and checked when first needed.
        let rest = want.bytes - u64::from(want.footer_len);
        let pages = rest.div_ceil(PAGE as u64 + 4);
        let data = rest.checked_sub(pages * 4).ok_or_else(damaged)?;
        let mut footer = vec![0; want.footer_len as usize];
        read_at(&file, &mut footer, rest)?;
        reads.add(1, footer.len() as u64);
        if crc32fast::hash(&footer) != want.footer_crc {
            return Err(damaged());
        }
        let (footer, books) = Footer::parse(&footer).ok_or_else(damaged)?;
        let books = books.to_vec();
        if footer.data_len() != data
            || footer.table_crcs.len() as u64 != (pages * 4).div_ceil(PAGE as u64)
        {
            return Err(damaged());
        }
        Ok(Self {
            file,
            books,
            table_at: data,
            table: (0..footer.table_crcs.len())
                .map(|_| OnceLock::new())
                .collect(),
            id: next_pack_id(),
            footer,
            cache,
        })
    }

    /// The checksum of page `page`, reading and checking its part of the table if needed.
    fn crc(&self, page: u32) -> Res<u32> {
        let per = PAGE / 4;
        let t = page as usize / per;
        let lock = self.table.get(t).ok_or_else(damaged)?;
        let table = match lock.get() {
            Some(v) => v,
            None => {
                let pages = self.footer.data_len().div_ceil(PAGE as u64) as usize;
                let len = (pages - t * per).min(per) * 4;
                let mut buf = vec![0; len];
                read_at(&self.file, &mut buf, self.table_at + (t * PAGE) as u64)?;
                if crc32fast::hash(&buf) != self.footer.table_crcs[t] {
                    return Err(damaged());
                }
                lock.get_or_init(|| buf.into())
            }
        };
        let at = page as usize % per * 4;
        let b = table.get(at..at + 4).ok_or_else(damaged)?;
        Ok(u32::from_le_bytes(b.try_into()?))
    }

    /// Counts the pages of the checksum table that pages `pages` need.
    fn count_table(&self, pages: Range<u32>, reads: &Reads) {
        let per = (PAGE / 4) as u32;
        let total = self.footer.data_len().div_ceil(PAGE as u64) as u32;
        for t in pages.start / per..=(pages.end - 1) / per {
            let len = (total - t * per).min(per) * 4;
            reads.table_page(self.id, t as usize, len.into());
        }
    }

    /// Reads part of a section.
    pub fn read(&self, s: Section, start: u64, end: u64, reads: &Reads) -> Res<Span> {
        reads.check()?;
        let (base, limit) = self.footer.section(s);
        if start > end || end > limit - base {
            return Err(damaged());
        }
        let (start, end) = (base + start, base + end);
        if start == end {
            return Ok(Span {
                buf: SpanBuf::Owned(vec![]),
                range: 0..0,
            });
        }
        let page = PAGE as u64;
        let first = start / page * page;
        let last = end.next_multiple_of(page).min(self.footer.data_len());
        let first_page = (first / page) as u32;
        let num_pages = (last - first).div_ceil(page) as usize;
        reads.add(1, last - first);
        self.count_table(first_page..first_page + num_pages as u32, reads);
        let range = (start - first) as usize..(end - first) as usize;

        if let Some((pack_id, cache)) = &self.cache {
            // Fast path: single-page reads share the cached buffer with zero memcpy.
            if num_pages == 1 {
                if let Some(hit) = cache.get(*pack_id, first_page) {
                    if hit.len() != (last - first) as usize {
                        return Err(damaged());
                    }
                    return Ok(Span {
                        buf: SpanBuf::Shared(hit),
                        range,
                    });
                }
                let mut buf = vec![0; (last - first) as usize];
                read_at(&self.file, &mut buf, first)?;
                if crc32fast::hash(&buf) != self.crc(first_page)? {
                    return Err(damaged());
                }
                let shared: Arc<[u8]> = Arc::from(buf);
                cache.insert(*pack_id, first_page, shared.clone());
                return Ok(Span {
                    buf: SpanBuf::Shared(shared),
                    range,
                });
            }
            let mut buf = vec![0; (last - first) as usize];
            let mut miss_start: Option<usize> = None;
            let flush = |from: usize, to: usize, buf: &mut [u8]| -> Res<()> {
                let off = first + from as u64 * page;
                let byte_start = from * PAGE;
                let byte_end = (to * PAGE).min(buf.len());
                read_at(&self.file, &mut buf[byte_start..byte_end], off)?;
                for p in from..to {
                    let b0 = p * PAGE;
                    let b1 = ((p + 1) * PAGE).min(buf.len());
                    let slice = &buf[b0..b1];
                    if crc32fast::hash(slice) != self.crc(first_page + p as u32)? {
                        return Err(damaged());
                    }
                    cache.insert(*pack_id, first_page + p as u32, Arc::from(slice));
                }
                Ok(())
            };
            for p in 0..num_pages {
                let b0 = p * PAGE;
                let b1 = ((p + 1) * PAGE).min(buf.len());
                if cache.copy_into(*pack_id, first_page + p as u32, &mut buf[b0..b1])? {
                    if let Some(from) = miss_start.take() {
                        flush(from, p, &mut buf)?;
                    }
                } else if miss_start.is_none() {
                    miss_start = Some(p);
                }
            }
            if let Some(from) = miss_start {
                flush(from, num_pages, &mut buf)?;
            }
            return Ok(Span {
                buf: SpanBuf::Owned(buf),
                range,
            });
        }
        let mut buf = vec![0; (last - first) as usize];
        read_at(&self.file, &mut buf, first)?;
        for (p, data) in (first_page..).zip(buf.chunks(PAGE)) {
            if crc32fast::hash(data) != self.crc(p)? {
                return Err(damaged());
            }
        }
        Ok(Span {
            buf: SpanBuf::Owned(buf),
            range,
        })
    }

    /// Reads sections, given in file order, only to bring them into the page cache.
    pub fn preload(&self, sections: &[Section], buf: &mut [u8]) -> Res<()> {
        let mut ranges = sections.iter().map(|&s| self.footer.section(s)).peekable();
        while let Some((mut at, mut end)) = ranges.next() {
            while let Some(next) = ranges.next_if(|next| next.0 == end) {
                end = next.1;
            }
            while at < end {
                let len = (end - at).min(buf.len() as u64);
                self.file.read_exact_at(&mut buf[..len as usize], at)?;
                at += len;
            }
        }
        Ok(())
    }

    pub fn all(&self, s: Section, reads: &Reads) -> Res<Span> {
        let (a, b) = self.footer.section(s);
        self.read(s, 0, b - a, reads)
    }

    /// Byte range of block `i` in a section, from its directory of offsets.
    fn block(&self, dir: Section, data: Section, i: u64, n: u64, reads: &Reads) -> Res<(u64, u64)> {
        let (a, b) = self.footer.section(dir);
        let count = (b - a) / 4;
        if i + n > count {
            return Err(damaged());
        }
        let span = self.read(dir, i * 4, (i + n + 1).min(count) * 4, reads)?;
        let mut f = Fields(&span);
        let start = f.u32().ok_or_else(damaged)?;
        let end = span
            .as_chunks::<4>()
            .0
            .get(n as usize)
            .map(|b| u32::from_le_bytes(*b).into());
        let (a, b) = self.footer.section(data);
        Ok((start.into(), end.unwrap_or(b - a)))
    }
}

/// Times, attachments and liveness of the messages of a part.
pub struct Docs {
    pub sent: Vec<Option<i64>>,
    /// First attachment of each message, and the total.
    pub attachments: Vec<u32>,
    pub states: Vec<u8>,
}

/// Where each source starts in `Text` and `Gaps` (with deduplicated aliases resolved)
/// and in `windows` (which remain unique per source).
pub struct Sources {
    pub text_start: Vec<u32>,
    pub text_len: Vec<u32>,
    pub gap_start: Vec<u32>,
    pub windows: Vec<u32>,
    pub total_text_words: u32,
}

/// Decoding tables of the text code.
pub struct TextBook {
    classes: Decoder,
    /// Per class: number of words, bits of a short number, count of short numbers
    /// and the word number where the class starts.
    sizes: Box<[(u32, u32, u32, u32); 256]>,
}

impl TextBook {
    /// Number of a word in the text code.
    fn number(&self, class: usize, index: u32) -> Option<u32> {
        let &(size, _, _, base) = self.sizes.get(class)?;
        (index < size).then(|| base + index)
    }

    pub fn words(&self) -> usize {
        self.sizes.iter().map(|s| s.0 as usize).sum()
    }

    /// The word at the start of `bits` and the length of its code.
    #[inline(always)]
    fn word(&self, bits: u64) -> (u32, usize) {
        let (class, len) = self.classes.look(bits);
        let (_, k, short, base) = self.sizes[class & 255];
        let bits = bits >> len;
        let i = bits as u32 & ((1 << k) - 1);
        let long = u32::from(i >= short);
        let more = (bits >> k) as u32 & long;
        // A long number has one more bit and starts behind the short ones.
        let number = (i << long | more).wrapping_sub(short * long);
        (base.wrapping_add(number), (len + k + long) as usize)
    }

    /// Decodes up to four units at once, which is faster than one after the other.
    fn units<const N: usize>(
        &self,
        data: &[u8],
        mut at: [usize; N],
        words: usize,
        mut out: [&mut [u32; TEXT_UNIT]; N],
    ) -> Option<()> {
        for i in 0..words {
            for (at, out) in at.iter_mut().zip(&mut out) {
                let (word, len) = self.word(BitReader::new(data, *at).peek());
                out[i] = word;
                *at += len;
            }
        }
        at.iter().all(|&at| at <= data.len() * 8).then_some(())
    }
}

/// One block of text, decoded as far as needed.
struct TextBlock {
    number: u32,
    /// One bit per decoded unit.
    units: u8,
    words: Box<[[u32; TEXT_UNIT]; TEXT_BLOCK / TEXT_UNIT]>,
}

impl TextBlock {
    fn new() -> Self {
        Self {
            number: u32::MAX,
            units: 0,
            words: Box::new([[0; TEXT_UNIT]; 4]),
        }
    }

    /// Decodes the units of `want`. `entry` is the block's place in the directory, `data`
    /// starts `base` bytes into the text and the block has `words` words.
    fn decode(
        &mut self,
        book: &TextBook,
        entry: &[u8],
        data: &[u8],
        base: u64,
        words: usize,
        want: u8,
    ) -> Option<()> {
        let units = text_units(entry)?;
        units[0].checked_sub(base * 8)?;
        let at = units.map(|u| (u - base * 8) as usize);
        let missing = want & !self.units;
        self.units |= want;
        if missing == 15 && words == TEXT_BLOCK {
            let [a, b, c, d] = &mut *self.words;
            return book.units(data, at, TEXT_UNIT, [a, b, c, d]);
        }
        let mut open = self
            .words
            .iter_mut()
            .zip(at)
            .enumerate()
            .filter(|(i, _)| missing >> i & 1 == 1);
        while let Some((i, (a, x))) = open.next() {
            let words = |i: usize| words.saturating_sub(i * TEXT_UNIT).min(TEXT_UNIT);
            match open.next() {
                Some((j, (b, y))) if words(j) == words(i) => {
                    book.units(data, [x, y], words(i), [a, b])?;
                }
                other => {
                    book.units(data, [x], words(i), [a])?;
                    if let Some((j, (b, y))) = other {
                        book.units(data, [y], words(j), [b])?;
                    }
                }
            }
        }
        Some(())
    }
}

/// Reads the text of a part and keeps what nearby requests can use again.
pub struct TextReader {
    /// First block and entries of a piece of the directory.
    dir: (u32, Span),
    /// First byte and content of a piece of the text.
    data: (u64, Span),
    /// Bytes to read ahead.
    ahead: u64,
    /// The last block that was decoded.
    last: u32,
    blocks: [TextBlock; 2],
}

/// Blocks in one piece of the directory.
const DIR_PIECE: u32 = 400;
const MAX_AHEAD: u64 = 64 << 10;

impl TextReader {
    pub fn new() -> Self {
        let empty = || Span {
            buf: SpanBuf::Owned(vec![]),
            range: 0..0,
        };
        Self {
            dir: (0, empty()),
            data: (0, empty()),
            ahead: 0,
            last: u32::MAX - 1,
            blocks: [TextBlock::new(), TextBlock::new()],
        }
    }

    /// Text code numbers of the words `range` of the part.
    pub fn get(
        &mut self,
        part: &Part,
        range: Range<u32>,
        out: &mut Vec<u32>,
        reads: &Reads,
    ) -> Res<()> {
        out.clear();
        let total = part.sources(reads)?.total_text_words;
        if range.end > total {
            return Err(damaged());
        }
        let (block, unit) = (TEXT_BLOCK as u32, TEXT_UNIT as u32);
        let mut next = range.start;
        while next < range.end {
            let number = next / block;
            let end = range.end.min((number + 1) * block);
            let (first, last) = (next % block / unit, (end - 1) % block / unit);
            let want = ((2 << last) - (1 << first)) as u8;
            let have = &self.blocks[number as usize % 2];
            if have.number != number || have.units & want != want {
                // While requests follow each other, the rest of the block is needed soon.
                let dense = number.wrapping_sub(self.last) <= 1;
                self.last = number;
                self.load(part, number, if dense { 15 } else { want }, total, reads)?;
            }
            let words = self.blocks[number as usize % 2].words.as_flattened();
            let start = (next % block) as usize;
            out.extend_from_slice(&words[start..start + (end - next) as usize]);
            next = end;
        }
        Ok(())
    }

    /// Directory entry of a block, and the first byte behind its text.
    fn entry(&mut self, part: &Part, number: u32, reads: &Reads) -> Res<(&[u8], u64)> {
        let (a, b) = part.pack.footer.section(Section::TextDir);
        let count = ((b - a) / TEXT_ENTRY as u64) as u32;
        if number >= count {
            return Err(damaged());
        }
        if number < self.dir.0 || number >= self.dir.0 + DIR_PIECE || self.dir.1.is_empty() {
            let first = number / DIR_PIECE * DIR_PIECE;
            // One more entry tells where the last block ends.
            let end = count.min(first + DIR_PIECE + 1);
            let range = [first, end].map(|n| u64::from(n) * TEXT_ENTRY as u64);
            let piece = part
                .pack
                .read(Section::TextDir, range[0], range[1], reads)?;
            self.dir = (first, piece);
        }
        let rest = &self.dir.1[(number - self.dir.0) as usize * TEXT_ENTRY..];
        let (entry, rest) = rest.split_at(TEXT_ENTRY);
        let (a, b) = part.pack.footer.section(Section::Text);
        // A block may end inside the first byte of the next one.
        let end = Fields(rest)
            .u32()
            .map_or(b - a, |v| (u64::from(v) + 1).min(b - a));
        Ok((entry, end))
    }

    /// Makes sure that the bytes `start..end` of the text are in `data`.
    fn fill(&mut self, part: &Part, start: u64, end: u64, reads: &Reads) -> Res<()> {
        let have = self.data.0 + self.data.1.len() as u64;
        if start < self.data.0 || end > have {
            // Read more at once while requests go on where the last ones ended.
            let near = start >= self.data.0 && start < have + PAGE as u64;
            self.ahead = if near {
                (self.ahead * 2).clamp(PAGE as u64, MAX_AHEAD)
            } else {
                0
            };
            let (a, b) = part.pack.footer.section(Section::Text);
            let stop = end.max(start).saturating_add(self.ahead).min(b - a);
            self.data = (start, part.pack.read(Section::Text, start, stop, reads)?);
        }
        Ok(())
    }

    fn load(&mut self, part: &Part, number: u32, want: u8, total: u32, reads: &Reads) -> Res<()> {
        let (entry, end) = self.entry(part, number, reads)?;
        let entry: [u8; TEXT_ENTRY] = entry.try_into()?;
        let start = u64::from(Fields(&entry).u32().ok_or_else(damaged)?);
        self.fill(part, start, end, reads)?;
        let words = (total as usize)
            .saturating_sub(number as usize * TEXT_BLOCK)
            .min(TEXT_BLOCK);
        let block = &mut self.blocks[number as usize % 2];
        if block.number != number {
            (block.number, block.units) = (number, 0);
        }
        let (base, data) = &self.data;
        let book = part.books()?.text()?;
        block
            .decode(book, &entry, data, *base, words, want)
            .ok_or_else(damaged)
    }
}

/// Metadata for a frequent word stored directly in the pack footer.
pub struct TopWord {
    pub word: Vec<u8>,
    pub code: u32,
    pub count: u32,
    pub list_at: u64,
    pub list_len: u64,
}

/// The separators of one block: slots and ranks.
pub type GapBlock = Vec<(u32, u32)>;

/// Lazy Huffman code books parsed on demand from the pack footer.
pub struct Books {
    text_raw: Vec<u8>,
    gaps_raw: Vec<u8>,
    words_raw: Vec<u8>,
    facets_raw: Vec<u8>,
    text_book: OnceLock<TextBook>,
    gaps_book: OnceLock<Decoder>,
    words_book: OnceLock<DictBooks>,
    facets_book: OnceLock<DictBooks>,
    pub top_words: Vec<TopWord>,
    pub pair_words: PairWords,
}

impl Books {
    pub fn top_slot(&self, word: &[u8]) -> Option<usize> {
        self.top_words.iter().position(|t| t.word == word)
    }

    pub fn text(&self) -> Res<&TextBook> {
        if let Some(b) = self.text_book.get() {
            return Ok(b);
        }
        let (classes, data) = Decoder::load(&self.text_raw).ok_or_else(damaged)?;
        let mut f = Fields(data);
        let counts = load_classes(&mut f).ok_or_else(damaged)?;
        if !f.0.is_empty() {
            return Err(damaged());
        }
        let mut base = 0u32;
        let mut sizes = Box::new([(0, 0, 0, u32::MAX); 256]);
        for (size, n) in sizes.iter_mut().zip(counts) {
            let k = n.max(1).ilog2();
            *size = (n, k, ((2u64 << k) - u64::from(n.max(1))) as u32, base);
            base = base.checked_add(n).ok_or_else(damaged)?;
        }
        Ok(self.text_book.get_or_init(|| TextBook { classes, sizes }))
    }

    pub fn gaps(&self) -> Res<&Decoder> {
        if let Some(b) = self.gaps_book.get() {
            return Ok(b);
        }
        let (dec, rest) = Decoder::load(&self.gaps_raw).ok_or_else(damaged)?;
        if !rest.is_empty() {
            return Err(damaged());
        }
        Ok(self.gaps_book.get_or_init(|| dec))
    }

    pub fn words(&self) -> Res<&DictBooks> {
        if let Some(b) = self.words_book.get() {
            return Ok(b);
        }
        let (dec, rest) = DictBooks::load(&self.words_raw).ok_or_else(damaged)?;
        if !rest.is_empty() {
            return Err(damaged());
        }
        Ok(self.words_book.get_or_init(|| dec))
    }

    pub fn facets(&self) -> Res<&DictBooks> {
        if let Some(b) = self.facets_book.get() {
            return Ok(b);
        }
        let (dec, rest) = DictBooks::load(&self.facets_raw).ok_or_else(damaged)?;
        if !rest.is_empty() {
            return Err(damaged());
        }
        Ok(self.facets_book.get_or_init(|| dec))
    }
}

/// Pair words, top words, and `(first, second, windows)` for each pair.
pub type AllPairs = (Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<(u32, u32, Vec<u8>)>);

/// A term found in a dictionary.
#[derive(Clone)]
pub struct Found {
    pub entry: Entry,
    leaf: usize,
    pub direct_code: Option<u32>,
}

/// A structure that is read once, with its number and the size of the reads.
struct Shared<T> {
    number: u32,
    value: OnceLock<(T, u64, u64)>,
}

impl<T> Shared<T> {
    fn new(number: u32) -> Self {
        Self {
            number,
            value: OnceLock::new(),
        }
    }

    /// Reads the structure on first use. Two threads may both do the work.
    fn get(&self, reads: &Reads, read: impl FnOnce(&Reads) -> Res<T>) -> Res<&T> {
        let found = match self.value.get() {
            Some(v) => v,
            None => {
                let own = Reads::default();
                let v = read(&own)?;
                self.value
                    .get_or_init(|| (v, own.count.get(), own.bytes.get()))
            }
        };
        let seen = reads.seen.get();
        if seen >> self.number & 1 == 0 {
            reads.seen.set(seen | 1 << self.number);
            reads.add(found.1, found.2);
        }
        Ok(&found.0)
    }
}

/// A part with the structures that queries share.
pub struct Part {
    pub pack: Pack,
    /// Reads and bytes it took to open the part.
    cost: (u64, u64),
    /// Sorted numbers of suppressed messages, then of tombstones.
    pub dead: Vec<u32>,
    books: Shared<Books>,
    docs: Shared<Docs>,
    sources: Shared<Sources>,
    word_dir: Shared<Directory>,
    facet_dir: Shared<Directory>,
    gap_names: Shared<Strings>,
}

/// The words whose adjacent pairs have posting lists, in byte order, and where their rows end.
#[derive(Default)]
pub struct PairWords {
    words: Strings,
    row_ends: Vec<u64>,
}

impl PairWords {
    /// Number of a word among the pair words.
    pub fn find(&self, word: &[u8]) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.words.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.words.get(mid)?.cmp(word) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Reads the table from the footer.
    fn parse(f: &mut Fields) -> Option<Self> {
        let n = f.size()?;
        if n > PAIR_WORDS {
            return None;
        }
        let mut out = PairWords::default();
        let (mut row_end, mut prev) = (0u64, vec![]);
        for _ in 0..n {
            let keep = f.size()?;
            let mut word = prev.get(..keep)?.to_vec();
            word.extend_from_slice(f.bytes()?);
            if !out.words.ends.is_empty() && word <= prev {
                return None;
            }
            out.words.bytes.extend_from_slice(&word);
            out.words.ends.push(out.words.bytes.len());
            prev = word;
            row_end = row_end.checked_add(f.varint()?)?;
            out.row_ends.push(row_end);
        }
        Some(out)
    }

    fn row(&self, slot: usize) -> Option<(u64, u64)> {
        let start = if slot == 0 {
            0
        } else {
            *self.row_ends.get(slot - 1)?
        };
        Some((start, *self.row_ends.get(slot)?))
    }
}

/// Byte strings one after the other.
#[derive(Default)]
pub struct Strings {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Strings {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn get(&self, i: usize) -> Option<&[u8]> {
        let start = if i == 0 { 0 } else { *self.ends.get(i - 1)? };
        self.bytes.get(start..*self.ends.get(i)?)
    }
}

impl Part {
    pub fn open(
        path: &Path,
        want: PackRef,
        dead: Vec<u32>,
        cache: Option<(u64, Arc<PageCache>)>,
        reads: &Reads,
    ) -> Res<Self> {
        Ok(Self {
            pack: Pack::open(path, want, cache, reads)?,
            cost: (reads.count.get(), reads.bytes.get()),
            dead,
            books: Shared::new(0),
            docs: Shared::new(1),
            sources: Shared::new(2),
            word_dir: Shared::new(3),
            facet_dir: Shared::new(4),
            gap_names: Shared::new(5),
        })
    }

    pub fn counts(&self) -> Counts {
        self.pack.footer.counts
    }

    pub fn is_dead(&self, place: u32) -> bool {
        self.dead.binary_search(&place).is_ok()
    }

    pub fn books(&self) -> Res<&Books> {
        self.books
            .get(&Reads::default(), |_| self.load_books().ok_or_else(damaged))
    }

    fn load_books(&self) -> Option<Books> {
        let raw = &self.pack.books;
        let (_, after_classes) = Decoder::split(raw)?;
        let mut f = Fields(after_classes);
        load_classes(&mut f)?;
        let text_len = raw.len() - f.0.len();
        let (text_raw, rest) = raw.split_at(text_len);
        let (gaps_raw, rest) = Decoder::split(rest)?;
        let (words_raw, rest) = DictBooks::split(rest)?;
        let mut tf = Fields(rest);
        let b_count = tf.size()?;
        if b_count > TOP_WORDS {
            return None;
        }
        let mut top_words = Vec::with_capacity(b_count);
        for _ in 0..b_count {
            let word = tf.bytes()?.to_vec();
            let code = tf.u32()?;
            let count = tf.varint()?.try_into().ok()?;
            let list_at = tf.varint()?;
            let list_len = tf.varint()?;
            top_words.push(TopWord {
                word,
                code,
                count,
                list_at,
                list_len,
            });
        }
        let pair_words = PairWords::parse(&mut tf)?;
        let (facets_raw, tail) = DictBooks::split(tf.0)?;
        tail.is_empty().then_some(Books {
            text_raw: text_raw.to_vec(),
            gaps_raw: gaps_raw.to_vec(),
            words_raw: words_raw.to_vec(),
            facets_raw: facets_raw.to_vec(),
            text_book: OnceLock::new(),
            gaps_book: OnceLock::new(),
            words_book: OnceLock::new(),
            facets_book: OnceLock::new(),
            top_words,
            pair_words,
        })
    }

    pub fn docs(&self, reads: &Reads) -> Res<&Docs> {
        self.docs.get(reads, |reads| {
            let span = self.pack.all(Section::Docs, reads)?;
            self.parse_docs(&span).ok_or_else(damaged)
        })
    }

    fn parse_docs(&self, data: &[u8]) -> Option<Docs> {
        let counts = self.counts();
        let n = counts.docs as usize;
        let mut f = Fields(data);
        let timed = n.checked_sub(f.size()?)?;
        let mut sent = Vec::with_capacity(n);
        let mut last = 0i64;
        for i in 0..timed {
            let v = f.varint()?;
            last = if i == 0 {
                unzigzag(v)
            } else {
                last.wrapping_sub_unsigned(v)
            };
            sent.push(Some(last));
        }
        sent.resize(n, None);
        let mut attachments = Vec::with_capacity(n + 1);
        let mut total = 0u32;
        attachments.push(0);
        for _ in 0..n {
            total = total.checked_add(f.varint()?.try_into().ok()?)?;
            attachments.push(total);
        }
        let states = f.0.to_vec();
        let fine = total == counts.attachments
            && states.len() == total as usize
            && states.iter().all(|&s| (s as usize) < STATES.len());
        fine.then_some(Docs {
            sent,
            attachments,
            states,
        })
    }

    pub fn sources(&self, reads: &Reads) -> Res<&Sources> {
        self.sources.get(reads, |reads| {
            let span = self.pack.all(Section::Sources, reads)?;
            let n = self.field(4) as usize;
            let mut text_start = Vec::with_capacity(n);
            let mut text_len = Vec::with_capacity(n);
            let mut gap_start = Vec::with_capacity(n);
            let mut windows = Vec::with_capacity(n + 1);
            let (mut stored_word, mut stored_slot, mut window) = (0u32, 0u32, 0u32);
            let mut f = Fields(&span);
            for s in 0..n {
                windows.push(window);
                let v = f.varint().ok_or_else(damaged)?;
                let len = if v & 1 == 0 {
                    let len: u32 = (v >> 1).try_into().map_err(|_| damaged())?;
                    text_start.push(stored_word);
                    text_len.push(len);
                    gap_start.push(stored_slot);
                    stored_word = stored_word.checked_add(len).ok_or_else(damaged)?;
                    stored_slot = stored_slot
                        .checked_add(len)
                        .and_then(|x| x.checked_add(1))
                        .ok_or_else(damaged)?;
                    len
                } else {
                    let delta: usize = (v >> 1).try_into().map_err(|_| damaged())?;
                    if delta == 0 || delta > s {
                        return Err(damaged());
                    }
                    let u = s - delta;
                    let len = text_len[u];
                    text_start.push(text_start[u]);
                    text_len.push(len);
                    gap_start.push(gap_start[u]);
                    len
                };
                window = window
                    .checked_add(len.div_ceil(WINDOW as u32))
                    .ok_or_else(damaged)?;
            }
            windows.push(window);
            if window != self.counts().windows || !f.0.is_empty() {
                return Err(damaged());
            }
            Ok(Sources {
                text_start,
                text_len,
                gap_start,
                windows,
                total_text_words: stored_word,
            })
        })
    }

    /// First source of a field. Field 4 gives the number of sources.
    pub fn field(&self, field: usize) -> u32 {
        let c = self.counts();
        [
            0,
            c.docs,
            2 * c.docs,
            2 * c.docs + c.attachments,
            2 * (c.docs + c.attachments),
        ][field]
    }

    fn directory<'a>(
        &self,
        lock: &'a Shared<Directory>,
        dir: Section,
        leaves: Section,
        terms: u32,
        reads: &Reads,
    ) -> Res<&'a Directory> {
        lock.get(reads, |reads| {
            let (a, b) = self.pack.footer.section(leaves);
            let data = self.pack.all(dir, reads)?.to_vec();
            Directory::new(data, terms, b - a).ok_or_else(damaged)
        })
    }

    fn word_dir(&self, reads: &Reads) -> Res<&Directory> {
        let words = self.counts().words;
        self.directory(
            &self.word_dir,
            Section::WordDir,
            Section::Words,
            words,
            reads,
        )
    }

    pub fn find_word(&self, word: &[u8], reads: &Reads) -> Res<Option<Found>> {
        let books = self.books()?;
        if let Some(top) = books.top_words.iter().find(|t| t.word == word) {
            if top.list_len > 0 {
                return Ok(Some(Found {
                    entry: Entry {
                        count: top.count,
                        class: 0,
                        index: None,
                        list: List::Outside(top.list_at, top.list_len),
                    },
                    leaf: usize::MAX,
                    direct_code: Some(top.code),
                }));
            }
        }
        let dir = self.word_dir(reads)?;
        self.find(dir, word, true, reads)
    }

    pub fn bigram_cursor(&self, s0: usize, s1: usize, reads: &Reads) -> Res<Option<Cursor>> {
        let b = self.books()?.top_words.len();
        if s0 >= b || s1 >= b {
            return Err(damaged());
        }
        let (dir_a, dir_b) = self.pack.footer.section(Section::BigramDir);
        if dir_b - dir_a != (b * b * 8 + 4) as u64 {
            return Err(damaged());
        }
        // The count and offset of the pair, then the offset after it (or the end).
        let pair = (s0 * b + s1) as u64;
        let span = self.pack.read(
            Section::BigramDir,
            pair * 8,
            (pair * 8 + 16).min(dir_b - dir_a),
            reads,
        )?;
        let mut f = Fields(&span);
        let count = f.u32().ok_or_else(damaged)?;
        let start = f.u32().ok_or_else(damaged)?;
        if pair + 1 < (b * b) as u64 {
            f.u32().ok_or_else(damaged)?;
        }
        let end = f.u32().ok_or_else(damaged)?;
        if count == 0 {
            return Ok(None);
        }
        let (ba, bb) = self.pack.footer.section(Section::Bigrams);
        if end < start || u64::from(end) > bb - ba {
            return Err(damaged());
        }
        let data = self
            .pack
            .read(Section::Bigrams, start.into(), end.into(), reads)?
            .to_vec();
        let universe = self.counts().windows;
        let plain_bytes = if is_dense(count, universe) {
            (universe as usize).div_ceil(8)
        } else {
            (count as usize).div_ceil(8)
        };
        if data.len() <= plain_bytes {
            return Err(damaged());
        }
        let split = data.len() - plain_bytes;
        let mut data = data;
        let plain = data.split_off(split);
        let cursor = Cursor::new_with_plain(count, universe, data, plain).ok_or_else(damaged)?;
        Ok(Some(cursor))
    }

    pub fn pair_words(&self) -> Res<&PairWords> {
        let pairs = &self.books()?.pair_words;
        let (a, b) = self.pack.footer.section(Section::PairRows);
        if pairs.row_ends.last().copied().unwrap_or(0) != b - a {
            return Err(damaged());
        }
        Ok(pairs)
    }

    /// The row of a pair word: its text code, where its lists start, and its pairs.
    fn pair_row(&self, slot: usize, reads: &Reads) -> Res<(u32, u64, Vec<u8>)> {
        let (a, b) = self.pair_words()?.row(slot).ok_or_else(damaged)?;
        let span = self.pack.read(Section::PairRows, a, b, reads)?;
        let mut f = Fields(&span);
        let code = f
            .varint()
            .ok_or_else(damaged)?
            .try_into()
            .map_err(|_| damaged())?;
        let lists = f.varint().ok_or_else(damaged)?;
        let used = span.len() - f.0.len();
        Ok((code, lists, span[used..].to_vec()))
    }

    /// Text code of a pair word.
    pub fn pair_code(&self, slot: usize, reads: &Reads) -> Res<u32> {
        Ok(self.pair_row(slot, reads)?.0)
    }

    /// Windows in which pair word `first` is directly followed by pair word `second` in
    /// a source, or `None` if it never is. Pairs of two top words are in `Bigrams` instead.
    pub fn pair_cursor(&self, first: usize, second: usize, reads: &Reads) -> Res<Option<Cursor>> {
        let (_, mut at, row) = self.pair_row(first, reads)?;
        let universe = self.counts().windows;
        let mut f = Fields(&row);
        let mut next = 0usize;
        while !f.0.is_empty() {
            let number = next
                .checked_add(f.size().ok_or_else(damaged)?)
                .ok_or_else(damaged)?;
            next = number + 1;
            let count: u32 = f
                .varint()
                .ok_or_else(damaged)?
                .try_into()
                .map_err(|_| damaged())?;
            if count == 0 || count > universe {
                return Err(damaged());
            }
            if count <= PAIR_INLINE {
                let mut values = Vec::with_capacity(count as usize);
                let mut last = 0u32;
                for k in 0..count {
                    let v: u32 = f
                        .varint()
                        .ok_or_else(damaged)?
                        .try_into()
                        .map_err(|_| damaged())?;
                    last = if k == 0 {
                        v
                    } else {
                        last.checked_add(v)
                            .and_then(|x| x.checked_add(1))
                            .ok_or_else(damaged)?
                    };
                    if last >= universe {
                        return Err(damaged());
                    }
                    values.push(last);
                }
                if number == second {
                    return Ok(Some(Cursor::from_values(values)));
                }
            } else {
                let len = f.varint().ok_or_else(damaged)?;
                let end = at.checked_add(len).ok_or_else(damaged)?;
                if number == second {
                    let data = self.pack.read(Section::PairLists, at, end, reads)?.to_vec();
                    return Ok(Some(
                        Cursor::new(count, universe, data).ok_or_else(damaged)?,
                    ));
                }
                at = end;
            }
            if number > second {
                break;
            }
        }
        Ok(None)
    }

    /// The pair words, the top words, and all entries of the pair index: the numbers of both
    /// words, and the windows as a varint count with values or with a length and a list.
    pub fn all_pairs(&self) -> Res<AllPairs> {
        let reads = Reads::default();
        let pairs = self.pair_words()?;
        let names = (0..pairs.words.len())
            .map(|i| pairs.words.get(i).map(<[u8]>::to_vec).ok_or_else(damaged))
            .collect::<Res<Vec<_>>>()?;
        let tops = self
            .books()?
            .top_words
            .iter()
            .map(|t| t.word.clone())
            .collect();
        let lists = self.pack.all(Section::PairLists, &reads)?;
        let mut out = vec![];
        for first in 0..names.len() {
            let (_, mut at, row) = self.pair_row(first, &reads)?;
            let mut f = Fields(&row);
            let mut next = 0usize;
            while !f.0.is_empty() {
                let mut entry = || {
                    let second = next.checked_add(f.size()?)?;
                    next = second + 1;
                    let count = f.varint()?;
                    let mut data = vec![];
                    crate::bits::put_varint(&mut data, count);
                    if count <= u64::from(PAIR_INLINE) {
                        for _ in 0..count {
                            crate::bits::put_varint(&mut data, f.varint()?);
                        }
                    } else {
                        let end = at.checked_add(f.varint()?)?;
                        crate::bits::put_bytes(&mut data, lists.get(at as usize..end as usize)?);
                        at = end;
                    }
                    Some((first as u32, second as u32, data))
                };
                out.push(entry().ok_or_else(damaged)?);
            }
        }
        Ok((names, tops, out))
    }

    pub fn find_facet(&self, name: &[u8], reads: &Reads) -> Res<Option<Found>> {
        let n = self.counts().facets;
        let dir = self.directory(
            &self.facet_dir,
            Section::FacetDir,
            Section::Facets,
            n,
            reads,
        )?;
        self.find(dir, name, false, reads)
    }

    fn terms_in(&self, leaf: usize, coded: bool) -> usize {
        let c = self.counts();
        let n = if coded { c.words } else { c.facets };
        (n as usize).saturating_sub(leaf * LEAF).min(LEAF)
    }

    fn universe(&self, coded: bool) -> impl Fn(&[u8]) -> u32 + use<> {
        let c = self.counts();
        move |name| match coded {
            true => c.windows,
            false => facet_universe(name, c.docs, c.attachments),
        }
    }

    fn find(&self, dir: &Directory, term: &[u8], coded: bool, reads: &Reads) -> Res<Option<Found>> {
        let Some(number) = dir.find(term) else {
            return Ok(None);
        };
        let (a, b) = dir.range(number);
        let section = if coded {
            Section::Words
        } else {
            Section::Facets
        };
        let span = self.pack.read(section, a, b, reads)?;
        let books = self.books()?;
        let books = if coded {
            books.words()?
        } else {
            books.facets()?
        };
        let mut leaf = Leaf::new(books, &span, self.terms_in(number, coded), coded);
        let universe = self.universe(coded);
        while let Some(mut entry) = leaf.next(&universe).ok_or_else(damaged)? {
            if leaf.term() == term {
                if let List::Inline(values) = &mut entry.list {
                    *values = std::mem::take(&mut leaf.values);
                }
                return Ok(Some(Found {
                    entry,
                    leaf: number,
                    direct_code: None,
                }));
            }
            if *leaf.term() > *term {
                break;
            }
        }
        Ok(None)
    }

    /// Number of a found word in the text code. Rare words need a count of the words
    /// of their class since the last checkpoint.
    pub fn code(&self, word: &[u8], found: &Found, reads: &Reads) -> Res<u32> {
        if let Some(c) = found.direct_code {
            return Ok(c);
        }
        let book = self.books()?.text()?;
        let class = found.entry.class;
        if let Some(index) = found.entry.index {
            return book.number(class, index).ok_or_else(damaged);
        }
        let used: Vec<usize> = (0..HOT).filter(|&c| book.sizes[c].0 > 0).collect();
        let column = used.iter().position(|&c| c == class).ok_or_else(damaged)?;
        let mark = found.leaf / MARK;
        let at = (mark * used.len() + column) as u64 * 4;
        let span = self.pack.read(Section::WordMarks, at, at + 4, reads)?;
        let mut index = Fields(&span).u32().ok_or_else(damaged)?;
        let dir = self.word_dir(reads)?;
        let first = mark * MARK;
        let (start, end) = (dir.range(first).0, dir.range(found.leaf).1);
        let span = self.pack.read(Section::Words, start, end, reads)?;
        let universe = self.universe(true);
        let word_books = self.books()?.words()?;
        for number in first..=found.leaf {
            let at = (dir.range(number).0 - start) as usize;
            let data = span.get(at..).ok_or_else(damaged)?;
            let mut leaf = Leaf::new(word_books, data, self.terms_in(number, true), true);
            while let Some(entry) = leaf.next(&universe).ok_or_else(damaged)? {
                if leaf.term() == word {
                    return book.number(class, index).ok_or_else(damaged);
                }
                index += u32::from(entry.class == class);
            }
        }
        Err(damaged())
    }

    /// Text code numbers of all words of the part.
    pub fn all_text(&self, reads: &Reads) -> Res<Vec<u32>> {
        let book = self.books()?.text()?;
        let dir = self.pack.all(Section::TextDir, reads)?;
        let span = self.pack.all(Section::Text, reads)?;
        let total = self.sources(reads)?.total_text_words as usize;
        if dir.len() != total.div_ceil(TEXT_BLOCK) * TEXT_ENTRY {
            return Err(damaged());
        }
        let mut out = Vec::with_capacity(total);
        let mut block = TextBlock::new();
        for entry in dir.chunks(TEXT_ENTRY) {
            let n = TEXT_BLOCK.min(total - out.len());
            block.units = 0;
            block
                .decode(book, entry, &span, 0, n, 15)
                .ok_or_else(damaged)?;
            out.extend_from_slice(&block.words.as_flattened()[..n]);
        }
        Ok(out)
    }

    /// All unusual separators of the part.
    pub fn all_gaps(&self, reads: &Reads) -> Res<GapBlock> {
        let dir = self.pack.all(Section::GapDir, reads)?;
        let span = self.pack.all(Section::Gaps, reads)?;
        let mut out = vec![];
        for (i, at) in (0..).zip(dir.as_chunks::<4>().0) {
            let data = span
                .get(u32::from_le_bytes(*at) as usize..)
                .ok_or_else(damaged)?;
            self.parse_gaps(data, i, &mut out).ok_or_else(damaged)?;
        }
        Ok(out)
    }

    /// All cards in message order.
    pub fn all_cards(&self, reads: &Reads) -> Res<Vec<u8>> {
        let dir = self.pack.all(Section::CardDir, reads)?;
        let span = self.pack.all(Section::Cards, reads)?;
        let starts = dir
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b) as usize);
        let ends = starts.clone().skip(1).chain([span.len()]);
        let mut out = vec![];
        for (a, b) in starts.zip(ends) {
            let data = span.get(a..b).ok_or_else(damaged)?;
            out.extend(lz4_flex::block::decompress_size_prepended(data).map_err(|_| damaged())?);
        }
        Ok(out)
    }

    /// The unusual separators of one block of slots, as (slot, rank of the text).
    pub fn gaps(&self, block: u32, reads: &Reads) -> Res<GapBlock> {
        let (a, b) = self
            .pack
            .block(Section::GapDir, Section::Gaps, block.into(), 1, reads)?;
        let span = self.pack.read(Section::Gaps, a, b, reads)?;
        let mut out = vec![];
        self.parse_gaps(&span, block, &mut out)
            .ok_or_else(damaged)?;
        Ok(out)
    }

    fn parse_gaps(&self, data: &[u8], block: u32, out: &mut GapBlock) -> Option<()> {
        let gaps_book = self.books().ok()?.gaps().ok()?;
        let mut bits = BitReader::new(data, 0);
        let (k, n) = (bits.get(8) as u32, bits.get(16));
        if k > 32 {
            return None;
        }
        let mut next = u64::from(block) * GAP_BLOCK as u64;
        for _ in 0..n {
            let slot = next + bits.rice(k);
            next = slot + 1;
            let symbol = gaps_book.get(&mut bits) as u32;
            let rank = match symbol {
                0..32 => symbol,
                _ => {
                    let b = (symbol - 27).min(31);
                    1 << b | bits.get(b) as u32
                }
            };
            out.push((slot as u32, rank));
        }
        (!bits.over()).then_some(())
    }

    /// Separator texts by rank.
    pub fn gap_names(&self, reads: &Reads) -> Res<&Strings> {
        self.gap_names.get(reads, |reads| {
            let span = self.pack.all(Section::GapNames, reads)?;
            let (mut f, mut out) = (Fields(&span), Strings::default());
            while !f.0.is_empty() {
                out.bytes.extend_from_slice(f.bytes().ok_or_else(damaged)?);
                out.ends.push(out.bytes.len());
            }
            Ok(out)
        })
    }

    /// Cards of a block of messages.
    pub fn cards(&self, block: u32, reads: &Reads) -> Res<Vec<u8>> {
        let (a, b) = self
            .pack
            .block(Section::CardDir, Section::Cards, block.into(), 1, reads)?;
        let span = self.pack.read(Section::Cards, a, b, reads)?;
        lz4_flex::block::decompress_size_prepended(&span).map_err(|_| damaged())
    }

    /// Calls `f` with each key in byte order.
    pub fn keys(&self, blocks: Range<usize>, reads: &Reads, mut f: impl FnMut(KeyRow)) -> Res<()> {
        if blocks.is_empty() {
            return Ok(());
        }
        let n = blocks.len() as u64;
        let (a, b) = self.pack.block(
            Section::KeyDir,
            Section::Keys,
            blocks.start as u64,
            n,
            reads,
        )?;
        let span = self.pack.read(Section::Keys, a, b, reads)?;
        let c = self.counts();
        let rows = (c.docs + c.tombstones) as usize;
        let mut data = Fields(&span);
        let mut key = vec![];
        for i in blocks.start * KEY_BLOCK..rows.min(blocks.end * KEY_BLOCK) {
            if i % KEY_BLOCK == 0 {
                key.clear();
            }
            let mut row = || {
                let same = data.size()?;
                (same <= key.len()).then(|| key.truncate(same))?;
                key.extend_from_slice(data.bytes()?);
                let rev = data.bytes()?;
                let seq = unzigzag(data.varint()?);
                let content = data.take(8)?.try_into().ok()?;
                let place = data.varint()?.try_into().ok()?;
                Some((rev, Revision { seq, content }, place))
            };
            let (rev, revision, place) = row().ok_or_else(damaged)?;
            f(KeyRow {
                key: &key,
                rev,
                revision,
                place,
            });
        }
        Ok(())
    }

    pub fn key_blocks(&self) -> usize {
        let c = self.counts();
        ((c.docs + c.tombstones) as usize).div_ceil(KEY_BLOCK)
    }

    /// Hashes of all keys, in key order.
    pub fn key_hashes(&self, reads: &Reads) -> Res<Vec<u32>> {
        let span = self.pack.all(Section::KeyHashes, reads)?;
        Ok(span
            .as_chunks()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect())
    }

    /// Calls `f` with each facet and its messages or attachments.
    pub fn each_facet(&self, reads: &Reads, mut f: impl FnMut(&[u8], &[u32])) -> Res<()> {
        let leaves = self.pack.all(Section::Facets, reads)?;
        let lists = self.pack.all(Section::FacetLists, reads)?;
        let c = self.counts();
        let mut buf = vec![];
        self.each_leaf(false, &leaves, reads, |leaf, entry| {
            let List::Outside(at, len) = entry.list else {
                f(leaf.term(), &leaf.values);
                return Some(());
            };
            let data = lists.get(at as usize..(at.checked_add(len)?) as usize)?;
            let universe = facet_universe(leaf.term(), c.docs, c.attachments);
            let mut cursor = Cursor::new(entry.count, universe, data.to_vec())?;
            cursor.rest_into(&mut buf)?;
            f(leaf.term(), &buf);
            Some(())
        })
    }

    fn each_leaf(
        &self,
        coded: bool,
        data: &[u8],
        reads: &Reads,
        mut f: impl FnMut(&Leaf, Entry) -> Option<()>,
    ) -> Res<()> {
        let (dir, at) = match coded {
            true => (
                &self.word_dir,
                (Section::WordDir, Section::Words, self.counts().words),
            ),
            false => (
                &self.facet_dir,
                (Section::FacetDir, Section::Facets, self.counts().facets),
            ),
        };
        let dir = self.directory(dir, at.0, at.1, at.2, reads)?;
        let books = self.books()?;
        let books = if coded {
            books.words()?
        } else {
            books.facets()?
        };
        let universe = self.universe(coded);
        for number in 0..dir.len() {
            let (a, b) = dir.range(number);
            let data = data.get(a as usize..b as usize).ok_or_else(damaged)?;
            let mut leaf = Leaf::new(books, data, self.terms_in(number, coded), coded);
            while let Some(entry) = leaf.next(&universe).ok_or_else(damaged)? {
                f(&leaf, entry).ok_or_else(damaged)?;
            }
        }
        Ok(())
    }

    /// Calls `f` with each word and its number in the text code.
    pub fn each_word(&self, reads: &Reads, mut f: impl FnMut(&Leaf, u32)) -> Res<()> {
        let leaves = self.pack.all(Section::Words, reads)?;
        let book = self.books()?.text()?;
        let mut seen = [0u32; CLASSES];
        self.each_leaf(true, &leaves, reads, |leaf, entry| {
            let seen = seen.get_mut(entry.class)?;
            f(leaf, book.number(entry.class, *seen)?);
            *seen += 1;
            Some(())
        })
    }

    /// Opens the posting list of a found term.
    pub fn cursor(&self, found: &Found, coded: bool, universe: u32, reads: &Reads) -> Res<Cursor> {
        match &found.entry.list {
            List::Inline(values) => Ok(Cursor::from_values(values.clone())),
            &List::Outside(at, len) => {
                let s = if coded {
                    Section::WordLists
                } else {
                    Section::FacetLists
                };
                let end = at.checked_add(len).ok_or_else(damaged)?;
                let data = self.pack.read(s, at, end, reads)?.to_vec();
                Cursor::new(found.entry.count, universe, data).ok_or_else(damaged)
            }
        }
    }
}

pub struct KeyRow<'a> {
    pub key: &'a [u8],
    pub rev: &'a [u8],
    pub revision: Revision,
    /// Message number, or number of messages plus tombstone number.
    pub place: u32,
}

impl Part {
    /// Finds the rows of the given keys. `wanted` maps a hash to its keys.
    pub fn match_keys(
        &self,
        filter: &crate::build::KeyFilter,
        reads: &Reads,
        mut f: impl FnMut(KeyRow),
    ) -> Res<()> {
        let mut last = usize::MAX;
        for (i, hash) in self.key_hashes(reads)?.into_iter().enumerate() {
            let block = i / KEY_BLOCK;
            if filter.may_have(hash) && block != last {
                last = block;
                self.keys(block..block + 1, reads, |row| {
                    if filter.may_have(hash_key(row.key)) {
                        f(row);
                    }
                })?;
            }
        }
        Ok(())
    }
}

/// One posting list, searched by value.
#[derive(Clone)]
pub struct Cursor {
    pub count: u32,
    kind: Kind,
    /// Decoded values: the whole list or one block.
    values: Vec<u32>,
    at: usize,
    /// Optional bitset (per window for dense bitmaps, per posting index for blocks)
    /// marking bigram windows that have a plain single-space occurrence.
    plain: Option<Vec<u8>>,
}

#[derive(Clone)]
enum Kind {
    Values,
    Bitmap(Vec<u8>),
    /// Encoded list and the block that `values` holds.
    Blocks(Vec<u8>, usize),
}

impl Cursor {
    pub(crate) fn from_values(values: Vec<u32>) -> Self {
        Self {
            count: values.len() as u32,
            kind: Kind::Values,
            values,
            at: 0,
            plain: None,
        }
    }

    pub(crate) fn new(count: u32, universe: u32, data: Vec<u8>) -> Option<Self> {
        Self::build(count, universe, data, None)
    }

    fn new_with_plain(count: u32, universe: u32, data: Vec<u8>, plain: Vec<u8>) -> Option<Self> {
        Self::build(count, universe, data, Some(plain))
    }

    fn build(count: u32, universe: u32, data: Vec<u8>, plain: Option<Vec<u8>>) -> Option<Self> {
        let kind = if is_dense(count, universe) {
            (data.len() >= universe as usize / 8).then_some(())?;
            Kind::Bitmap(data)
        } else {
            (data.len() > (count as usize).div_ceil(BLOCK) * 8).then_some(())?;
            Kind::Blocks(data, usize::MAX)
        };
        Some(Self {
            count,
            kind,
            values: vec![],
            at: 0,
            plain,
        })
    }

    fn block_start(data: &[u8], i: usize) -> (u32, usize) {
        let at = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().expect("4 bytes"));
        (at(i * 8), at(i * 8 + 4) as usize)
    }

    fn load(&mut self, block: usize) -> Option<()> {
        let Kind::Blocks(data, current) = &mut self.kind else {
            return Some(());
        };
        if *current != block {
            let (first, at) = Self::block_start(data, block);
            self.values.clear();
            let n = (self.count as usize - block * BLOCK).min(BLOCK);
            read_block(data.get(at..)?, first, n, &mut self.values)?;
            *current = block;
        }
        self.at = 0;
        Some(())
    }

    /// First value that is at least `v`. The outer `None` means damage.
    #[inline]
    pub fn seek(&mut self, v: u32) -> Option<Option<u32>> {
        if let Kind::Bitmap(bits) = &self.kind {
            return Some(next_bit(bits, v));
        }
        // Most searches move forward a little.
        if let (Some(&x), true) = (self.values.get(self.at), self.at > 0) {
            if self.values[self.at - 1] < v && x >= v {
                return Some(Some(x));
            }
        }
        if let Kind::Blocks(data, current) = &self.kind {
            let inside = self.values.first().is_some_and(|&x| x <= v)
                && self.values.last().is_some_and(|&x| x >= v);
            if !inside {
                let blocks = (self.count as usize).div_ceil(BLOCK);
                let (mut lo, mut hi) = (0, blocks);
                // The next block is the usual answer.
                if *current < blocks && Self::block_start(data, *current).0 <= v {
                    lo = *current;
                    if lo + 1 < blocks && Self::block_start(data, lo + 1).0 > v {
                        hi = lo + 1;
                    }
                }
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if Self::block_start(data, mid).0 <= v {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                // Block lo - 1 starts at or before v, block lo after it.
                let Some(block) = lo.checked_sub(1) else {
                    return Some(Some(Self::block_start(data, 0).0));
                };
                let after = (lo < blocks).then(|| Self::block_start(data, lo).0);
                self.load(block)?;
                if self.values.last().is_some_and(|&x| x < v) {
                    self.at = self.values.len();
                    return Some(after);
                }
            }
        }
        self.at = self.values.partition_point(|&x| x < v);
        Some(self.values.get(self.at).copied())
    }

    /// First value from `v` on whose plain-space bigram flag is set.
    pub fn seek_plain(&mut self, mut v: u32) -> Option<Option<u32>> {
        if let Kind::Bitmap(_) = &self.kind {
            let pb = self.plain.as_deref()?;
            return Some(next_bit(pb, v));
        }
        loop {
            let Some(w) = self.seek(v)? else {
                return Some(None);
            };
            let k = match &self.kind {
                Kind::Blocks(_, current) => {
                    if self.at < self.values.len() && self.values[self.at] == w {
                        *current * BLOCK + self.at
                    } else if *current != usize::MAX
                        && self.values.last().is_some_and(|&last| w > last)
                    {
                        let next_block = *current + 1;
                        self.load(next_block)?;
                        next_block * BLOCK
                    } else {
                        self.load(0)?;
                        0
                    }
                }
                _ => return None,
            };
            let pb = self.plain.as_deref()?;
            let byte = *pb.get(k / 8)?;
            if byte >> (k % 8) & 1 != 0 {
                return Some(Some(w));
            }
            let Some(next) = w.checked_add(1) else {
                return Some(None);
            };
            v = next;
        }
    }

    /// All values into `out`.
    fn rest_into(&mut self, out: &mut Vec<u32>) -> Option<()> {
        out.clear();
        let mut next = 0;
        while let Some(v) = self.seek(next)? {
            out.push(v);
            next = v + 1;
        }
        Some(())
    }
}

fn next_bit(bits: &[u8], v: u32) -> Option<u32> {
    let mut at = v as usize / 8;
    let first = bits.get(at)? >> (v % 8);
    if first > 0 {
        return Some(v + first.trailing_zeros());
    }
    at += 1;
    while let Some(chunk) = bits.get(at..at + 8) {
        let word = u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
        if word > 0 {
            return Some(at as u32 * 8 + word.trailing_zeros());
        }
        at += 8;
    }
    let i = bits.get(at..)?.iter().position(|&b| b > 0)?;
    Some((at + i) as u32 * 8 + bits[at + i].trailing_zeros())
}

/// Parts of a generation, opened on first use with clock eviction so many segments do
/// not mean unbounded open files or memory.
pub struct Shelf<T> {
    inner: Mutex<ShelfInner<T>>,
}

struct ShelfInner<T> {
    slots: Vec<(Option<Arc<T>>, bool)>,
    open: usize,
    hand: usize,
}

/// How many packs a shelf keeps open. A query that visits every part of an index with more
/// parts than this opens and decodes nearly all of them again each time, which takes four
/// times the CPU. Each open pack holds a file and about 0.5 MB, so the number leaves room for
/// 1024 other files below the process limit.
fn keep_open() -> usize {
    static KEEP: OnceLock<usize> = OnceLock::new();
    *KEEP.get_or_init(|| {
        let soft = std::fs::read_to_string("/proc/self/limits")
            .ok()
            .and_then(|s| {
                let line = s.lines().find(|l| l.starts_with("Max open files"))?;
                line.split_whitespace().nth(3)?.parse::<usize>().ok()
            })
            .unwrap_or(0);
        soft.saturating_sub(1024).clamp(400, 1 << 15)
    })
}

impl<T> Shelf<T> {
    pub fn new(n: usize) -> Self {
        Self {
            inner: Mutex::new(ShelfInner {
                slots: (0..n).map(|_| (None, false)).collect(),
                open: 0,
                hand: 0,
            }),
        }
    }

    pub fn get(&self, i: usize, open: impl FnOnce() -> Res<T>) -> Res<Arc<T>> {
        {
            let mut inner = crate::flow::lock(&self.inner);
            if let Some(v) = inner.slots[i].0.clone() {
                inner.slots[i].1 = true;
                return Ok(v);
            }
        }
        let v = Arc::new(open()?);
        let mut inner = crate::flow::lock(&self.inner);
        if let Some(existing) = inner.slots[i].0.clone() {
            inner.slots[i].1 = true;
            return Ok(existing);
        }
        let n = inner.slots.len();
        if inner.open >= keep_open() && n > 0 {
            loop {
                let h = inner.hand;
                inner.hand = (h + 1) % n;
                if inner.slots[h].0.is_some() {
                    if inner.slots[h].1 {
                        inner.slots[h].1 = false;
                    } else {
                        inner.slots[h].0 = None;
                        inner.open -= 1;
                        break;
                    }
                }
            }
        }
        inner.slots[i] = (Some(v.clone()), true);
        inner.open += 1;
        Ok(v)
    }
}
