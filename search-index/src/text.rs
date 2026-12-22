//! Text analysis: normalisation, words, word ids and the separators between words.
use crate::tables::{FOLD, FOLD_MORE, RUNS};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub const UNICODE: &str = "16.0.0";

const WORD: u8 = 1;
const FOLDS: u8 = 2;
const COMPLEX: u8 = 4;

/// Flags of every code point as a two-level table.
struct Classes {
    pages: Vec<u16>,
    flags: Vec<[u8; 256]>,
}

static CLASSES: LazyLock<Classes> = LazyLock::new(|| {
    let (mut pages, mut flags) = (Vec::with_capacity(0x1100), Vec::<[u8; 256]>::new());
    let mut run = 0;
    for page in 0..0x1100u32 {
        let mut block = [0; 256];
        for (i, b) in block.iter_mut().enumerate() {
            let c = page << 8 | i as u32;
            while RUNS.get(run + 1).is_some_and(|r| r >> 3 <= c) {
                run += 1;
            }
            *b = (RUNS[run] & 7) as u8;
        }
        // Most pages repeat the one before.
        if flags.last() != Some(&block) {
            flags.push(block);
        }
        pages.push(flags.len() as u16 - 1);
    }
    Classes { pages, flags }
});

#[inline(always)]
fn class(table: &Classes, c: char) -> u8 {
    let c = c as usize;
    table.flags[table.pages[c >> 8] as usize][c & 255]
}

/// Finds where a text goes over a number of words. Counts words of the text as given,
/// before normalisation. Chunks may split a word.
pub struct WordLimit {
    left: usize,
    in_word: bool,
}

impl WordLimit {
    pub fn new(words: usize) -> Self {
        Self {
            left: words,
            in_word: false,
        }
    }

    /// Byte at which the first word too many starts in the next chunk, if it is there.
    pub fn cut(&mut self, chunk: &str) -> Option<usize> {
        for (at, c) in chunk.char_indices() {
            let word = is_word(c);
            if word && !self.in_word {
                if self.left == 0 {
                    return Some(at);
                }
                self.left -= 1;
            }
            self.in_word = word;
        }
        None
    }
}

#[inline(always)]
fn is_word(c: char) -> bool {
    class(&CLASSES, c) & WORD > 0
}

fn is_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | '\x1c'..=' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// Calls `out` with the full default case folding of `c`.
#[inline]
fn fold(c: char, mut out: impl FnMut(char)) {
    let v = c as u32;
    if let Ok(i) = FOLD_MORE.binary_search_by_key(&v, |f| f.0) {
        let more = FOLD_MORE[i].1.into_iter().filter(|&c| c > 0);
        return more.filter_map(char::from_u32).for_each(out);
    }
    let i = FOLD.partition_point(|f| f.0 <= v);
    match i.checked_sub(1).map(|i| FOLD[i]) {
        Some((first, last, step, distance)) if v <= last && (v - first).is_multiple_of(step) => {
            out(char::from_u32(v.wrapping_add_signed(distance)).unwrap_or(c))
        }
        _ => out(c),
    }
}

/// NFC, case folding, NFC.
pub fn folded(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    s.nfc().for_each(|c| fold(c, |c| out.push(c)));
    out.nfc().collect()
}

/// Normalised bytes and where words start and end in them. Whitespace is not collapsed
/// yet.
#[derive(Default)]
pub struct Normal {
    pub bytes: Vec<u8>,
    len: usize,
    /// Starts and ends of words, alternating, in the first `count` places.
    edges: Vec<u32>,
    count: usize,
    /// Words that do not follow the word before after a single space, in the first
    /// `odd_count` places.
    odd: Vec<u32>,
    odd_count: usize,
    /// One bit per byte that tells whether it is part of a word.
    words: Vec<u64>,
    acc: u64,
    used: u32,
}

/// Bytes after the end that are always zero, so a word can be read as 16 bytes.
const PAD: usize = 16;

impl Normal {
    /// Replaces the content. `input` must be a whole source or a part of one that
    /// starts at a character with no effect on normalisation before it.
    pub fn set(&mut self, input: &str) {
        if input.is_ascii() {
            let need = input.len() + PAD;
            if self.bytes.len() < need {
                self.bytes.resize(need, 0);
            }
            self.len = input.len();
            self.make_room(input.len());
            let (out, rest) = self.bytes.split_at_mut(input.len());
            let found = ascii(input.as_bytes(), out, &mut self.edges, &mut self.odd);
            (self.count, self.odd_count) = found;
            rest[..PAD].fill(0);
            return;
        }
        self.bytes.clear();
        self.words.clear();
        (self.acc, self.used) = (0, 0);
        self.any(input);
        self.words.push(self.acc);
        let len = self.bytes.len();
        self.len = len;
        self.bytes.extend([0; PAD]);
        self.make_room(len);
        let mut scan = Scan::default();
        for (&mask, bytes) in self.words.iter().zip(self.bytes[..len + PAD].chunks(64)) {
            scan.add(mask, spaces(bytes), &mut self.edges, &mut self.odd);
        }
        (self.count, self.odd_count) = scan.finish(len, &mut self.edges);
    }

