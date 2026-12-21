//! Outlook-style body representations with provenance (#607).
//!
//! Outlook exposes a plain-text, HTML and RTF body for a message even when the
//! PST stores only some of them. For each message and each representation this
//! module says whether the PST stores it (`source`), whether PSTD can derive it
//! from a stored body by a named transformation (`derived`), or neither
//! (`unavailable`). Derived bodies are separate records and payloads: they never
//! replace a source body, and RFC 822 output keeps using source bodies only.
//!
//! Transformations are deterministic and lossy by nature:
//!
//! - `html_to_text_v1`: text from HTML;
//! - `rtf_to_text_v1`: text from RTF that does not encapsulate HTML;
//! - `rtf_fromhtml_to_html_v1`: the HTML an RTF body encapsulates (`\fromhtml1`);
//! - `rtf_fromhtml_to_text_v1`: text from that encapsulated HTML.
//!
//! Nothing is derived from bytes that do not decode under a supported rule:
//! HTML without a known charset that is not UTF-8, RTF that fails validation
//! or uses a code page PSTD cannot decode, or encrypted bodies.

use std::collections::BTreeMap;

use encoding_rs::Encoding;

use crate::output::ids;
use crate::pst::messages::BodyPayload;
use crate::pst::rtf;

/// The largest derived body PSTD writes, in bytes.
const MAX_DERIVED_BYTES: usize = 16 * 1024 * 1024;

pub const SOURCE_BODY_PRESENT: &str = "SOURCE_BODY_PRESENT";
pub const DERIVED_REPRESENTATION_AVAILABLE: &str = "DERIVED_REPRESENTATION_AVAILABLE";
pub const SOURCE_BODY_MISS: &str = "SOURCE_BODY_MISS";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BodyRepresentationRecord {
    pub message_key: String,
    /// `text`, `html` or `rtf`.
    pub representation: String,
    /// `source`, `derived` or `unavailable`.
    pub origin: String,
    /// `SOURCE_BODY_PRESENT`, `DERIVED_REPRESENTATION_AVAILABLE` or
    /// `SOURCE_BODY_MISS`.
    pub coverage: String,
    /// The source body's key, or the derived body's own key.
    pub body_key: Option<String>,
    /// For a derived body: the source body it was computed from.
    pub source_body_key: Option<String>,
    pub source_sha256: Option<String>,
    pub transformation: Option<String>,
    pub archive_path: Option<String>,
    pub encoding: Option<String>,
    pub size_bytes: u64,
    pub sha256: Option<String>,
    /// `source_extracted`, `derived_lossy`, or `not_derived; reason=…`.
    pub status: String,
}

/// A derived body payload, written at its record's `archive_path`.
pub struct DerivedPayload {
    pub archive_path: String,
    pub bytes: Vec<u8>,
}

const REPRESENTATIONS: [&str; 3] = ["text", "html", "rtf"];

