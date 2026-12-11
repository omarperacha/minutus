//! Setup admission and exact path handoff for split GGUF, isolated from legacy providers.

use super::availability::{external_state, require_available};
use crate::{AppCore, AppCoreError};
use app_storage::ExternalModelRegistration;
use model_runtime::{ExternalModelError, ModelKey, ModelManifest};
use std::path::{Path, PathBuf};

impl AppCore {
    /// Whether the host can set up this split release.
    #[must_use]
    pub fn multipart_setup_supported(&self, model: &ModelManifest) -> bool {
        #[cfg(unix)]
        if self.qwen4_chat_supported(model) {
            return true;
        }
        self.multipart_setup_enabled && model.multipart().is_some()
    }

    /// Whether native module download and import commands can manage this release.
    ///
    /// # Errors
    /// Returns an error if the release is absent from the catalogue.
    pub fn catalogue_module_setup_supported(&self, key: &ModelKey) -> Result<bool, AppCoreError> {
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if self.multipart_setup_supported(model) {
            return Ok(true);
        }
        self.external_import_supported(key)
    }

    /// Hands the exact ordered weight paths and projector to a native loader within the host.
    ///
    /// The callback must finish file use before returning. Model changes share the
    /// foreground lease, and the native access owner retains the restored scopes.
    ///
    /// # Errors
    /// Rejects unsupported, incomplete, changed or inaccessible bundle records.
    pub fn with_multipart_model_files<T>(
        &self,
        key: &ModelKey,
        load: impl FnOnce(&[PathBuf], &Path) -> T,
    ) -> Result<T, AppCoreError> {
        let _activity = self.foreground_activity.begin_chat()?;
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if !self.multipart_setup_supported(model) {
            return Err(ExternalModelError::Unsupported.into());
        }
        let registration = self
            .external_registration(model)?
            .ok_or(ExternalModelError::Unavailable)?;
        require_available(external_state(
            model,
            &registration,
            self.external_model_access.as_ref(),
        ))?;
        // Availability establishes exact membership and catalogue order before
        // any path is exposed. The required projector follows the weights.
        let (projector, weights) = registration
            .files
            .split_last()
            .ok_or(ExternalModelError::Unavailable)?;
        let exact_path = |file: &app_storage::ExternalModelFile| {
            let path = Path::new(&file.path);
            match path.canonicalize() {
                Ok(canonical) if canonical == path => Ok(canonical),
                _ => Err(ExternalModelError::Unavailable),
            }
        };
        let weights = weights
            .iter()
            .map(exact_path)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(load(&weights, &exact_path(projector)?))
    }

    #[cfg(unix)]
    pub(in crate::models) fn open_multipart_worker_files(
        &self,
        model: &ModelManifest,
        cancellation: &model_runtime::DownloadCancellation,
    ) -> Result<[model_runtime::qwen4::RegisteredModelFile; 4], AppCoreError> {
        if cancellation.is_cancelled() {
            return Err(ExternalModelError::Cancelled.into());
        }
        if model.multipart().is_none() {
            return Err(ExternalModelError::Unsupported.into());
        }
        let mut registration = self
            .external_registration(model)?
            .ok_or(ExternalModelError::Unavailable)?;
        require_available(external_state(
            model,
            &registration,
            self.external_model_access.as_ref(),
        ))?;
        let mut upgraded = Vec::new();
        for (index, (file, artifact)) in registration
            .files
            .iter()
            .zip(model.required_artifacts())
            .enumerate()
        {
            let path = Path::new(&file.path);
            if path
                .canonicalize()
                .map_err(|_| ExternalModelError::Unavailable)?
                != path
            {
                return Err(ExternalModelError::Unavailable.into());
            }
            if file.file_identity.is_none() {
                let verification = model_runtime::verify_external_model_descriptor(
                    artifact,
                    path,
                    |_| {},
                    cancellation,
                );
                if cancellation.is_cancelled() {
                    return Err(ExternalModelError::Cancelled.into());
                }
                let (_, verified) = match verification {
                    Err(error @ ExternalModelError::Mismatch(_)) => {
                        registration.files[index].verification_failed = true;
                        self.with_storage(|store| store.save_external_model(&registration))?;
                        return Err(error.into());
                    }
                    result => result?,
                };
                if verified.modified_nanos != file.modified_nanos {
                    return Err(ExternalModelError::Changed.into());
                }
                upgraded.push((index, verified.file_identity));
            }
        }
        let receipt_changed = !upgraded.is_empty();
        for (index, identity) in upgraded {
            registration.files[index].file_identity = identity;
        }
        let [first, second, third, projector] = registration.files.as_slice() else {
            return Err(ExternalModelError::Unavailable.into());
        };
        let open = |file: &app_storage::ExternalModelFile| {
            let identity = file
                .file_identity
                .as_deref()
                .ok_or(ExternalModelError::Unavailable)?;
            model_runtime::qwen4::open_registered_file(
                Path::new(&file.path),
                file.bytes,
                &file.modified_nanos,
                identity,
            )
        };
        let files = [open(first)?, open(second)?, open(third)?, open(projector)?];
        if cancellation.is_cancelled() {
            return Err(ExternalModelError::Cancelled.into());
        }
        if receipt_changed {
            self.with_storage(|store| store.save_external_model(&registration))?;
        }
        Ok(files)
    }

    pub(super) fn remove_multipart_downloads(
        &self,
        model: &ModelManifest,
        registration: Option<&ExternalModelRegistration>,
    ) -> Result<(), AppCoreError> {
        for artifact in model.artifacts() {
            let shared = self.model_catalogue.models().iter().any(|other| {
                other.key() != model.key()
                    && other
                        .artifacts()
                        .any(|file| file.sha256() == artifact.sha256())
            });
            let externally_selected = registration.is_some_and(|record| {
                record.files.iter().any(|file| {
                    file.access_bookmark.is_some()
                        && self
                            .model_downloads
                            .owns_artifact_path(artifact, Path::new(&file.path))
                })
            });
            if !shared && !externally_selected {
                self.model_downloads.remove_artifact(artifact)?;
            }
        }
        Ok(())
    }
}
