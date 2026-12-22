//! The output root: manifests, immutable packs and temporary files.
use crate::{
    bits::{put_varint, Fields},
    pairs::PairPack,
    part::{Summary, STATES},
    read::{damaged, PackRef, PageCache, Part, Reads},
    routing::{RoutingPack, ROUTING_GROUP},
    sha::{hex, sha256},
    text::UNICODE,
    Res,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const LEMMAS: &str = include_str!("../lemma_en.txt");
const STATE_MAGIC: &[u8; 8] = b"mailst01";

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct AnalyzerId {
    id: String,
    unicode: String,
    lemma_sha256: String,
    normal: String,
    words: String,
}

impl AnalyzerId {
    pub fn current() -> Self {
        Self {
            id: "mail-text-1".into(),
            unicode: UNICODE.into(),
            lemma_sha256: hex(&sha256(LEMMAS.as_bytes())),
            normal: "nfc-casefold-nfc-spaces".into(),
            words: "L|M|N".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Totals {
    pub live_messages: u64,
    pub suppressed_messages: u64,
    pub tombstones: u64,
    pub segments: u64,
    pub attachments: BTreeMap<String, u64>,
}

impl Totals {
    pub fn add_states(&mut self, states: &[u64; 5], sign: i64) {
        for (name, &n) in STATES.iter().zip(states) {
            let total = self.attachments.entry((*name).into()).or_default();
            *total = total.wrapping_add_signed(sign * n as i64);
        }
    }
}

/// Checksum of a footer, which holds or covers all other checksums.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FooterRef {
    pub bytes: u32,
    pub crc32: u32,
}

/// Where the state pack lists the suppressed messages and tombstones of a part.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeadRef {
    pub messages: u64,
    pub tombstones: u64,
    at: u64,
    bytes: u32,
    crc32: u32,
}

/// Facts about a part that save opening its pack.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PartEntry {
    pub segment: u64,
    pub messages: u64,
    pub tombstones: u64,
    pub weight: u64,
    pub newest: Option<i64>,
    pub oldest: Option<i64>,
    pub footer: FooterRef,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub dead: Option<DeadRef>,
    /// Attachments per state, known only to the run that made the part.
    #[serde(skip)]
    pub states: [u64; 5],
}

impl PartEntry {
    pub fn new(segment: u64, summary: &Summary, footer: FooterRef) -> Self {
        Self {
            segment,
            messages: summary.docs.into(),
            tombstones: summary.tombstones.into(),
            weight: summary.weight,
            newest: summary.newest,
            oldest: summary.oldest,
            footer,
            dead: None,
            states: summary.states,
        }
    }

    pub fn live(&self) -> u64 {
        self.messages
            - self
                .dead
                .as_ref()
                .map_or(0, |d| d.messages)
                .min(self.messages)
    }
}

/// Routing pack metadata covering up to 64 part packs in `manifest.packs`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RoutingEntry {
    /// Part indices in `manifest.packs` corresponding to slots `0..parts.len()`.
    /// `None` marks a slot whose part was removed during compaction.
    pub parts: Vec<Option<usize>>,
    pub footer: FooterRef,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PackEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    /// Present for part packs, which come first.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub part: Option<PartEntry>,
    /// Present for routing packs, which follow part packs and precede the state pack.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub routing: Option<RoutingEntry>,
    /// Present for pair packs, which follow routing packs. Slots are those of a routing pack.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pairs: Option<RoutingEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub version: u64,
    pub run: String,
    pub parent: Option<String>,
    pub policy_epoch: i64,
    pub source_watermark: i64,
    pub analyzer: AnalyzerId,
    /// Most words indexed of one attachment's text, if there is a limit.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub attachment_words: Option<usize>,
    pub work_digest: String,
    pub counts: Totals,
    pub packs: Vec<PackEntry>,
}

