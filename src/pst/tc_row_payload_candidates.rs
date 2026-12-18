use crate::pst::payload::PayloadBlock;

use crate::pst::subnodes::subnode_entries;

#[derive(Debug, Clone)]
pub struct TcRowPayloadCandidateReport<'a> {
    pub matching_entry_count: usize,
    pub payloads: Vec<&'a PayloadBlock>,
    pub status: String,
}

pub fn resolve_row_payload_candidates<'a>(
    payloads: &'a [PayloadBlock],
    rows_nid: u32,
) -> TcRowPayloadCandidateReport<'a> {
    let data_bids = payloads
        .iter()
        .filter_map(subnode_entries)
        .flatten()
        .filter(|entry| entry.node_id == u64::from(rows_nid) && entry.data_block_id.0 != 0)
        .map(|entry| entry.data_block_id)
        .collect::<Vec<_>>();

    let matching_entry_count = data_bids.len();
    let resolved_payloads = data_bids
        .iter()
        .flat_map(|bid| {
            payloads
                .iter()
                .filter(move |payload| payload.block_id == *bid)
        })
        .collect::<Vec<_>>();

    let status = match (matching_entry_count, resolved_payloads.len()) {
        (0, _) => "tc_row_payload_candidates_nid_missing",
        (1, 0) => "tc_row_payload_candidates_payload_missing",
        (1, 1) => "tc_row_payload_candidates_resolved",
        _ => "tc_row_payload_candidates_ambiguous",
    };

    TcRowPayloadCandidateReport {
        matching_entry_count,
        payloads: resolved_payloads,
        status: status.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_row_payload_candidates;
    use crate::pst::payload::PayloadBlock;
    use crate::pst::primitives::{BlockId, BlockRef, ByteOffset};

    #[test]
    fn resolves_exactly_one_matching_row_payload() {
        let payloads = vec![
            slblock(0x82, &[(0x74, 0x7a)]),
            payload(0x7a, vec![0x5a; 208]),
        ];

        let report = resolve_row_payload_candidates(&payloads, 0x74);

        assert_eq!(report.matching_entry_count, 1);
        assert_eq!(report.payloads.len(), 1);
        assert_eq!(report.payloads[0].block_id.0, 0x7a);
        assert_eq!(report.status, "tc_row_payload_candidates_resolved");
    }

    #[test]
    fn reports_missing_payload_without_partial_candidate() {
        let payloads = vec![slblock(0x82, &[(0x74, 0x7a)])];

        let report = resolve_row_payload_candidates(&payloads, 0x74);

        assert_eq!(report.matching_entry_count, 1);
        assert!(report.payloads.is_empty());
        assert_eq!(report.status, "tc_row_payload_candidates_payload_missing");
    }

    #[test]
    fn preserves_ambiguous_candidates_for_fail_closed_bridge_handling() {
        let payloads = vec![
            slblock(0x82, &[(0x74, 0x7a), (0x74, 0x7c)]),
            payload(0x7a, vec![0; 8]),
            payload(0x7c, vec![0; 8]),
        ];

        let report = resolve_row_payload_candidates(&payloads, 0x74);

        assert_eq!(report.matching_entry_count, 2);
        assert_eq!(report.payloads.len(), 2);
        assert_eq!(report.status, "tc_row_payload_candidates_ambiguous");
    }

    #[test]
    fn rejects_partial_matches_from_truncated_slblocks() {
        let mut bytes = slblock(0x82, &[(0x74, 0x7a)]).bytes;
        bytes[2..4].copy_from_slice(&2u16.to_le_bytes());
        let payloads = vec![payload(0x82, bytes), payload(0x7a, vec![0; 8])];

        let report = resolve_row_payload_candidates(&payloads, 0x74);

        assert_eq!(report.matching_entry_count, 0);
        assert_eq!(report.payloads.len(), 0);
        assert_eq!(report.status, "tc_row_payload_candidates_nid_missing");
    }

    fn slblock(block_id: u64, entries: &[(u64, u64)]) -> PayloadBlock {
        let mut bytes = vec![0u8; 8 + entries.len() * 24];
        bytes[0] = 0x02;
        bytes[1] = 0x00;
        bytes[2..4].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (index, (nid, bid_data)) in entries.iter().enumerate() {
            let start = 8 + index * 24;
            bytes[start..start + 8].copy_from_slice(&nid.to_le_bytes());
            bytes[start + 8..start + 16].copy_from_slice(&bid_data.to_le_bytes());
        }
        payload(block_id, bytes)
    }

    fn payload(block_id: u64, bytes: Vec<u8>) -> PayloadBlock {
        PayloadBlock {
            bid_width: 8,
            block_id: BlockId(block_id),
            block_ref: BlockRef {
                block_id: BlockId(block_id),
                offset: ByteOffset(0),
                size: bytes.len() as u64,
            },
            bytes,
            status: "test".to_string(),
        }
    }
}
