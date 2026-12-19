//! Composition of the separately sealed Glimmer worker for Staging.
use std::{fs, io::Read, path::Path};

use app_core::{AppCore, AppCoreError};
use model_runtime::qwen4::PinnedQwen4Worker;
use objc2_foundation::NSProcessInfo;
use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement, SecStaticCode};

const STAGING_REQUIREMENT: &str = r#"identifier "com.omarperacha.zeta.staging"
    and entitlement["com.apple.security.app-sandbox"] exists"#;
const RUNTIME_LOCK: &[u8] = include_bytes!("../glimmer-runtime/runtime.lock.json");

pub(crate) fn configure(core: AppCore, application: &Path) -> Result<AppCore, AppCoreError> {
    let Some(worker) = package_worker(application) else {
        return Ok(core);
    };
    core.with_glimmer_staging(worker, NSProcessInfo::processInfo().physicalMemory())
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
    let requirement: SecRequirement = STAGING_REQUIREMENT.parse().ok()?;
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
