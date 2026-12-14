//! Exact conversation admission for the native Qwen4 provider.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use model_runtime::qwen4::{
    Qwen4Admission, Qwen4Chat, Qwen4Effort, Qwen4StreamDecoder, Qwen4WorkerError, Qwen4WorkerEvent,
};

use super::{
    AppCore, AppCoreError, AssetId, AtomicBool, ChatActivityLease, ContextAdmissionError,
    GenerationBinding, GenerationEvent, InferenceError, ModelSelection, PromptPreparationTiming,
    PromptRenderRequest,
};
use crate::models::{Qwen4CacheScope, Qwen4Request};

/// The structured prompt and its host-verified native admission.
pub struct Qwen4Prompt {
    request: PromptRenderRequest,
    admitted: OnceLock<Admission>,
    activity: Option<Arc<ChatActivityLease>>,
    cache: Option<Qwen4CacheScope>,
    effort: Qwen4Effort,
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
        }
    }

    pub(crate) fn for_conversation(mut self, conversation: &crate::Conversation) -> Self {
        self.cache = Some(Qwen4CacheScope {
            conversation: conversation.id.clone(),
            project: conversation.project_id.clone(),
        });
        self
    }

    pub(crate) fn for_answer_only_recovery(mut self) -> Self {
        self.effort = Qwen4Effort::Off;
        self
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
        let model = self.qwen4_model_for_binding(profile.binding(), profile.context_tokens())?;
        let images = self.read_generation_images(asset_ids)?;
        let request = qwen4_request(model, &prompt.request, prompt.effort, &images)?;
        let occupied = self
            .count_qwen4_chat(
                model.key(),
                Qwen4Request {
                    id: generation_id,
                    activity: prompt.activity.as_deref(),
                    cache: prompt.cache.as_ref(),
                },
                &request,
                (profile.context_tokens(), output),
                cancellation,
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
        } = prompt;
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
            Qwen4Request {
                id: generation_id,
                activity: activity.as_deref(),
                cache: cache.as_ref(),
            },
            &chat,
            (context, output),
            |actual| actual == admission.occupied,
            |event| {
                generated_tokens += u64::from(matches!(event, Qwen4WorkerEvent::Token { .. }));
                match event {
                    Qwen4WorkerEvent::PrefillStarted => prefill_start = Some(Instant::now()),
                    Qwen4WorkerEvent::PrefillFinished => prefill_end = Some(Instant::now()),
                    Qwen4WorkerEvent::PrefixReused(tokens) => {
                        cached_prompt_tokens = Some(u64::from(tokens));
                    }
                    Qwen4WorkerEvent::Token { .. } => {}
                }
                decoder.push(event, &mut emit);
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
                if activity.as_ref().is_some_and(|lease| lease.is_cancelled()) {
                    decoder.transport_failed(Qwen4WorkerError::Cancelled, &mut emit);
                    return Err(InferenceError::Cancelled.into());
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