pub fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Manifest {
    pub fn load(root: &Path, digest: &str) -> Res<Self> {
        if !is_digest(digest) {
            return Err("a manifest name is 64 lowercase hex digits".into());
        }
        let raw = fs::read(root.join("manifests").join(format!("{digest}.json")))
            .map_err(|e| format!("cannot read the manifest: {e}"))?;
        if hex(&sha256(&raw)) != digest {
            return Err("the manifest is damaged".into());
        }
        let manifest: Self =
            serde_json::from_slice(&raw).map_err(|_| "the manifest cannot be understood")?;
        if manifest.version != 1 {
            return Err("the manifest version is not supported".into());
        }
        if manifest.analyzer != AnalyzerId::current() {
            return Err("the index was built with another analyzer".into());
        }
        if manifest.packs.is_empty() {
            return Err("the manifest cannot be understood".into());
        }
        let last = manifest.packs.len() - 1;
        let part_count = manifest
            .packs
            .iter()
            .take_while(|p| p.part.is_some())
            .count();
        let fine = manifest.packs.iter().enumerate().all(|(i, p)| {
            let valid_kind = if i < part_count {
                p.part.is_some() && p.routing.is_none() && p.pairs.is_none()
            } else if i < last {
                p.part.is_none()
                    && p.routing.is_some() != p.pairs.is_some()
                    && p.routing.as_ref().or(p.pairs.as_ref()).is_some_and(|r| {
                        !r.parts.is_empty()
                            && r.parts.len() <= ROUTING_GROUP
                            && r.parts
                                .iter()
                                .all(|slot| slot.is_none_or(|idx| idx < part_count))
                    })
            } else {
                p.part.is_none() && p.routing.is_none() && p.pairs.is_none()
            };
            valid_kind && is_digest(&p.sha256) && p.path == format!("packs/{}.pack", p.sha256)
        });
        if !fine {
            return Err("the manifest cannot be understood".into());
        }
        Ok(manifest)
    }

    /// Number of part packs (indices `0..part_count()`).
    pub fn part_count(&self) -> usize {
        self.packs.iter().take_while(|p| p.part.is_some()).count()
    }

    /// Entries of all parts.
    pub fn parts(&self) -> impl Iterator<Item = (&PackEntry, &PartEntry)> {
        self.packs
            .iter()
            .filter_map(|p| Some((p, p.part.as_ref()?)))
    }

    /// Index, pack entry, and routing entry of every routing pack.
    pub fn routings(&self) -> impl Iterator<Item = (usize, &PackEntry, &RoutingEntry)> {
        self.packs
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p, p.routing.as_ref()?)))
    }

    pub fn open_routing(
        &self,
        root: &Path,
        pack_index: usize,
        cache: Option<std::sync::Arc<PageCache>>,
        reads: &Reads,
    ) -> Res<RoutingPack> {
        let pack = &self.packs[pack_index];
        let routing = pack.routing.as_ref().ok_or_else(damaged)?;
        let want = PackRef {
            bytes: pack.bytes,
            footer_len: routing.footer.bytes,
            footer_crc: routing.footer.crc32,
        };
        let opened = RoutingPack::open(
            &root.join(&pack.path),
            want,
            cache.map(|c| (pack_index as u64, c)),
            reads,
        )?;
        if opened.parts != routing.parts.len() {
            return Err(damaged());
        }
        Ok(opened)
    }

    pub fn open_pairs(&self, root: &Path, index: usize, reads: &Reads) -> Res<PairPack> {
        let pack = &self.packs[index];
        let pairs = pack.pairs.as_ref().ok_or_else(damaged)?;
        let want = PackRef {
            bytes: pack.bytes,
            footer_len: pairs.footer.bytes,
            footer_crc: pairs.footer.crc32,
        };
        PairPack::open(&root.join(&pack.path), want, pairs.parts.len(), reads)
    }

    pub fn open(&self, root: &Path, index: usize, reads: &Reads) -> Res<Part> {
        self.open_cached(root, index, None, reads)
    }

    pub fn open_cached(
        &self,
        root: &Path,
        index: usize,
        cache: Option<std::sync::Arc<PageCache>>,
        reads: &Reads,
    ) -> Res<Part> {
        let pack = &self.packs[index];
        let part = pack.part.as_ref().ok_or_else(damaged)?;
        let want = PackRef {
            bytes: pack.bytes,
            footer_len: part.footer.bytes,
            footer_crc: part.footer.crc32,
        };
        let opened = Part::open(
            &root.join(&pack.path),
            want,
            self.dead(root, index, reads)?,
            cache.map(|c| (index as u64, c)),
            reads,
        )?;
        let c = opened.counts();
        if (u64::from(c.docs), u64::from(c.tombstones)) != (part.messages, part.tombstones) {
            return Err(damaged());
        }
        Ok(opened)
    }

    /// Numbers of the suppressed messages and tombstones of a part.
    pub fn dead(&self, root: &Path, index: usize, reads: &Reads) -> Res<Vec<u32>> {
        let part = self.packs[index].part.as_ref().ok_or_else(damaged)?;
        let Some(dead) = &part.dead else {
            return Ok(vec![]);
        };
        let file = File::open(root.join(&self.packs[self.packs.len() - 1].path))
            .map_err(|e| format!("cannot open a pack: {e}"))?;
        let mut buf = vec![0; dead.bytes as usize];
        file.read_exact_at(&mut buf, dead.at)
            .map_err(|_| damaged())?;
        reads.add(1, buf.len() as u64);
        if crc32fast::hash(&buf) != dead.crc32 {
            return Err(damaged());
        }
        let (mut f, mut out, mut next) = (Fields(&buf), vec![], 0u64);
        while !f.0.is_empty() {
            let v = next + f.varint().ok_or_else(damaged)?;
            out.push(v.try_into().map_err(|_| damaged())?);
            next = v + 1;
        }
        Ok(out)
    }
}

/// Encodes the suppressed numbers of all parts and points the entries at them.
pub fn state_pack(parts: &mut [PackEntry], dead: &[Vec<u32>]) -> Vec<u8> {
    let mut out = STATE_MAGIC.to_vec();
    for (entry, dead) in parts.iter_mut().zip(dead) {
        let Some(part) = &mut entry.part else {
            continue;
        };
        part.dead = None;
        if dead.is_empty() {
            continue;
        }
        let (start, mut next) = (out.len(), 0);
        for &v in dead {
            put_varint(&mut out, u64::from(v - next));
            next = v + 1;
        }
        let messages = dead.partition_point(|&v| u64::from(v) < part.messages) as u64;
        part.dead = Some(DeadRef {
            messages,
            tombstones: dead.len() as u64 - messages,
            at: start as u64,
            bytes: (out.len() - start) as u32,
            crc32: crc32fast::hash(&out[start..]),
        });
    }
    out
}

