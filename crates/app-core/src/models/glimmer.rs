//! Staging-only Glimmer worker composition, verified files, and residency.
use std::{fs::File, path::Path, sync::atomic::Ordering};

use model_runtime::{
    DownloadCancellation, GenerationBinding, GenerationEvent, ModelArtifact, ModelManifest,
    glimmer_native::{self, GlimmerChat, GlimmerWorker},
    qwen4::{PinnedQwen4Worker, Qwen4WorkerError},
};

use crate::{AppCore, AppCoreError, CompanionKind, ModelKey, PromptRenderRequest};

pub(crate) struct GlimmerService {
    worker: PinnedQwen4Worker,
    memory_bytes: u64,
}

impl AppCore {
    /// Enables the signed Staging Glimmer worker and its separate catalogue release.
    ///
    /// # Errors
    /// Returns a catalogue validation or duplicate identity error.
    pub fn with_glimmer_staging(
        mut self,
        worker: PinnedQwen4Worker,
        memory_bytes: u64,
    ) -> Result<Self, AppCoreError> {
        self.model_catalogue.add_glimmer_staging()?;
        self.glimmer = Some(GlimmerService {
            worker,
            memory_bytes,
        });
        Ok(self)
    }

    pub(crate) fn glimmer_binding(
        &self,
        model: &ModelManifest,
        context: u32,
    ) -> Result<GenerationBinding, AppCoreError> {
        if !(4096..=glimmer_native::CONTEXT_TOKENS).contains(&context)
            || model.key().id() != glimmer_native::MODEL_ID
            || model.backend_compatibility_version() != glimmer_native::REVISION
        {
            return Err(AppCoreError::InvalidInferenceLimits);
        }
        let native = self.glimmer.as_ref().ok_or(Qwen4WorkerError::Unavailable)?;
        let draft = self.glimmer_draft(model, native);
        Ok(GenerationBinding::glimmer_native(
            model,
            native.worker.sha256(),
            context,
            draft.map(ModelArtifact::sha256),
        ))
    }