/// Representation records for every message, in message then representation
/// order. Each derived payload goes to `write` as it is computed, so a run
/// never holds them all.
pub fn body_representations<'k, E>(
    message_keys: impl IntoIterator<Item = &'k str>,
    payloads: &[BodyPayload],
    mut write: impl FnMut(DerivedPayload) -> Result<(), E>,
) -> Result<Vec<BodyRepresentationRecord>, E> {
    // The first extracted, non-empty source body of each type, per message.
    let mut sources: BTreeMap<(&str, &str), &BodyPayload> = BTreeMap::new();
    let mut encrypted: BTreeMap<&str, bool> = BTreeMap::new();
    for payload in payloads {
        let record = &payload.record;
        if record.body_type.starts_with("encrypted") {
            encrypted.insert(record.message_key.as_str(), true);
        }
        if record.status == "extracted" && !payload.bytes.is_empty() {
            sources
                .entry((record.message_key.as_str(), record.body_type.as_str()))
                .or_insert(payload);
        }
    }
    let mut records = Vec::new();
    for key in message_keys {
        let source = |kind: &str| sources.get(&(key, kind)).copied();
        let is_encrypted = encrypted.contains_key(key);
        for representation in REPRESENTATIONS {
            if let Some(payload) = source(representation) {
                records.push(source_record(key, representation, payload));
                continue;
            }
            let derived = derive(representation, source("html"), source("rtf"));
            match derived {
                Ok((input, transformation, bytes)) => {
                    let extension = if representation == "html" {
                        "html"
                    } else {
                        "txt"
                    };
                    let archive_path = format!("bodies/derived/{key}.{transformation}.{extension}");
                    let sha256 = crate::sha256::hex(&bytes);
                    records.push(BodyRepresentationRecord {
                        message_key: key.to_string(),
                        representation: representation.to_string(),
                        origin: "derived".to_string(),
                        coverage: DERIVED_REPRESENTATION_AVAILABLE.to_string(),
                        body_key: Some(ids::stable_id(
                            "derived_body",
                            &[key, representation, transformation],
                        )),
                        source_body_key: Some(input.record.body_key.clone()),
                        source_sha256: Some(input.record.sha256.clone()),
                        transformation: Some(transformation.to_string()),
                        archive_path: Some(archive_path.clone()),
                        encoding: Some("utf-8".to_string()),
                        size_bytes: bytes.len() as u64,
                        sha256: Some(sha256),
                        status: "derived_lossy".to_string(),
                    });
                    write(DerivedPayload {
                        archive_path,
                        bytes,
                    })?;
                }
                Err(reason) => {
                    let reason = if is_encrypted && reason == "no_source_body" {
                        "encrypted_source"
                    } else {
                        reason
                    };
                    records.push(BodyRepresentationRecord {
                        message_key: key.to_string(),
                        representation: representation.to_string(),
                        origin: "unavailable".to_string(),
                        coverage: SOURCE_BODY_MISS.to_string(),
                        body_key: None,
                        source_body_key: None,
                        source_sha256: None,
                        transformation: None,
                        archive_path: None,
                        encoding: None,
                        size_bytes: 0,
                        sha256: None,
                        status: format!("not_derived; reason={reason}"),
                    });
                }
            }
        }
    }
    Ok(records)
}

fn source_record(
    key: &str,
    representation: &str,
    payload: &BodyPayload,
) -> BodyRepresentationRecord {
    let record = &payload.record;
    BodyRepresentationRecord {
        message_key: key.to_string(),
        representation: representation.to_string(),
        origin: "source".to_string(),
        coverage: SOURCE_BODY_PRESENT.to_string(),
        body_key: Some(record.body_key.clone()),
        source_body_key: None,
        source_sha256: None,
        transformation: None,
        archive_path: Some(record.archive_path.clone()),
        encoding: record.encoding.clone(),
        size_bytes: record.size_bytes,
        sha256: Some(record.sha256.clone()),
        status: "source_extracted".to_string(),
    }
}

type Derivation<'a> = Result<(&'a BodyPayload, &'static str, Vec<u8>), &'static str>;

/// A missing representation from the stored HTML or RTF body.
fn derive<'a>(
    representation: &str,
    html: Option<&'a BodyPayload>,
    rtf: Option<&'a BodyPayload>,
) -> Derivation<'a> {
    let bounded = |text: String| -> Result<Vec<u8>, &'static str> {
        let bytes = text.into_bytes();
        if bytes.is_empty() {
            Err("derived_body_empty")
        } else if bytes.len() > MAX_DERIVED_BYTES {
            Err("derived_body_too_large")
        } else {
            Ok(bytes)
        }
    };
    match representation {
        "text" => {
            if let Some(html) = html {
                let text = html_to_text(&decode_html(&html.bytes)?);
                return Ok((html, "html_to_text_v1", bounded(text)?));
            }
            let rtf = rtf.ok_or("no_source_body")?;
            let validation = rtf::validate(&rtf.bytes);
            let decoded = validation.decoded.ok_or("rtf_invalid")?;
            match validation.recovered_html {
                Some(html) => Ok((
                    rtf,
                    "rtf_fromhtml_to_text_v1",
                    bounded(html_to_text(&html))?,
                )),
                None => Ok((rtf, "rtf_to_text_v1", bounded(rtf_to_text(&decoded)?)?)),
            }
        }
        "html" => {
            let rtf = rtf.ok_or("no_source_body")?;
            let validation = rtf::validate(&rtf.bytes);
            if validation.decoded.is_none() {
                return Err("rtf_invalid");
            }
            let html = validation
                .recovered_html
                .ok_or("rtf_not_html_encapsulated")?;
            Ok((rtf, "rtf_fromhtml_to_html_v1", bounded(html)?))
        }
        _ => Err("rtf_derivation_unsupported"),
    }
}

