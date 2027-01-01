//! Exact conversation admission for the native Qwen4 provider.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use model_runtime::qwen4::{
    Qwen4Admission, Qwen4Chat, Qwen4Effort, Qwen4StreamDecoder, Qwen4WorkerError, Qwen4WorkerEvent,
};

use super::{
    AppCore, AppCoreError, AssetId, AtomicBool, ChatActivityLease, ContextAdmissionError,
    DownloadCancellation, GenerationBinding, GenerationEvent, InferenceError, ModelSelection,
    PromptPreparationTiming, PromptRenderRequest,
};
use crate::models::{NativeCacheScope, NativeChatRequest};

/// The structured prompt and its host-verified native admission.
pub struct Qwen4Prompt {
    request: PromptRenderRequest,
    admitted: OnceLock<Admission>,
    activity: Option<Arc<ChatActivityLease>>,
    cache: Option<NativeCacheScope>,
    effort: Qwen4Effort,
    pass: Option<Arc<Qwen4PassCancellation>>,
}

impl Qwen4Prompt {
    pub(crate) fn new(
        request: PromptRenderRequest,
        activity: Option<&Arc<ChatActivityLease>>,
    ) -> Self {
        Self {
            effort: Qwen4Effort::for_strength(request.reasoning_strength),
            request,
            admitted: OnceLock::new(),
            activity: activity.cloned(),
            cache: None,
            pass: None,
        }
    }

    pub(crate) fn for_conversation(mut self, conversation: &crate::Conversation) -> Self {
        self.cache = Some(NativeCacheScope::for_conversation(conversation));
        self
    }

    pub(super) fn with_steering_pass(mut self, pass: Qwen4PassCancellation) -> Self {
        self.pass = Some(Arc::new(pass));
        self
    }

    pub(crate) fn for_answer_only_recovery(mut self) -> Self {
        self.effort = Qwen4Effort::Off;
        self
    }
}

/// Native worker phases available to the steering fixture.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Qwen4SteeringPhase {
    /// Exact host count returned before binding the pass.
    CountReturned,
    /// The native decoder buffered tool JSON before observing the tool close marker.
    PartialToolCall,
    /// The worker completed a native batch with more prompt positions pending.
    PrefillProgress {
        /// Positions already evaluated.
        positions: u32,
        /// Total exact admitted positions.
        total: u32,
    },
}

/// One cold Qwen4 pass, shared across exact count and native generation.
#[derive(Clone)]
pub(super) struct Qwen4PassCancellation {
    id: String,
    scope: crate::SteeringScope,
    revision: u32,
    cancel: DownloadCancellation,
    observe: Arc<dyn Fn(Qwen4SteeringPhase) + Send + Sync>,
}

impl Qwen4PassCancellation {
    #[cfg(any(
        test,
        all(debug_assertions, target_os = "macos", target_arch = "aarch64")
    ))]
    pub(super) fn new(
        (scope, revision, id): (&crate::SteeringScope, u32, &str),
        activity: &ChatActivityLease,
        cancelled: &Arc<AtomicBool>,
        observe: Arc<dyn Fn(Qwen4SteeringPhase) + Send + Sync>,
    ) -> Self {
        Self {
            id: id.to_owned(),
            scope: scope.clone(),
            revision,
            cancel: DownloadCancellation::for_request_and_local(
                Arc::clone(activity.cancellation_flag()),
                Arc::clone(cancelled),
            ),
            observe,
        }
    }

    fn check_current(&self, core: &AppCore) -> Result<(), AppCoreError> {
        if core.with_storage(|store| {
            store.steering_pass_is_current(&self.scope, self.revision, &self.id)
        })? {
            Ok(())
        } else {
            Err(InferenceError::Cancelled.into())
        }
    }

    pub(super) fn for_pass(&self, id: &str) -> Result<&DownloadCancellation, AppCoreError> {
        if self.id != id {
            return Err(InferenceError::ProfileBindingMismatch.into());
        }
        if self.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled.into());
        }
        Ok(&self.cancel)
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Admission {
    input: [u8; 32],
    binding: String,
    output: u32,
    occupied: Qwen4Admission,
}

impl AppCore {
    pub(super) fn qwen4_model_for_binding(
        &self,
        binding: &GenerationBinding,
        context: u32,
    ) -> Result<&model_runtime::ModelManifest, AppCoreError> {
        if !model_runtime::qwen4::supports_context(context) {
            return Err(InferenceError::ProfileBindingMismatch.into());
        }
        let model = self.validated_chat_selection(&ModelSelection {
            model_id: binding.model_id().into(),
            model_version: binding.model_version().into(),
        })?;
        if self.qwen4_binding(model, context)? != *binding {
            return Err(InferenceError::ProfileBindingMismatch.into());
        }
        Ok(model)
    }

