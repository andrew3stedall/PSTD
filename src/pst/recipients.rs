use crate::error::PstdResult;
use crate::output::ids;
use crate::output::metadata::RecipientRecord;
use crate::pst::address_resolution::{
    clean, parse_entry_id, resolve, IdentitySources, ParsedEntryId, UNRESOLVED,
};
use crate::pst::mapi::decode_string8_with_status;
use crate::pst::mapi::{
    PR_DISPLAY_NAME, PR_RECIPIENT_ADDRTYPE, PR_RECIPIENT_DISPLAY_NAME, PR_RECIPIENT_EMAIL_ADDRESS,
    PR_RECIPIENT_TYPE, PR_SMTP_ADDRESS,
};
use crate::pst::primitives::BlockId;
use crate::pst::property_source::find_subnode_entry;
use crate::pst::tc_reader::{read_table, TcSource, TcTable};

/// Recipient-type flag bits (MAPI_P1, MAPI_SUBMITTED) that are not part of the role.
const RECIPIENT_TYPE_FLAGS: u32 = 0xf000_0000;

const NID_RECIPIENT_TABLE: u32 = 0x692;
/// `PidTagEntryId` of a recipient row.
const PR_ENTRYID: u32 = 0x0fff_0102;
/// `PidTagRecipientEntryId`, which some writers store instead.
const PR_RECIPIENT_ENTRYID: u32 = 0x5ff7_0102;

/// The values one recipient row's cells hold.
#[derive(Debug, Default)]
struct RowSources {
    display_name: Option<String>,
    raw_address: Option<String>,
    address_type: Option<String>,
    smtp_address: Option<String>,
    entry_id: Option<ParsedEntryId>,
    recipient_entry_id: Option<ParsedEntryId>,
}

/// A recipient record from its row's values. The stored native address and
/// type are kept as stored; the SMTP address is resolved from PST-contained
/// evidence only.
fn recipient_record(
    message_key: &str,
    recipient_type: String,
    ordinal: usize,
    row: RowSources,
) -> RecipientRecord {
    // `PidTagRecipientEntryId` stands in when `PidTagEntryId` names nothing
    // usable.
    let usable = |entry_id: &ParsedEntryId| {
        !matches!(
            entry_id,
            ParsedEntryId::Malformed | ParsedEntryId::Unreadable
        )
    };
    // An EntryID that cannot be read is noted when it is not the evidence.
    let cells_unreadable = [
        ("PidTagEntryId", &row.entry_id),
        ("PidTagRecipientEntryId", &row.recipient_entry_id),
    ]
    .map(|(name, cell)| (name, matches!(cell, Some(ParsedEntryId::Unreadable))));
    let entry_id = match (row.entry_id, row.recipient_entry_id) {
        (Some(entry_id), _) if usable(&entry_id) => Some((entry_id, "PidTagEntryId")),
        (entry_id, Some(recipient)) if usable(&recipient) || entry_id.is_none() => {
            Some((recipient, "PidTagRecipientEntryId"))
        }
        (entry_id, _) => entry_id.map(|entry_id| (entry_id, "PidTagEntryId")),
    };
    let entry_id_source = entry_id.as_ref().map(|(_, name)| *name);
    let resolution = resolve(&IdentitySources {
        named: row.display_name.is_some(),
        smtp_address: row.smtp_address.map(|value| (value, "PidTagSmtpAddress")),
        email_address: row
            .raw_address
            .clone()
            .map(|value| (value, "PidTagEmailAddress")),
        address_type: row
            .address_type
            .clone()
            .map(|value| (value, "PidTagAddressType")),
        entry_id,
        // An unreadable recipient cell drops the row before this point.
        address_type_unreadable: false,
        // The resolver notes the selected EntryID itself.
        unreadable: cells_unreadable
            .into_iter()
            .filter(|(name, unreadable)| *unreadable && entry_id_source != Some(*name))
            .map(|(name, _)| name)
            .collect(),
    });
    let (smtp_address, resolution_status, resolution_evidence, named) = match resolution {
        Some(resolution) => (
            resolution.smtp_address,
            resolution.status.to_string(),
            Some(resolution.evidence),
            resolution.entry_id_native_address,
        ),
        None => (None, UNRESOLVED.to_string(), Some("none".to_string()), None),
    };
    // With no stored native address, the one the EntryID names is kept; the
    // resolver names none when a stored type contradicts it.
    let (raw_address, address_type) = match (row.raw_address, named) {
        (None, Some((address, kind))) => (Some(address), row.address_type.or(kind)),
        (raw_address, _) => (raw_address, row.address_type),
    };
    RecipientRecord {
        message_key: message_key.to_string(),
        recipient_key: ids::recipient_key(message_key, &recipient_type, ordinal),
        recipient_type,
        display_name: row.display_name,
        raw_address,
        address_type,
        smtp_address,
        resolution_status,
        resolution_evidence,
        ordinal: ordinal as u64,
    }
}