/// HTML bytes as text: by a BOM, else by a declared `charset=`, else as
/// UTF-8 when the bytes are valid UTF-8. Anything else is not guessed.
fn decode_html(bytes: &[u8]) -> Result<String, &'static str> {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        let (text, malformed) = encoding.decode_without_bom_handling(&bytes[bom..]);
        return if malformed {
            Err("html_undecodable")
        } else {
            Ok(text.into_owned())
        };
    }
    let head = &bytes[..bytes.len().min(4096)];
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    if let Some(label) = head.split("charset=").nth(1).map(|rest| {
        rest.trim_start_matches(['"', '\''])
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .next()
            .unwrap_or_default()
            .to_string()
    }) {
        let mut encoding =
            Encoding::for_label(label.as_bytes()).ok_or("html_charset_unsupported")?;
        // A label readable as ASCII cannot be in UTF-16 HTML; the HTML
        // standard reads such a document as UTF-8.
        if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
            encoding = encoding_rs::UTF_8;
        }
        let (text, malformed) = encoding.decode_without_bom_handling(bytes);
        return if malformed {
            Err("html_undecodable")
        } else {
            Ok(text.into_owned())
        };
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "html_charset_unknown")
}

const BLOCK_TAGS: [&str; 17] = [
    "p",
    "div",
    "br",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "table",
    "ul",
    "ol",
    "blockquote",
    "hr",
    "pre",
];
const SKIPPED_TAGS: [&str; 5] = ["script", "style", "head", "title", "xml"];

/// Text from HTML: tags removed, `script`, `style`, `head`, `title` and
/// `xml` content dropped, block elements as line breaks, entities decoded,
/// runs of white space collapsed, and lines joined with CRLF.
pub fn html_to_text(html: &str) -> String {
    let mut output = String::with_capacity(html.len() / 2);
    let mut skipping: Option<String> = None;
    let mut rest = html;
    let mut pending_space = false;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        if starts_tag(rest) {
            // An unterminated tag runs to the end of the input.
            let end = tag_end(rest);
            let tag = &rest[1..end];
            rest = rest.get(end + 1..).unwrap_or("");
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
                .collect::<String>()
                .to_ascii_lowercase();
            if let Some(skipped) = &skipping {
                // `</head>` is optional: `<body>` ends the head too.
                if (closing && name == *skipped) || (skipped == "head" && name == "body") {
                    skipping = None;
                }
                continue;
            }
            if !closing && SKIPPED_TAGS.contains(&name.as_str()) && !tag.ends_with('/') {
                skipping = Some(name);
                continue;
            }
            if BLOCK_TAGS.contains(&name.as_str()) {
                output.push('\n');
                pending_space = false;
            } else if matches!(name.as_str(), "td" | "th") && !closing {
                pending_space = true;
            }
            continue;
        }
        // Text runs to the next `<`, which is text itself unless a tag follows.
        let end = rest
            .char_indices()
            .skip(1)
            .find(|(_, character)| *character == '<')
            .map_or(rest.len(), |(at, _)| at);
        let (text, after) = rest.split_at(end);
        rest = after;
        if skipping.is_some() {
            continue;
        }
        for character in decode_entities(text).chars() {
            if character.is_whitespace() && character != '\u{a0}' {
                pending_space = true;
                continue;
            }
            if pending_space && !output.is_empty() && !output.ends_with('\n') {
                output.push(' ');
            }
            pending_space = false;
            output.push(if character == '\u{a0}' {
                ' '
            } else {
                character
            });
        }
    }
    normalize_lines(&output)
}

/// Whether `<` here opens a tag, a closing tag, or a declaration.
fn starts_tag(rest: &str) -> bool {
    rest.starts_with('<')
        && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'))
}

/// Where the tag at the start of `rest` ends: at the first `>` outside a
/// quoted attribute value, or at the end of the input.
fn tag_end(rest: &str) -> usize {
    let mut quote = None;
    let mut previous = b' ';
    for (index, byte) in rest.bytes().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'>' => return index,
            // A quote opens a value only after `=`.
            None if matches!(byte, b'"' | b'\'') && previous == b'=' => quote = Some(byte),
            None => {}
        }
        if !byte.is_ascii_whitespace() {
            previous = byte;
        }
    }
    rest.len()
}