    fn glimmer_draft<'a>(
        &self,
        model: &'a ModelManifest,
        native: &GlimmerService,
    ) -> Option<&'a ModelArtifact> {
        if native.memory_bytes < glimmer_native::DRAFT_MEMORY_BYTES {
            return None;
        }
        let companion = model
            .companions()
            .iter()
            .find(|item| item.kind() == CompanionKind::DraftModel)?;
        let artifact = companion.artifact();
        if let Ok(Some(registration)) = self.external_registration(model) {
            let file = registration
                .files
                .iter()
                .find(|file| file.artifact_id == artifact.key().id())?;
            if file.sha256 != artifact.sha256()
                || file.bytes != artifact.installed_bytes()
                || !self
                    .restore_glimmer_file(file)
                    .is_ok_and(|()| !file.verification_failed)
                || model_runtime::open_verified_model_file(
                    Path::new(&file.path),
                    file.bytes,
                    &file.modified_nanos,
                    file.file_identity.as_deref(),
                )
                .is_err()
            {
                return None;
            }
            return Some(artifact);
        }
        self.catalogue_companion_installed_by_id(model.key(), artifact.key().id())
            .unwrap_or(false)
            .then_some(artifact)
    }

    fn restore_glimmer_file(
        &self,
        file: &app_storage::ExternalModelFile,
    ) -> Result<(), model_runtime::ExternalModelError> {
        self.external_model_access
            .restore(Path::new(&file.path), file.access_bookmark.as_deref())
    }

    fn open_glimmer_artifact(
        &self,
        model: &ModelManifest,
        artifact: &ModelArtifact,
        cancel: &DownloadCancellation,
    ) -> Result<File, AppCoreError> {
        let model_id = model.artifact().key().to_string();
        let path = if let Some(registration) = self.external_registration(model)? {
            let file = registration
                .files
                .iter()
                .find(|file| file.artifact_id == artifact.key().id())
                .ok_or(AppCoreError::InstalledModelNotFound)?;
            self.restore_glimmer_file(file)?;
            if file.verification_failed
                || file.sha256 != artifact.sha256()
                || file.bytes != artifact.installed_bytes()
            {
                return Err(AppCoreError::InstalledModelInvalid);
            }
            if let Some(identity) = file.file_identity.as_deref() {
                return Ok(model_runtime::open_verified_model_file(
                    Path::new(&file.path),
                    file.bytes,
                    &file.modified_nanos,
                    Some(identity),
                )?);
            }
            file.path.clone()
        } else if model.artifact().key() == artifact.key() {
            self.with_storage(|store| store.model(&model_id))?
                .ok_or(AppCoreError::InstalledModelNotFound)?
                .local_path
        } else {
            self.with_storage(|store| store.model_companion(&model_id, artifact.key().id()))?
                .ok_or(AppCoreError::InstalledModelNotFound)?
                .local_path
        };
        Ok(model_runtime::verify_external_model_descriptor(
            artifact,
            Path::new(&path),
            |_| {},
            cancel,
        )?
        .0)
    }

    fn run_glimmer<T>(
        &self,
        key: &ModelKey,
        context: u32,
        binding: &GenerationBinding,
        cancel: &DownloadCancellation,
        run: impl FnOnce(&mut GlimmerWorker) -> Result<T, Qwen4WorkerError>,
    ) -> Result<(T, bool), AppCoreError> {
        let _residency = self.qwen4.glimmer_admission()?;
        if self.shutdown_started.load(Ordering::Acquire) {
            return Err(Qwen4WorkerError::Cancelled.into());
        }
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if &self.glimmer_binding(model, context)? != binding {
            return Err(AppCoreError::InstalledModelInvalid);
        }
        let native = self.glimmer.as_ref().ok_or(Qwen4WorkerError::Unavailable)?;
        let vision = model
            .multimodal_profile()
            .and_then(|profile| profile.projector_artifact_id())
            .and_then(|id| model.companion(id))
            .ok_or(AppCoreError::VisionProjectorNotInstalled)?;
        let primary = self.open_glimmer_artifact(model, model.artifact(), cancel)?;
        let projector = self.open_glimmer_artifact(model, vision.artifact(), cancel)?;
        let draft = self
            .glimmer_draft(model, native)
            .map(|artifact| self.open_glimmer_artifact(model, artifact, cancel))
            .transpose()?;
        self.model_runtime.unload_model()?;
        self.ollama_shutdown.stop_for_model_change()?;
        let files = [&primary, &projector]
            .into_iter()
            .chain(draft.iter())
            .collect::<Vec<_>>();
        let mut draft_enabled = draft.is_some();
        let started = match GlimmerWorker::start(&native.worker, &files, context, cancel) {
            Err(Qwen4WorkerError::WorkerFailed | Qwen4WorkerError::InvalidResponse)
                if draft_enabled && !cancel.is_cancelled() =>
            {
                // The failed child has already been reaped. Both paths share
                // the exact target vocabulary, template and projector.
                draft_enabled = false;
                GlimmerWorker::start(&native.worker, &[&primary, &projector], context, cancel)
            }
            result => result,
        };
        let mut worker = started.inspect_err(|error| {
            if *error == Qwen4WorkerError::UnconfirmedRetirement {
                self.qwen4.mark_unconfirmed_retirement();
            }
        })?;
        let result = run(&mut worker);
        worker
            .retire()
            .inspect_err(|_| self.qwen4.mark_unconfirmed_retirement())?;
        Ok((result?, draft_enabled))
    }

    pub(super) fn check_glimmer_startup(
        &self,
        model: &ModelManifest,
        activity: &crate::ChatActivityLease,
    ) -> Result<(), AppCoreError> {
        let context = model.defaults().context_tokens();
        let binding = self.glimmer_binding(model, context)?;
        let cancel = activity.worker_cancellation();
        self.run_glimmer(model.key(), context, &binding, &cancel, |_| Ok(()))?;
        Ok(())
    }

    pub(crate) fn glimmer_count(
        &self,
        binding: &GenerationBinding,
        (context, output): (u32, u32),
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        cancel: &DownloadCancellation,
    ) -> Result<u64, AppCoreError> {
        let model = self.model_for_binding(binding)?;
        let chat = GlimmerChat::new(prompt, images, output)?;
        let result = self.run_glimmer(model.key(), context, binding, cancel, |worker| {
            worker.count(&chat, cancel)
        });
        match result {
            Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::InvalidAdmission)) => {
                let available_tokens = u64::from(context);
                // The worker rejected the prompt plus its reserved output.
                // Report the proven lower bound so prompt admission can compact.
                Err(agent_core::ContextAdmissionError::ContextLimitExceeded {
                    required_tokens: available_tokens + 1,
                    available_tokens,
                }
                .into())
            }
            result => result.map(|(count, _)| count),
        }
    }

    pub(crate) fn glimmer_generate(
        &self,
        generation_id: &str,
        binding: &GenerationBinding,
        limits: (u32, u32),
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        mut emit: impl FnMut(GenerationEvent),
    ) -> Result<(), AppCoreError> {
        let model = self.model_for_binding(binding)?;
        let chat = GlimmerChat::new(prompt, images, limits.1)?;
        let cancel = DownloadCancellation::new();
        {
            let mut active = self
                .ollama_generations
                .lock()
                .map_err(|_| AppCoreError::OllamaServiceUnavailable)?;
            if active.contains_key(generation_id) {
                return Err(AppCoreError::ForegroundActivityBusy);
            }
            active.insert(generation_id.to_owned(), cancel.clone());
        }
        let result = self.run_glimmer(model.key(), limits.0, binding, &cancel, |worker| {
            worker.generate(&chat, &cancel, &mut emit)
        });
        self.ollama_generations
            .lock()
            .map_err(|_| AppCoreError::OllamaServiceUnavailable)?
            .remove(generation_id);
        if cancel.is_cancelled() && result.is_err() {
            emit(GenerationEvent::Cancelled);
        }
        let (usage, enabled) = result?;
        let _ = self.record_diagnostic(audit_log::DiagnosticEvent::GlimmerDraftCompleted {
            enabled,
            proposed: usage.proposed,
            accepted: usage.accepted,
        });
        Ok(())
    }
}
