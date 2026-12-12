#[allow(dead_code)]
#[path = "../../../src-tauri/src/workspace_bookmark.rs"]
mod workspace_bookmark;

use model_runtime::{bundled_catalogue, external_file_stamp, verify_external_file};
use serde_json::{Value, json};
use std::{error::Error, fs, path::Path};

fn register(pin_path: &Path, destination: &Path, paths: &[String]) -> Result<(), Box<dyn Error>> {
    let pins: Value = serde_json::from_slice(&fs::read(pin_path)?)?;
    let pins = pins["candidate_conversion"]["required_files"]
        .as_array()
        .ok_or("missing qualification artifact pins")?;
    if pins.len() != 4 || paths.len() != pins.len() {
        return Err("the development probe requires the four pinned members".into());
    }

    let catalogue = bundled_catalogue()?;
    let model = catalogue
        .models()
        .iter()
        .find(|model| model.key().id() == "qwen/qwen4-35b-a3b")
        .ok_or("missing multipart catalogue release")?;
    let artifacts = model.required_artifacts().collect::<Vec<_>>();
    if artifacts.len() != pins.len() {
        return Err("catalogue has a different required membership".into());
    }
    let mut registrations = Vec::with_capacity(paths.len());
    for (index, ((pin, path), artifact)) in pins.iter().zip(paths).zip(artifacts).enumerate() {
        if pin["filename"].as_str() != Some(artifact.file_name())
            || pin["url"].as_str() != Some(artifact.download_url().as_str())
            || pin["bytes"].as_u64() != Some(artifact.installed_bytes())
            || pin["sha256"].as_str() != Some(artifact.sha256())
        {
            return Err("qualification pin differs from the catalogue membership".into());
        }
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
