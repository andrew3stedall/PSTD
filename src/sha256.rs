//! SHA-256 of many inputs at once.
//!
//! Processors without SHA instructions hash one input slowly, but AVX2 can advance
//! eight independent inputs in the time of about two. Everything else uses the
//! `sha2` implementation, which also finishes inputs too long to share a group.

use sha2::{Digest, Sha256};

/// Digest of no bytes at all.
pub(crate) const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Lowercase hexadecimal SHA-256 of each input, in order.
pub(crate) fn hex_all(inputs: &[&[u8]]) -> Vec<String> {
    #[cfg(target_arch = "x86_64")]
    if inputs.len() >= lanes::MIN_INPUTS
        && is_x86_feature_detected!("avx2")
        && !is_x86_feature_detected!("sha")
    {
        // SAFETY: the required processor feature was detected just above.
        #[allow(unsafe_code)]
        let digests = unsafe { lanes::digest_all(inputs) };
        return digests.into_iter().map(crate::hexenc::encode).collect();
    }
    inputs.iter().map(|input| hex(input)).collect()
}

pub(crate) fn hex(input: &[u8]) -> String {
    crate::hexenc::encode(Sha256::digest(input))
}

#[cfg(target_arch = "x86_64")]
mod lanes {
    use sha2::block_api::compress256;

    const LANES: usize = 8;
    /// Below this, unused lanes cost more than sharing saves.
    pub const MIN_INPUTS: usize = 3;

    type Block = [u8; 64];
    /// One 32-bit word from each lane. The compiler keeps it in one vector register.
    type Words = [u32; LANES];

