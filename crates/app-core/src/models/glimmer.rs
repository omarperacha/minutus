//! Sealed descriptor worker composition, verified files, and residency.
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use model_runtime::{
    DownloadCancellation, GenerationBinding, GenerationEvent, ModelAdapterKind, ModelArtifact,
    ModelManifest,
    glimmer_native::{self, DescriptorChatProfile, GlimmerChat, GlimmerWorker},
    qwen4::{PinnedQwen4Worker, Qwen4WorkerError, RegisteredModelFile, open_registered_file},
};

use crate::{AppCore, AppCoreError, ChatActivityLease, CompanionKind, PromptRenderRequest};

use super::qwen4::{NativeCacheScope, NativeChatRequest, NativeResident};

pub(crate) struct GlimmerService {
    worker: PinnedQwen4Worker,
    memory_bytes: u64,
    inkling_prefix_reuse: bool,
}

impl GlimmerService {
    fn binding(
        &self,
        model: &ModelManifest,
        context: u32,
        draft: Option<&ModelArtifact>,
    ) -> Result<GenerationBinding, AppCoreError> {
        if !(4096..=glimmer_native::CONTEXT_TOKENS).contains(&context)
            || model.backend_compatibility_version() != glimmer_native::REVISION
        {
            return Err(AppCoreError::InvalidInferenceLimits);
        }
        if model.is_inkling() && model.is_integrated() {
            let projector = model
                .multimodal_profile()
                .and_then(|profile| profile.projector_artifact_id())
                .and_then(|id| model.companion(id))
                .filter(|companion| companion.required_for_setup())
                .ok_or(AppCoreError::VisionProjectorNotInstalled)?;
            return Ok(GenerationBinding::inkling_native(
                model,
                projector.artifact(),
                self.worker.sha256(),
                context,
            ));
        }
        if model.key().id() != glimmer_native::MODEL_ID {
            return Err(AppCoreError::UnsupportedConversationContent);
        }
        Ok(GenerationBinding::glimmer_native(
            model,
            self.worker.sha256(),
            context,
            draft.map(ModelArtifact::sha256),
        ))
    }
}

pub(super) struct GlimmerResident {
    pub(super) worker: GlimmerWorker,
    pub(super) scope: NativeCacheScope,
    binding: GenerationBinding,
    files: Vec<RegisteredModelFile>,
    draft_enabled: bool,
    cancellation: DownloadCancellation,
}

impl GlimmerResident {
    fn matches(&mut self, pass: GlimmerPass<'_>, files: &[RegisteredModelFile]) -> bool {
        pass.request.cache == Some(&self.scope)
            && self.binding == *pass.binding
            && !self.cancellation.is_cancelled()
            && self.files.len() == files.len()
            && self
                .files
                .iter()
                .zip(files)
                .all(|(old, new)| old.same_revision(new))
            && self.worker.is_running()
    }
}

#[derive(Clone, Copy)]
enum GlimmerOperation {
    Startup,
    Count,
    Generate,
}

#[derive(Clone, Copy)]
pub(crate) struct GlimmerPass<'a> {
    pub request: NativeChatRequest<'a>,
    pub limits: (u32, u32),
    pub binding: &'a GenerationBinding,
}

impl GlimmerPass<'_> {
    fn profile(self) -> DescriptorChatProfile {
        match self.binding.adapter() {
            ModelAdapterKind::InklingNative => DescriptorChatProfile::Inkling,
            _ => DescriptorChatProfile::Glimmer,
        }
    }
}

impl AppCore {
    /// Enables the signed Glimmer worker and its separate catalogue release.
    ///
    /// # Errors
    /// Returns a catalogue validation or duplicate identity error.
    pub fn with_glimmer_worker(
        mut self,
        worker: PinnedQwen4Worker,
        memory_bytes: u64,
    ) -> Result<Self, AppCoreError> {
        self.model_catalogue.add_glimmer_release()?;
        self.glimmer = Some(GlimmerService {
            worker,
            memory_bytes,
            inkling_prefix_reuse: false,
        });
        Ok(self)
    }

    /// Adds the Inkling chat profile to a sealed descriptor worker. The host
    /// enables text prefix reuse only for its verified Staging identity.
    ///
    /// # Errors
    /// Rejects a missing worker or invalid catalogue release.
    pub fn with_inkling_profile(mut self, prefix_reuse: bool) -> Result<Self, AppCoreError> {
        let native = self.glimmer.as_mut().ok_or(Qwen4WorkerError::Unavailable)?;
        self.model_catalogue.add_inkling_release()?;
        native.inkling_prefix_reuse = prefix_reuse;
        Ok(self)
    }

    pub(crate) fn glimmer_binding(
        &self,
        model: &ModelManifest,
        context: u32,
    ) -> Result<GenerationBinding, AppCoreError> {
        let native = self.glimmer.as_ref().ok_or(Qwen4WorkerError::Unavailable)?;
        let draft = self.glimmer_draft(model, native);
        native.binding(model, context, draft)
    }

