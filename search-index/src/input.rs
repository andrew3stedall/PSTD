//! Reads and checks an export.
use crate::{
    build::{Batch, DocIn, FileIn, PersonIn, ROW},
    part::{BCC, STATES},
    sha::{hex, Hasher},
    text::{WordLimit, UNICODE},
    Res,
};
use parquet::{
    basic::Type,
    column::reader::{ColumnReader, ColumnReaderImpl},
    data_type::{ByteArray, ByteArrayType, Int32Type, Int64Type},
    file::reader::{FileReader, SerializedFileReader},
};
use serde::Deserialize;
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
};

#[derive(Deserialize)]
pub struct Export {
    version: u64,
    pub run: String,
    kind: String,
    pub parent: Option<String>,
    pub policy_epoch: i64,
    pub watermark: i64,
    work_count: u64,
    pub shards: Vec<ShardSpec>,
}

#[derive(Deserialize, Clone)]
pub struct ShardSpec {
    pub head: FileSpec,
    pub participant: FileSpec,
    pub attachment: FileSpec,
    pub chunk: FileSpec,
}

#[derive(Deserialize, Clone)]
pub struct FileSpec {
    path: String,
    pub rows: u64,
    pub bytes: u64,
    sha256: String,
}

pub const MAX_DOCS: u64 = 65_536;

impl Export {
    pub fn load(dir: &Path) -> Res<Self> {
        let raw = std::fs::read(dir.join("export.json"))
            .map_err(|e| format!("cannot read export.json: {e}"))?;
        let spec: Self =
            serde_json::from_slice(&raw).map_err(|e| format!("export.json is invalid: {e}"))?;
        if spec.version != 1 {
            return Err("export version is not supported".into());
        }
        match (spec.kind.as_str(), &spec.parent) {
            ("bootstrap", None) => {}
            ("delta", Some(p)) if crate::store::is_digest(p) => {}
            ("bootstrap" | "delta", _) => return Err("export kind and parent do not agree".into()),
            _ => return Err("export kind is unknown".into()),
        }
        if spec.shards.iter().any(|s| s.head.rows > MAX_DOCS) {
            return Err("a shard has too many messages".into());
        }
        let rows = spec.shards.iter().map(|s| s.head.rows).sum::<u64>();
        if rows != spec.work_count {
            return Err("work_count differs from the head rows".into());
        }
        debug_assert_eq!(UNICODE, "16.0.0");
        Ok(spec)
    }
}

impl FileSpec {
    /// Location inside the export. Links must not lead outside.
    pub fn locate(&self, dir: &Path) -> Res<PathBuf> {
        let path = Path::new(&self.path);
        let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
        if !plain || self.path.is_empty() {
            return Err("an export path is not a plain relative path".into());
        }
        let bad = |e| format!("cannot open an export file: {e}");
        let full = dir.join(path).canonicalize().map_err(bad)?;
        if !full.starts_with(dir.canonicalize().map_err(bad)?) {
            return Err("an export path leads outside the export".into());
        }
        Ok(full)
    }

    /// Reads the whole file and compares its size and digest.
    pub fn verify(&self, path: &Path, stop: impl Fn() -> bool) -> Res<()> {
        let mut file = File::open(path)?;
        let mut hasher = Hasher::default();
        let mut buf = vec![0; 256 << 10];
        let mut total = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if stop() {
                return Err("stopped".into());
            }
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        if total != self.bytes || hex(&hasher.finish()) != self.sha256 {
            return Err("an export file differs from its size or digest".into());
        }
        Ok(())
    }
}

/// A Parquet file whose columns are read one by one.
pub struct Table {
    file: Arc<SerializedFileReader<File>>,
    rows: u64,
}

impl Table {
    pub fn open(spec: &FileSpec, dir: &Path) -> Res<Self> {
        let file = File::open(spec.locate(dir)?)?;
        if file.metadata()?.len() != spec.bytes {
            return Err("an export file differs from its size or digest".into());
        }
        let file =
            SerializedFileReader::new(file).map_err(|_| "an export file is not valid Parquet")?;
        let meta = file.metadata().file_metadata();
        if u64::try_from(meta.num_rows()) != Ok(spec.rows) {
            return Err("an export file differs from its row count".into());
        }
        Ok(Self {
            file: Arc::new(file),
            rows: spec.rows,
        })
    }

