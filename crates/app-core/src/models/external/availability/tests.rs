use std::{error::Error, fs, path::Path};

use app_storage::{ExternalModelFile, ExternalModelRegistration, ModelMetadata};
use ipc_types::{ModelRegistrationState, ModelSelection};
use model_runtime::{
    DownloadCancellation, DownloadError, DownloadPhase, ExternalModelError, ModelCatalogue,
    ModelKey, verify_external_file,
};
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
        let verified = verify_external_file(artifact, &path.canonicalize()?, |_| {})?;
        registration.files.push(ExternalModelFile {
            artifact_id: artifact.key().id().to_owned(),
            path: verified.path.to_string_lossy().into_owned(),
            sha256: artifact.sha256().to_owned(),
            bytes: artifact.installed_bytes(),
            modified_nanos: verified.modified_nanos,
            file_identity: verified.file_identity,
            verification_failed: false,
            access_bookmark: None,
        });
    }
    Ok((catalogue, key, registration))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_bundle_preferences_survive_failed_switch_and_missing_projector()
-> Result<(), Box<dyn Error>> {
    use crate::{AppCoreError, OllamaProvider, OllamaProviderConfig, OllamaService};
    use model_runtime::{OllamaSidecar, OllamaSidecarConfig, qwen4::PinnedQwen4Worker};

    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let root = directory.path().join("app");
    let absent = directory.path().join("unavailable-worker");
    let reopen = || -> Result<AppCore, Box<dyn Error>> {
        let service = OllamaService::bundled(
            OllamaProvider::new(OllamaProviderConfig::default())?,
            OllamaSidecar::new(),
            OllamaSidecarConfig::new(&absent, root.join("ollama-models")),
        );
        let mut app = AppCore::initialize_with_ollama(&root, service, &absent, None)?
            .with_qwen4_worker(PinnedQwen4Worker::new(&absent, "0".repeat(64))?);
        app.model_catalogue = catalogue.clone();
        Ok(app)
    };
    let app = reopen()?;
    let model = app.model_catalogue().model(&key).ok_or("missing fixture")?;
    assert!(app.catalogue_chat_supported(model));
    assert!(app.catalogue_module_setup_supported(&key)?);
    assert!(!app.catalogue_model_installed(&key)?);
    let qwen4 = &registration.selection;
    let date = "2026-12-08T00:00:00Z";
    assert!(app.set_default_model(qwen4, date).is_err());
    for file in &registration.files {
        app.register_catalogue_module(&key, &file.artifact_id, Path::new(&file.path), |_, _| {})?;
    }

    let project = app.create_project("Fixture", date)?;
    let previous = app.create_project_conversation(&project.id, date)?;
    let legacy = ModelSelection {
        model_id: "qwen/qwen3.8-27b".into(),
        model_version: "previous-model".into(),
    };
    app.with_storage(|storage| storage.set_conversation_model(&previous.id, &legacy))?;
    let activity = app.begin_chat_activity()?;
    assert!(
        app.activate_conversation_model(&absent, &previous.id, qwen4, "failed-switch", &activity)
            .is_err()
    );
    drop(activity);
    assert_eq!(
        app.conversation_model(&previous.id)?.as_ref(),
        Some(&legacy)
    );

    app.set_default_model(qwen4, date)?;
    app.set_project_model(&project.id, Some(qwen4), date)?;
    let selected = app.create_project_conversation(&project.id, date)?;
    assert_eq!(app.conversation_model(&selected.id)?.as_ref(), Some(qwen4));
    assert_eq!(app.conversation_image_limit(&selected.id)?, 1);
    drop(app);

    let projector = registration.files.last().ok_or("missing projector")?;
    fs::rename(
        &projector.path,
        directory.path().join("disconnected-projector.gguf"),
    )?;
    let app = reopen()?;
    assert_eq!(app.default_model()?.as_ref(), Some(qwen4));
    assert_eq!(app.project_model(&project.id)?.as_ref(), Some(qwen4));
    assert_eq!(app.conversation_model(&selected.id)?.as_ref(), Some(qwen4));
    assert!(!app.catalogue_model_installed(&key)?);
    assert!(matches!(
        app.conversation_image_limit(&selected.id),
        Err(AppCoreError::VisionProjectorNotInstalled)
    ));
    Ok(())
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
        if cfg!(unix) {
            ModelRegistrationState::VerificationFailed
        } else {
            ModelRegistrationState::Available
        }
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn old_bundle_receipts_upgrade_only_after_complete_verification() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, verified) = bundle_fixture(directory.path())?;
    let mut app = AppCore::initialize(directory.path().join("app"))?;
    app.model_catalogue = catalogue;
    let model = app.model_catalogue.model(&key).ok_or("missing bundle")?;
    let mut legacy = verified.clone();
    for file in &mut legacy.files {
        file.file_identity = None;
    }
    app.with_storage(|store| store.save_external_model(&legacy))?;
    let receipt = || app.with_storage(|store| store.external_model(&legacy.model_id));
    let cancelled = DownloadCancellation::new();
    cancelled.cancel();
    assert!(matches!(
        app.open_multipart_worker_files(model, &cancelled),
        Err(crate::AppCoreError::ExternalModel(
            ExternalModelError::Cancelled
        ))
    ));
    assert_eq!(receipt()?.as_ref(), Some(&legacy));

    let cancel = DownloadCancellation::new();
    let _files = app.open_multipart_worker_files(model, &cancel)?;
    assert_eq!(receipt()?.as_ref(), Some(&verified));
    let _reopened = app.open_multipart_worker_files(model, &cancel)?;
    assert_eq!(receipt()?.as_ref(), Some(&verified));
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_failed_legacy_member_leaves_other_receipts_unchanged() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, mut legacy) = bundle_fixture(directory.path())?;
    let mut app = AppCore::initialize(directory.path().join("app"))?;
    app.model_catalogue = catalogue;
    let model = app.model_catalogue.model(&key).ok_or("missing bundle")?;
    for file in &mut legacy.files {
        file.file_identity = None;
    }
    let projector = legacy.files.last_mut().ok_or("missing projector")?;
    let wrong_projector = directory.path().join("other-projector.gguf");
    fs::write(&wrong_projector, b"GGUF legacy")?;
    let path = wrong_projector.canonicalize()?;
    let (_, modified) = model_runtime::external_file_stamp(&path)?;
    projector.path = path.to_string_lossy().into_owned();
    projector.modified_nanos = modified;
    app.with_storage(|store| store.save_external_model(&legacy))?;

    assert!(matches!(
        app.open_multipart_worker_files(model, &DownloadCancellation::new()),
        Err(crate::AppCoreError::ExternalModel(
            ExternalModelError::Mismatch(_)
        ))
    ));
    legacy
        .files
        .last_mut()
        .ok_or("missing projector")?
        .verification_failed = true;
    let stored = app.with_storage(|store| store.external_model(&legacy.model_id))?;
    assert_eq!(stored.as_ref(), Some(&legacy));
    let states: Vec<_> = app
        .catalogue_modules(&key)?
        .into_iter()
        .map(|row| row.registration_state)
        .collect();
    assert_eq!(
        states,
        [
            ModelRegistrationState::Available,
            ModelRegistrationState::Available,
            ModelRegistrationState::Available,
            ModelRegistrationState::VerificationFailed
        ]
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

#[test]
fn multipart_setup_reopens_registered_paths_and_only_removes_managed_files()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let app_dir = directory.path().join("app");
    let mut app = AppCore::initialize(&app_dir)?;
    app.model_catalogue = catalogue.clone();
    let [first, managed, third, projector] = registration.files.as_slice() else {
        return Err("expected three shards and a projector".into());
    };
    assert!(
        app.register_catalogue_module(&key, &first.artifact_id, Path::new(&first.path), |_, _| {})
            .is_err()
    );
    app.multipart_setup_enabled = true;
    assert!(!app.catalogue_provider_available(&key)?);
    app.register_catalogue_module(&key, &first.artifact_id, Path::new(&first.path), |_, _| {})?;
    assert!(
        app.register_catalogue_module(&key, &third.artifact_id, Path::new(&first.path), |_, _| {})
            .is_err()
    );
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::Incomplete
    );
    let owned_path = app_dir
        .join("models/installed")
        .join(format!("{}.gguf", managed.sha256));
    fs::rename(&managed.path, &owned_path)?;
    app.download_catalogue_module(
        &key,
        &managed.artifact_id,
        &DownloadCancellation::new(),
        |_| {},
    )?;
    app.register_catalogue_module(&key, &third.artifact_id, Path::new(&third.path), |_, _| {})?;
    assert!(app.with_multipart_model_files(&key, |_, _| ()).is_err());
    assert!(!app.catalogue_model_installed(&key)?);
    app.register_catalogue_module(
        &key,
        &projector.artifact_id,
        Path::new(&projector.path),
        |_, _| {},
    )?;
    drop(app);

    let mut reopened = AppCore::initialize(&app_dir)?;
    reopened.multipart_setup_enabled = true;
    reopened.model_catalogue = catalogue;
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::Available
    );
    let original_paths = [
        Path::new(&first.path).canonicalize()?,
        owned_path.canonicalize()?,
        Path::new(&third.path).canonicalize()?,
    ];
    let decoy = original_paths[0].with_file_name("Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf");
    fs::write(&decoy, b"unregistered sibling")?;
    let projector_path = Path::new(&projector.path).canonicalize()?;
    reopened.with_multipart_model_files(&key, |weights, vision| {
        assert_eq!(weights, original_paths);
        assert_eq!(vision, projector_path);
        assert!(reopened.forget_external_model(&key).is_err());
    })?;
    let relocated = directory.path().join("relocated-projector.gguf");
    fs::rename(&projector.path, &relocated)?;
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::Unavailable
    );
    assert!(reopened.catalogue_uses_external_files(&key)?);
    assert!(
        reopened
            .with_multipart_model_files(&key, |_, _| ())
            .is_err()
    );
    reopened.register_catalogue_module(&key, &projector.artifact_id, &relocated, |_, _| {})?;
    assert!(reopened.catalogue_model_installed(&key)?);
    reopened.forget_external_model(&key)?;
    assert!(!owned_path.exists());
    assert_eq!(fs::read(&first.path)?, b"GGUF header");
    assert_eq!(fs::read(&third.path)?, b"GGUF ending");
    assert_eq!(fs::read(relocated)?, b"GGUF vision");
    assert_eq!(
        reopened.catalogue_registration_state(&key)?,
        ModelRegistrationState::NotInstalled
    );
    Ok(())
}

