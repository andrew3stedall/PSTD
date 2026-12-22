//! One part of a segment in memory, and its encoding as a pack.
use crate::{
    bits::{put_bytes, put_varint, rice_k, uniform_code, zigzag, BitWriter, Fields, Huffman},
    pack::*,
    routing::PartHashes,
    text::{hash_bytes, Analyzer, Stream, Terms},
    Res,
};
use std::cmp::Reverse;

/// Words in one window of a source. Postings name windows.
pub const WINDOW: usize = 128;
/// Words in one text block.
pub const TEXT_BLOCK: usize = 512;
/// Words that are decoded together. The units of a block can be decoded at once.
pub const TEXT_UNIT: usize = 128;
/// Bytes per block in the directory of the text.
pub const TEXT_ENTRY: usize = 4 + 2 * (TEXT_BLOCK / TEXT_UNIT - 1);

/// Directory entry of a block from the bits where its units start: the byte of the first
/// one, then for each other one its distance from that byte in bits. The three bits that
/// the first one is into its byte are the top bits of these distances. No code has more
/// than 45 bits, so a distance needs 15.
fn text_entry(units: &[usize; TEXT_BLOCK / TEXT_UNIT]) -> [u8; TEXT_ENTRY] {
    let mut out = [0; TEXT_ENTRY];
    let (byte, rest) = (units[0] / 8, units[0] % 8);
    out[..4].copy_from_slice(&(byte as u32).to_le_bytes());
    for (i, (unit, out)) in units[1..]
        .iter()
        .zip(out[4..].as_chunks_mut().0)
        .enumerate()
    {
        *out = ((unit - byte * 8) as u16 | ((rest >> i & 1) as u16) << 15).to_le_bytes();
    }
    out
}

/// Bits where the units of a block start.
pub fn text_units(entry: &[u8]) -> Option<[u64; TEXT_BLOCK / TEXT_UNIT]> {
    let mut f = Fields(entry);
    let mut units = [u64::from(f.u32()?) * 8; TEXT_BLOCK / TEXT_UNIT];
    let byte = units[0];
    for i in 0..units.len() - 1 {
        let v = u16::from_le_bytes(f.take(2)?.try_into().ok()?);
        units[i + 1] = byte + u64::from(v & 0x7fff);
        units[0] += u64::from(v >> 15) << i;
    }
    Some(units)
}
/// Slots in one separator block.
pub const GAP_BLOCK: usize = 2048;
pub const CARD_BLOCK: usize = 64;
pub const KEY_BLOCK: usize = 64;

/// Fields in the order of their sources in a pack.
pub const SUBJECT: usize = 0;
pub const BODY: usize = 1;
pub const NAME: usize = 2;
pub const CONTENT: usize = 3;

/// First byte of a facet. Those from `BASENAME` on list attachments, not messages.
pub const FACET_ROLE: u8 = 1; // 1 FROM, 2 TO, 3 CC, then the address
pub const FACET_DOMAIN: u8 = 4; // 4 FROM, 5 TO, 6 CC, then the domain
pub const FACET_SCOPE: u8 = 7;
/// Bcc participants, then [`BCC_ADDRESS`] or [`BCC_DOMAIN`] and the value.
pub const FACET_BCC: u8 = 0;
const BCC_ADDRESS: u8 = 1;
const BCC_DOMAIN: u8 = 2;
/// Role of a Bcc participant. FROM, TO and CC are 0 to 2.
pub const BCC: u8 = 3;
pub const FACET_BASENAME: u8 = 8;
pub const FACET_EXTENSION: u8 = 9;

pub const STATES: [&str; 5] = ["INDEXED", "ENCRYPTED", "FAILED", "UNSUPPORTED", "PENDING"];

/// What decides whether a later revision of a message applies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Revision {
    pub seq: i64,
    /// Start of the SHA-256 of rev, op and payload hash.
    pub content: [u8; 8],
}

/// Key, revision and place of a message or tombstone.
struct Key {
    text: (u32, u32, u32),
    revision: Revision,
    place: u32,
}

/// Facts about a finished pack that go to the manifest.
#[derive(Clone, Copy, Default, Debug)]
pub struct Summary {
    pub docs: u32,
    pub tombstones: u32,
    /// Estimated memory needed to load the part again, for planning compaction.
    pub weight: u64,
    pub newest: Option<i64>,
    pub oldest: Option<i64>,
    pub states: [u64; 5],
}

#[derive(Default)]
pub struct PartBuilder {
    pub text: Analyzer,
    pub fields: [Stream; 4],
    pub facets: Terms,
    /// Facet id and the message or attachment it belongs to.
    pub pairs: Vec<(u32, u32)>,
    pub sent: Vec<Option<i64>>,
    pub attachments: Vec<u32>,
    pub states: Vec<u8>,
    cards: Vec<u8>,
    card_ends: Vec<usize>,
    key_text: Vec<u8>,
    keys: Vec<Key>,
    tombstones: Vec<Key>,
    // Memory that is reused from part to part.
    postings: Vec<u32>,
    dict: DictWriter,
    bits: BitWriter,
}

impl PartBuilder {
    pub fn clear(&mut self) {
        self.text.clear();
        self.fields.iter_mut().for_each(Stream::clear);
        self.facets.clear();
        self.pairs.clear();
        self.sent.clear();
        self.attachments.clear();
        self.states.clear();
        self.cards.clear();
        self.card_ends.clear();
        self.key_text.clear();
        self.keys.clear();
        self.tombstones.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.tombstones.is_empty()
    }

    pub fn docs(&self) -> u32 {
        self.sent.len() as u32
    }

    /// About how many bytes the part needs while it is encoded.
    pub fn weight(&self) -> usize {
        let words: usize = self
            .fields
            .iter()
            .map(|f| f.ids.len() * 9 + f.gaps.len() * 10)
            .sum();
        words
            + self.text.terms.weight()
            + self.text.gaps.weight()
            + self.facets.weight()
            + self.pairs.len() * 16
            + self.cards.len() * 2
            + self.key_text.len() * 2
    }

