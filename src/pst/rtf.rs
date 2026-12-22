use std::collections::{HashMap, HashSet};

const LZFU_MAGIC: u32 = 0x7546_5a4c;
const MELA_MAGIC: u32 = 0x414c_454d;
const MAX_RTF_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const INITIAL_DICTIONARY: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtfValidation {
    pub status: String,
    pub decoded: Option<Vec<u8>>,
    pub recovered_html: Option<String>,
}

pub fn validate(input: &[u8]) -> RtfValidation {
    let (decoded, status) = if input.starts_with(b"{\\rtf") {
        if balanced_groups(input) {
            (Some(input.to_vec()), "rtf_valid_direct")
        } else {
            (None, "rtf_invalid_unbalanced_groups")
        }
    } else {
        match decompress_rtf(input) {
            Some(value) if value.starts_with(b"{\\rtf") && balanced_groups(&value) => {
                (Some(value), "rtf_valid_lzfu")
            }
            Some(_) => (None, "rtf_invalid_decoded_magic"),
            None => (None, "rtf_invalid_header_crc_size_or_budget"),
        }
    };

    let recovered_html = decoded.as_deref().and_then(recover_fromhtml);
    let status = match (status, recovered_html.is_some()) {
        ("rtf_valid_direct", true) => "rtf_valid_direct; html_recovered_fromhtml1",
        ("rtf_valid_lzfu", true) => "rtf_valid_lzfu; html_recovered_fromhtml1",
        (value, _) => value,
    };
    RtfValidation {
        status: status.to_string(),
        decoded,
        recovered_html,
    }
}

/// The RTF in a `PidTagRtfCompressed` value ([MS-OXRTFCP]), or `None` when
/// its sizes, checksum or content disagree.
pub fn decompress_rtf(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < 16 {
        return None;
    }
    let compressed_size = read_u32(input, 0)? as usize;
    let raw_size = read_u32(input, 4)? as usize;
    let magic = read_u32(input, 8)?;
    let expected_crc = read_u32(input, 12)?;
    if compressed_size.checked_add(4)? != input.len() || raw_size > MAX_RTF_OUTPUT_BYTES {
        return None;
    }
    let payload = input.get(16..)?;
    match magic {
        MELA_MAGIC => {
            // RAWSIZE is the content's size. Some producers, such as the one
            // behind `sample.pst`, repeat COMPSIZE there, 12 bytes more. A
            // reader ignores the CRC of uncompressed RTF ([MS-OXRTFCP] 2.2.3.1).
            if raw_size != payload.len() && raw_size != compressed_size {
                return None;
            }
            Some(payload.to_vec())
        }
        LZFU_MAGIC => {
            if checksum(payload) != expected_crc {
                return None;
            }
            decompress_lzfu(payload, raw_size)
        }
        _ => None,
    }
}

/// The content up to the end marker, a dictionary reference to the current
/// write position ([MS-OXRTFCP] 2.2.3.2). It must be exactly `raw_size` bytes.
fn decompress_lzfu(input: &[u8], raw_size: usize) -> Option<Vec<u8>> {
    if raw_size > MAX_RTF_OUTPUT_BYTES || INITIAL_DICTIONARY.len() > 4096 {
        return None;
    }
    let mut dictionary = [0u8; 4096];
    dictionary[..INITIAL_DICTIONARY.len()].copy_from_slice(INITIAL_DICTIONARY);
    let mut dictionary_position = INITIAL_DICTIONARY.len();
    let mut output = Vec::with_capacity(raw_size);
    let mut input_position = 0usize;
    loop {
        let flags = *input.get(input_position)?;
        input_position += 1;
        for bit in 0..8 {
            if flags & (1 << bit) == 0 {
                let value = *input.get(input_position)?;
                input_position += 1;
                if output.len() == raw_size {
                    return None;
                }
                output.push(value);
                dictionary[dictionary_position & 0x0fff] = value;
                dictionary_position = (dictionary_position + 1) & 0x0fff;
            } else {
                let first = *input.get(input_position)? as usize;
                let second = *input.get(input_position + 1)? as usize;
                input_position += 2;
                let mut reference = (first << 4) | (second >> 4);
                if reference == dictionary_position {
                    return (output.len() == raw_size).then_some(output);
                }
                let length = (second & 0x0f) + 2;
                if output.len() + length > raw_size {
                    return None;
                }
                for _ in 0..length {
                    // Until the dictionary wraps, only its first slots are
                    // written; a reference past them names nothing.
                    let written = INITIAL_DICTIONARY.len() + output.len();
                    if written < 4096 && reference & 0x0fff >= written {
                        return None;
                    }
                    let value = dictionary[reference & 0x0fff];
                    reference = (reference + 1) & 0x0fff;
                    output.push(value);
                    dictionary[dictionary_position & 0x0fff] = value;
                    dictionary_position = (dictionary_position + 1) & 0x0fff;
                }
            }
        }
    }
}

