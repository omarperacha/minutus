//! Project current availability without erasing prior successful registration.
use crate::{AppCore, AppCoreError};
use app_storage::{ExternalModelFile, ExternalModelRegistration};
use ipc_types::ModelRegistrationState;
use model_runtime::{ExternalModelError, ModelKey, ModelManifest, open_verified_model_file};
use std::{collections::HashSet, path::Path};

impl AppCore {
    /// Durable registration plus current availability; missing files never erase history.
    ///
    /// # Errors
    /// Returns catalogue or persistence failures.
    pub fn catalogue_registration_state(
        &self,
        key: &ModelKey,
    ) -> Result<ModelRegistrationState, AppCoreError> {
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if let Some(registration) = self.external_registration(model)? {
            return Ok(external_state(
                model,
                &registration,
                self.external_model_access.as_ref(),
            ));
        }
        if self.catalogue_model_installed(key)? {
            return Ok(ModelRegistrationState::Available);
        }
        let recorded = self
            .with_storage(|storage| storage.model(&model.artifact().key().to_string()))?
            .is_some()
            || self.with_storage(|storage| {
                storage.provider_model_installed(&ipc_types::ModelSelection {
                    model_id: key.id().to_owned(),
                    model_version: key.version().to_owned(),
                })
            })?;
        Ok(if recorded {
            ModelRegistrationState::Unavailable
        } else {
            ModelRegistrationState::NotInstalled
        })
    }
}
pub(super) fn require_available(state: ModelRegistrationState) -> Result<(), ExternalModelError> {
    match state {
        ModelRegistrationState::Available => Ok(()),
        ModelRegistrationState::VerificationFailed => Err(ExternalModelError::Changed),
        _ => Err(ExternalModelError::Unavailable),
    }
}

pub(super) fn external_state(
    model: &ModelManifest,
    registration: &ExternalModelRegistration,
    access: &dyn super::ExternalModelAccess,
) -> ModelRegistrationState {
    if !registration_matches(model, registration) {
        return ModelRegistrationState::VerificationFailed;
    }
    let missing_required = model.required_artifacts().any(|artifact| {
        !registration
            .files
            .iter()
            .any(|file| file.artifact_id == artifact.key().id())
    });
    let mut state = ModelRegistrationState::Available;
    for file in &registration.files {
        if model.key().id() == "meta-models/muse-glimmer-1.5-30b"
            && !model
                .required_artifacts()
                .any(|artifact| artifact.key().id() == file.artifact_id)
        {
            continue;
        }
        if super::access::restore_file(access, file).is_err() {
            state = ModelRegistrationState::Unavailable;
            continue;
        }
        match registered_file_state(file) {
            ModelRegistrationState::Unavailable => state = ModelRegistrationState::Unavailable,
            ModelRegistrationState::VerificationFailed
                if state != ModelRegistrationState::Unavailable =>
            {
                state = ModelRegistrationState::VerificationFailed;
            }
            _ => {}
        }
    }
    if state == ModelRegistrationState::Available && missing_required {
        ModelRegistrationState::Incomplete
    } else {
        state
    }
}

pub(super) fn registered_file_state(file: &ExternalModelFile) -> ModelRegistrationState {
    if file.verification_failed {
        return ModelRegistrationState::VerificationFailed;
    }
    match open_verified_model_file(
        Path::new(&file.path),
        file.bytes,
        &file.modified_nanos,
        file.file_identity.as_deref(),
    ) {
        Ok(_) => ModelRegistrationState::Available,
        Err(ExternalModelError::Changed) => ModelRegistrationState::VerificationFailed,
        Err(_) => ModelRegistrationState::Unavailable,
    }
}

pub(super) fn registration_matches(
    model: &ModelManifest,
    registration: &ExternalModelRegistration,
) -> bool {
    if registration.selection.model_id != model.key().id()
        || registration.selection.model_version != model.key().version()
        || registration.verification_failed
    {
        return false;
    }
    let multipart = model.multipart().is_some();
    let mut next_position = 0;
    let mut paths = HashSet::new();
    for file in &registration.files {
        let Some((position, artifact)) = model
            .artifacts()
            .enumerate()
            .find(|(_, artifact)| artifact.key().id() == file.artifact_id)
        else {
            return false;
        };
        if multipart && (position < next_position || !paths.insert(&file.path)) {
            return false;
        }
        next_position = position + 1;
        if artifact.sha256() != file.sha256 || artifact.installed_bytes() != file.bytes {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
