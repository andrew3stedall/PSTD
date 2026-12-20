use crate::error::PstdResult;
use crate::output::ids;
use crate::output::metadata::RecipientRecord;
use crate::pst::address_resolution::{
    clean, parse_entry_id, resolve, IdentitySources, ParsedEntryId,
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
        // The stored native address and type are kept as stored; the SMTP
        // address is resolved from PST-contained evidence only. An EntryID
        // cell that cannot be read is evidence of an unreadable identity, not
        // a reason to drop the row.
        let raw_address = string(PR_RECIPIENT_EMAIL_ADDRESS)?;
        let address_type = string(PR_RECIPIENT_ADDRTYPE)?;
        let entry_id = match table.bytes(source, row, PR_ENTRYID) {
            Ok(Some(raw)) => Some(parse_entry_id(&raw, fallback_charset)),
            Ok(None) => None,
            Err(_) => Some(ParsedEntryId::Unreadable),
        };
        let resolution = resolve(&IdentitySources {
            named: display_name.is_some(),
            smtp_address: string(PR_SMTP_ADDRESS)?.map(|value| (value, "PidTagSmtpAddress")),
            email_address: raw_address
                .clone()
                .map(|value| (value, "PidTagEmailAddress")),
            address_type: address_type
                .clone()
                .map(|value| (value, "PidTagAddressType")),
            entry_id: entry_id.map(|value| (value, "PidTagEntryId")),
        });
        let (smtp_address, resolution_status, resolution_evidence, named) = match resolution {
            Some(resolution) => (
                resolution.smtp_address,
                resolution.status.to_string(),
                Some(resolution.evidence),
                resolution.entry_id_native_address,
            ),
            None => (
                None,
                "unresolved".to_string(),
                Some("none".to_string()),
                None,
            ),
        };
        // With no stored native address, the one the EntryID names is kept.
        let (raw_address, address_type) = match (raw_address, named) {
            (None, Some((address, kind))) => (Some(address), address_type.or(Some(kind))),
            (raw_address, _) => (raw_address, address_type),
        };
        records.push(RecipientRecord {
            message_key: message_key.to_string(),
            recipient_key: ids::recipient_key(message_key, &recipient_type, ordinal),
            recipient_type,
            display_name,
            raw_address,
            address_type,
            smtp_address,
            resolution_status,
            resolution_evidence,
            ordinal: ordinal as u64,
        });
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
    use super::recipient_type_label;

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
