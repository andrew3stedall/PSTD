//! Bit streams, Rice codes and Huffman codes. All streams fill bytes from the low bit.

/// Appends codes to a byte buffer.
#[derive(Default)]
pub struct BitWriter {
    buf: Vec<u8>,
    pos: usize,
    acc: u64,
    used: u32,
}

impl BitWriter {
    /// Empties the writer and keeps its memory.
    pub fn clear(&mut self) {
        (self.pos, self.acc, self.used) = (0, 0, 0);
    }

    /// Ensures room for at least `more` more bytes without growing.
    #[inline]
    pub fn reserve(&mut self, more: usize) {
        let need = self.pos + more + 8;
        if need > self.buf.len() {
            let len = need.next_power_of_two().max(4096);
            self.buf.resize(len, 0);
        }
    }

    /// Adds the low `len` bits of `value`. `len` is at most 56 and other bits are zero.
    #[inline(always)]
    pub fn put(&mut self, value: u64, len: u32) {
        debug_assert!(len <= 56 && value >> len == 0);
        self.acc |= value << self.used;
        self.used += len;
        if self.pos + 8 > self.buf.len() {
            // Passing the buffer by value lets the other fields stay in registers.
            self.buf = longer(std::mem::take(&mut self.buf));
        }
        self.buf[self.pos..self.pos + 8].copy_from_slice(&self.acc.to_le_bytes());
        let bytes = self.used >> 3;
        self.pos += bytes as usize;
        self.acc >>= bytes * 8;
        self.used &= 7;
    }

    /// Appends raw aligned bytes directly. Caller must have aligned first.
    pub fn extend_bytes(&mut self, data: &[u8]) {
        debug_assert_eq!(self.used, 0);
        self.reserve(data.len());
        self.buf[self.pos..self.pos + data.len()].copy_from_slice(data);
        self.pos += data.len();
    }

    /// Writes `v >> k` in unary, then the low `k` bits.
    #[inline(always)]
    pub fn rice(&mut self, v: u64, k: u32) {
        let q = v >> k;
        let low = v & ((1 << k) - 1);
        if q + u64::from(k) < 56 {
            self.put((low << 1 | 1) << q, q as u32 + 1 + k);
        } else {
            for _ in 0..q / 32 {
                self.put(0, 32);
            }
            self.put(1 << (q % 32), (q % 32) as u32 + 1);
            self.put(low, k);
        }
    }

    /// Number of bits so far.
    pub fn len(&self) -> usize {
        self.pos * 8 + self.used as usize
    }

    /// Pads to a whole byte and returns the length in bytes.
    #[inline(always)]
    pub fn align(&mut self) -> usize {
        if self.used > 0 {
            self.pos += 1;
            (self.acc, self.used) = (0, 0);
        }
        self.pos
    }

    pub fn bytes(&mut self) -> &[u8] {
        let len = self.align();
        &self.buf[..len]
    }
}

#[cold]
#[inline(never)]
fn longer(mut buf: Vec<u8>) -> Vec<u8> {
    let len = (buf.len() * 2).max(4096);
    buf.resize(len, 0);
    buf
}

/// Truncated binary code of `i` below `n`: the code and its length.
#[inline(always)]
pub fn uniform_code(i: u64, n: u64) -> (u64, u32) {
    debug_assert!(i < n);
    let k = n.ilog2();
    let short = (2 << k) - n;
    if i < short {
        (i, k)
    } else {
        let v = i + short;
        (v >> 1 | (v & 1) << k, k + 1)
    }
}

