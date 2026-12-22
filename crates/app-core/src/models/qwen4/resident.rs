use model_runtime::{
    DownloadCancellation, ModelKey,
    qwen4::{
        PinnedQwen4Worker, Qwen4Worker, Qwen4WorkerError, Qwen4WorkerMode, RegisteredModelFile,
    },
};

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{AppCore, AppCoreError, ConversationId, ProjectId};

use super::{NativeResident, complete_worker_request};

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct NativeCacheScope {
    pub conversation: ConversationId,
    pub project: ProjectId,
}

impl NativeCacheScope {
    pub(crate) fn for_conversation(conversation: &crate::Conversation) -> Self {
        Self {
            conversation: conversation.id.clone(),
            project: conversation.project_id.clone(),
        }
    }
}

pub(in crate::models) struct Resident {
    pub worker: Qwen4Worker,
    pub scope: NativeCacheScope,
    pub key: ModelKey,
    pub worker_sha256: String,
    pub context: u32,
    pub files: [RegisteredModelFile; 4],
    pub cancellation: DownloadCancellation,
}

impl Resident {
    pub(super) fn matches(
        &mut self,
        scope: &NativeCacheScope,
        key: &ModelKey,
        worker_sha256: &str,
        context: u32,
        files: &[RegisteredModelFile; 4],
    ) -> bool {
        self.scope == *scope
            && self.key == *key
            && self.worker_sha256 == worker_sha256
            && self.context == context
            && !self.cancellation.is_cancelled()
            && self
                .files
                .iter()
                .zip(files)
                .all(|(old, new)| old.same_revision(new))
            && self.worker.is_running()
    }
}

pub(super) struct WorkerInput<'a> {
    pub executable: &'a PinnedQwen4Worker,
    pub key: &'a ModelKey,
    pub cache: Option<&'a NativeCacheScope>,
    pub mode: Qwen4WorkerMode,
    pub files: [RegisteredModelFile; 4],
}

impl AppCore {
    // The caller holds the exclusive provider admission for this entire pass.
    pub(super) fn run_qwen4_worker<T>(
        &self,
        WorkerInput {
            executable,
            key,
            cache,
            mode,
            files,
        }: WorkerInput<'_>,
        cancel: &DownloadCancellation,
        cancellation: Option<&AtomicBool>,
        run: impl FnOnce(&mut Qwen4Worker, &DownloadCancellation) -> Result<T, Qwen4WorkerError>,
    ) -> Result<T, AppCoreError> {
        let cache = match (cache, mode) {
            (Some(scope), Qwen4WorkerMode::Inference(context)) => Some((scope, context)),
            _ => None,
        };
        let mut prior = self
            .qwen4
            .resident
            .lock()
            .map_err(|_| Qwen4WorkerError::WorkerFailed)?
            .take();
        self.qwen4.require_confirmed_retirement()?;
        let reuse = match (cache, prior.as_mut()) {
            (Some((scope, context)), Some(NativeResident::Qwen4(prior))) => {
                prior.matches(scope, key, executable.sha256(), context, &files)
            }
            _ => false,
        };
        let mut worker = match (reuse, prior) {
            (true, Some(NativeResident::Qwen4(prior))) => prior.worker,
            (_, prior) => {
                if let Some(prior) = prior {
                    self.qwen4.retire_native(prior)?;
                }
                self.model_runtime.unload_model()?;
                self.ollama_shutdown.stop_for_model_change()?;
                let mode = cache.map_or(mode, |(_, context)| {
                    Qwen4WorkerMode::CachedInference(context)
                });
                executable.start(&files, cancel, mode)?
            }
        };
        let result = complete_worker_request(run(&mut worker, cancel), cancel, cancellation);
        // A count-only budget rejection completes its frame exchange without
        // modifying the cached sequence. Generation errors retire the worker.
        if let Some((scope, context)) = cache
            && (result.is_ok() || matches!(result, Err(Qwen4WorkerError::InvalidAdmission)))
            && worker.is_running()
        {
            // Deletion marks the pass cancelled before taking this same lock
            // to evict idle state. Keep the check and publication together.
            let Ok(mut idle) = self.qwen4.resident.lock() else {
                self.qwen4.retire(&mut worker)?;
                return Err(Qwen4WorkerError::WorkerFailed.into());
            };
            if !cancel.is_cancelled()
                && !cancellation.is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                *idle = Some(NativeResident::Qwen4(Resident {
                    worker,
                    scope: scope.clone(),
                    key: key.clone(),
                    worker_sha256: executable.sha256().into(),
                    context,
                    files,
                    cancellation: cancel.clone(),
                }));
                let result = complete_worker_request(result, cancel, cancellation);
                if matches!(result, Err(Qwen4WorkerError::Cancelled))
                    && let Some(cached) = idle.take()
                {
                    self.qwen4.retire_native(cached)?;
                }
                return result.map_err(Into::into);
            }
        }
        self.qwen4.retire(&mut worker)?;
        complete_worker_request(result, cancel, cancellation).map_err(Into::into)
    }
}
