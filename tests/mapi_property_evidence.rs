//! Canonical property evidence decodes every property by its tag's datatype,
//! independent of PSTD's selected property registry (#601).

use std::io::Read;
use std::path::Path;

use serde_json::{json, Value};

fn property_evidence(input: &Path) -> Vec<Value> {
    let mut rows = evidence(input);
    rows.retain(|row| row["evidence_kind"] == "property");
    // Only the synthetic traversal status row lacks a property identity.
    let (source, synthetic): (Vec<Value>, Vec<Value>) = rows
        .into_iter()
        .partition(|row| row.get("property_id").is_some());
    assert!(synthetic
        .iter()
        .all(|row| row["property_tag"] == 0xffff_fffeu32));
    source
}

fn evidence(input: &Path) -> Vec<Value> {
    data_rows(input).remove("evidence").unwrap_or_default()
}

/// Every `data/<name>.jsonl` file of one extraction, by name.
fn data_rows(input: &Path) -> std::collections::HashMap<String, Vec<Value>> {
    let output = tempfile::tempdir().expect("output directory");
    let config = pstd::config::ExtractConfig {
        input: input.to_path_buf(),
        output: output.path().to_path_buf(),
        overwrite: true,
        manifest_only: false,
        archive_format: "tar".to_string(),
        data_format: "jsonl".to_string(),
        tar_shard_size_mb: 1024,
        progress: "none".to_string(),
        log_level: "info".to_string(),
        profile: "balanced".to_string(),
        readpst: Default::default(),
    };
    pstd::engine::runner::run_extract(config).expect("extraction succeeds");
    let mut rows = std::collections::HashMap::new();
    let mut shards: Vec<_> = std::fs::read_dir(output.path().join("archives"))
        .expect("archives directory")
        .map(|entry| entry.expect("entry").path())
        .collect();
    shards.sort();
    for shard in shards {
        let mut archive = tar::Archive::new(std::fs::File::open(shard).expect("shard opens"));
        for entry in archive.entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            let path = entry.path().expect("path").to_string_lossy().into_owned();
            let Some(name) = path
                .strip_prefix("data/")
                .and_then(|name| name.strip_suffix(".jsonl"))
                .map(str::to_string)
            else {
                continue;
            };
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("utf-8 jsonl");
            rows.entry(name).or_insert_with(Vec::new).extend(
                text.lines()
                    .map(|line| serde_json::from_str::<Value>(line).expect("json row")),
            );
        }
    }
    rows
}

#[test]
fn unregistered_properties_receive_typed_values_from_their_tag() {
    let rows = property_evidence(Path::new("tests/fixtures/pst/sample.pst"));
    assert!(!rows.is_empty());
    for row in &rows {
        assert!(row["property_type"].as_str().is_some(), "{row}");
        assert_eq!(row["decode_status"], "decoded", "{row}");
        assert!(row["decoded_value"]["kind"].is_string(), "{row}");
    }
    let unregistered: Vec<&Value> = rows
        .iter()
        .filter(|row| row.get("property_name").is_none())
        .collect();
    assert_eq!(unregistered.len(), 16);

    let value = |id: &str| {
        rows.iter()
            .find(|row| row["property_id"] == id)
            .unwrap_or_else(|| panic!("property {id} present"))
    };
    // An unregistered ID keeps its integer type.
    assert!(value("0x340d").get("property_name").is_none());
    assert_eq!(value("0x340d")["property_type"], "PtypInteger32");
    assert_eq!(
        value("0x340d")["decoded_value"],
        json!({"kind": "integer32", "value": 3705})
    );
    assert_eq!(
        value("0x0e04")["decoded_value"],
        json!({"kind": "string", "value": "Recipient 1;Recipient 2"})
    );
    // A named-property range ID is still decoded by type.
    assert_eq!(value("0x8023")["property_type"], "PtypBoolean");
    assert_eq!(
        value("0x8023")["decoded_value"],
        json!({"kind": "boolean", "value": false})
    );
    // Binary payloads are referenced by size; raw hex stays authoritative.
    assert_eq!(
        value("0x0c19")["decoded_value"],
        json!({"kind": "binary", "value": {"size_bytes": 98}})
    );
    assert_eq!(value("0x0c19")["raw_size_bytes"], 98);

    let ids: Vec<&str> = rows
        .iter()
        .filter(|row| row["owner_key"] == rows[0]["owner_key"])
        .map(|row| row["property_id"].as_str().unwrap())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "property evidence is ordered by tag");
}

