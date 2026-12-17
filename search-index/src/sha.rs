//! SHA-256.
//!
//! On x86 machines with AVX2 but without SHA instructions the `sha2` crate falls back to
//! plain code. The version here needs about half the time there. Other machines use the
//! crate.
use std::fmt::Write;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub type Digest = [u8; 32];

pub fn hex(digest: &[u8]) -> String {
    digest.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Digest of one message.
pub fn sha256(data: &[u8]) -> Digest {
    let mut h = Hasher::default();
    h.update(data);
    h.finish()
}

/// SHA-256 of a stream.
pub struct Hasher {
    state: [u32; 8],
    tail: Vec<u8>,
    len: u64,
}

impl Default for Hasher {
    fn default() -> Self {
        Self {
            state: IV,
            tail: Vec::with_capacity(64),
            len: 0,
        }
    }
}

impl Hasher {
    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.tail.is_empty() {
            let n = data.len().min(64 - self.tail.len());
            self.tail.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.tail.len() < 64 {
                return;
            }
            compress(&mut self.state, self.tail.as_chunks().0);
            self.tail.clear();
        }
        let (blocks, rest) = data.as_chunks();
        compress(&mut self.state, blocks);
        self.tail.extend_from_slice(rest);
    }

    pub fn finish(mut self) -> Digest {
        let end = padding(&self.tail, self.len);
        compress(&mut self.state, end.as_chunks().0);
        digest(&self.state)
    }
}

/// The last one or two blocks of a message of `len` bytes that ends in `tail`.
fn padding(tail: &[u8], len: u64) -> Vec<u8> {
    let mut end = tail.to_vec();
    end.push(0x80);
    end.resize((end.len() + 8).next_multiple_of(64) - 8, 0);
    end.extend((len * 8).to_be_bytes());
    end
}

fn digest(state: &[u32; 8]) -> Digest {
    let mut out = [0; 32];
    for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        o.copy_from_slice(&w.to_be_bytes());
    }
    out
}

fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    #[cfg(target_arch = "x86_64")]
    if one::available() {
        // SAFETY: the CPU has the features this otherwise safe function is compiled for.
        return unsafe { one::compress(state, blocks) };
    }
    sha2::block_api::compress256(state, blocks);
}

/// One stream, with the message schedule of two blocks at a time in vector registers.
#[cfg(target_arch = "x86_64")]
mod one {
    use super::K;
    use std::arch::x86_64::*;

    pub fn available() -> bool {
        is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("bmi1")
            && is_x86_feature_detected!("bmi2")
            && !is_x86_feature_detected!("sha")
    }

    macro_rules! round {
        ($a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident $wk:expr, $ab:ident $bc:ident) => {
            let s1 = $e.rotate_right(6) ^ $e.rotate_right(11) ^ $e.rotate_right(25);
            // The two halves of the choice function never overlap, so they can be added.
            *$h = $h
                .wrapping_add($wk)
                .wrapping_add(*$e & *$f)
                .wrapping_add(!*$e & *$g)
                .wrapping_add(s1);
            *$d = $d.wrapping_add(*$h);
            let s0 = $a.rotate_right(2) ^ $a.rotate_right(13) ^ $a.rotate_right(22);
            $ab = *$a ^ *$b;
            *$h = $h.wrapping_add(s0).wrapping_add(*$b ^ ($ab & $bc));
        };
    }

    macro_rules! eight {
        ($v:ident $ab:ident $bc:ident $x:expr, $y:expr) => {
            let [a, b, c, d, e, f, g, h] = &mut $v;
            let (x, y): (&[u32], &[u32]) = ($x, $y);
            round!(a b c d e f g h x[0], $ab $bc);
            round!(h a b c d e f g x[1], $bc $ab);
            round!(g h a b c d e f x[2], $ab $bc);
            round!(f g h a b c d e x[3], $bc $ab);
            round!(e f g h a b c d y[0], $ab $bc);
            round!(d e f g h a b c y[1], $bc $ab);
            round!(c d e f g h a b y[2], $ab $bc);
            round!(b c d e f g h a y[3], $bc $ab);
        };
    }

    /// Adds `K` and splits the sum into the words of the first and second block.
    #[target_feature(enable = "avx2,bmi1,bmi2")]
    fn with_k(w: __m256i, i: usize) -> [u32; 8] {
        let k = |j: usize| K[i * 4 + j] as i32;
        let k = _mm256_setr_epi32(k(0), k(1), k(2), k(3), k(0), k(1), k(2), k(3));
        let sum = _mm256_add_epi32(w, k);
        let (lo, hi) = (
            _mm256_castsi256_si128(sum),
            _mm256_extracti128_si256::<1>(sum),
        );
        let q = [
            _mm_cvtsi128_si64(lo) as u64,
            _mm_extract_epi64::<1>(lo) as u64,
            _mm_cvtsi128_si64(hi) as u64,
            _mm_extract_epi64::<1>(hi) as u64,
        ];
        std::array::from_fn(|i| (q[i / 2] >> (i % 2 * 32)) as u32)
    }

