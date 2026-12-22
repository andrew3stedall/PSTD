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
        // The RTF body is validated once, and only when it may be needed.
        let needed = source("text").is_none() || source("html").is_none();
        let validation = source("rtf")
            .filter(|_| needed)
            .map(|rtf| rtf::validate(&rtf.bytes));
        let rtf_input = source("rtf").zip(validation.as_ref());
        for representation in REPRESENTATIONS {
            if let Some(payload) = source(representation) {
                records.push(source_record(key, representation, payload));
                continue;
            }
            let derived = derive(representation, source("html"), rtf_input);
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
    rtf: Option<(&'a BodyPayload, &rtf::RtfValidation)>,
) -> Derivation<'a> {
    match representation {
        "text" => {
            // Text comes from HTML first; HTML that does not decode gives way
            // to RTF, and its reason stands if RTF gives nothing either.
            let html_reason = match html {
                Some(html) => match decode_html(&html.bytes, html.record.encoding.as_deref()) {
                    Ok(decoded) => {
                        return Ok((html, "html_to_text_v1", bounded(html_to_text(&decoded))?))
                    }
                    Err(reason) => Some(reason),
                },
                None => None,
            };
            let Some((rtf, validation)) = rtf else {
                return Err(html_reason.unwrap_or("no_source_body"));
            };
            rtf_text(rtf, validation).map_err(|reason| html_reason.unwrap_or(reason))
        }
        "html" => {
            let (rtf, validation) = rtf.ok_or("no_source_body")?;
            if validation.decoded.is_none() {
                return Err("rtf_invalid");
            }
            let html = validation.recovered_html.as_deref().ok_or_else(|| {
                if validation.decoded.as_deref().is_some_and(declares_fromhtml) {
                    "rtf_fromhtml_unrecovered"
                } else {
                    "rtf_not_html_encapsulated"
                }
            })?;
            // The payload is UTF-8 whatever charset the HTML declares; a byte
            // order mark says so ahead of any `<meta>` (HTML standard,
            // "determining the character encoding").
            Ok((
                rtf,
                "rtf_fromhtml_to_html_v1",
                bounded(format!("\u{feff}{html}"))?,
            ))
        }
        _ => Err("rtf_derivation_unsupported"),
    }
}

/// Whether RTF has a `\fromhtml` control word anywhere.
fn declares_fromhtml(rtf: &[u8]) -> bool {
    let mut index = 0;
    while let Some(at) = rtf[index..].iter().position(|byte| *byte == b'\\') {
        let start = index + at;
        match rtf::read_control(rtf, start) {
            Some((word, _, _)) if word == "fromhtml" => return true,
            Some((_, _, next)) => index = next.max(start + 1),
            None => index = start + 1,
        }
    }
    false
}

/// Text from an RTF body: its encapsulated HTML's text, else its own.
fn rtf_text<'a>(rtf: &'a BodyPayload, validation: &rtf::RtfValidation) -> Derivation<'a> {
    let decoded = validation.decoded.as_deref().ok_or("rtf_invalid")?;
    match &validation.recovered_html {
        Some(html) => Ok((rtf, "rtf_fromhtml_to_text_v1", bounded(html_to_text(html))?)),
        None => Ok((rtf, "rtf_to_text_v1", bounded(rtf_to_text(decoded)?)?)),
    }
}

fn bounded(text: String) -> Result<Vec<u8>, &'static str> {
    let bytes = text.into_bytes();
    if bytes.is_empty() {
        Err("derived_body_empty")
    } else if bytes.len() > MAX_DERIVED_BYTES {
        Err("derived_body_too_large")
    } else {
        Ok(bytes)
    }
}

/// HTML bytes as text. The HTML string properties are stored as text and
/// already UTF-8 (`encoding: utf-8`), so a charset the markup declares no
/// longer describes them. Otherwise: by a BOM, else by the charset a
/// `<meta>` tag declares, else as UTF-8 when the bytes are valid UTF-8.
/// Anything else is not guessed.
fn decode_html(bytes: &[u8], encoding: Option<&str>) -> Result<String, &'static str> {
    if encoding == Some("utf-8") {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        return String::from_utf8(bytes.to_vec()).map_err(|_| "html_undecodable");
    }
    let decode = |encoding: &'static Encoding, bytes: &[u8]| {
        let (text, malformed) = encoding.decode_without_bom_handling(bytes);
        if malformed {
            Err("html_undecodable")
        } else {
            Ok(text.into_owned())
        }
    };
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        return decode(encoding, &bytes[bom..]);
    }
    if let Some(label) = meta_charset(bytes) {
        let mut encoding =
            Encoding::for_label(label.as_bytes()).ok_or("html_charset_unsupported")?;
        // A label readable as ASCII cannot be in UTF-16 HTML; the HTML
        // standard reads such a document as UTF-8.
        if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
            encoding = encoding_rs::UTF_8;
        }
        return decode(encoding, bytes);
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "html_charset_unknown")
}

/// The charset the first `<meta>` tag naming one declares (`charset=` or
/// `content="…; charset=…"`), in the first 4 KiB and outside comments.
fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_ascii_lowercase();
    let mut rest = head.as_str();
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let end = tag_end(rest);
        let tag = &rest[..end];
        rest = rest.get(end + 1..).unwrap_or("");
        let Some(mut attributes) = tag
            .strip_prefix("<meta")
            .filter(|after| after.starts_with(|c: char| c.is_ascii_whitespace() || c == '/'))
        else {
            continue;
        };
        while let Some(at) = attributes.find("charset") {
            // The attribute name `charset`, not the end of a longer one.
            let whole = !attributes[..at]
                .ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
            attributes = &attributes[at + "charset".len()..];
            if let Some(value) = attributes.trim_start().strip_prefix('=').filter(|_| whole) {
                let value = value.trim_start().trim_start_matches(['"', '\'']);
                return Some(
                    value
                        .chars()
                        .take_while(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')
                        })
                        .collect(),
                );
            }
        }
    }
    None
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
const SKIPPED_TAGS: [&str; 2] = ["head", "xml"];