fn decode_entities(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.bytes().take(12).position(|byte| byte == b';') else {
            output.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(character) => {
                output.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                output.push('&');
                rest = &rest[1..];
            }
        }
    }
    output.push_str(rest);
    output
}

/// Trim each line, keep at most one blank line between paragraphs, and join
/// with CRLF.
fn normalize_lines(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in text.split('\n').map(str::trim) {
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    lines.join("\r\n")
}

/// RTF destinations whose content is not body text.
const SKIPPED_DESTINATIONS: [&str; 23] = [
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "xmlnstbl",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "fldinst",
];

#[derive(Clone, Copy)]
struct Group {
    skip: bool,
    unicode_skip: u32,
    font: Option<i32>,
}

/// The text read so far, with the bytes and the UTF-16 unit still waiting for
/// the rest of their character.
#[derive(Default)]
struct RtfText {
    output: String,
    bytes: Vec<u8>,
    high_surrogate: Option<u16>,
}

impl RtfText {
    /// Decode the waiting bytes. `encoding` is `None` for a code page PSTD
    /// does not support, where only ASCII is certain.
    fn flush(&mut self, encoding: Option<&'static Encoding>) -> Result<(), &'static str> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.bytes);
        self.end_surrogate()?;
        if bytes.is_ascii() {
            self.output.extend(bytes.iter().map(|byte| *byte as char));
            return Ok(());
        }
        let encoding = encoding.ok_or("rtf_code_page_unsupported")?;
        let (text, malformed) = encoding.decode_without_bom_handling(&bytes);
        if malformed {
            return Err("rtf_undecodable");
        }
        self.output.push_str(&text);
        Ok(())
    }

    fn push(&mut self, character: char) -> Result<(), &'static str> {
        self.end_surrogate()?;
        self.output.push(character);
        Ok(())
    }

    /// One `\u` value: a UTF-16 code unit.
    fn push_unit(&mut self, unit: u16) -> Result<(), &'static str> {
        if let Some(high) = self.high_surrogate.take() {
            let pair = char::decode_utf16([high, unit]).next();
            let character = pair.and_then(Result::ok).ok_or("rtf_undecodable")?;
            self.output.push(character);
        } else if (0xd800..0xdc00).contains(&unit) {
            self.high_surrogate = Some(unit);
        } else {
            self.output
                .push(char::from_u32(u32::from(unit)).ok_or("rtf_undecodable")?);
        }
        Ok(())
    }

    fn end_surrogate(&self) -> Result<(), &'static str> {
        match self.high_surrogate {
            Some(_) => Err("rtf_undecodable"),
            None => Ok(()),
        }
    }
}