    /// Adds a message whose sources, facets and attachments are already there.
    pub fn add_doc(&mut self, sent: Option<i64>, attachments: u32, card: &[u8]) -> u32 {
        self.sent.push(sent);
        self.attachments.push(attachments);
        self.cards.extend_from_slice(card);
        self.card_ends.push(self.cards.len());
        self.docs() - 1
    }

    /// Adds the key of message `doc`, or of a tombstone.
    pub fn add_key(&mut self, key: &[u8], rev: &[u8], revision: Revision, doc: Option<u32>) {
        let start = self.key_text.len() as u32;
        self.key_text.extend_from_slice(key);
        let middle = self.key_text.len() as u32;
        self.key_text.extend_from_slice(rev);
        let entry = Key {
            text: (start, middle, self.key_text.len() as u32),
            revision,
            place: doc.unwrap_or_default(),
        };
        match doc {
            Some(_) => self.keys.push(entry),
            None => self.tombstones.push(entry),
        }
    }

    pub fn add_facet(&mut self, kind: u8, value: &[u8], unit: u32) {
        let mut name = Vec::with_capacity(value.len() + 1);
        name.push(kind);
        name.extend_from_slice(value);
        self.pairs.push((self.facets.intern(&name), unit));
    }

    /// Encodes the part. Only [`PartBuilder::clear`] is useful afterwards.
    pub fn finish(&mut self) -> Res<(Finished, Summary, PartHashes)> {
        let slots: usize = self.fields.iter().map(Stream::slots).sum();
        if slots >= u32::MAX as usize / 2 || self.cards.len().max(self.key_text.len()) > 3 << 30 {
            return Err("a message is too large to index".into());
        }
        let mut states = [0; 5];
        self.states.iter().for_each(|&s| states[s as usize] += 1);
        let summary = Summary {
            docs: self.docs(),
            tombstones: self.tombstones.len() as u32,
            weight: self.weight() as u64,
            newest: self.sent.first().copied().flatten(),
            oldest: self.sent.last().copied().flatten(),
            states,
        };
        let mut pack =
            PackWriter::new(slots * 4 + self.cards.len() + self.key_text.len() * 2 + 4096);
        let mut books = vec![];
        let mut hashes = PartHashes::default();
        let aliases = self.dedup_sources();
        self.save_docs(&mut pack, &aliases);
        let words = self.save_text(&mut pack, &mut books, &aliases, &mut hashes.words)?;
        let facets = self.save_facets(&mut pack, &mut books, &mut hashes.facets)?;
        self.save_cards(&mut pack);
        self.save_keys(&mut pack, &mut hashes.keys);
        if pack.out.len() > u32::MAX as usize {
            return Err("a message is too large to index".into());
        }
        let counts = Counts {
            docs: summary.docs,
            attachments: self.states.len() as u32,
            tombstones: summary.tombstones,
            words: words.0,
            facets,
            windows: words.1,
        };
        Ok((pack.finish(counts, &books), summary, hashes))
    }

