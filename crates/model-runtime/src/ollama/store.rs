use std::{fs::File, io::Read, path::Path};

use sha2::{Digest, Sha256};

use crate::ModelManifest;

/// Probes a stopped local provider's pinned library manifest without launching
/// the provider. The live provider still verifies the model before inference.
#[must_use]
pub fn has_pinned_ollama_manifest(store: &Path, model: &ModelManifest) -> bool {
    let Some(distribution) = model.ollama_distribution() else {
        return false;
    };
    let Some((name, tag)) = distribution.tag().split_once(':') else {
        return false;
    };
    if !model.supports_current_runtime() || !library_component(name) || !library_component(tag) {
        return false;
    }
    let Ok(store) = store.canonicalize() else {
        return false;
    };
    let manifest = store
        .join("manifests/registry.ollama.ai/library")
        .join(name)
        .join(tag);
    if !manifest.canonicalize().is_ok_and(|path| path == manifest)
        || !manifest.metadata().is_ok_and(|metadata| metadata.is_file())
    {
        return false;
    }
    let limit = super::MAX_RESPONSE_BYTES;
    let Ok(file) = File::open(manifest) else {
        return false;
    };
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes.len() <= limit
        && format!("{:x}", Sha256::digest(bytes)) == distribution.manifest_sha256()
}

fn library_component(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn stopped_store_recognizes_only_the_exact_manifest() -> Result<(), Box<dyn std::error::Error>>
    {
        let catalogue = crate::bundled_catalogue()?;
        let model = catalogue
            .models()
            .iter()
            .find(|model| model.key().id() == "qwen/qwen3.8-27b")
            .ok_or("missing Qwen model")?;
        let store = tempfile::tempdir()?;
        assert!(!super::has_pinned_ollama_manifest(store.path(), model));
        crate::register_external_qwen_metadata(&store.path().canonicalize()?, model)?;
        assert!(super::has_pinned_ollama_manifest(store.path(), model));
        std::fs::write(
            store
                .path()
                .join("manifests/registry.ollama.ai/library/qwen3.8/27b"),
            b"{}",
        )?;
        assert!(!super::has_pinned_ollama_manifest(store.path(), model));
        Ok(())
    }
}