/// Text from RTF: body text with `\par` and `\line` as line breaks, `\'hh`
/// and plain bytes in the font's `\fcharset` or else the document's
/// `\ansicpg` code page, `\uN` characters, and non-text destinations dropped.
/// Malformed RTF, or text in a code page PSTD does not support, is an error.
pub fn rtf_to_text(input: &[u8]) -> Result<String, &'static str> {
    let mut document = Some(encoding_rs::WINDOWS_1252);
    let mut default_font = None;
    // Font number to its `\fcharset` encoding, when the font names one.
    let mut fonts: BTreeMap<i32, Option<&'static Encoding>> = BTreeMap::new();
    // The depth of the font table's group while inside it.
    let mut font_table = None;
    let mut text = RtfText::default();
    let mut stack = vec![Group {
        skip: false,
        unicode_skip: 1,
        font: None,
    }];
    let mut to_skip = 0u32;
    let mut index = 0;
    while index < input.len() {
        let byte = input[index];
        let depth = stack.len();
        let group = stack.last_mut().ok_or("rtf_groups")?;
        let encoding = group
            .font
            .or(default_font)
            .and_then(|font| fonts.get(&font).copied())
            .unwrap_or(document);
        match byte {
            b'{' | b'}' => {
                text.flush(encoding)?;
                to_skip = 0;
                index += 1;
                if byte == b'{' {
                    let group = *group;
                    stack.push(group);
                } else {
                    stack.pop();
                    if stack.is_empty() {
                        return Err("rtf_groups");
                    }
                    if font_table.is_some_and(|table| stack.len() < table) {
                        font_table = None;
                    }
                }
            }
            b'\\' => {
                let (word, number, next) = rtf::read_control(input, index).ok_or("rtf_control")?;
                index = next;
                if word == "'" {
                    if to_skip > 0 {
                        to_skip -= 1;
                    } else if !group.skip {
                        text.bytes.push(
                            u8::try_from(number.ok_or("rtf_control")?)
                                .map_err(|_| "rtf_control")?,
                        );
                    }
                    continue;
                }
                text.flush(encoding)?;
                match word.as_str() {
                    "*" => group.skip = true,
                    "ansicpg" => document = code_page(number.ok_or("rtf_control")?),
                    "mac" => document = Some(encoding_rs::MACINTOSH),
                    "pc" | "pca" => document = None,
                    "deff" => default_font = number,
                    "fonttbl" => {
                        group.skip = true;
                        font_table = Some(depth);
                    }
                    "f" => group.font = number,
                    "plain" => group.font = None,
                    "fcharset" if font_table.is_some() => {
                        // 0 is ANSI, 1 the default and 2 Symbol: none names a
                        // code page of its own.
                        let charset = number.ok_or("rtf_control")?;
                        if let (Some(font), 3..) = (group.font, charset) {
                            fonts.insert(font, charset_page(charset).and_then(code_page));
                        }
                    }
                    // Raw bytes that can hold anything, braces included.
                    "bin" => {
                        let length = usize::try_from(number.unwrap_or(0));
                        index = length
                            .ok()
                            .and_then(|length| index.checked_add(length))
                            .filter(|end| *end <= input.len())
                            .ok_or("rtf_control")?;
                    }
                    "uc" => group.unicode_skip = u32::try_from(number.unwrap_or(1)).unwrap_or(1),
                    "u" if !group.skip => {
                        let value = number.ok_or("rtf_control")?;
                        let unit = if value < 0 { value + 65536 } else { value };
                        text.push_unit(u16::try_from(unit).map_err(|_| "rtf_control")?)?;
                        to_skip = group.unicode_skip;
                    }
                    word if !group.skip => {
                        if let Some(character) = control_character(word) {
                            text.push(character)?;
                        } else if SKIPPED_DESTINATIONS.contains(&word) {
                            group.skip = true;
                        }
                    }
                    _ => {}
                }
            }
            b'\r' | b'\n' => index += 1,
            _ => {
                index += 1;
                if to_skip > 0 {
                    to_skip -= 1;
                } else if !group.skip {
                    text.bytes.push(byte);
                }
            }
        }
    }
    text.end_surrogate()?;
    if stack.len() != 1 || !text.bytes.is_empty() {
        return Err("rtf_groups");
    }
    Ok(normalize_lines(&text.output))
}

/// The character a control word or symbol stands for.
fn control_character(word: &str) -> Option<char> {
    Some(match word {
        "par" | "line" | "sect" | "page" | "row" => '\n',
        "cell" | "tab" => '\t',
        "~" | "emspace" | "enspace" => ' ',
        "_" => '-',
        "{" => '{',
        "}" => '}',
        "\\" => '\\',
        "emdash" => '\u{2014}',
        "endash" => '\u{2013}',
        "lquote" => '\u{2018}',
        "rquote" => '\u{2019}',
        "ldblquote" => '\u{201c}',
        "rdblquote" => '\u{201d}',
        "bullet" => '\u{2022}',
        _ => return None,
    })
}

