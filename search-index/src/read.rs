//! Reads packs in verified pages and decodes their structures on demand.
use crate::{
    bits::{uniform_code, unzigzag, BitReader, Decoder, Fields, Pattern},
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
    sync::{Arc, Mutex, OnceLock},
};

/// Bounded, thread-safe cache of CRC-verified 4 KiB pack pages.
/// Never preloads whole packs: pages enter only after an explicit read passes CRC-32.
pub struct PageCache {
    shards: [Mutex<CacheShard>; 64],
}

const CACHE_SHARD_CAP: usize = 128; // 64 * 128 * 4 KiB = 32 MiB max

#[derive(Default)]
struct CacheShard {
    map: HashMap<(u64, u32), Arc<[u8]>>,
    order: VecDeque<(u64, u32)>,
}

impl Default for PageCache {
    fn default() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(CacheShard::default())),
        }
    }
}

impl PageCache {
    fn shard(&self, pack_id: u64, page: u32) -> &Mutex<CacheShard> {
        let h = pack_id
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(u64::from(page).wrapping_mul(0xd1b5_4a32_d192_ed03));
        &self.shards[((h >> 58) as usize) & 63]
    }

    pub fn get(&self, pack_id: u64, page: u32) -> Option<Arc<[u8]>> {
        crate::flow::lock(self.shard(pack_id, page))
            .map
            .get(&(pack_id, page))
            .cloned()
    }

