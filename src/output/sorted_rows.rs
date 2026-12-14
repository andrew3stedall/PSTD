//! Newline-delimited rows formatted in any order and written once in key order.

use std::io::{IoSlice, Write};
use std::sync::Mutex;

use crate::error::PstdResult;

/// Rows of one batch, stored back to back.
pub(crate) struct RowBatch<K> {
    bytes: Vec<u8>,
    /// Each row's key and the offset just past its last byte.
    rows: Vec<(K, usize)>,
}

impl<K> RowBatch<K> {
    pub fn new(rows: usize) -> Self {
        Self {
            bytes: Vec::new(),
            rows: Vec::with_capacity(rows),
        }
    }

    /// Append one row. `format` must only append to the buffer.
    pub fn push(
        &mut self,
        key: K,
        format: impl FnOnce(&mut Vec<u8>) -> PstdResult<()>,
    ) -> PstdResult<()> {
        format(&mut self.bytes)?;
        self.bytes.push(b'\n');
        self.rows.push((key, self.bytes.len()));
        Ok(())
    }
}

/// Collects batches from several threads.
pub(crate) struct SortedRows<K>(Mutex<Vec<RowBatch<K>>>);

impl<K> Default for SortedRows<K> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Ord> SortedRows<K> {
    pub fn add(&self, mut batch: RowBatch<K>) {
        // Batches stay in memory until the end, so return their spare capacity.
        batch.bytes.shrink_to_fit();
        self.0.lock().expect("row collector poisoned").push(batch);
    }

    /// Rows in key order.
    pub fn sorted<'a>(batches: &'a [RowBatch<K>]) -> Vec<(&'a K, &'a [u8])> {
        let mut rows = Vec::with_capacity(batches.iter().map(|batch| batch.rows.len()).sum());
        for batch in batches {
            let mut start = 0;
            for (key, end) in &batch.rows {
                rows.push((key, &batch.bytes[start..*end]));
                start = *end;
            }
        }
        rows.sort_by_key(|(key, _)| *key);
        rows
    }

    pub fn into_batches(self) -> Vec<RowBatch<K>> {
        self.0.into_inner().expect("row collector poisoned")
    }
}

/// Write all slices without first copying them into one buffer.
pub(crate) fn write_slices<'a>(
    mut out: impl Write,
    slices: impl Iterator<Item = &'a [u8]>,
) -> PstdResult<()> {
    // The limit for one call on Linux. Other systems may take fewer per call.
    const GROUP: usize = 1024;
    let mut slices = slices.map(IoSlice::new).peekable();
    let mut group = Vec::with_capacity(GROUP);
    while slices.peek().is_some() {
        group.clear();
        group.extend(slices.by_ref().take(GROUP));
        let mut rest = &mut group[..];
        // Skip empty slices so that a zero-length write always means failure.
        IoSlice::advance_slices(&mut rest, 0);
        while !rest.is_empty() {
            match out.write_vectored(rest) {
                Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into()),
                Ok(written) => IoSlice::advance_slices(&mut rest, written),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accepts a few bytes per call, across slice boundaries.
    struct Trickle(Vec<u8>);

    impl Write for Trickle {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let taken = bytes.len().min(3);
            self.0.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn write_vectored(&mut self, slices: &[IoSlice<'_>]) -> std::io::Result<usize> {
            let joined = slices.iter().flat_map(|s| s.iter()).take(7);
            let before = self.0.len();
            self.0.extend(joined);
            Ok(self.0.len() - before)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn batches_are_written_in_key_order_across_partial_writes() {
        let rows = SortedRows::default();
        for keys in [[5, 1, 900], [4, 0, 2]] {
            let mut batch = RowBatch::new(keys.len());
            for key in keys {
                batch
                    .push(key, |out| {
                        out.extend_from_slice(key.to_string().repeat(4).as_bytes());
                        Ok(())
                    })
                    .unwrap();
            }
            rows.add(batch);
        }
        let batches = rows.into_batches();
        let sorted = SortedRows::sorted(&batches);
        let mut out = Trickle(Vec::new());
        write_slices(&mut out, sorted.iter().map(|(_, row)| *row)).unwrap();
        assert_eq!(out.0, b"0000\n1111\n2222\n4444\n5555\n900900900900\n");
    }

    #[test]
    fn empty_slices_and_full_devices_are_handled() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Ok(0)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        write_slices(Full, [b"".as_slice(), b""].into_iter()).unwrap();
        write_slices(Full, std::iter::empty()).unwrap();
        assert!(write_slices(Full, [b"a".as_slice()].into_iter()).is_err());
        let many = vec![b"ab".as_slice(); 3000];
        let mut out = Vec::new();
        write_slices(&mut out, many.into_iter()).unwrap();
        assert_eq!(out.len(), 6000);
    }
}
