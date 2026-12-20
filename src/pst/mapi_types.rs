//! Generic MAPI datatype decoding ([MS-OXCDATA] 2.11.1, [MS-PST] 2.3.3.4).
//!
//! A property tag carries its own datatype in the low 16 bits, so every
//! syntactically valid property can be decoded without knowing its semantic
//! name. This module is deliberately independent of the selected `PidTag`
//! registry in [`crate::pst::mapi`]: an unknown property ID with a known type
//! still receives a typed value. Malformed values never disappear; the caller
//! keeps the raw bytes and receives an explicit [`DecodeStatus`].

use crate::pst::mapi::{decode_string8_exact, property_value_type_code};

/// Variable-width multi-valued properties are bounded by their raw bytes, but
/// a hostile count could still expand many empty elements. Cap element count.
pub const MAX_MULTI_VALUE_ELEMENTS: usize = 65_536;

/// The MAPI property datatype named by a tag's low 16 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyType {
    Integer16,
    Integer32,
    Floating32,
    Floating64,
    Currency,
    FloatingTime,
    ErrorCode,
    Boolean,
    Object,
    Integer64,
    String8,
    String,
    Time,
    Guid,
    ServerId,
    Restriction,
    RuleAction,
    Binary,
    Multiple(ScalarType),
    Unspecified,
    Null,
    Unsupported(u16),
}

/// Element types allowed inside a multi-valued property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    Integer16,
    Integer32,
    Floating32,
    Floating64,
    Currency,
    FloatingTime,
    Integer64,
    String8,
    String,
    Time,
    Guid,
    Binary,
}

impl ScalarType {
    fn from_code(code: u16) -> Option<Self> {
        Some(match code {
            0x0002 => Self::Integer16,
            0x0003 => Self::Integer32,
            0x0004 => Self::Floating32,
            0x0005 => Self::Floating64,
            0x0006 => Self::Currency,
            0x0007 => Self::FloatingTime,
            0x0014 => Self::Integer64,
            0x001e => Self::String8,
            0x001f => Self::String,
            0x0040 => Self::Time,
            0x0048 => Self::Guid,
            0x0102 => Self::Binary,
            _ => return None,
        })
    }

    fn fixed_width(self) -> Option<usize> {
        match self {
            Self::Integer16 => Some(2),
            Self::Integer32 | Self::Floating32 => Some(4),
            Self::Floating64
            | Self::Currency
            | Self::FloatingTime
            | Self::Integer64
            | Self::Time => Some(8),
            Self::Guid => Some(16),
            Self::String8 | Self::String | Self::Binary => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Integer16 => "PtypInteger16",
            Self::Integer32 => "PtypInteger32",
            Self::Floating32 => "PtypFloating32",
            Self::Floating64 => "PtypFloating64",
            Self::Currency => "PtypCurrency",
            Self::FloatingTime => "PtypFloatingTime",
            Self::Integer64 => "PtypInteger64",
            Self::String8 => "PtypString8",
            Self::String => "PtypString",
            Self::Time => "PtypTime",
            Self::Guid => "PtypGuid",
            Self::Binary => "PtypBinary",
        }
    }
}

impl PropertyType {
    pub fn from_tag(tag: u32) -> Self {
        Self::from_code(property_value_type_code(tag))
    }

    pub fn from_code(code: u16) -> Self {
        match code {
            0x0000 => Self::Unspecified,
            0x0001 => Self::Null,
            0x0002 => Self::Integer16,
            0x0003 => Self::Integer32,
            0x0004 => Self::Floating32,
            0x0005 => Self::Floating64,
            0x0006 => Self::Currency,
            0x0007 => Self::FloatingTime,
            0x000a => Self::ErrorCode,
            0x000b => Self::Boolean,
            0x000d => Self::Object,
            0x0014 => Self::Integer64,
            0x001e => Self::String8,
            0x001f => Self::String,
            0x0040 => Self::Time,
            0x0048 => Self::Guid,
            0x00fb => Self::ServerId,
            0x00fd => Self::Restriction,
            0x00fe => Self::RuleAction,
            0x0102 => Self::Binary,
            code if code & 0x1000 != 0 => match ScalarType::from_code(code & !0x1000) {
                Some(scalar) => Self::Multiple(scalar),
                None => Self::Unsupported(code),
            },
            code => Self::Unsupported(code),
        }
    }

