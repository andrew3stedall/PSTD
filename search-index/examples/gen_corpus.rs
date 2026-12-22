//! Synthetic mail for benchmarks. Not a model of any real mailbox.
//! `gen_corpus bootstrap OUT SHARDS DOCS_PER_SHARD`
//! `gen_corpus delta OUT BASE_DOCS CHANGES PARENT_SHA [UNDATED]` leaves the last UNDATED new
//! messages without a sent time
//! `gen_corpus crowd OUT DOCS` gives short messages with 60 recipients
//! GEN_BCC=1 turns the sixth participant of a message into a Bcc one.
//!
//! Per message on average: about 1,300 words over body and attachment text, 0.6
//! attachments, 5 participants. Words follow a Zipf law over 400,000 forms, and 2%
//! are unique numbers. Sizes are log-normal. One attachment in ten repeats earlier
//! text. One message in twenty has accented text.
mod support;
use std::{fs, path::Path};
use support::*;

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678_9ABC_DEF1)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        (self.unit() * n as f64) as usize
    }
    fn lognormal(&mut self, median: f64, sigma: f64) -> usize {
        let (u, v) = (self.unit().max(1e-12), self.unit());
        let z = (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos();
        (median * (sigma * z).exp()) as usize
    }
}
const VOCAB: usize = 400_000;
const COMMON: &[&str] = &[
    "the", "to", "and", "of", "a", "in", "is", "for", "that", "on", "you", "we", "be", "with",
    "this", "are", "as", "it", "please", "will", "not", "or", "have", "your", "from", "at", "by",
    "if", "an", "our",
];
fn word(rank: usize, out: &mut String) {
    if let Some(w) = COMMON.get(rank) {
        return out.push_str(w);
    }
    let mut n = rank * 7 + 11;
    while n > 0 {
        out.push(b"bcdfghklmnprstvw"[n % 16] as char);
        n /= 16;
        out.push(b"aeiou"[n % 5] as char);
        n /= 5;
    }
}
fn text(rng: &mut Rng, words: usize, accents: bool) -> String {
    let mut out = String::with_capacity(words * 7);
    let top = (VOCAB as f64).ln();
    for i in 0..words {
        if i > 0 {
            let k = rng.below(100);
            out.push_str(match k {
                0..=5 => ", ",
                6..=10 => ". ",
                11 => "\n\n",
                12 => "-",
                13 => "'",
                14 => " (",
                _ => " ",
            });
        }
        if rng.below(50) == 0 {
            out.push_str(&rng.below(1 << 40).to_string());
            continue;
        }
        let at = out.len();
        word((rng.unit() * top).exp() as usize - 1, &mut out);
        if rng.below(10) == 0 {
            out[at..at + 1].make_ascii_uppercase();
        }
        if accents && rng.below(10) == 0 {
            out.push('é');
        }
    }
    out
}
fn chunks(s: &str) -> Vec<&str> {
    let (mut out, mut rest) = (vec![], s);
    while rest.len() > 4000 {
        let mut cut = 4000;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (a, b) = rest.split_at(cut);
        out.push(a);
        rest = b;
    }
    out.push(rest);
    out
}

const STEP: i64 = 7_000_000;
fn crowd(out: &Path, docs: usize) -> Result<serde_json::Value> {
    fs::create_dir_all(out.join("s0"))?;
    let mut entry = serde_json::Map::new();
    for (name, columns) in TABLES {
        let path = format!("s0/{name}.parquet");
        let mut table = Table::create(&out.join(&path), columns)?;
        for doc in 0..docs {
            let ids = [
                (doc as i64).into(),
                format!("msg-{doc:010}").into(),
                "1".into(),
            ];
            let row = |rest: Vec<Cell>| ids.iter().cloned().chain(rest).collect::<Vec<Cell>>();
            match name {
                "head" => table.push(row(vec![
                    1.into(),
                    "UPSERT".into(),
                    "h".into(),
                    "scope".into(),
                    (-(doc as i64)).into(),
                    "hi".into(),
                    60.into(),
                    0.into(),
                    1.into(),
                ]))?,
                "participant" => {
                    for p in 0..60 {
                        let who = (doc * 60 + p) % 2_000_003;
                        let domain = format!("department{}.example.com", who % 900);
                        table.push(row(vec![
                            (p as i64).into(),
                            "TO".into(),
                            format!("Person {who}").into(),
                            "SMTP".into(),
                            format!("person.{who}@{domain}").into(),
                            domain.into(),
                        ]))?;
                    }
                }
                "chunk" => table.push(row(vec![
                    "BODY".into(),
                    Cell::Null,
                    0.into(),
                    "see you there".into(),
                ]))?,
                _ => {}
            }
        }
        let rows = table.close()?;
        entry.insert(name.into(), file_entry(out, &path, rows)?);
    }
    Ok(entry.into())
}

