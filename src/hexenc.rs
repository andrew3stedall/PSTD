//! Lowercase hexadecimal encoding.

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

// Two ASCII characters at a time, including the leading zero.
static PAIRS: [[u8; 2]; 256] = {
    let mut pairs = [[0; 2]; 256];
    let mut i = 0;
    while i < pairs.len() {
        pairs[i] = [HEX_DIGITS[i >> 4], HEX_DIGITS[i & 15]];
        i += 1;
    }
    pairs
};

/// Encodes `bytes` as lowercase hexadecimal, two digits per byte.
pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut out = vec![0; bytes.len() * 2];
    encode_into(&mut out, bytes);
    String::from_utf8(out).expect("hex digits are ASCII")
}

pub(crate) fn prefixed_id(prefix: &str, digest: &[u8]) -> String {
    let start = prefix.len() + 1;
    let mut out = vec![0; start + 16];
    out[..prefix.len()].copy_from_slice(prefix.as_bytes());
    out[prefix.len()] = b'_';
    encode_into(&mut out[start..], &digest[..8]);
    String::from_utf8(out).expect("valid prefix and ASCII hex digits")
}

fn encode_into(out: &mut [u8], bytes: &[u8]) {
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
        *pair = PAIRS[usize::from(byte)];
    }
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encodes_every_byte_value_as_two_lowercase_digits() {
        assert_eq!(encode([]), "");
        assert_eq!(encode([0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        let all: Vec<u8> = (0..=255).collect();
        let expected: String = all.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(encode(&all), expected);
    }
}