/// The input after the closing tag of raw-text element `name` (`script`,
/// `style` or `title`), whose content has no tags or comments; or nothing.
fn after_raw_text<'a>(rest: &'a str, name: &str) -> &'a str {
    let close = rest.match_indices("</").find(|(at, _)| {
        let after = &rest.as_bytes()[at + 2..];
        after
            .get(..name.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
            && after
                .get(name.len())
                .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
    });
    close.map_or("", |(at, _)| {
        let tag = &rest[at..];
        tag.get(tag_end(tag) + 1..).unwrap_or("")
    })
}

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
            // Script, style and title content is dropped, in the head too.
            if !closing
                && matches!(name.as_str(), "script" | "style" | "title")
                && !tag.ends_with('/')
            {
                rest = after_raw_text(rest, &name);
                continue;
            }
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
        let Some(end) = rest.bytes().take(16).position(|byte| byte == b';') else {
            output.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity.strip_prefix('#') {
            Some(number) => {
                let (digits, radix) = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => (hex, 16),
                    None => (number, 10),
                };
                // A value too large for any character is U+FFFD too.
                (!digits.is_empty() && digits.chars().all(|c| c.is_digit(radix))).then(|| {
                    u32::from_str_radix(digits, radix).map_or('\u{fffd}', numeric_reference)
                })
            }
            None if entity == "apos" => Some('\''),
            None => ENTITIES
                .binary_search_by(|(name, _)| (*name).cmp(entity))
                .ok()
                .map(|index| ENTITIES[index].1),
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

/// A numeric character reference, as the HTML standard reads it: NUL, a
/// surrogate or a value past Unicode is U+FFFD, and 0x80 to 0x9F are
/// Windows-1252 characters.
fn numeric_reference(value: u32) -> char {
    if let Ok(byte @ 0x80..=0x9f) = u8::try_from(value) {
        let bytes = [byte];
        let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&bytes);
        return text.chars().next().unwrap_or('\u{fffd}');
    }
    match char::from_u32(value) {
        Some('\0') | None => '\u{fffd}',
        Some(character) => character,
    }
}