/// Writes one message. `id` fixes its key, time and text. `seq` changes the text.
fn message(
    tables: &mut [Table],
    doc: i64,
    id: usize,
    seq: i64,
    delete: bool,
    undated: bool,
    old: &mut Vec<String>,
) -> Result<()> {
    let mut rng = Rng::new((id as u64) << 8 | seq as u64);
    let rng = &mut rng;
    let ids = [
        doc.into(),
        format!("msg-{id:010}").into(),
        seq.to_string().into(),
    ];
    let row = |rest: Vec<Cell>| ids.iter().cloned().chain(rest).collect::<Vec<Cell>>();
    let accents = rng.below(20) == 0;
    let (people, files) = match delete {
        true => (0, 0),
        false => (
            2 + rng.below(7),
            [0, 0, 0, 0, 0, 0, 1, 1, 2, 2][rng.below(10)],
        ),
    };
    let body = text(rng, rng_len(id, seq), accents);
    let parts = if delete { vec![] } else { chunks(&body) };
    let subject_words = 3 + rng.below(8);
    tables[0].push(row(vec![
        seq.into(),
        if delete { "DELETE" } else { "UPSERT" }.into(),
        format!("{:016x}", rng.next()).into(),
        format!("scope-{}", id % 5).into(),
        match undated {
            true => Cell::Null,
            false => (1_700_000_000_000_000 - id as i64 * STEP).into(),
        },
        text(rng, subject_words, accents).into(),
        (people as i64).into(),
        (files as i64).into(),
        (parts.len() as i64).into(),
    ]))?;
    let bcc = std::env::var_os("GEN_BCC").is_some();
    for p in 0..people {
        // Squaring skews the draw to a small set of busy correspondents.
        let who = (rng.unit().powi(3) * 60_000.0) as usize;
        let domain = format!("org{}.example", who % 900);
        tables[1].push(row(vec![
            (p as i64).into(),
            match (bcc && p == 5, p) {
                (true, _) => "BCC",
                _ => ["FROM", "TO", "TO", "CC"][p.min(3)],
            }
            .into(),
            format!("Person {who}").into(),
            "SMTP".into(),
            format!("person.{who}@{domain}").into(),
            domain.into(),
        ]))?;
    }
    for (i, part) in parts.iter().enumerate() {
        tables[3].push(row(vec![
            "BODY".into(),
            Cell::Null,
            (i as i64).into(),
            (*part).into(),
        ]))?;
    }
    for f in 0..files {
        let key = format!("att-{f}");
        let state = if rng.below(8) == 0 {
            "ENCRYPTED"
        } else {
            "INDEXED"
        };
        let content = if state != "INDEXED" {
            None
        } else if !old.is_empty() && rng.below(10) == 0 {
            Some(old[rng.below(old.len())].clone())
        } else {
            let words = rng.lognormal(900.0, 1.1).clamp(5, 60_000);
            Some(text(rng, words, accents))
        };
        let parts = content.as_deref().map(chunks).unwrap_or_default();
        let mut name = text(rng, 3, accents).replace('\n', " ");
        name.push_str([".pdf", ".docx", ".xlsx", ".txt"][rng.below(4)]);
        tables[2].push(row(vec![
            key.as_str().into(),
            name.into(),
            state.into(),
            (parts.len() as i64).into(),
        ]))?;
        for (i, part) in parts.iter().enumerate() {
            tables[3].push(row(vec![
                "ATTACHMENT".into(),
                key.as_str().into(),
                (i as i64).into(),
                (*part).into(),
            ]))?;
        }
        if let Some(s) = content {
            if old.len() < 64 {
                old.push(s);
            } else {
                let i = rng.below(64);
                old[i] = s;
            }
        }
    }
    Ok(())
}
fn rng_len(id: usize, seq: i64) -> usize {
    Rng::new((id as u64) << 9 | seq as u64)
        .lognormal(260.0, 1.0)
        .clamp(1, 40_000)
}