#[test]
fn unresolved_references_are_distinguished_from_decode_failures() {
    let rows = property_evidence(Path::new("tests/fixtures/upstream/tika-testPST.pst"));
    let unresolved: Vec<&Value> = rows
        .iter()
        .filter(|row| row["decode_status"] == "hnid_unresolved")
        .collect();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(
        unresolved[0]["status"],
        "property_value_reference_unresolved"
    );
    assert!(unresolved[0].get("decoded_value").is_none());
    assert!(rows
        .iter()
        .filter(|row| row["decode_status"] != "hnid_unresolved")
        .all(|row| row["decode_status"] == "decoded"));
}

#[test]
fn every_upstream_fixture_property_has_a_type_and_an_explicit_status() {
    for fixture in [
        "tests/fixtures/pst/sample.pst",
        "tests/fixtures/upstream/tika-testPST.pst",
        "tests/fixtures/upstream/tika-various-body-types.pst",
        "tests/fixtures/upstream/java-libpst-dist-list.pst",
    ] {
        let rows = property_evidence(Path::new(fixture));
        assert!(!rows.is_empty(), "{fixture}");
        for row in &rows {
            assert!(row["property_type"].as_str().is_some(), "{fixture}: {row}");
            let status = row["decode_status"].as_str().expect("decode_status");
            assert_eq!(
                row.get("decoded_value").is_some(),
                status == "decoded" || status == "decoded_lossy",
                "{fixture}: {row}"
            );
            // A known datatype is never reported as a suspicious key.
            assert!(
                !row["status"].as_str().unwrap().contains("suspicious"),
                "{fixture}: {row}"
            );
            // Every named-range property resolves through the fixture's own map.
            if row["property_id"].as_str().unwrap() >= "0x8000" {
                assert_eq!(
                    row["named_property"]["status"], "resolved",
                    "{fixture}: {row}"
                );
            }
        }
    }
}