    /// The [MS-OXCDATA] datatype name, e.g. `PtypString` or `PtypMultipleTime`.
    pub fn name(self) -> String {
        let fixed = match self {
            Self::Integer16 => "PtypInteger16",
            Self::Integer32 => "PtypInteger32",
            Self::Floating32 => "PtypFloating32",
            Self::Floating64 => "PtypFloating64",
            Self::Currency => "PtypCurrency",
            Self::FloatingTime => "PtypFloatingTime",
            Self::ErrorCode => "PtypErrorCode",
            Self::Boolean => "PtypBoolean",
            Self::Object => "PtypObject",
            Self::Integer64 => "PtypInteger64",
            Self::String8 => "PtypString8",
            Self::String => "PtypString",
            Self::Time => "PtypTime",
            Self::Guid => "PtypGuid",
            Self::ServerId => "PtypServerId",
            Self::Restriction => "PtypRestriction",
            Self::RuleAction => "PtypRuleAction",
            Self::Binary => "PtypBinary",
            Self::Unspecified => "PtypUnspecified",
            Self::Null => "PtypNull",
            Self::Multiple(scalar) => {
                return scalar.name().replacen("Ptyp", "PtypMultiple", 1);
            }
            Self::Unsupported(code) => return format!("unsupported_0x{code:04x}"),
        };
        fixed.to_string()
    }
}

/// A decoded property value in a shape downstream consumers can read
/// without Rust knowledge of the property. Large opaque payloads are not
/// duplicated here: the owning record keeps the raw bytes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TypedValue {
    Integer16(i16),
    Integer32(i32),
    Floating32(f32),
    Floating64(f64),
    /// Fixed-point with four decimal places, kept exact as a decimal string.
    Currency(String),
    /// OLE Automation date: days since 1899-12-30.
    FloatingTime(f64),
    ErrorCode(u32),
    Boolean(bool),
    /// A PST object value is a node reference; its payload is separate.
    Object(ObjectReference),
    Integer64(i64),
    String(String),
    Time(TimeValue),
    Guid(String),
    /// Opaque bytes are referenced by size; the owning record keeps them.
    Binary(BinaryReference),
    MultipleInteger16(Vec<i16>),
    MultipleInteger32(Vec<i32>),
    MultipleFloating32(Vec<f32>),
    MultipleFloating64(Vec<f64>),
    MultipleCurrency(Vec<String>),
    MultipleFloatingTime(Vec<f64>),
    MultipleInteger64(Vec<i64>),
    MultipleString(Vec<String>),
    MultipleTime(Vec<TimeValue>),
    MultipleGuid(Vec<String>),
    /// Element boundaries matter for multi-valued binary, so elements are hex.
    MultipleBinary(Vec<String>),
}

/// A PST object value names the subnode that holds the object. A PC slot
/// holds the NID directly; an 8-byte descriptor ([MS-PST] 2.3.3.5) adds its size.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObjectReference {
    pub nid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BinaryReference {
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TimeValue {
    /// Raw FILETIME: 100 ns ticks since 1601-01-01 UTC.
    pub filetime: u64,
    /// RFC 3339 UTC rendering, absent when the tick count is out of range.
    pub utc: Option<String>,
}

/// Why a value has, or lacks, a typed decoding. Raw bytes are always kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeStatus {
    Decoded,
    /// Text was decoded with replacement characters; raw bytes are exact.
    DecodedLossy,
    /// The value is an HNID the reader could not resolve to bytes.
    HnidUnresolved,
    /// The byte length is wrong for the declared type.
    MalformedLength,
    /// A multi-valued header, offset table or element is inconsistent.
    MalformedMultiValue,
    /// A floating-point value is NaN or infinite.
    NonFiniteFloat,
    /// The datatype is known but has no generic decoding (raw only).
    OpaqueType,
    /// The datatype code is not a MAPI type PSTD recognises.
    UnsupportedType,
    /// A Boolean byte other than 0 or 1.
    InvalidValue,
    /// An object slot holds a heap ID whose descriptor was not resolved.
    ObjectDescriptorUnresolved,
    /// A well-formed multi-value has more elements than PSTD decodes.
    MultiValueLimitExceeded,
    /// The value is larger than the evidence row may carry decoded.
    ExceedsEvidenceLimit,
}

impl DecodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decoded => "decoded",
            Self::DecodedLossy => "decoded_lossy",
            Self::HnidUnresolved => "hnid_unresolved",
            Self::MalformedLength => "malformed_length",
            Self::MalformedMultiValue => "malformed_multi_value",
            Self::NonFiniteFloat => "non_finite_float",
            Self::OpaqueType => "opaque_type_raw_only",
            Self::UnsupportedType => "unsupported_type_raw_only",
            Self::InvalidValue => "invalid_value",
            Self::ObjectDescriptorUnresolved => "object_descriptor_unresolved",
            Self::MultiValueLimitExceeded => "multi_value_limit_exceeded",
            Self::ExceedsEvidenceLimit => "exceeds_evidence_limit",
        }
    }
}