    pub(super) fn exact_qwen4_admission(
        &self,
        generation_id: &str,
        prompt: &Qwen4Prompt,
        asset_ids: &[AssetId],
        output: u32,
        profile: &model_runtime::ActiveInferenceProfile,
        cancellation: Option<&AtomicBool>,
    ) -> Result<(u64, String, PromptPreparationTiming), AppCoreError> {
        let pass_cancellation = prompt
            .pass
            .as_ref()
            .map(|pass| pass.for_pass(generation_id))
            .transpose()?;
        let model = self.qwen4_model_for_binding(profile.binding(), profile.context_tokens())?;
        let images = self.read_generation_images(asset_ids)?;
        let request = qwen4_request(model, &prompt.request, prompt.effort, &images)?;
        let occupied = self
            .count_qwen4_chat(
                model.key(),
                NativeChatRequest {
                    id: generation_id,
                    activity: prompt.activity.as_deref(),
                    cache: prompt.cache.as_ref(),
                },
                &request,
                (profile.context_tokens(), output),
                (cancellation, pass_cancellation),
            )
            .map_err(|error| match error {
                AppCoreError::Qwen4Worker(Qwen4WorkerError::Cancelled) => {
                    InferenceError::Cancelled.into()
                }
                AppCoreError::Qwen4Worker(Qwen4WorkerError::InvalidAdmission) => {
                    // The native over-context rejection confirms a lower bound.
                    context_exceeded(
                        u64::from(profile.context_tokens()) + 1,
                        profile.context_tokens(),
                    )
                }
                other => other,
            })?;
        if let Some(pass) = prompt.pass.as_ref() {
            (pass.observe)(Qwen4SteeringPhase::CountReturned);
            pass.for_pass(generation_id)?;
        }
        let input_tokens = u64::from(occupied.tokens.max(occupied.positions));
        let required = input_tokens + u64::from(output);
        if required > u64::from(profile.context_tokens()) {
            return Err(context_exceeded(required, profile.context_tokens()));
        }
        let admission = Admission {
            input: request.input_digest(),
            binding: profile.binding().identity_sha256(),
            output,
            occupied,
        };
        if prompt.admitted.get_or_init(|| admission.clone()) != &admission {
            return Err(InferenceError::ProfileBindingMismatch.into());
        }
        // Native prefix state stays inside the worker.
        Ok((
            input_tokens,
            String::new(),
            PromptPreparationTiming::default(),
        ))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "native decode, cancellation and terminal delivery share one provider callback lifetime"
    )]
    pub(super) fn start_qwen4_generation(
        &self,
        generation_id: &str,
        prompt: Qwen4Prompt,
        limits: (u32, u32),
        binding: &GenerationBinding,
        images: &[Vec<u8>],
        mut emit: impl FnMut(GenerationEvent),
    ) -> Result<(), AppCoreError> {
        let (context, output) = limits;
        let model = self.qwen4_model_for_binding(binding, context)?;
        let Qwen4Prompt {
            request,
            admitted,
            activity,
            cache,
            effort,
            pass,
        } = prompt;
        let pass_cancellation = pass
            .as_ref()
            .map(|pass| pass.for_pass(generation_id))
            .transpose()?;
        if let Some(pass) = pass.as_ref() {
            pass.check_current(self)?;
        }
        let chat = qwen4_request(model, &request, effort, images)?;
        let admission = admitted
            .into_inner()
            .ok_or(InferenceError::ProfileBindingMismatch)?;
        if admission.input != chat.input_digest()
            || admission.binding != binding.identity_sha256()
            || admission.output != output
        {
            return Err(InferenceError::ProfileBindingMismatch.into());
        }
        let mut decoder = Qwen4StreamDecoder::new(generation_id, effort)
            .map_err(|_| InferenceError::InvalidPrompt)?;
        let mut generated_tokens = 0;
        let mut cached_prompt_tokens = None;
        let mut prefill_start = None;
        let mut prefill_end = None;
        let finish = self.generate_qwen4_chat_for_activity(
            model.key(),
            NativeChatRequest {
                id: generation_id,
                activity: activity.as_deref(),
                cache: cache.as_ref(),
            },
            &chat,
            ((context, output), pass_cancellation),
            |actual| actual == admission.occupied,
            |event| {
                if pass_cancellation.is_some_and(DownloadCancellation::is_cancelled) {
                    return;
                }
                generated_tokens += u64::from(matches!(event, Qwen4WorkerEvent::Token { .. }));
                match event {
                    Qwen4WorkerEvent::PrefillStarted => prefill_start = Some(Instant::now()),
                    Qwen4WorkerEvent::PrefillProgress { positions, total } => {
                        if let Some(pass) = pass.as_ref() {
                            (pass.observe)(Qwen4SteeringPhase::PrefillProgress {
                                positions,
                                total,
                            });
                        }
                    }
                    Qwen4WorkerEvent::PrefillFinished => prefill_end = Some(Instant::now()),
                    Qwen4WorkerEvent::PrefixReused(tokens) => {
                        cached_prompt_tokens = Some(u64::from(tokens));
                    }
                    Qwen4WorkerEvent::Token { .. } => {}
                }
                decoder.push(event, &mut emit);
                if let Some(pass) = pass.as_ref()
                    && decoder.is_buffering_tool_call()
                {
                    (pass.observe)(Qwen4SteeringPhase::PartialToolCall);
                }
                if decoder.is_terminal() {
                    let _ = self.qwen4.cancel(Some(generation_id));
                }
            },
        );
        match finish {
            Ok(reason) if !decoder.is_terminal() => {
                emit(GenerationEvent::Metrics {
                    metrics: model_runtime::GenerationMetrics {
                        prompt_tokens: Some(u64::from(admission.occupied.tokens)),
                        cached_prompt_tokens,
                        prompt_evaluation_ns: prefill_start.zip(prefill_end).and_then(
                            |(start, end)| u64::try_from(end.duration_since(start).as_nanos()).ok(),
                        ),
                        generated_tokens: Some(generated_tokens),
                        ..model_runtime::GenerationMetrics::default()
                    },
                });
                if activity.as_ref().is_some_and(|lease| lease.is_cancelled())
                    || pass_cancellation.is_some_and(DownloadCancellation::is_cancelled)
                {
                    decoder.transport_failed(Qwen4WorkerError::Cancelled, &mut emit);
                    return Err(InferenceError::Cancelled.into());
                }
                if let Some(pass) = pass.as_ref() {
                    pass.check_current(self)?;
                }
                decoder.finish(reason, &mut emit);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(AppCoreError::Qwen4Worker(error)) => {
                let parser_failed = decoder.is_terminal();
                decoder.transport_failed(error, &mut emit);
                if error == Qwen4WorkerError::Cancelled && !parser_failed {
                    Err(InferenceError::Cancelled.into())
                } else {
                    Err(error.into())
                }
            }
            Err(error) => Err(error),
        }
    }
}