    const INITIAL: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    #[rustfmt::skip]
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    /// The padded blocks of one input, without copying its complete blocks.
    struct Blocks<'a> {
        full: &'a [Block],
        tail: [Block; 2],
        tail_len: usize,
        next: usize,
    }

    impl<'a> Blocks<'a> {
        fn new(input: &'a [u8]) -> Self {
            let (full, rest) = input.as_chunks::<64>();
            let mut tail = [[0; 64]; 2];
            tail[0][..rest.len()].copy_from_slice(rest);
            tail[0][rest.len()] = 0x80;
            let tail_len = if rest.len() < 56 { 1 } else { 2 };
            let bits = (input.len() as u64) << 3;
            tail[tail_len - 1][56..].copy_from_slice(&bits.to_be_bytes());
            Self {
                full,
                tail,
                tail_len,
                next: 0,
            }
        }

        fn remaining(&self) -> usize {
            self.full.len() + self.tail_len - self.next
        }

        fn current(&self) -> &Block {
            match self.full.get(self.next) {
                Some(block) => block,
                None => &self.tail[self.next - self.full.len()],
            }
        }
    }

    struct Lane<'a> {
        input: usize,
        blocks: Blocks<'a>,
    }

    #[target_feature(enable = "avx2")]
    pub fn digest_all(inputs: &[&[u8]]) -> Vec<[u8; 32]> {
        let mut digests = vec![[0; 32]; inputs.len()];
        // Longest first, so that lanes run out of work at about the same time.
        let mut order: Vec<usize> = (0..inputs.len()).collect();
        order.sort_unstable_by_key(|&input| std::cmp::Reverse(inputs[input].len()));
        let mut waiting = order.into_iter().map(|input| Lane {
            input,
            blocks: Blocks::new(inputs[input]),
        });
        let mut lanes: [Option<Lane>; LANES] = std::array::from_fn(|_| waiting.next());
        let mut state: [Words; 8] = INITIAL.map(|word| [word; LANES]);
        const IDLE: Block = [0; 64];
        loop {
            let active = lanes.iter().flatten().count();
            if active < MIN_INPUTS {
                break;
            }
            // No lane finishes before the shortest one does.
            let steps = lanes.iter().flatten().map(|lane| lane.blocks.remaining());
            for _ in 0..steps.min().unwrap_or(0) {
                let blocks = std::array::from_fn(|lane| match &lanes[lane] {
                    Some(lane) => lane.blocks.current(),
                    None => &IDLE,
                });
                compress(&mut state, &blocks);
                for lane in lanes.iter_mut().flatten() {
                    lane.blocks.next += 1;
                }
            }
            for (index, slot) in lanes.iter_mut().enumerate() {
                if slot
                    .as_ref()
                    .is_some_and(|lane| lane.blocks.remaining() > 0)
                {
                    continue;
                }
                if let Some(done) = slot.take() {
                    digests[done.input] = digest(&column(&state, index));
                }
                *slot = waiting.next();
                for (words, initial) in state.iter_mut().zip(INITIAL) {
                    words[index] = initial;
                }
            }
        }
        // Too few inputs are left to share work.
        for (index, slot) in lanes.iter().enumerate() {
            if let Some(Lane { input, blocks }) = slot {
                let mut state = column(&state, index);
                let full = blocks.full.len();
                compress256(&mut state, &blocks.full[blocks.next.min(full)..]);
                let tail = blocks.next.saturating_sub(full)..blocks.tail_len;
                compress256(&mut state, &blocks.tail[tail]);
                digests[*input] = digest(&state);
            }
        }
        digests
    }

    fn column(state: &[Words; 8], lane: usize) -> [u32; 8] {
        state.map(|words| words[lane])
    }

    fn digest(state: &[u32; 8]) -> [u8; 32] {
        let mut out = [0; 32];
        for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
            *bytes = word.to_be_bytes();
        }
        out
    }

    #[inline(always)]
    fn each(word: impl Fn(usize) -> u32) -> Words {
        let mut words = [0; LANES];
        for (lane, out) in words.iter_mut().enumerate() {
            *out = word(lane);
        }
        words
    }

    #[inline(always)]
    fn add(a: Words, b: Words) -> Words {
        each(|i| a[i].wrapping_add(b[i]))
    }

    /// FIPS 180-4 section 6.2.2, applied to every lane.
    #[target_feature(enable = "avx2")]
    fn compress(state: &mut [Words; 8], blocks: &[&Block; LANES]) {
        let mut schedule: [Words; 16] = [[0; LANES]; 16];
        for (word, out) in schedule.iter_mut().enumerate() {
            *out = each(|lane| u32::from_be_bytes(blocks[lane].as_chunks::<4>().0[word]));
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for round in 0..64 {
            if round >= 16 {
                let w = |back: usize| schedule[(round - back) & 15];
                let (w2, w15) = (w(2), w(15));
                let s0 = each(|i| w15[i].rotate_right(7) ^ w15[i].rotate_right(18) ^ (w15[i] >> 3));
                let s1 = each(|i| w2[i].rotate_right(17) ^ w2[i].rotate_right(19) ^ (w2[i] >> 10));
                schedule[round & 15] = add(add(w(16), s0), add(w(7), s1));
            }
            let s1 = each(|i| e[i].rotate_right(6) ^ e[i].rotate_right(11) ^ e[i].rotate_right(25));
            let choice = each(|i| g[i] ^ (e[i] & (f[i] ^ g[i])));
            let t1 = add(
                add(add(h, s1), add(choice, [ROUND[round]; LANES])),
                schedule[round & 15],
            );
            let s0 = each(|i| a[i].rotate_right(2) ^ a[i].rotate_right(13) ^ a[i].rotate_right(22));
            let majority = each(|i| (a[i] & b[i]) | (c[i] & (a[i] | b[i])));
            h = g;
            g = f;
            f = e;
            e = add(d, t1);
            d = c;
            c = b;
            b = a;
            a = add(t1, add(s0, majority));
        }
        for (words, new) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *words = add(*words, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{hex, hex_all, EMPTY};

    /// Repeatable bytes that differ between inputs.
    fn input(seed: usize, len: usize) -> Vec<u8> {
        let mut state = seed as u32 ^ 0x9e37_79b9;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn every_length_and_group_size_matches_the_reference() {
        // All padding boundaries, then very uneven groups of every small size.
        let mut groups = vec![(0..300).collect::<Vec<_>>()];
        for count in 0..20 {
            groups.push((0..count).map(|i| (i * 7919) % 1000).collect());
            groups.push(
                (0..count)
                    .map(|i| if i == 3 { 70_000 } else { i })
                    .collect(),
            );
        }
        for lengths in groups {
            let inputs: Vec<_> = lengths
                .iter()
                .enumerate()
                .map(|(seed, &len)| input(seed, len))
                .collect();
            let slices: Vec<_> = inputs.iter().map(Vec::as_slice).collect();
            let expected: Vec<_> = slices.iter().map(|input| hex(input)).collect();
            assert_eq!(hex_all(&slices), expected, "{lengths:?}");
        }
    }

    #[test]
    fn known_answers() {
        let inputs = [b"abc".as_slice(), b"", b"abc", b"abc"];
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hex_all(&inputs), [abc, EMPTY, abc, abc]);
    }
}