/// Decode `raw` according to the datatype in `tag`.
///
/// `raw` is the resolved value: inline HNID bytes for 4-byte-or-smaller
/// fixed types (the PC stores them in a 4-byte slot), and the heap or subnode
/// allocation otherwise. `string8_charset` is the per-context code page.
pub fn decode_typed(
    tag: u32,
    raw: &[u8],
    string8_charset: Option<&str>,
) -> (Option<TypedValue>, DecodeStatus) {
    use DecodeStatus::*;
    let ok = |value| (Some(value), Decoded);
    match PropertyType::from_tag(tag) {
        PropertyType::Integer16 => match inline::<2>(raw) {
            Some(b) => ok(TypedValue::Integer16(i16::from_le_bytes(b))),
            None => (None, MalformedLength),
        },
        PropertyType::Integer32 => match exact::<4>(raw) {
            Some(b) => ok(TypedValue::Integer32(i32::from_le_bytes(b))),
            None => (None, MalformedLength),
        },
        PropertyType::ErrorCode => match exact::<4>(raw) {
            Some(b) => ok(TypedValue::ErrorCode(u32::from_le_bytes(b))),
            None => (None, MalformedLength),
        },
        PropertyType::Floating32 => match exact::<4>(raw) {
            Some(b) => finite32(f32::from_le_bytes(b)).map_or((None, NonFiniteFloat), |value| {
                ok(TypedValue::Floating32(value))
            }),
            None => (None, MalformedLength),
        },
        PropertyType::Boolean => match raw.len() {
            // One byte in a table cell; a 4-byte inline slot in a PC.
            // [MS-OXCDATA] 2.11.1 restricts the value to 0 or 1.
            1 | 2 | 4 => match raw[0] {
                0 | 1 => ok(TypedValue::Boolean(raw[0] == 1)),
                _ => (None, InvalidValue),
            },
            _ => (None, MalformedLength),
        },
        PropertyType::Object => match raw.len() {
            4 => {
                let hnid = u32::from_le_bytes(raw.try_into().expect("four bytes"));
                // An HNID whose NID type bits are zero is a heap ID: it points
                // at a descriptor the reader did not resolve, not at a node.
                if hnid & 0x1f == 0 {
                    (None, ObjectDescriptorUnresolved)
                } else {
                    ok(TypedValue::Object(ObjectReference {
                        nid: hnid,
                        size_bytes: None,
                    }))
                }
            }
            8 => ok(TypedValue::Object(ObjectReference {
                nid: u32::from_le_bytes(raw[..4].try_into().expect("four bytes")),
                size_bytes: Some(u32::from_le_bytes(raw[4..].try_into().expect("four bytes"))),
            })),
            _ => (None, MalformedLength),
        },
        PropertyType::Binary => ok(TypedValue::Binary(BinaryReference {
            size_bytes: raw.len() as u64,
        })),
        PropertyType::String => {
            let (text, lossy) = utf16_text(raw);
            match text {
                Some(text) => (
                    Some(TypedValue::String(text)),
                    if lossy { DecodedLossy } else { Decoded },
                ),
                None => (None, MalformedLength),
            }
        }
        PropertyType::String8 => {
            let (text, lossy) = decode_string8_exact(raw, string8_charset);
            (
                Some(TypedValue::String(text)),
                if lossy { DecodedLossy } else { Decoded },
            )
        }
        PropertyType::Floating64
        | PropertyType::Currency
        | PropertyType::FloatingTime
        | PropertyType::Integer64
        | PropertyType::Time
        | PropertyType::Guid => {
            let scalar = match PropertyType::from_tag(tag) {
                PropertyType::Floating64 => ScalarType::Floating64,
                PropertyType::Currency => ScalarType::Currency,
                PropertyType::FloatingTime => ScalarType::FloatingTime,
                PropertyType::Integer64 => ScalarType::Integer64,
                PropertyType::Time => ScalarType::Time,
                _ => ScalarType::Guid,
            };
            match fixed_scalar(scalar, raw) {
                Ok(value) => ok(value),
                Err(status) => (None, status),
            }
        }
        PropertyType::Multiple(scalar) => match decode_multiple(scalar, raw, string8_charset) {
            Ok((value, lossy)) => (Some(value), if lossy { DecodedLossy } else { Decoded }),
            Err(status) => (None, status),
        },
        PropertyType::ServerId
        | PropertyType::Restriction
        | PropertyType::RuleAction
        | PropertyType::Unspecified
        | PropertyType::Null => (None, OpaqueType),
        PropertyType::Unsupported(_) => (None, UnsupportedType),
    }
}