    fn column(&self, name: &str) -> Res<(Arc<SerializedFileReader<File>>, usize, i16)> {
        let schema = self.file.metadata().file_metadata().schema_descr();
        let found = (0..schema.num_columns()).find(|&i| schema.column(i).path().string() == name);
        let i = found.ok_or_else(|| format!("column {name} is missing"))?;
        let column = schema.column(i);
        if column.max_rep_level() > 0 || column.max_def_level() > 1 {
            return Err(format!("column {name} is nested").into());
        }
        Ok((self.file.clone(), i, column.max_def_level()))
    }

    /// Uncompressed size of a column according to the file.
    pub fn size(&self, name: &str) -> Res<usize> {
        let (_, i, _) = self.column(name)?;
        let sizes = self
            .file
            .metadata()
            .row_groups()
            .iter()
            .map(|g| g.column(i).uncompressed_size());
        Ok(sizes.map(|s| usize::try_from(s).unwrap_or(0)).sum())
    }

    pub fn text(&self, name: &'static str) -> Res<Column<Text>> {
        Column::new(self, name)
    }

    pub fn int(&self, name: &'static str) -> Res<Column<Int>> {
        Column::new(self, name)
    }
}

/// How values of a column are decoded.
pub trait Values: Default {
    type Item: Default;
    fn read(
        &mut self,
        reader: &mut ColumnReader,
        rows: usize,
        defs: Option<&mut Vec<i16>>,
    ) -> Option<usize>;
    fn take(&mut self, i: usize) -> Option<Self::Item>;
    /// Size of the values in memory.
    fn bytes(&self) -> usize;
    const TYPES: &'static [Type];
}

#[derive(Default)]
pub struct Text(Vec<ByteArray>);

#[derive(Default)]
pub struct Int(Vec<i64>, Vec<i32>);

fn records<T: parquet::data_type::DataType>(
    reader: &mut ColumnReaderImpl<T>,
    rows: usize,
    defs: Option<&mut Vec<i16>>,
    out: &mut Vec<T::T>,
) -> Option<usize> {
    out.clear();
    reader.read_records(rows, defs, None, out).ok().map(|r| r.0)
}

impl Values for Text {
    type Item = ByteArray;
    const TYPES: &'static [Type] = &[Type::BYTE_ARRAY];
    fn read(
        &mut self,
        reader: &mut ColumnReader,
        rows: usize,
        defs: Option<&mut Vec<i16>>,
    ) -> Option<usize> {
        let ColumnReader::ByteArrayColumnReader(r) = reader else {
            return None;
        };
        records::<ByteArrayType>(r, rows, defs, &mut self.0)
    }
    fn take(&mut self, i: usize) -> Option<ByteArray> {
        self.0.get_mut(i).map(std::mem::take)
    }
    fn bytes(&self) -> usize {
        self.0.iter().map(ByteArray::len).sum()
    }
}

impl Values for Int {
    type Item = i64;
    const TYPES: &'static [Type] = &[Type::INT64, Type::INT32];
    fn read(
        &mut self,
        reader: &mut ColumnReader,
        rows: usize,
        defs: Option<&mut Vec<i16>>,
    ) -> Option<usize> {
        match reader {
            ColumnReader::Int64ColumnReader(r) => records::<Int64Type>(r, rows, defs, &mut self.0),
            ColumnReader::Int32ColumnReader(r) => {
                let n = records::<Int32Type>(r, rows, defs, &mut self.1);
                self.0.clear();
                self.0.extend(self.1.iter().map(|&v| i64::from(v)));
                n
            }
            _ => None,
        }
    }
    fn take(&mut self, i: usize) -> Option<i64> {
        self.0.get(i).copied()
    }
    fn bytes(&self) -> usize {
        self.0.len() * 8
    }
}