fn shard(out: &Path, n: usize, work: &[(usize, i64, bool, bool)]) -> Result<serde_json::Value> {
    fs::create_dir_all(out.join(format!("s{n}")))?;
    let path = |name: &str| format!("s{n}/{name}.parquet");
    let mut tables = TABLES
        .iter()
        .map(|(name, columns)| Table::create(&out.join(path(name)), columns))
        .collect::<Result<Vec<_>>>()?;
    let mut old = vec![];
    for (doc, &(id, seq, delete, undated)) in work.iter().enumerate() {
        message(&mut tables, doc as i64, id, seq, delete, undated, &mut old)?;
    }
    let mut entry = serde_json::Map::new();
    for (table, (name, _)) in tables.into_iter().zip(TABLES) {
        let rows = table.close()?;
        entry.insert(name.into(), file_entry(out, &path(name), rows)?);
    }
    Ok(entry.into())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let out = Path::new(&args[2]);
    let num = |i: usize| args[i].parse::<usize>().expect("number");
    fs::create_dir_all(out)?;
    let (kind, parent, plan): (_, _, Vec<Vec<_>>) = match args[1].as_str() {
        "bootstrap" => {
            let (shards, docs) = (num(3), num(4));
            let plan = (0..shards)
                .map(|s| {
                    (s * docs..(s + 1) * docs)
                        .map(|id| (id, 1, false, false))
                        .collect()
                })
                .collect();
            ("bootstrap", None, plan)
        }
        "delta" => {
            // 60% edits, 20% deletes, 20% new mail older than the base. Undated
            // mail sorts last, so it is the tail of the new mail.
            let (base, changes) = (num(3), num(4));
            let undated = args.get(6).map_or(0, |_| num(6));
            let step = base / (changes * 4 / 5);
            let mut work: Vec<_> = (0..changes * 4 / 5)
                .map(|i| (i * step, 2, i % 4 == 3, false))
                .collect();
            let new = changes / 5;
            assert!(undated <= new, "UNDATED is at most the new mail");
            work.extend((0..new).map(|i| (base + i, 2, false, i >= new - undated)));
            ("delta", Some(&args[5]), vec![work])
        }
        "crowd" => ("bootstrap", None, vec![]),
        _ => return Err("bootstrap, delta or crowd".into()),
    };
    // GEN_THREADS raises the default of at most 6. The output does not depend on it.
    let threads = match std::env::var("GEN_THREADS") {
        Ok(n) => n.parse::<usize>()?.max(1),
        Err(_) => std::thread::available_parallelism()?.get().min(6),
    };
    let mut shards = vec![];
    for group in plan.chunks(threads).enumerate() {
        let (g, group) = group;
        let done = std::thread::scope(|scope| {
            let jobs: Vec<_> = group
                .iter()
                .enumerate()
                .map(|(i, work)| scope.spawn(move || shard(out, g * threads + i, work)))
                .collect();
            jobs.into_iter()
                .map(|j| j.join().expect("shard writer"))
                .collect::<Result<Vec<_>>>()
        })?;
        shards.extend(done);
    }
    let mut count: usize = plan.iter().map(Vec::len).sum();
    if args[1] == "crowd" {
        count = num(3);
        shards.push(crowd(out, count)?);
    }
    let spec = serde_json::json!({
        "version":1,"run":kind,"kind":kind,"parent":parent,"policy_epoch":1,
        "watermark":if parent.is_some() {2} else {1},"work_count":count,"shards":shards});
    fs::write(out.join("export.json"), serde_json::to_vec(&spec)?)?;
    Ok(())
}
