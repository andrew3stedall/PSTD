//! One part of a segment in memory, and its encoding as a pack.
use crate::{
    bits::{put_bytes, put_varint, rice_k, uniform_code, zigzag, BitWriter, Fields, Huffman},
    pack::*,
    text::{hash_key, Analyzer, Stream, Terms},
    Res,
};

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
    pub fn finish(&mut self) -> Res<(Finished, Summary)> {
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
        self.save_docs(&mut pack);
        let words = self.save_text(&mut pack, &mut books)?;
        let facets = self.save_facets(&mut pack, &mut books)?;
        self.save_cards(&mut pack);
        self.save_keys(&mut pack);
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
        Ok((pack.finish(counts, &books), summary))
    }

    fn save_docs(&self, pack: &mut PackWriter) {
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
        for &n in self.fields.iter().flat_map(|f| &f.lens) {
            put_varint(&mut pack.out, n.into());
        }
        pack.end(Section::Sources);
    }

    /// Writes words, separators and the word dictionary. Returns the number of
    /// distinct words and of windows.
    fn save_text(&mut self, pack: &mut PackWriter, books: &mut Vec<u8>) -> Res<(u32, u32)> {
        self.text.terms.freeze();
        self.text.gaps.freeze();
        self.text.trim();
        let total: usize = self.fields.iter().map(|f| f.ids.len()).sum();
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
        for &id in &order {
            self.text.terms.append(id, &mut bytes);
            ends.push(bytes.len() as u32);
        }
        if bytes.len() > u32::MAX as usize {
            return Err("a message is too large to index".into());
        }
        bytes.extend([0; PAD]);
        self.text.terms.discard();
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
        let mut window = 0u32;
        for field in &self.fields {
            let mut ids = &field.ids[..];
            for &len in &field.lens {
                let (source, rest) = ids.split_at(len as usize);
                for part in source.chunks(WINDOW) {
                    for &id in part {
                        let head = &mut heads[id as usize];
                        if head.1 != window {
                            if head.0 != SINGLE {
                                self.postings[head.0 as usize] = window;
                                head.0 += 1;
                            }
                            head.1 = window;
                        }
                    }
                    window += 1;
                }
                ids = rest;
            }
        }
        debug_assert_eq!(window, total_windows);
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

        // A local writer can live in registers.
        let mut out = std::mem::take(&mut self.bits);
        out.clear();
        let mut dir = Vec::with_capacity((total / TEXT_BLOCK + 1) * TEXT_ENTRY);
        let mut units = [0; TEXT_BLOCK / TEXT_UNIT];
        let mut count = 0;
        for field in &self.fields {
            let mut ids = &field.ids[..];
            while !ids.is_empty() {
                if count % TEXT_UNIT == 0 {
                    let unit = count / TEXT_UNIT % units.len();
                    if unit == 0 && count > 0 {
                        dir.extend(text_entry(&units));
                    }
                    units[unit..].fill(out.len());
                }
                let room = TEXT_UNIT - count % TEXT_UNIT;
                let (unit, rest) = ids.split_at(room.min(ids.len()));
                out.reserve(unit.len() * 8);
                for &id in unit {
                    let code = codes[id as usize];
                    out.put(code & ((1 << 56) - 1), (code >> 56) as u32);
                }
                count += unit.len();
                ids = rest;
            }
        }
        if count > 0 {
            dir.extend(text_entry(&units));
        }
        pack.add(Section::Text, out.bytes());
        pack.add(Section::TextDir, &dir);
        drop(codes);
        save_gaps(&self.fields, &self.text.gaps, &mut out, pack, books);
        self.bits = out;

        let entries = Entries {
            bytes: &bytes,
            ends: &ends,
            lists: &lists,
            postings: &self.postings,
            universe: |_: &[u8]| window,
            tokens: &tokens,
        };
        self.dict.write(&entries, &classes);
        self.dict
            .save(pack, [Section::Words, Section::WordDir, Section::WordLists]);
        pack.add_u32(Section::WordMarks, &self.dict.marks);
        books.extend_from_slice(&self.dict.books);
        Ok((words, window))
    }

    fn save_facets(&mut self, pack: &mut PackWriter, books: &mut Vec<u8>) -> Res<u32> {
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
            self.facets
                .append(order[(group[0] >> 32) as usize], &mut bytes);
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
        self.dict.write(&entries, &[0; CLASSES]);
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

    fn save_keys(&mut self, pack: &mut PackWriter) {
        let docs = self.docs();
        for (i, t) in self.tombstones.iter_mut().enumerate() {
            t.place = docs + i as u32;
        }
        let text = &self.key_text;
        let key = |k: &Key| &text[k.text.0 as usize..k.text.1 as usize];
        let mut all: Vec<&Key> = self.keys.iter().chain(&self.tombstones).collect();
        all.sort_unstable_by_key(|k| key(k));
        let base = pack.out.len();
        let (mut dir, mut hashes) = (vec![], vec![]);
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
            hashes.push(hash_key(name));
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

/// Writes the unusual separators in slot order, and their texts by frequency.
fn save_gaps(
    fields: &[Stream; 4],
    names: &Terms,
    out: &mut BitWriter,
    pack: &mut PackWriter,
    books: &mut Vec<u8>,
) {
    let mut counts = vec![0u32; names.len()];
    fields
        .iter()
        .flat_map(|f| &f.gaps)
        .for_each(|g| counts[g.1 as usize] += 1);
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
    let mut base = 0;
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
    let mut number = 0;
    for field in fields {
        for &(slot, id) in &field.gaps {
            let slot = base + slot;
            while slot / GAP_BLOCK as u32 > number {
                block(&mut open, out);
                number += 1;
            }
            open.push((slot % GAP_BLOCK as u32, id));
        }
        base += field.slots() as u32;
    }
    while number * (GAP_BLOCK as u32) < base {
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

/// Number of messages or attachments, whichever a facet lists.
pub fn facet_universe(name: &[u8], docs: u32, attachments: u32) -> u32 {
    match name.first() {
        Some(&kind) if kind >= FACET_BASENAME => attachments,
        _ => docs,
    }
}