/// Values of one column in row order.
pub struct Column<V> {
    name: &'static str,
    file: Arc<SerializedFileReader<File>>,
    index: usize,
    optional: bool,
    group: usize,
    reader: Option<ColumnReader>,
    values: V,
    defs: Vec<i16>,
    /// Rows to read next time.
    ahead: usize,
    /// Rows buffered, next row and next value in the buffer.
    rows: usize,
    row: usize,
    value: usize,
    left: u64,
}

/// Most rows and most text to decode ahead.
const ROWS: usize = 2048;
const AHEAD: usize = 1 << 20;

impl<V: Values> Column<V> {
    fn new(table: &Table, name: &'static str) -> Res<Self> {
        let (file, index, level) = table.column(name)?;
        let schema = file.metadata().file_metadata().schema_descr();
        let column = schema.column(index);
        // Also in a file without rows. A decimal with a fraction is not an integer.
        if !V::TYPES.contains(&column.physical_type()) || column.type_scale() > 0 {
            return Err(format!("column {name} has the wrong type").into());
        }
        Ok(Self {
            name,
            file,
            index,
            optional: level > 0,
            group: 0,
            reader: None,
            values: V::default(),
            defs: vec![],
            ahead: 8,
            rows: 0,
            row: 0,
            value: 0,
            left: table.rows,
        })
    }

    fn bad(&self) -> Box<dyn std::error::Error + Send + Sync> {
        format!("column {} cannot be read", self.name).into()
    }

    fn fill(&mut self) -> Res<()> {
        loop {
            if self.reader.is_none() {
                if self.group >= self.file.num_row_groups() {
                    return Err(self.bad());
                }
                let group = self
                    .file
                    .get_row_group(self.group)
                    .map_err(|_| self.bad())?;
                let reader = group
                    .get_column_reader(self.index)
                    .map_err(|_| self.bad())?;
                self.reader = Some(reader);
                self.group += 1;
            }
            let reader = self.reader.as_mut().expect("set above");
            self.defs.clear();
            let defs = self.optional.then_some(&mut self.defs);
            let rows = self.values.read(reader, self.ahead, defs);
            self.rows = rows.ok_or_else(|| self.bad())?;
            (self.row, self.value) = (0, 0);
            if self.rows > 0 {
                // Cells can be large, and those that follow are probably like these.
                let fit = AHEAD * self.rows / self.values.bytes().max(1);
                self.ahead = fit.clamp(1, ROWS).min(self.ahead * 4);
                return Ok(());
            }
            self.reader = None;
        }
    }

    /// The next row. The outer `None` means there are no more rows.
    pub fn next(&mut self) -> Res<Option<Option<V::Item>>> {
        if self.left == 0 {
            return Ok(None);
        }
        if self.row == self.rows {
            self.fill()?;
        }
        self.left -= 1;
        let row = self.row;
        self.row += 1;
        if self.optional && self.defs.get(row).is_none_or(|&d| d == 0) {
            return Ok(Some(None));
        }
        let value = self.values.take(self.value).ok_or_else(|| self.bad())?;
        self.value += 1;
        Ok(Some(Some(value)))
    }

    /// The next row, which must exist.
    pub fn maybe(&mut self) -> Res<Option<V::Item>> {
        match self.next()? {
            Some(v) => Ok(v),
            None => Err(format!("rows are missing in column {}", self.name).into()),
        }
    }

    /// The next row, which must exist and not be null.
    pub fn get(&mut self) -> Res<V::Item> {
        match self.maybe()? {
            Some(v) => Ok(v),
            None => Err(format!("column {} holds a null", self.name).into()),
        }
    }
}

impl Column<Text> {
    /// Moves to the next row and checks that it has this value.
    fn expect(&mut self, want: &ByteArray) -> Res<()> {
        if self.get()?.data() != want.data() {
            return Err(format!(
                "column {} of a child row differs from its message",
                self.name
            )
            .into());
        }
        Ok(())
    }

    pub fn string(&mut self) -> Res<ByteArray> {
        let v = self.get()?;
        self.utf8(v)
    }

    fn maybe_string(&mut self) -> Res<Option<ByteArray>> {
        self.maybe()?.map(|v| self.utf8(v)).transpose()
    }

