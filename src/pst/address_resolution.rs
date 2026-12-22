//! Offline address resolution from PST-contained evidence.
//!
//! An identity (a recipient row, or the sender, sent-representing,
//! received-by or received-representing identity of a message) may carry a
//! stored SMTP address, a native e-mail address with its address type, and an
//! EntryID. This module chooses the SMTP address, if the PST establishes one,
//! by a fixed order and records which properties it used. It never derives an
//! address by guessing: a native address that is not SMTP stays native, and the
//! upper-cased SearchKey is not used as an address source.
//!
//! Classifications:
//!
//! - `smtp_stored_directly`: a stored SMTP property, or a native address whose
//!   stored address type is `SMTP`;
//! - `smtp_derived_from_entryid`: a one-off EntryID ([MS-OXCDATA] 2.2.5.1)
//!   whose address type is `SMTP`;
//! - `native_exchange_address_only`: an Exchange (`EX`) native address or an
//!   Address Book EntryID ([MS-OXCDATA] 2.2.5.2) X.500 DN, with no SMTP address
//!   in the PST; an SMTP address needs the Exchange directory;
//! - `native_address_only`: a native address of another or no stated type;
//! - `external_directory_enrichment_required`: only an EntryID from another
//!   address-book provider, which this PST cannot resolve;
//! - `unresolved`: the identity is named or referenced, but no address is
//!   readable.

use crate::pst::mapi::{decode_string8_exact, MapiValue};
use crate::pst::property_context::{PropertyContext, UNRESOLVED_REFERENCE_STATUS};

pub const SMTP_STORED_DIRECTLY: &str = "smtp_stored_directly";
pub const SMTP_DERIVED_FROM_ENTRYID: &str = "smtp_derived_from_entryid";
pub const NATIVE_EXCHANGE_ADDRESS_ONLY: &str = "native_exchange_address_only";
pub const NATIVE_ADDRESS_ONLY: &str = "native_address_only";
pub const EXTERNAL_DIRECTORY_ENRICHMENT_REQUIRED: &str = "external_directory_enrichment_required";
pub const UNRESOLVED: &str = "unresolved";

/// [MS-OXCDATA] 2.2.5.1 one-off EntryID provider UID.
const ONE_OFF_PROVIDER: [u8; 16] = [
    0x81, 0x2b, 0x1f, 0xa4, 0xbe, 0xa3, 0x10, 0x19, 0x9d, 0x6e, 0x00, 0xdd, 0x01, 0x0f, 0x54, 0x02,
];
/// [MS-OXCDATA] 2.2.5.2 Address Book EntryID provider UID.
const ADDRESS_BOOK_PROVIDER: [u8; 16] = [
    0xdc, 0xa7, 0x40, 0xc8, 0xc0, 0x42, 0x10, 0x1a, 0xb4, 0xb9, 0x08, 0x00, 0x2b, 0x2f, 0xe1, 0x82,
];
/// [MS-OXCDATA] 2.2.5.3 contact address or personal distribution list
/// EntryID provider UID: an address in a Contacts folder, not a directory.
const CONTACT_PROVIDER: [u8; 16] = [
    0xfe, 0x42, 0xaa, 0x0a, 0x18, 0xc7, 0x1a, 0x10, 0xe8, 0x85, 0x0b, 0x65, 0x1c, 0x24, 0x00, 0x00,
];
/// One-off flags bit: the three strings are UTF-16LE.
const ONE_OFF_UNICODE: u16 = 0x8000;
/// One-off flags bits [MS-OXCDATA] 2.2.5.1 reserves (the two Pad fields and
/// R), read as the little-endian word: Outlook writes e.g. `0x9001`.
const ONE_OFF_RESERVED: u16 = 0x6f80;
/// The value MAPI stores as an SMTP address when it has none.
const SMTP_PLACEHOLDER: &str = "Unknown";

const PT_UNICODE: u32 = 0x001f;
const PT_STRING8: u32 = 0x001e;
const PT_BINARY: u32 = 0x0102;

/// What an EntryID's bytes are, read strictly by its provider UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedEntryId {
    OneOff {
        display_name: String,
        address_type: String,
        email_address: String,
    },
    AddressBook {
        object_type: u32,
        x500_dn: String,
    },
    /// A contact or personal distribution list in a Contacts folder.
    Contact,
    /// A well-formed header naming a provider this PST cannot resolve.
    OtherProvider,
    /// The bytes do not match the layout their provider UID requires.
    Malformed,
    /// The value could not be read from the PST.
    Unreadable,
}

