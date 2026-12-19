//! The pack container and its dictionary. See FORMAT.md for the byte layout.
use crate::bits::{
    put_varint, rice_k, uniform_code, BitReader, BitWriter, Decoder, Fields, Huffman,
};

pub const PAGE: usize = 4096;
pub const MAGIC: &[u8; 8] = b"mailpk03";
/// Number of most frequent words indexed in the adjacent-pair (bigram) index and footer.
pub const TOP_WORDS: usize = 32;
/// Most frequent words whose adjacent pairs have their own posting lists.
pub const PAIR_WORDS: usize = 512;
/// Pairs with at most this many windows keep them in their row.
pub const PAIR_INLINE: u32 = 4;

/// Sections in file order.
#[derive(Clone, Copy)]
pub enum Section {
    Docs,
    Sources,
    Text,
    TextDir,
    Gaps,
    GapDir,
    GapNames,
    Words,
    WordDir,
    WordLists,
    WordMarks,
    BigramDir,
    Bigrams,
    PairWords,
    PairRows,
    PairLists,
    Facets,
    FacetDir,
    FacetLists,
    Cards,
    CardDir,
    Keys,
    KeyDir,
    KeyHashes,
}
pub const SECTIONS: usize = Section::KeyHashes as usize + 1;

/// Numbers every reader needs.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Counts {
    pub docs: u32,
    pub attachments: u32,
    pub tombstones: u32,
    pub words: u32,
    pub facets: u32,
    pub windows: u32,
}

/// Appends sections to one buffer.
pub struct PackWriter {
    pub out: Vec<u8>,
    ends: [u64; SECTIONS],
}

pub struct Finished {
    pub bytes: Vec<u8>,
    pub footer_len: u32,
    pub footer_crc: u32,
}

impl PackWriter {
    pub fn new(capacity: usize) -> Self {
        let mut out = Vec::with_capacity(capacity);
        out.extend_from_slice(MAGIC);
        Self {
            out,
            ends: [0; SECTIONS],
        }
    }

    /// Ends a section. Sections end in order.
    pub fn end(&mut self, section: Section) {
        self.ends[section as usize] = self.out.len() as u64;
    }

    pub fn add(&mut self, section: Section, data: &[u8]) {
        self.out.extend_from_slice(data);
        self.end(section);
    }

    pub fn add_u32(&mut self, section: Section, data: &[u32]) {
        self.out.extend(data.iter().flat_map(|v| v.to_le_bytes()));
        self.end(section);
    }

    /// Adds the page checksums and the footer.
    pub fn finish(mut self, counts: Counts, books: &[u8]) -> Finished {
        let table: Vec<u8> = self
            .out
            .chunks(PAGE)
            .flat_map(|p| crc32fast::hash(p).to_le_bytes())
            .collect();
        self.out.extend_from_slice(&table);
        let start = self.out.len();
        for n in [
            counts.docs,
            counts.attachments,
            counts.tombstones,
            counts.words,
            counts.facets,
            counts.windows,
        ] {
            self.out.extend(n.to_le_bytes());
        }
        self.out
            .extend(self.ends.iter().flat_map(|e| e.to_le_bytes()));
        self.out.extend(
            table
                .chunks(PAGE)
                .flat_map(|p| crc32fast::hash(p).to_le_bytes()),
        );
        self.out.extend_from_slice(books);
        Finished {
            footer_len: (self.out.len() - start) as u32,
            footer_crc: crc32fast::hash(&self.out[start..]),
            bytes: self.out,
        }
    }
}

/// The parsed start of a footer.
pub struct Footer {
    pub counts: Counts,
    pub ends: [u64; SECTIONS],
    /// Checksums of the pages of the checksum table.
    pub table_crcs: Vec<u32>,
}