    fn utf8(&self, v: ByteArray) -> Res<ByteArray> {
        match std::str::from_utf8(v.data()) {
            Ok(_) => Ok(v),
            Err(_) => Err(format!("column {} is not UTF-8", self.name).into()),
        }
    }
}

pub fn is_upsert(op: &[u8]) -> Res<bool> {
    match op {
        b"UPSERT" => Ok(true),
        b"DELETE" => Ok(false),
        _ => Err("op is neither UPSERT nor DELETE".into()),
    }
}

fn size(v: &Option<ByteArray>) -> usize {
    v.as_ref().map_or(0, ByteArray::len)
}

fn count(v: i64) -> Res<usize> {
    usize::try_from(v).map_err(|_| "a row count is negative".into())
}

/// Ids at the start of every child row.
struct Ids {
    doc: Column<Int>,
    key: Column<Text>,
    rev: Column<Text>,
    table: &'static str,
}

impl Ids {
    fn new(t: &Table, table: &'static str) -> Res<Self> {
        Ok(Self {
            doc: t.int("doc_no")?,
            key: t.text("msg_key")?,
            rev: t.text("rev")?,
            table,
        })
    }

    fn check(&mut self, doc: usize, key: &ByteArray, rev: &ByteArray) -> Res<()> {
        if self.doc.next()?.flatten() != Some(doc as i64) {
            return Err(format!("{} rows do not match the messages", self.table).into());
        }
        self.key.expect(key)?;
        self.rev.expect(rev)
    }
}

/// Receives the messages of a shard.
pub trait Sink {
    /// Called before the rows of a message are read. False skips it after checking.
    fn wants(&mut self, doc: usize) -> bool;
    /// Called for every head row, wanted or not, to build the work digest on bootstrap.
    fn head_row(&mut self, _key: &ByteArray, _rev: &ByteArray, _seq: i64, _upsert: bool) {}
    /// Called after each piece of text with its size, so memory can be reserved.
    fn grow(&mut self, bytes: usize) -> Res<()>;
    /// Called for each row with the size of its strings that are not text to analyse.
    fn weigh(&mut self, bytes: usize) -> Res<()>;
    fn batch(&mut self) -> &mut Batch;
    /// Called after each message that was wanted.
    fn added(&mut self) -> Res<()>;
}

type ChunkMsg = Res<(Vec<ByteArray>, bool)>;

impl Column<Text> {
    /// Streams all values of one row group into `tx` in bounded chunks, ending with `(_, true)`.
    /// Returns `false` if the receiver hung up.
    fn stream_group(&mut self, group_idx: usize, tx: &mpsc::SyncSender<ChunkMsg>) -> bool {
        let group = match self.file.get_row_group(group_idx) {
            Ok(g) => g,
            Err(_) => {
                let _ = tx.send(Err(self.bad()));
                return false;
            }
        };
        let mut reader = match group.get_column_reader(self.index) {
            Ok(r) => r,
            Err(_) => {
                let _ = tx.send(Err(self.bad()));
                return false;
            }
        };
        let mut batch = Vec::with_capacity(256);
        let mut bytes = 0usize;
        loop {
            self.defs.clear();
            let defs = self.optional.then_some(&mut self.defs);
            let Some(rows) = self.values.read(&mut reader, self.ahead, defs) else {
                let _ = tx.send(Err(self.bad()));
                return false;
            };
            if rows == 0 {
                return tx.send(Ok((batch, true))).is_ok();
            }
            let fit = AHEAD * rows / self.values.bytes().max(1);
            self.ahead = fit.clamp(1, ROWS).min(self.ahead * 4);
            for row in 0..rows {
                if self.optional && self.defs.get(row).is_none_or(|&d| d == 0) {
                    let _ = tx.send(Err(format!("column {} holds a null", self.name).into()));
                    return false;
                }
                let Some(v) = self.values.take(row) else {
                    let _ = tx.send(Err(self.bad()));
                    return false;
                };
                bytes += v.len();
                batch.push(v);
                if batch.len() >= 256 || bytes >= AHEAD {
                    let send = std::mem::replace(&mut batch, Vec::with_capacity(256));
                    bytes = 0;
                    if tx.send(Ok((send, false))).is_err() {
                        return false;
                    }
                }
            }
        }
    }
}