    /// Finds sources of at least 16 words that have identical word ids and relative
    /// separators to an earlier unique source, so `Text` and `Gaps` store them once.
    fn dedup_sources(&self) -> Vec<Option<u32>> {
        let total_sources: usize = self.fields.iter().map(|f| f.lens.len()).sum();
        struct Meta {
            field: u8,
            word_start: u32,
            word_len: u32,
            gap_start: u32,
            gap_end: u32,
            first_slot: u32,
        }
        let mut metas = Vec::with_capacity(total_sources);
        for (fi, field) in self.fields.iter().enumerate() {
            let mut w = 0u32;
            let mut slot = 0u32;
            let mut gi = 0usize;
            for &len in &field.lens {
                let first_slot = slot;
                let last_slot = slot + len;
                let g0 = gi;
                while gi < field.gaps.len() && field.gaps[gi].0 <= last_slot {
                    gi += 1;
                }
                metas.push(Meta {
                    field: fi as u8,
                    word_start: w,
                    word_len: len,
                    gap_start: g0 as u32,
                    gap_end: gi as u32,
                    first_slot,
                });
                w += len;
                slot = last_slot + 1;
            }
        }
        let mut aliases = vec![None; total_sources];
        let long_count = metas.iter().filter(|m| m.word_len >= 16).count();
        if long_count < 2 {
            return aliases;
        }
        let cap = (long_count * 2).next_power_of_two().max(64);
        let mask = cap - 1;
        let mut table = vec![(0u64, u32::MAX); cap];
        let mut chain = vec![u32::MAX; total_sources];
        for (s, m) in metas.iter().enumerate() {
            if m.word_len < 16 {
                continue;
            }
            let f = &self.fields[m.field as usize];
            let ids = &f.ids[m.word_start as usize..(m.word_start + m.word_len) as usize];
            let gaps = &f.gaps[m.gap_start as usize..m.gap_end as usize];
            let mut h = u64::from(m.word_len)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(gaps.len() as u64);
            // Mix a sample plus ends so long identical sources hash in O(1) while equality is exact.
            let step = (ids.len() / 32).max(1);
            let mut i = 0;
            while i < ids.len() {
                h = h
                    .wrapping_mul(0xbf58_476d_1ce4_e5b9)
                    .wrapping_add(u64::from(ids[i]));
                h ^= h >> 31;
                i += step;
            }
            h = h
                .wrapping_mul(0x94d0_49bb_1331_11eb)
                .wrapping_add(u64::from(ids[ids.len() - 1]));
            for &(sl, gid) in gaps.iter().take(8) {
                let v = u64::from(sl - m.first_slot) << 32 | u64::from(gid);
                h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9).wrapping_add(v);
                h ^= h >> 31;
            }
            let mut slot = (h as usize) & mask;
            loop {
                let (th, head) = table[slot];
                if head == u32::MAX {
                    table[slot] = (h, s as u32);
                    break;
                }
                if th == h {
                    let mut u = head;
                    let mut found = None;
                    while u != u32::MAX {
                        let um = &metas[u as usize];
                        if um.word_len == m.word_len
                            && (um.gap_end - um.gap_start) == (m.gap_end - m.gap_start)
                        {
                            let uf = &self.fields[um.field as usize];
                            let uids = &uf.ids
                                [um.word_start as usize..(um.word_start + um.word_len) as usize];
                            if uids == ids {
                                let ugaps = &uf.gaps[um.gap_start as usize..um.gap_end as usize];
                                if ugaps.iter().zip(gaps).all(|(&(us, ug), &(ms, mg))| {
                                    ug == mg && us - um.first_slot == ms - m.first_slot
                                }) {
                                    found = Some(u);
                                    break;
                                }
                            }
                        }
                        u = chain[u as usize];
                    }
                    if let Some(u) = found {
                        aliases[s] = Some(u);
                    } else {
                        chain[s] = head;
                        table[slot].1 = s as u32;
                    }
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }
        aliases
    }

    fn save_docs(&self, pack: &mut PackWriter, aliases: &[Option<u32>]) {
        let out = &mut pack.out;
        let nulls = self.sent.iter().filter(|s| s.is_none()).count();
        put_varint(out, nulls as u64);
        let mut last = None;
        for &t in self.sent.iter().flatten() {
            match last {
                None => put_varint(out, zigzag(t)),
                Some(l) => put_varint(out, t.abs_diff(l)),
            }
            last = Some(t);
        }
        self.attachments
            .iter()
            .for_each(|&n| put_varint(out, n.into()));
        out.extend_from_slice(&self.states);
        pack.end(Section::Docs);
        for (s, &n) in self.fields.iter().flat_map(|f| &f.lens).enumerate() {
            let v = match aliases[s] {
                None => u64::from(n) << 1,
                Some(u) => ((s as u64 - u64::from(u)) << 1) | 1,
            };
            put_varint(&mut pack.out, v);
        }
        pack.end(Section::Sources);
    }

    /// Writes words, separators, bigrams and the word dictionary. Returns the number of
    /// distinct words and of windows.
    fn save_text(
        &mut self,
        pack: &mut PackWriter,
        books: &mut Vec<u8>,
        aliases: &[Option<u32>],
        word_hashes: &mut Vec<u64>,
    ) -> Res<(u32, u32)> {
        self.text.terms.freeze();
        self.text.gaps.freeze();
        self.text.trim();
        let total_windows: u32 = self
            .fields
            .iter()
            .flat_map(|f| &f.lens)
            .map(|&l| l.div_ceil(WINDOW as u32))
            .sum();
        let mut order = self.text.terms.sorted();
        // First the number of occurrences, then the next place in `postings` and the
        // last window there.
        let mut heads = vec![(0u32, u32::MAX); self.text.terms.len()];
        for &id in self.fields.iter().flat_map(|f| &f.ids) {
            heads[id as usize].0 += 1;
        }
        order.retain(|&id| heads[id as usize].0 > 0);
        let (mut bytes, mut ends) = (vec![], Vec::with_capacity(order.len()));
        bytes.reserve(order.len() * 12);
        word_hashes.reserve(order.len());
        for &id in &order {
            word_hashes.push(self.text.terms.hash_id(id));
            self.text.terms.append(id, &mut bytes);
            ends.push(bytes.len() as u32);
        }
        if bytes.len() > u32::MAX as usize {
            return Err("a message is too large to index".into());
        }
        bytes.extend([0; PAD]);
        self.text.terms.discard();
        // Pick up to TOP_WORDS frequent words without allocating a full-vocabulary vector.
        let mut top_buf: [(u32, usize); TOP_WORDS] = [(0, usize::MAX); TOP_WORDS];
        let mut top_len = 0usize;
        let mut top_min_idx = 0usize;
        let mut top_min_val = 0u32;
        for (oi, &id) in order.iter().enumerate() {
            let c = heads[id as usize].0;
            if c <= INLINE {
                continue;
            }
            if top_len < TOP_WORDS {
                top_buf[top_len] = (c, oi);
                top_len += 1;
                if top_len == TOP_WORDS {
                    top_min_idx = (0..TOP_WORDS)
                        .min_by_key(|&k| (top_buf[k].0, Reverse(top_buf[k].1)))
                        .unwrap_or(0);
                    top_min_val = top_buf[top_min_idx].0;
                }
            } else if c > top_min_val {
                top_buf[top_min_idx] = (c, oi);
                top_min_idx = (0..TOP_WORDS)
                    .min_by_key(|&k| (top_buf[k].0, Reverse(top_buf[k].1)))
                    .unwrap_or(0);
                top_min_val = top_buf[top_min_idx].0;
            }
        }
        let top_slice = &mut top_buf[..top_len];
        top_slice.sort_unstable_by_key(|&(c, oi)| (Reverse(c), oi));
        let top_order: Vec<usize> = top_slice.iter().map(|&(_, oi)| oi).collect();
        let b_count = top_order.len();
        let top_max_id = top_order
            .iter()
            .map(|&oi| order[oi] as usize)
            .max()
            .map_or(0, |m| m + 1);
        // Only size the id->slot lookup up to `top_max_id` so it stays tiny and L1-resident.
        let mut top_slot_by_id = vec![u8::MAX; top_max_id];
        let mut top_slot_by_order = vec![u8::MAX; order.len()];
        for (slot, &oi) in top_order.iter().enumerate() {
            top_slot_by_id[order[oi] as usize] = slot as u8;
            top_slot_by_order[oi] = slot as u8;
        }
        // Pair words: the most frequent words by the same rule, so the top words are among
        // them. Numbered in byte order.
        let mut pair_pick: Vec<(u32, usize)> = order
            .iter()
            .enumerate()
            .filter_map(|(oi, &id)| {
                let c = heads[id as usize].0;
                (c > INLINE).then_some((c, oi))
            })
            .collect();
        pair_pick.sort_unstable_by_key(|&(c, oi)| (Reverse(c), oi));
        pair_pick.truncate(PAIR_WORDS);
        let mut pair_order: Vec<usize> = pair_pick.into_iter().map(|(_, oi)| oi).collect();
        pair_order.sort_unstable();
        let p_count = pair_order.len();
        const NO_PAIR: u16 = u16::MAX;
        let pair_max_id = pair_order
            .iter()
            .map(|&oi| order[oi] as usize + 1)
            .max()
            .unwrap_or(0);
        let mut pair_slot_by_id = vec![NO_PAIR; pair_max_id];
        let pair_top: Vec<bool> = pair_order
            .iter()
            .map(|&oi| top_slot_by_order[oi] != u8::MAX)
            .collect();
        for (slot, &oi) in pair_order.iter().enumerate() {
            pair_slot_by_id[order[oi] as usize] = slot as u16;
        }
        // Pair number `first * p_count + second` and the window of the first word.
        let mut pair_entries: Vec<u64> = vec![];
        let mut pair_last = vec![u32::MAX; p_count * p_count];
        // Allocate postings in `id` order so hot words (low ids) stay in CPU cache, and
        // skip postings storage completely for words that occur once.
        const SINGLE: u32 = u32::MAX;
        let mut next = 0u32;
        let mut starts = vec![SINGLE; heads.len()];
        let mut occs = vec![0u32; heads.len()];
        for (id, head) in heads.iter_mut().enumerate() {
            let count = head.0;
            occs[id] = count;
            if count <= 1 {
                head.0 = SINGLE;
            } else {
                starts[id] = next;
                head.0 = next;
                next += count.min(total_windows);
            }
        }
        if self.postings.len() < next as usize {
            self.postings.resize(next as usize, 0);
        }
        // Each bigram entry packs `(prev_window << 1) | plain_space_bit`.
        let mut bg_postings: Vec<Vec<u32>> = vec![vec![]; b_count * b_count];
        let mut bg_last: Vec<u32> = vec![u32::MAX; b_count * b_count];
        let b_u8 = b_count as u8;
        let top_limit = top_slot_by_id.len() as u32;
        let mut window = 0u32;
        for field in &self.fields {
            let mut ids = &field.ids[..];
            let mut field_slot = 0u32;
            let mut gi = 0usize;
            for &len in &field.lens {
                let (source, rest) = ids.split_at(len as usize);
                let mut prev_slot = u8::MAX;
                let mut prev_window = 0u32;
                let mut prev_pair = NO_PAIR;
                let mut w_pos = 0u32;
                for part in source.chunks(WINDOW) {
                    for &id in part {
                        let pair = pair_slot_by_id.get(id as usize).copied().unwrap_or(NO_PAIR);
                        if pair != NO_PAIR
                            && prev_pair != NO_PAIR
                            && !(pair_top[pair as usize] && pair_top[prev_pair as usize])
                        {
                            let number = prev_pair as usize * p_count + pair as usize;
                            let first = window - u32::from(w_pos.is_multiple_of(WINDOW as u32));
                            if pair_last[number] != first {
                                pair_last[number] = first;
                                pair_entries.push((number as u64) << 32 | u64::from(first));
                            }
                        }
                        prev_pair = pair;
                        let head = &mut heads[id as usize];
                        if head.1 != window {
                            if head.0 != SINGLE {
                                self.postings[head.0 as usize] = window;
                                head.0 += 1;
                            }
                            head.1 = window;
                        }
                        if id < top_limit {
                            let cur = top_slot_by_id[id as usize];
                            if cur < b_u8 {
                                if prev_slot < b_u8 {
                                    let sep_slot = field_slot + w_pos;
                                    while gi < field.gaps.len() && field.gaps[gi].0 < sep_slot {
                                        gi += 1;
                                    }
                                    let plain = u32::from(
                                        gi >= field.gaps.len() || field.gaps[gi].0 != sep_slot,
                                    );
                                    let pair = prev_slot as usize * b_count + cur as usize;
                                    if bg_last[pair] != prev_window {
                                        bg_postings[pair].push(prev_window << 1 | plain);
                                        bg_last[pair] = prev_window;
                                    } else if plain != 0 {
                                        if let Some(last) = bg_postings[pair].last_mut() {
                                            *last |= 1;
                                        }
                                    }
                                }
                                prev_slot = cur;
                                prev_window = window;
                            } else {
                                prev_slot = u8::MAX;
                            }
                        } else {
                            prev_slot = u8::MAX;
                        }
                        w_pos += 1;
                    }
                    window += 1;
                }
                field_slot += len + 1;
                ids = rest;
            }
        }
        debug_assert_eq!(window, total_windows);
        drop(top_slot_by_id);
        drop(bg_last);
        // Text code: a Huffman code for the class, then the number in the class.
        let mut classes = [0u32; CLASSES];
        let mut weights = [0u64; CLASSES];
        let mut tokens = Vec::with_capacity(order.len());
        let mut lists: Vec<(u32, u32)> = Vec::with_capacity(order.len());
        for &id in &order {
            let n = occs[id as usize];
            let start = starts[id as usize];
            let (pos, df) = if start == SINGLE {
                (heads[id as usize].1, 1)
            } else {
                let df = heads[id as usize].0 - start;
                let pos = if df == 1 {
                    self.postings[start as usize]
                } else {
                    start
                };
                (pos, df)
            };
            lists.push((pos, df));
            let c = if is_hot(df, window) {
                hot_class(n)
            } else {
                count_class(df).0
            };
            tokens.push((c as u32, classes[c]));
            classes[c] += 1;
            weights[c] += u64::from(n);
        }
        drop((starts, occs));
        let mut codes = vec![0u64; heads.len()];
        drop(heads);
        let huffman = Huffman::new(&weights);
        for (&id, &(c, number)) in order.iter().zip(&tokens) {
            let (code, len) = huffman.code(c as usize);
            let (rest, more) = uniform_code(number.into(), classes[c as usize].into());
            codes[id as usize] = code | rest << len | u64::from(len + more) << 56;
        }
        let words = order.len() as u32;
        drop(order);
        huffman.save(books);
        save_classes(&classes, books);

        let mut out = std::mem::take(&mut self.bits);
        // Save BigramDir and Bigrams (each non-empty list is followed by a plain-space bitset).
        out.clear();
        let mut bg_dir: Vec<u32> = Vec::with_capacity(if b_count > 0 {
            b_count * b_count * 2 + 1
        } else {
            0
        });
        let mut bg_wins: Vec<u32> = vec![];
        let mut bg_plain: Vec<u8> = vec![];
        for list in &bg_postings {
            let off = out.align() as u32;
            bg_dir.push(list.len() as u32);
            bg_dir.push(off);
            if !list.is_empty() {
                bg_wins.clear();
                bg_wins.extend(list.iter().map(|&v| v >> 1));
                self.dict.write_posting_list(&mut out, &bg_wins, window);
                out.align();
                bg_plain.clear();
                if is_dense(list.len() as u32, window) {
                    bg_plain.resize((window as usize).div_ceil(8), 0);
                    for &v in list {
                        if v & 1 != 0 {
                            let w = (v >> 1) as usize;
                            bg_plain[w / 8] |= 1 << (w % 8);
                        }
                    }
                } else {
                    bg_plain.resize(list.len().div_ceil(8), 0);
                    for (k, &v) in list.iter().enumerate() {
                        if v & 1 != 0 {
                            bg_plain[k / 8] |= 1 << (k % 8);
                        }
                    }
                }
                out.extend_bytes(&bg_plain);
            }
        }
        if b_count > 0 {
            bg_dir.push(out.align() as u32);
        }
        pack.add_u32(Section::BigramDir, &bg_dir);
        pack.add(Section::Bigrams, out.bytes());
        drop(bg_postings);

        let mut class_base = [0u32; CLASSES];
        let mut base_acc = 0u32;
        for (b, &sz) in class_base.iter_mut().zip(&classes) {
            *b = base_acc;
            base_acc += sz;
        }
        let word_at = |oi: usize| {
            let start = if oi == 0 { 0 } else { ends[oi - 1] as usize };
            &bytes[start..ends[oi] as usize]
        };
        let text_code = |oi: usize| {
            let (c, idx) = tokens[oi];
            class_base[c as usize] + idx
        };

        // Save PairWords, PairRows and PairLists.
        drop(pair_last);
        pair_entries.sort_unstable();
        out.clear();
        let mut pair_words = vec![];
        let mut rows = vec![];
        let mut wins: Vec<u32> = vec![];
        let mut entries = pair_entries.chunk_by(|a, b| a >> 32 == b >> 32).peekable();
        put_varint(&mut pair_words, p_count as u64);
        let mut last_word: &[u8] = &[];
        for (first, &oi) in pair_order.iter().enumerate() {
            let row_start = rows.len();
            put_varint(&mut rows, text_code(oi).into());
            put_varint(&mut rows, out.align() as u64);
            let mut next = 0usize;
            while let Some(group) = entries.next_if(|g| (g[0] >> 32) as usize / p_count == first) {
                let second = (group[0] >> 32) as usize % p_count;
                put_varint(&mut rows, (second - next) as u64);
                next = second + 1;
                put_varint(&mut rows, group.len() as u64);
                if group.len() as u32 <= PAIR_INLINE {
                    let mut prev = 0u32;
                    for (k, &e) in group.iter().enumerate() {
                        let w = e as u32;
                        put_varint(&mut rows, u64::from(if k == 0 { w } else { w - prev - 1 }));
                        prev = w;
                    }
                } else {
                    wins.clear();
                    wins.extend(group.iter().map(|&e| e as u32));
                    let start = out.align();
                    self.dict.write_posting_list(&mut out, &wins, window);
                    put_varint(&mut rows, (out.align() - start) as u64);
                }
            }
            let word = word_at(oi);
            let keep = word
                .iter()
                .zip(last_word)
                .take_while(|(a, b)| a == b)
                .count();
            put_varint(&mut pair_words, keep as u64);
            put_bytes(&mut pair_words, &word[keep..]);
            put_varint(&mut pair_words, (rows.len() - row_start) as u64);
            last_word = word;
        }
        drop(pair_entries);
        pack.add(Section::PairRows, &rows);
        out.align();
        pack.add(Section::PairLists, out.bytes());

        // Encode `Text` + `Gaps` concurrently with `DictWriter::write` on large parts.
        out.clear();
        let stored_words: usize = self
            .fields
            .iter()
            .flat_map(|f| &f.lens)
            .enumerate()
            .filter(|&(s, _)| aliases[s].is_none())
            .map(|(_, &l)| l as usize)
            .sum();
        let fields = &self.fields;
        let gap_terms = &self.text.gaps;
        let postings = &self.postings;
        let dict = &mut self.dict;
        let entries = Entries {
            bytes: &bytes,
            ends: &ends,
            lists: &lists,
            postings,
            universe: |_: &[u8]| window,
            tokens: &tokens,
        };
        let encode_text_and_gaps =
            |out: &mut BitWriter, pack: &mut PackWriter, books: &mut Vec<u8>| {
                let mut dir = Vec::with_capacity((stored_words / TEXT_BLOCK + 1) * TEXT_ENTRY);
                let mut units = [0; TEXT_BLOCK / TEXT_UNIT];
                let mut count = 0usize;
                let mut src_idx = 0usize;
                for field in fields {
                    let mut ids = &field.ids[..];
                    for &len in &field.lens {
                        let (mut source, rest) = ids.split_at(len as usize);
                        ids = rest;
                        let unique = aliases[src_idx].is_none();
                        src_idx += 1;
                        if !unique {
                            continue;
                        }
                        while !source.is_empty() {
                            if count.is_multiple_of(TEXT_UNIT) {
                                let unit = count / TEXT_UNIT % units.len();
                                if unit == 0 && count > 0 {
                                    dir.extend(text_entry(&units));
                                }
                                units[unit..].fill(out.len());
                            }
                            let room = TEXT_UNIT - count % TEXT_UNIT;
                            let (unit, tail) = source.split_at(room.min(source.len()));
                            out.reserve(unit.len() * 8);
                            for &id in unit {
                                let code = codes[id as usize];
                                out.put(code & ((1 << 56) - 1), (code >> 56) as u32);
                            }
                            count += unit.len();
                            source = tail;
                        }
                    }
                }
                if count > 0 {
                    dir.extend(text_entry(&units));
                }
                pack.add(Section::Text, out.bytes());
                pack.add(Section::TextDir, &dir);
                save_gaps(fields, gap_terms, aliases, out, pack, books);
            };
        if stored_words >= 300_000 {
            std::thread::scope(|s| {
                let dict_handle = s.spawn(|| {
                    dict.write(&entries, &classes, &top_slot_by_order);
                });
                encode_text_and_gaps(&mut out, pack, books);
                let _ = dict_handle.join();
            });
        } else {
            encode_text_and_gaps(&mut out, pack, books);
            dict.write(&entries, &classes, &top_slot_by_order);
        }
        drop(codes);
        dict.save(pack, [Section::Words, Section::WordDir, Section::WordLists]);
        pack.add_u32(Section::WordMarks, &dict.marks);
        books.extend_from_slice(&dict.books);

        self.bits = out;

        // Append top-words metadata (word string, text code number, df, outside list loc) to footer.
        put_varint(books, b_count as u64);
        for (slot, &oi) in top_order.iter().enumerate() {
            let df = lists[oi].1;
            let (list_at, list_len) = self.dict.top_lists[slot];
            put_bytes(books, word_at(oi));
            books.extend(text_code(oi).to_le_bytes());
            put_varint(books, df.into());
            put_varint(books, list_at);
            put_varint(books, list_len);
        }
        books.extend_from_slice(&pair_words);
        Ok((words, window))
    }

    fn save_facets(
        &mut self,
        pack: &mut PackWriter,
        books: &mut Vec<u8>,
        facet_hashes: &mut Vec<u64>,
    ) -> Res<u32> {
        let order = self.facets.sorted();
        let mut rank = vec![0u32; order.len()];
        (0..).zip(&order).for_each(|(r, &i)| rank[i as usize] = r);
        let mut pairs: Vec<u64> = self
            .pairs
            .iter()
            .map(|&(i, unit)| u64::from(rank[i as usize]) << 32 | u64::from(unit))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        let units: Vec<u32> = pairs.iter().map(|&p| p as u32).collect();
        let (mut bytes, mut ends, mut lists) = (vec![], vec![], vec![]);
        let mut start = 0;
        // A merge can leave names without postings.
        for group in pairs.chunk_by(|a, b| a >> 32 == b >> 32) {
            let fid = order[(group[0] >> 32) as usize];
            facet_hashes.push(self.facets.hash_id(fid));
            self.facets.append(fid, &mut bytes);
            ends.push(bytes.len() as u32);
            let pos = if group.len() == 1 {
                units[start as usize]
            } else {
                start
            };
            lists.push((pos, group.len() as u32));
            start += group.len() as u32;
        }
        if bytes.len() > u32::MAX as usize {
            return Err("a message is too large to index".into());
        }
        bytes.extend([0; PAD]);
        let (docs, attachments) = (self.docs(), self.states.len() as u32);
        let entries = Entries {
            bytes: &bytes,
            ends: &ends,
            lists: &lists,
            postings: &units,
            universe: |name: &[u8]| facet_universe(name, docs, attachments),
            tokens: &[],
        };
        self.dict.write(&entries, &[0; CLASSES], &[]);
        self.dict.save(
            pack,
            [Section::Facets, Section::FacetDir, Section::FacetLists],
        );
        books.extend_from_slice(&self.dict.books);
        Ok(ends.len() as u32)
    }

    fn save_cards(&self, pack: &mut PackWriter) {
        let base = pack.out.len();
        let mut dir = vec![];
        let mut start = 0;
        for ends in self.card_ends.chunks(CARD_BLOCK) {
            let end = ends[ends.len() - 1];
            dir.push((pack.out.len() - base) as u32);
            let block = lz4_flex::block::compress_prepend_size(&self.cards[start..end]);
            pack.out.extend_from_slice(&block);
            start = end;
        }
        pack.end(Section::Cards);
        pack.add_u32(Section::CardDir, &dir);
    }

    fn save_keys(&mut self, pack: &mut PackWriter, key_hashes: &mut Vec<u64>) {
        let docs = self.docs();
        for (i, t) in self.tombstones.iter_mut().enumerate() {
            t.place = docs + i as u32;
        }
        let text = &self.key_text;
        let key = |k: &Key| &text[k.text.0 as usize..k.text.1 as usize];
        let mut all: Vec<&Key> = self.keys.iter().chain(&self.tombstones).collect();
        all.sort_unstable_by_key(|k| key(k));
        let base = pack.out.len();
        let (mut dir, mut hashes) = (vec![], Vec::with_capacity(all.len()));
        key_hashes.reserve(all.len());
        let mut last: &[u8] = b"";
        for (i, k) in all.into_iter().enumerate() {
            let name = key(k);
            if i % KEY_BLOCK == 0 {
                dir.push((pack.out.len() - base) as u32);
                last = b"";
            }
            let same = name.iter().zip(last).take_while(|(a, b)| a == b).count();
            let out = &mut pack.out;
            put_varint(out, same as u64);
            put_bytes(out, &name[same..]);
            put_bytes(out, &text[k.text.1 as usize..k.text.2 as usize]);
            put_varint(out, zigzag(k.revision.seq));
            out.extend_from_slice(&k.revision.content);
            put_varint(out, k.place.into());
            let h = hash_bytes(name);
            hashes.push(h as u32);
            key_hashes.push(h);
            last = name;
        }
        pack.end(Section::Keys);
        pack.add_u32(Section::KeyDir, &dir);
        pack.add_u32(Section::KeyHashes, &hashes);
    }
}

/// Symbol, extra bits and their number for a separator's rank.
pub fn rank_symbol(rank: u32) -> (usize, u32, u64) {
    if rank < 32 {
        return (rank as usize, 0, 0);
    }
    let b = rank.ilog2();
    (27 + b as usize, b, u64::from(rank & ((1 << b) - 1)))
}

/// Writes the unusual separators of unique sources in slot order, and their texts by frequency.
fn save_gaps(
    fields: &[Stream; 4],
    names: &Terms,
    aliases: &[Option<u32>],
    out: &mut BitWriter,
    pack: &mut PackWriter,
    books: &mut Vec<u8>,
) {
    let mut counts = vec![0u32; names.len()];
    let mut src_idx = 0usize;
    for field in fields {
        let mut field_slot = 0u32;
        let mut gi = 0usize;
        for &len in &field.lens {
            let last = field_slot + len;
            let unique = aliases[src_idx].is_none();
            src_idx += 1;
            while gi < field.gaps.len() && field.gaps[gi].0 <= last {
                if unique {
                    counts[field.gaps[gi].1 as usize] += 1;
                }
                gi += 1;
            }
            field_slot = last + 1;
        }
    }
    let mut order: Vec<u32> = (0..names.len() as u32)
        .filter(|&i| counts[i as usize] > 0)
        .collect();
    order.sort_unstable_by(|&a, &b| {
        let by_count = counts[b as usize].cmp(&counts[a as usize]);
        by_count.then_with(|| names.compare(a, b))
    });
    let mut ranks = vec![0; names.len()];
    let mut weights = [0; 64];
    for (r, &i) in order.iter().enumerate() {
        ranks[i as usize] = r as u32;
        weights[rank_symbol(r as u32).0] += u64::from(counts[i as usize]);
    }
    let huffman = Huffman::new(&weights);
    huffman.save(books);
    out.clear();
    let mut dir = vec![];
    let mut open: Vec<(u32, u32)> = vec![];
    let mut block = |open: &mut Vec<(u32, u32)>, out: &mut BitWriter| {
        dir.push(out.align() as u32);
        let k = rice_k(GAP_BLOCK as u64, open.len() as u64);
        out.put(k.into(), 8);
        out.put(open.len() as u64, 16);
        let mut next = 0;
        for (slot, id) in open.drain(..) {
            out.rice(u64::from(slot - next), k);
            next = slot + 1;
            let (symbol, extra, rest) = rank_symbol(ranks[id as usize]);
            let (code, len) = huffman.code(symbol);
            out.put(code | rest << len, len + extra);
        }
    };
    let mut number = 0u32;
    let mut stored_slot = 0u32;
    let mut src_idx = 0usize;
    for field in fields {
        let mut field_slot = 0u32;
        let mut gi = 0usize;
        for &len in &field.lens {
            let first = field_slot;
            let last = field_slot + len;
            let unique = aliases[src_idx].is_none();
            src_idx += 1;
            while gi < field.gaps.len() && field.gaps[gi].0 <= last {
                if unique {
                    let (sl, id) = field.gaps[gi];
                    let slot = stored_slot + (sl - first);
                    while slot / GAP_BLOCK as u32 > number {
                        block(&mut open, out);
                        number += 1;
                    }
                    open.push((slot % GAP_BLOCK as u32, id));
                }
                gi += 1;
            }
            if unique {
                stored_slot += len + 1;
            }
            field_slot = last + 1;
        }
    }
    while number * (GAP_BLOCK as u32) < stored_slot {
        block(&mut open, out);
        number += 1;
    }
    pack.add(Section::Gaps, out.bytes());
    pack.add_u32(Section::GapDir, &dir);
    order
        .iter()
        .for_each(|&i| put_bytes(&mut pack.out, names.get(i, &mut [0; 16])));
    pack.end(Section::GapNames);
}

/// Facet of a participant's address.
pub fn address_facet(role: u8, address: &[u8]) -> Vec<u8> {
    match role {
        BCC => [&[FACET_BCC, BCC_ADDRESS], address].concat(),
        _ => [&[FACET_ROLE + role], address].concat(),
    }
}

/// Facet of the domain of a participant's address.
pub fn domain_facet(role: u8, domain: &[u8]) -> Vec<u8> {
    match role {
        BCC => [&[FACET_BCC, BCC_DOMAIN], domain].concat(),
        _ => [&[FACET_DOMAIN + role], domain].concat(),
    }
}

/// Number of messages or attachments, whichever a facet lists.
pub fn facet_universe(name: &[u8], docs: u32, attachments: u32) -> u32 {
    match name.first() {
        Some(&kind) if kind >= FACET_BASENAME => attachments,
        _ => docs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::{PackRef, Part, Reads, TextReader};

    #[test]
    fn dedup_sources_and_plain_bigram_round_trip() {
        let mut b = PartBuilder::default();
        // Repeat a 20-word body twice so dedup_sources aliases doc 1 to doc 0,
        // and include punctuated vs plain occurrences of frequent adjacent words ("the to").
        let repeated = "the to alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma, the, to";
        let plain_body = "alpha beta the to gamma delta";
        let punct_body = "alpha beta the, to gamma delta";
        let docs = [repeated, repeated, plain_body, punct_body];
        for (i, body) in docs.iter().enumerate() {
            b.text.source("subj", &mut b.fields[SUBJECT]);
            b.text.source(body, &mut b.fields[BODY]);
            b.add_doc(Some(100 - i as i64), 0, b"card");
            b.add_key(
                format!("k{i}").as_bytes(),
                b"r1",
                Revision {
                    seq: 1,
                    content: [0; 8],
                },
                Some(i as u32),
            );
        }
        // Make "the" and "to" exceed INLINE (64) so they enter TOP_WORDS and Bigrams.
        for i in 4..74usize {
            b.text.source("", &mut b.fields[SUBJECT]);
            b.text.source("the, to", &mut b.fields[BODY]);
            b.add_doc(Some(100 - i as i64), 0, b"card");
            b.add_key(
                format!("k{i}").as_bytes(),
                b"r1",
                Revision {
                    seq: 1,
                    content: [0; 8],
                },
                Some(i as u32),
            );
        }
        let (fin, _, _) = b.finish().unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-part-{}.pack", std::process::id()));
        std::fs::write(&path, &fin.bytes).unwrap();
        let want = PackRef {
            bytes: fin.bytes.len() as u64,
            footer_len: fin.footer_len,
            footer_crc: fin.footer_crc,
        };
        let reads = Reads::default();
        let part = Part::open(&path, want, vec![], None, &reads).unwrap();
        let sources = part.sources(&reads).unwrap();
        let body_base = part.field(BODY) as usize;
        // Doc 1 body aliases Doc 0 body (identical text_start and gap_start).
        assert_eq!(
            sources.text_start[body_base],
            sources.text_start[body_base + 1]
        );
        assert_eq!(
            sources.gap_start[body_base],
            sources.gap_start[body_base + 1]
        );
        // Reading both aliased sources returns identical text ids.
        let mut tr = TextReader::new();
        let (mut ids0, mut ids1) = (vec![], vec![]);
        let len = sources.text_len[body_base];
        tr.get(
            &part,
            sources.text_start[body_base]..sources.text_start[body_base] + len,
            &mut ids0,
            &reads,
        )
        .unwrap();
        tr.get(
            &part,
            sources.text_start[body_base + 1]..sources.text_start[body_base + 1] + len,
            &mut ids1,
            &reads,
        )
        .unwrap();
        assert_eq!(ids0, ids1);
        // Verify bigram cursor + seek_plain finds doc 2 (plain "the to") and skips doc 3 ("the, to").
        let books = part.books().unwrap();
        let s_the = books.top_slot(b"the").expect("the in top_words");
        let s_to = books.top_slot(b"to").expect("to in top_words");
        let mut cur = part.bigram_cursor(s_the, s_to, &reads).unwrap().unwrap();
        let w_doc2 = sources.windows[body_base + 2];
        let w_doc3 = sources.windows[body_base + 3];
        assert_eq!(cur.seek_plain(w_doc2).unwrap(), Some(w_doc2));
        assert_ne!(cur.seek_plain(w_doc3).unwrap(), Some(w_doc3));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pair_index_round_trip() {
        // 31 hot words twice per body and "filler" are the 32 top words. Ten more words
        // occur more than INLINE times, so they are pair words but not top words. Body 0
        // has "w05 w07" across a window boundary.
        let hot: Vec<String> = (0..31).map(|k| format!("h{k:02}")).collect();
        let warm: Vec<String> = (0..10).map(|k| format!("w{k:02}")).collect();
        let mut long = vec!["filler"; 300];
        (long[127], long[128]) = ("w05", "w07");
        let common = [&hot[..], &hot[..], &warm[..]].concat().join(" ");
        let mut b = PartBuilder::default();
        for i in 0..70 {
            let body = if i == 0 {
                long.join(" ")
            } else {
                common.clone()
            };
            b.text.source("", &mut b.fields[SUBJECT]);
            b.text.source(&body, &mut b.fields[BODY]);
            b.add_doc(Some(1000 - i as i64), 0, b"card");
            let rev = Revision {
                seq: 1,
                content: [0; 8],
            };
            b.add_key(format!("k{i:03}").as_bytes(), b"r1", rev, Some(i as u32));
        }
        let (fin, _, _) = b.finish().unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-pairs-{}.pack", std::process::id()));
        std::fs::write(&path, &fin.bytes).unwrap();
        let want = PackRef {
            bytes: fin.bytes.len() as u64,
            footer_len: fin.footer_len,
            footer_crc: fin.footer_crc,
        };
        let reads = Reads::default();
        let part = Part::open(&path, want, vec![], None, &reads).unwrap();
        let books = part.books().unwrap();
        assert!(books.top_slot(b"h30").is_some() && books.top_slot(b"w00").is_none());
        let pairs = part.pair_words().unwrap();
        assert_eq!(pairs.len(), 42);
        assert!(pairs.find(b"absent").is_none());
        let slot = |w: &str| pairs.find(w.as_bytes()).unwrap();
        let pair = |a: &str, b: &str| part.pair_cursor(slot(a), slot(b), &reads).unwrap();
        let sources = part.sources(&reads).unwrap();
        let body = part.field(BODY) as usize;
        // Outside lists, also for a top word followed by another pair word.
        for (a, b) in [("w00", "w01"), ("h30", "w00")] {
            let mut cur = pair(a, b).unwrap();
            assert_eq!(cur.count, 69);
            assert_eq!(cur.seek(0).unwrap(), Some(sources.windows[body + 1]));
        }
        // An inline pair whose first word ends a window.
        let mut cur = pair("w05", "w07").unwrap();
        assert_eq!(cur.count, 1);
        assert_eq!(cur.seek(0).unwrap(), Some(sources.windows[body]));
        // Pairs that never occur, and two top words, which are in Bigrams instead.
        for (a, b) in [("w01", "w00"), ("w00", "w02"), ("h30", "h00")] {
            assert!(pair(a, b).is_none(), "{a} {b}");
        }
        // Codes agree with the dictionary.
        for w in hot.iter().chain(&warm) {
            let found = part.find_word(w.as_bytes(), &reads).unwrap().unwrap();
            let code = part.code(w.as_bytes(), &found, &reads).unwrap();
            assert_eq!(part.pair_code(slot(w), &reads).unwrap(), code, "{w}");
        }
        let _ = std::fs::remove_file(&path);
    }
}