/// The HTML 4 named character references, sorted by name.
const ENTITIES: [(&str, char); 252] = [
    ("AElig", '\u{c6}'),
    ("Aacute", '\u{c1}'),
    ("Acirc", '\u{c2}'),
    ("Agrave", '\u{c0}'),
    ("Alpha", '\u{391}'),
    ("Aring", '\u{c5}'),
    ("Atilde", '\u{c3}'),
    ("Auml", '\u{c4}'),
    ("Beta", '\u{392}'),
    ("Ccedil", '\u{c7}'),
    ("Chi", '\u{3a7}'),
    ("Dagger", '\u{2021}'),
    ("Delta", '\u{394}'),
    ("ETH", '\u{d0}'),
    ("Eacute", '\u{c9}'),
    ("Ecirc", '\u{ca}'),
    ("Egrave", '\u{c8}'),
    ("Epsilon", '\u{395}'),
    ("Eta", '\u{397}'),
    ("Euml", '\u{cb}'),
    ("Gamma", '\u{393}'),
    ("Iacute", '\u{cd}'),
    ("Icirc", '\u{ce}'),
    ("Igrave", '\u{cc}'),
    ("Iota", '\u{399}'),
    ("Iuml", '\u{cf}'),
    ("Kappa", '\u{39a}'),
    ("Lambda", '\u{39b}'),
    ("Mu", '\u{39c}'),
    ("Ntilde", '\u{d1}'),
    ("Nu", '\u{39d}'),
    ("OElig", '\u{152}'),
    ("Oacute", '\u{d3}'),
    ("Ocirc", '\u{d4}'),
    ("Ograve", '\u{d2}'),
    ("Omega", '\u{3a9}'),
    ("Omicron", '\u{39f}'),
    ("Oslash", '\u{d8}'),
    ("Otilde", '\u{d5}'),
    ("Ouml", '\u{d6}'),
    ("Phi", '\u{3a6}'),
    ("Pi", '\u{3a0}'),
    ("Prime", '\u{2033}'),
    ("Psi", '\u{3a8}'),
    ("Rho", '\u{3a1}'),
    ("Scaron", '\u{160}'),
    ("Sigma", '\u{3a3}'),
    ("THORN", '\u{de}'),
    ("Tau", '\u{3a4}'),
    ("Theta", '\u{398}'),
    ("Uacute", '\u{da}'),
    ("Ucirc", '\u{db}'),
    ("Ugrave", '\u{d9}'),
    ("Upsilon", '\u{3a5}'),
    ("Uuml", '\u{dc}'),
    ("Xi", '\u{39e}'),
    ("Yacute", '\u{dd}'),
    ("Yuml", '\u{178}'),
    ("Zeta", '\u{396}'),
    ("aacute", '\u{e1}'),
    ("acirc", '\u{e2}'),
    ("acute", '\u{b4}'),
    ("aelig", '\u{e6}'),
    ("agrave", '\u{e0}'),
    ("alefsym", '\u{2135}'),
    ("alpha", '\u{3b1}'),
    ("amp", '\u{26}'),
    ("and", '\u{2227}'),
    ("ang", '\u{2220}'),
    ("aring", '\u{e5}'),
    ("asymp", '\u{2248}'),
    ("atilde", '\u{e3}'),
    ("auml", '\u{e4}'),
    ("bdquo", '\u{201e}'),
    ("beta", '\u{3b2}'),
    ("brvbar", '\u{a6}'),
    ("bull", '\u{2022}'),
    ("cap", '\u{2229}'),
    ("ccedil", '\u{e7}'),
    ("cedil", '\u{b8}'),
    ("cent", '\u{a2}'),
    ("chi", '\u{3c7}'),
    ("circ", '\u{2c6}'),
    ("clubs", '\u{2663}'),
    ("cong", '\u{2245}'),
    ("copy", '\u{a9}'),
    ("crarr", '\u{21b5}'),
    ("cup", '\u{222a}'),
    ("curren", '\u{a4}'),
    ("dArr", '\u{21d3}'),
    ("dagger", '\u{2020}'),
    ("darr", '\u{2193}'),
    ("deg", '\u{b0}'),
    ("delta", '\u{3b4}'),
    ("diams", '\u{2666}'),
    ("divide", '\u{f7}'),
    ("eacute", '\u{e9}'),
    ("ecirc", '\u{ea}'),
    ("egrave", '\u{e8}'),
    ("empty", '\u{2205}'),
    ("emsp", '\u{2003}'),
    ("ensp", '\u{2002}'),
    ("epsilon", '\u{3b5}'),
    ("equiv", '\u{2261}'),
    ("eta", '\u{3b7}'),
    ("eth", '\u{f0}'),
    ("euml", '\u{eb}'),
    ("euro", '\u{20ac}'),
    ("exist", '\u{2203}'),
    ("fnof", '\u{192}'),
    ("forall", '\u{2200}'),
    ("frac12", '\u{bd}'),
    ("frac14", '\u{bc}'),
    ("frac34", '\u{be}'),
    ("frasl", '\u{2044}'),
    ("gamma", '\u{3b3}'),
    ("ge", '\u{2265}'),
    ("gt", '\u{3e}'),
    ("hArr", '\u{21d4}'),
    ("harr", '\u{2194}'),
    ("hearts", '\u{2665}'),
    ("hellip", '\u{2026}'),
    ("iacute", '\u{ed}'),
    ("icirc", '\u{ee}'),
    ("iexcl", '\u{a1}'),
    ("igrave", '\u{ec}'),
    ("image", '\u{2111}'),
    ("infin", '\u{221e}'),
    ("int", '\u{222b}'),
    ("iota", '\u{3b9}'),
    ("iquest", '\u{bf}'),
    ("isin", '\u{2208}'),
    ("iuml", '\u{ef}'),
    ("kappa", '\u{3ba}'),
    ("lArr", '\u{21d0}'),
    ("lambda", '\u{3bb}'),
    ("lang", '\u{2329}'),
    ("laquo", '\u{ab}'),
    ("larr", '\u{2190}'),
    ("lceil", '\u{2308}'),
    ("ldquo", '\u{201c}'),
    ("le", '\u{2264}'),
    ("lfloor", '\u{230a}'),
    ("lowast", '\u{2217}'),
    ("loz", '\u{25ca}'),
    ("lrm", '\u{200e}'),
    ("lsaquo", '\u{2039}'),
    ("lsquo", '\u{2018}'),
    ("lt", '\u{3c}'),
    ("macr", '\u{af}'),
    ("mdash", '\u{2014}'),
    ("micro", '\u{b5}'),
    ("middot", '\u{b7}'),
    ("minus", '\u{2212}'),
    ("mu", '\u{3bc}'),
    ("nabla", '\u{2207}'),
    ("nbsp", '\u{a0}'),
    ("ndash", '\u{2013}'),
    ("ne", '\u{2260}'),
    ("ni", '\u{220b}'),
    ("not", '\u{ac}'),
    ("notin", '\u{2209}'),
    ("nsub", '\u{2284}'),
    ("ntilde", '\u{f1}'),
    ("nu", '\u{3bd}'),
    ("oacute", '\u{f3}'),
    ("ocirc", '\u{f4}'),
    ("oelig", '\u{153}'),
    ("ograve", '\u{f2}'),
    ("oline", '\u{203e}'),
    ("omega", '\u{3c9}'),
    ("omicron", '\u{3bf}'),
    ("oplus", '\u{2295}'),
    ("or", '\u{2228}'),
    ("ordf", '\u{aa}'),
    ("ordm", '\u{ba}'),
    ("oslash", '\u{f8}'),
    ("otilde", '\u{f5}'),
    ("otimes", '\u{2297}'),
    ("ouml", '\u{f6}'),
    ("para", '\u{b6}'),
    ("part", '\u{2202}'),
    ("permil", '\u{2030}'),
    ("perp", '\u{22a5}'),
    ("phi", '\u{3c6}'),
    ("pi", '\u{3c0}'),
    ("piv", '\u{3d6}'),
    ("plusmn", '\u{b1}'),
    ("pound", '\u{a3}'),
    ("prime", '\u{2032}'),
    ("prod", '\u{220f}'),
    ("prop", '\u{221d}'),
    ("psi", '\u{3c8}'),
    ("quot", '\u{22}'),
    ("rArr", '\u{21d2}'),
    ("radic", '\u{221a}'),
    ("rang", '\u{232a}'),
    ("raquo", '\u{bb}'),
    ("rarr", '\u{2192}'),
    ("rceil", '\u{2309}'),
    ("rdquo", '\u{201d}'),
    ("real", '\u{211c}'),
    ("reg", '\u{ae}'),
    ("rfloor", '\u{230b}'),
    ("rho", '\u{3c1}'),
    ("rlm", '\u{200f}'),
    ("rsaquo", '\u{203a}'),
    ("rsquo", '\u{2019}'),
    ("sbquo", '\u{201a}'),
    ("scaron", '\u{161}'),
    ("sdot", '\u{22c5}'),
    ("sect", '\u{a7}'),
    ("shy", '\u{ad}'),
    ("sigma", '\u{3c3}'),
    ("sigmaf", '\u{3c2}'),
    ("sim", '\u{223c}'),
    ("spades", '\u{2660}'),
    ("sub", '\u{2282}'),
    ("sube", '\u{2286}'),
    ("sum", '\u{2211}'),
    ("sup", '\u{2283}'),
    ("sup1", '\u{b9}'),
    ("sup2", '\u{b2}'),
    ("sup3", '\u{b3}'),
    ("supe", '\u{2287}'),
    ("szlig", '\u{df}'),
    ("tau", '\u{3c4}'),
    ("there4", '\u{2234}'),
    ("theta", '\u{3b8}'),
    ("thetasym", '\u{3d1}'),
    ("thinsp", '\u{2009}'),
    ("thorn", '\u{fe}'),
    ("tilde", '\u{2dc}'),
    ("times", '\u{d7}'),
    ("trade", '\u{2122}'),
    ("uArr", '\u{21d1}'),
    ("uacute", '\u{fa}'),
    ("uarr", '\u{2191}'),
    ("ucirc", '\u{fb}'),
    ("ugrave", '\u{f9}'),
    ("uml", '\u{a8}'),
    ("upsih", '\u{3d2}'),
    ("upsilon", '\u{3c5}'),
    ("uuml", '\u{fc}'),
    ("weierp", '\u{2118}'),
    ("xi", '\u{3be}'),
    ("yacute", '\u{fd}'),
    ("yen", '\u{a5}'),
    ("yuml", '\u{ff}'),
    ("zeta", '\u{3b6}'),
    ("zwj", '\u{200d}'),
    ("zwnj", '\u{200c}'),
];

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
const SKIPPED_DESTINATIONS: [&str; 31] = [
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
    "revtbl",
    "generator",
    "xmlnstbl",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "fldinst",
    "bkmkstart",
    "bkmkend",
    "xe",
    "tc",
    "pn",
    "pntxtb",
    "footnote",
];

