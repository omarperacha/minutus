//! Desktop composition of the bundle-owned native Qwen4 worker.

use std::{fs, io::Read, path::Path};

use app_core::AppCore;
use model_runtime::qwen4::PinnedQwen4Worker;
use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement, SecStaticCode};

const WORKER: &str = "minutus-qwen4-worker";
const RUNTIME_LOCK: &[u8] = include_bytes!("../qwen4-runtime/runtime.lock.json");
// For this boolean entitlement, Apple's existence predicate rejects both
// an absent key and Boolean false.
const APP_REQUIREMENT: &str = r#"(identifier "com.omarperacha.zeta"
    or identifier "com.omarperacha.zeta.staging")
    and entitlement["com.apple.security.app-sandbox"] exists"#;

pub(crate) fn configure(core: AppCore, application: &Path) -> AppCore {
    if let Some(worker) = package_worker(application).or_else(development_worker) {
        core.with_qwen4_worker(worker)
    } else {
        core
    }
}

fn package_worker(application: &Path) -> Option<PinnedQwen4Worker> {
    let executable_directory = application.parent()?;
    let contents = executable_directory.parent()?;
    let resources = contents.join("Resources/qwen4-runtime");
    let lock = read_regular(&resources.join("runtime.lock.json"), 4096)?;
    if lock != RUNTIME_LOCK {
        return None;
    }
    let manifest = read_regular(&resources.join("worker.signed.sha256"), 128)?;
    let digest = manifest_digest(&manifest)?;
    validate_loaded_application_seal()?;
    verified_worker(&executable_directory.join(WORKER), digest)
}

fn verified_worker(path: &Path, digest: &str) -> Option<PinnedQwen4Worker> {
    let worker = PinnedQwen4Worker::new(path, digest).ok()?;
    worker.verify().ok()?;
    Some(worker)
}

fn validate_loaded_application_seal() -> Option<()> {
    let requirement: SecRequirement = APP_REQUIREMENT.parse().ok()?;
    let loaded = SecCode::for_self(Flags::NONE).ok()?;
    loaded.check_validity(Flags::NONE, &requirement).ok()?;
    let location = loaded.path(Flags::NONE).ok()?;
    let bundle = SecStaticCode::from_path(&location, Flags::NONE).ok()?;
    bundle
        .check_validity(
            Flags::STRICT_VALIDATE | Flags::CHECK_NESTED_CODE | Flags::NO_NETWORK_ACCESS,
            &requirement,
        )
        .ok()?;
    Some(())
}

fn manifest_digest(manifest: &[u8]) -> Option<&str> {
    let (digest, filename) = std::str::from_utf8(manifest)
        .ok()?
        .strip_suffix('\n')?
        .split_once("  ")?;
    (filename == "MacOS/minutus-qwen4-worker").then_some(digest)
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

fn development_worker() -> Option<PinnedQwen4Worker> {
    #[cfg(debug_assertions)]
    {
        let path = std::env::var_os("ZETA_DEV_QW4_WORKER")?;
        let digest = std::env::var("ZETA_DEV_QW4_WORKER_SHA256").ok()?;
        verified_worker(Path::new(&path), &digest)
    }
    #[cfg(not(debug_assertions))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_worker_requirement_compiles_on_macos() {
        assert!(APP_REQUIREMENT.parse::<SecRequirement>().is_ok());
    }

    #[test]
    fn sealed_manifest_accepts_only_the_fixed_worker_slot() {
        assert_eq!(
            manifest_digest(b"abc  MacOS/minutus-qwen4-worker\n"),
            Some("abc")
        );
        assert!(manifest_digest(b"abc  MacOS/zeta-desktop\n").is_none());
        assert!(manifest_digest(b"abc  MacOS/minutus-qwen4-worker\nextra\n").is_none());
    }
}
