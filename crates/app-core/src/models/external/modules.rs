//! Independent module verification, mixed-source setup and catalogue projection.
use crate::{AppCore, AppCoreError};
use app_storage::{ExternalModelFile, ExternalModelRegistration};
use ipc_types::{CatalogueModule, ModelModuleSource, ModelRegistrationState, ModelSelection};
use model_runtime::{
    CompanionKind, DownloadCancellation, DownloadProgress, ExternalModelError, InferenceBackend,
    ModelArtifact, ModelKey, ModelManifest, external_file_stamp, verify_external_file,
    verify_external_model_descriptor,
};
use std::{
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

impl AppCore {
    /// Projects module requirements and individual availability without exposing paths.
    ///
    /// # Errors
    /// Returns catalogue or storage failures.
    pub fn catalogue_modules(&self, key: &ModelKey) -> Result<Vec<CatalogueModule>, AppCoreError> {
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        let files = self.module_files(model)?;
        let verification_failed = self.external_registration(model)?.is_some_and(|record| {
            record.verification_failed
                || (model.multipart().is_some()
                    && !super::availability::registration_matches(model, &record))
        });
        let weight_count = model.weight_artifacts().count();
        Ok(model
            .artifacts()
            .enumerate()
            .map(|(index, artifact)| {
                let companion = model.companion(artifact.key().id());
                let file = files
                    .iter()
                    .find(|file| file.artifact_id == artifact.key().id());
                CatalogueModule {
                    artifact_id: artifact.key().id().to_owned(),
                    display_name: companion.map_or_else(
                        || {
                            if weight_count > 1 {
                                return format!("Weight shard {} of {weight_count}", index + 1);
                            }
                            model
                                .display_name()
                                .split(" · ")
                                .next()
                                .unwrap_or(model.display_name())
                                .to_owned()
                        },
                        |companion| match companion.kind() {
                            CompanionKind::VisionProjector => "Image projector".to_owned(),
                            CompanionKind::DraftModel => "Faster generation draft".to_owned(),
                        },
                    ),
                    file_name: artifact.file_name().to_owned(),
                    required: companion
                        .is_none_or(model_runtime::CompanionArtifact::required_for_setup),
                    download_bytes: artifact.download_bytes(),
                    registration_state: file.map_or(ModelRegistrationState::NotInstalled, |file| {
                        if verification_failed {
                            ModelRegistrationState::VerificationFailed
                        } else if super::access::restore_file(
                            self.external_model_access.as_ref(),
                            file,
                        )
                        .is_err()
                        {
                            ModelRegistrationState::Unavailable
                        } else {
                            module_state(artifact, file)
                        }
                    }),
                    source: file.map(|file| {
                        if file.access_bookmark.is_none()
                            && self.is_managed_module(artifact, Path::new(&file.path))
                        {
                            ModelModuleSource::Downloaded
                        } else {
                            ModelModuleSource::Imported
                        }
                    }),
                }
            })
            .collect())
    }

    /// Verifies and persists one selected module immediately. Siblings are retained.
    ///
    /// # Errors
    /// Rejects unknown artifacts, invalid content and unsupported profiles. A failure
    /// never replaces an existing registration; external bytes are never modified.
    pub fn register_catalogue_module(
        &self,
        key: &ModelKey,
        artifact_id: &str,
        path: &Path,
        progress: impl FnMut(u64, u64),
    ) -> Result<(), AppCoreError> {
        self.register_catalogue_module_with_access(key, artifact_id, path, None, progress)
    }

    /// Registers one module with opaque native read authority after content verification.
    ///
    /// # Errors
    /// Returns verification, access restoration or persistence failures. Existing
    /// references and their authority remain intact when registration fails.
    pub fn register_catalogue_module_with_access(
        &self,
        key: &ModelKey,
        artifact_id: &str,
        path: &Path,
        access_bookmark: Option<Vec<u8>>,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<(), AppCoreError> {
        let _activity = self.foreground_activity.begin_chat()?;
        let model = self.module_model(key)?;
        let artifact = module_artifact(model, artifact_id)?;
        let mut file = verified_file(artifact, path, |bytes| {
            progress(bytes, artifact.installed_bytes());
        })?;
        if !model.uses_required_module_download() {
            file.file_identity = None;
        }
        file.access_bookmark = access_bookmark;
        let already_registered = self
            .external_registration(model)?
            .is_some_and(|registration| {
                registration.files.iter().any(|retained| {
                    retained.path == file.path && retained.access_bookmark == file.access_bookmark
                })
            });
        super::access::restore_file(self.external_model_access.as_ref(), &file)?;
        if let Err(error) = self.publish_module(model, file.clone()) {
            if !already_registered {
                self.external_model_access
                    .release(Path::new(&file.path), file.access_bookmark.as_deref());
            }
            return Err(error);
        }
        Ok(())
    }

    /// Downloads only the selected module into private managed storage.
    ///
    /// # Errors
    /// Returns transfer, cancellation, verification or persistence failures. Existing
    /// imported siblings remain in place and are never downloaded or copied.
    pub fn download_catalogue_module(
        &self,
        key: &ModelKey,
        artifact_id: &str,
        cancellation: &DownloadCancellation,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<(), AppCoreError> {
        let _activity = self.foreground_activity.begin_chat()?;
        let model = self.module_model(key)?;
        if !model.download_supported() {
            return Err(ExternalModelError::Unsupported.into());
        }
        let artifact = module_artifact(model, artifact_id)?;
        self.download_module(model, artifact, cancellation, &mut progress)
    }

    /// Downloads missing required modules in catalogue order under one cancellation handle.
    ///
    /// Progress includes the active file and cumulative transfer bytes for this attempt.
    /// # Errors
    /// Returns setup, disk-space, cancellation, transfer or persistence failures.
    /// Successfully registered modules survive cancellation and later failures.
    pub fn download_required_modules(
        &self,
        key: &ModelKey,
        cancellation: &DownloadCancellation,
        mut progress: impl FnMut(&str, DownloadProgress, u64, u64),
    ) -> Result<(), AppCoreError> {
        let _activity = self.foreground_activity.begin_chat()?;
        let model = self.module_model(key)?;
        if !model.download_supported() || !model.uses_required_module_download() {
            return Err(ExternalModelError::Unsupported.into());
        }
        let modules = self.catalogue_modules(key)?;
        let pending = model
            .required_artifacts()
            .filter(|artifact| {
                !modules.iter().any(|module| {
                    module.artifact_id == artifact.key().id()
                        && module.registration_state == ModelRegistrationState::Available
                })
            })
            .collect::<Vec<_>>();
        let total = pending
            .iter()
            .map(|artifact| artifact.download_bytes())
            .sum::<u64>();
        let repairs = pending
            .iter()
            .copied()
            .filter(|artifact| {
                modules.iter().any(|module| {
                    module.artifact_id == artifact.key().id()
                        && module.source == Some(ModelModuleSource::Downloaded)
                        && module.registration_state == ModelRegistrationState::VerificationFailed
                })
            })
            .collect::<Vec<_>>();
        self.model_downloads
            .ensure_disk_space_for_repairs(&pending, &repairs, cancellation)?;
        let mut completed = 0;
        for artifact in pending {
            self.download_module(model, artifact, cancellation, |step| {
                progress(
                    artifact.key().id(),
                    step,
                    completed + step.downloaded_bytes(),
                    total,
                );
            })?;
            completed += artifact.download_bytes();
        }
        Ok(())
    }

    fn download_module(
        &self,
        model: &ModelManifest,
        artifact: &ModelArtifact,
        cancellation: &DownloadCancellation,
        progress: impl FnMut(DownloadProgress),
    ) -> Result<(), AppCoreError> {
        if cancellation.is_cancelled() {
            return Err(model_runtime::DownloadError::Cancelled.into());
        }
        let downloaded = if model.uses_required_module_download() {
            // An explicitly imported file remains external even inside the private store.
            if self
                .external_registration(model)?
                .is_some_and(|registration| {
                    registration.files.iter().any(|file| {
                        file.access_bookmark.is_some()
                            && self
                                .model_downloads
                                .owns_artifact_path(artifact, Path::new(&file.path))
                    })
                })
            {
                return Err(ExternalModelError::Registered.into());
            }
            self.model_downloads
                .download_or_repair(artifact, cancellation, progress)?
        } else {
            self.model_downloads
                .download(artifact, cancellation, progress)?
        };
        let (bytes, modified_nanos) = external_file_stamp(downloaded.path())?;
        let verified_stamp = downloaded
            .modified_at()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ExternalModelError::Changed)?
            .as_nanos()
            .to_string();
        if bytes != downloaded.byte_size() || modified_nanos != verified_stamp {
            return Err(ExternalModelError::Changed.into());
        }
        if cancellation.is_cancelled() {
            return Err(model_runtime::DownloadError::Cancelled.into());
        }
        // A managed rename changes ctime. Bind the receipt to the installed
        // descriptor with a fresh digest while this setup operation owns the bundle.
        let file_identity = if model.uses_required_module_download() {
            let (_, verified) =
                verify_external_model_descriptor(artifact, downloaded.path(), |_| {}, cancellation)
                    .map_err(|error| match error {
                        ExternalModelError::Cancelled => {
                            model_runtime::DownloadError::Cancelled.into()
                        }
                        other => AppCoreError::from(other),
                    })?;
            if verified.modified_nanos != modified_nanos {
                return Err(ExternalModelError::Changed.into());
            }
            Some(
                verified
                    .file_identity
                    .ok_or(ExternalModelError::Unsupported)?,
            )
        } else {
            None
        };
        if cancellation.is_cancelled() {
            return Err(model_runtime::DownloadError::Cancelled.into());
        }
        self.publish_module(
            model,
            ExternalModelFile {
                artifact_id: artifact.key().id().to_owned(),
                path: downloaded.path().to_string_lossy().into_owned(),
                sha256: downloaded.sha256().to_owned(),
                bytes,
                modified_nanos,
                file_identity,
                verification_failed: false,
                access_bookmark: None,
            },
        )
    }

    fn module_model(&self, key: &ModelKey) -> Result<&ModelManifest, AppCoreError> {
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if !self.catalogue_module_setup_supported(key)? {
            return Err(ExternalModelError::Unsupported.into());
        }
        Ok(model)
    }

    fn publish_module(
        &self,
        model: &ModelManifest,
        file: ExternalModelFile,
    ) -> Result<(), AppCoreError> {
        #[cfg(unix)]
        let _native = self.qwen4.legacy_admission()?;
        let previous = self.external_registration(model)?;
        let mut files = self.module_files(model)?;
        if previous
            .as_ref()
            .is_none_or(|record| record.verification_failed)
        {
            // Legacy managed receipts do not contain stable file stamps. Authenticate
            // their bytes before adopting them into the incremental format.
            for retained in &mut files {
                if retained.artifact_id != file.artifact_id {
                    super::access::restore_file(self.external_model_access.as_ref(), retained)?;
                    let bookmark = retained.access_bookmark.clone();
                    *retained = verified_file(
                        module_artifact(model, &retained.artifact_id)?,
                        Path::new(&retained.path),
                        |_| {},
                    )?;
                    retained.access_bookmark = bookmark;
                    if !model.uses_required_module_download() {
                        retained.file_identity = None;
                    }
                }
            }
        }
        files.retain(|retained| retained.artifact_id != file.artifact_id);
        files.push(file);
        let artifacts: Vec<_> = model.artifacts().collect();
        files.sort_by_key(|file| {
            artifacts
                .iter()
                .position(|artifact| artifact.key().id() == file.artifact_id)
        });
        // A sibling can disappear while the newly chosen large file is being hashed.
        // Preserve its durable identity for Locate files, but never declare it ready.
        let registration = ExternalModelRegistration {
            model_id: model.artifact().key().to_string(),
            selection: ModelSelection {
                model_id: model.key().id().to_owned(),
                model_version: model.key().version().to_owned(),
            },
            verification_failed: false,
            files,
        };
        if !model.uses_required_module_download() {
            self.model_runtime.unload_model()?;
            self.ollama_shutdown.stop_for_model_change()?;
            if let Some(store) = &self.ollama_models_directory {
                if let Some(previous) = &previous {
                    for file in &previous.files {
                        model_runtime::unlink_external_blob(
                            store,
                            Path::new(&file.path),
                            &file.sha256,
                        )?;
                    }
                }
                model_runtime::unregister_external_model_metadata(store, model)?;
            }
        }
        self.with_storage(|storage| storage.save_external_model(&registration))?;
        if let Some(previous) = previous {
            for file in previous.files {
                if !registration.files.iter().any(|retained| {
                    retained.path == file.path && retained.access_bookmark == file.access_bookmark
                }) {
                    self.external_model_access
                        .release(Path::new(&file.path), file.access_bookmark.as_deref());
                }
            }
        }
        Ok(())
    }

    fn module_files(&self, model: &ModelManifest) -> Result<Vec<ExternalModelFile>, AppCoreError> {
        if let Some(registration) = self.external_registration(model)? {
            return Ok(registration.files);
        }
        let mut files = Vec::new();
        let provider_installed = model.backend() == InferenceBackend::Ollama
            && self.catalogue_model_installed(model.key())?;
        for artifact in model.artifacts() {
            let recorded = if provider_installed {
                self.ollama_models_directory.as_ref().map(|root| {
                    (
                        root.join("blobs")
                            .join(format!("sha256-{}", artifact.sha256())),
                        artifact.sha256().to_owned(),
                        artifact.installed_bytes(),
                    )
                })
            } else if artifact.key() == model.artifact().key() {
                self.with_storage(|storage| storage.model(&model.artifact().key().to_string()))?
                    .map(|file| {
                        (
                            PathBuf::from(file.local_path),
                            file.content_digest,
                            file.byte_size,
                        )
                    })
            } else {
                self.with_storage(|storage| {
                    storage
                        .model_companion(&model.artifact().key().to_string(), artifact.key().id())
                })?
                .map(|file| {
                    (
                        PathBuf::from(file.local_path),
                        file.content_digest,
                        file.byte_size,
                    )
                })
            };
            if let Some((path, sha256, bytes)) = recorded
                && let Ok((_, modified_nanos)) = external_file_stamp(&path)
            {
                files.push(ExternalModelFile {
                    artifact_id: artifact.key().id().to_owned(),
                    path: path.to_string_lossy().into_owned(),
                    sha256,
                    bytes,
                    modified_nanos,
                    file_identity: None,
                    verification_failed: false,
                    access_bookmark: None,
                });
            }
        }
        Ok(files)
    }

    fn is_managed_module(&self, artifact: &ModelArtifact, path: &Path) -> bool {
        self.model_downloads.owns_artifact_path(artifact, path)
            || self.ollama_models_directory.as_ref().is_some_and(|root| {
                path == root
                    .join("blobs")
                    .join(format!("sha256-{}", artifact.sha256()))
            })
    }
}

fn module_artifact<'a>(
    model: &'a ModelManifest,
    artifact_id: &str,
) -> Result<&'a ModelArtifact, AppCoreError> {
    model
        .artifacts()
        .find(|artifact| artifact.key().id() == artifact_id)
        .ok_or(AppCoreError::InvalidCompanionSelection)
}

fn verified_file(
    artifact: &ModelArtifact,
    path: &Path,
    progress: impl FnMut(u64),
) -> Result<ExternalModelFile, AppCoreError> {
    external_file_stamp(path)?;
    let path = path
        .canonicalize()
        .map_err(|_| ExternalModelError::Unavailable)?;
    let verified = verify_external_file(artifact, &path, progress)?;
    Ok(ExternalModelFile {
        artifact_id: artifact.key().id().to_owned(),
        path: verified.path.to_string_lossy().into_owned(),
        sha256: artifact.sha256().to_owned(),
        bytes: artifact.installed_bytes(),
        modified_nanos: verified.modified_nanos,
        file_identity: verified.file_identity,
        verification_failed: false,
        access_bookmark: None,
    })
}

fn module_state(artifact: &ModelArtifact, file: &ExternalModelFile) -> ModelRegistrationState {
    if artifact.sha256() != file.sha256 || artifact.installed_bytes() != file.bytes {
        return ModelRegistrationState::VerificationFailed;
    }
    super::availability::registered_file_state(file)
}