#[test]
fn interrupted_multipart_import_preserves_the_existing_record() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let mut app = AppCore::initialize(directory.path().join("app"))?;
    app.model_catalogue = catalogue;
    app.multipart_setup_enabled = true;
    let [header, _, _, projector] = registration.files.as_slice() else {
        return Err("expected three shards and a projector".into());
    };
    app.register_catalogue_module(
        &key,
        &header.artifact_id,
        Path::new(&header.path),
        |_, _| {},
    )?;
    let before = app.catalogue_modules(&key)?;
    let displaced = directory.path().join("displaced-vision.gguf");
    let mut displaced_during_verification = false;
    let result = app.register_catalogue_module(
        &key,
        &projector.artifact_id,
        Path::new(&projector.path),
        |bytes, _| {
            if bytes == 0 {
                displaced_during_verification = fs::rename(&projector.path, &displaced).is_ok();
            }
        },
    );
    assert!(displaced_during_verification && result.is_err());
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::Incomplete
    );
    assert_eq!(app.catalogue_modules(&key)?, before);
    Ok(())
}

#[test]
fn multipart_download_cancellation_keeps_verified_members_for_retry() -> Result<(), Box<dyn Error>>
{
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let app_dir = directory.path().join("app");
    let mut app = AppCore::initialize(&app_dir)?;
    app.model_catalogue = catalogue;
    app.multipart_setup_enabled = true;
    let [first, second, third, projector] = registration.files.as_slice() else {
        return Err("expected three shards and a projector".into());
    };
    // Seed private cache files. Full SHA verification still runs via the download manager.
    for file in &registration.files {
        let owned = app_dir
            .join("models/installed")
            .join(format!("{}.gguf", file.sha256));
        fs::rename(&file.path, &owned)?;
    }
    let cancel = DownloadCancellation::new();
    let result = app.download_required_modules(&key, &cancel, |id, step, bytes, total| {
        assert!(bytes <= total);
        if id == second.artifact_id && step.phase() == DownloadPhase::Verifying {
            cancel.cancel();
        }
    });
    assert!(matches!(
        result,
        Err(crate::AppCoreError::ModelDownload(DownloadError::Cancelled))
    ));
    let modules = app.catalogue_modules(&key)?;
    assert_eq!(
        modules[0].registration_state,
        ModelRegistrationState::Available
    );
    assert_eq!(
        modules[1].registration_state,
        ModelRegistrationState::NotInstalled
    );
    assert!(!app.catalogue_model_installed(&key)?);
    let mut transferred = Vec::new();
    app.download_required_modules(
        &key,
        &DownloadCancellation::new(),
        |id, step, bytes, total| {
            assert_eq!(total, second.bytes + third.bytes + projector.bytes);
            assert_ne!(id, first.artifact_id);
            if step.phase() == DownloadPhase::Installing {
                transferred.push((id.to_owned(), bytes));
            }
        },
    )?;
    assert_eq!(
        transferred,
        [
            (second.artifact_id.clone(), second.bytes),
            (third.artifact_id.clone(), second.bytes + third.bytes),
            (
                projector.artifact_id.clone(),
                second.bytes + third.bytes + projector.bytes
            ),
        ]
    );
    assert!(app.catalogue_model_installed(&key)?);
    assert!(!app.catalogue_uses_external_files(&key)?);
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn inkling_allows_local_setup_and_rejects_all_download_paths() -> Result<(), Box<dyn Error>> {
    use crate::AppCoreError;
    use model_runtime::qwen4::PinnedQwen4Worker;

    let directory = tempfile::tempdir()?;
    let worker = PinnedQwen4Worker::new(directory.path().join("unused-worker"), "0".repeat(64))?;
    let app = AppCore::initialize(directory.path())?
        .with_glimmer_worker(worker, 32 * 1024 * 1024 * 1024)?
        .with_inkling_profile(false)?;
    let model = app
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.is_inkling())
        .ok_or("missing Inkling")?;
    let key = model.key();
    assert!(app.catalogue_chat_supported(model));
    assert!(app.catalogue_module_setup_supported(key)?);
    let before = app.catalogue_modules(key)?;
    let cancel = DownloadCancellation::new();
    for result in [
        app.download_catalogue_module(key, model.artifact().key().id(), &cancel, |_| {}),
        app.download_required_modules(key, &cancel, |_, _, _, _| {}),
        app.install_catalogue_model(key, &[], &cancel, |_| {}, "2026-12-28T00:00:00Z")
            .map(|_| ()),
    ] {
        assert!(matches!(
            result,
            Err(AppCoreError::ExternalModel(ExternalModelError::Unsupported))
        ));
    }
    assert_eq!(app.catalogue_modules(key)?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn glimmer_setup_keeps_imported_weights_and_downloads_only_the_required_projector()
-> Result<(), Box<dyn Error>> {
    use crate::{AppCoreError, OllamaProvider, OllamaProviderConfig, OllamaService};
    use ipc_types::ModelModuleSource;
    use model_runtime::{OllamaSidecar, OllamaSidecarConfig};

    let directory = tempfile::tempdir()?;
    let root = directory.path().join("app");
    let absent = directory.path().join("unavailable-worker");
    let service = OllamaService::bundled(
        OllamaProvider::new(OllamaProviderConfig::default())?,
        OllamaSidecar::new(),
        OllamaSidecarConfig::new(&absent, root.join("ollama-models")),
    );
    let mut app =
        AppCore::initialize_with_ollama(&root, service, &absent, Some(root.join("ollama-models")))?;
    let mut document: Value = serde_json::from_str(include_str!(
        "../../../../../model-runtime/catalogue/glimmer.json"
    ))?;
    let target_bytes = b"GGUF target";
    let projector_bytes = b"GGUF image projector";
    let draft_bytes = b"GGUF draft data";
    for (pointer, bytes) in [
        ("/models/0/artifact", target_bytes.as_slice()),
        ("/models/0/companions/0", projector_bytes.as_slice()),
        ("/models/0/companions/1", draft_bytes.as_slice()),
    ] {
        let artifact = document.pointer_mut(pointer).ok_or("missing artifact")?;
        artifact["downloadBytes"] = bytes.len().into();
        artifact["installedBytes"] = bytes.len().into();
        artifact["sha256"] = format!("{:x}", Sha256::digest(bytes)).into();
    }
    app.model_catalogue = ModelCatalogue::parse_json(&document.to_string())?;
    let model = &app.model_catalogue().models()[0];
    let key = model.key();
    let target = model.artifact();
    let [projector, draft] = model.companions() else {
        return Err("expected a projector and draft".into());
    };
    let (projector, draft) = (projector.artifact(), draft.artifact());
    let local_target = directory.path().join("original-target.gguf");
    fs::write(&local_target, target_bytes)?;
    app.register_catalogue_module(key, target.key().id(), &local_target, |_, _| {})?;
    assert!(!app.catalogue_model_installed(key)?);

    // A complete retained transfer enters the ordinary final verification and publication path.
    let partial = root
        .join("models/partial")
        .join(format!("{}.part", projector.sha256()));
    fs::write(&partial, projector_bytes)?;
    let attempt = app.install_catalogue_model(
        key,
        &[],
        &DownloadCancellation::new(),
        |_| {},
        "2026-12-19T00:00:00Z",
    );
    assert!(matches!(
        attempt,
        Err(AppCoreError::ExternalModel(ExternalModelError::Unsupported))
    ));
    let cancel = DownloadCancellation::new();
    let attempt = app.download_required_modules(key, &cancel, |id, step, _, total| {
        assert_eq!(id, projector.key().id());
        assert_eq!(total, projector.download_bytes());
        if step.phase() == DownloadPhase::Verifying {
            cancel.cancel();
        }
    });
    assert!(matches!(
        attempt,
        Err(AppCoreError::ModelDownload(DownloadError::Cancelled))
    ));
    assert!(!app.catalogue_model_installed(key)?);

    let mut published = Vec::new();
    app.download_required_modules(
        key,
        &DownloadCancellation::new(),
        |id, step, bytes, total| {
            assert_eq!(total, projector.download_bytes());
            if step.phase() == DownloadPhase::Installing {
                assert_eq!(bytes, total);
                published.push(id.to_owned());
            }
        },
    )?;
    assert_eq!(published, [projector.key().id()]);
    assert!(app.catalogue_model_installed(key)?);

    let local_draft = directory.path().join("optional-draft.gguf");
    fs::write(&local_draft, draft_bytes)?;
    app.register_catalogue_module(key, draft.key().id(), &local_draft, |_, _| {})?;
    fs::write(&local_draft, b"GGUF changed draft")?;
    assert!(app.catalogue_model_installed(key)?);
    let modules = app.catalogue_modules(key)?;
    assert_eq!(modules[0].source, Some(ModelModuleSource::Imported));
    assert_eq!(modules[1].source, Some(ModelModuleSource::Downloaded));
    assert_eq!(
        modules[2].registration_state,
        ModelRegistrationState::VerificationFailed
    );
    assert_eq!(fs::read(&local_target)?, target_bytes);
    Ok(())
}

#[test]
fn multipart_retry_repairs_only_the_damaged_managed_shard() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let app_dir = directory.path().join("app");
    let mut app = AppCore::initialize(&app_dir)?;
    app.model_catalogue = catalogue;
    app.multipart_setup_enabled = true;
    let [first, second, third, projector] = registration.files.as_slice() else {
        return Err("expected three shards and a projector".into());
    };
    for external in [first, third, projector] {
        app.register_catalogue_module(
            &key,
            &external.artifact_id,
            Path::new(&external.path),
            |_, _| {},
        )?;
    }
    let expected = fs::read(&second.path)?;
    let owned = app_dir
        .join("models/installed")
        .join(format!("{}.gguf", second.sha256));
    fs::rename(&second.path, &owned)?;
    app.download_catalogue_module(
        &key,
        &second.artifact_id,
        &DownloadCancellation::new(),
        |_| {},
    )?;
    assert!(app.catalogue_model_installed(&key)?);
    fs::write(&owned, b"GGUF")?;
    assert_eq!(
        app.catalogue_registration_state(&key)?,
        ModelRegistrationState::VerificationFailed
    );

    // Simulate a complete retained transfer so repair can publish without networking.
    let partial = app_dir
        .join("models/partial")
        .join(format!("{}.part", second.sha256));
    fs::write(&partial, &expected)?;
    let before = app.catalogue_modules(&key)?;
    let mut repaired = Vec::new();
    app.download_required_modules(&key, &DownloadCancellation::new(), |id, step, _, _| {
        if step.phase() == DownloadPhase::Installing {
            repaired.push(id.to_owned());
        }
    })?;
    assert_eq!(repaired, std::slice::from_ref(&second.artifact_id));
    assert_eq!(fs::read(owned)?, expected);
    assert!(app.catalogue_model_installed(&key)?);
    let after = app.catalogue_modules(&key)?;
    for index in [0, 2, 3] {
        assert_eq!(after[index], before[index]);
    }
    assert_eq!(fs::read(&first.path)?, b"GGUF header");
    assert_eq!(fs::read(&third.path)?, b"GGUF ending");
    assert_eq!(fs::read(&projector.path)?, b"GGUF vision");
    Ok(())
}

#[test]
fn multipart_repair_preserves_a_bookmarked_import_in_the_managed_slot() -> Result<(), Box<dyn Error>>
{
    let directory = tempfile::tempdir()?;
    let (catalogue, key, registration) = bundle_fixture(directory.path())?;
    let app_dir = directory.path().join("app");
    let mut app = AppCore::initialize(&app_dir)?;
    app.model_catalogue = catalogue;
    app.multipart_setup_enabled = true;
    let first = &registration.files[0];
    let owned = app_dir
        .join("models/installed")
        .join(format!("{}.gguf", first.sha256));
    fs::rename(&first.path, &owned)?;
    app.register_catalogue_module_with_access(
        &key,
        &first.artifact_id,
        &owned,
        Some(vec![1]),
        |_, _| {},
    )?;
    fs::write(&owned, b"GGUF")?;
    let before = app.catalogue_modules(&key)?;
    let attempt = app.download_catalogue_module(
        &key,
        &first.artifact_id,
        &DownloadCancellation::new(),
        |_| {},
    );
    assert!(matches!(
        attempt,
        Err(crate::AppCoreError::ExternalModel(
            ExternalModelError::Registered
        ))
    ));
    assert_eq!(fs::read(&owned)?, b"GGUF");
    assert_eq!(app.catalogue_modules(&key)?, before);
    Ok(())
}