/// Either reads `chunk_text` directly or consumes row-group-parallel prefetched batches.
enum ChunkText {
    Direct(Box<Column<Text>>),
    Prefetched {
        rxs: Vec<mpsc::Receiver<ChunkMsg>>,
        cur_group: usize,
        num_groups: usize,
        buf: std::vec::IntoIter<ByteArray>,
    },
}

impl ChunkText {
    fn get(&mut self) -> Res<ByteArray> {
        match self {
            Self::Direct(col) => col.get(),
            Self::Prefetched {
                rxs,
                cur_group,
                num_groups,
                buf,
            } => loop {
                if let Some(v) = buf.next() {
                    return Ok(v);
                }
                if *cur_group >= *num_groups {
                    return Err("rows are missing in column chunk_text".into());
                }
                match rxs[*cur_group % rxs.len()].recv() {
                    Ok(Ok((batch, done))) => {
                        if done {
                            *cur_group += 1;
                        }
                        if !batch.is_empty() {
                            *buf = batch.into_iter();
                        }
                    }
                    Ok(Err(e)) => return Err(e),
                    Err(_) => return Err("rows are missing in column chunk_text".into()),
                }
            },
        }
    }

    fn utf8(&self, v: ByteArray) -> Res<ByteArray> {
        match std::str::from_utf8(v.data()) {
            Ok(_) => Ok(v),
            Err(_) => Err("column chunk_text is not UTF-8".into()),
        }
    }
}

/// What to take from an export, and how many attachments had more text than that.
#[derive(Default)]
pub struct Intake {
    /// The most words of one attachment's text.
    pub words: Option<usize>,
    /// Whether Bcc participants are allowed.
    pub bcc: bool,
    pub cut: AtomicU64,
}