    /// Every byte can be an edge, and edges are written in groups.
    fn make_room(&mut self, len: usize) {
        if self.edges.len() < len + 80 {
            // Fresh zeroed memory is not touched, so the rarely used rest costs nothing.
            self.edges = vec![0; len + 80];
            self.odd = vec![0; len / 2 + 80];
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Starts and ends of words.
    pub fn spans(&self) -> &[[u32; 2]] {
        self.edges[..self.count].as_chunks().0
    }

    /// Numbers of the words behind an unusual separator, and perhaps of the first word.
    fn odd(&self) -> &[u32] {
        &self.odd[..self.odd_count]
    }

    #[inline(always)]
    fn mark(&mut self, bits: u64, len: u32) {
        self.acc |= bits << self.used;
        self.used += len;
        if self.used >= 64 {
            self.words.push(self.acc);
            self.used -= 64;
            self.acc = if self.used == 0 {
                0
            } else {
                bits >> (len - self.used)
            };
        }
    }

    #[inline(always)]
    fn push(&mut self, c: char, word: bool) {
        let mut buf = [0; 4];
        let s = c.encode_utf8(&mut buf).as_bytes();
        self.bytes.extend_from_slice(s);
        self.mark(if word { (1 << s.len()) - 1 } else { 0 }, s.len() as u32);
    }

    fn any(&mut self, input: &str) {
        let table = &*CLASSES;
        let bytes = input.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            // Sixteen ASCII bytes, unless what follows may change the last one.
            if let Some(chunk) = bytes[at..].first_chunk::<16>() {
                if chunk.is_ascii() && bytes.get(at + 16).is_none_or(u8::is_ascii) {
                    let mut out = [0; 16];
                    let mask = lower16(chunk, &mut out);
                    self.bytes.extend_from_slice(&out);
                    self.mark(u64::from(mask), 16);
                    at += 16;
                    continue;
                }
            }
            let end = (at + 16).min(bytes.len());
            while at < end {
                at += self.next(table, &input[at..]);
            }
        }
    }

    /// Takes one character, or a run whose characters may affect each other.
    #[inline(always)]
    fn next(&mut self, table: &Classes, input: &str) -> usize {
        let mut rest = input.chars();
        let Some(c) = rest.next() else { return 0 };
        let flags = class(table, c);
        let after = rest.clone().next().map_or(0, |c| class(table, c));
        if (flags | after) & COMPLEX == 0 {
            if flags & FOLDS == 0 {
                self.push(c, flags & WORD > 0);
            } else if c.is_ascii() {
                self.push(c.to_ascii_lowercase(), true);
            } else {
                fold(c, |c| self.push(c, class(table, c) & WORD > 0));
            }
            return c.len_utf8();
        }
        // The run ends before the next character that nothing before it can change.
        let len = c.len_utf8()
            + rest
                .take_while(|&c| class(table, c) & COMPLEX > 0)
                .map(char::len_utf8)
                .sum::<usize>();
        for c in folded(&input[..len]).chars() {
            self.push(c, class(table, c) & WORD > 0);
        }
        len
    }
}

/// Turns masks of word bytes and spaces into word edges and numbers of odd words.
#[derive(Default)]
struct Scan {
    /// The last mask of each kind.
    word: u64,
    space: u64,
    base: u32,
    count: usize,
    /// Words that started so far.
    words: u32,
    odd: usize,
}

impl Scan {
    #[inline(always)]
    fn add(&mut self, word: u64, space: u64, out: &mut [u32], odd_out: &mut [u32]) {
        let before = word << 1 | self.word >> 63;
        let starts = word & !before;
        let usual = (space << 1 | self.space >> 63) & (word << 2 | self.word >> 62);
        let mut odd = starts & !usual;
        let many = odd.count_ones() as usize;
        let mut at = self.odd;
        loop {
            for o in &mut odd_out[at..at + 4] {
                let below = odd.wrapping_sub(1) & !odd;
                *o = self.words + (starts & below).count_ones();
                odd &= odd.wrapping_sub(1);
            }
            if odd == 0 {
                break;
            }
            at += 4;
        }
        self.odd += many;
        self.words += starts.count_ones();
        let mut edges = word ^ before;
        (self.word, self.space) = (word, space);
        let n = edges.count_ones() as usize;
        // Writing eight at a time avoids a hard to predict branch per edge.
        let mut at = self.count;
        loop {
            for o in &mut out[at..at + 8] {
                *o = self.base + edges.trailing_zeros();
                edges &= edges.wrapping_sub(1);
            }
            if edges == 0 {
                break;
            }
            at += 8;
        }
        self.count += n;
        self.base += 64;
    }