/// Whether every RTF group closes. `\{`, `\}` and `\\` are text, and the
/// bytes of `\binN` are data, not groups.
fn balanced_groups(input: &[u8]) -> bool {
    let mut depth = 0usize;
    let mut index = 0usize;
    while let Some(byte) = input.get(index) {
        index += 1;
        match byte {
            b'\\' => {
                let Some((word, number, next)) = read_control(input, index - 1) else {
                    return false;
                };
                index = next;
                if word == "bin" {
                    let Some(end) = number
                        .and_then(|count| usize::try_from(count).ok())
                        .and_then(|count| index.checked_add(count))
                        .filter(|end| *end <= input.len())
                    else {
                        return false;
                    };
                    index = end;
                }
            }
            b'{' => depth = depth.saturating_add(1),
            b'}' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    depth == 0
}

#[derive(Clone, Copy)]
struct HtmlState {
    /// Inside a destination whose text is never HTML.
    skip: bool,
    /// `\htmlrtf` is on: RTF-only content, until `\htmlrtf0`.
    htmlrtf: bool,
    /// Just after a group's `\*`: the next token must name its destination.
    ignorable: bool,
    /// Nothing but line breaks since the group's `{`.
    group_start: bool,
    /// Inside a `{\*\htmltag` destination, whose escapes use the header's
    /// code page and whose other control words are ignored
    /// ([MS-OXRTFEX] 2.2.3.2).
    htmltag: bool,
    /// Inside the font table, whose fonts' code pages are noted.
    fonttbl: bool,
    /// Inside the stylesheet, whose styles' fonts are noted.
    stylesheet: bool,
    /// The font `\fN` selected, if any; otherwise the default font. Whether
    /// formatting in `\htmlrtf` content applies is not settled, so `font`
    /// follows every `\fN` and `\plain`, and `visible_font` only those in
    /// visible content; text is shown in both.
    font: Option<i32>,
    visible_font: Option<i32>,
}

/// Destinations whose text is never HTML.
const SKIP_DESTINATIONS: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "generator",
    // Index and table-of-contents entries.
    "xe",
    "tc",
];

/// The control words [MS-OXRTFEX] 2.1.3.1.4.2 gives a meaning in an HTML
/// tag, with the structural `\*` and `\htmltag`; any other is ignored there.
const HTMLTAG_CONTROLS: &[&str] = &[
    "*",
    "htmltag",
    "par",
    "\r",
    "\n",
    "tab",
    "{",
    "}",
    "\\",
    "lquote",
    "rquote",
    "ldblquote",
    "rdblquote",
    "bullet",
    "endash",
    "emdash",
    "~",
    "_",
    "'",
    "u",
    "uc",
];

/// What an HTML-encapsulating document's header says.
struct FromHtmlHeader {
    /// The document code page is an explicit `\ansicpg1252`.
    cp1252: bool,
    /// `\deffN` and `\adeffN`, the default and default associated fonts.
    deff: Option<i32>,
    adeff: Option<i32>,
    /// Where the header's control words end.
    end: usize,
}

/// The RTF header of an HTML-encapsulating document ([MS-OXRTFEX] 2.1.3.1.1),
/// if it starts `{\rtf1`, one of its first ten tokens is exactly
/// `\fromhtml1` and none is `\fromtext`, all before the first group, text or
/// binary data, and it names each default font at most once.
fn fromhtml_header(input: &[u8]) -> Option<FromHtmlHeader> {
    if input.first() != Some(&b'{') {
        return None;
    }
    let (_, _, mut index) = read_control(input, 1)?;
    if input.get(1..index)?.trim_ascii_end() != b"\\rtf1" {
        return None;
    }
    // `{` and `\rtf1` are the first two tokens.
    let (mut fromhtml, mut cp1252, mut tokens) = (false, None, 2usize);
    let (mut deff, mut adeff) = (None, None);
    while let Some(byte) = input.get(index) {
        match byte {
            // Only control words; an escaped character is text.
            b'\\' if input.get(index + 1).is_some_and(u8::is_ascii_alphabetic) => {
                let (word, number, next) = read_control(input, index)?;
                if word == "bin" {
                    break;
                }
                tokens += 1;
                match word.as_str() {
                    // Any other `\fromhtml` token makes the marker unclear.
                    "fromhtml"
                        if !fromhtml
                            && tokens <= 10
                            && input.get(index..next)?.trim_ascii_end() == b"\\fromhtml1" =>
                    {
                        fromhtml = true
                    }
                    "fromhtml" => return None,
                    "fromtext" => return None,
                    // Only an explicit `\ansicpg1252` is Windows-1252; any
                    // other code page, even beside it, rules it out.
                    "ansicpg" => cp1252 = Some(cp1252 != Some(false) && number == Some(1252)),
                    "mac" | "pc" | "pca" => cp1252 = Some(false),
                    "deff" if deff.is_none() => deff = Some(number?),
                    "adeff" if adeff.is_none() => adeff = Some(number?),
                    "deff" | "adeff" => return None,
                    _ => {}
                }
                index = next;
            }
            b'\r' | b'\n' => index += 1,
            _ => break,
        }
    }
    fromhtml.then_some(FromHtmlHeader {
        cp1252: cp1252 == Some(true),
        deff,
        adeff,
        end: index,
    })
}

/// What a document says about its fonts, to check that text outside HTML
/// tags is in Windows-1252: that is, in the current font's code page
/// ([MS-OXRTFEX] 2.2.3.2).
///
/// Only the current font (`\fN`, `\plain`) is tracked. Everything else that
/// can choose a font for text (default and associated default fonts,
/// associated fonts, styles and style-sheet defaults) is not, so every font
/// it names must be ANSI; and every font the table defines must be ANSI or
/// a Symbol font, which text must then never be shown in.
#[derive(Default)]
struct FontUse {
    /// Each font-table font's `\fcharsetN` and `\cpgN`, and whether any of
    /// them is given twice.
    defined: HashMap<i32, (Option<i32>, Option<i32>, bool)>,
    /// The font-table entry being read.
    entry: Option<i32>,
    /// The fonts text is shown in; `None` is the default font.
    shown: HashSet<Option<i32>>,
    /// Fonts named by `\afN`, a style or a style-sheet default.
    untracked: HashSet<i32>,
}

impl FontUse {
    fn define(&mut self, font: i32) {
        self.entry = Some(font);
        self.defined
            .entry(font)
            .and_modify(|(_, _, twice)| *twice = true)
            .or_insert((None, None, false));
    }

    /// Note the entry's `\fcharset` (`code_page` false) or `\cpg`.
    fn describe(&mut self, code_page: bool, value: Option<i32>) -> Option<()> {
        let (charset, cpg, twice) = self.defined.get_mut(&self.entry?)?;
        let field = if code_page { cpg } else { charset };
        *twice |= field.is_some();
        *field = Some(value.unwrap_or(-1));
        Some(())
    }

    /// A font is ANSI when defined once and everything it says agrees: an
    /// ANSI (0) or no `\fcharset`, and a `\cpg1252` or no `\cpg`. Which of
    /// the two wins when they disagree is not settled, so neither does.
    fn ansi(&self, font: i32) -> bool {
        matches!(
            self.defined.get(&font),
            Some((None | Some(0), None | Some(1252), false))
        )
    }

    /// A Symbol font: `\fcharset2`, no `\cpg`, defined once.
    fn symbol(&self, font: i32) -> bool {
        matches!(self.defined.get(&font), Some((Some(2), None, false)))
    }

    /// Whether the document's text can only be Windows-1252 (see
    /// [`FontUse`]). With no `\deff` or `\adeff`, a default font is font 0
    /// if the table defines one. With no table, the header's code page
    /// applies; a table without the default fonts recovers nothing, since
    /// which font a reader then uses is not settled.
    fn all_ansi(&self, header: &FromHtmlHeader) -> bool {
        let zero = self.defined.contains_key(&0).then_some(0);
        let default = header.deff.or(zero);
        if !self.defined.is_empty() && (default.is_none() || header.adeff.or(zero).is_none()) {
            return false;
        }
        let defined = self
            .defined
            .keys()
            .all(|font| self.ansi(*font) || self.symbol(*font));
        defined
            && self
                .shown
                .iter()
                .filter_map(|font| font.or(default))
                .chain(self.untracked.iter().copied())
                .chain(default)
                .chain(header.adeff.or(zero))
                .all(|font| self.ansi(font))
    }
}

fn recover_fromhtml(input: &[u8]) -> Option<String> {
    // Escaped bytes are read as Windows-1252 only, so another code page
    // recovers nothing rather than the wrong characters.
    let header = fromhtml_header(input)?;
    let cp1252 = header.cp1252;
    let mut output = String::new();
    let mut stack = vec![HtmlState {
        skip: false,
        htmlrtf: false,
        ignorable: false,
        group_start: false,
        htmltag: false,
        fonttbl: false,
        stylesheet: false,
        font: None,
        visible_font: None,
    }];
    let mut fonts = FontUse::default();
    let mut index = 0usize;
    while index < input.len() {
        if index > 0 && stack.len() == 1 {
            // Nothing but white space follows the document's group.
            if input[index..]
                .iter()
                .all(|byte| byte.is_ascii_whitespace() || *byte == 0)
            {
                break;
            }
            return None;
        }
        match input[index] {
            b'{' => {
                let parent = stack.last_mut()?;
                if parent.ignorable {
                    return None;
                }
                // The enclosing group is past its start once it holds a group.
                parent.group_start = false;
                let mut state = *parent;
                state.group_start = true;
                stack.push(state);
                index += 1;
            }
            b'}' => {
                if stack.len() == 1 || stack.last()?.ignorable {
                    return None;
                }
                // A font-table entry ends with its group.
                if stack.pop()?.fonttbl {
                    fonts.entry = None;
                }
                index += 1;
            }
            b'\\' => {
                let (word, number, next) = read_control(input, index)?;
                let at = index;
                index = next;
                // The document's group is 2 deep, its font table 3 and the
                // table's entries 4.
                let depth = stack.len();
                let state = stack.last_mut()?;
                let group_start = std::mem::take(&mut state.group_start);
                if std::mem::take(&mut state.ignorable) {
                    // `{\*` names its destination at once: a tag ends
                    // RTF-only content, but not a destination that is never
                    // HTML; any other destination is skipped.
                    match word.as_str() {
                        "htmltag" => {
                            state.htmlrtf = false;
                            state.htmltag = true;
                        }
                        "bin" => return None,
                        // The default character formatting `\plain` restores,
                        // and a character set outside the fonts.
                        "defchp" | "cchs" => return None,
                        // A reader that knows these reads them all the same,
                        // so fonts are defined only by the document's own.
                        "fonttbl" | "stylesheet" => return None,
                        // Character, section and table styles are `{\*\cs`,
                        // `{\*\ds` and `{\*\ts` groups in the style sheet, so
                        // their fonts are still collected.
                        destination
                            if destination.starts_with(|c: char| c.is_ascii_alphabetic()) =>
                        {
                            state.skip = true;
                            state.fonttbl = false;
                        }
                        _ => return None,
                    }
                    continue;
                }
                if word == "bin" {
                    // Binary data, never text or controls.
                    index = index.checked_add(usize::try_from(number?).ok()?)?;
                    if index > input.len() {
                        return None;
                    }
                    continue;
                }
                // In a tag, other control words are ignored; `\upr` and a
                // destination still hide their text.
                if state.htmltag
                    && !HTMLTAG_CONTROLS.contains(&word.as_str())
                    && word != "upr"
                    && !SKIP_DESTINATIONS.contains(&word.as_str())
                {
                    continue;
                }
                let text = !state.skip && !state.htmlrtf;
                match word.as_str() {
                    // Fonts are defined directly in the font table, in an
                    // entry or its own group, never a group within that.
                    "f" | "fcharset" | "cpg" if state.fonttbl && depth > 4 => return None,
                    "f" if state.fonttbl => fonts.define(number?),
                    "fcharset" if state.fonttbl => fonts.describe(false, number)?,
                    "cpg" if state.fonttbl => fonts.describe(true, number)?,
                    "f" | "af" if state.stylesheet => {
                        fonts.untracked.insert(number?);
                    }
                    "stshfdbch" | "stshfloch" | "stshfhich" | "stshfbi" => {
                        fonts.untracked.insert(number?);
                    }
                    // The default fonts and code page are the header's alone.
                    "deff" | "adeff" | "ansi" | "ansicpg" | "mac" | "pc" | "pca"
                        if at >= header.end =>
                    {
                        return None
                    }
                    // The current font, under both readings of RTF-only
                    // content.
                    "f" | "plain" if !state.skip => {
                        let font = if word == "f" { Some(number?) } else { None };
                        state.font = font;
                        if text {
                            state.visible_font = font;
                        }
                    }
                    "af" if !state.skip => {
                        fonts.untracked.insert(number?);
                    }
                    // The default character formatting, starred or not, and
                    // a character set that bypasses the fonts.
                    "defchp" | "cchs" => return None,
                    // `\*` marks a destination only at the start of a group.
                    "*" if !group_start => return None,
                    "*" => state.ignorable = true,
                    // `\htmltag` outside `{\*\htmltag` is malformed.
                    "htmltag" => return None,
                    "htmlrtf" => state.htmlrtf = number != Some(0),
                    "par" | "line" | "\r" | "\n" if text => output.push('\n'),
                    "tab" if text => output.push('\t'),
                    // A soft hyphen in an HTML tag ([MS-OXRTFEX] 2.1.3.1.4.2).
                    "_" if text && state.htmltag => output.push('\u{ad}'),
                    special if text && special_char(special).is_some() => {
                        if !state.htmltag {
                            fonts.shown.extend([state.font, state.visible_font]);
                        }
                        output.push(special_char(special)?)
                    }
                    "'" if text && !cp1252 => return None,
                    "'" if text => {
                        if !state.htmltag {
                            fonts.shown.extend([state.font, state.visible_font]);
                        }
                        output.push(cp1252_char(number? as u8)?)
                    }
                    // A Unicode character is not decoded, so recover nothing
                    // rather than its fallback text.
                    "u" | "upr" if text => return None,
                    "{" | "}" | "\\" if text => {
                        if !state.htmltag {
                            fonts.shown.extend([state.font, state.visible_font]);
                        }
                        output.push_str(&word)
                    }
                    // Nor is another control symbol.
                    symbol if text && !symbol.starts_with(|c: char| c.is_ascii_alphabetic()) => {
                        return None
                    }
                    destination if SKIP_DESTINATIONS.contains(&destination) => {
                        // A destination starts its group: a reader may skip
                        // one elsewhere or read what follows it.
                        if !group_start {
                            return None;
                        }
                        // Only the document's own font table and style
                        // sheet define fonts; one anywhere else may still
                        // be read, so recovers nothing.
                        let table = matches!(destination, "fonttbl" | "stylesheet");
                        if table && (state.skip || state.htmltag || depth != 3) {
                            return None;
                        }
                        state.fonttbl = destination == "fonttbl";
                        state.stylesheet |= destination == "stylesheet";
                        state.skip = true;
                    }
                    _ => {}
                }
            }
            byte => {
                let state = stack.last_mut()?;
                if byte != b'\r' && byte != b'\n' {
                    if state.ignorable {
                        return None;
                    }
                    state.group_start = false;
                }
                // `;` ends a font-table entry.
                if byte == b';' && state.fonttbl {
                    fonts.entry = None;
                }
                if !state.skip && !state.htmlrtf && byte != b'\r' && byte != b'\n' {
                    // RTF text is 7-bit; other bytes are escaped.
                    if !byte.is_ascii() {
                        return None;
                    }
                    if !state.htmltag {
                        fonts.shown.extend([state.font, state.visible_font]);
                    }
                    output.push(byte as char);
                }
                index += 1;
            }
        }
    }
    if stack.len() != 1 || !fonts.all_ansi(&header) {
        return None;
    }
    let html = output.trim().to_string();
    (html.contains('<') && html.contains('>') && !html.contains("{\\rtf") && !html.contains('\\'))
        .then_some(html)
}

pub(crate) fn read_control(input: &[u8], start: usize) -> Option<(String, Option<i32>, usize)> {
    let mut index = start.checked_add(1)?;
    let first = *input.get(index)?;
    if matches!(first, b'{' | b'}' | b'\\') {
        return Some(((first as char).to_string(), None, index + 1));
    }
    if first == b'\'' {
        let hex = std::str::from_utf8(input.get(index + 1..index + 3)?).ok()?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        return Some((
            "'".to_string(),
            Some(i32::from(u8::from_str_radix(hex, 16).ok()?)),
            index + 3,
        ));
    }
    if !first.is_ascii_alphabetic() {
        return Some(((first as char).to_string(), None, index + 1));
    }
    let word_start = index;
    while input.get(index).is_some_and(u8::is_ascii_alphabetic) {
        index += 1;
    }
    let word = std::str::from_utf8(input.get(word_start..index)?)
        .ok()?
        .to_string();
    let parameter_start = index;
    if input.get(index) == Some(&b'-') {
        index += 1;
    }
    let digits_start = index;
    while input.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    // A parameter outside the signed 32-bit range, which some writers use for
    // ids, has no value; a control that needs one, such as `\bin`, then fails.
    let number = if index > digits_start {
        std::str::from_utf8(input.get(parameter_start..index)?)
            .ok()?
            .parse::<i32>()
            .ok()
    } else {
        index = parameter_start;
        None
    };
    if input.get(index) == Some(&b' ') {
        index += 1;
    }
    Some((word, number, index))
}

/// The character an RTF special-character control stands for.
fn special_char(word: &str) -> Option<char> {
    Some(match word {
        "~" => '\u{a0}',
        "_" => '\u{2011}',
        "-" => '\u{ad}',
        "emdash" => '\u{2014}',
        "endash" => '\u{2013}',
        "emspace" => '\u{2003}',
        "enspace" => '\u{2002}',
        "qmspace" => '\u{2005}',
        "bullet" => '\u{2022}',
        "lquote" => '\u{2018}',
        "rquote" => '\u{2019}',
        "ldblquote" => '\u{201c}',
        "rdblquote" => '\u{201d}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "ltrmark" => '\u{200e}',
        "rtlmark" => '\u{200f}',
        "zwbo" => '\u{200b}',
        // RTF 1.9.1's zero-width non-break: U+FEFF, as the table gives it,
        // not the modern U+2060 word joiner.
        "zwnbo" => '\u{feff}',
        _ => return None,
    })
}

fn cp1252_char(value: u8) -> Option<char> {
    match value {
        0x00..=0x7f | 0xa0..=0xff => char::from_u32(u32::from(value)),
        0x80 => Some('€'),
        0x82 => Some('‚'),
        0x83 => Some('ƒ'),
        0x84 => Some('„'),
        0x85 => Some('…'),
        0x86 => Some('†'),
        0x87 => Some('‡'),
        0x88 => Some('ˆ'),
        0x89 => Some('‰'),
        0x8a => Some('Š'),
        0x8b => Some('‹'),
        0x8c => Some('Œ'),
        0x8e => Some('Ž'),
        0x91 => Some('‘'),
        0x92 => Some('’'),
        0x93 => Some('“'),
        0x94 => Some('”'),
        0x95 => Some('•'),
        0x96 => Some('–'),
        0x97 => Some('—'),
        0x98 => Some('˜'),
        0x99 => Some('™'),
        0x9a => Some('š'),
        0x9b => Some('›'),
        0x9c => Some('œ'),
        0x9e => Some('ž'),
        0x9f => Some('Ÿ'),
        _ => None,
    }
}

/// The [MS-OXRTFCP] 2.1.3.2 checksum: the CRC-32 polynomial, but from an
/// initial value of 0 and without the final complement.
fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    crc
}