impl ParsedEntryId {
    fn evidence_kind(&self) -> &'static str {
        match self {
            Self::OneOff { .. } => "one_off",
            Self::AddressBook { .. } => "address_book",
            Self::Contact => "contact",
            Self::OtherProvider => "unsupported_provider",
            Self::Malformed => "malformed",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Parse an EntryID. A one-off EntryID's 8-bit strings decode with `charset`.
pub fn parse_entry_id(raw: &[u8], charset: Option<&str>) -> ParsedEntryId {
    // abFlags (4 bytes) then ProviderUID (16 bytes).
    let (Some(flags), Some(provider)) = (raw.get(0..4), raw.get(4..20)) else {
        return ParsedEntryId::Malformed;
    };
    if provider == ONE_OFF_PROVIDER {
        if flags != [0; 4] {
            return ParsedEntryId::Malformed;
        }
        parse_one_off(&raw[20..], charset).unwrap_or(ParsedEntryId::Malformed)
    } else if provider == ADDRESS_BOOK_PROVIDER {
        if flags != [0; 4] {
            return ParsedEntryId::Malformed;
        }
        parse_address_book(&raw[20..]).unwrap_or(ParsedEntryId::Malformed)
    } else if flags[1..] != [0; 3] || provider == [0; 16] || raw.len() <= 20 {
        // [MS-OXCDATA] 2.2.5: a stored EntryID's flag bytes are zero (the
        // first is not checked for providers PSTD does not read), a provider
        // UID is never all zero, and provider data follows it.
        ParsedEntryId::Malformed
    } else if provider == CONTACT_PROVIDER {
        // [MS-OXCDATA] 2.2.5.3 and 2.2.5.4: zero flags, version 3, a contact
        // (4) with an email or fax index 0 to 5, or a personal distribution
        // list (5) with index 0xFF, then the contained object's EntryID,
        // which Outlook may follow with 3 unused bytes, and which must be a
        // message's.
        let word = |at: usize| {
            raw.get(at..at + 4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("4")))
        };
        let typed = matches!(
            (word(24), word(28)),
            (Some(4), Some(0..=5)) | (Some(5), Some(0xff))
        );
        let contained = word(32)
            .and_then(|count| usize::try_from(count).ok())
            .and_then(|count| {
                let extra = raw.len().checked_sub(36)?.checked_sub(count)?;
                (extra == 0 || extra == 3).then(|| &raw[36..36 + count])
            })
            .is_some_and(message_entry_id);
        if flags == [0; 4] && word(20) == Some(3) && typed && contained {
            ParsedEntryId::Contact
        } else {
            ParsedEntryId::Malformed
        }
    } else {
        ParsedEntryId::OtherProvider
    }
}

/// The provider UID of every public folder store's EntryIDs
/// ([MS-OXCDATA] 2.2.4.2).
const PUBLIC_STORE_PROVIDER: [u8; 16] = [
    0x1a, 0x44, 0x73, 0x90, 0xaa, 0x66, 0x11, 0xcd, 0x9b, 0xc8, 0x00, 0xaa, 0x00, 0x2f, 0xc4, 0x5a,
];

/// A message's EntryID as a contact or distribution list EntryID contains it:
/// a PST's own, zero flags, the store's UID and a normal message's NID with
/// a nonzero index ([MS-PST] 2.4.3.2 and 2.2.2.1), or a mailbox's, zero
/// flags and pads and a message type ([MS-OXCDATA] 2.2.4.2): a private
/// message's under a mailbox's own provider UID, or a public or ghosted
/// ("wacky") one's under the public store's.
fn message_entry_id(raw: &[u8]) -> bool {
    const NID_TYPE_NORMAL_MESSAGE: u32 = 0x04;
    let nonzero = |bytes: &[u8]| bytes.iter().any(|byte| *byte != 0);
    match raw.len() {
        24 => {
            let nid = u32::from_le_bytes(raw[20..24].try_into().expect("4 bytes"));
            raw[..4] == [0; 4]
                && nonzero(&raw[4..20])
                && nid & 0x1f == NID_TYPE_NORMAL_MESSAGE
                && nid >> 5 != 0
        }
        70 => {
            let public = raw[4..20] == PUBLIC_STORE_PROVIDER;
            raw[..4] == [0; 4]
                && nonzero(&raw[4..20])
                && match raw[20..22] {
                    [0x07, 0] => !public,
                    [0x09, 0] | [0x0b, 0] => public,
                    _ => false,
                }
                && raw[44..46] == [0; 2]
                && raw[68..70] == [0; 2]
        }
        _ => false,
    }
}

fn parse_one_off(body: &[u8], charset: Option<&str>) -> Option<ParsedEntryId> {
    let version = u16::from_le_bytes(body.get(0..2)?.try_into().ok()?);
    let flags = u16::from_le_bytes(body.get(2..4)?.try_into().ok()?);
    if version != 0 || flags & ONE_OFF_RESERVED != 0 {
        return None;
    }
    let mut rest = &body[4..];
    let mut strings = Vec::with_capacity(3);
    for _ in 0..3 {
        // A string that does not decode cleanly makes the EntryID malformed.
        let (value, tail) = if flags & ONE_OFF_UNICODE != 0 {
            let units = rest.as_chunks::<2>().0;
            let end = units.iter().position(|unit| *unit == [0, 0])?;
            let text = String::from_utf16(
                &units[..end]
                    .iter()
                    .map(|unit| u16::from_le_bytes(*unit))
                    .collect::<Vec<_>>(),
            )
            .ok()?;
            (text, &rest[end * 2 + 2..])
        } else {
            let end = rest.iter().position(|byte| *byte == 0)?;
            let (text, had_errors) = decode_string8_exact(&rest[..end], charset);
            if had_errors {
                return None;
            }
            (text, &rest[end + 1..])
        };
        strings.push(value);
        rest = tail;
    }
    // The three strings are the whole remainder of the EntryID.
    if !rest.is_empty() {
        return None;
    }
    let email_address = strings.pop()?;
    let address_type = strings.pop()?;
    let display_name = strings.pop()?;
    Some(ParsedEntryId::OneOff {
        display_name,
        address_type,
        email_address,
    })
}

fn parse_address_book(body: &[u8]) -> Option<ParsedEntryId> {
    let version = u32::from_le_bytes(body.get(0..4)?.try_into().ok()?);
    let object_type = u32::from_le_bytes(body.get(4..8)?.try_into().ok()?);
    if version != 1 {
        return None;
    }
    // The address book object types that [MS-OXCDATA] 2.2.5.2 defines.
    if !matches!(object_type, 0x00..=0x06 | 0x100..=0x102 | 0x200) {
        return None;
    }
    let dn = &body[8..];
    // X500DN: a printable ASCII DN, starting with `/`, whose terminator ends
    // the EntryID.
    let end = dn.iter().position(|byte| *byte == 0)?;
    if end + 1 != dn.len()
        || dn.first() != Some(&b'/')
        || !dn[..end].iter().all(|byte| (0x20..0x7f).contains(byte))
    {
        return None;
    }
    Some(ParsedEntryId::AddressBook {
        object_type,
        x500_dn: String::from_utf8(dn[..end].to_vec()).ok()?,
    })
}

/// The stored properties of one identity, each with the name of the property
/// it was read from.
#[derive(Debug, Default)]
pub struct IdentitySources {
    pub named: bool,
    pub smtp_address: Option<(String, &'static str)>,
    pub email_address: Option<(String, &'static str)>,
    pub address_type: Option<(String, &'static str)>,
    /// An address type is stored but cannot be read, so whether an EntryID
    /// agrees with it is unknown.
    pub address_type_unreadable: bool,
    pub entry_id: Option<(ParsedEntryId, &'static str)>,
    /// Address properties that are present but cannot be read.
    pub unreadable: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressResolution {
    pub smtp_address: Option<String>,
    pub status: &'static str,
    /// The properties used, joined by `+`. A lower-precedence source that names
    /// a different SMTP address is listed after `; conflicting=`.
    pub evidence: String,
    /// A native address and its type named only by an EntryID, for an
    /// identity whose PST stores no native address property: the X.500 DN of
    /// an Address Book EntryID (`EX`), or a one-off EntryID's own address and
    /// type, if any. None when a stored address type contradicts it.
    pub entry_id_native_address: Option<(String, Option<String>)>,
}

/// Whether two SMTP addresses name one mailbox: the local part as stored,
/// the domain in any case ([RFC 5321] 2.4).
fn same_mailbox(left: &str, right: &str) -> bool {
    match (left.rsplit_once('@'), right.rsplit_once('@')) {
        (Some((left_local, left_domain)), Some((right_local, right_domain))) => {
            left_local == right_local && left_domain.eq_ignore_ascii_case(right_domain)
        }
        _ => left == right,
    }
}

/// Resolve one identity. `None` means the identity is absent: no name and no
/// address property.
pub fn resolve(sources: &IdentitySources) -> Option<AddressResolution> {
    let stored_type = sources.address_type.as_ref();
    let typed =
        |wanted: &str| stored_type.is_some_and(|(value, _)| value.eq_ignore_ascii_case(wanted));
    let one_off = match &sources.entry_id {
        Some((
            ParsedEntryId::OneOff {
                address_type,
                email_address,
                ..
            },
            name,
        )) if !email_address.trim().is_empty() => {
            Some((address_type.trim(), email_address.trim(), *name))
        }
        _ => None,
    };
    let (entry_native, type_conflict) = entry_id_native(sources);
    // Notes on sources that were present but not used, in a fixed order.
    let mut notes = Vec::new();
    if type_conflict {
        if let Some((_, name)) = &sources.entry_id {
            notes.push(format!("entry_id_type_conflict={name}"));
        }
    }

    // SMTP candidates, in precedence order. MAPI's placeholder is not one.
    let mut smtp = Vec::new();
    match &sources.smtp_address {
        Some((address, name)) if address.eq_ignore_ascii_case(SMTP_PLACEHOLDER) => {
            notes.push(format!("placeholder={name}"))
        }
        Some((address, name)) => {
            smtp.push((address.clone(), SMTP_STORED_DIRECTLY, name.to_string()))
        }
        None => {}
    }
    // The EntryID is evidence whenever it supplies the native address.
    let entry_source = entry_native.as_ref().and_then(|_| {
        let (entry_id, name) = sources.entry_id.as_ref()?;
        Some(format!("{name}:{}", entry_id.evidence_kind()))
    });
    let finish = |status, evidence: String, smtp_address: Option<String>, conflicting: &[&str]| {
        let mut evidence = match &entry_source {
            Some(entry) if !evidence.contains(entry.as_str()) => format!("{evidence}+{entry}"),
            _ => evidence,
        };
        if !conflicting.is_empty() {
            evidence.push_str(&format!("; conflicting={}", conflicting.join(",")));
        }
        for note in &notes {
            evidence.push_str(&format!("; {note}"));
        }
        // An EntryID that cannot be read is noted unless it is the evidence.
        let mut unreadable = sources.unreadable.clone();
        if let Some((ParsedEntryId::Unreadable, name)) = &sources.entry_id {
            if !evidence.contains(&format!("{name}:unreadable")) {
                unreadable.push(name);
            }
        }
        if !unreadable.is_empty() {
            evidence.push_str(&format!("; unreadable={}", unreadable.join(",")));
        }
        Some(AddressResolution {
            smtp_address,
            status,
            evidence,
            entry_id_native_address: entry_native.clone(),
        })
    };
    if let (Some((address, email)), true) = (&sources.email_address, typed("SMTP")) {
        let type_name = stored_type.map(|(_, name)| *name).unwrap_or_default();
        smtp.push((
            address.clone(),
            SMTP_STORED_DIRECTLY,
            format!("{email}+{type_name}"),
        ));
    }
    // A one-off the stored type contradicts, or may, gives no address.
    let one_off_trusted = !type_conflict && !sources.address_type_unreadable;
    if let (Some((address_type, address, name)), true) = (one_off, one_off_trusted) {
        if address_type.eq_ignore_ascii_case("SMTP") {
            smtp.push((
                address.to_string(),
                SMTP_DERIVED_FROM_ENTRYID,
                format!("{name}:one_off"),
            ));
        }
    }
    if let Some((address, status, evidence)) = smtp.first() {
        let conflicting: Vec<&str> = smtp[1..]
            .iter()
            .filter(|(other, _, _)| !same_mailbox(other, address))
            .map(|(_, _, evidence)| evidence.as_str())
            .collect();
        return finish(
            status,
            evidence.clone(),
            Some(address.clone()),
            &conflicting,
        );
    }

    let native = |status, evidence: String| finish(status, evidence, None, &[]);
    if let Some((_, email)) = &sources.email_address {
        return match stored_type {
            Some((value, type_name)) => native(
                if value.eq_ignore_ascii_case("EX") {
                    NATIVE_EXCHANGE_ADDRESS_ONLY
                } else {
                    NATIVE_ADDRESS_ONLY
                },
                format!("{email}+{type_name}"),
            ),
            // With no stored type, an Address Book EntryID still says the
            // identity is an Exchange one; an unreadable type may say not.
            None => match &sources.entry_id {
                Some((ParsedEntryId::AddressBook { .. }, name))
                    if !sources.address_type_unreadable =>
                {
                    native(
                        NATIVE_EXCHANGE_ADDRESS_ONLY,
                        format!("{email}+{name}:address_book"),
                    )
                }
                _ => native(NATIVE_ADDRESS_ONLY, email.to_string()),
            },
        };
    }
    if let Some((entry_id, name)) = &sources.entry_id {
        let evidence = format!("{name}:{}", entry_id.evidence_kind());
        // An EntryID naming a type the stored type contradicts, or may,
        // establishes nothing.
        let typed_entry = matches!(
            entry_id,
            ParsedEntryId::AddressBook { .. } | ParsedEntryId::OneOff { .. }
        );
        if typed_entry && (type_conflict || sources.address_type_unreadable) {
            return native(UNRESOLVED, evidence);
        }
        return match entry_id {
            ParsedEntryId::AddressBook { .. } => native(NATIVE_EXCHANGE_ADDRESS_ONLY, evidence),
            ParsedEntryId::OneOff { .. } => match one_off {
                Some((address_type, _, _)) if address_type.eq_ignore_ascii_case("EX") => {
                    native(NATIVE_EXCHANGE_ADDRESS_ONLY, evidence)
                }
                Some(_) => native(NATIVE_ADDRESS_ONLY, evidence),
                None => native(UNRESOLVED, evidence),
            },
            ParsedEntryId::OtherProvider => {
                native(EXTERNAL_DIRECTORY_ENRICHMENT_REQUIRED, evidence)
            }
            ParsedEntryId::Contact | ParsedEntryId::Malformed | ParsedEntryId::Unreadable => {
                native(UNRESOLVED, evidence)
            }
        };
    }
    if sources.named
        || sources.address_type.is_some()
        || sources.smtp_address.is_some()
        || !sources.unreadable.is_empty()
    {
        return native(UNRESOLVED, "none".to_string());
    }
    None
}

/// The native address and type an EntryID names, when no native address is
/// stored; and whether a stored address type contradicts the EntryID, which
/// then fills nothing.
#[allow(clippy::type_complexity)]
fn entry_id_native(sources: &IdentitySources) -> (Option<(String, Option<String>)>, bool) {
    if sources.address_type_unreadable {
        return (None, false);
    }
    let named = match &sources.entry_id {
        Some((ParsedEntryId::AddressBook { x500_dn, .. }, _)) => {
            Some((x500_dn.clone(), Some("EX".to_string())))
        }
        Some((
            ParsedEntryId::OneOff {
                address_type,
                email_address,
                ..
            },
            _,
        )) => clean(email_address.clone()).map(|address| (address, clean(address_type.clone()))),
        _ => None,
    };
    let conflict = match (&named, &sources.address_type) {
        (Some((_, kind)), Some((stored, _))) => !kind
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case(stored)),
        _ => false,
    };
    if conflict || sources.email_address.is_some() {
        (None, conflict)
    } else {
        (named, false)
    }
}

/// The message-level identities and their [MS-OXOMSG] properties.
#[derive(Debug, Clone, Copy)]
pub struct MessageIdentity {
    pub name: u16,
    pub smtp_address: (u16, &'static str),
    pub email_address: (u16, &'static str),
    pub address_type: (u16, &'static str),
    pub entry_id: (u16, &'static str),
}

pub const SENDER: MessageIdentity = MessageIdentity {
    name: 0x0c1a,
    smtp_address: (0x5d01, "PidTagSenderSmtpAddress"),
    email_address: (0x0c1f, "PidTagSenderEmailAddress"),
    address_type: (0x0c1e, "PidTagSenderAddressType"),
    entry_id: (0x0c19, "PidTagSenderEntryId"),
};
pub const SENT_REPRESENTING: MessageIdentity = MessageIdentity {
    name: 0x0042,
    smtp_address: (0x5d02, "PidTagSentRepresentingSmtpAddress"),
    email_address: (0x0065, "PidTagSentRepresentingEmailAddress"),
    address_type: (0x0064, "PidTagSentRepresentingAddressType"),
    entry_id: (0x0041, "PidTagSentRepresentingEntryId"),
};
pub const RECEIVED_BY: MessageIdentity = MessageIdentity {
    name: 0x0040,
    smtp_address: (0x5d07, "PidTagReceivedBySmtpAddress"),
    email_address: (0x0076, "PidTagReceivedByEmailAddress"),
    address_type: (0x0075, "PidTagReceivedByAddressType"),
    entry_id: (0x003f, "PidTagReceivedByEntryId"),
};
pub const RECEIVED_REPRESENTING: MessageIdentity = MessageIdentity {
    name: 0x0044,
    smtp_address: (0x5d08, "PidTagReceivedRepresentingSmtpAddress"),
    email_address: (0x0078, "PidTagReceivedRepresentingEmailAddress"),
    address_type: (0x0077, "PidTagReceivedRepresentingAddressType"),
    entry_id: (0x0043, "PidTagReceivedRepresentingEntryId"),
};

const IDENTITIES: [MessageIdentity; 4] = [
    SENDER,
    SENT_REPRESENTING,
    RECEIVED_BY,
    RECEIVED_REPRESENTING,
];

/// Whether a property tag is identity evidence this module reads, so a
/// projection that keeps only selected properties keeps it too.
pub fn is_identity_evidence_tag(tag: u32) -> bool {
    let id = (tag >> 16) as u16;
    let kind = tag & 0xffff;
    IDENTITIES.iter().any(|identity| {
        ((kind == PT_UNICODE || kind == PT_STRING8)
            && (id == identity.name || id == identity.smtp_address.0))
            || (kind == PT_BINARY && id == identity.entry_id.0)
    })
}

/// Resolve a message-level identity from the message's Property Context.
pub fn resolve_message_identity(
    properties: &PropertyContext,
    identity: MessageIdentity,
    charset: Option<&str>,
) -> Option<AddressResolution> {
    let string = |(id, name): (u16, &'static str)| {
        context_string(properties, id, charset).map(|value| (value, name))
    };
    let entry_id = {
        let (id, name) = identity.entry_id;
        properties
            .value((u32::from(id) << 16) | PT_BINARY)
            .and_then(|value| match (&value.decoded, value.status.as_str()) {
                (_, UNRESOLVED_REFERENCE_STATUS) => Some(ParsedEntryId::Unreadable),
                // An empty EntryID is no EntryID.
                (Some(MapiValue::Binary(bytes)), _) => {
                    (!bytes.is_empty()).then(|| parse_entry_id(bytes, charset))
                }
                _ => (!value.raw.is_empty()).then(|| parse_entry_id(&value.raw, charset)),
            })
            .map(|parsed| (parsed, name))
    };
    // A property that gave no value is unreadable when a cell cannot be read,
    // its stored Unicode bytes are not UTF-16, or its stored 8-bit bytes do
    // not decode exactly.
    let unusable = |(id, _): (u16, &'static str)| {
        let base = u32::from(id) << 16;
        let unicode = properties.value(base | PT_UNICODE);
        let string8 = properties.value(base | PT_STRING8);
        [unicode, string8]
            .iter()
            .flatten()
            .any(|value| value.status == UNRESOLVED_REFERENCE_STATUS)
            || unicode
                .is_some_and(|value| value.decoded.is_none() && strict_utf16(&value.raw).is_none())
            || string8.is_some_and(|value| {
                value.decoded.is_none() && exact_string8(&value.raw, charset).is_none()
            })
    };
    let smtp_address = string(identity.smtp_address);
    let email_address = string(identity.email_address);
    let address_type = string(identity.address_type);
    let mut unreadable = Vec::new();
    for (value, property) in [
        (smtp_address.is_none(), identity.smtp_address),
        (email_address.is_none(), identity.email_address),
        (address_type.is_none(), identity.address_type),
    ] {
        if value && unusable(property) {
            unreadable.push(property.1);
        }
    }
    resolve(&IdentitySources {
        named: context_string(properties, identity.name, charset).is_some()
            || unusable((identity.name, "")),
        address_type_unreadable: address_type.is_none() && unusable(identity.address_type),
        smtp_address,
        email_address,
        address_type,
        entry_id,
        unreadable,
    })
}

/// A string property: the first of its Unicode value and its 8-bit twin that
/// can be read and is not blank. A value the context decoded is used as
/// decoded; stored bytes must be whole UTF-16, or decode exactly in the
/// message's code page. Unreadable cells give no value.
fn context_string(properties: &PropertyContext, id: u16, charset: Option<&str>) -> Option<String> {
    let base = u32::from(id) << 16;
    let read = |kind: u32| {
        let value = properties
            .value(base | kind)
            .filter(|value| value.status != UNRESOLVED_REFERENCE_STATUS)?;
        match &value.decoded {
            Some(MapiValue::String(text)) => Some(text.clone()),
            _ if kind == PT_UNICODE => strict_utf16(&value.raw),
            _ => exact_string8(&value.raw, charset),
        }
    };
    read(PT_UNICODE)
        .and_then(clean)
        .or_else(|| read(PT_STRING8).and_then(clean))
}

/// Stored 8-bit bytes decoded exactly in the message's code page, or none.
fn exact_string8(raw: &[u8], charset: Option<&str>) -> Option<String> {
    let (text, had_errors) = decode_string8_exact(raw, charset);
    (!had_errors).then_some(text)
}

/// Stored UTF-16LE up to its first NUL, or none when the bytes are not whole,
/// valid UTF-16 or anything but NULs follows the first.
fn strict_utf16(raw: &[u8]) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    if units[end..].iter().any(|unit| *unit != 0) {
        return None;
    }
    String::from_utf16(&units[..end]).ok()
}

/// Trim terminators and surrounding space; an empty value is absent.
pub fn clean(value: String) -> Option<String> {
    let cleaned = value.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::property_context::PropertyValue;

    #[test]
    fn stored_utf16_is_read_only_when_whole() {
        let units =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        assert_eq!(strict_utf16(&units("ann@x\0\0")).as_deref(), Some("ann@x"));
        assert_eq!(strict_utf16(&units("ann@x\0junk")), None);
        assert_eq!(strict_utf16(&[0x61, 0, 0x62]), None);
        assert_eq!(strict_utf16(&[0x00, 0xd8]), None);
    }

    fn utf16z(value: &str) -> Vec<u8> {
        value
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn one_off(unicode: bool, name: &str, kind: &str, address: &str) -> Vec<u8> {
        let mut raw = vec![0; 4];
        raw.extend(ONE_OFF_PROVIDER);
        raw.extend(0u16.to_le_bytes());
        raw.extend(if unicode { 0x8001u16 } else { 0x0001 }.to_le_bytes());
        for value in [name, kind, address] {
            if unicode {
                raw.extend(utf16z(value));
            } else {
                raw.extend(value.as_bytes());
                raw.push(0);
            }
        }
        raw
    }

    fn address_book(dn: &str) -> Vec<u8> {
        let mut raw = vec![0; 4];
        raw.extend(ADDRESS_BOOK_PROVIDER);
        raw.extend(1u32.to_le_bytes());
        raw.extend(0u32.to_le_bytes());
        raw.extend(dn.as_bytes());
        raw.push(0);
        raw
    }

    #[test]
    fn parses_one_off_entry_ids_in_both_string_forms() {
        for unicode in [true, false] {
            assert_eq!(
                parse_entry_id(&one_off(unicode, "Ann", "SMTP", "ann@example.test"), None),
                ParsedEntryId::OneOff {
                    display_name: "Ann".into(),
                    address_type: "SMTP".into(),
                    email_address: "ann@example.test".into(),
                }
            );
        }
    }

    #[test]
    fn parses_address_book_entry_ids() {
        assert_eq!(
            parse_entry_id(&address_book("/O=ORG/OU=SITE/CN=RECIPIENTS/CN=ANN"), None),
            ParsedEntryId::AddressBook {
                object_type: 0,
                x500_dn: "/O=ORG/OU=SITE/CN=RECIPIENTS/CN=ANN".into(),
            }
        );
    }

    #[test]
    fn rejects_entry_ids_that_do_not_match_their_provider_layout() {
        let valid = one_off(true, "Ann", "SMTP", "ann@example.test");
        // Truncated before the provider UID ends.
        assert_eq!(parse_entry_id(&valid[..19], None), ParsedEntryId::Malformed);
        // A missing final terminator.
        assert_eq!(
            parse_entry_id(&valid[..valid.len() - 2], None),
            ParsedEntryId::Malformed
        );
        // Bytes after the third string.
        let mut trailing = valid.clone();
        trailing.extend([0, 0]);
        assert_eq!(parse_entry_id(&trailing, None), ParsedEntryId::Malformed);
        // Nonzero abFlags and an unknown version.
        let mut flagged = valid.clone();
        flagged[0] = 1;
        assert_eq!(parse_entry_id(&flagged, None), ParsedEntryId::Malformed);
        let mut versioned = valid;
        versioned[20] = 1;
        assert_eq!(parse_entry_id(&versioned, None), ParsedEntryId::Malformed);

        let book = address_book("/O=ORG/CN=ANN");
        let mut wrong_version = book.clone();
        wrong_version[20] = 2;
        assert_eq!(
            parse_entry_id(&wrong_version, None),
            ParsedEntryId::Malformed
        );
        let mut trailing = book.clone();
        trailing.push(0);
        assert_eq!(parse_entry_id(&trailing, None), ParsedEntryId::Malformed);
        assert_eq!(
            parse_entry_id(&address_book(""), None),
            ParsedEntryId::Malformed
        );

        let mut other = book.clone();
        other[4] ^= 0xff;
        assert_eq!(parse_entry_id(&other, None), ParsedEntryId::OtherProvider);
        // A zeroed header, reserved flag bits, or no provider data after it.
        assert_eq!(parse_entry_id(&[0; 24], None), ParsedEntryId::Malformed);
        let mut reserved = other.clone();
        reserved[2] = 1;
        assert_eq!(parse_entry_id(&reserved, None), ParsedEntryId::Malformed);
        assert_eq!(parse_entry_id(&other[..20], None), ParsedEntryId::Malformed);
        // An unknown object type, or a DN that is not a printable path.
        let mut typed = book;
        typed[24] = 7;
        assert_eq!(parse_entry_id(&typed, None), ParsedEntryId::Malformed);
        assert_eq!(
            parse_entry_id(&address_book("O=ORG"), None),
            ParsedEntryId::Malformed
        );
        assert_eq!(
            parse_entry_id(&address_book("/O=\x01"), None),
            ParsedEntryId::Malformed
        );
        // A one-off string that is not valid UTF-16.
        let mut surrogate = one_off(true, "Ann", "SMTP", "a");
        let at = surrogate.len() - 4;
        surrogate[at..at + 2].copy_from_slice(&0xd800u16.to_le_bytes());
        assert_eq!(parse_entry_id(&surrogate, None), ParsedEntryId::Malformed);
    }

    fn sources() -> IdentitySources {
        IdentitySources {
            named: true,
            ..IdentitySources::default()
        }
    }

    fn resolution(sources: &IdentitySources) -> (Option<String>, &'static str, String) {
        let resolved = resolve(sources).unwrap();
        (resolved.smtp_address, resolved.status, resolved.evidence)
    }

    #[test]
    fn resolves_by_a_fixed_precedence_and_records_its_evidence() {
        let mut identity = sources();
        identity.smtp_address = Some(("ann@example.test".into(), "PidTagSmtpAddress"));
        identity.email_address = Some(("/O=ORG/CN=ANN".into(), "PidTagEmailAddress"));
        identity.address_type = Some(("EX".into(), "PidTagAddressType"));
        assert_eq!(
            resolution(&identity),
            (
                Some("ann@example.test".to_string()),
                SMTP_STORED_DIRECTLY,
                "PidTagSmtpAddress".into()
            )
        );

        let mut identity = sources();
        identity.email_address = Some(("ann@example.test".into(), "PidTagEmailAddress"));
        identity.address_type = Some(("smtp".into(), "PidTagAddressType"));
        assert_eq!(
            resolution(&identity),
            (
                Some("ann@example.test".to_string()),
                SMTP_STORED_DIRECTLY,
                "PidTagEmailAddress+PidTagAddressType".into()
            )
        );

        let mut identity = sources();
        identity.entry_id = Some((
            parse_entry_id(&one_off(true, "Ann", "SMTP", "ann@example.test"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity),
            (
                Some("ann@example.test".to_string()),
                SMTP_DERIVED_FROM_ENTRYID,
                "PidTagEntryId:one_off".into()
            )
        );
    }

    #[test]
    fn keeps_native_addresses_native_and_names_what_is_missing() {
        let mut identity = sources();
        identity.email_address = Some(("/O=ORG/CN=ANN".into(), "PidTagEmailAddress"));
        identity.address_type = Some(("EX".into(), "PidTagAddressType"));
        identity.entry_id = Some((
            parse_entry_id(&address_book("/O=ORG/CN=ANN"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity),
            (
                None,
                NATIVE_EXCHANGE_ADDRESS_ONLY,
                "PidTagEmailAddress+PidTagAddressType".into()
            )
        );

        // An address with an @ but no stated type is not relabelled as SMTP.
        let mut identity = sources();
        identity.email_address = Some(("ann@example.test".into(), "PidTagEmailAddress"));
        assert_eq!(
            resolution(&identity),
            (None, NATIVE_ADDRESS_ONLY, "PidTagEmailAddress".into())
        );

        let mut identity = sources();
        identity.entry_id = Some((
            parse_entry_id(&address_book("/O=ORG/CN=ANN"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity),
            (
                None,
                NATIVE_EXCHANGE_ADDRESS_ONLY,
                "PidTagEntryId:address_book".into()
            )
        );
        // The DN is kept: the EntryID is the only place the PST stores it.
        assert_eq!(
            resolve(&identity).unwrap().entry_id_native_address,
            Some(("/O=ORG/CN=ANN".to_string(), Some("EX".to_string())))
        );

        let mut identity = sources();
        let mut other = address_book("/O=ORG/CN=ANN");
        other[4] ^= 0xff;
        identity.entry_id = Some((parse_entry_id(&other, None), "PidTagEntryId"));
        assert_eq!(
            resolution(&identity),
            (
                None,
                EXTERNAL_DIRECTORY_ENRICHMENT_REQUIRED,
                "PidTagEntryId:unsupported_provider".into()
            )
        );

        let mut identity = sources();
        identity.entry_id = Some((ParsedEntryId::Malformed, "PidTagEntryId"));
        assert_eq!(
            resolution(&identity),
            (None, UNRESOLVED, "PidTagEntryId:malformed".into())
        );

        assert_eq!(resolution(&sources()), (None, UNRESOLVED, "none".into()));
        assert_eq!(resolve(&IdentitySources::default()), None);
    }

    #[test]
    fn reports_lower_precedence_sources_that_disagree() {
        let mut identity = sources();
        identity.smtp_address = Some(("ann@example.test".into(), "PidTagSmtpAddress"));
        identity.entry_id = Some((
            parse_entry_id(&one_off(false, "Ann", "SMTP", "ann@EXAMPLE.test"), None),
            "PidTagEntryId",
        ));
        // Only the domain is compared in any case; the EntryID also names
        // the native address the record keeps.
        assert_eq!(
            resolution(&identity).2,
            "PidTagSmtpAddress+PidTagEntryId:one_off"
        );
        identity.entry_id = Some((
            parse_entry_id(&one_off(false, "Ann", "SMTP", "ANN@example.test"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity).2,
            "PidTagSmtpAddress+PidTagEntryId:one_off; conflicting=PidTagEntryId:one_off"
        );
        identity.entry_id = Some((
            parse_entry_id(&one_off(false, "Ann", "SMTP", "bob@example.test"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity).2,
            "PidTagSmtpAddress+PidTagEntryId:one_off; conflicting=PidTagEntryId:one_off"
        );
    }

    #[test]
    fn rejects_reserved_one_off_flags_and_bytes_outside_the_code_page() {
        for reserved in [0x2000u16, 0x0080, 0x0100] {
            let mut raw = one_off(true, "Ann", "SMTP", "ann@example.test");
            raw[22..24].copy_from_slice(&(0x8001 | reserved).to_le_bytes());
            assert_eq!(parse_entry_id(&raw, None), ParsedEntryId::Malformed);
        }
        // Outlook's usual flags: Unicode, no lookup, no rich text.
        let mut raw = one_off(true, "Ann", "SMTP", "ann@example.test");
        raw[22..24].copy_from_slice(&0x9001u16.to_le_bytes());
        assert!(matches!(
            parse_entry_id(&raw, None),
            ParsedEntryId::OneOff { .. }
        ));
        // 8-bit strings must decode exactly in the code page.
        let mut invalid = one_off(false, "Ann", "SMTP", "ann@example.test");
        invalid[24..26].copy_from_slice(&[0xff, 0xfe]);
        assert_eq!(
            parse_entry_id(&invalid, Some("utf-8")),
            ParsedEntryId::Malformed
        );
    }

    #[test]
    fn a_contact_entry_id_is_not_a_directory() {
        let contact = |kind: u32, index: u32, count: u32, contained: &[u8]| {
            let mut raw = vec![0; 4];
            raw.extend(CONTACT_PROVIDER);
            for word in [3u32, kind, index, count] {
                raw.extend(word.to_le_bytes());
            }
            raw.extend(contained);
            raw
        };
        // A PST's own EntryID of a normal message ([MS-PST] 2.4.3.2) ...
        let mut pst = vec![0; 4];
        pst.extend([7; 16]);
        pst.extend(0x0020_0024u32.to_le_bytes());
        // ... and a mailbox's ([MS-OXCDATA] 2.2.4.2).
        let mut mailbox = vec![0; 4];
        mailbox.extend([9; 16]);
        mailbox.extend([0x07, 0]);
        for (byte, len) in [(1, 16), (2, 6), (0, 2), (3, 16), (4, 6), (0, 2)] {
            mailbox.extend(vec![byte; len]);
        }
        assert_eq!(mailbox.len(), 70);
        let raw = contact(4, 0, 24, &pst);
        let mut identity = sources();
        identity.entry_id = Some((parse_entry_id(&raw, None), "PidTagEntryId"));
        assert_eq!(
            resolution(&identity),
            (None, UNRESOLVED, "PidTagEntryId:contact".into())
        );
        // Another version or type is not one.
        for (at, value) in [(20, 2), (24, 6), (0, 1)] {
            let mut bad = raw.clone();
            bad[at] = value;
            assert_eq!(
                parse_entry_id(&bad, None),
                ParsedEntryId::Malformed,
                "byte {at}"
            );
        }
        // [MS-OXCDATA] 2.2.5.3 and 2.2.5.4: a contact's index is 0 to 5, a
        // distribution list's 0xFF, and the contained message EntryID fills
        // the rest, with up to 3 unused bytes Outlook may leave.
        let with = |base: &[u8], at: usize, value: u8| {
            let mut changed = base.to_vec();
            changed[at] = value;
            changed
        };
        let public = |kind: u8| {
            let mut public = mailbox.clone();
            public[4..20].copy_from_slice(&PUBLIC_STORE_PROVIDER);
            public[20] = kind;
            public
        };
        for good in [
            contact(4, 5, 24, &pst),
            contact(5, 0xff, 24, &pst),
            contact(4, 0, 24, &[pst.clone(), vec![1; 3]].concat()),
            contact(4, 0, 70, &mailbox),
            contact(4, 0, 70, &[mailbox.clone(), vec![1; 3]].concat()),
            contact(5, 0xff, 70, &public(0x09)),
            contact(5, 0xff, 70, &public(0x0b)),
        ] {
            assert_eq!(parse_entry_id(&good, None), ParsedEntryId::Contact);
        }
        for bad in [
            contact(4, 6, 24, &pst),
            contact(5, 0, 24, &pst),
            contact(4, 0, 0, &[]),
            contact(4, 0, 24, &pst[..23]),
            contact(4, 0, 24, &[pst.clone(), vec![1]].concat()),
            contact(4, 0, 24, &pst)[..32].to_vec(),
            // Not a message's EntryID: four bytes, a folder's NID or type,
            // set flags, a zero UID, or a set pad.
            contact(4, 0, 4, &[1; 4]),
            contact(4, 0, 24, &with(&pst, 20, 0x22)),
            contact(4, 0, 24, &with(&pst, 0, 1)),
            contact(4, 0, 24, &[vec![0; 20], pst[20..].to_vec()].concat()),
            contact(4, 0, 70, &with(&mailbox, 20, 0x01)),
            contact(4, 0, 70, &with(&mailbox, 0, 1)),
            contact(4, 0, 70, &[vec![0; 20], mailbox[20..].to_vec()].concat()),
            // A public message under a mailbox's UID, or a private one
            // under the public store's.
            contact(4, 0, 70, &with(&mailbox, 20, 0x09)),
            contact(4, 0, 70, &with(&public(0x09), 20, 0x07)),
            // A NID with a zero index names no message.
            contact(
                4,
                0,
                24,
                &[pst[..20].to_vec(), 0x04u32.to_le_bytes().to_vec()].concat(),
            ),
            contact(4, 0, 70, &with(&mailbox, 44, 1)),
            contact(4, 0, 70, &with(&mailbox, 69, 1)),
        ] {
            assert_eq!(parse_entry_id(&bad, None), ParsedEntryId::Malformed);
        }
    }

    #[test]
    fn an_entry_id_fills_only_an_address_its_stored_type_agrees_with() {
        // An Address Book DN under a stored SMTP type.
        let mut identity = sources();
        identity.address_type = Some(("SMTP".into(), "PidTagAddressType"));
        identity.entry_id = Some((
            parse_entry_id(&address_book("/O=ORG/CN=ANN"), None),
            "PidTagEntryId",
        ));
        let resolved = resolve(&identity).unwrap();
        assert_eq!(resolved.entry_id_native_address, None);
        assert_eq!(resolved.status, UNRESOLVED);
        assert_eq!(
            resolved.evidence,
            "PidTagEntryId:address_book; entry_id_type_conflict=PidTagEntryId"
        );
        // An SMTP one-off under a stored EX type gives no address either.
        identity.address_type = Some(("EX".into(), "PidTagAddressType"));
        identity.entry_id = Some((
            parse_entry_id(&one_off(true, "Ann", "SMTP", "ann@example.test"), None),
            "PidTagEntryId",
        ));
        let resolved = resolve(&identity).unwrap();
        assert_eq!(
            (
                resolved.smtp_address,
                resolved.status,
                resolved.entry_id_native_address
            ),
            (None, UNRESOLVED, None)
        );
        // With a stored native address, that address stands, and the
        // conflict is noted.
        identity.email_address = Some(("/O=ORG/CN=ANN".into(), "PidTagEmailAddress"));
        assert_eq!(
            resolution(&identity),
            (
                None,
                NATIVE_EXCHANGE_ADDRESS_ONLY,
                "PidTagEmailAddress+PidTagAddressType; entry_id_type_conflict=PidTagEntryId".into()
            )
        );
        identity.email_address = None;
        // A matching type, in any case, fills it.
        identity.address_type = Some(("smtp".into(), "PidTagAddressType"));
        assert_eq!(
            resolve(&identity).unwrap().entry_id_native_address,
            Some(("ann@example.test".to_string(), Some("SMTP".to_string())))
        );
        // A one-off with no type fills the address with no type.
        let mut identity = sources();
        identity.entry_id = Some((
            parse_entry_id(&one_off(true, "Ann", "", "ann@example.test"), None),
            "PidTagEntryId",
        ));
        let resolved = resolve(&identity).unwrap();
        assert_eq!(resolved.status, NATIVE_ADDRESS_ONLY);
        assert_eq!(
            resolved.entry_id_native_address,
            Some(("ann@example.test".to_string(), None))
        );
        // A stored SMTP address names the EntryID that supplies the DN.
        let mut identity = sources();
        identity.smtp_address = Some(("ann@example.test".into(), "PidTagSmtpAddress"));
        identity.entry_id = Some((
            parse_entry_id(&address_book("/O=ORG/CN=ANN"), None),
            "PidTagEntryId",
        ));
        assert_eq!(
            resolution(&identity).2,
            "PidTagSmtpAddress+PidTagEntryId:address_book"
        );
    }

    #[test]
    fn mapis_placeholder_and_unreadable_properties_are_noted_not_used() {
        let mut identity = sources();
        identity.smtp_address = Some(("Unknown".into(), "PidTagSenderSmtpAddress"));
        identity.entry_id = Some((
            parse_entry_id(&one_off(true, "Ann", "SMTP", "ann@example.test"), None),
            "PidTagSenderEntryId",
        ));
        assert_eq!(
            resolution(&identity),
            (
                Some("ann@example.test".to_string()),
                SMTP_DERIVED_FROM_ENTRYID,
                "PidTagSenderEntryId:one_off; placeholder=PidTagSenderSmtpAddress".into()
            )
        );
        let identity = IdentitySources {
            unreadable: vec!["PidTagSenderSmtpAddress"],
            ..IdentitySources::default()
        };
        assert_eq!(
            resolution(&identity),
            (
                None,
                UNRESOLVED,
                "none; unreadable=PidTagSenderSmtpAddress".into()
            )
        );
    }

    fn property(tag: u32, raw: Vec<u8>, decoded: Option<MapiValue>, status: &str) -> PropertyValue {
        PropertyValue {
            tag,
            name: String::new(),
            raw,
            decoded,
            status: status.to_string(),
        }
    }

    #[test]
    fn message_identities_read_their_own_properties() {
        let entry = one_off(true, "Ann", "SMTP", "ann@example.test");
        let context = |values: Vec<PropertyValue>| {
            PropertyContext::from_values(
                values.into_iter().map(|value| (value.tag, value)).collect(),
            )
        };
        let properties = context(vec![
            property(
                0x0c19_0102,
                entry.clone(),
                Some(MapiValue::Binary(entry)),
                "decoded",
            ),
            property(0x5d01_001f, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        let resolved = resolve_message_identity(&properties, SENDER, None).unwrap();
        assert_eq!(resolved.smtp_address.as_deref(), Some("ann@example.test"));
        assert_eq!(
            resolved.evidence,
            "PidTagSenderEntryId:one_off; unreadable=PidTagSenderSmtpAddress"
        );
        // An EntryID that cannot be read is unreadable; an empty one is absent.
        let properties = context(vec![property(
            0x0041_0102,
            Vec::new(),
            None,
            UNRESOLVED_REFERENCE_STATUS,
        )]);
        assert_eq!(
            resolve_message_identity(&properties, SENT_REPRESENTING, None)
                .unwrap()
                .evidence,
            "PidTagSentRepresentingEntryId:unreadable"
        );
        let properties = context(vec![property(
            0x0041_0102,
            Vec::new(),
            Some(MapiValue::Binary(Vec::new())),
            "decoded",
        )]);
        assert_eq!(
            resolve_message_identity(&properties, SENT_REPRESENTING, None),
            None
        );
        // An address type that cannot be read leaves the EntryID unchecked,
        // so it fills nothing and establishes nothing.
        let book = address_book("/O=ORG/CN=ANN");
        let properties = context(vec![
            property(
                0x0c19_0102,
                book.clone(),
                Some(MapiValue::Binary(book)),
                "decoded",
            ),
            property(0x0c1e_001f, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        let resolved = resolve_message_identity(&properties, SENDER, None).unwrap();
        assert_eq!(
            (resolved.status, resolved.entry_id_native_address),
            (UNRESOLVED, None)
        );
        assert_eq!(
            resolved.evidence,
            "PidTagSenderEntryId:address_book; unreadable=PidTagSenderAddressType"
        );
        // A readable Unicode value is used, whatever its 8-bit twin.
        let properties = context(vec![
            property(
                0x5d01_001f,
                Vec::new(),
                Some(MapiValue::String("ann@example.test".into())),
                "decoded",
            ),
            property(0x5d01_001e, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
            property(0x0c1f_001f, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        assert_eq!(
            resolve_message_identity(&properties, SENDER, None)
                .unwrap()
                .evidence,
            "PidTagSenderSmtpAddress; unreadable=PidTagSenderEmailAddress"
        );
        // Raw Unicode SMTP bytes that are not UTF-16 give no address: an
        // 8-bit twin is used, else the property is unreadable.
        let utf16 =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let mut surrogate = utf16("ann@ex");
        surrogate.extend(0xd800u16.to_le_bytes());
        for broken in [vec![0x61, 0x00, 0x62], surrogate] {
            let stored = |twin: bool| {
                let mut values = vec![
                    property(0x5d01_001f, broken.clone(), None, "selected"),
                    property(
                        0x0c1f_001f,
                        Vec::new(),
                        Some(MapiValue::String("/O=ORG/CN=ANN".into())),
                        "decoded",
                    ),
                    property(
                        0x0c1e_001f,
                        Vec::new(),
                        Some(MapiValue::String("EX".into())),
                        "decoded",
                    ),
                ];
                if twin {
                    values.push(property(
                        0x5d01_001e,
                        b"ann@example.test".to_vec(),
                        None,
                        "selected",
                    ));
                }
                resolve_message_identity(&context(values), SENDER, None).unwrap()
            };
            let resolved = stored(false);
            assert_eq!(
                (resolved.smtp_address, resolved.status, resolved.evidence.as_str()),
                (
                    None,
                    NATIVE_EXCHANGE_ADDRESS_ONLY,
                    "PidTagSenderEmailAddress+PidTagSenderAddressType; unreadable=PidTagSenderSmtpAddress"
                )
            );
            assert_eq!(
                stored(true).smtp_address.as_deref(),
                Some("ann@example.test")
            );
        }
        // A stored address beside an Address Book EntryID is not taken as an
        // Exchange one when its type cannot be read.
        let book = address_book("/O=ORG/CN=ANN");
        let properties = context(vec![
            property(
                0x0c19_0102,
                book.clone(),
                Some(MapiValue::Binary(book)),
                "decoded",
            ),
            property(
                0x0c1f_001f,
                Vec::new(),
                Some(MapiValue::String("/O=ORG/CN=ANN".into())),
                "decoded",
            ),
            property(0x0c1e_001f, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        let resolved = resolve_message_identity(&properties, SENDER, None).unwrap();
        assert_eq!(
            (resolved.status, resolved.evidence.as_str()),
            (
                NATIVE_ADDRESS_ONLY,
                "PidTagSenderEmailAddress; unreadable=PidTagSenderAddressType"
            )
        );
        // Another provider's EntryID needs no type, so an unreadable type
        // leaves it as it is.
        let mut other = vec![0; 4];
        other.extend([7; 16]);
        other.extend([1, 2, 3]);
        let properties = context(vec![
            property(
                0x0c19_0102,
                other.clone(),
                Some(MapiValue::Binary(other)),
                "decoded",
            ),
            property(0x0c1e_001f, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        let resolved = resolve_message_identity(&properties, SENDER, None).unwrap();
        assert_eq!(
            (resolved.status, resolved.evidence.as_str()),
            (
                EXTERNAL_DIRECTORY_ENRICHMENT_REQUIRED,
                "PidTagSenderEntryId:unsupported_provider; unreadable=PidTagSenderAddressType"
            )
        );
        // An unreadable EntryID is noted beside the address that wins.
        let properties = context(vec![
            property(
                0x5d01_001f,
                Vec::new(),
                Some(MapiValue::String("ann@example.test".into())),
                "decoded",
            ),
            property(0x0c19_0102, Vec::new(), None, UNRESOLVED_REFERENCE_STATUS),
        ]);
        assert_eq!(
            resolve_message_identity(&properties, SENDER, None)
                .unwrap()
                .evidence,
            "PidTagSenderSmtpAddress; unreadable=PidTagSenderEntryId"
        );
    }

    #[test]
    fn stored_8_bit_strings_decode_exactly_or_not_at_all() {
        let context = |values: Vec<PropertyValue>| {
            PropertyContext::from_values(
                values.into_iter().map(|value| (value.tag, value)).collect(),
            )
        };
        // Bytes that are not UTF-8 in a UTF-8 message give no value, and are
        // unreadable.
        let properties = context(vec![
            property(
                0x5d01_001e,
                vec![0x61, 0xff, 0x62],
                None,
                "identity_evidence",
            ),
            property(
                0x0c1f_001f,
                Vec::new(),
                Some(MapiValue::String("/O=ORG/CN=ANN".into())),
                "decoded",
            ),
        ]);
        let resolved = resolve_message_identity(&properties, SENDER, Some("utf-8")).unwrap();
        assert_eq!(resolved.smtp_address, None);
        assert_eq!(
            resolved.evidence,
            "PidTagSenderEmailAddress; unreadable=PidTagSenderSmtpAddress"
        );
        // A blank Unicode value does not hide a readable 8-bit twin.
        let properties = context(vec![
            property(
                0x5d01_001f,
                Vec::new(),
                Some(MapiValue::String("  ".into())),
                "decoded",
            ),
            property(
                0x5d01_001e,
                b"ann@example.test".to_vec(),
                None,
                "identity_evidence",
            ),
        ]);
        assert_eq!(
            resolve_message_identity(&properties, SENDER, Some("utf-8"))
                .unwrap()
                .smtp_address
                .as_deref(),
            Some("ann@example.test")
        );
        // A name that cannot be read still makes the identity present.
        let properties = context(vec![property(
            0x0c1a_001f,
            Vec::new(),
            None,
            UNRESOLVED_REFERENCE_STATUS,
        )]);
        assert_eq!(
            resolve_message_identity(&properties, SENDER, None)
                .unwrap()
                .status,
            UNRESOLVED
        );
    }
}