fn exact<const N: usize>(raw: &[u8]) -> Option<[u8; N]> {
    raw.try_into().ok()
}

/// A value narrower than the 4-byte PC slot may arrive in that slot.
fn inline<const N: usize>(raw: &[u8]) -> Option<[u8; N]> {
    if raw.len() == N || raw.len() == 4 {
        raw[..N].try_into().ok()
    } else {
        None
    }
}

fn finite32(value: f32) -> Option<f32> {
    value.is_finite().then_some(value)
}

fn finite64(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Decode one fixed-width element with its exact width.
fn fixed_scalar(scalar: ScalarType, raw: &[u8]) -> Result<TypedValue, DecodeStatus> {
    use DecodeStatus::*;
    let width = scalar.fixed_width().ok_or(MalformedLength)?;
    if raw.len() != width {
        return Err(MalformedLength);
    }
    let u64le = || u64::from_le_bytes(raw[..8].try_into().expect("width checked"));
    Ok(match scalar {
        ScalarType::Integer16 => TypedValue::Integer16(i16::from_le_bytes([raw[0], raw[1]])),
        ScalarType::Integer32 => {
            TypedValue::Integer32(i32::from_le_bytes(raw.try_into().expect("width checked")))
        }
        ScalarType::Floating32 => TypedValue::Floating32(
            finite32(f32::from_le_bytes(raw.try_into().expect("width checked")))
                .ok_or(NonFiniteFloat)?,
        ),
        ScalarType::Floating64 => {
            TypedValue::Floating64(finite64(f64::from_bits(u64le())).ok_or(NonFiniteFloat)?)
        }
        ScalarType::FloatingTime => {
            TypedValue::FloatingTime(finite64(f64::from_bits(u64le())).ok_or(NonFiniteFloat)?)
        }
        ScalarType::Currency => TypedValue::Currency(currency(u64le() as i64)),
        ScalarType::Integer64 => TypedValue::Integer64(u64le() as i64),
        ScalarType::Time => TypedValue::Time(time_value(u64le())),
        ScalarType::Guid => TypedValue::Guid(guid_string(raw.try_into().expect("width checked"))),
        ScalarType::String8 | ScalarType::String | ScalarType::Binary => {
            return Err(MalformedLength)
        }
    })
}

/// [MS-PST] 2.3.3.4.2: fixed-width multi-values are a packed array;
/// variable-width ones are `ulCount`, `ulCount` offsets, then the items.
fn decode_multiple(
    scalar: ScalarType,
    raw: &[u8],
    string8_charset: Option<&str>,
) -> Result<(TypedValue, bool), DecodeStatus> {
    use DecodeStatus::*;
    if let Some(width) = scalar.fixed_width() {
        if !raw.len().is_multiple_of(width) {
            return Err(MalformedMultiValue);
        }
        if raw.len() / width > MAX_MULTI_VALUE_ELEMENTS {
            return Err(MultiValueLimitExceeded);
        }
        let elements = raw
            .chunks_exact(width)
            .map(|chunk| fixed_scalar(scalar, chunk))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((collect_fixed(scalar, elements), false));
    }
    let items = variable_items(raw)?;
    let mut lossy = false;
    let value = match scalar {
        ScalarType::String => TypedValue::MultipleString(
            items
                .into_iter()
                .map(|item| {
                    let (text, item_lossy) = utf16_text(item);
                    lossy |= item_lossy;
                    text.ok_or(MalformedMultiValue)
                })
                .collect::<Result<_, _>>()?,
        ),
        ScalarType::String8 => TypedValue::MultipleString(
            items
                .into_iter()
                .map(|item| {
                    let (text, item_lossy) = decode_string8_exact(item, string8_charset);
                    lossy |= item_lossy;
                    text
                })
                .collect(),
        ),
        _ => TypedValue::MultipleBinary(
            items
                .into_iter()
                .map(crate::hexenc::encode)
                .collect::<Vec<_>>(),
        ),
    };
    Ok((value, lossy))
}

fn collect_fixed(scalar: ScalarType, elements: Vec<TypedValue>) -> TypedValue {
    macro_rules! gather {
        ($variant:ident, $out:ident) => {
            TypedValue::$out(
                elements
                    .into_iter()
                    .filter_map(|value| match value {
                        TypedValue::$variant(inner) => Some(inner),
                        _ => None,
                    })
                    .collect(),
            )
        };
    }
    match scalar {
        ScalarType::Integer16 => gather!(Integer16, MultipleInteger16),
        ScalarType::Integer32 => gather!(Integer32, MultipleInteger32),
        ScalarType::Floating32 => gather!(Floating32, MultipleFloating32),
        ScalarType::Floating64 => gather!(Floating64, MultipleFloating64),
        ScalarType::Currency => gather!(Currency, MultipleCurrency),
        ScalarType::FloatingTime => gather!(FloatingTime, MultipleFloatingTime),
        ScalarType::Integer64 => gather!(Integer64, MultipleInteger64),
        ScalarType::Time => gather!(Time, MultipleTime),
        ScalarType::Guid => gather!(Guid, MultipleGuid),
        ScalarType::String8 | ScalarType::String | ScalarType::Binary => {
            unreachable!("variable-width scalars are not packed")
        }
    }
}

/// Split a variable-width multi-value into its items, validating that the
/// offset table is in bounds, starts after itself and never decreases.
fn variable_items(raw: &[u8]) -> Result<Vec<&[u8]>, DecodeStatus> {
    use DecodeStatus::{MalformedMultiValue, MultiValueLimitExceeded};
    // An empty reference (HNID 0) is an empty value, as for packed arrays.
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let count = raw
        .get(..4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")) as usize)
        .ok_or(MalformedMultiValue)?;
    let table_end = count
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(4))
        .filter(|end| *end <= raw.len())
        .ok_or(MalformedMultiValue)?;
    if count > MAX_MULTI_VALUE_ELEMENTS {
        return Err(MultiValueLimitExceeded);
    }
    let offsets = raw[4..table_end]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b) as usize)
        .collect::<Vec<_>>();
    if count == 0 {
        return if raw.len() == 4 {
            Ok(Vec::new())
        } else {
            Err(MalformedMultiValue)
        };
    }
    if offsets[0] != table_end {
        return Err(MalformedMultiValue);
    }
    let mut items = Vec::with_capacity(count);
    for (index, &start) in offsets.iter().enumerate() {
        let end = offsets.get(index + 1).copied().unwrap_or(raw.len());
        if start > end || end > raw.len() {
            return Err(MalformedMultiValue);
        }
        items.push(&raw[start..end]);
    }
    Ok(items)
}