    pub fn insert(&self, pack_id: u64, page: u32, data: Arc<[u8]>) {
        let mut s = crate::flow::lock(self.shard(pack_id, page));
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

/// Range reads needed by one query. Structures that other queries already loaded count
/// as well, so the numbers do not depend on timing.
#[derive(Default)]
pub struct Reads {
    pub count: Cell<u64>,
    pub bytes: Cell<u64>,
    /// Shared structures of the current part that were counted.
    seen: Cell<u32>,
}

impl Reads {
    pub fn add(&self, count: u64, bytes: u64) {
        self.count.set(self.count.get() + count);
        self.bytes.set(self.bytes.get() + bytes);
    }

    /// Starts work on a part.
    pub fn enter(&self, part: &Part) {
        self.seen.set(0);
        self.add(part.cost.0, part.cost.1);
    }
}

/// A verified byte range.
pub struct Span {
    buf: Vec<u8>,
    range: Range<usize>,
}

impl std::ops::Deref for Span {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[self.range.clone()]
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
    /// Checksum of every page.
    crcs: Vec<u8>,
    cache: Option<(u64, Arc<PageCache>)>,
}

impl Pack {
    pub fn open(
        path: &Path,
        want: PackRef,
        cache: Option<(u64, Arc<PageCache>)>,
        reads: &Reads,
    ) -> Res<Self> {
        let file = File::open(path).map_err(|e| format!("cannot open a pack: {e}"))?;
        if file.metadata()?.len() != want.bytes || u64::from(want.footer_len) > want.bytes {
            return Err(damaged());
        }
        // The checksum table sits before the footer. Its size follows from the total.
        let rest = want.bytes - u64::from(want.footer_len);
        let pages = rest.div_ceil(PAGE as u64 + 4);
        let table = pages * 4;
        let data = rest.checked_sub(table).ok_or_else(damaged)?;
        let mut buf = vec![0; (want.bytes - data) as usize];
        file.read_exact_at(&mut buf, data)?;
        reads.add(1, buf.len() as u64);
        let footer = buf.split_off(table as usize);
        if crc32fast::hash(&footer) != want.footer_crc {
            return Err(damaged());
        }
        let (footer, books) = Footer::parse(&footer).ok_or_else(damaged)?;
        let books = books.to_vec();
        let fine = footer.data_len() == data
            && buf
                .chunks(PAGE)
                .map(crc32fast::hash)
                .eq(footer.table_crcs.iter().copied());
        if !fine {
            return Err(damaged());
        }
        Ok(Self {
            file,
            footer,
            books,
            crcs: buf,
            cache,
        })
    }

    /// Reads part of a section.
    pub fn read(&self, s: Section, start: u64, end: u64, reads: &Reads) -> Res<Span> {
        let (base, limit) = self.footer.section(s);
        if start > end || end > limit - base {
            return Err(damaged());
        }
        let (start, end) = (base + start, base + end);
        if start == end {
            return Ok(Span {
                buf: vec![],
                range: 0..0,
            });
        }
        let page = PAGE as u64;
        let first = start / page * page;
        let last = end.next_multiple_of(page).min(self.footer.data_len());
        let first_page = (first / page) as u32;
        let num_pages = (last - first).div_ceil(page) as usize;
        let mut buf = vec![0; (last - first) as usize];
        reads.add(1, last - first);
        let crcs = self.crcs.as_chunks::<4>().0;

        if let Some((pack_id, cache)) = &self.cache {
            let mut miss_start: Option<usize> = None;
            let flush = |from: usize, to: usize, buf: &mut [u8]| -> Res<()> {
                let off = first + from as u64 * page;
                let byte_start = from * PAGE;
                let byte_end = (to * PAGE).min(buf.len());
                self.file
                    .read_exact_at(&mut buf[byte_start..byte_end], off)?;
                for p in from..to {
                    let b0 = p * PAGE;
                    let b1 = ((p + 1) * PAGE).min(buf.len());
                    let slice = &buf[b0..b1];
                    let expected = u32::from_le_bytes(crcs[first_page as usize + p]);
                    if crc32fast::hash(slice) != expected {
                        return Err(damaged());
                    }
                    cache.insert(*pack_id, first_page + p as u32, Arc::from(slice));
                }
                Ok(())
            };
            for p in 0..num_pages {
                if let Some(hit) = cache.get(*pack_id, first_page + p as u32) {
                    if let Some(from) = miss_start.take() {
                        flush(from, p, &mut buf)?;
                    }
                    let b0 = p * PAGE;
                    let b1 = ((p + 1) * PAGE).min(buf.len());
                    if hit.len() != b1 - b0 {
                        return Err(damaged());
                    }
                    buf[b0..b1].copy_from_slice(&hit);
                } else if miss_start.is_none() {
                    miss_start = Some(p);
                }
            }
            if let Some(from) = miss_start {
                flush(from, num_pages, &mut buf)?;
            }
        } else {
            self.file.read_exact_at(&mut buf, first)?;
            for (data, crc) in buf.chunks(PAGE).zip(&crcs[first_page as usize..]) {
                if crc32fast::hash(data) != u32::from_le_bytes(*crc) {
                    return Err(damaged());
                }
            }
        }
        Ok(Span {
            range: (start - first) as usize..(end - first) as usize,
            buf,
        })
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

/// Where each source starts, in words and windows.
pub struct Sources {
    pub words: Vec<u32>,
    pub windows: Vec<u32>,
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

    /// Code and length of a word.
    fn code(&self, number: u32) -> Option<(u64, u32)> {
        let class = self
            .sizes
            .iter()
            .position(|s| number.wrapping_sub(s.3) < s.0)?;
        let &(size, _, _, base) = self.sizes.get(class)?;
        let (code, len) = self.classes.code(class)?;
        let (rest, more) = uniform_code((number - base).into(), size.into());
        Some((code | rest << len, len + more))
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
const MAX_AHEAD: u64 = 256 << 10;

impl TextReader {
    pub fn new() -> Self {
        let empty = || Span {
            buf: vec![],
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
        let total = *part.sources(reads)?.words.last().ok_or_else(damaged)?;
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
        let book = &part.books()?.text;
        block
            .decode(book, &entry, data, *base, words, want)
            .ok_or_else(damaged)
    }

    /// First place in the words `range` where all of `phrase` follows.
    pub fn find(
        &mut self,
        part: &Part,
        range: Range<u32>,
        phrase: &Phrase,
        reads: &Reads,
    ) -> Res<Option<u32>> {
        let Some(last) = range
            .end
            .checked_sub(phrase.words)
            .filter(|&l| l >= range.start)
        else {
            return Ok(None);
        };
        let book = &part.books()?.text;
        let (block, unit) = (TEXT_BLOCK as u32, TEXT_UNIT as u32);
        let mut number = range.start / block;
        let units = |entry: &[u8]| text_units(entry).ok_or_else(damaged);
        let mut entry = units(self.entry(part, number, reads)?.0)?;
        // Nothing before this bit needs another look.
        let mut at = entry[(range.start % block / unit) as usize];
        loop {
            // Scan up to the end of this piece of the directory, or of the range.
            let stop = (number / DIR_PIECE * DIR_PIECE + DIR_PIECE - 1).min(last / block);
            let end = self.entry(part, stop, reads)?.1;
            let start = at / 8;
            if start >= end {
                if stop == last / block {
                    return Ok(None);
                }
                number = stop + 1;
                entry = units(self.entry(part, number, reads)?.0)?;
                continue;
            }
            // A match can go on into the following bytes.
            let tail = u64::from(phrase.len.div_ceil(8)) + 8;
            let (a, b) = part.pack.footer.section(Section::Text);
            let step = end.min(start + self.ahead.max(PAGE as u64));
            self.fill(part, start, (step + tail).min(b - a), reads)?;
            let (base, data) = &self.data;
            let (base, limit) = (base * 8, (step * 8 - base * 8) as usize);
            let Some(found) = phrase.pattern.find(data, (at - base) as usize, limit) else {
                at = step * 8;
                continue;
            };
            let found = base + found as u64;
            at = found + 1;
            // The bits are a match if a word starts there. Find the unit first.
            while number < stop {
                let next = units(self.entry(part, number + 1, reads)?.0)?;
                if next[0] > found {
                    break;
                }
                (number, entry) = (number + 1, next);
            }
            let bit = entry.iter().rfind(|&&u| u <= found).ok_or_else(damaged)?;
            // Units that a short last block lacks repeat the last one.
            let i = entry.iter().position(|u| u == bit).unwrap_or_default();
            let (mut bit, mut word) = (*bit, number * block + i as u32 * unit);
            if bit < self.data.0 * 8 {
                let (from, to) = (bit / 8, (step + tail).min(b - a));
                self.data = (from, part.pack.read(Section::Text, from, to, reads)?);
            }
            let (base, data) = (self.data.0 * 8, &self.data.1);
            while bit < found {
                bit += book
                    .word(BitReader::new(data, (bit - base) as usize).peek())
                    .1 as u64;
                word += 1;
            }
            if bit == found && word >= range.start && phrase.equals(data, (found - base) as usize) {
                return Ok((word <= last).then_some(word));
            }
        }
    }
}

/// The text codes of some words in a row.
pub struct Phrase {
    words: u32,
    /// Code and length of each word, and their total length.
    codes: Vec<(u64, u32)>,
    len: u32,
    pattern: Pattern,
}

impl Phrase {
    pub fn new(part: &Part, numbers: &[u32]) -> Res<Self> {
        let book = part.books()?;
        let mut codes = vec![];
        for &n in numbers {
            codes.push(book.text.code(n).ok_or_else(damaged)?);
        }
        let len = codes.iter().map(|c| c.1).sum();
        let mut first = (0, 0);
        for &(code, len) in &codes {
            if first.1 < 25 {
                first = (first.0 | code << first.1, (first.1 + len).min(57));
            }
        }
        Ok(Self {
            words: numbers.len() as u32,
            codes,
            len,
            pattern: Pattern::new(first.0, first.1),
        })
    }

    pub fn bits(&self) -> u32 {
        self.len
    }

    fn equals(&self, data: &[u8], mut at: usize) -> bool {
        self.codes.iter().all(|&(code, len)| {
            let same = BitReader::new(data, at).peek() & ((1 << len) - 1) == code;
            at += len as usize;
            same
        })
    }
}

/// The separators of one block: slots and ranks.
pub type GapBlock = Vec<(u32, u32)>;

pub struct Books {
    words: DictBooks,
    facets: DictBooks,
    gaps: Decoder,
    pub text: TextBook,
}

/// A term found in a dictionary.
pub struct Found {
    pub entry: Entry,
    leaf: usize,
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
        let (classes, data) = Decoder::load(&self.pack.books)?;
        let mut f = Fields(data);
        let counts = load_classes(&mut f)?;
        let mut base = 0u32;
        let mut sizes = Box::new([(0, 0, 0, u32::MAX); 256]);
        for (size, n) in sizes.iter_mut().zip(counts) {
            let k = n.max(1).ilog2();
            *size = (n, k, ((2u64 << k) - u64::from(n.max(1))) as u32, base);
            base = base.checked_add(n)?;
        }
        let (gaps, data) = Decoder::load(f.0)?;
        let (words, data) = DictBooks::load(data)?;
        let (facets, rest) = DictBooks::load(data)?;
        rest.is_empty().then_some(Books {
            words,
            facets,
            gaps,
            text: TextBook { classes, sizes },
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
            let (mut words, mut windows) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
            let (mut word, mut window) = (0u32, 0u32);
            let mut f = Fields(&span);
            for _ in 0..n {
                words.push(word);
                windows.push(window);
                let len = f
                    .varint()
                    .and_then(|v| v.try_into().ok())
                    .ok_or_else(damaged)?;
                word = word.checked_add(len).ok_or_else(damaged)?;
                window += len.div_ceil(WINDOW as u32);
            }
            words.push(word);
            windows.push(window);
            if window != self.counts().windows || !f.0.is_empty() {
                return Err(damaged());
            }
            Ok(Sources { words, windows })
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
        let dir = self.word_dir(reads)?;
        self.find(dir, word, true, reads)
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
        let books = if coded { &books.words } else { &books.facets };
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
        let book = &self.books()?.text;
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
        for number in first..=found.leaf {
            let at = (dir.range(number).0 - start) as usize;
            let data = span.get(at..).ok_or_else(damaged)?;
            let mut leaf = Leaf::new(
                &self.books()?.words,
                data,
                self.terms_in(number, true),
                true,
            );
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
        let book = &self.books()?.text;
        let dir = self.pack.all(Section::TextDir, reads)?;
        let span = self.pack.all(Section::Text, reads)?;
        let total = *self.sources(reads)?.words.last().ok_or_else(damaged)? as usize;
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
        let books = self.books().ok()?;
        let mut bits = BitReader::new(data, 0);
        let (k, n) = (bits.get(8) as u32, bits.get(16));
        if k > 32 {
            return None;
        }
        let mut next = u64::from(block) * GAP_BLOCK as u64;
        for _ in 0..n {
            let slot = next + bits.rice(k);
            next = slot + 1;
            let symbol = books.gaps.get(&mut bits) as u32;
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
        let books = if coded { &books.words } else { &books.facets };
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
        let book = &self.books()?.text;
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
pub struct Cursor {
    pub count: u32,
    kind: Kind,
    /// Decoded values: the whole list or one block.
    values: Vec<u32>,
    at: usize,
}

enum Kind {
    Values,
    Bitmap(Vec<u8>),
    /// Encoded list and the block that `values` holds.
    Blocks(Vec<u8>, usize),
}

impl Cursor {
    fn from_values(values: Vec<u32>) -> Self {
        Self {
            count: values.len() as u32,
            kind: Kind::Values,
            values,
            at: 0,
        }
    }

    fn new(count: u32, universe: u32, data: Vec<u8>) -> Option<Self> {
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

const KEEP_OPEN: usize = 400;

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
        if inner.open >= KEEP_OPEN && n > 0 {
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