/// Reads what [`BitWriter`] wrote. Past the end it reads zeros.
#[derive(Clone)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8], bit: usize) -> Self {
        Self { buf, bit }
    }

    /// At least 57 bits from the current position.
    #[inline(always)]
    pub fn peek(&self) -> u64 {
        let at = self.bit >> 3;
        let word = match self.buf.get(at..at + 8) {
            Some(b) => u64::from_le_bytes(b.try_into().expect("8 bytes")),
            None => self.peek_end(at),
        };
        word >> (self.bit & 7)
    }

    #[cold]
    fn peek_end(&self, at: usize) -> u64 {
        let rest = self.buf.get(at..).unwrap_or_default();
        rest.iter().rev().fold(0, |w, &b| w << 8 | u64::from(b))
    }

    #[inline(always)]
    pub fn skip(&mut self, len: u32) {
        self.bit += len as usize;
    }

    #[inline(always)]
    pub fn get(&mut self, len: u32) -> u64 {
        let v = self.peek() & ((1 << len) - 1);
        self.skip(len);
        v
    }

    #[inline(always)]
    pub fn rice(&mut self, k: u32) -> u64 {
        let word = self.peek();
        let q = word.trailing_zeros();
        if q + k < 56 {
            self.skip(q + 1 + k);
            return u64::from(q) << k | word >> (q + 1) & ((1 << k) - 1);
        }
        let mut q = 0;
        loop {
            let z = (self.peek() | 1 << 56).trailing_zeros();
            q += u64::from(z);
            self.skip(z);
            if z < 56 {
                break;
            }
            if self.over() {
                return 0;
            }
        }
        self.skip(1);
        q << k | self.get(k)
    }

    pub fn uniform(&mut self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        let k = n.ilog2();
        let short = (2 << k) - n;
        let i = self.get(k);
        if i < short {
            i
        } else {
            (i << 1 | self.get(1)) - short
        }
    }

    /// Bits that are left.
    pub fn left(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.bit)
    }

    /// Whether the reader ran past the end.
    pub fn over(&self) -> bool {
        self.bit > self.buf.len() * 8
    }
}

/// The best Rice parameter for `count` sorted values below `universe`.
pub fn rice_k(universe: u64, count: u64) -> u32 {
    // The gap mean where k and k + 1 cost the same is 2.078 * 2^k.
    (universe * 985 / 1024 / count.max(1)).max(1).ilog2()
}

/// Longest Huffman code, and so the index width of the decoding table.
pub const MAX_CODE: u32 = 12;

/// A canonical Huffman code for up to 256 symbols.
#[derive(Default)]
pub struct Huffman {
    lengths: Vec<u8>,
    codes: Vec<u16>,
}

impl Huffman {
    pub fn new(counts: &[u64]) -> Self {
        Self::from_lengths(lengths(counts))
    }

    fn from_lengths(lengths: Vec<u8>) -> Self {
        let mut next = 0u32;
        let mut codes = vec![0; lengths.len()];
        for len in 1..=MAX_CODE {
            for (code, _) in codes
                .iter_mut()
                .zip(&lengths)
                .filter(|(_, &l)| u32::from(l) == len)
            {
                *code = (next.reverse_bits() >> (32 - len)) as u16;
                next += 1;
            }
            next <<= 1;
        }
        Self { lengths, codes }
    }

    /// Code and length of a symbol that occurs in the counts.
    #[inline(always)]
    pub fn code(&self, symbol: usize) -> (u64, u32) {
        (
            u64::from(self.codes[symbol]),
            u32::from(self.lengths[symbol]),
        )
    }

    /// Number of symbols, then one length per symbol in half a byte.
    pub fn save(&self, out: &mut Vec<u8>) {
        out.extend((self.lengths.len() as u16).to_le_bytes());
        for pair in self.lengths.chunks(2) {
            out.push(pair[0] | pair.get(1).unwrap_or(&0) << 4);
        }
    }
}

/// Decoding table: symbol in the high bits, code length in the low four.
pub struct Decoder(Box<[u16; 1 << MAX_CODE]>, Huffman);

impl Decoder {
    /// Reads what [`Huffman::save`] wrote and returns the rest.
    pub fn load(data: &[u8]) -> Option<(Self, &[u8])> {
        let (n, data) = data.split_at_checked(2)?;
        let n = u16::from_le_bytes([n[0], n[1]]) as usize;
        let (packed, rest) = data.split_at_checked(n.div_ceil(2))?;
        if n > 256 {
            return None;
        }
        let lengths: Vec<u8> = (0..n).map(|i| packed[i / 2] >> (i % 2 * 4) & 15).collect();
        let used = |l: &&u8| **l > 0;
        let sum: u32 = lengths.iter().filter(used).map(|&l| (1 << 15) >> l).sum();
        if lengths.iter().any(|&l| u32::from(l) > MAX_CODE) || sum > 1 << 15 {
            return None;
        }
        let mut table = Box::new([0; 1 << MAX_CODE]);
        let code = Huffman::from_lengths(lengths);
        for (symbol, (&c, &len)) in code.codes.iter().zip(&code.lengths).enumerate() {
            if len > 0 {
                for slot in table[c as usize..].iter_mut().step_by(1 << len) {
                    *slot = (symbol as u16) << 4 | u16::from(len);
                }
            }
        }
        Some((Self(table, code), rest))
    }

    /// Code and length of a symbol.
    pub fn code(&self, symbol: usize) -> Option<(u64, u32)> {
        (self.1.lengths.get(symbol).copied()? > 0).then(|| self.1.code(symbol))
    }