/// UTF-16LE text ends at the first NUL unit. An odd byte count is malformed.
/// Non-NUL units after the terminator are dropped, so the text is lossy.
fn utf16_text(raw: &[u8]) -> (Option<String>, bool) {
    if !raw.len().is_multiple_of(2) {
        return (None, false);
    }
    let all = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b));
    let end = all
        .clone()
        .position(|unit| unit == 0)
        .unwrap_or(raw.len() / 2);
    let mut lossy = all.clone().skip(end).any(|unit| unit != 0);
    let units = all.take(end);
    let text = char::decode_utf16(units)
        .map(|c| {
            c.unwrap_or_else(|_| {
                lossy = true;
                char::REPLACEMENT_CHARACTER
            })
        })
        .collect();
    (Some(text), lossy)
}

fn currency(units: i64) -> String {
    let sign = if units < 0 { "-" } else { "" };
    let magnitude = units.unsigned_abs();
    format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000)
}

/// FILETIME ticks between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

pub fn time_value(filetime: u64) -> TimeValue {
    let utc = i64::try_from(filetime)
        .ok()
        .map(|ticks| ticks - UNIX_EPOCH_FILETIME as i64)
        .and_then(|delta| {
            let secs = delta.div_euclid(10_000_000);
            let nanos = (delta.rem_euclid(10_000_000) * 100) as u32;
            chrono::DateTime::from_timestamp(secs, nanos)
        })
        // RFC 3339 has four-digit years; later instants keep only the ticks.
        .filter(|time| chrono::Datelike::year(time) <= 9999)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true));
    TimeValue { filetime, utc }
}