fn read_u32(input: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        input.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::{checksum, decompress_rtf, validate, INITIAL_DICTIONARY, LZFU_MAGIC, MELA_MAGIC};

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
    fn validates_direct_and_wrapped_rtf() {
        let raw = b"{\\rtf1\\ansi Hello}";
        assert_eq!(validate(raw).status, "rtf_valid_direct");
        assert_eq!(validate(&wrap_uncompressed(raw)).status, "rtf_valid_lzfu");
    }

    /// The compressed example of [MS-OXRTFCP] 4.1.1.
    const SPEC_EXAMPLE: [u8; 49] = [
        0x2d, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x4c, 0x5a, 0x46, 0x75, 0xf1, 0xc5, 0xc7,
        0xa7, 0x03, 0x00, 0x0a, 0x00, 0x72, 0x63, 0x70, 0x67, 0x31, 0x32, 0x35, 0x42, 0x32, 0x0a,
        0xf3, 0x20, 0x68, 0x65, 0x6c, 0x09, 0x00, 0x20, 0x62, 0x77, 0x05, 0xb0, 0x6c, 0x64, 0x7d,
        0x0a, 0x80, 0x0f, 0xa0,
    ];

    #[test]
    fn decompresses_the_specification_example_and_checks_its_checksum() {
        assert_eq!(
            decompress_rtf(&SPEC_EXAMPLE).as_deref(),
            Some(&b"{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n"[..])
        );
        assert_eq!(validate(&SPEC_EXAMPLE).status, "rtf_valid_lzfu");
        let mut changed = SPEC_EXAMPLE;
        changed[40] ^= 1;
        assert_eq!(decompress_rtf(&changed), None);
    }

    /// Frame LZFu `payload` that decodes to `raw_size` bytes.
    fn lzfu(payload: &[u8], raw_size: usize) -> Vec<u8> {
        let mut value = Vec::new();
        value.extend_from_slice(&(payload.len() as u32 + 12).to_le_bytes());
        value.extend_from_slice(&(raw_size as u32).to_le_bytes());
        value.extend_from_slice(&LZFU_MAGIC.to_le_bytes());
        value.extend_from_slice(&checksum(payload).to_le_bytes());
        value.extend_from_slice(payload);
        value
    }

    /// A dictionary reference to `offset` copying `length` bytes.
    fn reference(offset: usize, length: usize) -> [u8; 2] {
        [
            (offset >> 4) as u8,
            ((offset & 0x0f) << 4) as u8 | (length - 2) as u8,
        ]
    }

    #[test]
    fn compressed_rtf_ends_at_its_end_marker_and_raw_size() {
        let text = b"{\\rtf1 }";
        let end = INITIAL_DICTIONARY.len() + text.len();
        let mut literals = vec![0u8];
        literals.extend_from_slice(text);
        let complete = [&literals[..], &[1], &reference(end, 2)].concat();
        assert_eq!(
            decompress_rtf(&lzfu(&complete, text.len())).as_deref(),
            Some(&text[..])
        );
        // No end marker.
        assert_eq!(decompress_rtf(&lzfu(&literals, text.len())), None);
        // The end marker before RAWSIZE bytes, or literals past it.
        assert_eq!(decompress_rtf(&lzfu(&complete, text.len() + 1)), None);
        assert_eq!(decompress_rtf(&lzfu(&complete, text.len() - 1)), None);
        // A copy that runs past RAWSIZE.
        let overrun = [
            &literals[..],
            &[0b11],
            &reference(INITIAL_DICTIONARY.len(), 3),
            &reference(end + 3, 2),
        ]
        .concat();
        assert_eq!(decompress_rtf(&lzfu(&overrun, text.len() + 2)), None);
        assert_eq!(
            decompress_rtf(&lzfu(&overrun, text.len() + 3)).as_deref(),
            Some(&b"{\\rtf1 }{\\r"[..])
        );
    }

    #[test]
    fn uncompressed_rtf_may_store_either_raw_size() {
        let raw = b"{\\rtf1 Hello}";
        let mut value = wrap_uncompressed(raw);
        assert_eq!(decompress_rtf(&value).as_deref(), Some(&raw[..]));
        value[4..8].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        assert_eq!(decompress_rtf(&value).as_deref(), Some(&raw[..]));
        value[4] ^= 1;
        assert_eq!(decompress_rtf(&value), None);
    }

    #[test]
    fn escaped_braces_are_not_groups() {
        assert_eq!(validate(br"{\rtf1 a \} b \\}").status, "rtf_valid_direct");
        assert_eq!(
            validate(br"{\rtf1 a \}").status,
            "rtf_invalid_unbalanced_groups"
        );
        assert_eq!(
            validate(b"{\\rtf1 a}\\").status,
            "rtf_invalid_unbalanced_groups"
        );
    }

    #[test]
    fn binary_data_is_not_groups() {
        assert_eq!(
            validate(b"{\\rtf1 {\\bin2 \\}}}").status,
            "rtf_valid_direct"
        );
        assert_eq!(validate(b"{\\rtf1 {\\bin2 {{}}").status, "rtf_valid_direct");
        assert_eq!(
            validate(b"{\\rtf1 \\bin9 }").status,
            "rtf_invalid_unbalanced_groups"
        );
        // Signed 32-bit parameters, and ids beyond them, are not malformed.
        for value in [
            &b"{\\rtf1 \\listid-2147483648 }"[..],
            b"{\\rtf1 \\listid2147483648 }",
        ] {
            assert_eq!(validate(value).status, "rtf_valid_direct");
        }
        assert_eq!(
            validate(b"{\\rtf1 \\bin2147483648 }").status,
            "rtf_invalid_unbalanced_groups"
        );
    }

    #[test]
    fn rejects_malformed_header_and_unbalanced_input() {
        let raw = b"{\\rtf1 Hello}";
        // A reader ignores the CRC of uncompressed RTF.
        let mut any_crc = wrap_uncompressed(raw);
        any_crc[12] = 1;
        assert_eq!(validate(&any_crc).decoded.as_deref(), Some(&raw[..]));
        let mut bad_size = wrap_uncompressed(raw);
        bad_size[0] ^= 1;
        assert_eq!(validate(&bad_size).decoded, None);
        assert_eq!(
            validate(b"{\\rtf1 broken").status,
            "rtf_invalid_unbalanced_groups"
        );
    }

    #[test]
    fn recovers_only_valid_fromhtml_markup() {
        let value = b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}Bold{\\*\\htmltag </b>}}";
        let projection = validate(value);
        assert_eq!(projection.recovered_html.as_deref(), Some("<b>Bold</b>"));
        assert!(validate(b"{\\rtf1 plain}").recovered_html.is_none());
        // `\fromhtml1` must be a header control word, and binary data is
        // never read as markup.
        assert!(validate(b"{\\rtf1{\\*\\htmltag <b>}x \\fromhtml1}")
            .recovered_html
            .is_none());
        let with_binary = b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}{\\*\\htmltag \\bin3 <i>}x}";
        assert_eq!(
            validate(with_binary).recovered_html.as_deref(),
            Some("<b>x")
        );
        // Only the exact header tokens count; binary data or text ends the
        // header.
        for header in [
            &b"{\\rtf1 \\bin10 \\fromhtml1{\\*\\htmltag <b>}x}"[..],
            b"{\\rtf1\\'41\\fromhtml1{\\*\\htmltag <b>}x}",
            b"{\\rtf1\\fromhtml01{\\*\\htmltag <b>}x}",
            b"{\\rtf0\\fromhtml1{\\*\\htmltag <b>}x}",
        ] {
            assert!(validate(header).recovered_html.is_none());
        }
        // `\htmlrtf0` ends RTF-only content.
        assert_eq!(
            validate(
                b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}\\htmlrtf x\\htmlrtf0 y{\\*\\htmltag </b>}}"
            )
            .recovered_html
            .as_deref(),
            Some("<b>y</b>")
        );
        // Escaped bytes are read only as Windows-1252, and raw 8-bit text is
        // not RTF.
        let cyrillic = b"{\\rtf1\\ansicpg1251\\fromhtml1{\\*\\htmltag <b>}\\'c0}";
        assert!(validate(cyrillic).recovered_html.is_none());
        let latin = b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\'c0}";
        assert_eq!(validate(latin).recovered_html.as_deref(), Some("<b>\u{c0}"));
        assert!(validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}\xc0}")
            .recovered_html
            .is_none());
        // Another header code page, an `\ansicpg` without one, or a Unicode
        // character recovers nothing.
        for other in [
            &b"{\\rtf1\\mac\\fromhtml1{\\*\\htmltag <b>}\\'8e}"[..],
            b"{\\rtf1\\ansi\\ansicpg\\fromhtml1{\\*\\htmltag <b>}\\'c0}",
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}\\u21704?{\\*\\htmltag </b>}}",
        ] {
            assert!(validate(other).recovered_html.is_none());
        }
        // A second code page rules out Windows-1252 even beside it, and a
        // bare `\htmltag` is malformed.
        for other in [
            &b"{\\rtf1\\ansicpg1251\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\'c0}"[..],
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}\\htmlrtf hidden\\htmltag64 visible}",
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}A\\|B}",
            b"{\\rtf1\\mac\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\'8e}",
            b"{\\rtf1\\fromhtml1\\fromhtml0{\\*\\htmltag <b>}x}",
        ] {
            assert!(validate(other).recovered_html.is_none());
        }
        // A destination nested in a tag stays hidden.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>{\\*\\unknown junk}</b>}}")
                .recovered_html
                .as_deref(),
            Some("<b></b>")
        );
        // Escaped braces and backslashes are text.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}a\\{b\\}c\\\\d}")
                .recovered_html
                .as_deref(),
            None,
            "a backslash in the output is never recovered"
        );
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}a\\{b\\}c}")
                .recovered_html
                .as_deref(),
            Some("<b>a{b}c")
        );
        // `{\*` must name its destination at once, and `\htmltag` is a tag
        // only there.
        for malformed in [
            &b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>\\htmlrtf hidden\\htmltag64 visible}}"[..],
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}{\\* hello}}",
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}{\\*{}\\htmltag <b>}}",
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}{\\*\\'41}}",
        ] {
            assert!(validate(malformed).recovered_html.is_none());
        }
        // `\*` is not a destination mark inside a group, even after a
        // nested group.
        assert!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}{{x}\\*\\foo y}}")
                .recovered_html
                .is_none()
        );
        assert!(validate(
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}\\htmlrtf hidden\\*\\htmltag64 visible}"
        )
        .recovered_html
        .is_none());
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <style>p \\{x\\}</style>}}")
                .recovered_html
                .as_deref(),
            Some("<style>p {x}</style>")
        );
        assert_eq!(
            validate(
                b"{\\rtf1\\fromhtml1{\\*\\htmltag <p>}a\\\r\nb\\\nc\\-d\\_e\\lquote f\\zwbo g\\zwnbo h}"
            )
            .recovered_html
            .as_deref(),
            Some("<p>a\nb\nc\u{ad}d\u{2011}e\u{2018}f\u{200b}g\u{feff}h")
        );
        // Special characters are decoded.
        assert_eq!(
            validate(b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}A\\~B\\emdash C\\'93}")
                .recovered_html
                .as_deref(),
            Some("<b>A\u{a0}B\u{2014}C\u{201c}")
        );
        // `\hexN` is a control word, not an escaped byte.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}\\hex192 x}")
                .recovered_html
                .as_deref(),
            Some("<b>x")
        );
        // A tag ends RTF-only content, but not a destination that is never
        // HTML.
        assert_eq!(
            validate(
                b"{\\rtf1\\fromhtml1\\htmlrtf {\\*\\htmltag <b>}x\\htmlrtf0 y{\\*\\htmltag </b>}}"
            )
            .recovered_html
            .as_deref(),
            Some("<b>y</b>")
        );
        assert!(
            validate(b"{\\rtf1\\fromhtml1{\\fonttbl{\\*\\htmltag <b>}}}")
                .recovered_html
                .is_none()
        );
        // `\fromtext` conflicts, `\fromhtml1` must be among the first ten
        // tokens, and nothing may follow the document's group.
        for header in [
            &b"{\\rtf1\\fromtext\\fromhtml1{\\*\\htmltag <b>}x}"[..],
            b"{\\rtf1\\a\\b\\c\\d\\e\\k\\g\\h\\fromhtml1{\\*\\htmltag <b>}x}",
            b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}x}<i>",
        ] {
            assert!(validate(header).recovered_html.is_none());
        }
        assert_eq!(
            validate(b"{\\rtf1\\a\\b\\c\\d\\e\\k\\g\\fromhtml1{\\*\\htmltag <b>}x}\r\n\0")
                .recovered_html
                .as_deref(),
            Some("<b>x")
        );
        // A malformed hex escape is not a byte.
        assert_eq!(
            validate(b"{\\rtf1 \\'+a}").status,
            "rtf_invalid_unbalanced_groups"
        );
        // A compressed `\fromhtml1` body.
        let text = b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}x}";
        let end = INITIAL_DICTIONARY.len() + text.len();
        // Runs of eight tokens: the literals, then the end marker.
        let mut tokens: Vec<Vec<u8>> = text.iter().map(|byte| vec![*byte]).collect();
        tokens.push(reference(end, 2).to_vec());
        let mut payload = Vec::new();
        for run in tokens.chunks(8) {
            let flags = run
                .iter()
                .enumerate()
                .filter(|(_, token)| token.len() == 2)
                .fold(0u8, |flags, (bit, _)| flags | 1 << bit);
            payload.push(flags);
            payload.extend(run.concat());
        }
        let compressed = validate(&lzfu(&payload, text.len()));
        assert_eq!(
            compressed.status,
            "rtf_valid_lzfu; html_recovered_fromhtml1"
        );
        assert_eq!(compressed.recovered_html.as_deref(), Some("<b>x"));
    }

    #[test]
    fn text_outside_tags_needs_an_ansi_font() {
        let html = |value: &[u8]| validate(value).recovered_html;
        // Outlook's shape: an ANSI default font, and a Symbol font used only
        // in RTF-only content.
        assert_eq!(
            html(b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fswiss\\fcharset0 Arial;}{\\f2\\fnil\\fcharset2 Symbol;}}{\\*\\htmltag <p>}\\htmlrtf {\\f2 \\'b7}\\htmlrtf0 caf\\'e9 don\\'92t{\\*\\htmltag </p>}}")
                .as_deref(),
            Some("<p>caf\u{e9} don\u{2019}t</p>")
        );
        // Text shown in a font that is not ANSI, wherever its definition
        // is, in a font not defined, or after `\plain` restores a default
        // font that is not ANSI, recovers nothing.
        let cyrillic = b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset204 Arial;}}\\f0{\\*\\htmltag <b>}\\'c0}";
        assert!(html(cyrillic).is_none());
        assert!(validate(cyrillic).decoded.is_some());
        for value in [
            &b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 Symbol;}}{\\*\\htmltag <b>}{\\f2 a}}"[..],
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f1\\fcharset1 B;}}{\\*\\htmltag <b>}\\f1 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\f1 a{\\fonttbl{\\f1\\cpg1251 X;}}}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\f5 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset2 S;}}{\\*\\htmltag <b>}\\f0 a\\plain b}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f0\\fcharset2 S;}}{\\*\\htmltag <b>}\\f0 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f2\\fcharset2 S;}}{\\stylesheet{\\s1\\f2 Sym;}}{\\*\\htmltag <b>}\\s1 a}",
        ] {
            assert!(html(value).is_none());
        }
        // Defaults come from the header only, fonts are defined directly in
        // the font table and each entry ends with its `;` or group, `\plain`
        // in RTF-only content does nothing, and an omitted `\deff` is font 0.
        for value in [
            &b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}{\\*\\generator \\deff0}{\\*\\htmltag <b>}\\'c0}"[..],
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\deff0{\\fonttbl{\\f0\\fcharset0 A;}}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0{\\*\\panose \\f1}\\cpg1251 A;}}{\\*\\htmltag <b>}\\f0 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\fcharset204\\f1 C;}}{\\*\\htmltag <b>}\\f1\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}{\\*\\htmltag <b>}\\f1\\htmlrtf\\plain x\\htmlrtf0 \\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset204 C;}}{\\*\\htmltag <b>}\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}{\\f2 \\{}}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}{\\f2 \\bullet\\emdash}}",
            // A table without the default font or associated default font.
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f1\\fcharset2 Symbol;}{\\f3\\fcharset0 Arial;}}{\\*\\htmltag <b>}a\\'e0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff3{\\fonttbl{\\f3\\fcharset0 Arial;}}{\\*\\htmltag <b>}a}",
            // A right-to-left run uses the associated default font.
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\adeff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset178 R;}}{\\*\\htmltag <b>}{\\rtlch \\'c7}}",
        ] {
            assert!(html(value).is_none(), "{}", String::from_utf8_lossy(value));
        }
        // A font that is neither ANSI nor Symbol recovers nothing, used or
        // not, and so does a Symbol font a style, an associated font or a
        // default names.
        for value in [
            &b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\adeff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset178 R;}}{\\*\\htmltag <b>}\\'c7}"[..],
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\stylesheet{\\s1\\f2 Sym;}}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff2{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}\\f0 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}{\\rtlch\\af2 a}}",
            // a style-sheet default font, wherever it is;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\stshfloch2{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\stylesheet\\stshfhich2{\\s0 Normal;}}{\\*\\htmltag <b>}a}",
            // the default character formatting;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}}{\\*\\defchp \\f0}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\defchp \\f2}{\\*\\htmltag <b>}a}",
            // a code page or default font after the header, even in a
            // destination;
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0 A;}}{\\*\\htmltag <b>}\\ansicpg1251\\f0\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl\\deff1{\\f0\\fcharset0 A;}{\\f1\\fcharset0 B;}}{\\*\\htmltag <b>}a}",
            // or Symbol shown by a font switch in RTF-only content.
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}\\f2\\htmlrtf\\f0\\htmlrtf0 a}",
        ] {
            assert!(html(value).is_none(), "{}", String::from_utf8_lossy(value));
        }
        // Each of these could show a font that is not ANSI under some
        // reading, so recovers nothing:
        for value in [
            // a `\cpg` and `\fcharset` that disagree, in either order, or a
            // `\cpg` given twice;
            &b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset204\\cpg1252 A;}}{\\*\\htmltag <b>}\\f0\\'c7}"[..],
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\cpg1252\\fcharset204 A;}}{\\*\\htmltag <b>}\\f0\\'c7}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\cpg1251\\cpg1252 A;}}{\\*\\htmltag <b>}\\f0\\'c7}",
            // a character style, written `{\*\cs`, naming a Symbol font;
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\stylesheet{\\*\\cs1\\f2 Sym;}}{\\*\\htmltag <b>}{\\cs1 a}}",
            // a style with no font of its own over a default that is not ANSI;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}{\\stylesheet{\\s1 Normal;}}{\\*\\htmltag <b>}\\f0\\s1 a}",
            // `\plain` in RTF-only content, restoring such a default;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}{\\*\\htmltag <b>}\\f0\\htmlrtf\\plain\\htmlrtf0 \\'c0}",
            // an associated run started in RTF-only content, by `\fcs`, or
            // with no `\adeff` and an associated font 0 that is not ANSI, or
            // an explicit `\af`;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\adeff1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset178 R;}}{\\*\\htmltag <b>}\\htmlrtf\\rtlch\\htmlrtf0 \\'c7}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset178 R;}}{\\*\\htmltag <b>}\\fcs0\\af1\\fcs1 \\'c7}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff1{\\fonttbl{\\f0\\fcharset178 R;}{\\f1\\fcharset0 A;}}{\\*\\htmltag <b>}\\f1{\\rtlch \\'c7}}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset178 R;}}{\\*\\htmltag <b>}{\\rtlch\\af1 \\'c7}}",
            // a `\deff` after the header;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset204 C;}}\\deff1{\\*\\htmltag <b>}\\'c0}",
            // a font table or style sheet written `{\*`, in a group, or
            // inside another destination, or a font in a group within a
            // font entry;
            b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1{\\*\\fonttbl{\\f0\\fcharset204 C;}}{\\*\\htmltag <b>}\\'e0}",
            b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1{{\\fonttbl{\\f0\\fcharset204 C;}}}{\\*\\htmltag <b>}\\'e0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\stylesheet{\\s1\\f2 Sym;}}{\\*\\htmltag <b>}\\s1 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{{\\stylesheet{\\s1\\f2 Sym;}}}{\\*\\htmltag <b>}\\s1 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}}{\\info{\\fonttbl{\\f1\\fcharset204 C;}}}{\\*\\htmltag <b>}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>\\fonttbl{\\f0\\fcharset0 A;}}a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\unknown{\\fonttbl{\\f5\\fcharset0 A;}}}{\\*\\htmltag <b>}\\f5 a}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0{\\f1\\fcharset0 B;}\\fcharset0 A;}}{\\*\\htmltag <b>}\\f0 a}",
            // a destination word after the start of its group, in a font
            // entry, in text or in a tag;
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\colortbl\\fcharset204 A;}}{\\*\\htmltag <b>}\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0 A;}{\\f1\\xe\\fcharset204 B;}}{\\*\\htmltag <b>}\\f1\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}{\\f2\\info x}\\'c0}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}a\\info b{\\*\\htmltag </b>}}",
            b"{\\rtf1\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>\\info foo</b>}}",
            // a character set given outside the fonts;
            b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}\\cchs204 \\'c0}",
            b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1{\\*\\htmltag <b>}{\\*\\cchs204 \\'c0}x}",
            // or a second `\fromhtml1`.
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\fromhtml1{\\*\\htmltag <b>}a}",
        ] {
            assert!(html(value).is_none(), "{}", String::from_utf8_lossy(value));
        }
        // Outlook's list bullets: a Symbol font named by `\pnf` and
        // `\pntext` in RTF-only content.
        assert_eq!(
            html(b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1 \\deff0{\\fonttbl{\\f0\\fswiss Arial;}{\\f1\\fmodern Courier New;}{\\f2\\fnil\\fcharset2 Symbol;}}{\\*\\htmltag19 <html>}{\\*\\htmltag34 <body>}{\\*\\htmltag <ul>}\\htmlrtf {{\\*\\pn\\pnlvlblt\\pnf2\\pnindent360{\\pntxtb\\'b7}}\\htmlrtf0 {\\*\\htmltag <li>}\\htmlrtf {\\pntext\\f2\\'b7\\tab}\\htmlrtf0 caf\\'e9{\\*\\htmltag </li>}\\htmlrtf }\\htmlrtf0 {\\*\\htmltag </ul>}{\\*\\htmltag &nbsp;}\\htmlrtf \\'a0\\htmlrtf0 {\\*\\htmltag </body>}{\\*\\htmltag </html>}}")
                .as_deref(),
            Some("<html><body><ul><li>caf\u{e9}</li></ul>&nbsp;</body></html>")
        );
        // A Symbol run in RTF-only content, braced or not, shows no text.
        for value in [
            &b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}\\htmlrtf \\f2 \\'b7\\f0 \\htmlrtf0 a}"[..],
            b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0{\\fonttbl{\\f0\\fcharset0 A;}{\\f2\\fcharset2 S;}}{\\*\\htmltag <b>}\\htmlrtf {\\f2 \\'b7\\plain}\\htmlrtf0 a}",
        ] {
            assert_eq!(html(value).as_deref(), Some("<b>a"));
        }
        // ANSI styles, associated fonts and style-sheet defaults are fine.
        assert_eq!(
            html(b"{\\rtf1\\ansicpg1252\\fromhtml1\\deff0\\stshfloch0{\\fonttbl{\\f0\\fcharset0 A;}{\\f1 B;}{\\f2\\fcharset2 S;}}{\\stylesheet{\\s1\\f1 N;}{\\*\\cs2\\f0 C;}}{\\*\\htmltag <b>}\\s1{\\rtlch\\af1 a}}")
                .as_deref(),
            Some("<b>a")
        );
        // A Windows-1252 font code page is ANSI, and escapes in a tag use the
        // header's code page whatever the font.
        assert_eq!(
            html(b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\cpg1252 A;}}{\\*\\htmltag <b>}\\f0\\'c0}")
                .as_deref(),
            Some("<b>\u{c0}")
        );
        assert_eq!(
            html(b"{\\rtf1\\ansicpg1252\\fromhtml1{\\fonttbl{\\f0\\fcharset0 A;}{\\f1\\fcharset2 S;}}\\f1{\\*\\htmltag <b \\'c0>}}")
                .as_deref(),
            Some("<b \u{c0}>")
        );
        // Escaped bytes need an explicit `\ansicpg1252`.
        for value in [
            &b"{\\rtf1\\fromhtml1{\\*\\htmltag <b \\'c0>}}"[..],
            b"{\\rtf1\\ansi\\fromhtml1{\\*\\htmltag <b>}\\'c0}",
        ] {
            assert!(html(value).is_none());
        }
    }

    #[test]
    fn html_tags_have_their_own_control_words() {
        // `\_` is a soft hyphen in a tag, a non-breaking hyphen outside.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b a\\_b>}c\\_d}")
                .recovered_html
                .as_deref(),
            Some("<b a\u{ad}b>c\u{2011}d")
        );
        // `\htmlrtf` in a tag is ignored.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b\\htmlrtf >}x}")
                .recovered_html
                .as_deref(),
            Some("<b>x")
        );
        // Other control words in a tag are ignored, `\line` and `\cpg`
        // included.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b\\line \\cpg1251 \\f9 >}x}")
                .recovered_html
                .as_deref(),
            Some("<b>x")
        );
        // Index entries are not text.
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}shown{\\xe index term}}")
                .recovered_html
                .as_deref(),
            Some("<b>shown")
        );
        // In a tag, `\upr` still recovers nothing and a destination stays
        // hidden.
        assert!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>{\\upr{x}{\\*\\ud{y}}}</b>}}")
                .recovered_html
                .is_none()
        );
        assert_eq!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>{\\xe index}</b>}}")
                .recovered_html
                .as_deref(),
            Some("<b></b>")
        );
        // `\upr` carries Unicode text, which is not decoded.
        assert!(
            validate(b"{\\rtf1\\fromhtml1{\\*\\htmltag <b>}{\\upr{x}{\\*\\ud{y}}}}")
                .recovered_html
                .is_none()
        );
    }

    #[test]
    fn a_reference_to_an_unwritten_dictionary_slot_decodes_nothing() {
        let text = b"{\\rtf1 }";
        let mut literals = vec![0u8];
        literals.extend_from_slice(text);
        let end = INITIAL_DICTIONARY.len() + text.len();
        // Slot `end + 4` has not been written yet.
        let unwritten = [
            &literals[..],
            &[0b11],
            &reference(end + 4, 2),
            &reference(end + 2, 2),
        ]
        .concat();
        assert_eq!(decompress_rtf(&lzfu(&unwritten, text.len() + 2)), None);
        // An overlapping copy reads slots it writes itself.
        let overlapping = [
            &literals[..],
            &[0b11],
            &reference(end - 1, 3),
            &reference(end + 3, 2),
        ]
        .concat();
        assert_eq!(
            decompress_rtf(&lzfu(&overlapping, text.len() + 3)).as_deref(),
            Some(&b"{\\rtf1 }}}}"[..])
        );
    }
}
