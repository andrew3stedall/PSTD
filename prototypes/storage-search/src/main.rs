use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BLOCK: usize = 65536;
const BUCKETS: usize = 4096;
const LIMIT: usize = 32 * 1024 * 1024;
#[derive(Deserialize)]
struct Source {
    id: String,
    count: usize,
    chunks: Vec<(usize, String)>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Card {
    key: String,
    sent: i64,
    subject: String,
    sender: String,
}
#[derive(Deserialize)]
struct Email {
    #[serde(flatten)]
    card: Card,
    sources: Vec<Source>,
}
type Positions = BTreeMap<u16, Vec<(usize, usize)>>;
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}
fn bucket(s: &str) -> usize {
    crc32fast::hash(s.as_bytes()) as usize % BUCKETS
}
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Span(u64, usize, u32);
#[derive(Serialize, Deserialize)]
enum Posting {
    Sparse(Vec<u16>),
    Dense(Span),
}
#[derive(Serialize, Deserialize)]
struct Entry {
    ids: Posting,
    positions: BTreeMap<u16, Span>,
}
type Page = BTreeMap<String, Entry>;
#[derive(Serialize, Deserialize)]
struct Segment {
    count: usize,
    directory: Vec<Span>,
    cards: Vec<Span>,
}
struct Pack {
    file: io::BufWriter<File>,
    offset: u64,
}
impl Pack {
    fn put(&mut self, data: &[u8]) -> Result<Span> {
        if data.len() > LIMIT {
            return Err("oversized range, reduce segment size".into());
        }
        let span = Span(self.offset, data.len(), crc32fast::hash(data));
        self.file.write_all(data)?;
        self.offset += data.len() as u64;
        Ok(span)
    }
    fn json(&mut self, v: &impl Serialize) -> Result<Span> {
        self.put(&serde_json::to_vec(v)?)
    }
}
fn index(pack: &mut Pack, rows: &[Email]) -> Result<Span> {
    let mut terms = BTreeMap::<String, Positions>::new();
    let mut cards = vec![];
    for (doc, row) in rows.iter().enumerate() {
        let mut seen = BTreeSet::new();
        let mut add = |term: String, src, pos| {
            terms
                .entry(term)
                .or_default()
                .entry(doc as u16)
                .or_default()
                .push((src, pos))
        };
        for (pos, t) in tokens(&row.card.subject).into_iter().enumerate() {
            add(t, 0, pos)
        }
        for (i, s) in row.sources.iter().enumerate() {
            if s.id.is_empty() || !seen.insert(&s.id) || s.count == 0 || s.chunks.len() != s.count {
                return Err("invalid source or chunk count".into());
            }
            let mut text = String::new();
            for (expected, (seq, chunk)) in s.chunks.iter().enumerate() {
                if expected != *seq {
                    return Err("non-contiguous chunks".into());
                }
                text.push_str(chunk);
            }
            for (pos, t) in tokens(&text).into_iter().enumerate() {
                add(t, i + 1, pos)
            }
            if s.id != "body" {
                add("#attachment".into(), i + 1, 0)
            }
        }
    }
    let mut pages: Vec<Page> = (0..BUCKETS).map(|_| Page::new()).collect();
    for (word, positions) in terms {
        let ids = if positions.len() * 2 < BLOCK / 8 {
            Posting::Sparse(positions.keys().copied().collect())
        } else {
            let mut bits = vec![0; BLOCK / 8];
            for &id in positions.keys() {
                bits[id as usize / 8] |= 1 << (id % 8)
            }
            Posting::Dense(pack.put(&bits)?)
        };
        // Group by document range, so a common phrase can stop after the first page.
        let mut ranges = BTreeMap::<u16, Positions>::new();
        for (id, pos) in positions {
            ranges.entry(id / 256).or_default().insert(id, pos);
        }
        let mut spans = BTreeMap::new();
        for (group, postings) in ranges {
            spans.insert(group, pack.json(&postings)?);
        }
        pages[bucket(&word)].insert(
            word,
            Entry {
                ids,
                positions: spans,
            },
        );
    }
    for group in rows.chunks(128) {
        cards.push(pack.json(&group.iter().map(|r| &r.card).collect::<Vec<_>>())?);
    }
    let mut directory = vec![];
    for group in pages.chunks(64) {
        let spans = group
            .iter()
            .map(|p| pack.json(p))
            .collect::<Result<Vec<_>>>()?;
        directory.push(pack.json(&spans)?);
    }
    pack.json(&Segment {
        count: rows.len(),
        directory,
        cards,
    })
}
fn build(input: &Path, out: &Path) -> Result<()> {
    fs::create_dir(out)?;
    let mut pack = Pack {
        file: io::BufWriter::new(File::create(out.join("data"))?),
        offset: 0,
    };
    let mut segments = vec![];
    let mut rows = vec![];
    let mut last = None;
    for line in BufReader::new(File::open(input)?).lines() {
        let row: Email = serde_json::from_str(&line?)?;
        let order = (std::cmp::Reverse(row.card.sent), row.card.key.clone());
        if row.card.key.is_empty() || last.as_ref().is_some_and(|x| x >= &order) {
            return Err("expected sent DESC, key ASC, distinct rows".into());
        }
        last = Some(order);
        rows.push(row);
        if rows.len() == BLOCK {
            segments.push(index(&mut pack, &rows)?);
            rows.clear()
        }
    }
    if !rows.is_empty() {
        segments.push(index(&mut pack, &rows)?)
    }
    pack.file.flush()?;
    pack.file.get_ref().sync_all()?;
    let mut manifest = serde_json::to_vec(&segments)?;
    manifest.extend(crc32fast::hash(&manifest).to_le_bytes());
    let mut pending = File::create(out.join("pending"))?;
    pending.write_all(&manifest)?;
    pending.sync_all()?;
    fs::rename(out.join("pending"), out.join("v1"))?;
    #[cfg(unix)]
    {
        File::open(out)?.sync_all()?;
        File::open(out.canonicalize()?.parent().ok_or("missing parent")?)?.sync_all()?;
    }
    Ok(())
}
#[derive(Default, Serialize)]
struct Stats {
    reads: usize,
    bytes: usize,
    segments: usize,
    dense: usize,
    positions: usize,
}
struct Reader {
    file: File,
    stats: Stats,
}
impl Reader {
    fn get(&mut self, Span(at, n, crc): Span) -> Result<Vec<u8>> {
        if n > LIMIT || self.stats.bytes > LIMIT - n {
            return Err("query exceeds 32 MiB read budget".into());
        }
        let mut buf = vec![0; n];
        self.file.seek(SeekFrom::Start(at))?;
        self.file.read_exact(&mut buf)?;
        if crc32fast::hash(&buf) != crc {
            return Err("index checksum mismatch".into());
        }
        self.stats.reads += 1;
        self.stats.bytes += n;
        Ok(buf)
    }
    fn json<T: serde::de::DeserializeOwned>(&mut self, r: Span) -> Result<T> {
        Ok(serde_json::from_slice(&self.get(r)?)?)
    }
    fn candidates(
        &mut self,
        seg: &Segment,
        words: &[String],
        phrase: bool,
        remaining: usize,
    ) -> Result<Vec<u16>> {
        let mut entries = BTreeMap::new();
        for word in words {
            if entries.contains_key(word) {
                continue;
            }
            let slot = bucket(word);
            let group: Vec<Span> = self.json(seg.directory[slot / 64])?;
            let mut page: Page = self.json(group[slot % 64])?;
            let Some(e) = page.remove(word) else {
                return Ok(vec![]);
            };
            entries.insert(word, e);
        }
        let mut ordered: Vec<_> = entries.values().collect();
        ordered.sort_by_key(|e| match &e.ids {
            Posting::Sparse(v) => v.len(),
            Posting::Dense(_) => BLOCK,
        });
        let mut ids = if let Posting::Sparse(v) = &ordered[0].ids {
            let ids = v.clone();
            ordered.remove(0);
            ids
        } else {
            (0..seg.count).map(|x| x as u16).collect()
        };
        for e in ordered {
            match &e.ids {
                Posting::Sparse(list) => ids.retain(|id| list.binary_search(id).is_ok()),
                Posting::Dense(span) => {
                    let bits = self.get(*span)?;
                    self.stats.dense += 1;
                    ids.retain(|&id| bits[id as usize / 8] & (1 << (id % 8)) != 0)
                }
            }
            if ids.is_empty() {
                return Ok(ids);
            }
        }
        if phrase && words.len() > 1 {
            let mut verified = vec![];
            for group in ids.chunk_by(|a, b| a / 256 == b / 256) {
                let mut positions = BTreeMap::new();
                for (word, e) in &entries {
                    let range = e
                        .positions
                        .get(&(group[0] / 256))
                        .ok_or("missing positions")?;
                    positions.insert(*word, self.json::<Positions>(*range)?);
                    self.stats.positions += 1;
                }
                let maps: Vec<_> = words.iter().map(|w| &positions[w]).collect();
                for id in group {
                    if maps[0][id].iter().any(|&(src, p)| {
                        maps.iter()
                            .enumerate()
                            .skip(1)
                            .all(|(i, map)| map[id].binary_search(&(src, p + i)).is_ok())
                    }) {
                        verified.push(*id);
                        if verified.len() == remaining {
                            return Ok(verified);
                        }
                    }
                }
            }
            return Ok(verified);
        }
        Ok(ids)
    }
}
fn search(root: &Path, mode: &str, q: &str) -> Result<()> {
    let mut words = tokens(q);
    if words.is_empty() || words.len() > 32 {
        return Err("expected 1 to 32 tokens".into());
    }
    if mode == "attached" {
        words.push("#attachment".into())
    }
    let mut manifest = vec![];
    File::open(root.join("v1"))?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut manifest)?;
    if manifest.len() > LIMIT {
        return Err("oversized manifest".into());
    }
    let n = manifest.len().checked_sub(4).ok_or("short manifest")?;
    if crc32fast::hash(&manifest[..n]).to_le_bytes() != manifest[n..] {
        return Err("manifest checksum mismatch".into());
    }
    manifest.truncate(n);
    let spans: Vec<Span> = serde_json::from_slice(&manifest)?;
    let mut reader = Reader {
        file: File::open(root.join("data"))?,
        stats: Stats {
            reads: 1,
            bytes: n + 4,
            ..Stats::default()
        },
    };
    let mut hits = vec![];
    for span in spans {
        let seg: Segment = reader.json(span)?;
        reader.stats.segments += 1;
        let mut group = None;
        let mut cards = Vec::<Card>::new();
        for id in reader
            .candidates(&seg, &words, mode == "phrase", 50 - hits.len())?
            .into_iter()
            .take(50 - hits.len())
        {
            let page = id as usize / 128;
            if group != Some(page) {
                cards = reader.json(seg.cards[page])?;
                group = Some(page);
            }
            hits.push(cards[id as usize % 128].clone());
        }
        if hits.len() == 50 {
            break;
        }
    }
    println!("{}", serde_json::json!({"hits":hits,"stats":reader.stats}));
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    match args.as_slice() {
        [_, op, input, out] if op == "build" => build(input.as_ref(), out.as_ref()),
        [_, op, root, q] if matches!(op.as_str(), "and" | "phrase" | "attached") => {
            search(root.as_ref(), op, q)
        }
        _ => Err("build INPUT.ndjson NEW_DIR | and|phrase|attached DIR 'terms'".into()),
    }
}
