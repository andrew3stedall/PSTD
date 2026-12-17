//! Writes export tables for tests and benchmarks. Shares no code with the builder.
use parquet::{
    basic::Compression,
    data_type::{ByteArray, ByteArrayType, Int64Type},
    file::{properties::WriterProperties, writer::SerializedFileWriter},
    schema::parser::parse_message_type,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufWriter, Read},
    path::Path,
    sync::Arc,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Column name and whether it holds text. Other columns are integers.
pub type Columns = [(&'static str, bool)];
pub const HEAD: &Columns = &[
    ("doc_no", false),
    ("msg_key", true),
    ("rev", true),
    ("source_seq", false),
    ("op", true),
    ("payload_hash", true),
    ("scope_id", true),
    ("sent_us", false),
    ("subject", true),
    ("visible_participant_rows", false),
    ("attachment_rows", false),
    ("body_parts", false),
];
pub const PARTICIPANT: &Columns = &[
    ("doc_no", false),
    ("msg_key", true),
    ("rev", true),
    ("ordinal_no", false),
    ("role_name", true),
    ("display_name", true),
    ("address_type", true),
    ("smtp_exact", true),
    ("domain_ascii", true),
];
pub const ATTACHMENT: &Columns = &[
    ("doc_no", false),
    ("msg_key", true),
    ("rev", true),
    ("attachment_key", true),
    ("original_basename", true),
    ("extraction_state", true),
    ("text_parts", false),
];
pub const CHUNK: &Columns = &[
    ("doc_no", false),
    ("msg_key", true),
    ("rev", true),
    ("source_kind", true),
    ("attachment_key", true),
    ("part_no", false),
    ("chunk_text", true),
];
pub const TABLES: [(&str, &Columns); 4] = [
    ("head", HEAD),
    ("participant", PARTICIPANT),
    ("attachment", ATTACHMENT),
    ("chunk", CHUNK),
];

#[derive(Clone)]
pub enum Cell {
    Null,
    Int(i64),
    Text(String),
}
impl From<&str> for Cell {
    fn from(s: &str) -> Self {
        Cell::Text(s.into())
    }
}
impl From<String> for Cell {
    fn from(s: String) -> Self {
        Cell::Text(s)
    }
}
impl From<i64> for Cell {
    fn from(n: i64) -> Self {
        Cell::Int(n)
    }
}

pub struct Table {
    columns: Vec<(&'static str, bool)>,
    writer: SerializedFileWriter<BufWriter<File>>,
    rows: Vec<Vec<Cell>>,
    bytes: usize,
    total: usize,
}
impl Table {
    pub fn create(path: &Path, columns: &Columns) -> Result<Self> {
        let fields: String = columns
            .iter()
            .map(|(name, text)| match text {
                true => format!("optional binary {name} (UTF8);"),
                false => format!("optional int64 {name};"),
            })
            .collect();
        let schema = Arc::new(parse_message_type(&format!("message export {{{fields}}}"))?);
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let file = BufWriter::new(File::create(path)?);
        Ok(Self {
            columns: columns.to_vec(),
            writer: SerializedFileWriter::new(file, schema, Arc::new(props))?,
            rows: vec![],
            bytes: 0,
            total: 0,
        })
    }
    pub fn push(&mut self, row: Vec<Cell>) -> Result<()> {
        assert_eq!(row.len(), self.columns.len());
        self.bytes += row
            .iter()
            .map(|c| if let Cell::Text(s) = c { s.len() } else { 8 })
            .sum::<usize>();
        self.rows.push(row);
        self.total += 1;
        // Row groups of 32 MiB raw, close to what a Snowflake unload gives.
        if self.bytes > 32 << 20 {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let mut group = self.writer.next_row_group()?;
        for (i, (_, text)) in self.columns.iter().enumerate() {
            let mut column = group.next_column()?.expect("column");
            let cells = self.rows.iter().map(|r| &r[i]);
            let def: Vec<i16> = cells
                .clone()
                .map(|c| !matches!(c, Cell::Null) as i16)
                .collect();
            if *text {
                let v: Vec<ByteArray> = cells
                    .filter_map(|c| match c {
                        Cell::Text(s) => Some(ByteArray::from(s.as_str())),
                        Cell::Null => None,
                        Cell::Int(_) => panic!("integer in text column"),
                    })
                    .collect();
                column
                    .typed::<ByteArrayType>()
                    .write_batch(&v, Some(&def), None)?;
            } else {
                let v: Vec<i64> = cells
                    .filter_map(|c| match c {
                        Cell::Int(n) => Some(*n),
                        Cell::Null => None,
                        Cell::Text(_) => panic!("text in integer column"),
                    })
                    .collect();
                column
                    .typed::<Int64Type>()
                    .write_batch(&v, Some(&def), None)?;
            }
            column.close()?;
        }
        group.close()?;
        self.rows.clear();
        self.bytes = 0;
        Ok(())
    }
    pub fn close(mut self) -> Result<usize> {
        self.flush()?;
        self.writer.close()?;
        Ok(self.total)
    }
}

pub fn file_entry(root: &Path, path: &str, rows: usize) -> Result<serde_json::Value> {
    let mut file = File::open(root.join(path))?;
    let (mut hash, mut bytes) = (Sha256::new(), 0);
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        bytes += n;
    }
    let sha: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(serde_json::json!({"path":path,"rows":rows,"bytes":bytes,"sha256":sha}))
}