    /// Closes a word that reaches the end. Returns the number of edges and odd words.
    fn finish(self, len: usize, out: &mut [u32]) -> (usize, usize) {
        if self.count % 2 == 1 {
            out[self.count] = len as u32;
        }
        (self.count.next_multiple_of(2), self.odd)
    }
}

/// One bit for each space in up to 64 bytes.
fn spaces(bytes: &[u8]) -> u64 {
    let bit = |m, &b: &u8| m << 1 | u64::from(b == b' ');
    bytes.iter().rev().fold(0, bit)
}

/// Lowercases ASCII text of equal length. Returns the number of edges and odd words.
fn ascii(input: &[u8], out: &mut [u8], edges: &mut [u32], odd: &mut [u32]) -> (usize, usize) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
        fn wide(
            input: &[u8],
            out: &mut [u8],
            edges: &mut [u32],
            odd: &mut [u32],
        ) -> (usize, usize) {
            ascii_with(input, out, edges, odd, |input, out| {
                let (mut mask, mut space) = (0, 0);
                let halves = input
                    .as_chunks::<32>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<32>().0);
                for (i, (input, out)) in halves.enumerate() {
                    let q = |i: usize| {
                        i64::from_le_bytes(input[i * 8..i * 8 + 8].try_into().expect("8 bytes"))
                    };
                    let v = _mm256_setr_epi64x(q(0), q(1), q(2), q(3));
                    let below = |v, first: u8, count: u8| {
                        let x = _mm256_sub_epi8(v, _mm256_set1_epi8(first as i8));
                        _mm256_cmpeq_epi8(_mm256_min_epu8(x, _mm256_set1_epi8(count as i8 - 1)), x)
                    };
                    let upper = _mm256_and_si256(below(v, b'A', 26), _mm256_set1_epi8(0x20));
                    let v = _mm256_or_si256(v, upper);
                    let word = _mm256_or_si256(below(v, b'a', 26), below(v, b'0', 10));
                    mask |= u64::from(_mm256_movemask_epi8(word) as u32) << (i * 32);
                    let blank = _mm256_cmpeq_epi8(v, _mm256_set1_epi8(0x20));
                    space |= u64::from(_mm256_movemask_epi8(blank) as u32) << (i * 32);
                    let (lo, hi) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
                    let q = [
                        _mm_cvtsi128_si64(lo),
                        _mm_extract_epi64::<1>(lo),
                        _mm_cvtsi128_si64(hi),
                        _mm_extract_epi64::<1>(hi),
                    ];
                    for (o, q) in out.as_chunks_mut::<8>().0.iter_mut().zip(q) {
                        *o = q.to_le_bytes();
                    }
                }
                (mask, space)
            })
        }
        if is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("bmi1")
            && is_x86_feature_detected!("bmi2")
            && is_x86_feature_detected!("popcnt")
        {
            // SAFETY: the CPU has the features this otherwise safe function needs.
            return unsafe { wide(input, out, edges, odd) };
        }
    }
    ascii_with(input, out, edges, odd, |input, out| {
        let parts = input
            .as_chunks::<16>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<16>().0);
        let word = parts
            .enumerate()
            .fold(0, |m, (i, (a, b))| m | u64::from(lower16(a, b)) << (i * 16));
        (word, spaces(input))
    })
}

#[inline(always)]
fn ascii_with(
    input: &[u8],
    out: &mut [u8],
    edges: &mut [u32],
    odd: &mut [u32],
    block: impl Fn(&[u8; 64], &mut [u8; 64]) -> (u64, u64),
) -> (usize, usize) {
    let mut scan = Scan::default();
    let (chunks, rest) = input.as_chunks::<64>();
    let (outs, out_rest) = out.as_chunks_mut::<64>();
    for (chunk, out) in chunks.iter().zip(outs) {
        let (word, space) = block(chunk, out);
        scan.add(word, space, edges, odd);
    }
    let (mut last, mut lower) = ([0; 64], [0; 64]);
    last[..rest.len()].copy_from_slice(rest);
    let (word, space) = block(&last, &mut lower);
    scan.add(word, space, edges, odd);
    out_rest.copy_from_slice(&lower[..rest.len()]);
    scan.finish(input.len(), edges)
}

/// Lowercases ASCII and returns a bit for each letter or digit.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn lower16(input: &[u8; 16], out: &mut [u8; 16]) -> u16 {
    use std::arch::x86_64::*;
    #[target_feature(enable = "sse2")]
    #[inline]
    fn lower(input: &[u8; 16], out: &mut [u8; 16]) -> u16 {
        let half = |i: usize| i64::from_le_bytes(input[i..i + 8].try_into().expect("8 bytes"));
        let v = _mm_set_epi64x(half(8), half(0));
        let below = |v, first: u8, count: u8| {
            let x = _mm_sub_epi8(v, _mm_set1_epi8(first as i8));
            _mm_cmpeq_epi8(_mm_min_epu8(x, _mm_set1_epi8(count as i8 - 1)), x)
        };
        let lower = _mm_or_si128(v, _mm_and_si128(below(v, b'A', 26), _mm_set1_epi8(0x20)));
        let high = _mm_cvtsi128_si64(_mm_unpackhi_epi64(lower, lower));
        out[..8].copy_from_slice(&_mm_cvtsi128_si64(lower).to_le_bytes());
        out[8..].copy_from_slice(&high.to_le_bytes());
        _mm_movemask_epi8(_mm_or_si128(below(lower, b'a', 26), below(v, b'0', 10))) as u16
    }
    // SAFETY: every x86-64 CPU has SSE2, the only requirement of this safe function.
    unsafe { lower(input, out) }
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn lower16(input: &[u8; 16], out: &mut [u8; 16]) -> u16 {
    *out = input.map(|b| b.to_ascii_lowercase());
    let word = |(i, b): (usize, &u8)| u16::from(b.is_ascii_alphanumeric()) << i;
    input.iter().enumerate().map(word).sum()
}