fn qwen4_request<'a>(
    model: &model_runtime::ModelManifest,
    request: &PromptRenderRequest,
    effort: Qwen4Effort,
    images: &'a [Vec<u8>],
) -> Result<Qwen4Chat<'a>, AppCoreError> {
    if images.len()
        > model
            .multimodal_profile()
            .map_or(0, |profile| profile.max_images() as usize)
    {
        return Err(InferenceError::ImageCountExceeded.into());
    }
    Ok(Qwen4Chat::new(request, effort, images)?)
}

fn context_exceeded(required_tokens: u64, available_tokens: u32) -> AppCoreError {
    ContextAdmissionError::ContextLimitExceeded {
        required_tokens,
        available_tokens: u64::from(available_tokens),
    }
    .into()
}

#[cfg(test)]
mod steering_tests {
    use super::*;

    #[test]
    fn qwen4_pass_flag_is_shared_without_stopping_its_task()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let core = AppCore::initialize(directory.path())?;
        let activity = core.begin_chat_activity()?;
        let scope = crate::SteeringScope {
            project_id: ipc_types::ProjectId("project".into()),
            conversation_id: ipc_types::ConversationId("conversation".into()),
            task_id: ipc_types::RequestId("task".into()),
        };
        let first_flag = Arc::new(AtomicBool::new(false));
        let first = Qwen4PassCancellation::new(
            (&scope, 0, "first"),
            &activity,
            &first_flag,
            Arc::new(|_| {}),
        );
        let already_registered = first.for_pass("first")?.clone();
        assert!(matches!(
            first.for_pass("successor"),
            Err(AppCoreError::Inference(
                InferenceError::ProfileBindingMismatch
            ))
        ));
        first_flag.store(true, std::sync::atomic::Ordering::Release);
        assert!(already_registered.is_cancelled());
        assert!(!activity.is_cancelled());
        assert!(matches!(
            first.for_pass("first"),
            Err(AppCoreError::Inference(InferenceError::Cancelled))
        ));

        let successor = Qwen4PassCancellation::new(
            (&scope, 1, "successor"),
            &activity,
            &Arc::new(AtomicBool::new(false)),
            Arc::new(|_| {}),
        );
        assert!(!successor.for_pass("successor")?.is_cancelled());
        activity.cancel();
        assert!(matches!(
            successor.for_pass("successor"),
            Err(AppCoreError::Inference(InferenceError::Cancelled))
        ));
        Ok(())
    }
}