/// Read a message's recipient table from its subnode tree.
///
/// `None` means the message has no readable recipient table: the subnode is
/// absent, or the table is inconsistent and exposes no partial recipients.
pub fn message_recipients(
    message_key: &str,
    source: TcSource<'_>,
    subnode_root: BlockId,
    fallback_charset: Option<&str>,
) -> Option<Vec<RecipientRecord>> {
    let (data_bid, table_subnodes) = find_subnode_entry(
        subnode_root,
        NID_RECIPIENT_TABLE,
        source.reader,
        source.bbt,
        source.limits,
    )?;
    let table = read_table(source, data_bid, table_subnodes).ok()?;
    recipients_from_tc(message_key, source, &table, fallback_charset).ok()
}

/// Build recipient records from a message's recipient table, reading each
/// column by its property tag. Rows keep the table's row order.
pub fn recipients_from_tc(
    message_key: &str,
    source: TcSource<'_>,
    table: &TcTable,
    fallback_charset: Option<&str>,
) -> PstdResult<Vec<RecipientRecord>> {
    let decode = |raw: &[u8]| decode_string8_with_status(raw, fallback_charset).0;
    let mut records = Vec::with_capacity(table.rows.len());
    for (ordinal, row) in table.rows.iter().enumerate() {
        let string = |tag: u32| -> PstdResult<Option<String>> {
            Ok(table
                .string(source, row, (tag >> 16) as u16, decode)?
                .and_then(clean))
        };
        let recipient_type = match table.u32(row, PR_RECIPIENT_TYPE) {
            Some(value) if value & !RECIPIENT_TYPE_FLAGS == 0 => "originator".to_string(),
            Some(value) => recipient_type_label(Some((value & !RECIPIENT_TYPE_FLAGS) as i32)),
            None => recipient_type_label(None),
        };
        let display_name = match string(PR_DISPLAY_NAME)? {
            Some(name) => Some(name),
            None => string(PR_RECIPIENT_DISPLAY_NAME)?,
        };
        let raw_address = string(PR_RECIPIENT_EMAIL_ADDRESS)?;
        let address_type = string(PR_RECIPIENT_ADDRTYPE)?;
        let smtp_address = string(PR_SMTP_ADDRESS)?;
        // An EntryID cell that cannot be read is evidence of an unreadable
        // identity, not a reason to drop the row; an empty one is absent.
        let entry_id = |tag: u32| match table.bytes(source, row, tag) {
            Ok(Some(raw)) if raw.is_empty() => None,
            Ok(Some(raw)) => Some(parse_entry_id(&raw, fallback_charset)),
            Ok(None) => None,
            Err(_) => Some(ParsedEntryId::Unreadable),
        };
        records.push(recipient_record(
            message_key,
            recipient_type,
            ordinal,
            RowSources {
                display_name,
                raw_address,
                address_type,
                smtp_address,
                entry_id: entry_id(PR_ENTRYID),
                recipient_entry_id: entry_id(PR_RECIPIENT_ENTRYID),
            },
        ));
    }
    Ok(records)
}