    /// The next four message words of both blocks.
    #[target_feature(enable = "avx2,bmi1,bmi2")]
    fn extend(w0: __m256i, w1: __m256i, w2: __m256i, w3: __m256i) -> __m256i {
        let add = |a, b| _mm256_add_epi32(a, b);
        let xor = |a, b| _mm256_xor_si256(a, b);
        let x = _mm256_alignr_epi8::<4>(w1, w0);
        let s0 = xor(
            xor(
                xor(_mm256_srli_epi32::<7>(x), _mm256_slli_epi32::<25>(x)),
                xor(_mm256_srli_epi32::<18>(x), _mm256_slli_epi32::<14>(x)),
            ),
            _mm256_srli_epi32::<3>(x),
        );
        let sum = add(add(w0, s0), _mm256_alignr_epi8::<4>(w3, w2));
        // The last two words depend on the first two.
        let sigma = |x| {
            let y = xor(_mm256_srli_epi64::<17>(x), _mm256_srli_epi64::<19>(x));
            xor(y, _mm256_srli_epi32::<10>(x))
        };
        let low = sigma(_mm256_shuffle_epi32::<0b11_11_10_10>(w3));
        let sum = add(
            sum,
            _mm256_srli_si256::<8>(_mm256_shuffle_epi32::<0b10_00_00_00>(low)),
        );
        let high = sigma(_mm256_shuffle_epi32::<0b01_01_00_00>(sum));
        add(
            sum,
            _mm256_slli_si256::<8>(_mm256_shuffle_epi32::<0b00_00_10_00>(high)),
        )
    }

    #[target_feature(enable = "avx2,bmi1,bmi2")]
    pub fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
        let swap = _mm256_setr_epi8(
            3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12, 3, 2, 1, 0, 7, 6, 5, 4, 11, 10,
            9, 8, 15, 14, 13, 12,
        );
        let mut wk = [[0u32; 8]; 16];
        for pair in blocks.chunks(2) {
            let (first, second) = (&pair[0], &pair[pair.len() - 1]);
            let load = |i: usize| {
                let half = |b: &[u8; 64]| {
                    let q = |j: usize| {
                        let q = &b[i * 16 + j..i * 16 + j + 8];
                        i64::from_le_bytes(q.try_into().expect("8 bytes"))
                    };
                    _mm_set_epi64x(q(8), q(0))
                };
                _mm256_shuffle_epi8(_mm256_set_m128i(half(second), half(first)), swap)
            };
            let (mut w0, mut w1, mut w2, mut w3) = (load(0), load(1), load(2), load(3));
            let mut v = *state;
            let (mut ab, mut bc) = (0, v[1] ^ v[2]);
            // Rounds of the first block overlap the schedule of both.
            for i in 0..8 {
                (wk[i * 2], wk[i * 2 + 1]) = (with_k(w0, i * 2), with_k(w1, i * 2 + 1));
                if i < 6 {
                    let w4 = extend(w0, w1, w2, w3);
                    let w5 = extend(w1, w2, w3, w4);
                    (w0, w1, w2, w3) = (w2, w3, w4, w5);
                } else {
                    (w0, w1) = (w2, w3);
                }
                eight!(v ab bc &wk[i * 2][..4], &wk[i * 2 + 1][..4]);
            }
            for (s, x) in state.iter_mut().zip(v) {
                *s = s.wrapping_add(x);
            }
            if pair.len() == 2 {
                let mut v = *state;
                (ab, bc) = (0, v[1] ^ v[2]);
                for four in wk.as_chunks::<2>().0 {
                    eight!(v ab bc &four[0][4..], &four[1][4..]);
                }
                for (s, x) in state.iter_mut().zip(v) {
                    *s = s.wrapping_add(x);
                }
            }
            let _ = ab;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest as _;

    #[test]
    fn equals_the_reference() {
        let data: Vec<u8> = (0..1500u32).map(|i| ((i * i) >> 3) as u8).collect();
        for n in 0..data.len() {
            let want: Digest = sha2::Sha256::digest(&data[..n]).into();
            assert_eq!(sha256(&data[..n]), want);
            let mut parts = Hasher::default();
            data[..n].chunks(1 + n % 200).for_each(|c| parts.update(c));
            assert_eq!(parts.finish(), want);
        }
    }
}
