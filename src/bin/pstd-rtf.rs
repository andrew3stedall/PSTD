use std::env;
use std::fs;
use std::path::PathBuf;

use pstd::engine::metadata::extract_metadata;
use pstd::pst::messages::BodyPayload;
use pstd::pst::rtf::decompress_rtf;

fn main() {
    if let Err(error) = run() {
        eprintln!("pstd-rtf: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let input = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| "usage: pstd-rtf <input.pst> <output-dir>".to_string())?;
    let output = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| "usage: pstd-rtf <input.pst> <output-dir>".to_string())?;
    if args.next().is_some() {
        return Err("usage: pstd-rtf <input.pst> <output-dir>".to_string());
    }

    fs::create_dir_all(&output).map_err(|error| error.to_string())?;
    let input_display = input.display().to_string();
    let run_id = pstd::output::ids::run_id(&input_display);
    let pst_id = pstd::output::ids::pst_id(&input_display);
    let metadata = extract_metadata(&input_display, &run_id, &pst_id)
        .map_err(|error| format!("metadata extraction failed: {error}"))?;

    let mut emitted = 0usize;
    let mut diagnostics = Vec::new();
    for payload in metadata
        .body_payloads
        .iter()
        .filter(|payload| payload.record.body_type == "rtf")
    {
        let Some(rtf) = validated_rtf(payload) else {
            diagnostics.push(payload_diagnostic(payload));
            continue;
        };
        let path = output.join(format!(
            "{}.rtf",
            safe_filename(&payload.record.message_key)
        ));
        fs::write(path, rtf).map_err(|error| error.to_string())?;
        emitted += 1;
    }

    if !diagnostics.is_empty() {
        fs::write(
            output.join("rtf-payload-diagnostic.txt"),
            diagnostics.join("\n"),
        )
        .map_err(|error| error.to_string())?;
    }

    println!("rtf_files_emitted={emitted}");
    if emitted == 0 {
        return Err("no validated RTF body could be emitted".to_string());
    }
    Ok(())
}

fn payload_diagnostic(payload: &BodyPayload) -> String {
    let prefix_len = payload.bytes.len().min(64);
    let prefix = pstd::hexenc::encode(&payload.bytes[..prefix_len]);
    let header = if payload.bytes.len() >= 16 {
        format!(
            "compressed_size={:?};raw_size={:?};magic={:?};crc={:?}",
            read_u32(&payload.bytes, 0),
            read_u32(&payload.bytes, 4),
            read_u32(&payload.bytes, 8).map(|value| format!("0x{value:08x}")),
            read_u32(&payload.bytes, 12).map(|value| format!("0x{value:08x}")),
        )
    } else {
        "compressed_header=unavailable".to_string()
    };
    format!(
        "message_key={};size_bytes={};sha256={};prefix_hex={};{}",
        payload.record.message_key,
        payload.bytes.len(),
        payload.record.sha256,
        prefix,
        header,
    )
}

fn validated_rtf(payload: &BodyPayload) -> Option<Vec<u8>> {
    if payload.bytes.starts_with(b"{\\rtf") {
        return Some(payload.bytes.clone());
    }
    let decoded = decompress_rtf(&payload.bytes)?;
    decoded.starts_with(b"{\\rtf").then_some(decoded)
}

fn read_u32(input: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        input.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn safe_filename(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pstd::pst::messages::body_payload;

    const MELA_MAGIC: u32 = 0x414c_454d;

    fn wrap_uncompressed(raw: &[u8]) -> Vec<u8> {
        let framed_size = raw.len() + 12;
        let mut value = Vec::new();
        value.extend_from_slice(&(framed_size as u32).to_le_bytes());
        value.extend_from_slice(&(framed_size as u32).to_le_bytes());
        value.extend_from_slice(&MELA_MAGIC.to_le_bytes());
        value.extend_from_slice(&0u32.to_le_bytes());
        value.extend_from_slice(raw);
        value
    }

    #[test]
    fn validates_direct_and_uncompressed_rtf_payloads() {
        let raw = b"{\\rtf1\\ansi Hello}";
        let direct = body_payload("message", "rtf", raw.to_vec(), None);
        assert_eq!(validated_rtf(&direct).as_deref(), Some(raw.as_slice()));

        let compressed = wrap_uncompressed(raw);
        assert_eq!(decompress_rtf(&compressed).as_deref(), Some(raw.as_slice()));
        let wrapped = body_payload("message", "rtf", compressed, None);
        assert_eq!(validated_rtf(&wrapped).as_deref(), Some(raw.as_slice()));
    }

    #[test]
    fn rejects_invalid_crc_size_magic_and_non_rtf_output() {
        let raw = b"{\\rtf1 Hello}";
        let mut invalid_mela_crc = wrap_uncompressed(raw);
        invalid_mela_crc[12] = 1;
        assert!(decompress_rtf(&invalid_mela_crc).is_none());

        let mut bad_size = wrap_uncompressed(raw);
        bad_size[4] ^= 1;
        assert!(decompress_rtf(&bad_size).is_none());

        let mut bad_magic = wrap_uncompressed(raw);
        bad_magic[8] ^= 1;
        assert!(decompress_rtf(&bad_magic).is_none());

        let direct_plain = body_payload("message", "rtf", b"plain".to_vec(), None);
        assert!(validated_rtf(&direct_plain).is_none());

        let wrapped_plain = body_payload("message", "rtf", wrap_uncompressed(b"plain"), None);
        assert!(validated_rtf(&wrapped_plain).is_none());
    }

    #[test]
    fn reports_invalid_payload_boundary_without_exposing_full_content() {
        let payload = body_payload("message", "rtf", vec![1, 2, 3, 4], None);
        let diagnostic = payload_diagnostic(&payload);
        assert!(diagnostic.contains("message_key=message"));
        assert!(diagnostic.contains("size_bytes=4"));
        assert!(diagnostic.contains("prefix_hex=01020304"));
        assert!(diagnostic.contains("compressed_header=unavailable"));
    }
}
