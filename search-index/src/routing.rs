//! Bucket-transposed 64-bit blocked Bloom filters for routing queries and deltas across parts.
//!
//! Up to 64 parts share one immutable routing pack (`mailrt02`). For each hash bucket, the
//! 64-bit filter words of all parts in the group sit contiguously, so checking one word,
//! facet, or message key against all 64 parts takes a single verified 4 KiB page read.
//!
//! Parts share most of their words, so a bucket holds much the same words in every part.
//! Each part of a group therefore probes its own bits, and each group its own bucket: a
//! word that passes one part's filter by chance is not more likely to pass the others.
use crate::{
    bits::Fields,
    pack::{Finished, PAGE},
    read::{damaged, next_pack_id, PackRef, PageCache, Reads},
    store::Store,
    text::hash_bytes,
    Res,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

pub const ROUTING_MAGIC: &[u8; 8] = b"mailrt02";
pub const ROUTING_GROUP: usize = 64;
/// Items of the largest part of a group per 64-bit bucket, and bits set per item.
const LOAD: u32 = 6;
const PROBES: u32 = 5;

/// Which of the three filters in a routing pack to probe.
#[derive(Clone, Copy)]
pub enum FilterKind {
    Word,
    Facet,
    Key,
}

fn splitmix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Bucket of an item in the group with seed `seed`.
#[inline(always)]
fn bucket(hash: u64, seed: u64, buckets: u32) -> usize {
    ((u128::from(splitmix(hash ^ seed)) * u128::from(buckets)) >> 64) as usize
}

/// Bits of an item in the filter of slot `slot` of the group with seed `seed`.
#[inline(always)]
fn mask(hash: u64, seed: u64, slot: usize) -> u64 {
    let salt = (slot as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let h = splitmix(hash ^ seed.rotate_left(32) ^ salt);
    (0..PROBES).fold(0, |m, i| m | 1 << (h >> (6 * i) & 63))
}

/// Number of buckets for a filter whose largest part has `items` items.
fn buckets(items: u32) -> u32 {
    items.div_ceil(LOAD)
}

/// Distinct item hashes collected while building one part.
#[derive(Default)]
pub struct PartHashes {
    pub words: Vec<u64>,
    pub facets: Vec<u64>,
    pub keys: Vec<u64>,
}

impl PartHashes {
    pub fn bytes(&self) -> usize {
        (self.words.len() + self.facets.len() + self.keys.len()) * 8
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bytes());
        for list in [&self.words, &self.facets, &self.keys] {
            for &h in list {
                out.extend_from_slice(&h.to_le_bytes());
            }
        }
        out
    }
}

/// Stored hashes for one part, either in memory or spilled to a scratch file.
pub struct SavedHashes {
    pub counts: [u32; 3],
    storage: Storage,
}

enum Storage {
    Memory(PartHashes),
    Disk(u64),
}

/// Holds `PartHashes` across a build within a fixed RAM budget, spilling excess to a scratch file.
pub struct HashStore<'a> {
    store: &'a Store,
    limit: usize,
    inner: Mutex<HashStoreInner>,
}

struct HashStoreInner {
    used: usize,
    file: Option<File>,
    file_len: u64,
}

impl<'a> HashStore<'a> {
    pub fn new(store: &'a Store, limit: usize) -> Self {
        Self {
            store,
            limit,
            inner: Mutex::new(HashStoreInner {
                used: 0,
                file: None,
                file_len: 0,
            }),
        }
    }

    pub fn save(&self, hashes: PartHashes) -> Res<SavedHashes> {
        let counts = [
            hashes.words.len() as u32,
            hashes.facets.len() as u32,
            hashes.keys.len() as u32,
        ];
        let bytes = hashes.bytes();
        let mut inner = crate::flow::lock(&self.inner);
        if inner.used + bytes <= self.limit {
            inner.used += bytes;
            return Ok(SavedHashes {
                counts,
                storage: Storage::Memory(hashes),
            });
        }
        let encoded = hashes.encode();
        drop(hashes);
        if inner.file.is_none() {
            inner.file = Some(self.store.scratch()?);
        }
        let off = inner.file_len;
        let file = inner.file.as_mut().expect("opened above");
        file.seek(SeekFrom::Start(off))?;
        file.write_all(&encoded)?;
        inner.file_len += encoded.len() as u64;
        Ok(SavedHashes {
            counts,
            storage: Storage::Disk(off),
        })
    }

