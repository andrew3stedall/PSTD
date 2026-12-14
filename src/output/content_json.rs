//! The flat records in email-content NDJSON have a fixed field order and
//! unconditional keys. Emit those keys as literals and let Serde handle
//! escaping whenever a string needs it.

use crate::error::PstdResult;

pub(super) trait Field {
    fn append(&self, out: &mut Vec<u8>) -> PstdResult<()>;
}

impl Field for String {
    fn append(&self, out: &mut Vec<u8>) -> PstdResult<()> {
        string(out, self)
    }
}

impl<T: Field> Field for Option<T> {
    fn append(&self, out: &mut Vec<u8>) -> PstdResult<()> {
        if let Some(value) = self {
            value.append(out)?;
        } else {
            out.extend_from_slice(b"null");
        }
        Ok(())
    }
}

impl Field for bool {
    fn append(&self, out: &mut Vec<u8>) -> PstdResult<()> {
        out.extend_from_slice(if *self { b"true" } else { b"false" });
        Ok(())
    }
}

impl Field for u64 {
    fn append(&self, out: &mut Vec<u8>) -> PstdResult<()> {
        Ok(serde_json::to_writer(out, self)?)
    }
}

fn needs_escape(bytes: &[u8]) -> bool {
    // Every JSON escape trigger is ASCII. Reduce a fixed-width chunk at
    // once so the compiler can vectorize long runs of ordinary UTF-8.
    let escape = |b: u8| (b < 0x20) | (b == b'"') | (b == b'\\');
    let (chunks, rest) = bytes.as_chunks::<32>();
    chunks
        .iter()
        .any(|chunk| chunk.iter().fold(false, |any, &b| any | escape(b)))
        || rest.iter().any(|&b| escape(b))
}

pub(super) fn string(out: &mut Vec<u8>, value: &str) -> PstdResult<()> {
    if needs_escape(value.as_bytes()) {
        serde_json::to_writer(out, value)?;
    } else {
        out.push(b'"');
        out.extend_from_slice(value.as_bytes());
        out.push(b'"');
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn matches_serde_across_chunk_boundaries_and_every_ascii_escape() {
        for n in [0, 1, 15, 16, 30, 31, 32, 33, 63, 64, 65, 255] {
            for byte in 0..=127 {
                let text = format!(
                    "{}{}é😀中文\u{2028}{}",
                    "a".repeat(n),
                    char::from(byte),
                    "b".repeat(n)
                );
                let mut out = Vec::new();
                super::string(&mut out, &text).unwrap();
                assert_eq!(out, serde_json::to_vec(&text).unwrap());
            }
        }
    }
}