pub fn recipient_type_label(value: Option<i32>) -> String {
    match value {
        Some(1) => "to".to_string(),
        Some(2) => "cc".to_string(),
        Some(3) => "bcc".to_string(),
        Some(4) => "reply_to".to_string(),
        Some(other) => format!("unknown_{other}"),
        None => "unknown".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{recipient_record, recipient_type_label, RowSources};
    use crate::pst::address_resolution::ParsedEntryId;

    fn record(
        row: RowSources,
    ) -> (
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    ) {
        let record = recipient_record("msg", "to".to_string(), 0, row);
        (
            record.raw_address,
            record.address_type,
            record.smtp_address,
            record.resolution_status,
            record.resolution_evidence.unwrap(),
        )
    }

    fn address_book() -> ParsedEntryId {
        ParsedEntryId::AddressBook {
            object_type: 0,
            x500_dn: "/O=ORG/CN=ANN".to_string(),
        }
    }

    #[test]
    fn a_row_keeps_the_native_address_its_entry_id_names() {
        let named = || RowSources {
            display_name: Some("Ann".to_string()),
            ..RowSources::default()
        };
        assert_eq!(
            record(RowSources {
                entry_id: Some(address_book()),
                ..named()
            }),
            (
                Some("/O=ORG/CN=ANN".to_string()),
                Some("EX".to_string()),
                None,
                "native_exchange_address_only".to_string(),
                "PidTagEntryId:address_book".to_string()
            )
        );
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::OneOff {
                    display_name: "Ann".to_string(),
                    address_type: "SMTP".to_string(),
                    email_address: "ann@example.test".to_string(),
                }),
                ..named()
            }),
            (
                Some("ann@example.test".to_string()),
                Some("SMTP".to_string()),
                Some("ann@example.test".to_string()),
                "smtp_derived_from_entryid".to_string(),
                "PidTagEntryId:one_off".to_string()
            )
        );
        // A stored type the EntryID contradicts keeps the address empty.
        assert_eq!(
            record(RowSources {
                address_type: Some("SMTP".to_string()),
                entry_id: Some(address_book()),
                ..named()
            }),
            (
                None,
                Some("SMTP".to_string()),
                None,
                "unresolved".to_string(),
                "PidTagEntryId:address_book; entry_id_type_conflict=PidTagEntryId".to_string()
            )
        );
        // An unreadable EntryID is evidence; PidTagRecipientEntryId stands in
        // for one that names nothing usable.
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::Unreadable),
                ..named()
            })
            .4,
            "PidTagEntryId:unreadable"
        );
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::Malformed),
                recipient_entry_id: Some(address_book()),
                ..named()
            })
            .4,
            "PidTagRecipientEntryId:address_book"
        );
        // An unreadable one stays in the evidence when another stands in.
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::Unreadable),
                recipient_entry_id: Some(address_book()),
                ..named()
            })
            .4,
            "PidTagRecipientEntryId:address_book; unreadable=PidTagEntryId"
        );
        // So does an unreadable PidTagRecipientEntryId, whichever EntryID is
        // the evidence.
        assert_eq!(
            record(RowSources {
                entry_id: Some(address_book()),
                recipient_entry_id: Some(ParsedEntryId::Unreadable),
                ..named()
            })
            .4,
            "PidTagEntryId:address_book; unreadable=PidTagRecipientEntryId"
        );
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::Malformed),
                recipient_entry_id: Some(ParsedEntryId::Unreadable),
                ..named()
            })
            .4,
            "PidTagEntryId:malformed; unreadable=PidTagRecipientEntryId"
        );
        assert_eq!(
            record(RowSources {
                entry_id: Some(ParsedEntryId::Contact),
                recipient_entry_id: Some(address_book()),
                ..named()
            })
            .4,
            "PidTagEntryId:contact"
        );
    }

    #[test]
    fn maps_recipient_type_values() {
        assert_eq!(recipient_type_label(Some(1)), "to");
        assert_eq!(recipient_type_label(Some(2)), "cc");
        assert_eq!(recipient_type_label(Some(3)), "bcc");
        assert_eq!(recipient_type_label(Some(4)), "reply_to");
        assert_eq!(recipient_type_label(Some(99)), "unknown_99");
        assert_eq!(recipient_type_label(None), "unknown");
    }
}
