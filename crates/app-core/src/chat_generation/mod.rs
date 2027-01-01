use super::{
    AgentSystemInstructionIdentity, AppCore, AppCoreError, Arc, AssetId, AtomicBool, BTreeSet,
    ChatActivityLease, ContextAdmissionController, ContextAdmissionError, ContextAdmissionPolicy,
    ContextTokenEstimate, Conversation, DownloadCancellation, ExecutionBudgets, ExecutionProfile,
    ExecutionProfileDecision, ExecutionRoundBudget, GenerationBinding, GenerationEvent,
    InferenceBackend, InferenceError, InferenceRuntimeStatus, JsonValue, MAX_GENERATION_IMAGES,
    MAX_PRODUCT_OUTPUT_TOKENS, Message, MessagePart, MessageRole, ModelAdapterKind, ModelSelection,
    Path, PreparedChatGeneration, PreparedChatPrompt, PromptContent, PromptMessage,
    PromptPreparationTiming, PromptRenderRequest, PromptToolCall, PromptToolDefinition,
    QwenAdapter, QwenStreamDecoder, ReasoningStrength, RoundAllowance, ToolName,
    ToolOrchestrationContext, ToolOutcome, ToolResultPart, WorkingContextError,
    WorkingPromptAdapterContext, build_agent_system_instructions, render_model_prompt,
    working_context,
};

mod continuation;
#[cfg(unix)]
mod glimmer;
mod history;
mod presentation;
mod prompt;
#[cfg(unix)]
mod qwen4;
mod runtime;
mod scheduling;
mod support;

pub use continuation::ChatPromptContinuation;
#[cfg(unix)]
pub use glimmer::GlimmerPrompt;
pub(crate) use presentation::ResolvedRichInputPresentationPolicy;
pub use presentation::{RichInputIdentity, RichInputPresentationPolicy};
pub(crate) use prompt::ChatPromptScope;
#[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
pub use prompt::OllamaProbeAdmissionPhase;
#[cfg(unix)]
pub use qwen4::{Qwen4Prompt, Qwen4SteeringPhase};
pub use scheduling::ToolScheduleLimits;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use history::focused_phase_messages;
pub(crate) use history::message_asset_ids;
use history::{selected_bounded_history, selected_prompt_history, selected_tool_names};
pub(crate) use support::*;
