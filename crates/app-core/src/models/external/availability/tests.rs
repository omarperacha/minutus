use std::{error::Error, fs, path::Path};

use app_storage::{ExternalModelFile, ExternalModelRegistration, ModelMetadata};
use ipc_types::{ModelRegistrationState, ModelSelection};
use model_runtime::{ModelCatalogue, ModelKey, verify_external_file};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::AppCore;

fn bundle_fixture(
    directory: &Path,
) -> Result<(ModelCatalogue, ModelKey, ExternalModelRegistration), Box<dyn Error>> {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../../../../model-runtime/catalogue/v5.json"
    ))?;
    let mut release = document["models"]
        .as_array_mut()
        .ok_or("missing models")?
        .pop()
        .ok_or("missing candidate")?;
    let contents = [
        b"GGUF header",
        b"GGUF middle",
        b"GGUF ending",
        b"GGUF vision",
    ];
    for (pointer, bytes) in [
        "/artifact",
        "/multipart/additionalShards/0",
        "/multipart/additionalShards/1",
        "/companions/0",
    ]
    .into_iter()
    .zip(contents)
    {
        let artifact = release.pointer_mut(pointer).ok_or("missing artifact")?;
        artifact["downloadBytes"] = bytes.len().into();
        artifact["installedBytes"] = bytes.len().into();
        artifact["sha256"] = format!("{:x}", Sha256::digest(bytes)).into();
    }
    document["models"] = Value::Array(vec![release]);
    let catalogue = ModelCatalogue::parse_json(&document.to_string())?;
    let model = catalogue.models().first().ok_or("missing candidate")?;
    let key = model.key().clone();
    let mut registration = ExternalModelRegistration {
        model_id: model.artifact().key().to_string(),
        selection: ModelSelection {
            model_id: key.id().to_owned(),
            model_version: key.version().to_owned(),
        },
        verification_failed: false,
        files: Vec::new(),
    };
    for (index, (artifact, bytes)) in model.required_artifacts().zip(contents).enumerate() {
        // Each file can retain its existing name and directory after verification.
        let shard_dir = directory.join(format!("original-{index}"));
        fs::create_dir(&shard_dir)?;
        let path = shard_dir.join("model.gguf");
        fs::write(&path, bytes)?;
        let verified = verify_external_file(artifact, &path, |_| {})?;
        registration.files.push(ExternalModelFile {
            artifact_id: artifact.key().id().to_owned(),
            path: verified.path.to_string_lossy().into_owned(),
            sha256: artifact.sha256().to_owned(),
            bytes: artifact.installed_bytes(),
            modified_nanos: verified.modified_nanos,
            access_bookmark: None,
        });
    }
    Ok((catalogue, key, registration))
}

#[test]
fn multipart_readiness_requires_every_verified_file_and_survives_reopen()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let app_dir = directory.path().join("app");
    let mut app = AppCore::initialize(&app_dir)?;
    app.model_catalogue = catalogue.clone();
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::NotInstalled
    );
    assert!(!app.catalogue_provider_available(&key)?);
    assert!(!app.external_import_supported(&key)?);

    let header = registration.files.first().ok_or("missing header")?;
    let managed_header = app_dir
        .join("models/installed")
        .join(format!("{}.gguf", header.sha256));
    fs::copy(&header.path, &managed_header)?;
    app.with_storage(|storage| {
        storage.save_model(&ModelMetadata {
            id: registration.model_id.clone(),
            display_name: "Header".into(),
            format: "gguf".into(),
            local_path: managed_header.to_string_lossy().into_owned(),
            content_digest: header.sha256.clone(),
            byte_size: header.bytes,
            imported_at: "2026-12-07T00:00:00Z".into(),
        })
    })?;
    assert!(!app.catalogue_model_installed(&key)?);
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::Unavailable
    );

    let mut partial = registration.clone();
    partial.files.truncate(1);
    app.with_storage(|storage| storage.save_external_model(&partial))?;
    assert!(!app.catalogue_model_installed(&key)?);
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::Incomplete
    );

    for index in 0..registration.files.len() {
        let mut partial = registration.clone();
        partial.files.remove(index);
        app.with_storage(|storage| storage.save_external_model(&partial))?;
        assert!(!app.catalogue_model_installed(&key)?);
        assert_eq!(
            app.catalogue_registration_state(&key)?,
            ModelRegistrationState::Incomplete
        );
    }
    app.with_storage(|storage| storage.save_external_model(&registration))?;
    drop(app);

    let mut reopened = AppCore::initialize(&app_dir)?;
    reopened.model_catalogue = catalogue;
    assert!(reopened.catalogue_model_installed(&key)?);
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::Available
    );
    let modules = reopened.catalogue_modules(&key)?;
    assert_eq!(modules.len(), 4);
    assert!(
        modules.iter().all(|module| module.required
            && module.registration_state == ModelRegistrationState::Available)
    );
    assert_eq!(modules[0].display_name, "Weight shard 1 of 3");
    assert_eq!(modules[2].display_name, "Weight shard 3 of 3");
    assert_eq!(modules[3].display_name, "Image projector");

    let away = directory.path().join("temporarily-unavailable.gguf");
    fs::rename(&header.path, &away)?;
    assert!(!reopened.catalogue_model_installed(&key)?);
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::Unavailable
    );
    assert!(reopened.catalogue_uses_external_files(&key)?);
    fs::rename(&away, &header.path)?;
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::Available
    );
    Ok(())
}

#[test]
fn invalid_multipart_file_records_are_never_ready() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let mut app = AppCore::initialize(directory.path().join("app"))?;
    app.model_catalogue = catalogue;
    let mut reorder = registration.clone();
    reorder.files.swap(1, 2);
    let mut unknown = registration.clone();
    unknown.files[1].artifact_id = "unrelated-file".into();
    let mut wrong_digest = registration.clone();
    wrong_digest.files[1].sha256 = "a".repeat(64);
    let mut revision = registration.clone();
    revision.selection.model_version = "another-release".into();
    let mut same_path = registration.clone();
    same_path.files[1].path = registration.files[0].path.clone();
    for invalid in [reorder, unknown, wrong_digest, revision, same_path] {
        app.with_storage(|storage| storage.save_external_model(&invalid))?;
        assert_eq!(
            app.catalogue_registration_state(&key)?,
            ModelRegistrationState::VerificationFailed
        );
        assert!(!app.catalogue_model_installed(&key)?);
    }
    let mut duplicate = registration;
    duplicate.files[1].artifact_id = duplicate.files[0].artifact_id.clone();
    assert!(
        app.with_storage(|storage| storage.save_external_model(&duplicate))
            .is_err()
    );
    Ok(())
}