/// Registry form: the first three fields are little-endian.
pub fn guid_string(b: [u8; 16]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(prop_type: u16) -> u32 {
        0x8123_0000 | u32::from(prop_type)
    }

    fn decoded(prop_type: u16, raw: &[u8]) -> TypedValue {
        let (value, status) = decode_typed(tag(prop_type), raw, None);
        assert_eq!(status, DecodeStatus::Decoded, "type 0x{prop_type:04x}");
        value.expect("typed value")
    }

    fn status(prop_type: u16, raw: &[u8]) -> DecodeStatus {
        let (value, status) = decode_typed(tag(prop_type), raw, None);
        assert!(value.is_none() || status == DecodeStatus::DecodedLossy);
        status
    }

    fn variable(items: &[&[u8]]) -> Vec<u8> {
        let mut out = (items.len() as u32).to_le_bytes().to_vec();
        let mut offset = 4 + 4 * items.len();
        for item in items {
            out.extend((offset as u32).to_le_bytes());
            offset += item.len();
        }
        for item in items {
            out.extend(*item);
        }
        out
    }

    fn utf16z(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn decodes_every_scalar_family_without_a_registry_entry() {
        assert_eq!(
            decoded(0x0002, &[0xfe, 0xff, 0, 0]),
            TypedValue::Integer16(-2)
        );
        assert_eq!(decoded(0x0002, &[0x05, 0x00]), TypedValue::Integer16(5));
        assert_eq!(
            decoded(0x0003, &(-7i32).to_le_bytes()),
            TypedValue::Integer32(-7)
        );
        assert_eq!(
            decoded(0x0004, &1.5f32.to_le_bytes()),
            TypedValue::Floating32(1.5)
        );
        assert_eq!(
            decoded(0x0005, &2.25f64.to_le_bytes()),
            TypedValue::Floating64(2.25)
        );
        assert_eq!(
            decoded(0x0006, &(-123_456_789i64).to_le_bytes()),
            TypedValue::Currency("-12345.6789".into())
        );
        assert_eq!(
            decoded(0x0007, &45_000.5f64.to_le_bytes()),
            TypedValue::FloatingTime(45_000.5)
        );
        assert_eq!(
            decoded(0x000a, &0x8004_010fu32.to_le_bytes()),
            TypedValue::ErrorCode(0x8004_010f)
        );
        assert_eq!(decoded(0x000b, &[1, 0, 0, 0]), TypedValue::Boolean(true));
        assert_eq!(decoded(0x000b, &[0]), TypedValue::Boolean(false));
        assert_eq!(
            decoded(0x000d, &0x0000_8044u32.to_le_bytes()),
            TypedValue::Object(ObjectReference {
                nid: 0x8044,
                size_bytes: None
            })
        );
        let descriptor = [0x44u8, 0x80, 0, 0, 0x10, 0x27, 0, 0];
        assert_eq!(
            decoded(0x000d, &descriptor),
            TypedValue::Object(ObjectReference {
                nid: 0x8044,
                size_bytes: Some(10_000)
            })
        );
        assert_eq!(
            decoded(0x0014, &(-9i64).to_le_bytes()),
            TypedValue::Integer64(-9)
        );
        assert_eq!(
            decoded(0x001f, &utf16z("Größe")),
            TypedValue::String("Größe".into())
        );
        assert_eq!(
            decoded(0x0040, &132_509_026_800_000_000u64.to_le_bytes()),
            TypedValue::Time(TimeValue {
                filetime: 132_509_026_800_000_000,
                utc: Some("2020-11-26T22:18:00Z".into()),
            })
        );
        let ps_public_strings = [
            0x29, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ];
        assert_eq!(
            decoded(0x0048, &ps_public_strings),
            TypedValue::Guid("00020329-0000-0000-c000-000000000046".into())
        );
        assert_eq!(
            decoded(0x0102, &[1, 2, 3]),
            TypedValue::Binary(BinaryReference { size_bytes: 3 })
        );
    }

    #[test]
    fn string8_honours_the_context_code_page_and_reports_lossy_text() {
        let (value, status) = decode_typed(0x8001_001e, &[0x80, 0x41, 0x00], Some("windows-1252"));
        assert_eq!(value, Some(TypedValue::String("\u{20ac}A".into())));
        assert_eq!(status, DecodeStatus::Decoded);
        let (value, status) = decode_typed(0x8001_001e, &[0xc3, 0x28], Some("utf-8"));
        assert_eq!(status, DecodeStatus::DecodedLossy);
        assert!(value.is_some());
        // Text after an embedded NUL is dropped, so the decoding is lossy.
        let mut embedded = utf16z("ab");
        embedded.extend(utf16z("cd"));
        let (value, status) = decode_typed(0x8001_001f, &embedded, None);
        assert_eq!(value, Some(TypedValue::String("ab".into())));
        assert_eq!(status, DecodeStatus::DecodedLossy);
        // Another encoding's byte-order mark never overrides the code page...
        let (value, _) = decode_typed(0x8001_001e, &[0xef, 0xbb, 0xbf, 0x41, 0], Some("gbk"));
        assert_eq!(value, Some(TypedValue::String("\u{9518}\u{7dfc}".into())));
        // ...while the code page's own mark is removed.
        let (value, status) =
            decode_typed(0x8001_001e, &[0xef, 0xbb, 0xbf, 0x41, 0], Some("utf-8"));
        assert_eq!(value, Some(TypedValue::String("A".into())));
        assert_eq!(status, DecodeStatus::Decoded);
        // String8 content after the terminator is dropped, so it is lossy.
        let (value, status) = decode_typed(0x8001_001e, b"ab\0cd\0", None);
        assert_eq!(value, Some(TypedValue::String("ab".into())));
        assert_eq!(status, DecodeStatus::DecodedLossy);
        let mut mv = 1u32.to_le_bytes().to_vec();
        mv.extend(8u32.to_le_bytes());
        mv.extend(b"ab\0cd");
        assert_eq!(
            decode_typed(0x8001_101e, &mv, None).1,
            DecodeStatus::DecodedLossy
        );
        // Selected properties keep the long-standing decoding used for routing.
        assert_eq!(
            crate::pst::mapi::decode_string8_with_status(&[0xef, 0xbb, 0xbf, 0x41], Some("gbk")).0,
            "A"
        );
        let lone_surrogate = 0xd800u16.to_le_bytes();
        assert_eq!(
            status_of(0x001f, &lone_surrogate),
            DecodeStatus::DecodedLossy
        );
    }

    fn status_of(prop_type: u16, raw: &[u8]) -> DecodeStatus {
        decode_typed(tag(prop_type), raw, None).1
    }

    #[test]
    fn decodes_every_multi_valued_family_in_source_order() {
        assert_eq!(
            decoded(0x1002, &[1, 0, 2, 0]),
            TypedValue::MultipleInteger16(vec![1, 2])
        );
        let longs: Vec<u8> = [3i32, -4].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(
            decoded(0x1003, &longs),
            TypedValue::MultipleInteger32(vec![3, -4])
        );
        let floats: Vec<u8> = [0.5f32].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(
            decoded(0x1004, &floats),
            TypedValue::MultipleFloating32(vec![0.5])
        );
        let doubles: Vec<u8> = [0.25f64, 4.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            decoded(0x1005, &doubles),
            TypedValue::MultipleFloating64(vec![0.25, 4.0])
        );
        assert_eq!(
            decoded(0x1006, &10_000i64.to_le_bytes()),
            TypedValue::MultipleCurrency(vec!["1.0000".into()])
        );
        assert_eq!(
            decoded(0x1007, &1.0f64.to_le_bytes()),
            TypedValue::MultipleFloatingTime(vec![1.0])
        );
        assert_eq!(
            decoded(0x1014, &[5u8, 0, 0, 0, 0, 0, 0, 0]),
            TypedValue::MultipleInteger64(vec![5])
        );
        assert_eq!(
            decoded(0x1040, &116_444_736_000_000_000u64.to_le_bytes()),
            TypedValue::MultipleTime(vec![TimeValue {
                filetime: 116_444_736_000_000_000,
                utc: Some("1970-01-01T00:00:00Z".into()),
            }])
        );
        assert_eq!(
            decoded(0x1048, &[0u8; 16]),
            TypedValue::MultipleGuid(vec!["00000000-0000-0000-0000-000000000000".into()])
        );
        assert_eq!(
            decoded(
                0x101f,
                &variable(&[&utf16z("Red"), &utf16z("Blue category")])
            ),
            TypedValue::MultipleString(vec!["Red".into(), "Blue category".into()])
        );
        assert_eq!(
            decoded(0x101e, &variable(&[b"one\0", b"", b"three"])),
            TypedValue::MultipleString(vec!["one".into(), "".into(), "three".into()])
        );
        assert_eq!(
            decoded(0x1102, &variable(&[&[0xab, 0xcd], &[]])),
            TypedValue::MultipleBinary(vec!["abcd".into(), "".into()])
        );
        assert_eq!(
            decoded(0x101f, &variable(&[])),
            TypedValue::MultipleString(vec![])
        );
        // An empty reference decodes as an empty list for every layout.
        assert_eq!(decoded(0x101f, &[]), TypedValue::MultipleString(vec![]));
        assert_eq!(decoded(0x1003, &[]), TypedValue::MultipleInteger32(vec![]));
    }

    #[test]
    fn malformed_values_fail_closed_with_an_explicit_status() {
        assert_eq!(status(0x0003, &[1, 2, 3]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x0002, &[1, 2, 3]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x0014, &[0; 7]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x0040, &[0; 9]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x0048, &[0; 15]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x000b, &[]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x000b, &[2, 0, 0, 0]), DecodeStatus::InvalidValue);
        // A heap ID in an object slot is not a node reference.
        assert_eq!(
            status(0x000d, &0x0000_0020u32.to_le_bytes()),
            DecodeStatus::ObjectDescriptorUnresolved
        );
        assert_eq!(status(0x000d, &[1, 2, 3]), DecodeStatus::MalformedLength);
        assert_eq!(status(0x001f, &[0x41]), DecodeStatus::MalformedLength);
        assert_eq!(
            status(0x0005, &f64::NAN.to_le_bytes()),
            DecodeStatus::NonFiniteFloat
        );
        assert_eq!(
            status(0x1005, &f64::INFINITY.to_le_bytes()),
            DecodeStatus::NonFiniteFloat
        );
        assert_eq!(status(0x1003, &[0; 6]), DecodeStatus::MalformedMultiValue);
        // Count larger than the offset table can hold.
        assert_eq!(
            status(0x101f, &[9, 0, 0, 0, 8, 0, 0, 0]),
            DecodeStatus::MalformedMultiValue
        );
        // First offset must point just past the table.
        let mut shifted = variable(&[b"ab"]);
        shifted[4] = 9;
        assert_eq!(status(0x101e, &shifted), DecodeStatus::MalformedMultiValue);
        // Decreasing offsets.
        let mut decreasing = variable(&[b"ab", b"cd"]);
        decreasing[8] = 11;
        assert_eq!(
            status(0x1102, &decreasing),
            DecodeStatus::MalformedMultiValue
        );
        // Count of zero with trailing bytes.
        assert_eq!(
            status(0x101f, &[0, 0, 0, 0, 1]),
            DecodeStatus::MalformedMultiValue
        );
        // A count the offset table cannot hold is malformed before allocation.
        assert_eq!(
            status(0x1102, &u32::MAX.to_le_bytes()),
            DecodeStatus::MalformedMultiValue
        );
        // A well-formed but oversized value is a limit, not corruption.
        let many = vec![0u8; 2 * (MAX_MULTI_VALUE_ELEMENTS + 1)];
        assert_eq!(status(0x1002, &many), DecodeStatus::MultiValueLimitExceeded);
        let empty_items = vec![&[][..]; MAX_MULTI_VALUE_ELEMENTS + 1];
        assert_eq!(
            status(0x1102, &variable(&empty_items)),
            DecodeStatus::MultiValueLimitExceeded
        );
        assert_eq!(status(0x00fb, &[1, 2]), DecodeStatus::OpaqueType);
        assert_eq!(status(0x0001, &[]), DecodeStatus::OpaqueType);
        assert_eq!(status(0x0099, &[1]), DecodeStatus::UnsupportedType);
        assert_eq!(status(0x1099, &[1]), DecodeStatus::UnsupportedType);
    }

    #[test]
    fn type_names_follow_ms_oxcdata() {
        assert_eq!(PropertyType::from_code(0x101f).name(), "PtypMultipleString");
        assert_eq!(PropertyType::from_code(0x1040).name(), "PtypMultipleTime");
        assert_eq!(PropertyType::from_code(0x0040).name(), "PtypTime");
        assert_eq!(PropertyType::from_code(0x1234).name(), "unsupported_0x1234");
    }

    #[test]
    fn time_values_outside_the_calendar_keep_only_raw_ticks() {
        assert_eq!(time_value(u64::MAX).utc, None);
        // Year 10000 has no RFC 3339 form.
        assert_eq!(time_value(2_650_467_744_000_000_000).utc, None);
        assert_eq!(
            time_value(2_650_467_743_990_000_000).utc.as_deref(),
            Some("9999-12-31T23:59:59Z")
        );
        assert_eq!(time_value(0).utc.as_deref(), Some("1601-01-01T00:00:00Z"));
    }

    #[test]
    fn typed_values_serialise_with_a_stable_kind_tag() {
        let json = serde_json::to_string(&TypedValue::MultipleInteger32(vec![1, 2])).unwrap();
        assert_eq!(json, r#"{"kind":"multiple_integer32","value":[1,2]}"#);
        let json =
            serde_json::to_string(&TypedValue::Binary(BinaryReference { size_bytes: 3 })).unwrap();
        assert_eq!(json, r#"{"kind":"binary","value":{"size_bytes":3}}"#);
    }
}