/// The Windows code page of a font's `\fcharset`.
fn charset_page(charset: i32) -> Option<i32> {
    Some(match charset {
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

/// The encoding of a Windows code page PSTD can decode.
fn code_page(page: i32) -> Option<&'static Encoding> {
    let label = match page {
        65001 => "utf-8",
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        1250..=1258 => return Encoding::for_label(format!("windows-{page}").as_bytes()),
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::messages::body_payload;

    #[test]
    fn html_becomes_text_without_markup_scripts_or_entities() {
        let html = "<html><head><title>T</title><style>p{}</style></head><body>\
            <p>Hello&nbsp;<b>world</b> &amp; you</p><!-- note --><div>Line&#33;<br>Next</div>\
            <script>alert(1)</script><table><tr><td>a</td><td>b</td></tr></table></body></html>";
        assert_eq!(
            html_to_text(html),
            "Hello world & you\r\n\r\nLine!\r\nNext\r\n\r\na b"
        );
    }

    #[test]
    fn rtf_becomes_text_in_its_code_page() {
        let rtf = br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}{\*\generator x;}Caf\'e9 ok\par\uc1\u8364?5{\field{\*\fldinst HYPERLINK}{\fldrslt link}}\line end}";
        assert_eq!(rtf_to_text(rtf).unwrap(), "Café ok\r\n€5link\r\nend");
        assert_eq!(rtf_to_text(br"{\rtf1 a}}"), Err("rtf_groups"));
    }

    #[test]
    fn odd_html_never_panics_or_leaks_attributes() {
        for (html, text) in [
            ("a <", "a <"),
            ("<", "<"),
            ("a <é", "a <é"),
            ("a &éééééééé;", "a &éééééééé;"),
            ("1 < 2 <b>&lt; 3</b>", "1 < 2 < 3"),
            ("<a title=\"x > y\">link</a>", "link"),
            ("<p>it's</p><p>it's</p>", "it's\r\n\r\nit's"),
            ("open <a href=\"é", "open"),
            ("<head><title>T</title><body>Hi", "Hi"),
            ("<!-- never closed é", ""),
        ] {
            assert_eq!(html_to_text(html), text, "{html}");
        }
    }

    #[test]
    fn rtf_text_uses_font_charsets_and_utf16_pairs() {
        // Bytes in a Cyrillic font, then the document's own code page.
        let rtf = br"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fcharset0 Arial;}{\f1\fcharset204 Arial;}}{\f1 \'cf\'f0}\'e9}";
        assert_eq!(rtf_to_text(rtf).unwrap(), "Прé");
        // A double-byte character whose second byte is plain ASCII.
        let rtf = br"{\rtf1\ansi\ansicpg932 \'83A\'83\'42}";
        assert_eq!(rtf_to_text(rtf).unwrap(), "アィ");
        assert_eq!(
            rtf_to_text(br"{\rtf1\uc1 \u-10179?\u-8704? \ldblquote x\rdblquote\emdash }").unwrap(),
            "\u{1f600} \u{201c}x\u{201d}\u{2014}"
        );
        assert_eq!(
            rtf_to_text(br"{\rtf1\uc1 \u-10179? x}"),
            Err("rtf_undecodable")
        );
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansicpg932 \'83}"),
            Err("rtf_undecodable")
        );
        // ASCII is certain in a code page PSTD cannot decode; other bytes are not.
        assert_eq!(rtf_to_text(br"{\rtf1\ansicpg1234 a}").unwrap(), "a");
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansicpg1234 \'e9}"),
            Err("rtf_code_page_unsupported")
        );
    }

    fn by_representation(
        records: &[BodyRepresentationRecord],
        key: &str,
    ) -> Vec<(String, String, Option<String>)> {
        records
            .iter()
            .filter(|record| record.message_key == key)
            .map(|record| {
                (
                    record.representation.clone(),
                    record.coverage.clone(),
                    record.transformation.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn each_message_gets_source_derived_or_missing_representations() {
        let html = body_payload(
            "html-only",
            "html",
            b"<html><head><meta charset=\"utf-8\"></head><body><p>Hi</p></body></html>".to_vec(),
            None,
        );
        let rtf = body_payload(
            "rtf-only",
            "rtf",
            br"{\rtf1\ansi Plain\par text}".to_vec(),
            None,
        );
        let encapsulated = body_payload(
            "rtf-html",
            "rtf",
            br"{\rtf1\ansi\fromhtml1{\*\htmltag <p>}Wrapped{\*\htmltag </p>}}".to_vec(),
            None,
        );
        let text = body_payload("text-only", "text", b"Only text".to_vec(), Some("utf-8"));
        let undecodable = body_payload("latin", "html", b"<p>caf\xe9</p>".to_vec(), None);
        let messages = ["html-only", "rtf-only", "rtf-html", "text-only", "latin"];
        let payloads = [html, rtf, encapsulated, text, undecodable];
        let run = || {
            let mut derived = Vec::new();
            let records = body_representations(messages, &payloads, |payload| {
                derived.push(payload);
                Ok::<_, std::convert::Infallible>(())
            });
            (records.unwrap(), derived)
        };
        let (records, derived) = run();
        let some = |value: &str| Some(value.to_string());
        let row = |representation: &str, coverage: &str, transformation: Option<String>| {
            (
                representation.to_string(),
                coverage.to_string(),
                transformation,
            )
        };
        assert_eq!(
            by_representation(&records, "html-only"),
            [
                row(
                    "text",
                    DERIVED_REPRESENTATION_AVAILABLE,
                    some("html_to_text_v1")
                ),
                row("html", SOURCE_BODY_PRESENT, None),
                row("rtf", SOURCE_BODY_MISS, None),
            ]
        );
        assert_eq!(
            by_representation(&records, "rtf-only"),
            [
                row(
                    "text",
                    DERIVED_REPRESENTATION_AVAILABLE,
                    some("rtf_to_text_v1")
                ),
                row("html", SOURCE_BODY_MISS, None),
                row("rtf", SOURCE_BODY_PRESENT, None),
            ]
        );
        assert_eq!(
            by_representation(&records, "rtf-html"),
            [
                row(
                    "text",
                    DERIVED_REPRESENTATION_AVAILABLE,
                    some("rtf_fromhtml_to_text_v1")
                ),
                row(
                    "html",
                    DERIVED_REPRESENTATION_AVAILABLE,
                    some("rtf_fromhtml_to_html_v1")
                ),
                row("rtf", SOURCE_BODY_PRESENT, None),
            ]
        );
        assert_eq!(
            by_representation(&records, "text-only"),
            [
                row("text", SOURCE_BODY_PRESENT, None),
                row("html", SOURCE_BODY_MISS, None),
                row("rtf", SOURCE_BODY_MISS, None),
            ]
        );
        // HTML with no declared charset that is not UTF-8 is not guessed.
        let latin = records
            .iter()
            .find(|record| record.message_key == "latin" && record.representation == "text")
            .unwrap();
        assert_eq!(latin.status, "not_derived; reason=html_charset_unknown");
        let rtf_html = records
            .iter()
            .find(|record| record.message_key == "rtf-only" && record.representation == "html")
            .unwrap();
        assert_eq!(
            rtf_html.status,
            "not_derived; reason=rtf_not_html_encapsulated"
        );

        let texts: BTreeMap<&str, &str> = derived
            .iter()
            .map(|payload| {
                (
                    payload.archive_path.as_str(),
                    std::str::from_utf8(&payload.bytes).unwrap(),
                )
            })
            .collect();
        assert_eq!(texts["bodies/derived/html-only.html_to_text_v1.txt"], "Hi");
        assert_eq!(
            texts["bodies/derived/rtf-only.rtf_to_text_v1.txt"],
            "Plain\r\ntext"
        );
        assert_eq!(
            texts["bodies/derived/rtf-html.rtf_fromhtml_to_html_v1.html"],
            "<p>Wrapped</p>"
        );
        // Derived records name their input and are deterministic.
        let derived_text = records
            .iter()
            .find(|record| record.message_key == "html-only" && record.representation == "text")
            .unwrap();
        assert_eq!(
            derived_text.source_body_key,
            Some(payloads[0].record.body_key.clone())
        );
        assert_eq!(
            derived_text.source_sha256,
            Some(payloads[0].record.sha256.clone())
        );
        assert_eq!(run().0, records);
    }

    #[test]
    fn nothing_is_derived_from_an_encrypted_body() {
        let mut encrypted = body_payload("sealed", "encrypted", vec![1, 2, 3], None);
        encrypted.record.status = "encrypted_body_opaque; source_property=0x6f04_0102".into();
        let records = body_representations(["sealed"], &[encrypted], |_| {
            Err::<(), _>("no payload is written")
        })
        .unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| record.status.as_str())
                .collect::<Vec<_>>(),
            [
                "not_derived; reason=encrypted_source",
                "not_derived; reason=encrypted_source",
                "not_derived; reason=rtf_derivation_unsupported"
            ]
        );
    }
}