    /// Builds a `mailrt02` routing pack for up to 64 parts, building L2-resident per-slot
    /// filters in parallel before transposing into bucket-major layout. `seed` sets the
    /// buckets and bits of the group, and is kept in its footer.
    pub fn build_group(&self, saved: &[SavedHashes], seed: u64, threads: usize) -> Res<Finished> {
        let p = saved.len();
        assert!((1..=ROUTING_GROUP).contains(&p));
        let max_c = |k: usize| saved.iter().map(|s| s.counts[k]).max().unwrap_or(0);
        let word_buckets = buckets(max_c(0));
        let facet_buckets = buckets(max_c(1));
        let key_buckets = buckets(max_c(2));
        let total_buckets = word_buckets as usize + facet_buckets as usize + key_buckets as usize;
        let word_off = 0usize;
        let facet_off = word_buckets as usize;
        let key_off = facet_off + facet_buckets as usize;

        let build_slot = |slot: usize, hashes: &PartHashes| -> Vec<u64> {
            let mut buf = vec![0u64; total_buckets];
            for (list, base, n) in [
                (&hashes.words, word_off, word_buckets),
                (&hashes.facets, facet_off, facet_buckets),
                (&hashes.keys, key_off, key_buckets),
            ] {
                let dst = &mut buf[base..base + n as usize];
                for &h in list {
                    dst[bucket(h, seed, n)] |= mask(h, seed, slot);
                }
            }
            buf
        };

        let slot_bufs: Mutex<Vec<Vec<u64>>> = Mutex::new(vec![Vec::new(); p]);
        let mem_slots: Vec<usize> = saved
            .iter()
            .enumerate()
            .filter_map(|(i, s)| matches!(s.storage, Storage::Memory(_)).then_some(i))
            .collect();
        if !mem_slots.is_empty() {
            crate::flow::parallel(threads, mem_slots.len(), |mi| {
                let slot = mem_slots[mi];
                if let Storage::Memory(h) = &saved[slot].storage {
                    let buf = build_slot(slot, h);
                    crate::flow::lock(&slot_bufs)[slot] = buf;
                }
                Ok(())
            })?;
        }
        let mut slot_bufs = slot_bufs
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inner = crate::flow::lock(&self.inner);
        let mut raw = vec![];
        for (slot, s) in saved.iter().enumerate() {
            if let Storage::Disk(off) = s.storage {
                let total =
                    (s.counts[0] as usize + s.counts[1] as usize + s.counts[2] as usize) * 8;
                raw.resize(total, 0);
                let file = inner.file.as_mut().expect("file created on spill");
                file.seek(SeekFrom::Start(off))?;
                file.read_exact(&mut raw)?;
                let mut pos = 0usize;
                let mut take_list = |n: u32| -> Vec<u64> {
                    let bytes = n as usize * 8;
                    let slice = &raw[pos..pos + bytes];
                    pos += bytes;
                    slice
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .map(|b| u64::from_le_bytes(*b))
                        .collect()
                };
                let h = PartHashes {
                    words: take_list(s.counts[0]),
                    facets: take_list(s.counts[1]),
                    keys: take_list(s.counts[2]),
                };
                slot_bufs[slot] = build_slot(slot, &h);
            }
        }
        drop(inner);

        let data_len = ROUTING_MAGIC.len() + total_buckets * p * 8;
        let pages = data_len.div_ceil(PAGE);
        let mut out = Vec::with_capacity(data_len + pages * 4 + 256);
        out.extend_from_slice(ROUTING_MAGIC);
        // Transpose per-slot filters into bucket-major layout.
        for b in 0..total_buckets {
            for sb in &slot_bufs {
                out.extend_from_slice(&sb[b].to_le_bytes());
            }
        }
        drop(slot_bufs);
        let table: Vec<u8> = if threads > 1 && pages >= 256 {
            let chunk_pages = pages.div_ceil(threads).max(64);
            let chunks: Vec<(usize, &[u8])> = out.chunks(chunk_pages * PAGE).enumerate().collect();
            let parts = Mutex::new(vec![Vec::new(); chunks.len()]);
            crate::flow::parallel(threads, chunks.len(), |ci| {
                let (_, data) = chunks[ci];
                let crcs: Vec<u8> = data
                    .chunks(PAGE)
                    .flat_map(|pg| crc32fast::hash(pg).to_le_bytes())
                    .collect();
                crate::flow::lock(&parts)[ci] = crcs;
                Ok(())
            })?;
            let parts = parts
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut table = Vec::with_capacity(pages * 4);
            for c in parts {
                table.extend_from_slice(&c);
            }
            table
        } else {
            out.chunks(PAGE)
                .flat_map(|pg| crc32fast::hash(pg).to_le_bytes())
                .collect()
        };
        out.extend_from_slice(&table);
        let footer_start = out.len();
        for n in [p as u32, word_buckets, facet_buckets, key_buckets] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(&seed.to_le_bytes());
        out.extend(
            table
                .chunks(PAGE)
                .flat_map(|pg| crc32fast::hash(pg).to_le_bytes()),
        );
        Ok(Finished {
            footer_len: (out.len() - footer_start) as u32,
            footer_crc: crc32fast::hash(&out[footer_start..]),
            bytes: out,
        })
    }
}

