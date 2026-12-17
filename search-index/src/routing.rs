//! Bucket-transposed 64-bit blocked Bloom filters for routing queries and deltas across parts.
//!
//! Up to 64 parts share one immutable routing pack (`mailrt01`). For each hash bucket, the
//! 64-bit filter words of all parts in the group sit contiguously, so checking one word,
//! facet, or message key against all 64 parts takes a single verified 4 KiB page read.
use crate::{
    bits::Fields,
    pack::{Finished, PAGE},
    read::{damaged, PackRef, PageCache, Reads},
    store::Store,
    text::hash_bytes,
    Res,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex},
};

pub const ROUTING_MAGIC: &[u8; 8] = b"mailrt01";
pub const ROUTING_GROUP: usize = 64;

/// Which of the three filters in a routing pack to probe.
#[derive(Clone, Copy)]
pub enum FilterKind {
    Word,
    Facet,
    Key,
}

impl FilterKind {
    fn probes(self) -> u32 {
        match self {
            Self::Word => 4,
            Self::Facet | Self::Key => 5,
        }
    }
}

/// 64-bit hash and probe bitmask for one item in a blocked Bloom filter.
#[inline(always)]
fn bucket_and_mask(hash: u64, buckets: u32, probes: u32) -> (usize, u64) {
    let bucket = ((u128::from(hash) * u128::from(buckets)) >> 64) as usize;
    let m = u128::from(hash ^ 0x9e37_79b9_7f4a_7c15) * u128::from(0xd1b5_4a32_d192_ed03u64);
    let h2 = m as u64 ^ (m >> 64) as u64;
    let mut mask = (1u64 << (h2 & 63))
        | (1u64 << ((h2 >> 6) & 63))
        | (1u64 << ((h2 >> 12) & 63))
        | (1u64 << ((h2 >> 18) & 63));
    if probes >= 5 {
        mask |= 1u64 << ((h2 >> 24) & 63);
    }
    (bucket, mask)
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

    /// Builds a `mailrt01` routing pack for up to 64 parts, building L2-resident per-slot
    /// filters in parallel before transposing into bucket-major layout.
    pub fn build_group(&self, saved: &[SavedHashes], threads: usize) -> Res<Finished> {
        let p = saved.len();
        assert!((1..=ROUTING_GROUP).contains(&p));
        let max_c = |k: usize| saved.iter().map(|s| s.counts[k]).max().unwrap_or(0);
        let word_buckets = if max_c(0) == 0 {
            0
        } else {
            max_c(0).div_ceil(11).max(1)
        };
        let facet_buckets = if max_c(1) == 0 {
            0
        } else {
            max_c(1).div_ceil(6).max(1)
        };
        let key_buckets = if max_c(2) == 0 {
            0
        } else {
            max_c(2).div_ceil(6).max(1)
        };
        let total_buckets = word_buckets as usize + facet_buckets as usize + key_buckets as usize;
        let word_off = 0usize;
        let facet_off = word_buckets as usize;
        let key_off = facet_off + facet_buckets as usize;

        let build_slot = |hashes: &PartHashes| -> Vec<u64> {
            let mut buf = vec![0u64; total_buckets];
            let apply =
                |buf: &mut [u64], list: &[u64], base: usize, buckets: u32, kind: FilterKind| {
                    if buckets == 0 {
                        return;
                    }
                    let probes = kind.probes();
                    let dst = &mut buf[base..base + buckets as usize];
                    for &h in list {
                        let (b, mask) = bucket_and_mask(h, buckets, probes);
                        dst[b] |= mask;
                    }
                };
            apply(
                &mut buf,
                &hashes.words,
                word_off,
                word_buckets,
                FilterKind::Word,
            );
            apply(
                &mut buf,
                &hashes.facets,
                facet_off,
                facet_buckets,
                FilterKind::Facet,
            );
            apply(
                &mut buf,
                &hashes.keys,
                key_off,
                key_buckets,
                FilterKind::Key,
            );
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
                    let buf = build_slot(h);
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
                slot_bufs[slot] = build_slot(&h);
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

/// An open `mailrt01` routing pack with per-page CRC-32 verification and optional page cache.
pub struct RoutingPack {
    file: File,
    pub parts: usize,
    word_buckets: u32,
    facet_buckets: u32,
    key_buckets: u32,
    data_len: u64,
    crcs: Vec<u8>,
    cache: Option<(u64, Arc<PageCache>)>,
}

impl RoutingPack {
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
        let rest = want.bytes - u64::from(want.footer_len);
        let pages = rest.div_ceil(PAGE as u64 + 4);
        let table = pages * 4;
        let data_len = rest.checked_sub(table).ok_or_else(damaged)?;
        let mut buf = vec![0; (want.bytes - data_len) as usize];
        file.read_exact_at(&mut buf, data_len)?;
        reads.add(1, buf.len() as u64);
        let footer = buf.split_off(table as usize);
        if crc32fast::hash(&footer) != want.footer_crc {
            return Err(damaged());
        }
        let mut f = Fields(&footer);
        let parts = f.u32().ok_or_else(damaged)? as usize;
        let word_buckets = f.u32().ok_or_else(damaged)?;
        let facet_buckets = f.u32().ok_or_else(damaged)?;
        let key_buckets = f.u32().ok_or_else(damaged)?;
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
        if expected_len != data_len {
            return Err(damaged());
        }
        let table_pages = table.div_ceil(PAGE as u64) as usize;
        let crc_bytes = f
            .take(table_pages.checked_mul(4).ok_or_else(damaged)?)
            .ok_or_else(damaged)?;
        if !f.0.is_empty() {
            return Err(damaged());
        }
        let table_ok = buf.chunks(PAGE).map(crc32fast::hash).eq(crc_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b)));
        if !table_ok {
            return Err(damaged());
        }
        Ok(Self {
            file,
            parts,
            word_buckets,
            facet_buckets,
            key_buckets,
            data_len,
            crcs: buf,
            cache,
        })
    }

    /// Returns a bitmask of the parts in this group (`0..self.parts`) that may contain `item`.
    pub fn may_have(&self, kind: FilterKind, item: &[u8], reads: &Reads) -> Res<u64> {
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
        let (bucket, mask) = bucket_and_mask(hash_bytes(item), buckets, kind.probes());
        let start = base + bucket as u64 * self.parts as u64 * 8;
        let end = start + self.parts as u64 * 8;
        if end > self.data_len {
            return Err(damaged());
        }
        let page = PAGE as u64;
        let first = start / page * page;
        let last = end.next_multiple_of(page).min(self.data_len);
        let first_page = (first / page) as u32;
        let num_pages = (last - first).div_ceil(page) as usize;
        reads.add(1, last - first);
        let crcs = self.crcs.as_chunks::<4>().0;
        let slice_start = (start - first) as usize;
        let slice_end = (end - first) as usize;

        if let Some((pack_id, cache)) = &self.cache {
            if num_pages == 1 {
                let page_buf = if let Some(hit) = cache.get(*pack_id, first_page) {
                    if hit.len() != (last - first) as usize {
                        return Err(damaged());
                    }
                    hit
                } else {
                    let mut buf = vec![0u8; (last - first) as usize];
                    self.file.read_exact_at(&mut buf, first)?;
                    let expected = u32::from_le_bytes(crcs[first_page as usize]);
                    if crc32fast::hash(&buf) != expected {
                        return Err(damaged());
                    }
                    let shared: Arc<[u8]> = Arc::from(buf);
                    cache.insert(*pack_id, first_page, shared.clone());
                    shared
                };
                let slice = &page_buf[slice_start..slice_end];
                let mut hits = 0u64;
                for (i, chunk) in slice.as_chunks::<8>().0.iter().enumerate() {
                    if (u64::from_le_bytes(*chunk) & mask) == mask {
                        hits |= 1u64 << i;
                    }
                }
                return Ok(hits);
            }
            let mut buf = vec![0u8; (last - first) as usize];
            let mut miss_start: Option<usize> = None;
            let flush = |from: usize, to: usize, buf: &mut [u8]| -> Res<()> {
                let off = first + from as u64 * page;
                let b0 = from * PAGE;
                let b1 = (to * PAGE).min(buf.len());
                self.file.read_exact_at(&mut buf[b0..b1], off)?;
                for p in from..to {
                    let s0 = p * PAGE;
                    let s1 = ((p + 1) * PAGE).min(buf.len());
                    let slice = &buf[s0..s1];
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
                    let s0 = p * PAGE;
                    let s1 = ((p + 1) * PAGE).min(buf.len());
                    if hit.len() != s1 - s0 {
                        return Err(damaged());
                    }
                    buf[s0..s1].copy_from_slice(&hit);
                } else if miss_start.is_none() {
                    miss_start = Some(p);
                }
            }
            if let Some(from) = miss_start {
                flush(from, num_pages, &mut buf)?;
            }
            let slice = &buf[slice_start..slice_end];
            let mut hits = 0u64;
            for (i, chunk) in slice.as_chunks::<8>().0.iter().enumerate() {
                if (u64::from_le_bytes(*chunk) & mask) == mask {
                    hits |= 1u64 << i;
                }
            }
            return Ok(hits);
        }
        let mut buf = vec![0u8; (last - first) as usize];
        self.file.read_exact_at(&mut buf, first)?;
        for (data, crc) in buf.chunks(PAGE).zip(&crcs[first_page as usize..]) {
            if crc32fast::hash(data) != u32::from_le_bytes(*crc) {
                return Err(damaged());
            }
        }

        let slice = &buf[slice_start..slice_end];
        let mut hits = 0u64;
        for (i, chunk) in slice.as_chunks::<8>().0.iter().enumerate() {
            let word = u64::from_le_bytes(*chunk);
            if (word & mask) == mask {
                hits |= 1u64 << i;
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
        let finished = hs.build_group(&saved, 2).unwrap();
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
}
