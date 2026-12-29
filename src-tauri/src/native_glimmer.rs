//! Composition of the separately sealed Glimmer worker.
use std::{fs, io::Read, path::Path};

use app_core::{AppCore, AppCoreError};
use model_runtime::{CompanionKind, bundled_catalogue, qwen4::PinnedQwen4Worker};
use objc2_foundation::NSProcessInfo;
use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement, SecStaticCode};

const APP_REQUIREMENT: &str = r#"(identifier "com.omarperacha.zeta"
    or identifier "com.omarperacha.zeta.staging")
    and entitlement["com.apple.security.app-sandbox"] exists"#;
const STAGING_REQUIREMENT: &str = r#"identifier "com.omarperacha.zeta.staging""#;
const RUNTIME_LOCK: &[u8] = include_bytes!("../glimmer-runtime/runtime.lock.json");

pub(crate) fn configure(core: AppCore, application: &Path) -> Result<AppCore, AppCoreError> {
    let Some(worker) = package_worker(application) else {
        return Ok(core);
    };
    core.with_glimmer_worker(worker, NSProcessInfo::processInfo().physicalMemory())?
        .with_inkling_profile(staging_identity())
}

fn staging_identity() -> bool {
    STAGING_REQUIREMENT
        .parse::<SecRequirement>()
        .ok()
        .is_some_and(|requirement| {
            SecCode::for_self(Flags::NONE)
                .is_ok_and(|code| code.check_validity(Flags::NONE, &requirement).is_ok())
        })
}

pub(crate) fn qualify_release() -> Result<(), Box<dyn std::error::Error>> {
    let executable = std::env::current_exe()?.canonicalize()?;
    package_worker(&executable).ok_or("the signed release did not admit the Glimmer worker")?;

    // This worker has its own transport. Qualify it without starting the
    // unrelated Ollama provider or creating an application profile.
    let mut catalogue = bundled_catalogue()?;
    catalogue.add_glimmer_release()?;
    let mut releases = catalogue.models().iter();
    if releases
        .clone()
        .any(|model| model.key().id() == "meta-models/muse-glimmer-30b")
    {
        return Err("the retired Glimmer release remains in the catalogue".into());
    }
    let glimmer = releases
        .find(|model| model.key().id() == model_runtime::glimmer_native::MODEL_ID)
        .ok_or("the Glimmer release is missing from the catalogue")?;
    let [projector, draft] = glimmer.companions() else {
        return Err("the Glimmer catalogue must contain a projector and a draft".into());
    };
    if !glimmer.is_integrated()
        || glimmer.required_artifacts().count() != 2
        || projector.kind() != CompanionKind::VisionProjector
        || !projector.required_for_setup()
        || draft.kind() != CompanionKind::DraftModel
        || draft.required_for_setup()
    {
        return Err("Glimmer setup differs from the qualified profile".into());
    }
    catalogue.add_inkling_release()?;
    let inkling = catalogue
        .models()
        .iter()
        .find(|model| model.is_inkling())
        .ok_or("Inkling is missing from the catalogue")?;
    if !inkling.is_integrated()
        || inkling.download_supported()
        || inkling.required_artifacts().count() != 2
        || inkling.companions().len() != 1
        || inkling.companions()[0].kind() != CompanionKind::VisionProjector
        || !inkling.companions()[0].required_for_setup()
    {
        return Err("Inkling setup differs from the local import profile".into());
    }
    let worker = executable.with_file_name("minutus-glimmer-worker");
    let protocol = serde_json::from_slice::<serde_json::Value>(RUNTIME_LOCK)?["protocol"]
        .as_u64()
        .ok_or("Glimmer runtime lock is missing its protocol version")?;
    let output = std::process::Command::new(worker)
        .arg("--protocol-version")
        .output()?;
    if !output.status.success() || output.stdout != format!("{protocol}\n").as_bytes() {
        return Err("the signed app could not start the expected Glimmer worker protocol".into());
    }
    println!(
        "Signed Glimmer and Inkling release admission, worker protocol and catalogue verified."
    );
    Ok(())
}

fn package_worker(application: &Path) -> Option<PinnedQwen4Worker> {
    let executable_directory = application.parent()?;
    let resources = executable_directory
        .parent()?
        .join("Resources/glimmer-runtime");
    if read_regular(&resources.join("runtime.lock.json"), 4096)? != RUNTIME_LOCK {
        return None;
    }
    let manifest = read_regular(&resources.join("worker.signed.sha256"), 128)?;
    let digest = std::str::from_utf8(&manifest)
        .ok()?
        .strip_suffix("  MacOS/minutus-glimmer-worker\n")?;
    let requirement: SecRequirement = APP_REQUIREMENT.parse().ok()?;
    let loaded = SecCode::for_self(Flags::NONE).ok()?;
    loaded.check_validity(Flags::NONE, &requirement).ok()?;
    let bundle = SecStaticCode::from_path(&loaded.path(Flags::NONE).ok()?, Flags::NONE).ok()?;
    bundle
        .check_validity(
            Flags::STRICT_VALIDATE | Flags::CHECK_NESTED_CODE | Flags::NO_NETWORK_ACCESS,
            &requirement,
        )
        .ok()?;
    let worker =
        PinnedQwen4Worker::new(executable_directory.join("minutus-glimmer-worker"), digest).ok()?;
    worker.verify().ok()?;
    Some(worker)
}

fn read_regular(path: &Path, limit: u64) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() || path.canonicalize().ok()? != path {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}
