//! The pair index of up to 64 parts in one pack (`mailpg01`), arranged by pair of words.
//!
//! A phrase of frequent words that matches nothing makes a search look up its pairs in every
//! part, with a read or two for each. Here all lists of a pair in the parts of a routing
//! pack are next to each other, so one read of the directory and one of the block tell
//! which of the parts can hold the phrase. The packs only rule parts out: a search without them
//! gives the same hits.
use crate::{
    bits::{put_varint, Fields},
    flow::{lock, parallel},
    pack::PAGE,
    read::{damaged, next_pack_id, open_pack, read_at, Cursor, PackRef, Reads},
    store::{FooterRef, Manifest, PackEntry, RoutingEntry, Store},
    Res,
};
use std::{
    collections::BTreeMap,
    fs::File,
    path::Path,
    sync::{Mutex, OnceLock},
};

const PAIRS_MAGIC: &[u8; 8] = b"mailpg01";
/// Lists up to this length are stored as values.
const INLINE: u32 = crate::pack::PAIR_INLINE;
/// Pairs with a longer block are common, so few parts can be ruled out for much reading.
const MAX_BLOCK: u64 = 256 << 10;

/// A word that is a pair word in some part, and the slots where it is one and a top word.
struct Word {
    word: Vec<u8>,
    pair: u64,
    top: u64,
}

/// An open pack. Every page is checked against the footer before use.
pub struct PairPack {
    file: File,
    words: Vec<Word>,
    /// Number of windows of each part.
    windows: Vec<u32>,
    /// Where the directory starts, and where it ends and the checksum table starts.
    dir_at: u64,
    data_len: u64,
    table_crcs: Vec<u32>,
    table: Vec<OnceLock<Box<[u8]>>>,
    id: u64,
}

/// What a pack says about a pair: the slots it knows about, and a list for each slot
/// that has the pair.
pub struct PairLists {
    pub known: u64,
    pub lists: Vec<(usize, Cursor)>,
}

impl PairPack {
    pub fn open(path: &Path, want: PackRef, parts: usize, reads: &Reads) -> Res<Self> {
        let file = open_pack(path)?;
        if file.metadata()?.len() != want.bytes || u64::from(want.footer_len) > want.bytes {
            return Err(damaged());
        }
        let rest = want.bytes - u64::from(want.footer_len);
        let mut footer = vec![0; want.footer_len as usize];
        read_at(&file, &mut footer, rest)?;
        reads.add(1, footer.len() as u64);
        if crc32fast::hash(&footer) != want.footer_crc {
            return Err(damaged());
        }
        let pack = Self::parse(file, &footer, rest).ok_or_else(damaged)?;
        if pack.windows.len() != parts {
            return Err(damaged());
        }
        Ok(pack)
    }

