//! Packs all emails of an export into one TAR file, in message order.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};

use crate::error::{PstdError, PstdResult};
use crate::output::sorted_rows::write_slices;

const TAR_BLOCK: usize = 512;

/// Bytes that may wait for an earlier batch before workers pause.
const MAX_WAITING_BYTES: usize = 64 * 1024 * 1024;

/// Where one email's bytes are within the archive.
#[derive(Debug, serde::Serialize)]
struct IndexRow {
    message_key: String,
    offset: u64,
    size: u64,
}

/// Archive members rendered by one worker. Offsets are relative until it is written.
#[derive(Default)]
pub(super) struct EmlBatch {
    bytes: Vec<u8>,
    rows: Vec<IndexRow>,
}

impl EmlBatch {
    pub fn push(&mut self, message_key: &str, path: &str, eml: &[u8]) -> PstdResult<()> {
        let mut header = tar::Header::new_gnu();
        header.set_path(path)?;
        header.set_size(eml.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        self.bytes.extend_from_slice(header.as_bytes());
        self.rows.push(IndexRow {
            message_key: message_key.to_string(),
            offset: self.bytes.len() as u64,
            size: eml.len() as u64,
        });
        self.bytes.extend_from_slice(eml);
        self.bytes
            .resize(self.bytes.len().next_multiple_of(TAR_BLOCK), 0);
        Ok(())
    }
}

struct State {
    file: File,
    written: u64,
    rows: Vec<IndexRow>,
    /// The batch to write next. Later batches wait, so the archive does not depend on
    /// which worker finishes first.
    next: usize,
    waiting: BTreeMap<usize, EmlBatch>,
    waiting_bytes: usize,
    stopped: bool,
}

impl State {
    fn write_ready(&mut self) -> PstdResult<()> {
        while let Some(batch) = self.waiting.remove(&self.next) {
            self.file.write_all(&batch.bytes)?;
            self.rows.extend(batch.rows.into_iter().map(|row| IndexRow {
                offset: self.written + row.offset,
                ..row
            }));
            self.written += batch.bytes.len() as u64;
            self.waiting_bytes -= batch.bytes.len();
            self.next += 1;
        }
        Ok(())
    }
}

pub(super) struct EmlArchive {
    state: Mutex<State>,
    changed: Condvar,
}

impl EmlArchive {
    pub fn create(root: &Path) -> PstdResult<Self> {
        Ok(Self {
            state: Mutex::new(State {
                file: File::create_new(root.join("eml.tar"))?,
                written: 0,
                rows: Vec::new(),
                next: 0,
                waiting: BTreeMap::new(),
                waiting_bytes: 0,
                stopped: false,
            }),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Add the batch numbered `batch`. Every number must be added once, starting at 0,
    /// even without emails. Returns early when another worker has stopped the export,
    /// because that worker reports why.
    pub fn add(&self, batch: usize, emails: EmlBatch) -> PstdResult<()> {
        let size = emails.bytes.len();
        let mut state = self.lock();
        // The worker holding the next batch never waits, so the others always continue.
        while !state.stopped
            && batch != state.next
            && state.waiting_bytes + size > MAX_WAITING_BYTES
        {
            state = match self.changed.wait(state) {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        if state.stopped {
            return Ok(());
        }
        state.waiting_bytes += size;
        state.waiting.insert(batch, emails);
        if batch == state.next {
            state.write_ready()?;
            drop(state);
            self.changed.notify_all();
        }
        Ok(())
    }

    /// A batch will never arrive, so release the workers waiting for it.
    pub fn stop(&self) {
        self.lock().stopped = true;
        self.changed.notify_all();
    }

    /// End the archive and write the position of every email, ordered by message.
    pub fn finish(self, root: &Path) -> PstdResult<()> {
        let mut state = match self.state.into_inner() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.stopped || !state.waiting.is_empty() {
            return Err(PstdError::OutputWrite("email archive is incomplete".into()));
        }
        // A TAR file ends with two empty blocks.
        state.file.write_all(&[0; 2 * TAR_BLOCK])?;
        state
            .rows
            .sort_unstable_by(|a, b| a.message_key.cmp(&b.message_key));
        let mut index = Vec::with_capacity(state.rows.len() * 80);
        for row in &state.rows {
            serde_json::to_writer(&mut index, row)?;
            index.push(b'\n');
        }
        write_slices(
            File::create_new(root.join("eml_index.ndjson"))?,
            [index.as_slice()].into_iter(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn batch(id: usize, size: usize) -> EmlBatch {
        let mut batch = EmlBatch::default();
        let key = format!("msg_{id}");
        batch
            .push(
                &key,
                &format!("eml/{key}.eml"),
                &vec![b'a' + id as u8; size],
            )
            .unwrap();
        batch
    }

    #[test]
    fn batches_are_written_in_number_order_with_exact_positions() {
        let sizes = [0, 1, 511, 512, 513, 3000];
        let mut archives = Vec::new();
        for order in [[0, 1, 2, 3, 4, 5, 6], [6, 3, 5, 0, 2, 4, 1]] {
            let tmp = tempfile::tempdir().unwrap();
            let archive = EmlArchive::create(tmp.path()).unwrap();
            for id in order {
                let emails = match sizes.get(id) {
                    Some(size) => batch(id, *size),
                    None => EmlBatch::default(),
                };
                archive.add(id, emails).unwrap();
            }
            archive.finish(tmp.path()).unwrap();
            let bytes = std::fs::read(tmp.path().join("eml.tar")).unwrap();
            let index = std::fs::read_to_string(tmp.path().join("eml_index.ndjson")).unwrap();
            for (id, line) in index.lines().enumerate() {
                let row: serde_json::Value = serde_json::from_str(line).unwrap();
                let at = row["offset"].as_u64().unwrap() as usize;
                assert_eq!(row["size"], sizes[id]);
                assert_eq!(bytes[at..at + sizes[id]], vec![b'a' + id as u8; sizes[id]]);
            }
            let mut tar = tar::Archive::new(bytes.as_slice());
            assert_eq!(tar.entries().unwrap().map(Result::unwrap).count(), 6);
            archives.push((bytes, index));
        }
        assert_eq!(archives[0], archives[1]);
    }

    #[test]
    fn large_batches_wait_for_the_next_one_or_a_stop() {
        for stop in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let archive = EmlArchive::create(tmp.path()).unwrap();
            thread::scope(|scope| {
                for id in 1..4 {
                    let archive = &archive;
                    scope.spawn(move || archive.add(id, batch(id, MAX_WAITING_BYTES / 2)));
                }
                if stop {
                    archive.stop();
                } else {
                    archive.add(0, batch(0, 1)).unwrap();
                }
            });
            assert_eq!(archive.finish(tmp.path()).is_err(), stop);
        }
    }

    #[test]
    fn a_missing_batch_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = EmlArchive::create(tmp.path()).unwrap();
        archive.add(1, batch(1, 1)).unwrap();
        assert!(archive.finish(tmp.path()).is_err());
    }
}