/// Reads a whole shard in message order and checks every rule of the contract.
/// When `prefetch_threads > 0` and `chunk.parquet` has multiple row groups, helper
/// threads decompress `chunk_text` row groups concurrently with metadata validation.
pub fn read_shard(
    spec: &ShardSpec,
    dir: &Path,
    sink: &mut dyn Sink,
    prefetch_threads: usize,
    limit: &Intake,
) -> Res<()> {
    let head = Table::open(&spec.head, dir)?;
    let people = Table::open(&spec.participant, dir)?;
    let files = Table::open(&spec.attachment, dir)?;
    let chunks = Table::open(&spec.chunk, dir)?;
    let num_groups = chunks.file.num_row_groups();
    let n_prefetch = if prefetch_threads > 0 && num_groups > 1 && spec.chunk.rows > 0 {
        prefetch_threads.min(num_groups)
    } else {
        0
    };
    let mut doc_no = head.int("doc_no")?;
    let mut msg_key = head.text("msg_key")?;
    let mut rev_col = head.text("rev")?;
    let mut source_seq = head.int("source_seq")?;
    let mut op_col = head.text("op")?;
    let mut payload = head.text("payload_hash")?;
    let mut scope_id = head.text("scope_id")?;
    let mut sent_us = head.int("sent_us")?;
    let mut subject_col = head.text("subject")?;
    let mut person_rows = head.int("visible_participant_rows")?;
    let mut file_rows = head.int("attachment_rows")?;
    let mut body_parts = head.int("body_parts")?;

    let mut person_ids = Ids::new(&people, "participant")?;
    let mut ordinal_no = people.int("ordinal_no")?;
    let mut role_name = people.text("role_name")?;
    let mut display_name = people.text("display_name")?;
    let mut address_type = people.text("address_type")?;
    let mut smtp_exact = people.text("smtp_exact")?;
    let mut domain_ascii = people.text("domain_ascii")?;

    let mut file_ids = Ids::new(&files, "attachment")?;
    let mut file_key = files.text("attachment_key")?;
    let mut basename = files.text("original_basename")?;
    let mut state_col = files.text("extraction_state")?;
    let mut text_parts = files.int("text_parts")?;

    let mut chunk_ids = Ids::new(&chunks, "chunk")?;
    let mut source_kind = chunks.text("source_kind")?;
    let mut chunk_file = chunks.text("attachment_key")?;
    let mut part_no = chunks.int("part_no")?;
    // Open a separate File handle per prefetch thread so each has an independent seek offset.
    let mut prefetch_cols = Vec::with_capacity(n_prefetch);
    for _ in 0..n_prefetch {
        prefetch_cols.push(Table::open(&spec.chunk, dir)?.text("chunk_text")?);
    }
    let direct_col = if n_prefetch == 0 {
        Some(Box::new(chunks.text("chunk_text")?))
    } else {
        None
    };

    std::thread::scope(|scope| {
        let mut chunk_text = if !prefetch_cols.is_empty() {
            let stride = prefetch_cols.len();
            let mut rxs = Vec::with_capacity(stride);
            for (t, mut col) in prefetch_cols.into_iter().enumerate() {
                let (tx, rx) = mpsc::sync_channel::<ChunkMsg>(2);
                rxs.push(rx);
                scope.spawn(move || {
                    let mut g = t;
                    while g < num_groups {
                        if !col.stream_group(g, &tx) {
                            return;
                        }
                        g += stride;
                    }
                });
            }
            ChunkText::Prefetched {
                rxs,
                cur_group: 0,
                num_groups,
                buf: Vec::new().into_iter(),
            }
        } else {
            ChunkText::Direct(direct_col.expect("direct column when not prefetching"))
        };

        let mut last: Option<(Option<i64>, ByteArray)> = None;
        for doc in 0..spec.head.rows as usize {
            if doc_no.get()? != doc as i64 {
                return Err("doc_no does not count up from 0".into());
            }
            let key = msg_key.string()?;
            let rev = rev_col.string()?;
            let seq = source_seq.get()?;
            let upsert = is_upsert(op_col.get()?.data())?;
            let hash = payload.string()?;
            let scope_v = scope_id.string()?;
            let sent = sent_us.maybe()?;
            let subject = subject_col.maybe_string()?;
            let (persons, attached) = (count(person_rows.get()?)?, count(file_rows.get()?)?);
            let parts = count(body_parts.get()?)?;
            if !upsert && (persons, attached, parts) != (0, 0, 0) {
                return Err("a DELETE row has child rows".into());
            }
            if let Some((t, k)) = &last {
                // Newest first, without a time last, then by key.
                let order = sent.cmp(t).then_with(|| k.data().cmp(key.data()));
                if order.is_ge() {
                    return Err("messages are out of order".into());
                }
            }
            last = Some((sent, key.clone()));
            sink.head_row(&key, &rev, seq, upsert);
            let wanted = sink.wants(doc);
            if wanted {
                sink.grow(size(&subject))?;
                sink.weigh(ROW)?;
            }

            let mut before = None;
            for _ in 0..persons {
                person_ids.check(doc, &key, &rev)?;
                let ordinal = ordinal_no.get()?;
                if before.is_some_and(|b| ordinal <= b) {
                    return Err("participants are out of order".into());
                }
                before = Some(ordinal);
                let role = match role_name.get()?.data() {
                    b"FROM" => 0,
                    b"TO" => 1,
                    b"CC" => 2,
                    b"BCC" if limit.bcc => BCC,
                    b"BCC" => return Err("a BCC row needs --include-bcc".into()),
                    _ => return Err("role_name is not FROM, TO, CC or BCC".into()),
                };
                let name = display_name.maybe_string()?;
                address_type.maybe_string()?;
                let (smtp, domain) = (smtp_exact.maybe_string()?, domain_ascii.maybe_string()?);
                let fine = match (&smtp, &domain) {
                    (None, None) => true,
                    (Some(s), Some(d)) => {
                        let d = d.data();
                        let tail = s
                            .data()
                            .iter()
                            .rposition(|&b| b == b'@')
                            .map(|at| &s.data()[at + 1..]);
                        tail == Some(d) && d.iter().all(|b| b.is_ascii() && !b.is_ascii_uppercase())
                    }
                    _ => false,
                };
                if !fine {
                    return Err("smtp_exact and domain_ascii do not agree".into());
                }
                if wanted {
                    sink.weigh(ROW + (size(&name) + size(&smtp)) / 4)?;
                    sink.batch().people.push(PersonIn { role, name, smtp });
                }
            }

            let read_chunks = |sink: &mut dyn Sink,
                               chunk_ids: &mut Ids,
                               source_kind: &mut Column<Text>,
                               chunk_file: &mut Column<Text>,
                               part_no: &mut Column<Int>,
                               chunk_text: &mut ChunkText,
                               file: Option<&ByteArray>,
                               parts: usize|
             -> Res<usize> {
                let mut words = file.and(limit.words).map(WordLimit::new);
                let (mut kept, mut cut) = (0, false);
                for part in 0..parts {
                    chunk_ids.check(doc, &key, &rev)?;
                    let kind: &[u8] = if file.is_some() {
                        b"ATTACHMENT"
                    } else {
                        b"BODY"
                    };
                    let owner = chunk_file.maybe()?;
                    let fine = source_kind.get()?.data() == kind
                        && owner.as_ref().map(ByteArray::data) == file.map(ByteArray::data)
                        && part_no.get()? == part as i64;
                    if !fine {
                        return Err("chunks do not match their source".into());
                    }
                    let mut text = chunk_text.get()?;
                    // Text after the cut is still checked, but takes no memory.
                    if !wanted || cut {
                        chunk_text.utf8(text)?;
                        continue;
                    }
                    if let Some(words) = &mut words {
                        text = chunk_text.utf8(text)?;
                        let whole = std::str::from_utf8(text.data())?;
                        if let Some(at) = words.cut(whole) {
                            cut = true;
                            limit.cut.fetch_add(1, Ordering::Relaxed);
                            text = text.slice(0, at);
                        }
                    }
                    sink.grow(text.len())?;
                    sink.batch().chunks.push(text);
                    kept += 1;
                }
                Ok(kept)
            };
            read_chunks(
                sink,
                &mut chunk_ids,
                &mut source_kind,
                &mut chunk_file,
                &mut part_no,
                &mut chunk_text,
                None,
                parts,
            )?;
            let mut before: Option<ByteArray> = None;
            for _ in 0..attached {
                file_ids.check(doc, &key, &rev)?;
                let file = file_key.string()?;
                if before.is_some_and(|b| b.data() >= file.data()) {
                    return Err("attachments are out of order".into());
                }
                let name = basename.maybe_string()?;
                let state = state_col.get()?;
                let state = STATES.iter().position(|s| s.as_bytes() == state.data());
                let state = state.ok_or("extraction_state is unknown")? as u8;
                let parts = count(text_parts.get()?)?;
                if (state == 0) != (parts > 0) {
                    return Err("text_parts does not agree with extraction_state".into());
                }
                let kept = read_chunks(
                    sink,
                    &mut chunk_ids,
                    &mut source_kind,
                    &mut chunk_file,
                    &mut part_no,
                    &mut chunk_text,
                    Some(&file),
                    parts,
                )?;
                if wanted {
                    sink.grow(size(&name))?;
                    sink.weigh(ROW + file.len() / 4)?;
                    sink.batch().files.push(FileIn {
                        key: file.clone(),
                        name,
                        state,
                        parts: kept,
                    });
                }
                before = Some(file);
            }
            if wanted {
                let doc = DocIn {
                    key,
                    rev,
                    seq,
                    upsert,
                    hash,
                    scope: scope_v,
                    sent,
                    subject,
                    people: persons,
                    files: attached,
                    parts,
                };
                sink.batch().docs.push(doc);
                sink.added()?;
            }
        }
        let rest = [&mut person_ids, &mut file_ids, &mut chunk_ids];
        for ids in rest {
            if ids.doc.next()?.is_some() {
                return Err(format!("{} rows belong to no message", ids.table).into());
            }
        }
        Ok(())
    })
}
