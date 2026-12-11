//! App-wide residency admission for the pinned native Qwen4 cohort.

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

struct ActiveRequest {
    id: String,
    cancel: DownloadCancellation,
}

#[derive(Default)]
pub(crate) struct Qwen4Service {
    executable: Option<PinnedQwen4Worker>,
    residency: RwLock<()>,
    active: Mutex<Option<ActiveRequest>>,
    unconfirmed: AtomicBool,
}

impl Qwen4Service {
    pub(crate) fn legacy_admission(&self) -> Result<RwLockReadGuard<'_, ()>, AppCoreError> {
        let guard = self
            .residency
            .try_read()
            .map_err(|_| AppCoreError::ForegroundActivityBusy)?;
        self.require_confirmed_retirement()?;
        Ok(guard)
    }

    fn require_confirmed_retirement(&self) -> Result<(), Qwen4WorkerError> {
        if self.unconfirmed.load(Ordering::Acquire) {
            return Err(Qwen4WorkerError::UnconfirmedRetirement);
        }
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
                return self.require_confirmed_retirement().map_err(Into::into);
            }
            if Instant::now() >= deadline {
                return Err(Qwen4WorkerError::UnconfirmedRetirement.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

struct ActiveLease<'a>(&'a Mutex<Option<ActiveRequest>>);
impl Drop for ActiveLease<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

impl AppCore {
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
            (request_id, Some(activity)),
            None,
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
        generation_id: &str,
        chat: &Qwen4Chat<'_>,
        limits: (u32, u32),
        activity: Option<&ChatActivityLease>,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Qwen4Admission, AppCoreError> {
        let (context, output) = limits;
        self.with_active_qwen4_worker(
            key,
            (generation_id, activity),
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
            (generation_id, None),
            None,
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
            (generation_id, None),
            chat,
            (QWEN4_CONTEXT_TOKENS, output_tokens),
            admit,
            emit,
        )
    }

    pub(crate) fn generate_qwen4_chat_for_activity(
        &self,
        key: &ModelKey,
        request: (&str, Option<&ChatActivityLease>),
        chat: &Qwen4Chat<'_>,
        limits: (u32, u32),
        admit: impl FnOnce(Qwen4Admission) -> bool,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, AppCoreError> {
        let (context, output_tokens) = limits;
        self.with_active_qwen4_worker(
            key,
            request,
            None,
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
            (request.0, Some(request.1)),
            None,
            Qwen4WorkerMode::OutputTokenizer,
            |worker, cancel| worker.count_output(text, cancel),
        )
    }

    fn with_active_qwen4_worker<T>(
        &self,
        key: &ModelKey,
        request: (&str, Option<&ChatActivityLease>),
        cancellation: Option<&AtomicBool>,
        mode: Qwen4WorkerMode,
        run: impl FnOnce(&mut Qwen4Worker, &DownloadCancellation) -> Result<T, Qwen4WorkerError>,
    ) -> Result<T, AppCoreError> {
        let (generation_id, activity) = request;
        let _local_activity = if let Some(activity) = activity {
            self.foreground_activity.validate_chat(activity)?;
            None
        } else {
            Some(self.foreground_activity.begin_chat()?)
        };
        let cancel = activity.map_or_else(
            DownloadCancellation::new,
            ChatActivityLease::worker_cancellation,
        );
        if cancel.is_cancelled() || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(Qwen4WorkerError::Cancelled.into());
        }
        let _residency = self
            .qwen4
            .residency
            .try_write()
            .map_err(|_| AppCoreError::ForegroundActivityBusy)?;
        self.qwen4.require_confirmed_retirement()?;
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
        executable.verify()?;
        {
            let mut active = self
                .qwen4
                .active
                .lock()
                .map_err(|_| Qwen4WorkerError::WorkerFailed)?;
            if self.shutdown_started.load(Ordering::Acquire)
                || cancel.is_cancelled()
                || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(Qwen4WorkerError::Cancelled.into());
            }
            *active = Some(ActiveRequest {
                id: generation_id.into(),
                cancel: cancel.clone(),
            });
        }
        let _active = ActiveLease(&self.qwen4.active);
        let files = match self.open_multipart_worker_files(model, &cancel) {
            Err(AppCoreError::ExternalModel(model_runtime::ExternalModelError::Cancelled)) => {
                return Err(Qwen4WorkerError::Cancelled.into());
            }
            result => result?,
        };
        self.model_runtime.unload_model()?;
        self.ollama_shutdown.stop_for_model_change()?;
        let result = executable
            .start(&files, &cancel, mode)
            .and_then(|mut worker| {
                let result = run(&mut worker, &cancel);
                worker.retire()?;
                complete_retired_request(result, &cancel, cancellation)
            });
        if matches!(result, Err(Qwen4WorkerError::UnconfirmedRetirement)) {
            self.qwen4.unconfirmed.store(true, Ordering::Release);
        }
        result.map_err(Into::into)
    }
}

fn complete_retired_request<T>(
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