/// What a font's bytes are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FontCode {
    /// Text in a code page; `None` for one PSTD cannot decode, where only
    /// ASCII is certain.
    Page(Option<&'static Encoding>),
    /// The Symbol character set, whose bytes are glyphs.
    Symbol,
    /// A font whose bytes could be read more than one way: none is read.
    Refused,
}

/// A font-table entry's `\fcharsetN` and `\cpgN`.
#[derive(Clone, Copy, Default)]
struct FontDefinition {
    charset: Option<i32>,
    code_page: Option<i32>,
    /// Whether the font, or its `\fcharset` or `\cpg`, is given twice.
    twice: bool,
}

impl FontDefinition {
    fn code(self, document: Option<&'static Encoding>) -> FontCode {
        // 0 is ANSI and 1 the default, neither a code page of its own.
        if self.twice {
            return FontCode::Refused;
        }
        let charset = match self.charset {
            // A Symbol font that also names a code page is not settled.
            Some(2) if self.code_page.is_some() => return FontCode::Refused,
            Some(2) => return FontCode::Symbol,
            // ANSI is Windows-1252, whatever the document's code page.
            Some(0) if document == Some(encoding_rs::WINDOWS_1252) => document,
            Some(0) => None,
            None | Some(1) => document,
            Some(charset) => charset_page(charset).and_then(code_page),
        };
        match self.code_page.map(code_page) {
            None => FontCode::Page(charset),
            Some(page) if self.charset.is_none() || page == charset => FontCode::Page(page),
            // Which of a `\cpg` and `\fcharset` that disagree wins is not
            // settled.
            Some(_) => FontCode::Page(None),
        }
    }
}

#[derive(Clone, Copy)]
struct Group {
    skip: bool,
    unicode_skip: u32,
    font: Option<i32>,
    /// The associated font (`\afN`).
    associated_font: Option<i32>,
    /// Whether text uses the associated font: after `\dbch`, `\hich` or
    /// `\rtlch`, until `\loch`, `\ltrch` or `\plain`.
    associated: bool,
    /// Whether a `\cchsN` gives text a character set outside its font.
    cchs: bool,
    /// Hidden (`\v`) or deleted (`\deleted`) text, which Outlook does not
    /// show.
    hidden: bool,
    /// Whether nothing has been read in the group yet, where a destination
    /// may start.
    at_start: bool,
    /// Inside `\defchp`, the formatting `\plain` restores.
    defaults: bool,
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
    /// Decode the waiting bytes in their font's code.
    fn flush(&mut self, code: FontCode) -> Result<(), &'static str> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.bytes);
        self.end_surrogate()?;
        let encoding = match code {
            // Of the Symbol glyphs only the space and the list bullet are
            // read; any other recovers nothing.
            FontCode::Symbol => {
                for byte in bytes {
                    self.output.push(match byte {
                        b' ' => ' ',
                        0xb7 => '\u{2022}',
                        _ => return Err("rtf_symbol_font"),
                    });
                }
                return Ok(());
            }
            FontCode::Refused => return Err("rtf_code_page_unsupported"),
            FontCode::Page(encoding) => encoding,
        };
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

/// The fonts a document defines and its default code page and fonts.
struct RtfFonts {
    document: Option<&'static Encoding>,
    default_font: Option<i32>,
    associated_default: Option<i32>,
    /// The font `\defchp` names.
    restored_font: Option<i32>,
    defined: BTreeMap<i32, FontDefinition>,
}

impl RtfFonts {
    /// The code of a font, or of the default font (`\deff`, else font 0 if
    /// defined). A font the table does not define uses the document's code
    /// page.
    fn code(&self, font: Option<i32>) -> FontCode {
        let zero = self.defined.contains_key(&0).then_some(0);
        font.or(self.default_font)
            .or(zero)
            .and_then(|font| self.defined.get(&font))
            .map_or(FontCode::Page(self.document), |font| {
                font.code(self.document)
            })
    }