/// Write access to a root for one run.
pub struct Store {
    root: PathBuf,
    /// Temporary files of this run start with this path.
    prefix: PathBuf,
    /// Locked while the run lives, so that others can tell dead runs apart.
    _lock: File,
    serial: AtomicU64,
}

/// A written and synced file that has no final name yet.
pub struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Store {
    pub fn open(root: &Path) -> Res<Self> {
        for dir in ["packs", "manifests", "tmp"] {
            fs::create_dir_all(root.join(dir))
                .map_err(|e| format!("cannot create the output root: {e}"))?;
        }
        let tmp = root.join("tmp");
        clear_dead_runs(&tmp);
        for _ in 0..100 {
            let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
            let prefix = tmp.join(format!("{}-{}", std::process::id(), time.as_nanos()));
            let path = lock_path(&prefix);
            let lock = match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("cannot write to the output root: {e}").into()),
            };
            // Another run may take an unlocked file for the leftover of a dead run.
            if let Err(TryLockError::WouldBlock) = lock.try_lock() {
                continue;
            }
            let same = fs::metadata(&path)
                .is_ok_and(|m| Some(m.ino()) == lock.metadata().ok().map(|m| m.ino()));
            if same {
                return Ok(Self {
                    root: root.into(),
                    prefix,
                    _lock: lock,
                    serial: AtomicU64::new(0),
                });
            }
        }
        Err("cannot lock a temporary file in the output root".into())
    }

    /// A new temporary file for private use. It is removed with the run.
    pub fn scratch(&self) -> Res<File> {
        let path = self.temporary_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        fs::remove_file(&path)?;
        Ok(file)
    }

    fn temporary_path(&self) -> PathBuf {
        let mut name = self.prefix.clone().into_os_string();
        name.push(format!("-{}", self.serial.fetch_add(1, Ordering::Relaxed)));
        name.into()
    }

    /// Writes and syncs a file under a temporary name.
    pub fn write(&self, data: &[u8]) -> Res<Temporary> {
        let path = self.temporary_path();
        let bad = |e| format!("cannot write to the output root: {e}");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(bad)?;
        let done = Temporary(path);
        file.write_all(data).map_err(bad)?;
        file.sync_all().map_err(bad)?;
        Ok(done)
    }

    /// Gives a finished file its final name. An equal file may already be there.
    pub fn publish(&self, file: Temporary, data: &[u8], path: &str) -> Res<()> {
        let target = self.root.join(path);
        match fs::hard_link(&file.0, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            // Some file systems have no hard links.
            Err(_) if !target.exists() => {
                fs::rename(&file.0, &target).map_err(|e| format!("cannot publish a file: {e}"))?;
                return Ok(());
            }
            Err(_) => {}
        }
        if !same_content(&target, data)? {
            return Err(format!("{path} exists with other content").into());
        }
        Ok(())
    }

    /// Makes the names of published files durable.
    pub fn sync(&self, dir: &str) -> Res<()> {
        File::open(self.root.join(dir))?.sync_all()?;
        Ok(())
    }

    /// Publishes the manifest and returns its digest. All packs must be in place.
    pub fn commit(&self, manifest: &Manifest) -> Res<String> {
        let mut data = serde_json::to_vec(manifest)?;
        data.push(b'\n');
        let digest = hex(&sha256(&data));
        self.sync("packs")?;
        let file = self.write(&data)?;
        self.publish(file, &data, &format!("manifests/{digest}.json"))?;
        self.sync("manifests")?;
        Ok(digest)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_file(lock_path(&self.prefix));
    }
}

fn lock_path(prefix: &Path) -> PathBuf {
    let mut name = prefix.to_path_buf().into_os_string();
    name.push(".lock");
    name.into()
}

fn same_content(path: &Path, data: &[u8]) -> Res<bool> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != data.len() as u64 {
        return Ok(false);
    }
    let mut buf = vec![0; 1 << 18];
    for chunk in data.chunks(buf.len()) {
        let buf = &mut buf[..chunk.len()];
        file.read_exact(buf)?;
        if buf != chunk {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes temporary files of runs that no longer hold their lock. Failure is harmless.
fn clear_dead_runs(tmp: &Path) {
    let names = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect()
    };
    for path in names(tmp) {
        if path.extension().is_none_or(|e| e != "lock") {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let run = path
            .file_stem()
            .map(|s| format!("{}-", s.to_string_lossy()));
        for other in names(tmp) {
            let name = other.file_name().map(|n| n.to_string_lossy().into_owned());
            if name
                .zip(run.as_ref())
                .is_some_and(|(n, run)| n.starts_with(run.as_str()))
            {
                let _ = fs::remove_file(other);
            }
        }
        let _ = fs::remove_file(&path);
    }
}
