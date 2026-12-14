//! Immutable, shareable attachment bytes with a digest computed at most once.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock};

/// Attachment bytes whose SHA-256 is computed on first use and then remembered.
///
/// Clones share one allocation. The bytes cannot change after construction, so a
/// remembered digest always describes them and checks against it stay fail-closed.
#[derive(Debug, Clone)]
pub struct PayloadBytes(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    bytes: Vec<u8>,
    sha256: OnceLock<String>,
}

impl PayloadBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0.bytes
    }

    /// Whether the digest is already known.
    pub(crate) fn is_hashed(&self) -> bool {
        self.0.sha256.get().is_some()
    }

    /// Identifies the allocation that clones share.
    pub(crate) fn allocation(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    /// Remember a digest computed together with others. It must describe these bytes.
    pub(crate) fn remember_sha256(&self, sha256: String) {
        debug_assert_eq!(sha256, crate::sha256::hex(&self.0.bytes));
        // Another thread may have computed the same digest first.
        let _ = self.0.sha256.set(sha256);
    }

    /// Lowercase hexadecimal SHA-256. Concurrent first callers wait for one computation.
    pub fn sha256(&self) -> &str {
        self.0
            .sha256
            .get_or_init(|| crate::sha256::hex(&self.0.bytes))
    }
}

impl From<Vec<u8>> for PayloadBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Inner {
            bytes,
            sha256: OnceLock::new(),
        }))
    }
}

impl Deref for PayloadBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsRef<[u8]> for PayloadBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl PartialEq<Vec<u8>> for PayloadBytes {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<const N: usize> PartialEq<&[u8; N]> for PayloadBytes {
    fn eq(&self, other: &&[u8; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq for PayloadBytes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.as_slice() == other.as_slice()
    }
}

impl Eq for PayloadBytes {}

const SAMPLES: usize = 8;
/// Distinct payloads sharing a length and samples are rare. Stop comparing beyond
/// this many so crafted input cannot force quadratic comparisons.
const MAX_CANDIDATES: usize = 8;

/// Length and sampled words.
type PoolKey = (usize, [u64; SAMPLES]);

/// Finds byte-identical payloads during one extraction without hashing their contents.
///
/// A length and a few sampled words select candidates, and only full equality
/// shares an allocation. A miss costs a duplicate allocation and digest, never a
/// wrong match.
#[derive(Default)]
pub(crate) struct PayloadPool {
    seen: Mutex<HashMap<PoolKey, Vec<PayloadBytes>>>,
}

impl PayloadPool {
    pub fn share(&self, bytes: Vec<u8>) -> PayloadBytes {
        let key = (bytes.len(), samples(&bytes));
        // Compare large payloads outside the lock.
        let candidates = self
            .seen
            .lock()
            .expect("payload pool poisoned")
            .get(&key)
            .cloned()
            .unwrap_or_default();
        if let Some(found) = candidates.iter().find(|c| c.as_slice() == bytes) {
            return found.clone();
        }
        let fresh = PayloadBytes::from(bytes);
        let mut seen = self.seen.lock().expect("payload pool poisoned");
        let entries = seen.entry(key).or_default();
        // Entries are append-only, so only those added since the first look remain.
        if let Some(found) = entries[candidates.len()..].iter().find(|c| **c == fresh) {
            return found.clone();
        }
        if entries.len() < MAX_CANDIDATES {
            entries.push(fresh.clone());
        }
        fresh
    }
}

/// Evenly spaced words including both ends. Inputs under eight bytes are zero-padded,
/// which is unambiguous because the length is part of the key.
fn samples(bytes: &[u8]) -> [u64; SAMPLES] {
    let last = bytes.len().saturating_sub(8);
    std::array::from_fn(|i| {
        // Divide first so the offset cannot overflow.
        let start = if i + 1 == SAMPLES {
            last
        } else {
            last / (SAMPLES - 1) * i
        };
        let mut word = [0; 8];
        let part = &bytes[start..bytes.len().min(start + 8)];
        word[..part.len()].copy_from_slice(part);
        u64::from_le_bytes(word)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(a: &PayloadBytes, b: &PayloadBytes) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }

    #[test]
    fn digest_matches_bytes_and_is_kept_by_clones() {
        let bytes = PayloadBytes::from(b"abc".to_vec());
        let clone = bytes.clone();
        assert_eq!(
            bytes.sha256(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(std::ptr::eq(bytes.sha256(), clone.sha256()));
    }

    #[test]
    fn only_identical_bytes_are_shared() {
        let pool = PayloadPool::default();
        for len in [0, 1, 7, 8, 9, 4096, 100_003] {
            let bytes = vec![7; len];
            let first = pool.share(bytes.clone());
            assert!(shared(&first, &pool.share(bytes)));
        }
        // Same length, and equal at every sampled position.
        let plain = vec![7; 100_003];
        let mut changed = plain.clone();
        changed[20] ^= 1;
        assert_eq!(samples(&plain), samples(&changed));
        let plain = pool.share(plain);
        let changed = pool.share(changed);
        assert_ne!(plain, changed);
        assert_ne!(plain.sha256(), changed.sha256());
    }

    #[test]
    fn crowded_candidates_stay_correct_without_sharing() {
        let pool = PayloadPool::default();
        for i in 0..2 * MAX_CANDIDATES {
            let mut bytes = vec![0; 4096];
            bytes[20] = i as u8;
            let got = pool.share(bytes.clone());
            assert_eq!(got.as_slice(), bytes);
            assert_eq!(shared(&got, &pool.share(bytes)), i < MAX_CANDIDATES);
        }
        assert_eq!(pool.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn concurrent_duplicates_share_one_allocation() {
        let pool = PayloadPool::default();
        let barrier = std::sync::Barrier::new(8);
        let all = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        pool.share(vec![3; 1 << 20])
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(all.iter().all(|bytes| shared(bytes, &all[0])));
    }
}
