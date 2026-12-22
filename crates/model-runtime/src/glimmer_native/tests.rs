use std::{
    error::Error,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

use sha2::{Digest, Sha256};

use crate::{
    PromptRenderRequest, ReasoningStrength, external_file_stamp, qwen4::open_registered_file,
};

use super::*;

#[test]
fn glimmer_handshake_leaves_transport_available_for_residency() -> Result<(), Box<dyn Error>> {
    let (_directory, mut worker) = start_fixture("read -r unused")?;
    assert!(worker.is_running());
    worker.retire()?;
    assert!(!worker.is_running());
    Ok(())
}

#[test]
fn lost_glimmer_worker_cannot_supply_an_admission() -> Result<(), Box<dyn Error>> {
    let (_directory, mut worker) =
        start_fixture("/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\nexit 7")?;
    let request = PromptRenderRequest {
        messages: Vec::new(),
        tools: Vec::new(),
        historical_tool_names: Vec::new(),
        current_date: "2026-12-20".into(),
        reasoning_strength: ReasoningStrength::Low,
        add_generation_prompt: true,
    };
    let chat = GlimmerChat::new(&request, &[], 128)?;
    assert_eq!(
        worker.count(&chat, &DownloadCancellation::new()),
        Err(Failure::WorkerFailed)
    );
    worker.retire()?;
    assert!(!worker.is_running());
    Ok(())
}

fn start_fixture(after_ready: &str) -> Result<(tempfile::TempDir, GlimmerWorker), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let payload = json!({"ready": 4096, "draft": false, "protocol": 2}).to_string();
    let executable = root.join("worker");
    let script = format!(
        "#!/bin/sh\n/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
         printf '\\{:03o}\\000\\000\\000'\nprintf '%s' '{}'\n{after_ready}\n",
        payload.len(),
        payload,
    );
    fs::write(&executable, &script)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;

    let weights = root.join("fixture");
    fs::write(&weights, b"descriptor fixture")?;
    let (bytes, modified) = external_file_stamp(&weights)?;
    let metadata = weights.metadata()?;
    let identity = format!(
        "{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec()
    );
    let files = [
        open_registered_file(&weights, bytes, &modified, &identity)?,
        open_registered_file(&weights, bytes, &modified, &identity)?,
    ];
    let pinned = PinnedQwen4Worker::new(executable, format!("{:x}", Sha256::digest(script)))?;
    let worker = GlimmerWorker::start(&pinned, &files, 4096, &DownloadCancellation::new())?;
    Ok((directory, worker))
}