impl Footer {
    /// Returns the footer and the code books after it.
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8])> {
        let mut f = Fields(data);
        let counts = Counts {
            docs: f.u32()?,
            attachments: f.u32()?,
            tombstones: f.u32()?,
            words: f.u32()?,
            facets: f.u32()?,
            windows: f.u32()?,
        };
        let mut ends = [0; SECTIONS];
        let mut last = MAGIC.len() as u64;
        for e in &mut ends {
            *e = f.u64()?;
            if *e < last {
                return None;
            }
            last = *e;
        }
        let pages = last.div_ceil(PAGE as u64);
        let table = (pages * 4).div_ceil(PAGE as u64) as usize;
        let table_crcs = f.take(table.checked_mul(4)?)?;
        let table_crcs = table_crcs
            .as_chunks()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        Some((
            Self {
                counts,
                ends,
                table_crcs,
            },
            f.0,
        ))
    }

    /// Byte range of a section.
    pub fn section(&self, s: Section) -> (u64, u64) {
        let i = s as usize;
        let start = if i == 0 {
            MAGIC.len() as u64
        } else {
            self.ends[i - 1]
        };
        (start, self.ends[i])
    }

    pub fn data_len(&self) -> u64 {
        self.ends[SECTIONS - 1]
    }
}

// Term classes ---------------------------------------------------------------

/// Classes below this depend on the number of postings, others on the word count.
pub const HOT: usize = 80;
pub const CLASSES: usize = HOT + 128;
/// Terms with more postings have a list outside the dictionary.
pub const INLINE: u32 = 64;
pub const LEAF: usize = 128;
/// Leaves between two checkpoints of class counts.
pub const MARK: usize = 16;
pub const BLOCK: usize = 256;

/// Class of a posting count, the number of extra bits and their value.
#[inline(always)]
pub fn count_class(n: u32) -> (usize, u32, u64) {
    if n < 8 {
        return (n as usize - 1, 0, 0);
    }
    let b = n.ilog2();
    let half = n >> (b - 1) & 1;
    let class = 7 + (b as usize - 3) * 2 + half as usize;
    (class, b - 1, u64::from(n & ((1 << (b - 1)) - 1)))
}

/// Smallest count of a class and its number of extra bits.
#[inline(always)]
pub fn class_count(class: usize) -> (u32, u32) {
    if class < 7 {
        return (class as u32 + 1, 0);
    }
    let b = ((class - 7) / 2 + 3).min(31) as u32;
    let half = (class as u32 - 7) & 1;
    (1 << b | half << (b - 1), b - 1)
}

/// Whether a word occurs in so many windows that its class follows its word count.
pub fn is_hot(postings: u32, windows: u32) -> bool {
    postings > INLINE && postings >= windows / 16
}

/// Class of a hot word, in quarter octaves.
pub fn hot_class(count: u32) -> usize {
    let b = count.max(4).ilog2();
    HOT + b as usize * 4 + (count.max(4) >> (b - 2) & 3) as usize
}

// Dictionary writer ----------------------------------------------------------

/// Sorted terms with their postings.
pub struct Entries<'a, F> {
    /// All terms one after the other, then `PAD` more bytes.
    pub bytes: &'a [u8],
    /// End of each term.
    pub ends: &'a [u32],
    /// Start and length of each list in `postings`.
    pub lists: &'a [(u32, u32)],
    /// Each list is sorted, without repeats and not empty.
    pub postings: &'a [u32],
    /// Postings of a term are below this.
    pub universe: F,
    /// Class and number within the class in the text code. Empty without text.
    pub tokens: &'a [(u32, u32)],
}

/// Lets any term be compared sixteen bytes at a time.
pub const PAD: usize = 16;

#[derive(Default)]
pub struct DictWriter {
    pub leaves: BitWriter,
    pub lists: BitWriter,
    /// Leaf offset and end of the separator, then all separators.
    pub dir: Vec<u32>,
    pub separators: Vec<u8>,
    /// Class counts before every sixteenth leaf.
    pub marks: Vec<u32>,
    pub books: Vec<u8>,
    /// Shared bytes of each term.
    cuts: Vec<u32>,
    /// Scratch buffers reused across outside lists.
    list_buf: BitWriter,
    list_table: Vec<(u32, u32)>,
    bitmap: Vec<u32>,
    /// Offset and byte length in `WordLists` for each top word with an outside list.
    pub top_lists: [(u64, u64); TOP_WORDS],
}

const ESCAPE: u32 = 31;