/// Local named-property IDs for one identity, from one PST's evidence.
fn local_ids(rows: &[Value], property_set: &str, lid: u64) -> Vec<String> {
    let mut ids: Vec<String> = rows
        .iter()
        .filter(|row| {
            row["named_property"]["property_set"] == property_set
                && row["named_property"]["lid"] == lid
        })
        .map(|row| row["property_id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[test]
fn named_properties_resolve_through_each_psts_own_map() {
    const PSETID_COMMON: &str = "00062008-0000-0000-c000-000000000046";
    const PID_LID_SIDE_EFFECTS: u64 = 0x8510;
    let first = property_evidence(Path::new("tests/fixtures/upstream/tika-testPST.pst"));
    let second = property_evidence(Path::new(
        "tests/fixtures/upstream/tika-various-body-types.pst",
    ));
    // The same semantic property has a different local ID in each PST.
    assert_eq!(
        local_ids(&first, PSETID_COMMON, PID_LID_SIDE_EFFECTS),
        ["0x8010"]
    );
    assert_eq!(
        local_ids(&second, PSETID_COMMON, PID_LID_SIDE_EFFECTS),
        ["0x8011"]
    );
    for rows in [&first, &second] {
        let named: Vec<&Value> = rows
            .iter()
            .filter(|row| row.get("named_property").is_some())
            .collect();
        assert!(!named.is_empty());
        for row in &named {
            assert_eq!(row["named_property"]["status"], "resolved", "{row}");
            assert!(row["property_id"].as_str().unwrap() >= "0x8000");
        }
        let side_effects = named
            .iter()
            .find(|row| {
                row["named_property"]["lid"] == PID_LID_SIDE_EFFECTS
                    && row["named_property"]["property_set"] == PSETID_COMMON
            })
            .unwrap();
        assert_eq!(side_effects["property_name"], "PidLidSideEffects");
        // String-named properties keep custom names PSTD has no registry entry for.
        assert!(named.iter().any(|row| {
            row["named_property"]["property_set"] == "00020386-0000-0000-c000-000000000046"
                && row["named_property"]["name"].is_string()
                && row.get("property_name").is_none()
        }));
        // Standard properties never carry a named identity.
        assert!(rows
            .iter()
            .filter(|row| row["property_id"].as_str().unwrap() < "0x8000")
            .all(|row| row.get("named_property").is_none()));
    }
    let map = evidence(Path::new("tests/fixtures/upstream/tika-testPST.pst"))
        .into_iter()
        .find(|row| row["evidence_kind"] == "name_to_id_map")
        .expect("map status row");
    assert!(map["status"]
        .as_str()
        .unwrap()
        .starts_with("name_to_id_map_loaded; entries="));
}

/// Table Context evidence: one status row per table, one decoded row per set cell.
#[test]
fn table_cells_decode_by_column_type_and_match_recipient_rows() {
    let rows = evidence(Path::new("tests/fixtures/pst/sample.pst"));
    let tables: Vec<&Value> = rows
        .iter()
        .filter(|row| row["evidence_kind"] == "table_context")
        .collect();
    assert_eq!(tables.len(), 1);
    assert!(tables[0]["source_ref"]
        .as_str()
        .unwrap()
        .ends_with(":subnode_0x692:recipient_table"));
    assert_eq!(
        tables[0]["status"],
        "table_parsed; rows=4; columns=14; cells=32; unresolved_cells=0; width_mismatch_cells=0"
    );
    // The existence bitmap leaves 24 of the 56 cells unset; they get no row.
    let cells = rows
        .iter()
        .filter(|row| row["evidence_kind"] == "table_cell")
        .count();
    assert_eq!(cells, 32);
}

/// On every upstream fixture each table parses, every set cell decodes, and
/// each top-level message's recipient table rows are its recipient records,
/// in order, by display name.
#[test]
fn table_cells_agree_with_recipient_records_on_every_fixture() {
    for (fixture, expected_cells) in [
        ("tests/fixtures/pst/sample.pst", 32),
        ("tests/fixtures/upstream/tika-testPST.pst", 150),
        ("tests/fixtures/upstream/tika-various-body-types.pst", 128),
        ("tests/fixtures/upstream/java-libpst-dist-list.pst", 28),
    ] {
        let data = data_rows(Path::new(fixture));
        let evidence = &data["evidence"];
        let tables: Vec<&Value> = evidence
            .iter()
            .filter(|row| row["evidence_kind"] == "table_context")
            .collect();
        assert!(!tables.is_empty(), "{fixture}");
        for table in &tables {
            assert!(
                table["status"]
                    .as_str()
                    .unwrap()
                    .starts_with("table_parsed;"),
                "{fixture}: {table}"
            );
        }
        let cells: Vec<&Value> = evidence
            .iter()
            .filter(|row| row["evidence_kind"] == "table_cell")
            .collect();
        assert_eq!(cells.len(), expected_cells, "{fixture}");
        for cell in &cells {
            assert_eq!(cell["status"], "cell_present", "{fixture}: {cell}");
            assert_eq!(cell["decode_status"], "decoded", "{fixture}: {cell}");
            assert!(cell["property_type"].is_string(), "{fixture}: {cell}");
        }
        let top_level: std::collections::HashSet<&str> = data["messages"]
            .iter()
            .filter(|message| {
                message["message_node_id"]
                    .as_str()
                    .is_some_and(|node| node.starts_with("node_"))
            })
            .map(|message| message["message_key"].as_str().unwrap())
            .collect();
        let mut from_records: std::collections::BTreeMap<&str, Vec<(u64, &str)>> =
            Default::default();
        for recipient in data.get("recipients").into_iter().flatten() {
            let message = recipient["message_key"].as_str().unwrap();
            if top_level.contains(message) {
                from_records.entry(message).or_default().push((
                    recipient["ordinal"].as_u64().unwrap(),
                    recipient["display_name"].as_str().unwrap_or(""),
                ));
            }
        }
        let from_records: std::collections::BTreeMap<&str, Vec<&str>> = from_records
            .into_iter()
            .map(|(message, mut names)| {
                names.sort();
                (message, names.into_iter().map(|(_, name)| name).collect())
            })
            .collect();
        let mut from_cells: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
        for cell in &cells {
            if cell["source_ref"]
                .as_str()
                .unwrap()
                .contains(":recipient_table:")
                && cell["property_id"] == "0x3001"
            {
                from_cells
                    .entry(cell["owner_key"].as_str().unwrap())
                    .or_default()
                    .push(cell["decoded_value"]["value"].as_str().unwrap());
            }
        }
        assert_eq!(from_cells, from_records, "{fixture}");
    }
}

#[test]
fn attachment_table_cells_are_evidenced() {
    let rows = evidence(Path::new(
        "tests/fixtures/upstream/java-libpst-dist-list.pst",
    ));
    let table = rows
        .iter()
        .find(|row| row["evidence_kind"] == "table_context")
        .expect("attachment table status row");
    assert!(table["source_ref"]
        .as_str()
        .unwrap()
        .ends_with(":subnode_0x671:attachment_table"));
    assert_eq!(
        table["status"],
        "table_parsed; rows=2; columns=28; cells=28; unresolved_cells=0; width_mismatch_cells=0"
    );
    // Both attachments are embedded messages (PidTagAttachMethod 5).
    let methods: Vec<&Value> = rows
        .iter()
        .filter(|row| row["evidence_kind"] == "table_cell" && row["property_id"] == "0x3705")
        .map(|row| &row["decoded_value"])
        .collect();
    assert_eq!(
        methods,
        vec![
            &json!({"kind": "integer32", "value": 5}),
            &json!({"kind": "integer32", "value": 5})
        ]
    );
}