    /// Symbol and code length at the start of `word`.
    #[inline(always)]
    pub fn look(&self, word: u64) -> (usize, u32) {
        let slot = self.0[word as usize & ((1 << MAX_CODE) - 1)];
        (slot as usize >> 4, u32::from(slot & 15))
    }

    #[inline(always)]
    pub fn get(&self, bits: &mut BitReader) -> usize {
        let (symbol, len) = self.look(bits.peek());
        bits.skip(len);
        symbol
    }
}

/// Huffman code lengths of at most [`MAX_CODE`] bits. Zero for symbols with no count.
fn lengths(counts: &[u64]) -> Vec<u8> {
    let mut counts = counts.to_vec();
    loop {
        let mut order: Vec<usize> = (0..counts.len()).filter(|&i| counts[i] > 0).collect();
        order.sort_by_key(|&i| (counts[i], i));
        let n = order.len();
        let mut out = vec![0; counts.len()];
        if n < 2 {
            order.iter().for_each(|&i| out[i] = 1);
            return out;
        }
        // Leaves come first, then inner nodes, both in order of weight.
        let mut weight: Vec<u64> = order.iter().map(|&i| counts[i]).collect();
        let mut parent = vec![0; 2 * n - 1];
        let (mut leaf, mut inner) = (0, n);
        for node in n..2 * n - 1 {
            let mut take = || {
                let first = leaf < n && (inner >= node || weight[leaf] <= weight[inner]);
                let side = if first { &mut leaf } else { &mut inner };
                *side += 1;
                parent[*side - 1] = node;
                weight[*side - 1]
            };
            let sum = take() + take();
            weight.push(sum);
        }
        let mut depth = vec![0u32; 2 * n - 1];
        for i in (0..2 * n - 2).rev() {
            depth[i] = depth[parent[i]] + 1;
        }
        if depth[0] <= MAX_CODE {
            order
                .iter()
                .zip(&depth)
                .for_each(|(&i, &d)| out[i] = d as u8);
            return out;
        }
        // Flatten the counts until the longest code fits.
        counts
            .iter_mut()
            .filter(|c| **c > 0)
            .for_each(|c| *c = *c / 4 + 1);
    }
}

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// Maps small negative and positive numbers to small numbers.
pub fn zigzag(v: i64) -> u64 {
    (v << 1 ^ v >> 63) as u64
}

pub fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// Reads fields from bytes. `None` when the data is too short or malformed.
pub struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub fn varint(&mut self) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    pub fn size(&mut self) -> Option<usize> {
        usize::try_from(self.varint()?).ok()
    }

    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.size()?;
        self.take(n)
    }
}

/// A bit string that is searched for at any bit position.
pub struct Pattern {
    /// The first bits, shifted to each place in a byte.
    masks: [u32; 8],
    bits: [u32; 8],
    len: u32,
}

impl Pattern {
    /// Uses up to 25 bits, so that four bytes hold them at any shift.
    pub fn new(bits: u64, len: u32) -> Self {
        let len = len.min(25);
        let mask = (1 << len) - 1;
        let at = |v: u32| std::array::from_fn(|i| v << i);
        Self {
            masks: at(mask),
            bits: at(bits as u32 & mask),
            len,
        }
    }

    /// First position from bit `from` on, and before `to`, where the bits are found.
    pub fn find(&self, data: &[u8], from: usize, to: usize) -> Option<usize> {
        let to = to.min((data.len() * 8 + 1).saturating_sub(self.len as usize));
        let mut at = from / 8;
        while at * 8 < to {
            at = self.skip(data, at);
            let reader = BitReader::new(data, at * 8);
            let word = reader.peek();
            for i in 0..8 {
                let p = at * 8 + i;
                if word as u32 & self.masks[i] == self.bits[i] && p >= from && p < to {
                    return Some(p);
                }
            }
            at += 1;
        }
        None
    }