/// Four byte classes for order-1 dictionary byte coding:
/// 0 = start/other/non-ASCII, 1 = ASCII vowel, 2 = ASCII consonant, 3 = ASCII digit.
#[inline(always)]
fn byte_class(b: u8) -> usize {
    match b {
        b'a' | b'e' | b'i' | b'o' | b'u' => 1,
        b'b'..=b'z' => 2,
        b'0'..=b'9' => 3,
        _ => 0,
    }
}

/// Length of the common start of the terms `a..b` and `b..c`.
#[inline(always)]
fn shared(bytes: &[u8], a: usize, b: usize, c: usize) -> usize {
    let at = |i: usize| u128::from_le_bytes(*bytes[i..].first_chunk().expect("padding"));
    let x = at(a) ^ at(b);
    let least = (b - a).min(c - b);
    let same = x.trailing_zeros() as usize / 8;
    if same < 16 || least <= 16 {
        return same.min(least);
    }
    let (a, b) = (&bytes[a..a + least], &bytes[b..b + least]);
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

impl DictWriter {
    pub fn write<F: Fn(&[u8]) -> u32>(
        &mut self,
        e: &Entries<F>,
        classes: &[u32; CLASSES],
        top_slots: &[u8],
    ) {
        self.lists.clear();
        self.dir.clear();
        self.separators.clear();
        self.marks.clear();
        self.books.clear();
        self.cuts.clear();
        self.top_lists = [(0, 0); TOP_WORDS];
        let n = e.ends.len();
        let (mut heads, mut tails, mut counts) = ([0; 32], [0; 32], [0; HOT]);
        // Every byte gets a code in every context, so a sample of a large dictionary suffices.
        let mut bytes = [[1u64; 256]; 4];
        let sample = if n > 1 << 14 { 4 } else { 1 };
        let (mut last, mut start) = (0, 0);
        for (i, (&end, list)) in e.ends.iter().zip(e.lists).enumerate() {
            let end = end as usize;
            let mut keep = shared(e.bytes, last, start, end);
            if i % LEAF == 0 {
                let cut = if i == 0 {
                    start
                } else {
                    end.min(start + keep + 1)
                };
                self.separators.extend(&e.bytes[start..cut]);
                self.dir.extend([0, self.separators.len() as u32]);
                keep = 0;
            }
            self.cuts.push(keep as u32);
            heads[keep.min(ESCAPE as usize)] += 1;
            tails[(end - start - keep).min(ESCAPE as usize)] += 1;
            if (i / LEAF).is_multiple_of(sample) {
                let mut ctx = if keep > 0 {
                    byte_class(e.bytes[start + keep - 1])
                } else {
                    0
                };
                for &b in &e.bytes[start + keep..end] {
                    bytes[ctx][b as usize] += 16;
                    ctx = byte_class(b);
                }
            }
            counts[count_class(list.1).0] += 1;
            (last, start) = (start, end);
        }
        let heads = Huffman::new(&heads);
        let tails = Huffman::new(&tails);
        let byte_books: [Huffman; 4] = std::array::from_fn(|c| Huffman::new(&bytes[c]));
        let counts = Huffman::new(&counts);
        heads.save(&mut self.books);
        tails.save(&mut self.books);
        for book in &byte_books {
            book.save(&mut self.books);
        }
        counts.save(&mut self.books);
        // Flat L1-resident lookup tables (4 KiB total): code in low 16 bits, len in high 16.
        let byte_codes: [[u32; 256]; 4] = std::array::from_fn(|c| {
            std::array::from_fn(|b| {
                let (code, len) = byte_books[c].code(b);
                code as u32 | (len << 16)
            })
        });
        let used: Vec<usize> = (0..HOT).filter(|&c| classes[c] > 0).collect();
        let mut seen = [0u32; HOT];
        // A local writer can live in registers.
        let mut out = std::mem::take(&mut self.leaves);
        out.clear();
        let mut rice = [(0, 0); INLINE as usize + 1];
        let mut start = 0;
        for (i, (&end, list)) in e.ends.iter().zip(e.lists).enumerate() {
            if i % LEAF == 0 {
                let leaf = i / LEAF;
                self.dir[leaf * 2] = out.align() as u32;
                out.put(self.lists.align() as u64, 40);
                if leaf.is_multiple_of(MARK) {
                    self.marks.extend(used.iter().map(|&c| seen[c]));
                }
            }
            let term = &e.bytes[start..end as usize];
            start = end as usize;
            let keep = self.cuts[i];
            let new = &term[keep as usize..];
            let tail = new.len() as u32;
            let (head_code, head_len) = heads.code(keep.min(ESCAPE) as usize);
            let (tail_code, tail_len) = tails.code(tail.min(ESCAPE) as usize);
            if keep.max(tail) < ESCAPE {
                out.put(head_code | tail_code << head_len, head_len + tail_len);
            } else {
                for (code, len, v) in [(head_code, head_len, keep), (tail_code, tail_len, tail)] {
                    out.put(code, len);
                    if v >= ESCAPE {
                        out.put(u64::from(v - ESCAPE), 32);
                    }
                }
            }
            let mut ctx = if keep > 0 {
                byte_class(term[keep as usize - 1])
            } else {
                0
            };
            for four in new.chunks(4) {
                let (mut acc, mut used) = (0, 0);
                for &b in four {
                    let entry = byte_codes[ctx][b as usize];
                    let code = u64::from(entry & 0xffff);
                    let len = entry >> 16;
                    acc |= code << used;
                    used += len;
                    ctx = byte_class(b);
                }
                out.put(acc, used);
            }
            let count = list.1;
            let (class, extra, rest) = count_class(count);
            let (code, len) = counts.code(class);
            let universe = (e.universe)(term);
            if count == 1 {
                let (value, more) = uniform_code(list.0.into(), universe.into());
                out.put(code | value << len, len + more);
            } else {
                out.put(code | rest << len, len + extra);
                let postings = &e.postings[list.0 as usize..][..count as usize];
                if count <= INLINE {
                    let known = &mut rice[count as usize];
                    if known.0 != universe {
                        *known = (universe, rice_k(universe.into(), count.into()));
                    }
                    let mut next = 0;
                    for &p in postings {
                        out.rice(u64::from(p - next), known.1);
                        next = p + 1;
                    }
                }
            }
            if let Some(&(class, index)) = e.tokens.get(i) {
                let class = class as usize;
                if count > INLINE {
                    out.put((class.max(HOT) - HOT) as u64, 8);
                    out.put(index.into(), 32);
                }
                if class < HOT {
                    seen[class] += 1;
                }
            }
            if count > INLINE {
                let postings = &e.postings[list.0 as usize..][..count as usize];
                let start = self.lists.align();
                write_list(
                    &mut self.lists,
                    postings,
                    universe,
                    &mut self.list_buf,
                    &mut self.list_table,
                    &mut self.bitmap,
                );
                let list_len = (self.lists.align() - start) as u64;
                out.put(list_len, 40);
                if let Some(&slot) = top_slots.get(i) {
                    if (slot as usize) < TOP_WORDS {
                        self.top_lists[slot as usize] = (start as u64, list_len);
                    }
                }
            }
        }
        out.align();
        self.leaves = out;
        self.lists.align();
    }

    /// Encodes a single posting list into `out`, reusing internal scratch buffers.
    pub fn write_posting_list(&mut self, out: &mut BitWriter, postings: &[u32], universe: u32) {
        write_list(
            out,
            postings,
            universe,
            &mut self.list_buf,
            &mut self.list_table,
            &mut self.bitmap,
        );
    }

    /// Adds the three or four sections of the dictionary.
    pub fn save(&mut self, out: &mut PackWriter, at: [Section; 3]) {
        out.add(at[0], self.leaves.bytes());
        out.out
            .extend(self.dir.iter().flat_map(|v| v.to_le_bytes()));
        out.add(at[1], &self.separators);
        out.add(at[2], self.lists.bytes());
    }
}

/// Whether a list is stored as a bitmap: no Rice code would be smaller.
pub fn is_dense(count: u32, universe: u32) -> bool {
    count >= universe / 3
}

/// A bitmap, or blocks of Rice-coded gaps behind a table of first values and offsets.
fn write_list(
    out: &mut BitWriter,
    postings: &[u32],
    universe: u32,
    buf: &mut BitWriter,
    table: &mut Vec<(u32, u32)>,
    bitmap: &mut Vec<u32>,
) {
    out.align();
    if is_dense(postings.len() as u32, universe) {
        let words = (universe as usize).div_ceil(32);
        bitmap.clear();
        bitmap.resize(words, 0);
        for &p in postings {
            bitmap[(p >> 5) as usize] |= 1u32 << (p & 31);
        }
        out.reserve(words * 4);
        for &w in bitmap.iter() {
            out.put(u64::from(w), 32);
        }
        return;
    }
    buf.clear();
    table.clear();
    for b in postings.chunks(BLOCK) {
        let off = buf.align() as u32;
        table.push((b[0], off));
        let span = u64::from(b[b.len() - 1] - b[0]) + 1;
        let k = rice_k(span, b.len() as u64);
        buf.put(k.into(), 8);
        let mut prev = b[0];
        for &v in &b[1..] {
            buf.rice(u64::from(v - prev - 1), k);
            prev = v;
        }
    }
    let body = buf.bytes();
    let header = (table.len() * 8) as u32;
    out.reserve(header as usize + body.len());
    for &(first, off) in table.iter() {
        out.put(first.into(), 32);
        out.put(u64::from(header + off), 32);
    }
    out.extend_bytes(body);
}

/// Values of block `data`, whose first value is `first`.
pub fn read_block(data: &[u8], first: u32, count: usize, out: &mut Vec<u32>) -> Option<()> {
    let k = u32::from(*data.first()?);
    if k > 32 {
        return None;
    }
    let mut bits = BitReader::new(data, 8);
    let mut v = u64::from(first);
    out.push(first);
    for _ in 1..count {
        v += bits.rice(k) + 1;
        out.push(v as u32);
    }
    (!bits.over() && v <= u32::MAX.into()).then_some(())
}

// Dictionary reader ----------------------------------------------------------

pub struct DictBooks {
    heads: Decoder,
    tails: Decoder,
    bytes: [Decoder; 4],
    counts: Decoder,
}

impl DictBooks {
    /// Splits off the serialized bytes of a dictionary's 7 Huffman books without decoding them.
    pub fn split(data: &[u8]) -> Option<(&[u8], &[u8])> {
        let mut rest = data;
        for _ in 0..7 {
            let (_, next) = Decoder::split(rest)?;
            rest = next;
        }
        data.split_at_checked(data.len() - rest.len())
    }

    pub fn load(data: &[u8]) -> Option<(Self, &[u8])> {
        let (heads, data) = Decoder::load(data)?;
        let (tails, data) = Decoder::load(data)?;
        let (b0, data) = Decoder::load(data)?;
        let (b1, data) = Decoder::load(data)?;
        let (b2, data) = Decoder::load(data)?;
        let (b3, data) = Decoder::load(data)?;
        let (counts, data) = Decoder::load(data)?;
        Some((
            Self {
                heads,
                tails,
                bytes: [b0, b1, b2, b3],
                counts,
            },
            data,
        ))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum List {
    Inline(Vec<u32>),
    /// Offset and length in the list section.
    Outside(u64, u64),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub count: u32,
    /// Class in the text code.
    pub class: usize,
    /// Number within the class, when stored.
    pub index: Option<u32>,
    pub list: List,
}

/// Decodes the terms of one leaf in order.
pub struct Leaf<'a> {
    books: &'a DictBooks,
    bits: BitReader<'a>,
    left: usize,
    coded: bool,
    lists_at: u64,
    /// The current term, then at least `PAD` zeros.
    term: Vec<u8>,
    len: usize,
    pub values: Vec<u32>,
}

impl<'a> Leaf<'a> {
    pub fn new(books: &'a DictBooks, data: &'a [u8], terms: usize, coded: bool) -> Self {
        let mut bits = BitReader::new(data, 0);
        let lists_at = bits.get(40);
        Self {
            books,
            bits,
            left: terms,
            coded,
            lists_at,
            term: vec![0; 64],
            len: 0,
            values: vec![],
        }
    }

    pub fn term(&self) -> &[u8] {
        &self.term[..self.len]
    }

    /// The first sixteen bytes of the term, with zeros after a shorter one.
    pub fn start(&self) -> &[u8; PAD] {
        self.term.first_chunk().expect("padding")
    }

    /// Moves to the next term. Its inline postings are left in `values`.
    /// The outer `None` means damage, the inner one the end.
    pub fn next(&mut self, universe: impl Fn(&[u8]) -> u32) -> Option<Option<Entry>> {
        if self.left == 0 {
            return Some(None);
        }
        self.left -= 1;
        let bits = &mut self.bits;
        let mut size = |book: &Decoder| {
            let v = book.get(bits);
            if v < ESCAPE as usize {
                v
            } else {
                v + bits.get(32) as usize
            }
        };
        let (keep, new) = (size(&self.books.heads), size(&self.books.tails));
        // Every byte has at least one bit, so this also limits the size of a term.
        if keep > self.len || new > self.bits.left() {
            return None;
        }
        self.len = keep + new;
        if self.term.len() < self.len + PAD {
            self.term.resize(self.len + PAD, 0);
        }
        let mut ctx = if keep > 0 {
            byte_class(self.term[keep - 1])
        } else {
            0
        };
        let (term, pad) = self.term[keep..].split_at_mut(new);
        for four in term.chunks_mut(4) {
            let mut word = self.bits.peek();
            let mut used = 0;
            for b in four {
                let (byte, len) = self.books.bytes[ctx].look(word);
                *b = byte as u8;
                ctx = byte_class(*b);
                word >>= len;
                used += len;
            }
            self.bits.skip(used);
        }
        pad[..PAD].fill(0);
        let class = self.books.counts.get(&mut self.bits);
        if class >= HOT {
            return None;
        }
        let (base, extra) = class_count(class);
        let count = base | self.bits.get(extra) as u32;
        let universe = u64::from(universe(self.term()));
        let mut entry = Entry {
            count,
            class,
            index: None,
            list: List::Inline(vec![]),
        };
        self.values.clear();
        if count == 1 {
            self.values.push(self.bits.uniform(universe) as u32);
        } else if count <= INLINE {
            let k = rice_k(universe, count.into());
            let mut next = 0;
            for _ in 0..count {
                let v = next + self.bits.rice(k);
                self.values.push(v as u32);
                next = v + 1;
            }
            if next > universe {
                return None;
            }
        } else {
            if self.coded {
                let hot = self.bits.get(8) as usize;
                if hot > 0 {
                    entry.class = HOT + hot;
                }
                entry.index = Some(self.bits.get(32) as u32);
            }
            let len = self.bits.get(40);
            entry.list = List::Outside(self.lists_at, len);
            self.lists_at += len;
        }
        (!self.bits.over()).then_some(Some(entry))
    }
}

/// First bytes of each leaf, for finding the leaf of a term.
pub struct Directory {
    data: Vec<u8>,
    leaves: usize,
    leaves_len: u64,
}

impl Directory {
    pub fn new(data: Vec<u8>, terms: u32, leaves_len: u64) -> Option<Self> {
        let leaves = (terms as usize).div_ceil(LEAF);
        (data.len() >= leaves * 8).then_some(Self {
            data,
            leaves,
            leaves_len,
        })
    }

    pub fn len(&self) -> usize {
        self.leaves
    }

    fn number(&self, i: usize) -> usize {
        let b = self.data[i * 4..i * 4 + 4].try_into().expect("4 bytes");
        u32::from_le_bytes(b) as usize
    }

    /// Byte range of a leaf in its section.
    pub fn range(&self, leaf: usize) -> (u64, u64) {
        let end = if leaf + 1 < self.leaves {
            self.number(leaf * 2 + 2) as u64
        } else {
            self.leaves_len
        };
        (self.number(leaf * 2) as u64, end)
    }

    /// The only leaf that can hold `term`.
    pub fn find(&self, term: &[u8]) -> Option<usize> {
        let names = &self.data[self.leaves * 8..];
        let (mut lo, mut hi) = (0, self.leaves);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let start = if mid == 0 {
                0
            } else {
                self.number(mid * 2 - 1)
            };
            if names.get(start..self.number(mid * 2 + 1))? <= term {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }
}

/// Class sizes of the text code.
pub fn save_classes(classes: &[u32; CLASSES], out: &mut Vec<u8>) {
    classes.iter().for_each(|&n| put_varint(out, n.into()));
}

pub fn load_classes(f: &mut Fields) -> Option<[u32; CLASSES]> {
    let mut classes = [0; CLASSES];
    for c in &mut classes {
        *c = f.varint()?.try_into().ok()?;
    }
    Some(classes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_round_trip() {
        for n in (1..5000).chain([u32::MAX, 1 << 31, (1 << 31) - 1, 99_999]) {
            let (class, extra, rest) = count_class(n);
            assert!(class < HOT);
            assert_eq!(
                (class_count(class).0 | rest as u32, class_count(class).1),
                (n, extra)
            );
            assert!(hot_class(n) > HOT && hot_class(n) < CLASSES);
        }
    }

    #[test]
    fn dictionary_round_trip() {
        let mut terms: Vec<(Vec<u8>, Vec<u32>)> = (0..1000u32)
            .map(|i| {
                let step = [1, 2, 7, 1000, 99_991][i as usize % 5];
                let word = format!("{}{}", i * 7919 % 1000, "x".repeat(i as usize % 90));
                (word.into_bytes(), (i % 9..100_000).step_by(step).collect())
            })
            .collect();
        terms.sort();
        let (mut bytes, mut ends, mut lists, mut postings) = (vec![], vec![], vec![], vec![]);
        for (term, list) in &terms {
            bytes.extend(term);
            ends.push(bytes.len() as u32);
            if list.len() == 1 {
                lists.push((list[0], 1));
            } else {
                lists.push((postings.len() as u32, list.len() as u32));
                postings.extend(list);
            }
        }
        bytes.extend([0; PAD]);
        let entries = Entries {
            bytes: &bytes,
            ends: &ends,
            lists: &lists,
            postings: &postings,
            universe: |_: &[u8]| 100_000,
            tokens: &[],
        };
        let mut w = DictWriter::default();
        w.write(&entries, &[0; CLASSES], &[]);
        let (books, rest) = DictBooks::load(&w.books).unwrap();
        assert!(rest.is_empty());
        let leaves = w.leaves.bytes().to_vec();
        let mut dir: Vec<u8> = w.dir.iter().flat_map(|v| v.to_le_bytes()).collect();
        dir.extend_from_slice(&w.separators);
        let dir = Directory::new(dir, 1000, leaves.len() as u64).unwrap();
        let data = w.lists.bytes();
        for (term, want) in &terms {
            let (a, b) = dir.range(dir.find(term).unwrap());
            let mut leaf = Leaf::new(&books, &leaves[a as usize..b as usize], LEAF, false);
            let entry = loop {
                let entry = leaf
                    .next(|_| 100_000)
                    .unwrap()
                    .expect("term is in this leaf");
                if leaf.term() == *term {
                    break entry;
                }
            };
            assert_eq!(entry.count as usize, want.len());
            let List::Outside(at, len) = entry.list else {
                assert_eq!(leaf.values, *want);
                continue;
            };
            let data = &data[at as usize..(at + len) as usize];
            let mut got = vec![];
            if is_dense(entry.count, 100_000) {
                got.extend((0..100_000).filter(|&i| data[i as usize / 8] >> (i % 8) & 1 == 1));
            } else {
                let mut f = Fields(data);
                let table: Vec<(u32, u32)> = (0..want.len().div_ceil(BLOCK))
                    .map(|_| (f.u32().unwrap(), f.u32().unwrap()))
                    .collect();
                for (i, &(first, at)) in table.iter().enumerate() {
                    let n = (want.len() - i * BLOCK).min(BLOCK);
                    read_block(&data[at as usize..], first, n, &mut got).unwrap();
                }
            }
            assert_eq!(got, *want);
        }
        assert!(dir.find(b"").is_some());
    }
}
