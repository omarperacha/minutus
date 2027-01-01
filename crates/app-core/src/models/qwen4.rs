//! Shared native inference admission and the pinned Qwen4 backend.

use std::{
    sync::{
        Mutex, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use model_runtime::{
    DownloadCancellation, GenerationBinding, ModelKey, ModelManifest,
    qwen4::{
        PinnedQwen4Worker, QWEN4_CONTEXT_TOKENS, QWEN4_LLAMA_CPP_REVISION,
        QWEN4_STRICT_SPLIT_SHA256, Qwen4Admission, Qwen4Chat, Qwen4Finish, Qwen4Worker,
        Qwen4WorkerError, Qwen4WorkerEvent, Qwen4WorkerMode, supports_context, validate_admission,
    },
};

use crate::{AppCore, AppCoreError, ChatActivityLease};

mod resident;
use super::glimmer::GlimmerResident;
pub(crate) use resident::NativeCacheScope;
use resident::{Resident, WorkerInput};

pub(super) enum NativeResident {
    Qwen4(Resident),
    Glimmer(GlimmerResident),
}

impl NativeResident {
    fn scope(&self) -> &NativeCacheScope {
        match self {
            Self::Qwen4(resident) => &resident.scope,
            Self::Glimmer(resident) => &resident.scope,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeChatRequest<'a> {
    pub id: &'a str,
    pub activity: Option<&'a ChatActivityLease>,
    pub cache: Option<&'a NativeCacheScope>,
}

impl<'a> NativeChatRequest<'a> {
    pub(crate) const fn isolated(id: &'a str, activity: Option<&'a ChatActivityLease>) -> Self {
        Self {
            id,
            activity,
            cache: None,
        }
    }
}

struct ActiveRequest {
    id: String,
    cancel: DownloadCancellation,
    conversation: Option<crate::ConversationId>,
}

#[derive(Default)]
pub(crate) struct Qwen4Service {
    executable: Option<PinnedQwen4Worker>,
    residency: RwLock<()>,
    active: Mutex<Option<ActiveRequest>>,
    pub(super) resident: Mutex<Option<NativeResident>>,
    unconfirmed: AtomicBool,
    #[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
    withhold_retirement: AtomicBool,
}

impl Qwen4Service {
    pub(crate) fn legacy_admission(&self) -> Result<RwLockReadGuard<'_, ()>, AppCoreError> {
        let guard = self
            .residency
            .try_read()
            .map_err(|_| AppCoreError::ForegroundActivityBusy)?;
        self.require_confirmed_retirement()?;
        self.retire_resident()?;
        Ok(guard)
    }

    pub(super) fn native_admission(
        &self,
    ) -> Result<std::sync::RwLockWriteGuard<'_, ()>, AppCoreError> {
        let guard = self
            .residency
            .try_write()
            .map_err(|_| AppCoreError::ForegroundActivityBusy)?;
        self.require_confirmed_retirement()?;
        Ok(guard)
    }

    pub(crate) fn mark_unconfirmed_retirement(&self) {
        self.unconfirmed.store(true, Ordering::Release);
    }

    fn require_confirmed_retirement(&self) -> Result<(), Qwen4WorkerError> {
        if self.unconfirmed.load(Ordering::Acquire) {
            return Err(Qwen4WorkerError::UnconfirmedRetirement);
        }
        Ok(())
    }

    fn retire(&self, worker: &mut Qwen4Worker) -> Result<(), Qwen4WorkerError> {
        worker
            .retire()
            .inspect_err(|_| self.mark_unconfirmed_retirement())?;
        #[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
        if self.withhold_retirement.swap(false, Ordering::AcqRel) {
            self.mark_unconfirmed_retirement();
            return Err(Qwen4WorkerError::UnconfirmedRetirement);
        }
        Ok(())
    }

    pub(super) fn retire_glimmer(
        &self,
        worker: &mut model_runtime::glimmer_native::GlimmerWorker,
    ) -> Result<(), Qwen4WorkerError> {
        worker
            .retire()
            .inspect_err(|_| self.mark_unconfirmed_retirement())
    }

    pub(super) fn retire_native(&self, resident: NativeResident) -> Result<(), Qwen4WorkerError> {
        match resident {
            NativeResident::Qwen4(mut resident) => self.retire(&mut resident.worker),
            NativeResident::Glimmer(mut resident) => self.retire_glimmer(&mut resident.worker),
        }
    }

    pub(super) fn retire_resident(&self) -> Result<(), Qwen4WorkerError> {
        self.retire_resident_if(|_| true)?;
        self.require_confirmed_retirement()
    }

    fn retire_resident_if(
        &self,
        matches: impl FnOnce(&NativeResident) -> bool,
    ) -> Result<(), Qwen4WorkerError> {
        // Keep this lock held until exit is confirmed. Concurrent legacy
        // readers must not load another cohort during native retirement.
        let mut resident = self
            .resident
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?;
        if resident.as_ref().is_some_and(matches)
            && let Some(idle) = resident.take()
        {
            self.retire_native(idle)?;
        }
        Ok(())
    }

    pub(super) fn activate(
        &self,
        request: NativeChatRequest<'_>,
        cancel: &DownloadCancellation,
        cancellation: Option<&AtomicBool>,
        shutdown: &AtomicBool,
        scope_exists: impl FnOnce(&NativeCacheScope) -> Result<bool, AppCoreError>,
    ) -> Result<ActiveLease<'_>, AppCoreError> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?;
        if shutdown.load(Ordering::Acquire)
            || cancel.is_cancelled()
            || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(Qwen4WorkerError::Cancelled.into());
        }
        // Serialize the scope check and activation with the deletion commit.
        if let Some(scope) = request.cache
            && !scope_exists(scope)?
        {
            return Err(AppCoreError::ConversationNotFound);
        }
        *active = Some(ActiveRequest {
            id: request.id.into(),
            cancel: cancel.clone(),
            conversation: request.cache.map(|scope| scope.conversation.clone()),
        });
        Ok(ActiveLease(&self.active))
    }

    pub(crate) fn cancel_on_conversation_deletion<T>(
        &self,
        id: &crate::ConversationId,
        delete: impl FnOnce() -> Result<(bool, T), AppCoreError>,
    ) -> Result<(bool, T), AppCoreError> {
        let active = self
            .active
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?;
        let (deleted, result) = delete()?;
        if deleted
            && let Some(active) = active
                .as_ref()
                .filter(|active| active.conversation.as_ref() == Some(id))
        {
            active.cancel.cancel();
        }
        Ok((deleted, result))
    }

    pub(crate) fn retire_deleted_conversation(
        &self,
        id: &crate::ConversationId,
    ) -> Result<(), AppCoreError> {
        self.retire_resident_if(|resident| resident.scope().conversation == *id)?;
        Ok(())
    }

    pub(crate) fn cancel(&self, generation_id: Option<&str>) -> Result<bool, AppCoreError> {
        let active = self
            .active
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?;
        let Some(request) = active.as_ref() else {
            return Ok(false);
        };
        if generation_id.is_some_and(|id| request.id != id) {
            return Ok(false);
        }
        request.cancel.cancel();
        Ok(true)
    }

    pub(crate) fn confirm_shutdown(&self) -> Result<(), AppCoreError> {
        let deadline = Instant::now() + Duration::from_millis(3200);
        loop {
            if let Ok(_guard) = self.residency.try_read() {
                return self.retire_resident().map_err(Into::into);
            }
            if Instant::now() >= deadline {
                return Err(Qwen4WorkerError::UnconfirmedRetirement.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub(super) struct ActiveLease<'a>(&'a Mutex<Option<ActiveRequest>>);
impl Drop for ActiveLease<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

impl AppCore {
    /// Withholds the next native Qwen4 retirement receipt in the signed fixture.
    #[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
    pub fn withhold_qwen4_retirement_for_steering_probe(&self) {
        self.qwen4
            .withhold_retirement
            .store(true, Ordering::Release);
    }

    /// Installs the desktop-owned native executable configuration before sharing the app.
    #[must_use]
    pub fn with_qwen4_worker(mut self, executable: PinnedQwen4Worker) -> Self {
        self.qwen4.executable = Some(executable);
        self
    }

    pub(crate) fn qwen4_chat_supported(&self, model: &ModelManifest) -> bool {
        self.qwen4.executable.is_some()
            && self.ollama_shutdown.owns_runtime_store()
            && model.key().id() == "qwen/qwen4-35b-a3b"
            && model.backend_compatibility_version() == QWEN4_LLAMA_CPP_REVISION
            && model
                .multipart()
                .is_some_and(|bundle| bundle.runtime_patch_sha256() == QWEN4_STRICT_SPLIT_SHA256)
    }

    pub(super) fn check_qwen4_startup(
        &self,
        key: &ModelKey,
        request_id: &str,
        activity: &ChatActivityLease,
    ) -> Result<(), AppCoreError> {
        self.with_active_qwen4_worker(
            key,
            NativeChatRequest::isolated(request_id, Some(activity)),
            (None, None),
            Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
            |_, _| Ok(()),
        )
    }

    pub(crate) fn qwen4_binding(
        &self,
        model: &ModelManifest,
        context: u32,
    ) -> Result<GenerationBinding, AppCoreError> {
        if !supports_context(context) || context > model.capabilities().context_limit_tokens() {
            return Err(Qwen4WorkerError::InvalidAdmission.into());
        }
        let executable = self
            .qwen4
            .executable
            .as_ref()
            .filter(|_| self.qwen4_chat_supported(model))
            .ok_or(Qwen4WorkerError::Unavailable)?;
        GenerationBinding::qwen4_native(model, executable.sha256(), context)
            .ok_or_else(|| Qwen4WorkerError::Unavailable.into())
    }

    pub(crate) fn count_qwen4_chat(
        &self,
        key: &ModelKey,
        request: NativeChatRequest<'_>,
        chat: &Qwen4Chat<'_>,
        limits: (u32, u32),
        cancellation: (Option<&AtomicBool>, Option<&DownloadCancellation>),
    ) -> Result<Qwen4Admission, AppCoreError> {
        let (context, output) = limits;
        self.with_active_qwen4_worker(
            key,
            request,
            cancellation,
            Qwen4WorkerMode::Inference(context),
            |worker, cancel| worker.count_chat(chat, output, cancel),
        )
    }

    /// Runs exact, already-admitted Qwen4 token IDs through an isolated native worker.
    ///
    /// This host entry point deliberately exposes raw pieces for the Qwen4 adapter.
    /// The callback must return promptly, including while a shutdown is pending.
    /// # Errors
    /// Rejects unavailable registrations, conflicting residency, cancelled requests
    /// and native protocol or worker failures, without choosing a fallback.
    pub fn generate_admitted_qwen4(
        &self,
        key: &ModelKey,
        generation_id: &str,
        tokens: &[u32],
        output_tokens: u32,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, AppCoreError> {
        validate_admission(tokens.len(), output_tokens)?;
        self.with_active_qwen4_worker(
            key,
            NativeChatRequest::isolated(generation_id, None),
            (None, None),
            Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
            |worker, cancel| worker.generate(tokens, output_tokens, cancel, emit),
        )
    }

    /// Runs a structured Qwen4 request with exact prompt admission and prefill on the same worker.
    ///
    /// # Errors
    /// Rejects unaccepted admissions, unavailable registrations, cancellation and worker failure.
    pub fn generate_qwen4_chat(
        &self,
        key: &ModelKey,
        generation_id: &str,
        chat: &Qwen4Chat<'_>,
        output_tokens: u32,
        admit: impl FnOnce(Qwen4Admission) -> bool,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, AppCoreError> {
        self.generate_qwen4_chat_for_activity(
            key,
            NativeChatRequest::isolated(generation_id, None),
            chat,
            ((QWEN4_CONTEXT_TOKENS, output_tokens), None),
            admit,
            emit,
        )
    }

    pub(crate) fn generate_qwen4_chat_for_activity(
        &self,
        key: &ModelKey,
        request: NativeChatRequest<'_>,
        chat: &Qwen4Chat<'_>,
        ((context, output_tokens), pass_cancellation): ((u32, u32), Option<&DownloadCancellation>),
        admit: impl FnOnce(Qwen4Admission) -> bool,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, AppCoreError> {
        self.with_active_qwen4_worker(
            key,
            request,
            (None, pass_cancellation),
            Qwen4WorkerMode::Inference(context),
            |worker, cancel| worker.generate_chat(chat, output_tokens, cancel, admit, emit),
        )
    }

    pub(crate) fn count_qwen4_output(
        &self,
        key: &ModelKey,
        request: (&str, &ChatActivityLease),
        text: &str,
    ) -> Result<u32, AppCoreError> {
        self.with_active_qwen4_worker(
            key,
            NativeChatRequest::isolated(request.0, Some(request.1)),
            (None, None),
            Qwen4WorkerMode::OutputTokenizer,
            |worker, cancel| worker.count_output(text, cancel),
        )
    }

    fn with_active_qwen4_worker<T>(
        &self,
        key: &ModelKey,
        request: NativeChatRequest<'_>,
        (cancellation, pass_cancellation): (Option<&AtomicBool>, Option<&DownloadCancellation>),
        mode: Qwen4WorkerMode,
        run: impl FnOnce(&mut Qwen4Worker, &DownloadCancellation) -> Result<T, Qwen4WorkerError>,
    ) -> Result<T, AppCoreError> {
        let NativeChatRequest {
            id: generation_id,
            activity,
            cache,
        } = request;
        let _local_activity = if let Some(activity) = activity {
            self.foreground_activity.validate_chat(activity)?;
            None
        } else {
            Some(self.foreground_activity.begin_chat()?)
        };
        let cancel = pass_cancellation.cloned().unwrap_or_else(|| {
            activity.map_or_else(
                DownloadCancellation::new,
                ChatActivityLease::worker_cancellation,
            )
        });
        if cancel.is_cancelled() || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(Qwen4WorkerError::Cancelled.into());
        }
        let _residency = self.qwen4.native_admission()?;
        if generation_id.is_empty() || generation_id.len() > 128 {
            return Err(Qwen4WorkerError::InvalidAdmission.into());
        }
        if !self.ollama_shutdown.owns_runtime_store() {
            return Err(Qwen4WorkerError::Unavailable.into());
        }
        let executable = self
            .qwen4
            .executable
            .as_ref()
            .ok_or(Qwen4WorkerError::Unavailable)?;
        let model = self
            .model_catalogue
            .model(key)
            .ok_or(AppCoreError::CatalogueModelNotFound)?;
        if model.key().id() != "qwen/qwen4-35b-a3b"
            || model.backend_compatibility_version() != QWEN4_LLAMA_CPP_REVISION
            || model
                .multipart()
                .is_none_or(|bundle| bundle.runtime_patch_sha256() != QWEN4_STRICT_SPLIT_SHA256)
        {
            return Err(Qwen4WorkerError::Unavailable.into());
        }
        if let Err(error) = executable.verify() {
            self.qwen4.retire_resident()?;
            return Err(error.into());
        }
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
        let files = match self.open_multipart_worker_files(model, &cancel) {
            Err(AppCoreError::ExternalModel(model_runtime::ExternalModelError::Cancelled)) => {
                self.qwen4.retire_resident()?;
                return Err(Qwen4WorkerError::Cancelled.into());
            }
            Err(error) => {
                self.qwen4.retire_resident()?;
                return Err(error);
            }
            Ok(files) => files,
        };
        let result = self.run_qwen4_worker(
            WorkerInput {
                executable,
                key,
                cache: cache.filter(|_| pass_cancellation.is_none()),
                mode,
                files,
            },
            &cancel,
            cancellation,
            run,
        );
        if matches!(
            result,
            Err(AppCoreError::Qwen4Worker(
                Qwen4WorkerError::UnconfirmedRetirement
            ))
        ) {
            self.qwen4.unconfirmed.store(true, Ordering::Release);
        }
        result
    }
}

fn complete_worker_request<T>(
    result: Result<T, Qwen4WorkerError>,
    cancel: &DownloadCancellation,
    cancellation: Option<&AtomicBool>,
) -> Result<T, Qwen4WorkerError> {
    let value = result?;
    if cancel.is_cancelled() || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(Qwen4WorkerError::Cancelled);
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