    fn glimmer_draft<'a>(
        &self,
        model: &'a ModelManifest,
        native: &GlimmerService,
    ) -> Option<&'a ModelArtifact> {
        if model.key().id() != glimmer_native::MODEL_ID
            || native.memory_bytes < glimmer_native::DRAFT_MEMORY_BYTES
        {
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
        previous: Option<&RegisteredModelFile>,
        cancel: &DownloadCancellation,
    ) -> Result<RegisteredModelFile, AppCoreError> {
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
                return Ok(open_registered_file(
                    Path::new(&file.path),
                    file.bytes,
                    &file.modified_nanos,
                    identity,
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
        let path = Path::new(&path);
        if let Some(previous) = previous
            && let Ok(file) = previous.reopen(path)
        {
            return Ok(file);
        }
        let (_, receipt) =
            model_runtime::verify_external_model_descriptor(artifact, path, |_| {}, cancel)?;
        Ok(open_registered_file(
            &receipt.path,
            artifact.installed_bytes(),
            &receipt.modified_nanos,
            receipt
                .file_identity
                .as_deref()
                .ok_or(AppCoreError::InstalledModelInvalid)?,
        )?)
    }

    fn glimmer_files(
        &self,
        model: &ModelManifest,
        draft: Option<&ModelArtifact>,
        prior: Option<&GlimmerResident>,
        cancel: &DownloadCancellation,
    ) -> Result<Vec<RegisteredModelFile>, AppCoreError> {
        let vision = model
            .multimodal_profile()
            .and_then(|profile| profile.projector_artifact_id())
            .and_then(|id| model.companion(id))
            .ok_or(AppCoreError::VisionProjectorNotInstalled)?;
        [model.artifact(), vision.artifact()]
            .into_iter()
            .chain(draft)
            .enumerate()
            .map(|(index, artifact)| {
                let previous = prior.and_then(|resident| resident.files.get(index));
                self.open_glimmer_artifact(model, artifact, previous, cancel)
            })
            .collect()
    }

    fn start_glimmer_worker(
        &self,
        native: &GlimmerService,
        files: &[RegisteredModelFile],
        pass: GlimmerPass<'_>,
        cancel: &DownloadCancellation,
    ) -> Result<(GlimmerWorker, bool), AppCoreError> {
        self.model_runtime.unload_model()?;
        self.ollama_shutdown.stop_for_model_change()?;
        let draft = files.len() == 3;
        let context = pass.limits.0;
        let profile = pass.profile();
        let started = match GlimmerWorker::start(&native.worker, files, context, cancel, profile) {
            Err(Qwen4WorkerError::WorkerFailed | Qwen4WorkerError::InvalidResponse)
                if draft && !cancel.is_cancelled() =>
            {
                // The failed child has already been reaped. Both paths share
                // the exact target vocabulary, template and projector.
                GlimmerWorker::start(&native.worker, &files[..2], context, cancel, profile)
                    .map(|worker| (worker, false))
            }
            result => result.map(|worker| (worker, draft)),
        };
        Ok(started.inspect_err(|error| {
            if *error == Qwen4WorkerError::UnconfirmedRetirement {
                self.qwen4.mark_unconfirmed_retirement();
            }
        })?)
    }

    fn acquire_glimmer_worker(
        &self,
        pass: GlimmerPass<'_>,
        cancel: &DownloadCancellation,
    ) -> Result<(GlimmerWorker, bool, Vec<RegisteredModelFile>), AppCoreError> {
        let mut prior = self
            .qwen4
            .resident
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?
            .take();
        let context = pass.limits.0;
        let prepared = (|| {
            let native = self.glimmer.as_ref().ok_or(Qwen4WorkerError::Unavailable)?;
            native.worker.verify()?;
            let model = self.model_for_binding(pass.binding)?;
            let draft = self.glimmer_draft(model, native);
            if &native.binding(model, context, draft)? != pass.binding {
                return Err(AppCoreError::InstalledModelInvalid);
            }
            let verified = match prior.as_ref() {
                Some(NativeResident::Glimmer(resident)) if resident.binding == *pass.binding => {
                    Some(resident)
                }
                _ => None,
            };
            let files = self.glimmer_files(model, draft, verified, cancel)?;
            if cancel.is_cancelled() {
                return Err(Qwen4WorkerError::Cancelled.into());
            }
            Ok((native, files))
        })();
        let (native, files) = match prepared {
            Ok(value) => value,
            Err(error) => {
                if let Some(resident) = prior {
                    self.qwen4.retire_native(resident)?;
                }
                return Err(if cancel.is_cancelled() {
                    Qwen4WorkerError::Cancelled.into()
                } else {
                    error
                });
            }
        };
        let reuse = match prior.as_mut() {
            Some(NativeResident::Glimmer(resident)) => resident.matches(pass, &files),
            _ => false,
        };
        if reuse && let Some(NativeResident::Glimmer(resident)) = prior.take() {
            return Ok((resident.worker, resident.draft_enabled, files));
        }
        if let Some(resident) = prior {
            self.qwen4.retire_native(resident)?;
        }
        let (worker, draft_enabled) = self.start_glimmer_worker(native, &files, pass, cancel)?;
        Ok((worker, draft_enabled, files))
    }

    fn run_glimmer<T>(
        &self,
        pass: GlimmerPass<'_>,
        operation: GlimmerOperation,
        cancellation: Option<&AtomicBool>,
        run: impl FnOnce(&mut GlimmerWorker, &DownloadCancellation) -> Result<T, Qwen4WorkerError>,
    ) -> Result<(T, bool), AppCoreError> {
        let request = pass.request;
        let local_activity = if let Some(activity) = request.activity {
            self.foreground_activity.validate_chat(activity)?;
            None
        } else {
            Some(self.foreground_activity.begin_chat()?)
        };
        let cancel = request.activity.or(local_activity.as_ref()).map_or_else(
            DownloadCancellation::new,
            ChatActivityLease::worker_cancellation,
        );
        let cancelled = || {
            cancel.is_cancelled()
                || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire))
                || self.shutdown_started.load(Ordering::Acquire)
        };
        let _residency = self.qwen4.native_admission()?;
        let _active = self.qwen4.activate(
            request,
            &cancel,
            cancellation,
            &self.shutdown_started,
            |scope| {
                self.with_storage(|storage| {
                    storage.conversation_in_project(&scope.conversation, &scope.project)
                })
            },
        )?;

        let (mut worker, draft_enabled, files) = self.acquire_glimmer_worker(pass, &cancel)?;
        let result = run(&mut worker, &cancel);
        let keep = result.is_ok()
            || matches!(
                (operation, &result),
                (
                    GlimmerOperation::Count,
                    Err(Qwen4WorkerError::InvalidAdmission)
                )
            );
        if let Some(scope) = request.cache
            && keep
            && worker.is_running()
        {
            // Deletion cancels the active pass before taking this lock to evict idle state.
            let Ok(mut idle) = self.qwen4.resident.lock() else {
                self.qwen4.retire_glimmer(&mut worker)?;
                return Err(Qwen4WorkerError::WorkerFailed.into());
            };
            if !cancelled() {
                *idle = Some(NativeResident::Glimmer(GlimmerResident {
                    worker,
                    scope: scope.clone(),
                    binding: pass.binding.clone(),
                    files,
                    draft_enabled,
                    cancellation: cancel.clone(),
                }));
                return result
                    .map(|value| (value, draft_enabled))
                    .map_err(Into::into);
            }
        }
        self.qwen4.retire_glimmer(&mut worker)?;
        if cancelled() {
            return Err(Qwen4WorkerError::Cancelled.into());
        }
        Ok((result?, draft_enabled))
    }

    pub(super) fn check_glimmer_startup(
        &self,
        model: &ModelManifest,
        activity: &crate::ChatActivityLease,
    ) -> Result<(), AppCoreError> {
        let context = model.defaults().context_tokens();
        let binding = self.glimmer_binding(model, context)?;
        self.run_glimmer(
            GlimmerPass {
                request: NativeChatRequest::isolated("glimmer-startup", Some(activity)),
                limits: (context, 1),
                binding: &binding,
            },
            GlimmerOperation::Startup,
            None,
            |_, _| Ok(()),
        )?;
        Ok(())
    }

    pub(crate) fn glimmer_count(
        &self,
        pass: GlimmerPass<'_>,
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        cancellation: Option<&AtomicBool>,
    ) -> Result<u64, AppCoreError> {
        let (context, output) = pass.limits;
        let chat = GlimmerChat::new(pass.profile(), prompt, images, output)?;
        let result = self.run_glimmer(
            pass,
            GlimmerOperation::Count,
            cancellation,
            |worker, cancel| worker.count(&chat, cancel),
        );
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
        pass: GlimmerPass<'_>,
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        mut emit: impl FnMut(GenerationEvent),
    ) -> Result<(), AppCoreError> {
        let profile = pass.profile();
        let chat = GlimmerChat::new(profile, prompt, images, pass.limits.1)?;
        let result = self.run_glimmer(pass, GlimmerOperation::Generate, None, |worker, cancel| {
            let reuse = pass.request.cache.is_some()
                && (profile == DescriptorChatProfile::Glimmer
                    || (images.is_empty()
                        && self
                            .glimmer
                            .as_ref()
                            .is_some_and(|native| native.inkling_prefix_reuse)));
            worker.generate(&chat, reuse, cancel, &mut emit, |identifier| {
                #[cfg(debug_assertions)]
                self.record_development_tool_trace(&serde_json::json!({
                    "event": "execution_inkling_tool_unavailable",
                    "requestId": pass.request.id,
                    "attemptedTool": identifier,
                    "availableTools": prompt.tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
                }));
                #[cfg(not(debug_assertions))]
                let _ = identifier;
            })
        });
        if matches!(
            result,
            Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::Cancelled))
        ) {
            emit(GenerationEvent::Cancelled);
        }
        let (usage, enabled) = result?;
        if profile == DescriptorChatProfile::Glimmer {
            let _ = self.record_diagnostic(audit_log::DiagnosticEvent::GlimmerDraftCompleted {
                enabled,
                proposed: usage.proposed,
                accepted: usage.accepted,
            });
        }
        Ok(())
    }
}
