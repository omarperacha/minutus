#[allow(dead_code)]
#[path = "../../../src-tauri/src/workspace_bookmark.rs"]
mod workspace_bookmark;

use model_runtime::{ModelCatalogue, external_file_stamp, verify_external_file};
use serde_json::{Value, json};
use std::{error::Error, fs, path::Path};

const CATALOGUE: &str = include_str!("../../../crates/model-runtime/catalogue/v5.json");

fn register(pin_path: &Path, destination: &Path, paths: &[String]) -> Result<(), Box<dyn Error>> {
    let pins: Value = serde_json::from_slice(&fs::read(pin_path)?)?;
    let pins = pins["candidate_conversion"]["required_files"]
        .as_array()
        .ok_or("missing qualification artifact pins")?;
    if pins.len() != 4 || paths.len() != pins.len() {
        return Err("the development probe requires the four pinned members".into());
    }

    let mut registrations = Vec::with_capacity(paths.len());
    for (index, (pin, path)) in pins.iter().zip(paths).enumerate() {
        let mut catalogue: Value = serde_json::from_str(CATALOGUE)?;
        let mut record = catalogue["models"][0].take();
        // The catalogue's single-artifact validator expects this field to
        // cover the stored size. The probe uses the temporary record for
        // integrity verification and derives no memory recommendation from it.
        let installed_bytes = pin["bytes"].as_u64().ok_or("invalid pinned size")?;
        let fixture_memory = record["recommendedMemoryBytes"]
            .as_u64()
            .unwrap_or_default();
        record["recommendedMemoryBytes"] = json!(fixture_memory.max(installed_bytes));
        record["artifact"] = json!({
            "id": format!("qw4-live-probe-{index}"),
            "fileName": pin["filename"],
            "format": "gguf",
            "downloadUrl": pin["url"],
            "downloadBytes": pin["bytes"],
            "installedBytes": pin["bytes"],
            "sha256": pin["sha256"],
        });
        catalogue["models"] = json!([record]);
        let parsed = ModelCatalogue::parse_json(&catalogue.to_string())?;
        let artifact = parsed.models()[0].artifact();
        let verified = verify_external_file(artifact, Path::new(path), |_| ())?;
        let canonical = verified.path.canonicalize()?;
        let bookmark = workspace_bookmark::create_read_only(&canonical)
            .map_err(|()| "development bookmark creation failed")?;
        registrations.push(json!({
            "bookmark": bookmark,
            "path": canonical,
            "size": artifact.installed_bytes(),
            "modified": verified.modified_nanos
        }));
        eprintln!("verified and registered member {}", index + 1);
    }
    fs::write(destination, serde_json::to_vec(&registrations)?)?;
    Ok(())
}

fn reopen(registration_path: &Path) -> Result<(), Box<dyn Error>> {
    let records: Vec<Value> = serde_json::from_slice(&fs::read(registration_path)?)?;
    if records.len() != 4 {
        return Err("wrong registered member count".into());
    }
    let mut guards = Vec::with_capacity(records.len());
    let mut paths = Vec::with_capacity(records.len());
    for record in records {
        let bookmark: Vec<u8> = serde_json::from_value(record["bookmark"].clone())?;
        let guard = workspace_bookmark::access(&bookmark)
            .map_err(|error| format!("development bookmark reopen failed: {error:?}"))?;
        let (size, modified) = external_file_stamp(guard.path())?;
        let canonical = guard.path().canonicalize()?;
        if record["size"].as_u64() != Some(size)
            || record["modified"].as_str() != Some(&modified)
            || record["path"] != serde_json::to_value(&canonical)?
        {
            return Err("reopened member differs from its verified registration".into());
        }
        paths.push(canonical);
        guards.push(guard);
    }
    println!("{}", serde_json::to_string(&paths)?);
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, path, pins, members @ ..] if command == "register" => {
            register(Path::new(pins), Path::new(path), members)
        }
        [command, path] if command == "reopen" => reopen(Path::new(path)),
        _ => Err("expected register state pins paths, or reopen state".into()),
    }
}
