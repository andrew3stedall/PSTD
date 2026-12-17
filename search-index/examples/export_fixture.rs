//! Turns a JSON fixture into an export: `export_fixture SPEC.json OUT_DIR`.
//! The spec is export.json with each table given as a list of row objects. `wrong_type`
//! can name a column to write with the other type. It must hold no rows.
mod support;
use serde_json::Value;
use std::{fs, path::Path};
use support::*;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let mut spec: Value = serde_json::from_slice(&fs::read(&args[1])?)?;
    let out = Path::new(&args[2]);
    let wrong = spec.as_object_mut().unwrap().remove("wrong_type");
    for (i, shard) in spec["shards"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        fs::create_dir_all(out.join(format!("s{i}")))?;
        for (name, columns) in TABLES {
            let path = format!("s{i}/{name}.parquet");
            let file = columns.iter().map(|&(column, text)| {
                let flip = wrong.as_ref().is_some_and(|w| w == column);
                (column, text != flip)
            });
            let mut table = Table::create(&out.join(&path), &file.collect::<Vec<_>>())?;
            for row in shard[name].as_array().unwrap() {
                let cells = columns.iter().map(|(column, _)| match &row[column] {
                    Value::Null => Cell::Null,
                    Value::String(s) => s.clone().into(),
                    v => v.as_i64().unwrap().into(),
                });
                table.push(cells.collect())?;
            }
            let rows = table.close()?;
            shard[name] = file_entry(out, &path, rows)?;
        }
    }
    fs::write(out.join("export.json"), serde_json::to_vec(&spec)?)?;
    Ok(())
}