    /// Skips bytes where the pattern does not start.
    fn skip(&self, data: &[u8], at: usize) -> usize {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::*;
            #[target_feature(enable = "avx2")]
            fn wide(p: &Pattern, data: &[u8], mut at: usize) -> usize {
                while let Some(chunk) = data.get(at..).and_then(|d| d.first_chunk::<35>()) {
                    // Four loads put every byte at the start of a lane once.
                    let load = |o: usize| {
                        let q = |i: usize| {
                            let i = o + i * 8;
                            i64::from_le_bytes(chunk[i..i + 8].try_into().expect("8 bytes"))
                        };
                        _mm256_setr_epi64x(q(0), q(1), q(2), q(3))
                    };
                    let v = [load(0), load(1), load(2), load(3)];
                    let mut found = [_mm256_setzero_si256(); 4];
                    for (&mask, &bits) in p.masks.iter().zip(&p.bits) {
                        let (mask, bits) = (
                            _mm256_set1_epi32(mask as i32),
                            _mm256_set1_epi32(bits as i32),
                        );
                        for (found, v) in found.iter_mut().zip(v) {
                            *found = _mm256_or_si256(
                                *found,
                                _mm256_cmpeq_epi32(_mm256_and_si256(v, mask), bits),
                            );
                        }
                    }
                    let lanes = found.map(|f| _mm256_movemask_epi8(f) as u32);
                    if lanes.iter().any(|&l| l > 0) {
                        // The lowest byte over all four loads comes first.
                        let first = lanes.iter().enumerate().filter(|(_, &l)| l > 0);
                        let first = first.map(|(i, l)| i + l.trailing_zeros() as usize);
                        return at + first.min().unwrap_or_default();
                    }
                    at += 32;
                }
                at
            }
            if is_x86_feature_detected!("avx2") {
                // SAFETY: the CPU has AVX2, the only requirement of this safe function.
                return unsafe { wide(self, data, at) };
            }
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip() {
        let values = [0, 1, 2, 7, 63, 64, 1000, 123_456, u64::from(u32::MAX)];
        let mut w = BitWriter::default();
        for k in [0, 1, 5, 17, 32] {
            for v in values.into_iter().filter(|v| v >> k < 100_000) {
                w.rice(v, k);
                let (code, len) = uniform_code(v, v + 1);
                w.put(code, len);
                let (code, len) = uniform_code(v, 2 * v + 3);
                w.put(code, len);
            }
        }
        let bytes = w.bytes().to_vec();
        let mut r = BitReader::new(&bytes, 0);
        for k in [0, 1, 5, 17, 32] {
            for v in values.into_iter().filter(|v| v >> k < 100_000) {
                assert_eq!(
                    (r.rice(k), r.uniform(v + 1), r.uniform(2 * v + 3)),
                    (v, v, v)
                );
            }
        }
        assert!(!r.over());
    }

    #[test]
    fn huffman_round_trip_with_steep_counts() {
        for n in [1usize, 2, 3, 40, 256] {
            let counts: Vec<u64> = (0..n)
                .map(|i| if i % 5 == 4 { 0 } else { 1 << (i % 50) })
                .collect();
            let code = Huffman::new(&counts);
            let mut w = BitWriter::default();
            let symbols: Vec<usize> = (0..n).filter(|i| i % 5 != 4).collect();
            for &s in &symbols {
                let (code, len) = code.code(s);
                w.put(code, len);
            }
            let mut table = vec![];
            code.save(&mut table);
            table.push(9);
            let (decoder, rest) = Decoder::load(&table).unwrap();
            assert_eq!(rest, [9]);
            let bytes = w.bytes().to_vec();
            let mut r = BitReader::new(&bytes, 0);
            assert!(symbols.iter().all(|&s| decoder.get(&mut r) == s));
        }
    }

    #[test]
    fn reader_stops_at_the_end() {
        let mut r = BitReader::new(&[0; 3], 0);
        assert_eq!(r.rice(3), 0);
        assert!(r.over());
        assert_eq!(Fields(&[0x80]).varint(), None);
        assert_eq!(Fields(&[5, 1]).bytes(), None);
        for v in [0, 1, -1, i64::MIN, i64::MAX] {
            assert_eq!(unzigzag(zigzag(v)), v);
        }
    }

    #[test]
    fn patterns_are_found_at_any_bit() {
        let mut seed = 1u64;
        let mut data = vec![0; 300];
        for b in &mut data {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            *b = (seed >> 60) as u8 * 17;
        }
        let bit = |i: usize| data[i / 8] >> (i % 8) & 1;
        for len in [9, 14, 25, 40] {
            for start in (0..2300).step_by(7) {
                let bits = (0..len)
                    .rev()
                    .fold(0, |v, i| v << 1 | u64::from(bit(start + i)));
                let pattern = Pattern::new(bits, len as u32);
                let used = len.min(25);
                for from in [0, start / 2, start, start + 1] {
                    let same = |&p: &usize| (0..used).all(|i| bit(p + i) == bit(start + i));
                    let want = (from..2401 - used).find(same);
                    assert_eq!(pattern.find(&data, from, 9999), want);
                    assert_eq!(
                        pattern.find(&data, from, start),
                        want.filter(|&p| p < start)
                    );
                }
            }
        }
    }
}