/// An open `mailrt02` routing pack. Every page is checked against the footer before use.
pub struct RoutingPack {
    file: File,
    pub parts: usize,
    word_buckets: u32,
    facet_buckets: u32,
    key_buckets: u32,
    seed: u64,
    data_len: u64,
    /// Where the checksum table starts, the checksums of its pages, and its 4096-byte
    /// pages once read and checked.
    table_at: u64,
    table_crcs: Vec<u32>,
    table: Vec<OnceLock<Box<[u8]>>>,
    /// Distinct for each pack opened by the process.
    id: u64,
    cache: Option<(u64, Arc<PageCache>)>,
}

impl RoutingPack {
    /// Opens a pack by reading its magic and footer. Pages of its checksum table are read
    /// when a filter page they cover is first needed.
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
        let mut magic = [0; ROUTING_MAGIC.len()];
        file.read_exact_at(&mut magic, 0)?;
        reads.add(1, magic.len() as u64);
        if magic != *ROUTING_MAGIC {
            return Err("a routing pack has another format; build the index again".into());
        }
        let rest = want.bytes - u64::from(want.footer_len);
        let pages = rest.div_ceil(PAGE as u64 + 4);
        let data_len = rest.checked_sub(pages * 4).ok_or_else(damaged)?;
        let mut footer = vec![0; want.footer_len as usize];
        file.read_exact_at(&mut footer, rest)?;
        reads.add(1, footer.len() as u64);
        if crc32fast::hash(&footer) != want.footer_crc {
            return Err(damaged());
        }
        let mut f = Fields(&footer);
        let parts = f.u32().ok_or_else(damaged)? as usize;
        let word_buckets = f.u32().ok_or_else(damaged)?;
        let facet_buckets = f.u32().ok_or_else(damaged)?;
        let key_buckets = f.u32().ok_or_else(damaged)?;
        let seed = f.u64().ok_or_else(damaged)?;
        if parts == 0 || parts > ROUTING_GROUP {
            return Err(damaged());
        }
        let total_buckets =
            u64::from(word_buckets) + u64::from(facet_buckets) + u64::from(key_buckets);
        let expected_len = ROUTING_MAGIC.len() as u64
            + total_buckets
                .checked_mul(parts as u64)
                .and_then(|v| v.checked_mul(8))
                .ok_or_else(damaged)?;
        if expected_len != data_len || data_len.div_ceil(PAGE as u64) != pages {
            return Err(damaged());
        }
        let table_pages = (pages * 4).div_ceil(PAGE as u64) as usize;
        let crc_bytes = f
            .take(table_pages.checked_mul(4).ok_or_else(damaged)?)
            .ok_or_else(damaged)?;
        if !f.0.is_empty() {
            return Err(damaged());
        }
        let table_crcs = crc_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        Ok(Self {
            file,
            parts,
            word_buckets,
            facet_buckets,
            key_buckets,
            seed,
            data_len,
            table_at: data_len,
            table_crcs,
            table: (0..table_pages).map(|_| OnceLock::new()).collect(),
            id: next_pack_id(),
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
                let pages = self.data_len.div_ceil(PAGE as u64) as usize;
                let mut buf = vec![0; (pages - t * per).min(per) * 4];
                self.file
                    .read_exact_at(&mut buf, self.table_at + (t * PAGE) as u64)?;
                if crc32fast::hash(&buf) != self.table_crcs[t] {
                    return Err(damaged());
                }
                lock.get_or_init(|| buf.into())
            }
        };
        let at = page as usize % per * 4;
        let b = table.get(at..at + 4).ok_or_else(damaged)?;
        Ok(u32::from_le_bytes(b.try_into()?))
    }

    /// Page `page` of the filters, checked.
    fn page(&self, page: u32) -> Res<Arc<[u8]>> {
        let start = u64::from(page) * PAGE as u64;
        let len = (self.data_len - start).min(PAGE as u64) as usize;
        if let Some((pack_id, cache)) = &self.cache {
            if let Some(hit) = cache.get(*pack_id, page) {
                if hit.len() != len {
                    return Err(damaged());
                }
                return Ok(hit);
            }
        }
        let mut buf = vec![0; len];
        self.file.read_exact_at(&mut buf, start)?;
        if crc32fast::hash(&buf) != self.crc(page)? {
            return Err(damaged());
        }
        let buf: Arc<[u8]> = buf.into();
        if let Some((pack_id, cache)) = &self.cache {
            cache.insert(*pack_id, page, buf.clone());
        }
        Ok(buf)
    }

    /// Returns a bitmask of the parts in this group (`0..self.parts`) that may contain `item`.
    pub fn may_have(&self, kind: FilterKind, item: &[u8], reads: &Reads) -> Res<u64> {
        reads.check()?;
        let (base, buckets) = match kind {
            FilterKind::Word => (8u64, self.word_buckets),
            FilterKind::Facet => (
                8u64 + u64::from(self.word_buckets) * self.parts as u64 * 8,
                self.facet_buckets,
            ),
            FilterKind::Key => (
                8u64 + (u64::from(self.word_buckets) + u64::from(self.facet_buckets))
                    * self.parts as u64
                    * 8,
                self.key_buckets,
            ),
        };
        if buckets == 0 {
            return Ok(0);
        }
        let hash = hash_bytes(item);
        let b = bucket(hash, self.seed, buckets);
        let start = base + b as u64 * self.parts as u64 * 8;
        let end = start + self.parts as u64 * 8;
        if end > self.data_len {
            return Err(damaged());
        }
        let page = PAGE as u64;
        let first = (start / page) as u32;
        let last = end.div_ceil(page) as u32;
        reads.add(
            1,
            (u64::from(last) * page).min(self.data_len) - u64::from(first) * page,
        );
        let per = (PAGE / 4) as u32;
        let pages = self.data_len.div_ceil(page) as u32;
        for t in first / per..=(last - 1) / per {
            let len = (pages - t * per).min(per) * 4;
            reads.table_page(self.id, t as usize, len.into());
        }
        let mut row = Vec::with_capacity(self.parts * 8);
        for p in first..last {
            let data = self.page(p)?;
            let from = start.saturating_sub(u64::from(p) * page) as usize;
            let to = ((end - u64::from(p) * page) as usize).min(data.len());
            row.extend_from_slice(&data[from..to]);
        }
        let mut hits = 0u64;
        for (slot, chunk) in row.as_chunks::<8>().0.iter().enumerate() {
            let m = mask(hash, self.seed, slot);
            if u64::from_le_bytes(*chunk) & m == m {
                hits |= 1u64 << slot;
            }
        }
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!("test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn routing_pack_round_trip_spill_and_damage() {
        let dir = TempDir::new("routing");
        let store = Store::open(&dir.0).unwrap();
        // Force disk spill after the first part so both Memory and Disk paths are exercised.
        let hs = HashStore::new(&store, 128);
        let mut saved = Vec::new();
        for slot in 0..5usize {
            let mut ph = PartHashes::default();
            for i in 0..40 {
                ph.words
                    .push(hash_bytes(format!("word-{slot}-{i}").as_bytes()));
            }
            ph.facets
                .push(hash_bytes(format!("facet-{slot}").as_bytes()));
            ph.keys.push(hash_bytes(format!("key-{slot}").as_bytes()));
            saved.push(hs.save(ph).unwrap());
        }
        let finished = hs.build_group(&saved, 7, 2).unwrap();
        let pack_path = dir.0.join("rt.pack");
        std::fs::write(&pack_path, &finished.bytes).unwrap();
        let want = PackRef {
            bytes: finished.bytes.len() as u64,
            footer_len: finished.footer_len,
            footer_crc: finished.footer_crc,
        };
        let cache = Arc::new(PageCache::default());
        let reads = Reads::default();
        let rp = RoutingPack::open(&pack_path, want, Some((1, cache.clone())), &reads).unwrap();
        assert_eq!(rp.parts, 5);
        for slot in 0..5usize {
            let wm = rp
                .may_have(
                    FilterKind::Word,
                    format!("word-{slot}-7").as_bytes(),
                    &reads,
                )
                .unwrap();
            assert_ne!(wm & (1 << slot), 0);
            let fm = rp
                .may_have(
                    FilterKind::Facet,
                    format!("facet-{slot}").as_bytes(),
                    &reads,
                )
                .unwrap();
            assert_ne!(fm & (1 << slot), 0);
            let km = rp
                .may_have(FilterKind::Key, format!("key-{slot}").as_bytes(), &reads)
                .unwrap();
            assert_ne!(km & (1 << slot), 0);
        }
        // Corrupt a data byte and verify CRC-32 rejects it on an uncached open.
        let mut bad = finished.bytes.clone();
        bad[16] ^= 1;
        let bad_path = dir.0.join("bad.pack");
        std::fs::write(&bad_path, &bad).unwrap();
        let bad_rp = RoutingPack::open(&bad_path, want, None, &Reads::default()).unwrap();
        let mut caught = false;
        for i in 0..64 {
            if bad_rp
                .may_have(FilterKind::Word, format!("word-0-{i}").as_bytes(), &reads)
                .is_err()
            {
                caught = true;
                break;
            }
        }
        assert!(caught);
        // Corrupt footer byte and verify open fails immediately.
        let mut bad_footer = finished.bytes;
        *bad_footer.last_mut().unwrap() ^= 1;
        std::fs::write(&bad_path, &bad_footer).unwrap();
        assert!(RoutingPack::open(&bad_path, want, None, &Reads::default()).is_err());
    }

    #[test]
    fn parts_with_the_same_words_do_not_share_false_positives() {
        let dir = TempDir::new("routing-fp");
        let store = Store::open(&dir.0).unwrap();
        let hs = HashStore::new(&store, 1 << 30);
        let words: Vec<u64> = (0..3000)
            .map(|i| hash_bytes(format!("word{i}").as_bytes()))
            .collect();
        let saved: Vec<_> = (0..ROUTING_GROUP)
            .map(|_| {
                hs.save(PartHashes {
                    words: words.clone(),
                    ..Default::default()
                })
                .unwrap()
            })
            .collect();
        let finished = hs.build_group(&saved, 3, 1).unwrap();
        let path = dir.0.join("rt.pack");
        std::fs::write(&path, &finished.bytes).unwrap();
        let want = PackRef {
            bytes: finished.bytes.len() as u64,
            footer_len: finished.footer_len,
            footer_crc: finished.footer_crc,
        };
        let reads = Reads::default();
        let rp = RoutingPack::open(&path, want, None, &reads).unwrap();
        // The magic and the footer; the checksum table is read when needed.
        assert_eq!(reads.count.get(), 2);
        assert!(reads.bytes.get() < 64);
        let all = rp.may_have(FilterKind::Word, b"word17", &reads).unwrap();
        assert_eq!(all, u64::MAX);
        let (mut passed, mut most) = (0, 0);
        for i in 0..4000 {
            let n = rp
                .may_have(FilterKind::Word, format!("absent{i}").as_bytes(), &reads)
                .unwrap()
                .count_ones();
            passed += n;
            most = most.max(n);
        }
        // With one mask for all parts, an absent word passed in all 64 parts or in none.
        let rate = f64::from(passed) / (4000.0 * 64.0);
        assert!(rate < 0.025, "false positive rate {rate}");
        assert!(most < 40, "an absent word passed in {most} of 64 parts");
    }
}