    /// The code of text in a group. Where the associated font applies and
    /// differs from the font, which one a reader uses for a byte is not
    /// settled, so only ASCII is certain.
    fn group_code(&self, group: &Group) -> FontCode {
        let font = self.code(group.font);
        if group.cchs && font != FontCode::Symbol {
            return FontCode::Page(None);
        }
        let zero = self.defined.contains_key(&0).then_some(0);
        let associated = group
            .associated_font
            .or(self.associated_default)
            .or(zero)
            .filter(|_| group.associated)
            .map(|associated| self.code(Some(associated)));
        match associated {
            Some(code) if code != font => {
                if code == FontCode::Symbol || font == FontCode::Symbol {
                    FontCode::Symbol
                } else {
                    FontCode::Page(None)
                }
            }
            _ => font,
        }
    }
}

/// Text from RTF: body text with `\par` and `\line` as line breaks, `\'hh`
/// and plain bytes in the font's `\cpg` or `\fcharset` code page or else the
/// document's `\ansicpg`, `\uN` characters, and non-text destinations
/// dropped. Malformed RTF, an HTML-encapsulating document (`\fromhtml`), or
/// text in a code page PSTD does not support or a Symbol font, is an error.
/// Only the document group is read: what follows it may be NULs and white
/// space only.
pub fn rtf_to_text(input: &[u8]) -> Result<String, &'static str> {
    if input.first() != Some(&b'{') {
        return Err("rtf_groups");
    }
    let mut fonts = RtfFonts {
        document: Some(encoding_rs::WINDOWS_1252),
        default_font: None,
        associated_default: None,
        restored_font: None,
        defined: BTreeMap::new(),
    };
    // The depth of the font table's group while inside it.
    let mut font_table = None;
    let mut text = RtfText::default();
    let mut stack = vec![Group {
        skip: false,
        unicode_skip: 1,
        font: None,
        associated_font: None,
        associated: false,
        cchs: false,
        hidden: false,
        at_start: false,
        defaults: false,
    }];
    let mut to_skip = 0u32;
    let mut index = 0;
    while index < input.len() {
        if index > 0 && stack.len() == 1 {
            if input[index..]
                .iter()
                .all(|byte| *byte == 0 || byte.is_ascii_whitespace())
            {
                break;
            }
            return Err("rtf_groups");
        }
        let byte = input[index];
        let depth = stack.len();
        let group = stack.last_mut().ok_or("rtf_groups")?;
        let code = fonts.group_code(group);
        match byte {
            b'{' | b'}' => {
                text.flush(code)?;
                to_skip = 0;
                index += 1;
                if byte == b'{' {
                    let group = Group {
                        at_start: true,
                        ..*group
                    };
                    stack.push(group);
                } else {
                    stack.pop();
                    if font_table.is_some_and(|table| stack.len() < table) {
                        font_table = None;
                    }
                }
            }
            b'\\' => {
                let (word, number, next) = rtf::read_control(input, index).ok_or("rtf_control")?;
                index = next;
                let at_start = std::mem::take(&mut group.at_start);
                if word == "bin" {
                    // Raw bytes that can hold anything, braces included.
                    let length = usize::try_from(number.ok_or("rtf_control")?);
                    index = length
                        .ok()
                        .and_then(|length| index.checked_add(length))
                        .filter(|end| *end <= input.len())
                        .ok_or("rtf_control")?;
                }
                // A `\uN` character's fallback: an escaped byte, binary data
                // or a control that stands for a character counts as one
                // character; any other control ends the fallback.
                if to_skip > 0 {
                    if matches!(word.as_str(), "'" | "bin") || control_character(&word).is_some() {
                        to_skip -= 1;
                        continue;
                    }
                    to_skip = 0;
                }
                if word == "'" {
                    if !group.skip && !group.hidden {
                        text.bytes.push(
                            u8::try_from(number.ok_or("rtf_control")?)
                                .map_err(|_| "rtf_control")?,
                        );
                    }
                    continue;
                }
                text.flush(code)?;
                match word.as_str() {
                    // The HTML an encapsulating document holds is not
                    // recovered, so its RTF text is not the body either.
                    "fromhtml" => return Err("rtf_fromhtml_unrecovered"),
                    // Alternative ANSI and Unicode text (`\upr`) is not
                    // followed, nor a character set that `\plain` would
                    // restore from `\defchp`.
                    "upr" => return Err("rtf_formatting_unsupported"),
                    "defchp" => {
                        group.skip = true;
                        group.defaults = true;
                    }
                    "cchs" if group.defaults => return Err("rtf_formatting_unsupported"),
                    "f" if group.defaults => fonts.restored_font = number,
                    // A destination starts its group: a reader may skip one
                    // elsewhere or read what follows it.
                    "*" if !at_start => return Err("rtf_destination"),
                    "*" => {
                        group.skip = true;
                        group.at_start = true;
                    }
                    destination
                        if !at_start
                            && (destination == "fonttbl"
                                || SKIPPED_DESTINATIONS.contains(&destination)) =>
                    {
                        return Err("rtf_destination")
                    }
                    "ansicpg" if !group.skip => {
                        fonts.document = code_page(number.ok_or("rtf_control")?)
                    }
                    "mac" if !group.skip => fonts.document = Some(encoding_rs::MACINTOSH),
                    "pc" | "pca" if !group.skip => fonts.document = None,
                    "deff" if !group.skip => fonts.default_font = number,
                    "adeff" if !group.skip => fonts.associated_default = number,
                    // A font table a reader may or may not read (`{\*\fonttbl`,
                    // or one inside another destination) decodes nothing.
                    "fonttbl" if group.skip => return Err("rtf_font_table"),
                    "fonttbl" => {
                        group.skip = true;
                        font_table = Some(depth);
                    }
                    "f" if font_table.is_some() => {
                        let font = number.ok_or("rtf_control")?;
                        group.font = Some(font);
                        fonts
                            .defined
                            .entry(font)
                            .and_modify(|definition| definition.twice = true)
                            .or_default();
                    }
                    "fcharset" | "cpg" if font_table.is_some() => {
                        let value = number.ok_or("rtf_control")?;
                        let font = group.font.ok_or("rtf_control")?;
                        let definition = fonts.defined.entry(font).or_default();
                        let field = if word == "cpg" {
                            &mut definition.code_page
                        } else {
                            &mut definition.charset
                        };
                        let twice = field.replace(value).is_some();
                        definition.twice |= twice;
                    }
                    "f" => group.font = number,
                    "af" => group.associated_font = number,
                    "dbch" | "hich" | "rtlch" => group.associated = true,
                    "loch" | "ltrch" => group.associated = false,
                    "cchs" => group.cchs = true,
                    "v" | "deleted" => group.hidden = number != Some(0),
                    "plain" => {
                        group.font = None;
                        group.associated_font = None;
                        group.associated = false;
                        // Where `\defchp`'s font decodes differently from the
                        // default, which one applies now is not settled.
                        group.cchs = fonts
                            .restored_font
                            .is_some_and(|font| fonts.code(Some(font)) != fonts.code(None));
                        group.hidden = false;
                    }
                    "uc" => {
                        group.unicode_skip = u32::try_from(number.ok_or("rtf_control")?)
                            .map_err(|_| "rtf_control")?
                    }
                    "u" if !group.skip => {
                        let value = number.ok_or("rtf_control")?;
                        let unit = match value {
                            -32768..=-1 => value + 65536,
                            0..=65535 => value,
                            _ => return Err("rtf_control"),
                        };
                        if !group.hidden {
                            text.push_unit(u16::try_from(unit).map_err(|_| "rtf_control")?)?;
                        }
                        to_skip = group.unicode_skip;
                    }
                    word if !group.skip => {
                        if SKIPPED_DESTINATIONS.contains(&word) {
                            group.skip = true;
                        } else if let Some(character) = control_character(word) {
                            if !group.hidden {
                                text.push(character)?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            // NUL is never RTF text.
            b'\r' | b'\n' | 0 => index += 1,
            _ => {
                index += 1;
                group.at_start = false;
                if to_skip > 0 {
                    to_skip -= 1;
                } else if !group.skip && !group.hidden {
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
        "par" | "line" | "sect" | "page" | "row" | "\r" | "\n" => '\n',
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
    fn rtf_is_read_to_the_end_of_its_document_group() {
        assert_eq!(rtf_to_text(b"{\\rtf1 a\\par }\0").as_deref(), Ok("a"));
        assert_eq!(rtf_to_text(b"{\\rtf1 a} \r\n\0\0").as_deref(), Ok("a"));
        for value in [&b"{\\rtf1 a}{b}"[..], b"{\\rtf1 a}b", b"", b" {\\rtf1 a}"] {
            assert_eq!(rtf_to_text(value), Err("rtf_groups"));
        }
    }

    #[test]
    fn rtf_text_is_refused_where_it_is_not_the_body() {
        // An HTML-encapsulating document whose HTML was not recovered.
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansi\ansicpg1252\fromhtml1{\fonttbl{\f0\fcharset204 X;}}Hello\htmlrtf RTFONLY\htmlrtf0}"),
            Err("rtf_fromhtml_unrecovered")
        );
        // Symbol glyphs: only the bullet and the space are read.
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansi{\fonttbl{\f0\fcharset0 A;}{\f2\fcharset2 Symbol;}}{\pntext\f2\'b7\tab}Item}").as_deref(),
            Ok("\u{2022}\tItem")
        );
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansi{\fonttbl{\f0\fcharset0 A;}{\f2\fcharset2 Symbol;}}{\f2 a}}"),
            Err("rtf_symbol_font")
        );
        // A font table a reader may skip or read.
        assert_eq!(
            rtf_to_text(br"{\rtf1\ansi{\*\fonttbl{\f0\fcharset204 C;}}\'cf}"),
            Err("rtf_font_table")
        );
    }

    #[test]
    fn rtf_text_outlook_does_not_show_is_dropped_or_refused() {
        let text = |value: &[u8]| rtf_to_text(value);
        // Hidden and deleted text.
        assert_eq!(
            text(br"{\rtf1 visible{\v hidden}x\v y\v0 z}").as_deref(),
            Ok("visiblexz")
        );
        assert_eq!(
            text(br"{\rtf1 a{\deleted gone\u8364?}b\deleted c\plain d}").as_deref(),
            Ok("abd")
        );
        // Footnotes, NULs, and a `\bin` that is a `\uN` fallback.
        assert_eq!(text(b"{\\rtf1 a{\\footnote fn}b\0c}").as_deref(), Ok("abc"));
        assert_eq!(
            text(br"{\rtf1\uc1 \u8364\bin3 abc x}").as_deref(),
            Ok("\u{20ac} x")
        );
        assert_eq!(text(br"{\rtf1\uc-1 a}"), Err("rtf_control"));
        // Any other control ends a fallback, and is read.
        assert_eq!(
            text(br"{\rtf1\uc1\u65\fromhtml1 x}"),
            Err("rtf_fromhtml_unrecovered")
        );
        assert_eq!(
            text(br"{\rtf1\uc1\u65\*\generator SECRET;}"),
            Err("rtf_destination")
        );
        assert_eq!(text(br"{\rtf1\uc1\u65\b ?}").as_deref(), Ok("A?"));
        assert_eq!(text(br"{\rtf1 a\bin b}"), Err("rtf_control"));
        // `\defchp`'s font matters only where it decodes differently.
        let restored = |charset: &str| {
            let rtf = format!("{{\\rtf1\\ansi\\deff0{{\\fonttbl{{\\f0 A;}}{{\\f1\\fcharset{charset} B;}}}}{{\\*\\defchp\\f1}}\\plain \\'e9}}");
            rtf_to_text(rtf.as_bytes())
        };
        assert_eq!(restored("0").as_deref(), Ok("\u{e9}"));
        assert_eq!(restored("204"), Err("rtf_code_page_unsupported"));
        // Alternative text and a restored character set are not followed.
        assert_eq!(
            text(br"{\rtf1 {\upr{?}{\*\ud{caf\u233?}}}}"),
            Err("rtf_formatting_unsupported")
        );
        assert_eq!(
            text(br"{\rtf1{\*\defchp\cchs1}\plain a}"),
            Err("rtf_formatting_unsupported")
        );
        // A destination after the start of its group, as #708 refuses.
        for value in [
            &br"{\rtf1 a{\b x\info y}z}"[..],
            br"{\rtf1 a{x\*\generator y}z}",
            br"{\rtf1 a\info y}",
        ] {
            assert_eq!(
                text(value),
                Err("rtf_destination"),
                "{}",
                String::from_utf8_lossy(value)
            );
        }
        // A character set outside the fonts leaves only ASCII certain.
        assert_eq!(text(br"{\rtf1 a{\cchs1 x}z}").as_deref(), Ok("axz"));
        assert_eq!(
            text(br"{\rtf1 a{\cchs204 \'cf}z}"),
            Err("rtf_code_page_unsupported")
        );
    }

    #[test]
    fn rtf_fonts_name_their_code_pages() {
        let text = |value: &[u8]| rtf_to_text(value);
        // `\fcharset0` is Windows-1252, not the document's code page.
        assert_eq!(
            text(br"{\rtf1\ansi\ansicpg1251{\fonttbl{\f0\fcharset0 Arial;}}\f0 \'cf}"),
            Err("rtf_code_page_unsupported")
        );
        assert_eq!(
            text(br"{\rtf1\ansi\ansicpg1251{\fonttbl{\f0 Arial;}}\f0 \'cf}").as_deref(),
            Ok("\u{41f}")
        );
        // `\cpg`, alone or agreeing with `\fcharset`; disagreeing, only ASCII.
        assert_eq!(
            text(br"{\rtf1\ansi{\fonttbl{\f0\cpg1251 A;}}\f0\'cf}").as_deref(),
            Ok("\u{41f}")
        );
        assert_eq!(
            text(br"{\rtf1\ansi{\fonttbl{\f0\fcharset204\cpg1251 A;}}\f0\'cf}").as_deref(),
            Ok("\u{41f}")
        );
        assert_eq!(
            text(br"{\rtf1\ansi{\fonttbl{\f0\fcharset0\cpg1251 A;}}\f0\'cf}"),
            Err("rtf_code_page_unsupported")
        );
        // With no `\deff`, the default font is font 0.
        assert_eq!(
            text(br"{\rtf1\ansi{\fonttbl{\f0\fcharset204 Arial;}}\'cf\'f0}").as_deref(),
            Ok("\u{41f}\u{440}")
        );
        // Document controls in a skipped destination change nothing.
        assert_eq!(
            text(br"{\rtf1\ansi\ansicpg1252{\*\generator \ansicpg1251\deff1;}\'e9}").as_deref(),
            Ok("\u{e9}")
        );
        // An associated font that differs leaves only ASCII certain.
        let associated = br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset0 A;}{\f1\fcharset128 J;}}\f0\dbch\af1 \'82\'a0}";
        assert_eq!(text(associated), Err("rtf_code_page_unsupported"));
        assert_eq!(
            text(br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset0 A;}{\f1\fcharset128 J;}}\f0\dbch\af1\loch caf\'e9}").as_deref(),
            Ok("caf\u{e9}")
        );
        // A font given twice, or a Symbol font with a code page.
        for value in [
            &br"{\rtf1\ansi{\fonttbl{\f0\fcharset0 A;}{\f0\fcharset204 B;}}\f0 a}"[..],
            br"{\rtf1\ansi{\fonttbl{\f0\fcharset0\fcharset204 A;}}\f0 a}",
            br"{\rtf1\ansi{\fonttbl{\f0\fcharset2\cpg1252 S;}}\f0 \'b7}",
        ] {
            assert_eq!(
                text(value),
                Err("rtf_code_page_unsupported"),
                "{}",
                String::from_utf8_lossy(value)
            );
        }
        // Mac and PC code pages.
        assert_eq!(text(br"{\rtf1\mac \'8e}").as_deref(), Ok("\u{e9}"));
        assert_eq!(text(br"{\rtf1\pc \'82}"), Err("rtf_code_page_unsupported"));
    }

    #[test]
    fn rtf_unicode_fallbacks_binary_and_hidden_destinations() {
        let text = |value: &[u8]| rtf_to_text(value);
        // A fallback that is a control symbol or word is skipped whole.
        assert_eq!(
            text(br"{\rtf1 a\uc1\u8212\emdash b}").as_deref(),
            Ok("a\u{2014}b")
        );
        assert_eq!(text(br"{\rtf1 a\uc1\u123\{b}").as_deref(), Ok("a{b"));
        assert_eq!(
            text(br"{\rtf1\uc2\u8364\'80\'80x}").as_deref(),
            Ok("\u{20ac}x")
        );
        assert_eq!(text(br"{\rtf1\uc0\u8364 x}").as_deref(), Ok("\u{20ac}x"));
        assert_eq!(text(br"{\rtf1\u-40000?}"), Err("rtf_control"));
        // A backslash before a line break is a paragraph.
        assert_eq!(text(b"{\\rtf1 a\\\nb}").as_deref(), Ok("a\r\nb"));
        // Binary data, bookmarks and index entries are not text.
        assert_eq!(text(br"{\rtf1 a\bin3 }{xb}").as_deref(), Ok("ab"));
        assert_eq!(
            text(br"{\rtf1 {\bkmkstart X}a{\bkmkend X}{\xe idx}{\tc toc}{\revtbl {Author;}}}")
                .as_deref(),
            Ok("a")
        );
    }

    #[test]
    fn html_charsets_come_from_storage_a_bom_or_a_meta_tag() {
        let windows = "<meta charset=\"windows-1252\"><p>caf\u{e9}";
        // The HTML string properties are already UTF-8.
        assert_eq!(
            decode_html(windows.as_bytes(), Some("utf-8")).as_deref(),
            Ok(windows)
        );
        assert_eq!(
            decode_html(b"<p>\xff", Some("utf-8")),
            Err("html_undecodable")
        );
        // A `<meta>` charset, with spaces, in `content`.
        let declared = b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset = windows-1252\"><p>caf\xe9";
        assert!(decode_html(declared, None).unwrap().ends_with("caf\u{e9}"));
        // Not one in a comment or in text.
        let commented =
            b"<!-- <meta charset=\"windows-1252\"> --><meta charset=\"utf-8\"><p>caf\xc3\xa9";
        assert!(decode_html(commented, None).unwrap().ends_with("caf\u{e9}"));
        assert_eq!(
            decode_html(b"<p>charset=windows-1252 caf\xc3\xa9", None).as_deref(),
            Ok("<p>charset=windows-1252 caf\u{e9}")
        );
        assert_eq!(
            decode_html(b"<meta charset=\"x-unknown\"><p>a", None),
            Err("html_charset_unsupported")
        );
        assert_eq!(
            decode_html(b"<meta charset=\"utf-8\"><p>\xff", None),
            Err("html_undecodable")
        );
        // A BOM on stored UTF-8 is not text; `charset` only as a whole name.
        assert_eq!(
            decode_html(b"\xef\xbb\xbf<p>Hi", Some("utf-8")).as_deref(),
            Ok("<p>Hi")
        );
        let suffixed = b"<meta data-charset=\"foo\" charset=\"windows-1252\"><p>caf\xe9";
        assert!(decode_html(suffixed, None).unwrap().ends_with("caf\u{e9}"));
        // A byte order mark; a UTF-16 label in ASCII-readable bytes is UTF-8.
        let utf16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain("<p>hi".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_html(&utf16, None).as_deref(), Ok("<p>hi"));
        assert_eq!(
            decode_html(b"<meta charset=\"utf-16\"><p>caf\xc3\xa9", None).as_deref(),
            Ok("<meta charset=\"utf-16\"><p>caf\u{e9}")
        );
    }

    #[test]
    fn html_entities_and_raw_text() {
        assert_eq!(
            html_to_text("Don&rsquo;t &copy; &mdash; &#150; &#0; &#x110000; &#99999999999; &Eacute;&eacute; &bogus; &#x;"),
            "Don\u{2019}t \u{a9} \u{2014} \u{2013} \u{fffd} \u{fffd} \u{fffd} \u{c9}\u{e9} &bogus; &#x;"
        );
        // A comment marker in a script does not hide what follows it.
        assert_eq!(html_to_text("<script>var a='<!--';</script>After"), "After");
        assert_eq!(html_to_text("<style>a>b{}</STYLE >After"), "After");
        assert_eq!(html_to_text("<title>open"), "");
        // Only the element's own closing tag ends it, in the head too.
        assert_eq!(
            html_to_text("<script>var s = \"</scripture>\";</script>Hello"),
            "Hello"
        );
        assert_eq!(
            html_to_text("<head><style>/* <body> */</style></head><body>Hello</body>"),
            "Hello"
        );
        assert_eq!(
            html_to_text("<head><script>var s = \"</head>\";</script></head><body>Hello</body>"),
            "Hello"
        );
    }

    #[test]
    fn derived_bodies_are_bounded() {
        assert_eq!(bounded(String::new()), Err("derived_body_empty"));
        assert_eq!(
            bounded("x".repeat(MAX_DERIVED_BYTES + 1)),
            Err("derived_body_too_large")
        );
        assert_eq!(
            bounded("x".repeat(MAX_DERIVED_BYTES)).map(|bytes| bytes.len()),
            Ok(MAX_DERIVED_BYTES)
        );
    }

    #[test]
    fn undecodable_html_gives_way_to_rtf() {
        let latin = b"<p>caf\xe9</p>".to_vec();
        let payloads = [
            body_payload("fallback", "html", latin.clone(), None),
            body_payload("fallback", "rtf", br"{\rtf1\ansi Plain}".to_vec(), None),
            body_payload("neither", "html", latin, None),
            body_payload("neither", "rtf", b"not rtf".to_vec(), None),
            body_payload("invalid", "rtf", b"not rtf".to_vec(), None),
        ];
        let records = body_representations(["fallback", "neither", "invalid"], &payloads, |_| {
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        let text = |key: &str| {
            records
                .iter()
                .find(|record| record.message_key == key && record.representation == "text")
                .unwrap()
        };
        assert_eq!(
            text("fallback").transformation.as_deref(),
            Some("rtf_to_text_v1")
        );
        assert_eq!(
            text("neither").status,
            "not_derived; reason=html_charset_unknown"
        );
        assert_eq!(text("invalid").status, "not_derived; reason=rtf_invalid");
    }

    #[test]
    fn an_empty_stored_body_counts_as_absent() {
        let payloads = [
            body_payload("empty", "text", Vec::new(), Some("utf-8")),
            body_payload("empty", "html", b"<p>Hi</p>".to_vec(), Some("utf-8")),
        ];
        let records = body_representations(["empty"], &payloads, |_| {
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        assert_eq!(records[0].coverage, DERIVED_REPRESENTATION_AVAILABLE);
        assert_eq!(
            records[0].transformation.as_deref(),
            Some("html_to_text_v1")
        );
    }

    #[test]
    fn unrecovered_fromhtml_gives_neither_html_nor_rtf_text() {
        let payloads = [body_payload(
            "cyrillic",
            "rtf",
            br"{\rtf1\ansi\ansicpg1252\fromhtml1{\fonttbl{\f0\fcharset204 X;}}{\*\htmltag <b>}Hello\htmlrtf RTFONLY\htmlrtf0}".to_vec(),
            None,
        )];
        let records = body_representations(["cyrillic"], &payloads, |_| {
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        assert_eq!(
            records[..2]
                .iter()
                .map(|record| record.status.as_str())
                .collect::<Vec<_>>(),
            ["not_derived; reason=rtf_fromhtml_unrecovered"; 2]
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
            "\u{feff}<p>Wrapped</p>"
        );
        assert_eq!(
            texts["bodies/derived/rtf-html.rtf_fromhtml_to_text_v1.txt"],
            "Wrapped"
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