/// Collapses whitespace runs. Removes them at the start or end of a source.
fn collapse(gap: &[u8], first: bool, last: bool) -> Vec<u8> {
    let gap = String::from_utf8_lossy(gap);
    let mut out = String::new();
    let mut space = false;
    for c in gap.chars() {
        if is_space(c) {
            space = true;
            continue;
        }
        if space && !(first && out.is_empty()) {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    if space && !last && !(first && out.is_empty()) {
        out.push(' ');
    }
    out.into_bytes()
}

/// Splits `normal(s)` into words and the text before, between and after them.
/// There is one more separator than words.
pub fn split(s: &str) -> (Vec<String>, Vec<Vec<u8>>) {
    let mut normal = Normal::default();
    normal.set(s);
    let (mut words, mut gaps, mut end) = (vec![], vec![], 0);
    for span in normal.spans() {
        let [a, b] = span.map(|v| v as usize);
        gaps.push(collapse(&normal.bytes[end..a], words.is_empty(), false));
        words.push(String::from_utf8_lossy(&normal.bytes[a..b]).into_owned());
        end = b;
    }
    let rest = &normal.bytes[end..normal.len()];
    gaps.push(collapse(rest, words.is_empty(), true));
    (words, gaps)
}

/// Words with ids in order of first use. Up to 16 bytes fit in the key itself.
#[derive(Default)]
pub struct Terms {
    /// Open addressing. With `2^b` slots the low `b` bits hold id + 1, the others the low
    /// bits of the hash. Small slots keep more of the table in the CPU caches.
    slots: Vec<u32>,
    /// Zero-padded bytes, or the first eight bytes and `LONG | index`.
    pub keys: Vec<(u64, u64)>,
    /// End of each long word in `arena`.
    long: Vec<u64>,
    arena: Vec<u8>,
    /// Ids in byte order, when that is known from the start.
    order: Vec<u32>,
}

/// UTF-8 has no byte FF, so this never equals the second half of a short word.
const LONG: u64 = 0xff << 56;

/// First bytes of a key, for comparing long words by prefix.
fn head(word: &[u8]) -> u64 {
    let mut b = [0; 8];
    let n = word.len().min(8);
    b[..n].copy_from_slice(&word[..n]);
    u64::from_le_bytes(b)
}

/// Both halves of a key.
#[inline(always)]
fn halves(start: &[u8; 16]) -> (u64, u64) {
    let v = u128::from_le_bytes(*start);
    (v as u64, (v >> 64) as u64)
}

/// Length of a short word in a key.
#[inline(always)]
fn word_len(lo: u64, hi: u64) -> usize {
    16 - (u128::from(hi) << 64 | u128::from(lo)).leading_zeros() as usize / 8
}

#[inline(always)]
fn mix(a: u64, b: u64) -> u64 {
    let m = u128::from(a ^ 0x9e37_79b9_7f4a_7c15) * u128::from(b ^ 0xd1b5_4a32_d192_ed03);
    m as u64 ^ (m >> 64) as u64
}

fn hash_long(word: &[u8]) -> u64 {
    let (parts, rest) = word.as_chunks::<16>();
    let at = |p: &[u8; 16], i: usize| u64::from_le_bytes(p[i..i + 8].try_into().expect("8 bytes"));
    let h = parts
        .iter()
        .fold(word.len() as u64, |h, p| mix(at(p, 0) ^ h, at(p, 8)));
    mix(h ^ head(rest), head(rest.get(8..).unwrap_or_default()))
}

/// 64-bit hash of any byte slice, used for routing Bloom filters and key hashes.
#[inline]
pub fn hash_bytes(word: &[u8]) -> u64 {
    if word.len() <= 16 {
        let mut b = [0u8; 16];
        b[..word.len()].copy_from_slice(word);
        let lo = u64::from_le_bytes(b[..8].try_into().expect("8 bytes"));
        let hi = u64::from_le_bytes(b[8..].try_into().expect("8 bytes"));
        return mix(lo ^ word.len() as u64, hi);
    }
    hash_long(word)
}

/// Hash of a message key, for finding it in the parent.
pub fn hash_key(key: &[u8]) -> u32 {
    hash_bytes(key) as u32
}

impl Terms {
    pub fn clear(&mut self) {
        // A table that grew for an unusual part goes back to the usual size.
        if self.slots.len() > 1 << 20 {
            self.slots = vec![];
        }
        self.slots.fill(0);
        self.keys.clear();
        self.long.clear();
        self.arena.clear();
        self.order.clear();
    }

    /// Starts with `n` words that `put` will fill in. No others can follow.
    pub fn expect(&mut self, n: usize) {
        self.clear();
        self.keys.resize(n, (0, 0));
        self.order.reserve(n);
    }

    /// Sets the word with the given id. `start` has its first bytes, then zeros. Words
    /// come in byte order.
    pub fn put(&mut self, id: u32, word: &[u8], start: &[u8; 16]) {
        let mut key = halves(start);
        if word.len() > 16 {
            key.1 = self.add_long(word);
        }
        self.keys[id as usize] = key;
        self.order.push(id);
    }

    /// Stores a long word and returns the second half of its key.
    fn add_long(&mut self, word: &[u8]) -> u64 {
        self.arena.extend_from_slice(word);
        self.long.push(self.arena.len() as u64);
        LONG | (self.long.len() - 1) as u64
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Bytes in use apart from the slots.
    pub fn weight(&self) -> usize {
        self.keys.len() * 48 + self.arena.len() * 2
    }

    /// Frees the lookup table. Only reading is possible afterwards.
    pub fn freeze(&mut self) {
        if self.slots.len() > 1 << 20 {
            self.slots = vec![];
        }
    }

    /// Frees the words when there are many. Only `clear` is useful afterwards.
    pub fn discard(&mut self) {
        if self.keys.len() > 1 << 20 || self.arena.len() > KEEP {
            (self.keys, self.arena) = (vec![], vec![]);
        }
    }

    /// The word as bytes. Short words are built in `buf`.
    #[inline]
    pub fn get<'a>(&'a self, id: u32, buf: &'a mut [u8; 16]) -> &'a [u8] {
        let (lo, hi) = self.keys[id as usize];
        if hi >= LONG {
            return self.long_word(hi);
        }
        buf[..8].copy_from_slice(&lo.to_le_bytes());
        buf[8..].copy_from_slice(&hi.to_le_bytes());
        &buf[..word_len(lo, hi)]
    }

    /// Appends the word.
    #[inline]
    pub fn append(&self, id: u32, out: &mut Vec<u8>) {
        let (lo, hi) = self.keys[id as usize];
        if hi >= LONG {
            return out.extend_from_slice(self.long_word(hi));
        }
        let len = out.len() + word_len(lo, hi);
        out.extend_from_slice(&(u128::from(hi) << 64 | u128::from(lo)).to_le_bytes());
        out.truncate(len);
    }

    /// 64-bit hash of word `id`, equal to `hash_bytes(word)` without re-reading bytes.
    #[inline]
    pub fn hash_id(&self, id: u32) -> u64 {
        let (lo, hi) = self.keys[id as usize];
        if hi >= LONG {
            return hash_bytes(self.long_word(hi));
        }
        let len = word_len(lo, hi) as u64;
        mix(lo ^ len, hi)
    }

    fn long_word(&self, hi: u64) -> &[u8] {
        let i = (hi ^ LONG) as usize;
        let start = if i == 0 { 0 } else { self.long[i - 1] };
        &self.arena[start as usize..self.long[i] as usize]
    }

    pub fn intern(&mut self, word: &[u8]) -> u32 {
        // Short words end at their last byte that is not zero.
        if word.len() <= 16 && word.last() != Some(&0) {
            let key = (head(word), head(word.get(8..).unwrap_or_default()));
            return self.add(mix(key.0, key.1) as u32, key, word);
        }
        self.add(hash_long(word) as u32, (head(word), LONG), word)
    }

    /// Finds or adds a word given its hash tag. `key.1` is `LONG` for long words.
    fn add(&mut self, tag: u32, key: (u64, u64), word: &[u8]) -> u32 {
        self.reserve(1);
        let bits = self.slots.len().ilog2();
        let mask = self.slots.len() - 1;
        let mut at = (tag >> (32 - bits)) as usize;
        loop {
            let slot = self.slots[at];
            if slot == 0 {
                let id = self.keys.len() as u32;
                self.slots[at] = tag << bits | (id + 1);
                self.keys.push(key);
                if key.1 >= LONG {
                    self.keys[id as usize].1 = self.add_long(word);
                }
                return id;
            }
            if (slot ^ tag << bits) >> bits == 0 {
                let id = (slot & mask as u32) - 1;
                let have = self.keys[id as usize];
                if have == key && key.1 < LONG
                    || key.1 >= LONG && have.1 >= LONG && self.long_word(have.1) == word
                {
                    return id;
                }
            }
            at = (at + 1) & mask;
        }
    }

    /// Makes room for more words, so that the table stays at most half full.
    #[inline(always)]
    fn reserve(&mut self, more: usize) {
        while (self.keys.len() + more) * 2 > self.slots.len() {
            self.grow();
        }
    }

    #[cold]
    fn grow(&mut self) {
        let len = (self.slots.len() * 2).max(1 << 12);
        self.slots.clear();
        self.slots.resize(len, 0);
        // Early words are the frequent ones. Adding them first keeps their first slot.
        let (bits, mask) = (len.ilog2(), len - 1);
        for (id, &(lo, hi)) in (1..).zip(&self.keys) {
            let tag = if hi >= LONG {
                hash_long(self.long_word(hi))
            } else {
                mix(lo, hi)
            } as u32;
            let mut at = (tag >> (32 - bits)) as usize;
            while self.slots[at] > 0 {
                at = (at + 1) & mask;
            }
            self.slots[at] = tag << bits | id;
        }
    }

    /// Byte order of two words.
    pub fn compare(&self, a: u32, b: u32) -> std::cmp::Ordering {
        let (mut x, mut y) = ([0; 16], [0; 16]);
        self.get(a, &mut x).cmp(self.get(b, &mut y))
    }

    /// Ids in byte order of their words.
    pub fn sorted(&self) -> Vec<u32> {
        if !self.order.is_empty() {
            return self.order.clone();
        }
        let n = self.keys.len();
        if n <= 1024 {
            let mut order: Vec<(u64, u32)> = self
                .keys
                .iter()
                .enumerate()
                .map(|(i, k)| (k.0.swap_bytes(), i as u32))
                .collect();
            order.sort_unstable();
            self.resolve_ties(&mut order);
            return order.into_iter().map(|o| o.1).collect();
        }
        // Order-preserving 12-bit bucket sort on the first 12 bits of the key.
        const BUCKETS: usize = 4096;
        let mut counts = [0u32; BUCKETS];
        for k in &self.keys {
            let b = (k.0.swap_bytes() >> 52) as usize;
            counts[b] += 1;
        }
        let mut offsets = [0u32; BUCKETS];
        let mut sum = 0u32;
        for (o, &c) in offsets.iter_mut().zip(&counts) {
            *o = sum;
            sum += c;
        }
        let mut cursors = offsets;
        let mut order = vec![(0u64, 0u32); n];
        for (i, k) in self.keys.iter().enumerate() {
            let key = k.0.swap_bytes();
            let b = (key >> 52) as usize;
            let pos = cursors[b] as usize;
            cursors[b] += 1;
            order[pos] = (key, i as u32);
        }
        for b in 0..BUCKETS {
            let c = counts[b] as usize;
            if c > 1 {
                let start = offsets[b] as usize;
                let slice = &mut order[start..start + c];
                slice.sort_unstable();
                self.resolve_ties(slice);
            }
        }
        order.into_iter().map(|o| o.1).collect()
    }

    fn resolve_ties(&self, order: &mut [(u64, u32)]) {
        let mut at = 0;
        while at < order.len() {
            let key = order[at].0;
            let mut end = at + 1;
            while end < order.len() && order[end].0 == key {
                end += 1;
            }
            if end - at > 1 {
                order[at..end].sort_unstable_by(|a, b| self.compare(a.1, b.1));
            }
            at = end;
        }
    }
}

/// The sources of one field in order.
#[derive(Default)]
pub struct Stream {
    /// Word ids of all sources.
    pub ids: Vec<u32>,
    /// Number of words in each source.
    pub lens: Vec<u32>,
    /// Separators that differ from the usual one, as (slot, name id). A source of n
    /// words has n + 1 slots. The usual one is a space between words and nothing at
    /// the ends.
    pub gaps: Vec<(u32, u32)>,
}

impl Stream {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.lens.clear();
        self.gaps.clear();
    }

    pub fn slots(&self) -> usize {
        self.ids.len() + self.lens.len()
    }
}

/// Marks a separator of the usual form in the cache.
const USUAL: u32 = u32::MAX;
const BATCH: usize = 256;
/// Buffers that grew beyond this are freed with their part.
const KEEP: usize = 1 << 20;

/// Text that is analysed at once, unless it has no cut.
const PIECE: usize = 1 << 16;

/// Whether text can be cut before this byte: it ends any word, and it starts a run that
/// normalises on its own.
fn is_cut(b: u8) -> bool {
    b.is_ascii() && !b.is_ascii_alphanumeric()
}

fn is_wide_cut(c: char) -> bool {
    class(&CLASSES, c) & (COMPLEX | WORD) == 0
}

fn first_cut(text: &str) -> Option<usize> {
    let found = text.bytes().position(is_cut);
    found.or_else(|| text.find(is_wide_cut))
}

fn last_cut(text: &str) -> Option<usize> {
    let found = text.bytes().rposition(is_cut);
    found.or_else(|| text.rfind(is_wide_cut))
}

/// Turns the chunks of a source into word ids and separators.
#[derive(Default)]
pub struct Analyzer {
    pub terms: Terms,
    pub gaps: Terms,
    normal: Normal,
    /// Text not analysed yet.
    raw: String,
    /// Separator bytes at the end of the last window.
    open: Vec<u8>,
    /// Words of the current source so far.
    count: usize,
    /// Separator ids by their raw bytes.
    cache: Vec<(u64, u32)>,
}

impl Analyzer {
    pub fn clear(&mut self) {
        self.terms.clear();
        self.gaps.clear();
        self.cache.clear();
        self.trim();
    }

    /// Frees buffers that had to hold an unusually long piece of text.
    pub fn trim(&mut self) {
        if self.raw.capacity().max(self.normal.bytes.capacity()) > KEEP {
            *self = Self {
                terms: std::mem::take(&mut self.terms),
                gaps: std::mem::take(&mut self.gaps),
                ..Self::default()
            };
        }
    }

    /// Adds a chunk of the current source. Buffers small chunks up to `PIECE` so
    /// 4 KiB Parquet chunks are analysed in one contiguous pass instead of per-chunk seams.
    pub fn push(&mut self, chunk: &str, out: &mut Stream) {
        if self.raw.len() + chunk.len() <= PIECE {
            self.raw.push_str(chunk);
            return;
        }
        if !self.raw.is_empty() {
            if let Some(first) = first_cut(chunk) {
                let mut raw = std::mem::take(&mut self.raw);
                raw.push_str(&chunk[..first]);
                self.windows(&raw, out);
                raw.clear();
                self.raw = raw;
                let rest = &chunk[first..];
                if rest.len() <= PIECE {
                    self.raw.push_str(rest);
                    return;
                }
                if let Some(last) = last_cut(rest) {
                    self.windows(&rest[..last], out);
                    self.raw.push_str(&rest[last..]);
                } else {
                    self.raw.push_str(rest);
                }
                return;
            }
            self.raw.push_str(chunk);
            if let Some(last) = last_cut(&self.raw) {
                let mut raw = std::mem::take(&mut self.raw);
                self.windows(&raw[..last], out);
                raw.drain(..last);
                self.raw = raw;
            }
            return;
        }
        let Some(last) = last_cut(chunk) else {
            self.raw.push_str(chunk);
            return;
        };
        self.windows(&chunk[..last], out);
        self.raw.push_str(&chunk[last..]);
    }

    /// Ends the current source.
    pub fn end(&mut self, out: &mut Stream) {
        if !self.raw.is_empty() {
            let mut raw = std::mem::take(&mut self.raw);
            self.windows(&raw, out);
            raw.clear();
            self.raw = raw;
        }
        self.close(out);
    }

    /// Adds a whole source.
    pub fn source(&mut self, text: &str, out: &mut Stream) {
        if !text.is_empty() {
            self.windows(text, out);
        }
        self.close(out);
    }

    /// Ends an empty source without entering `Normal::set`.
    pub fn empty_source(&mut self, out: &mut Stream) {
        self.close(out);
    }

    fn close(&mut self, out: &mut Stream) {
        if !self.open.is_empty() {
            let gap = collapse(&self.open, self.count == 0, true);
            if !gap.is_empty() {
                out.gaps.push((out.slots() as u32, self.gaps.intern(&gap)));
            }
            self.open.clear();
        }
        out.lens.push(self.count as u32);
        self.count = 0;
    }

    /// Separator id of `bytes[a..b]` between two words, or `USUAL`. Padding must follow.
    #[inline(always)]
    fn inner_gap(&mut self, bytes: &[u8], a: usize, b: usize) -> u32 {
        let len = b - a;
        if len > 7 {
            return self.name_gap(&bytes[a..b], false);
        }
        let raw = u64::from_le_bytes(*bytes[a..].first_chunk().expect("padding"));
        let key = raw & ((1 << (8 * len)) - 1) | (len as u64) << 56;
        let at = (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize;
        if self.cache[at].0 != key {
            self.cache[at] = (key, self.name_gap(&bytes[a..b], false));
        }
        self.cache[at].1
    }

    #[cold]
    fn name_gap(&mut self, gap: &[u8], first: bool) -> u32 {
        let gap = collapse(gap, first, false);
        let usual: &[u8] = if first { b"" } else { b" " };
        if gap == usual {
            return USUAL;
        }
        self.gaps.intern(&gap)
    }

    /// Analyses text that ends at a cut or at the end of the source, in short pieces.
    fn windows(&mut self, mut text: &str, out: &mut Stream) {
        while text.len() > PIECE {
            let mut end = PIECE;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let before = last_cut(&text[..end]).filter(|&at| at > 0);
            let Some(at) = before.or_else(|| Some(first_cut(&text[end..])? + end)) else {
                break;
            };
            let (piece, rest) = text.split_at(at);
            self.window(piece, out);
            text = rest;
        }
        self.window(text, out);
    }

    /// Analyses text that ends at a cut or at the end of the source.
    fn window(&mut self, text: &str, out: &mut Stream) {
        let mut normal = std::mem::take(&mut self.normal);
        normal.set(text);
        let bytes = &normal.bytes[..];
        let spans = normal.spans();
        // The first separator may continue one from the last window or start the source.
        let first = spans.first().map_or(normal.len(), |s| s[0] as usize);
        self.open.extend_from_slice(&bytes[..first]);
        if !spans.is_empty() {
            if !self.open.is_empty() && (self.open != b" " || self.count == 0) {
                let open = std::mem::take(&mut self.open);
                let id = self.name_gap(&open, self.count == 0);
                if id != USUAL {
                    out.gaps.push((out.slots() as u32, id));
                }
                self.open = open;
            }
            self.open.clear();
        }
        self.cache.resize(256, (0, 0));
        let slot = out.slots();
        for &j in normal.odd() {
            // What is before the first word was handled above.
            if let Some(before) = (j as usize).checked_sub(1) {
                let (a, b) = (spans[before][1] as usize, spans[j as usize][0] as usize);
                let id = self.inner_gap(bytes, a, b);
                if id != USUAL {
                    out.gaps.push((slot as u32 + j, id));
                }
            }
        }
        for batch in spans.chunks(BATCH) {
            self.batch(bytes, batch, out);
        }
        if let Some(last) = spans.last() {
            self.open
                .extend_from_slice(&bytes[last[1] as usize..normal.len()]);
        }
        self.count += spans.len();
        self.normal = normal;
    }

    /// Appends the ids of some words. Separate passes without branches let the CPU
    /// overlap the cache misses of different words.
    #[inline(always)]
    fn batch(&mut self, bytes: &[u8], spans: &[[u32; 2]], out: &mut Stream) {
        let n = spans.len();
        let mut keys = [(0u64, 0u64); BATCH];
        let mut tags = [0u32; BATCH];
        let mut slots = [0u32; BATCH];
        let mut missed = [0u16; BATCH];
        for ((key, tag), s) in keys.iter_mut().zip(&mut tags).zip(spans) {
            let (a, len) = (s[0] as usize, (s[1] - s[0]) as usize);
            let raw: &[u8; 16] = bytes[a..].first_chunk().expect("padding");
            let (mask, more) = MASKS[len.min(17)];
            let lo = u64::from_le_bytes(raw[..8].try_into().expect("8 bytes")) & mask;
            let hi = u64::from_le_bytes(raw[8..].try_into().expect("8 bytes")) & more.0 | more.1;
            *key = (lo, hi);
            *tag = mix(lo, hi) as u32;
        }
        self.terms.reserve(n);
        let table = &self.terms.slots[..];
        let bits = table.len().ilog2();
        for (slot, &tag) in slots.iter_mut().zip(&tags[..n]) {
            *slot = table[(tag >> (32 - bits)) as usize & (table.len() - 1)];
        }
        let mut misses = 0;
        let known = &self.terms.keys[..];
        let base = out.ids.len();
        out.ids
            .extend(slots[..n].iter().enumerate().map(|(j, &slot)| {
                let id = (slot & ((1 << bits) - 1)).wrapping_sub(1);
                let hit = known
                    .get(id as usize)
                    .is_some_and(|k| (k.0 ^ keys[j].0) | (k.1 ^ keys[j].1) == 0);
                missed[misses & (BATCH - 1)] = j as u16;
                misses += usize::from(!hit);
                id
            }));
        for &j in &missed[..misses] {
            let j = j as usize;
            out.ids[base + j] = if keys[j].1 >= LONG {
                self.terms
                    .intern(&bytes[spans[j][0] as usize..spans[j][1] as usize])
            } else {
                self.terms.add(tags[j], keys[j], &[])
            };
        }
    }
}

/// Masks for both halves of a word of up to 16 bytes, by length. The last entry turns a
/// longer word into a key that never matches.
static MASKS: [(u64, (u64, u64)); 18] = {
    let mut masks = [(0, (0, 0)); 18];
    let mut len = 1usize;
    while len <= 16 {
        let (lo, hi) = (if len < 8 { len } else { 8 }, len.saturating_sub(8));
        masks[len] = (
            u64::MAX >> (64 - 8 * lo),
            (if hi > 0 { u64::MAX >> (64 - 8 * hi) } else { 0 }, 0),
        );
        len += 1;
    }
    masks[17] = (0, (0, u64::MAX));
    masks
};

#[cfg(test)]
mod tests {
    use super::*;

    fn normal(s: &str) -> String {
        let (words, gaps) = split(s);
        let mut out = String::new();
        for (i, g) in gaps.iter().enumerate() {
            out.push_str(std::str::from_utf8(g).unwrap());
            out.push_str(words.get(i).map_or("", |w| w));
        }
        out
    }

    /// The definition, one step at a time.
    fn slow(s: &str) -> String {
        let spaced: String = folded(s)
            .chars()
            .map(|c| if is_space(c) { ' ' } else { c })
            .collect();
        spaced
            .split(' ')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    struct Dice(u64);
    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 = mix(self.0, 77);
            (self.0 % n as u64) as usize
        }
    }

    fn sample(dice: &mut Dice) -> String {
        const ODD: &[char] = &[
            '\u{301}',
            '\u{345}',
            '\u{308}',
            '\u{327}',
            'é',
            'ß',
            'İ',
            'ΐ',
            'Σ',
            'ς',
            '가',
            '\u{1100}',
            '\u{1161}',
            '\u{11a8}',
            '\u{958}',
            '\u{2126}',
            '\u{2000}',
            '\u{a0}',
            '\u{85}',
            'ŉ',
            'ﬃ',
            '\u{1d15e}',
            '\u{200b}',
            '日',
            '½',
            '😀',
            '\u{1e9b}',
            '\u{323}',
            '\u{344}',
            'ᾳ',
            'Ω',
        ];
        let n = dice.below(60);
        let pick = |d: &mut Dice| match d.below(10) {
            0..5 => (b' ' + d.below(95) as u8) as char,
            5 => ['\n', '\t', ' ', '\x1c', '\0'][d.below(5)],
            6..9 => ODD[d.below(ODD.len())],
            _ => char::from_u32(d.below(0x20000) as u32).unwrap_or('x'),
        };
        (0..n).map(|_| pick(dice)).collect()
    }

    #[test]
    fn fast_normalisation_equals_the_definition() {
        let mut dice = Dice(1);
        for _ in 0..40_000 {
            let s = sample(&mut dice);
            assert_eq!(normal(&s), slow(&s), "{s:?}");
            let (words, _) = split(&s);
            let expected = slow(&s);
            let expected: Vec<&str> = expected
                .split(|c| !is_word(c))
                .filter(|w| !w.is_empty())
                .collect();
            assert_eq!(words, expected, "{s:?}");
        }
    }

    #[test]
    fn every_character_alone() {
        for c in (0..0x110000).filter_map(char::from_u32) {
            let s = format!("a{c}B");
            assert_eq!(normal(&s), slow(&s), "{c:?}");
        }
    }

    #[test]
    fn chunks_do_not_change_the_result() {
        let mut dice = Dice(5);
        let (mut a, mut b) = (Analyzer::default(), Analyzer::default());
        let (mut x, mut y) = (Stream::default(), Stream::default());
        for round in 0..30 {
            let mut text = String::new();
            while text.len() < [10, 2000, 200_000][round % 3] {
                text += &sample(&mut dice);
                if dice.below(20) == 0 {
                    let long = ["wide", "か\u{3099}", "日、", "é \u{301}", "+\0"][dice.below(5)];
                    text += &long.repeat(dice.below(30_000));
                }
            }
            a.source(&text, &mut x);
            let mut rest = &text[..];
            while !rest.is_empty() {
                let mut cut = (1 + dice.below(9000)).min(rest.len());
                while !rest.is_char_boundary(cut) {
                    cut += 1;
                }
                b.push(&rest[..cut], &mut y);
                rest = &rest[cut..];
            }
            b.end(&mut y);
            // The same as analysing the whole text at once.
            let (words, gaps) = split(&text);
            let from = x.ids.len() - words.len();
            let word = |&id: &u32| a.terms.get(id, &mut [0; 16]).to_vec();
            assert!(x.ids[from..]
                .iter()
                .map(word)
                .eq(words.iter().map(|w| w.as_bytes())));
            let slot = (x.slots() - gaps.len()) as u32;
            for (i, gap) in (0..).zip(&gaps) {
                let outer = i == 0 || i + 1 == gaps.len();
                let have = match x.gaps.binary_search_by_key(&(slot + i as u32), |g| g.0) {
                    Ok(at) => a.gaps.get(x.gaps[at].1, &mut [0; 16]).to_vec(),
                    Err(_) if outer => vec![],
                    Err(_) => b" ".to_vec(),
                };
                assert_eq!(have, *gap);
            }
        }
        assert_eq!((&x.ids, &x.lens, &x.gaps), (&y.ids, &y.lens, &y.gaps));
        assert_eq!(a.terms.keys, b.terms.keys);
        let order = a.terms.sorted();
        let word = |id: u32| a.terms.get(id, &mut [0; 16]).to_vec();
        assert!(order.windows(2).all(|w| word(w[0]) < word(w[1])));
        for id in order {
            let w = word(id);
            assert_eq!(b.terms.intern(&w), id);
        }
    }
}