    fn parse(file: File, footer: &[u8], rest: u64) -> Option<Self> {
        let mut f = Fields(footer);
        if f.take(8)? != PAIRS_MAGIC {
            return None;
        }
        let (dir_at, data_len) = (f.u64()?, f.u64()?);
        let windows = (0..f.size()?)
            .map(|_| f.u32())
            .collect::<Option<Vec<_>>>()?;
        let words = (0..f.size()?)
            .map(|_| {
                Some(Word {
                    word: f.bytes()?.to_vec(),
                    pair: f.u64()?,
                    top: f.u64()?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let pages = data_len.div_ceil(PAGE as u64);
        let table_pages = (pages * 4).div_ceil(PAGE as u64) as usize;
        let table_crcs = (0..table_pages)
            .map(|_| f.u32())
            .collect::<Option<Vec<_>>>()?;
        let n = words.len() as u64;
        let fine = f.0.is_empty()
            && dir_at <= data_len
            && data_len - dir_at == (n * n + 1) * 4
            && data_len + pages * 4 == rest;
        fine.then(|| Self {
            file,
            words,
            windows,
            dir_at,
            data_len,
            table: (0..table_pages).map(|_| OnceLock::new()).collect(),
            table_crcs,
            id: next_pack_id(),
        })
    }

    fn crc(&self, page: u64) -> Res<u32> {
        let per = PAGE as u64 / 4;
        let t = (page / per) as usize;
        let lock = self.table.get(t).ok_or_else(damaged)?;
        let table = match lock.get() {
            Some(v) => v,
            None => {
                let pages = self.data_len.div_ceil(PAGE as u64);
                let first = t as u64 * per;
                let mut buf = vec![0; ((pages - first).min(per) * 4) as usize];
                read_at(&self.file, &mut buf, self.data_len + first * 4)?;
                if crc32fast::hash(&buf) != self.table_crcs[t] {
                    return Err(damaged());
                }
                lock.get_or_init(|| buf.into())
            }
        };
        let at = (page % per * 4) as usize;
        let b = table.get(at..at + 4).ok_or_else(damaged)?;
        Ok(u32::from_le_bytes(b.try_into()?))
    }

    /// The bytes `start..end`, checked.
    fn read(&self, start: u64, end: u64, reads: &Reads) -> Res<Vec<u8>> {
        reads.check()?;
        if start >= end || end > self.data_len {
            return Err(damaged());
        }
        let page = PAGE as u64;
        let first = start / page * page;
        let last = end.next_multiple_of(page).min(self.data_len);
        let mut buf = vec![0; (last - first) as usize];
        read_at(&self.file, &mut buf, first)?;
        reads.add(1, last - first);
        let pages = self.data_len.div_ceil(page);
        let per = page / 4;
        for t in first / page / per..=(last - 1) / page / per {
            let len = (pages - t * per).min(per) * 4;
            reads.table_page(self.id, t as usize, len);
        }
        for (p, data) in (first / page..).zip(buf.chunks(PAGE)) {
            if crc32fast::hash(data) != self.crc(p)? {
                return Err(damaged());
            }
        }
        buf.truncate((end - first) as usize);
        buf.drain(..(start - first) as usize);
        Ok(buf)
    }

    /// Lists of the windows in which `first` is directly followed by `second`, for the
    /// slots in `mask`. `None` if the pack cannot tell or it would take too much reading.
    pub fn lists(
        &self,
        first: &str,
        second: &str,
        mask: u64,
        reads: &Reads,
    ) -> Res<Option<PairLists>> {
        let find = |w: &str| {
            self.words
                .binary_search_by(|x| x.word[..].cmp(w.as_bytes()))
                .ok()
        };
        let (Some(a), Some(b)) = (find(first), find(second)) else {
            return Ok(None);
        };
        let (x, y) = (&self.words[a], &self.words[b]);
        // Pairs of two top words of a part are in its bigram index instead.
        let known = x.pair & y.pair & !(x.top & y.top) & mask;
        if known == 0 {
            return Ok(None);
        }
        let at = self.dir_at + (a * self.words.len() + b) as u64 * 4;
        let dir = self.read(at, at + 8, reads)?;
        let mut f = Fields(&dir);
        let start = u64::from(f.u32().ok_or_else(damaged)?);
        let end = u64::from(f.u32().ok_or_else(damaged)?);
        let mut lists = vec![];
        if end > start {
            if end - start > MAX_BLOCK {
                return Ok(None);
            }
            let block = self.read(start, end, reads)?;
            lists = self.parse_block(&block, known).ok_or_else(damaged)?;
        }
        Ok(Some(PairLists { known, lists }))
    }

    fn parse_block(&self, block: &[u8], known: u64) -> Option<Vec<(usize, Cursor)>> {
        let mut f = Fields(block);
        let mut out = vec![];
        while !f.0.is_empty() {
            let slot = f.size()?;
            let universe = *self.windows.get(slot)?;
            let count: u32 = f.varint()?.try_into().ok()?;
            if count == 0 || count > universe {
                return None;
            }
            let cursor = if count <= INLINE {
                let mut values: Vec<u32> = vec![];
                for _ in 0..count {
                    let v: u32 = f.varint()?.try_into().ok()?;
                    let v = values
                        .last()
                        .map_or(Some(v), |l| l.checked_add(v)?.checked_add(1))?;
                    if v >= universe {
                        return None;
                    }
                    values.push(v);
                }
                Cursor::from_values(values)
            } else {
                let data = f.bytes()?;
                if known >> slot & 1 == 0 {
                    continue;
                }
                Cursor::new(count, universe, data.to_vec())?
            };
            if known >> slot & 1 == 1 {
                out.push((slot, cursor));
            }
        }
        Some(out)
    }
}

/// Builds the pack of one group of parts.
fn build_group(manifest: &Manifest, root: &Path, parts: &[Option<usize>]) -> Res<(Vec<u8>, usize)> {
    let mut words: BTreeMap<Vec<u8>, (u64, u64)> = BTreeMap::new();
    let mut windows = vec![0u32; parts.len()];
    // (first, second, slot) with the encoded list, by word until all numbers are known.
    let mut rows = vec![];
    for (slot, part) in parts.iter().enumerate() {
        let Some(part) = part else { continue };
        let part = manifest.open(root, *part, &Reads::default())?;
        windows[slot] = part.counts().windows;
        let (names, tops, entries) = part.all_pairs()?;
        for name in &names {
            words.entry(name.clone()).or_default().0 |= 1 << slot;
        }
        for name in tops {
            if let Some(w) = words.get_mut(&name) {
                w.1 |= 1 << slot;
            }
        }
        rows.push((slot, names, entries));
    }
    let number: BTreeMap<&[u8], u32> = words.keys().map(|w| &w[..]).zip(0..).collect();
    let mut all: Vec<(u32, u32, u8, &[u8])> = vec![];
    for (slot, names, entries) in &rows {
        let n: Vec<u32> = names.iter().map(|w| number[&w[..]]).collect();
        all.extend(
            entries
                .iter()
                .map(|(a, b, data)| (n[*a as usize], n[*b as usize], *slot as u8, &data[..])),
        );
    }
    all.sort_unstable_by_key(|e| (e.0, e.1, e.2));
    let n = words.len();
    let mut out = PAIRS_MAGIC.to_vec();
    let mut dir = Vec::with_capacity(n * n + 1);
    let mut next = all.iter().peekable();
    for a in 0..n as u32 {
        for b in 0..n as u32 {
            dir.push(u32::try_from(out.len()).map_err(|_| "a pair pack is too large")?);
            while let Some(e) = next.next_if(|e| (e.0, e.1) == (a, b)) {
                put_varint(&mut out, e.2.into());
                out.extend_from_slice(e.3);
            }
        }
    }
    dir.push(u32::try_from(out.len()).map_err(|_| "a pair pack is too large")?);
    let dir_at = out.len();
    out.extend(dir.iter().flat_map(|v| v.to_le_bytes()));
    let data_len = out.len();
    let table: Vec<u8> = out
        .chunks(PAGE)
        .flat_map(|p| crc32fast::hash(p).to_le_bytes())
        .collect();
    out.extend_from_slice(&table);
    let footer = out.len();
    out.extend_from_slice(PAIRS_MAGIC);
    out.extend_from_slice(&(dir_at as u64).to_le_bytes());
    out.extend_from_slice(&(data_len as u64).to_le_bytes());
    put_varint(&mut out, windows.len() as u64);
    out.extend(windows.iter().flat_map(|v| v.to_le_bytes()));
    put_varint(&mut out, n as u64);
    for (word, (pair, top)) in &words {
        crate::bits::put_bytes(&mut out, word);
        out.extend_from_slice(&pair.to_le_bytes());
        out.extend_from_slice(&top.to_le_bytes());
    }
    out.extend(
        table
            .chunks(PAGE)
            .flat_map(|p| crc32fast::hash(p).to_le_bytes()),
    );
    Ok((out, footer))
}

/// Adds a pair pack for every routing pack of a generation. Returns the new manifest, or the
/// old one if there is nothing to add.
pub fn add(root: &Path, digest: &str, threads: usize) -> Res<(bool, String)> {
    let mut manifest = Manifest::load(root, digest)?;
    let groups: Vec<_> = manifest
        .routings()
        .map(|(_, _, r)| r.parts.clone())
        .collect();
    if groups.is_empty() || manifest.packs.iter().any(|p| p.pairs.is_some()) {
        return Ok((false, digest.into()));
    }
    let store = Store::open(root)?;
    let made = Mutex::new(vec![None; groups.len()]);
    parallel(threads, groups.len(), |i| {
        let (bytes, footer) = build_group(&manifest, root, &groups[i])?;
        let sha256 = crate::sha::hex(&crate::sha::sha256(&bytes));
        let path = format!("packs/{sha256}.pack");
        store.publish(store.write(&bytes)?, &bytes, &path)?;
        lock(&made)[i] = Some(PackEntry {
            path,
            bytes: bytes.len() as u64,
            sha256,
            part: None,
            routing: None,
            pairs: Some(RoutingEntry {
                parts: groups[i].clone(),
                footer: FooterRef {
                    bytes: (bytes.len() - footer) as u32,
                    crc32: crc32fast::hash(&bytes[footer..]),
                },
            }),
        });
        Ok(())
    })?;
    let state = manifest.packs.pop().ok_or_else(damaged)?;
    manifest.packs.extend(lock(&made).drain(..).flatten());
    manifest.packs.push(state);
    Ok((true, store.commit(&manifest)?))
}
