//! Bounded inference rounds and terminal outcome handling.

#[cfg(debug_assertions)]
use std::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use agent_core::{
    ExecutionComplexity, ExecutionProfile, ExecutionProfileDecision, ExecutionProfileSignals,
    ExecutionRisk, ExecutionWorkKind,
};
use app_core::{
    AppCore, AppCoreError, ChatActivityLease, GenerationFailureCategory, PreparedChatGeneration,
    RichInputPresentationPolicy, SkillRunOperation, SkillRunOutcome, ToolExecutionState,
    ToolOperationBudget, ToolOrchestrationContext, ToolOrchestrationPhase, ToolPhaseScope,
};
use ipc_types::{
    ChatEffort, ChatGenerationPhase, Conversation, FinishReason, GenerationEvent, IpcError,
    IpcErrorCode, MAX_CHAT_ASSETS, MessagePart, MessageRole, RequestId, TaskActivity,
    TaskActivityKind, TaskActivityStatus, ToolOutcome,
};
#[cfg(all(test, debug_assertions))]
use model_runtime::ModelAdapterKind;
#[cfg(any(debug_assertions, test))]
use model_runtime::PromptAdapterFailureKind;
use model_runtime::{
    GenerationCompletion, GenerationEvent as ModelGenerationEvent, GenerationMetrics,
    InferenceError, ModelOutputFailureKind, ParsedToolCall, PromptToolDefinition,
};
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;

mod budget;
mod contract_report;
#[cfg(test)]
mod direct_transfer_tests;
mod dispatch;
mod images;
#[cfg(test)]
mod native_tool_admission_tests;
mod plan_pending;
mod recall_scope;
mod recovery_flow;
mod steering_owner;
#[cfg(debug_assertions)]
pub(crate) use recovery_flow::qualify_stage_argument_recovery;
mod round;
mod skill_pdf;
mod skill_python;
mod skills;
mod state;
mod stream_display;
mod telemetry;
mod workspace_access;

use dispatch::{
    bounded_stage_asks_user, bounded_stage_tools, execute_forecast_prefixed_round,
    execute_plan_prefixed_round, execute_positioned_stage_completion_round,
    execute_tool_search_round, execute_workspace_tool_round, is_forecast_call, is_plan_call,
    is_plan_relationship_error, is_stage_completion_call, is_tool_search_call,
    should_schedule_forecast_recovery, should_schedule_outcome_recovery,
    terminal_without_tool_calls, uses_dedicated_forecast_dispatch,
    uses_dedicated_stage_completion_dispatch, uses_dedicated_tool_search_dispatch,
};
use recovery_flow::{
    argument_correction_fingerprint, completion_reason_name,
    exhausted_provider_recovery_with_cause, file_content_mutation_completed,
    record_argument_correction, tool_call_fingerprint, tool_preparation_terminal_error,
    validate_or_recover_phase_calls,
};
use round::{execute_chat_generation_round, format_model_pass_duration, model_pass_activity};
use state::{
    GenerationToolState, ProviderPromptPrefixBoundary, ProviderPromptPrefixTracker,
    output_exhaustion_recovery_diagnostic,
};
use telemetry::{
    ChatGenerationRound, ModelStreamProgress, RequestExecutionTelemetry, RoundAdmissionTelemetry,
    applied_change_confirmation, applied_change_incomplete_error, calls_available_in_phase,
    elapsed_ms, next_consecutive_discovery_calls, remaining_plan_forecast_calls,
    resolved_stream_failure, terminal_after_mutation, tool_capabilities, trace_emitted_tool_calls,
    trace_execution_forecast, trace_model_round_completed, trace_model_round_failed,
    trace_model_round_preparation_started, trace_model_round_provider_requested,
    trace_model_round_started, trace_model_stream_rejection, trace_plan_outcome_recovery,
    trace_plan_repair_decision, trace_plan_tool_results, trace_response_persistence,
    trace_tool_exchanges, trace_tool_rejection,
};
#[cfg(debug_assertions)]
use telemetry::{RichInputAdmission, RoundTiming, ns_to_ms};

use crate::{
    app_state::{ChatGenerationControl, MAX_CHAT_TOOL_CALLS, MAX_CHAT_TOOL_ROUNDS},
    chat_tools::{
        ChatToolExchange, OperationLedger, PathReferenceLedger, SEARCH_TOOLS_TOOL, ToolActionClass,
        applied_changes_verified, applied_paths, chat_tool_definitions_for_vision,
        chat_tool_workspaces, complete_control_call, conversation_image_count,
        exact_argument_repair_error, execute_chat_tool_batch, inactive_tool_batch_repairable,
        invalid_tool_batch_repairable, mixed_read_only_invalid_batch_repairable,
        normalize_artifact_arguments, persist_tool_exchanges,
        plan_prefixed_invalid_operation_batch_repairable, reject_final_response_tool_batch,
        reject_inactive_tool_batch, reject_invalid_tool_batch, reject_plan_deviation_batch,
        reject_unknown_tool_batch, search_tool_definitions, tool_action_class,
        tool_batch_completed, tool_category_index, unknown_tool_batch_repairable,
        validated_chat_tool_request,
    },
    error_mapping::{current_timestamp, generation_error, stream_error},
};

#[cfg(test)]
use crate::chat_tools::chat_tool_definitions;

#[cfg(debug_assertions)]
use super::plan::ForecastDiagnosticMatch;
use super::{
    events::{emit_chat_event, emit_chat_phase, next_sequence, tool_loop_limit_error},
    plan::{
        BoundedStageContract, COMPLETE_STAGE_TOOL, FORECAST_TOOL, PlanPolicy, plan_repair_defects,
    },
    recovery::{
        MAX_RECOVERY_ATTEMPTS, PlanDefectProgress, RecoveryCheckpoint, RecoveryCoordinator,
        RecoveryDecision, RecoveryKind,
    },
    rich_input::RichInputPresentationLedger,
};

const MAX_ARGUMENT_CORRECTIONS: usize = 6;
#[cfg(debug_assertions)]
const STREAM_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ChatGenerationSettings {
    pub(super) context_tokens: Option<u32>,
    pub(super) extended_output: bool,
    pub(super) effort: Option<ChatEffort>,
}

impl ChatGenerationSettings {
    fn apply_effort(self, mut decision: ExecutionProfileDecision) -> ExecutionProfileDecision {
        if let Some(effort) = self.effort {
            decision.profile = match effort {
                ChatEffort::Quick => ExecutionProfile::Latency,
                ChatEffort::Balanced => ExecutionProfile::Balanced,
                ChatEffort::Deep => ExecutionProfile::Deep,
            };
        }
        decision
    }
}

#[allow(clippy::needless_pass_by_value)]
#[expect(
    clippy::too_many_arguments,
    reason = "the worker binds one request's trusted runtime settings to its conversation and cancellation state"
)]
pub(super) fn run_chat_generation(
    app: tauri::AppHandle,
    core: Arc<AppCore>,
    control: Arc<ChatGenerationControl>,
    executable: PathBuf,
    request_id: RequestId,
    conversation: Conversation,
    chat_activity: Arc<ChatActivityLease>,
    selection: Option<ipc_types::ModelSelection>,
    settings: ChatGenerationSettings,
    active_skill: Option<app_core::ActiveSkill>,
) {
    let conversation_id = conversation.id.clone();
    let mut sequence = 0_u32;
    emit_chat_phase(
        &app,
        &conversation_id,
        &request_id,
        &mut sequence,
        ChatGenerationPhase::StartingResponse,
    );
    let mut model_passes = Vec::new();
    let terminal = execute_chat_generation(
        &app,
        &core,
        &executable,
        &request_id,
        &conversation,
        &chat_activity,
        &mut sequence,
        &mut model_passes,
        selection.as_ref(),
        settings,
        active_skill,
    );
    let event = match terminal {
        ChatTerminal::Final {
            reasoning,
            text,
            reason,
            mutation_applied,
        } => {
            emit_chat_phase(
                &app,
                &conversation_id,
                &request_id,
                &mut sequence,
                ChatGenerationPhase::SavingResponse,
            );
            let persistence_started = Instant::now();
            let persisted = current_timestamp().and_then(|completed_at| {
                core.append_assistant_message(
                    &conversation_id,
                    reasoning,
                    model_passes,
                    text.clone(),
                    &completed_at,
                )
                .map_err(generation_error)
            });
            trace_response_persistence(
                &core,
                &request_id,
                elapsed_ms(persistence_started),
                persisted.is_ok(),
            );
            match persisted {
                Ok(message) => GenerationEvent::Final {
                    request_id: request_id.clone(),
                    sequence: next_sequence(&mut sequence),
                    message_id: message.id,
                    text,
                    finish_reason: reason,
                },
                Err(error) => {
                    let _ = core.record_generation_failure(GenerationFailureCategory::Persistence);
                    GenerationEvent::Error {
                        request_id: Some(request_id.clone()),
                        sequence: next_sequence(&mut sequence),
                        error: if mutation_applied {
                            applied_change_incomplete_error()
                        } else {
                            error
                        },
                    }
                }
            }
        }
        ChatTerminal::Cancelled => GenerationEvent::Cancelled {
            request_id: request_id.clone(),
            sequence: next_sequence(&mut sequence),
        },
        ChatTerminal::Error { error, category } => {
            let _ = core.record_generation_failure(category);
            GenerationEvent::Error {
                request_id: Some(request_id.clone()),
                sequence: next_sequence(&mut sequence),
                error,
            }
        }
    };
    emit_chat_event(&app, &conversation_id, event);
    control.finish(&request_id);
}

pub(super) enum ChatTerminal {
    Final {
        reasoning: Option<String>,
        text: String,
        reason: FinishReason,
        mutation_applied: bool,
    },
    Cancelled,
    Error {
        error: IpcError,
        category: GenerationFailureCategory,
    },
}

fn terminal_error(error: IpcError, category: GenerationFailureCategory) -> ChatTerminal {
    ChatTerminal::Error { error, category }
}

pub(super) struct ReasoningEchoFilter {
    prompt: Option<String>,
    pending: String,
    decided: bool,
}

impl ReasoningEchoFilter {
    fn new(prompt: Option<&str>) -> Self {
        Self {
            prompt: prompt.map(str::to_owned),
            pending: String::new(),
            decided: prompt.is_none(),
        }
    }

    fn push(&mut self, text: &str) -> Option<String> {
        if self.decided {
            return (!text.is_empty()).then(|| text.to_owned());
        }
        self.pending.push_str(text);
        let prompt = self.prompt.as_deref()?;
        if self.pending == prompt {
            return None;
        }
        if self.pending.starts_with(prompt) {
            let remainder = self.pending[prompt.len()..]
                .trim_start_matches(char::is_whitespace)
                .to_owned();
            self.pending.clear();
            self.decided = true;
            return (!remainder.is_empty()).then_some(remainder);
        }
        if prompt.starts_with(&self.pending) {
            return None;
        }
        self.decided = true;
        Some(std::mem::take(&mut self.pending))
    }
}

pub(super) fn latest_user_text(conversation: &Conversation) -> Option<&str> {
    conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::User)
        .and_then(|message| {
            message.parts.iter().find_map(|part| match part {
                MessagePart::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
}

#[allow(clippy::too_many_arguments)]
fn execute_chat_generation(
    app: &tauri::AppHandle,
    core: &AppCore,
    executable: &Path,
    request_id: &RequestId,
    conversation: &Conversation,
    chat_activity: &Arc<ChatActivityLease>,
    sequence: &mut u32,
    model_passes: &mut Vec<TaskActivity>,
    selection: Option<&ipc_types::ModelSelection>,
    settings: ChatGenerationSettings,
    active_skill: Option<app_core::ActiveSkill>,
) -> ChatTerminal {
    if let Some(selection) = selection
        && let Err(error) = core.activate_conversation_model(
            executable,
            &conversation.id,
            selection,
            &request_id.0,
            chat_activity,
        )
    {
        return if chat_activity.is_cancelled() {
            ChatTerminal::Cancelled
        } else {
            terminal_error(
                generation_error(error),
                GenerationFailureCategory::PromptPreparation,
            )
        };
    }
    let mut telemetry = RequestExecutionTelemetry::new();
    let mut tool_state = GenerationToolState {
        recall_scope: recall_scope::RecallScope::for_conversation(conversation),
        skill: active_skill.map(skills::SkillTurn::new),
        ..GenerationToolState::default()
    };
    let terminal = execute_chat_generation_inner(
        app,
        core,
        executable,
        request_id,
        conversation,
        chat_activity,
        sequence,
        model_passes,
        &mut telemetry,
        &mut tool_state,
        settings,
    );
    let mutation_applied = tool_state.operation_ledger.workspace_mutation_verified();
    let terminal = if let Some(answer) = &tool_state.answer_recovery {
        let terminal = if matches!(terminal, ChatTerminal::Error { .. }) {
            answer
                .partial_terminal(mutation_applied)
                .unwrap_or(terminal)
        } else {
            terminal
        };
        terminal_after_mutation(terminal, mutation_applied)
    } else {
        terminal
    };
    let terminal = plan_pending::annotate_terminal(terminal, tool_state.plan_pending.as_ref());
    telemetry.finish(core, request_id, conversation, &terminal);
    terminal
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
fn execute_chat_generation_inner(
    app: &tauri::AppHandle,
    core: &AppCore,
    executable: &Path,
    request_id: &RequestId,
    conversation: &Conversation,
    chat_activity: &Arc<ChatActivityLease>,
    sequence: &mut u32,
    model_passes: &mut Vec<TaskActivity>,
    telemetry: &mut RequestExecutionTelemetry,
    tool_state: &mut GenerationToolState,
    settings: ChatGenerationSettings,
) -> ChatTerminal {
    let workspaces = match chat_tool_workspaces(core, &conversation.project_id) {
        Ok(workspaces) => workspaces,
        Err(error) => {
            return terminal_error(error, GenerationFailureCategory::ToolValidation);
        }
    };
    tool_state.path_references = PathReferenceLedger::for_conversation(conversation, &workspaces);
    let image_limit = match core.conversation_image_limit(&conversation.id) {
        Ok(limit) => limit,
        Err(error) => {
            return terminal_error(
                generation_error(error),
                GenerationFailureCategory::PromptPreparation,
            );
        }
    };
    let attached_images = conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::User)
        .map_or(0, |message| {
            message
                .parts
                .iter()
                .filter(|part| matches!(part, MessagePart::Asset { .. }))
                .count()
        });
    if attached_images > image_limit as usize {
        return terminal_error(
            IpcError::invalid_request(format!(
                "The selected model accepts up to {image_limit} images in one message. Remove extra attachments or select another model."
            )),
            GenerationFailureCategory::PromptPreparation,
        );
    }
    tool_state.image_retention_limit = if image_limit == 0 { 0 } else { MAX_CHAT_ASSETS };
    let all_tools = match chat_tool_definitions_for_vision(&workspaces, image_limit != 0) {
        Ok(tools) => tools,
        Err(error) => return terminal_error(error, GenerationFailureCategory::ToolValidation),
    };
    let (workspace_mutation_tools_available, suggested_execution_reserve) =
        tool_capabilities(&all_tools);
    let mut conversation = conversation.clone();
    let skill_catalogue = if tool_state.skill.is_none() {
        skills::SkillCatalogue::for_conversation(core, &conversation)
    } else {
        None
    };
    let mut next_skill_correction = None;
    let mut provider_prefix = ProviderPromptPrefixTracker::default();
    for round in 0..=MAX_CHAT_TOOL_ROUNDS {
        let answer_recovery = tool_state.answer_recovery.clone();
        if let Err(terminal) = skills::check_active(core, tool_state.skill.as_ref(), chat_activity)
        {
            return terminal;
        }
        if let Err(terminal) = workspace_access::require_planned_write_access(
            tool_state,
            workspace_mutation_tools_available,
        ) {
            return terminal;
        }
        tool_state
            .operation_ledger
            .set_semantic_stage(tool_state.plan_policy.current_stage_id());
        tool_state.observe_recovery_checkpoint();
        tool_state.select_bounded_stage_contract(&all_tools, workspace_mutation_tools_available);
        let projected_tools = tool_state.projected_tools(&all_tools);
        let mut tools = if answer_recovery.is_some() {
            Vec::new()
        } else if tool_state.plan_policy.uses_advisory_stages() {
            // V6 keeps one stable, permissive execution catalogue. The bounded
            // stage remains host-validated but narrows guidance, not exposure.
            projected_tools
        } else {
            bounded_stage_tools(projected_tools, tool_state.active_stage_contract.as_ref())
        };
        if answer_recovery.is_none()
            && let Err(terminal) = tool_state.admit_stable_execution_prefix(&tools)
        {
            return terminal;
        }
        let skill_correction = next_skill_correction.take();
        let skill_round =
            answer_recovery.is_none() && !tool_state.plan_policy.final_response_ready();
        let offered_skills = skill_catalogue.as_ref().filter(|_| {
            skill_round && tool_state.skill.is_none() && (round == 0 || skill_correction.is_some())
        });
        let standalone_skill = skill_round && tool_state.plan_policy.current_stage_id().is_none();
        let offer_pdf = skill_round
            && !workspaces.is_empty()
            && tool_state.operation_ledger.skill_receipt().is_none()
            && tool_state
                .skill
                .as_ref()
                .is_some_and(|skill| core.can_fill_skill_pdf(skill.active()));
        let offer_python = standalone_skill
            && !offer_pdf
            && tool_state.operation_ledger.skill_receipt().is_none()
            && tool_state
                .skill
                .as_ref()
                .is_some_and(|skill| core.can_run_skill_python(skill.active()));
        if offer_pdf {
            tools.push(skill_pdf::tool());
        } else if offer_python {
            tools.push(skill_python::tool());
        }
        if skill_round
            && tool_state
                .skill
                .as_ref()
                .is_some_and(skills::SkillTurn::can_read_resources)
        {
            tools.push(skills::resource_tool());
        } else if let Some(catalogue) = offered_skills {
            tools.push(catalogue.tool(skill_correction));
        }
        let catalogue_prompt = offered_skills.map(skills::SkillCatalogue::prompt);
        let provisional_profile = tool_state.execution_profile(&conversation, 0, false);
        let provisional_profile = if tool_state.active_stage_contract.is_some() {
            provisional_profile.for_bounded_action()
        } else {
            provisional_profile
        };
        let provisional_profile = settings.apply_effort(provisional_profile);
        if answer_recovery.is_none() && tools.is_empty() {
            let report = tool_state.contract_report.terminal(
                core,
                &conversation,
                &tool_state.plan_policy,
                provisional_profile,
                (&request_id.0, chat_activity),
            );
            if chat_activity.is_cancelled() {
                return ChatTerminal::Cancelled;
            }
            if let Some(terminal) = report {
                #[cfg(debug_assertions)]
                core.record_development_tool_trace(&serde_json::json!({
                    "event":"host_terminal_report","requestId":request_id.0,
                    "conversationId":conversation.id.0,"source":"nativeContractOutcome",
                    "modelPassStarted":false
                }));
                return terminal;
            }
        }
        let context_for = |state: &GenerationToolState, profile| {
            let context = state
                .context(
                    round,
                    suggested_execution_reserve,
                    workspace_mutation_tools_available,
                    profile,
                    &all_tools,
                    &tools,
                )
                .with_active_task_references(crate::chat_tools::active_task_references(
                    &conversation,
                ))
                .with_skill_prompt(state.skill.as_ref().map(|skill| {
                    skill
                        .prompt()
                        .with_run_outcome(state.operation_ledger.skill_receipt())
                }))
                .with_skill_catalogue_prompt(catalogue_prompt.clone());
            match &answer_recovery {
                Some(answer) => context.for_answer_only_recovery(
                    answer.binding_sha256.clone(),
                    answer.partial_answer.clone(),
                ),
                None => context,
            }
        };
        let provisional_orchestration = context_for(tool_state, provisional_profile);
        let presentation = tool_state.image_presentation_policy();
        let projected_image_ids = match core.projected_chat_image_ids(
            &conversation,
            &provisional_orchestration,
            &presentation,
        ) {
            Ok(image_ids) => image_ids,
            Err(error) => {
                return terminal_error(
                    generation_error(error),
                    GenerationFailureCategory::PromptPreparation,
                );
            }
        };
        let image_count = projected_image_ids.len();
        let reinspection = match tool_state.image_reinspection(core, &projected_image_ids) {
            Ok(reinspection) => reinspection,
            Err(error) => {
                return terminal_error(
                    generation_error(error),
                    GenerationFailureCategory::PromptPreparation,
                );
            }
        };
        let mut execution_profile =
            tool_state.execution_profile(&conversation, image_count, reinspection);
        if tool_state.active_stage_contract.is_some() {
            execution_profile = execution_profile.for_bounded_action();
        }
        execution_profile = if answer_recovery.is_some() {
            ExecutionProfileDecision {
                profile: ExecutionProfile::Latency,
                work: ExecutionWorkKind::FinalResponse,
                bounded_action: false,
                ..execution_profile
            }
        } else {
            settings.apply_effort(execution_profile)
        };
        execution_profile.bulk_arguments = tools
            .iter()
            .any(|tool| crate::chat_tools::tool_has_bulk_arguments(&tool.name));
        if let Err(terminal) = tool_state.admit_inference(
            &conversation,
            &tools,
            image_count,
            execution_profile,
            answer_recovery.is_some(),
            skill_correction,
        ) {
            return terminal;
        }
        let orchestration = if execution_profile == provisional_profile {
            provisional_orchestration
        } else {
            context_for(tool_state, execution_profile)
        };
        let dispatch_identity =
            match steering_owner::dispatch_identity(core, &conversation, request_id) {
                Ok(identity) => identity,
                Err(error) => {
                    return terminal_error(
                        generation_error(error),
                        GenerationFailureCategory::ToolValidation,
                    );
                }
            };
        let generation_started = Instant::now();
        let mut generated = match execute_chat_generation_round(
            app,
            core,
            executable,
            request_id,
            &conversation,
            tools.clone(),
            &presentation,
            chat_activity,
            sequence,
            model_passes,
            round,
            orchestration,
            execution_profile,
            reinspection,
            tool_state.provider_prefix_boundary(),
            &mut provider_prefix,
            tool_state,
            settings,
        ) {
            Ok(generated) => generated,
            Err(terminal) => {
                let status = if matches!(terminal, ChatTerminal::Cancelled) {
                    TaskActivityStatus::Cancelled
                } else {
                    TaskActivityStatus::Failed
                };
                let duration = format_model_pass_duration(elapsed_ms(generation_started));
                let detail = if status == TaskActivityStatus::Cancelled {
                    format!("Stopped after {duration}")
                } else {
                    format!("Interrupted after {duration}")
                };
                let activity = model_pass_activity(request_id, round, status, detail);
                emit_chat_event(
                    app,
                    &conversation.id,
                    GenerationEvent::Activity {
                        request_id: request_id.clone(),
                        sequence: next_sequence(sequence),
                        activity: activity.clone(),
                    },
                );
                model_passes.push(activity);
                telemetry.record_failed_round(
                    core,
                    request_id,
                    &conversation,
                    round,
                    elapsed_ms(generation_started),
                    &terminal,
                );
                if let ChatTerminal::Error {
                    error,
                    category: GenerationFailureCategory::PromptPreparation,
                } = &terminal
                    && error.code == IpcErrorCode::PayloadTooLarge
                    && (offered_skills.is_some()
                        || tool_state
                            .skill
                            .as_ref()
                            .is_some_and(|skill| skill.release_if_unadmitted(core)))
                {
                    tool_state.skill = None;
                    skills::emit_activity(
                        app,
                        &conversation.id,
                        request_id,
                        sequence,
                        model_passes,
                        skills::context_limit_activity(request_id, error),
                    );
                    continue;
                }
                if answer_recovery.is_some() {
                    return terminal;
                }
                let recoverable = match &terminal {
                    ChatTerminal::Error { error, category }
                        if error.retryable
                            && matches!(
                                category,
                                GenerationFailureCategory::Inference
                                    | GenerationFailureCategory::PromptPreparation
                            ) =>
                    {
                        Some(error.clone())
                    }
                    _ => None,
                };
                let Some(error) = recoverable else {
                    return terminal;
                };
                if round >= MAX_CHAT_TOOL_ROUNDS {
                    return terminal;
                }
                if let Err(exhausted) = tool_state.request_transient_recovery(
                    RecoveryKind::TransientProvider,
                    tool_state.plan_policy.correction_scope(),
                    format!("provider:{:?}", error.code),
                    format!(
                        "The model/provider round failed transiently: {} Resume the same semantic step from the retained checkpoint; do not reconstruct prior evidence.",
                        error.message
                    ),
                ) {
                    return exhausted_provider_recovery_with_cause(exhausted, &error);
                }
                continue;
            }
        };
        if let Err(terminal) = skills::check_active(core, tool_state.skill.as_ref(), chat_activity)
        {
            return terminal;
        }
        if let Some(answer) = &answer_recovery
            && let Err(terminal) = answer.finish(&mut generated)
        {
            return terminal;
        }
        let owner_window = match steering_owner::enter(core, &dispatch_identity, &generated.calls) {
            Ok(steering_owner::OwnerEntry::Allowed(window)) => window,
            Ok(steering_owner::OwnerEntry::Stale) => return ChatTerminal::Cancelled,
            Err(error) => {
                return terminal_error(
                    generation_error(error),
                    GenerationFailureCategory::ToolValidation,
                );
            }
        };
        if !generated.calls.is_empty() {
            if chat_activity.is_cancelled() {
                return ChatTerminal::Cancelled;
            }
            emit_chat_phase(
                app,
                &conversation.id,
                request_id,
                sequence,
                ChatGenerationPhase::ExecutingTools,
            );
        }
        telemetry.record_round(&generated);
        telemetry.record_image_counts(tool_state.rich_input_presentations.counts());
        telemetry.set_plan_revision(tool_state.plan_policy.revision());
        let post_round_started = Instant::now();
        if tool_state.operation_ledger.skill_receipt().is_some()
            && generated.calls.iter().any(skills::is_run_call)
            && let Some(skill) = tool_state.skill.as_ref()
        {
            let fingerprint = format!(
                "{:x}",
                Sha256::digest(tool_call_fingerprint(&generated.calls).as_bytes())
            );
            generated.calls.retain(|call| {
                if !skills::is_run_call(call) {
                    return true;
                }
                let mut resolved = call.clone();
                let _ = tool_state
                    .path_references
                    .resolve_calls(std::slice::from_mut(&mut resolved));
                if let Some(equivalent) = tool_state
                    .operation_ledger
                    .observe_suppressed_skill_call(&resolved, skill.active().revision())
                {
                    let (id, title, status) = if equivalent {
                        (
                            "reused",
                            "Skill run already recorded",
                            TaskActivityStatus::Reused,
                        )
                    } else {
                        (
                            "closed",
                            "New skill run requires another message",
                            TaskActivityStatus::Partial,
                        )
                    };
                    skills::emit_activity(
                        app,
                        &conversation.id,
                        request_id,
                        sequence,
                        model_passes,
                        skills::activity(
                            format!("{}:skill-run-{id}", request_id.0),
                            title.into(),
                            None,
                            status,
                        ),
                    );
                }
                false
            });
            if generated.calls.is_empty() {
                let decision = tool_state.recover_skill_execution(
                    RecoveryKind::UnavailableTool,
                    fingerprint,
                    "A skill run is already recorded this turn. Further skill execution requests did not run. Use the recorded outcome and continue any remaining requested work with available tools.",
                );
                telemetry.finish_round_post(
                    core,
                    request_id,
                    &conversation,
                    round,
                    post_round_started,
                    true,
                    false,
                );
                if let Err(terminal) = decision {
                    return terminal;
                }
                continue;
            }
        }
        let calls_pdf = generated
            .calls
            .iter()
            .any(|call| call.name == skill_pdf::NAME);
        let calls_python = generated
            .calls
            .iter()
            .any(|call| call.name == skill_python::NAME);
        if calls_pdf || calls_python {
            if generated.reason != GenerationCompletion::Stop
                || !tool_state.admits_tool_batch(round, &generated.calls)
            {
                return terminal_error(
                    tool_loop_limit_error(),
                    GenerationFailureCategory::ToolValidation,
                );
            }
            tool_state.record_calls(&generated.calls);
            let admission_error = match generated.calls.as_slice() {
                [call] if call.name != call.recipient => Some(IpcError::invalid_request(
                    "Use the advertised skill operation as the tool recipient",
                )),
                [_] if (calls_pdf && !offer_pdf) || (calls_python && !offer_python) => {
                    Some(skills::not_available())
                }
                [_] => tool_state
                    .path_references
                    .resolve_calls(&mut generated.calls)
                    .err()
                    .map(|(_, error)| error),
                _ => Some(IpcError::scope_correction(
                    "Call the skill operation alone; no calls in this batch ran. Resubmit other actions separately.",
                )),
            };
            let run = if let Some(error) = admission_error {
                Err(error)
            } else if let Some(skill) = tool_state.skill.as_ref() {
                let run_operation = if calls_pdf {
                    skill_pdf::run
                } else {
                    skill_python::run
                };
                run_operation(
                    app,
                    core,
                    &conversation,
                    chat_activity,
                    &workspaces,
                    skill,
                    &generated.calls,
                    owner_window.as_ref(),
                )
            } else {
                Err(skills::not_available())
            };
            if let Ok(skill_python::Outcome::Failed(_)) = &run
                && let Err(error) =
                    core.with_storage(|store| store.note_steering_owner_uncertainty(request_id))
            {
                return terminal_error(
                    generation_error(error),
                    GenerationFailureCategory::ToolValidation,
                );
            }
            let run = match run {
                Ok(outcome) => outcome,
                Err(error) => {
                    let error = match generated.calls.as_slice() {
                        [call] => exact_argument_repair_error(call, &tools, &error),
                        _ => error,
                    };
                    let fingerprint = format!(
                        "{:x}",
                        Sha256::digest(tool_call_fingerprint(&generated.calls).as_bytes())
                    );
                    let decision = tool_state.recover_skill_execution(
                        RecoveryKind::InvalidArguments,
                        fingerprint,
                        format!(
                            "The skill operation did not reach native approval. {}",
                            error.message
                        ),
                    );
                    skills::emit_activity(
                        app,
                        &conversation.id,
                        request_id,
                        sequence,
                        model_passes,
                        skills::activity(
                            format!("{}:skill-run-correction-{round}", request_id.0),
                            "Skill request needs correction".into(),
                            None,
                            TaskActivityStatus::Partial,
                        ),
                    );
                    telemetry.finish_round_post(
                        core,
                        request_id,
                        &conversation,
                        round,
                        post_round_started,
                        true,
                        false,
                    );
                    if let Err(terminal) = decision {
                        return terminal;
                    }
                    continue;
                }
            };
            let (outcome, detail, status) = match run {
                skill_python::Outcome::Saved { file_name } => (
                    SkillRunOutcome::Saved { file_name },
                    "The approved artifact was saved to the location selected by the user.".into(),
                    TaskActivityStatus::Completed,
                ),
                skill_python::Outcome::Completed => (
                    SkillRunOutcome::Completed,
                    "The approved Python script completed.".into(),
                    TaskActivityStatus::Completed,
                ),
                skill_python::Outcome::Declined => (
                    SkillRunOutcome::Declined,
                    "The user did not approve skill execution.".into(),
                    TaskActivityStatus::Denied,
                ),
                skill_python::Outcome::SaveCancelled => (
                    SkillRunOutcome::SaveCancelled,
                    "The skill completed and the user cancelled saving its artifact.".into(),
                    TaskActivityStatus::Cancelled,
                ),
                skill_python::Outcome::MissingModule(name) => {
                    let detail = name.as_deref().map_or_else(
                        || "A Python module required by this skill is missing.".into(),
                        |name| format!("This skill could not import the Python module {name}."),
                    );
                    (
                        SkillRunOutcome::MissingPythonModule { name },
                        detail,
                        TaskActivityStatus::Failed,
                    )
                }
                skill_python::Outcome::Failed(error) => (
                    SkillRunOutcome::Failed,
                    error.message,
                    TaskActivityStatus::Failed,
                ),
            };
            let operation = if calls_pdf {
                SkillRunOperation::FillPdf
            } else {
                SkillRunOperation::RunPython
            };
            if let [call] = generated.calls.as_slice()
                && let Some(skill) = tool_state.skill.as_ref()
            {
                tool_state.operation_ledger.record_skill_attempt(
                    call,
                    skill.active().revision(),
                    (operation, outcome),
                );
            }
            skills::emit_activity(
                app,
                &conversation.id,
                request_id,
                sequence,
                model_passes,
                skills::activity(
                    format!("{}:skill-run", request_id.0),
                    if calls_pdf {
                        "Fill PDF with skill"
                    } else {
                        "Run skill Python script"
                    }
                    .into(),
                    Some(detail),
                    status,
                ),
            );
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                false,
            );
            continue;
        }
        let activates_skill = generated
            .calls
            .iter()
            .any(|call| call.name == skills::ACTIVATE_SKILL);
        if activates_skill || generated.calls.iter().any(skills::is_resource_call) {
            if generated.reason != GenerationCompletion::Stop
                || !tool_state.admits_tool_batch(round, &generated.calls)
            {
                return terminal_error(
                    tool_loop_limit_error(),
                    GenerationFailureCategory::ToolValidation,
                );
            }
            let tool_name = if activates_skill {
                skills::ACTIVATE_SKILL
            } else {
                skills::READ_SKILL_RESOURCE
            };
            let retained_read = !activates_skill
                && skill_round
                && tool_state
                    .skill
                    .as_ref()
                    .is_some_and(|skill| skill.can_acknowledge_duplicate(&generated.calls));
            if !retained_read && !tools.iter().any(|tool| tool.name == tool_name) {
                skills::trace_operation(
                    core,
                    (request_id, &conversation.id),
                    round,
                    tool_name,
                    "not_offered",
                    generated.calls.len(),
                );
                return terminal_error(
                    skills::not_available(),
                    GenerationFailureCategory::ToolValidation,
                );
            }
            tool_state.record_calls(&generated.calls);
            let (activity, outcome) = if activates_skill {
                let Some(catalogue) = offered_skills else {
                    return terminal_error(
                        skills::not_available(),
                        GenerationFailureCategory::ToolValidation,
                    );
                };
                match catalogue.activate(core, chat_activity, &generated.calls) {
                    Ok(skill) => {
                        tool_state.skill = Some(skill);
                        (None, "activated")
                    }
                    Err(skills::ActivationFailure::InvalidCall(correction)) if round == 0 => {
                        next_skill_correction = Some(correction);
                        (
                            Some(skills::retry_activity(request_id, correction)),
                            correction.diagnostic_name(),
                        )
                    }
                    Err(skills::ActivationFailure::InvalidCall(correction)) => (
                        Some(skills::activation_failed_activity(
                            request_id,
                            correction.detail(),
                        )),
                        correction.diagnostic_name(),
                    ),
                    Err(skills::ActivationFailure::Unavailable(error)) => (
                        Some(skills::activation_failed_activity(
                            request_id,
                            &error.message,
                        )),
                        "unavailable",
                    ),
                }
            } else if let Some(skill) = tool_state.skill.as_mut() {
                let activity = skill.read_round(
                    core,
                    (request_id, chat_activity, &conversation),
                    round,
                    &generated.calls,
                );
                let outcome = match activity.status {
                    TaskActivityStatus::Completed => "read",
                    TaskActivityStatus::Reused => "reused",
                    _ => "read_rejected",
                };
                (Some(activity), outcome)
            } else {
                return terminal_error(
                    skills::not_available(),
                    GenerationFailureCategory::ToolValidation,
                );
            };
            skills::trace_operation(
                core,
                (request_id, &conversation.id),
                round,
                tool_name,
                outcome,
                generated.calls.len(),
            );
            if let Some(activity) = activity {
                skills::emit_activity(
                    app,
                    &conversation.id,
                    request_id,
                    sequence,
                    model_passes,
                    activity,
                );
            }
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                false,
            );
            continue;
        }
        match plan_pending::defer_preplan_calls(
            app,
            core,
            request_id,
            sequence,
            &mut conversation,
            tool_state,
            &mut generated,
            round,
            chat_activity,
        ) {
            Ok(true) => {
                telemetry.finish_round_post(
                    core,
                    request_id,
                    &conversation,
                    round,
                    post_round_started,
                    true,
                    true,
                );
                continue;
            }
            Ok(false) => {}
            Err(terminal) => return terminal,
        }
        if should_schedule_forecast_recovery(
            generated.calls.is_empty(),
            tool_state.plan_policy.forecast_required(),
            round,
        ) {
            if let Err(terminal) = tool_state.request_recovery(
                RecoveryKind::ForecastValidation,
                tool_state.plan_policy.forecast_scope(),
                format!(
                    "missing_forecast:{}",
                    completion_reason_name(generated.reason)
                ),
                "The accepted legacy plan still requires orchestration.submit_forecast. Emit that structured call now; do not report task completion or restart planning.",
            ) {
                return terminal;
            }
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                false,
                true,
            );
            continue;
        }
        if !tool_state.plan_policy.forecast_required()
            && !bounded_stage_asks_user(&generated, tool_state.active_stage_contract.as_ref())
            && should_schedule_outcome_recovery(
                generated.calls.is_empty(),
                tool_state.plan_policy.requires_outcome_recovery(),
                round,
            )
        {
            let recovery_attempt = tool_state.outcome_recovery_attempts.saturating_add(1);
            let recovery_kind = if generated.reason == GenerationCompletion::Length {
                RecoveryKind::OutputExhaustion
            } else {
                RecoveryKind::PlanValidation
            };
            if let Err(terminal) = tool_state.request_recovery(
                recovery_kind,
                tool_state.plan_policy.correction_scope(),
                format!(
                    "execution_mode:{}:{recovery_attempt}",
                    completion_reason_name(generated.reason)
                ),
                if generated.reason == GenerationCompletion::Length {
                    output_exhaustion_recovery_diagnostic(&tool_state.plan_policy)
                } else {
                    "The prior round stopped without the operation required by the accepted outcome. Resume this same step and emit the outstanding call or identify one concrete blocker."
                },
            ) {
                return terminal;
            }
            tool_state.begin_outcome_recovery(generated.reason, &generated.image_ids);
            trace_plan_outcome_recovery(
                core,
                request_id,
                &conversation,
                round,
                generated.reason,
                MAX_CHAT_TOOL_CALLS.saturating_sub(tool_state.total_calls),
                MAX_CHAT_TOOL_ROUNDS.saturating_sub(round),
            );
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                false,
                true,
            );
            continue;
        }
        if tool_state.schedule_answer_recovery(&mut generated, round) {
            #[cfg(debug_assertions)]
            core.record_development_tool_trace(&serde_json::json!({
                "event":"qwen4_answer_only_recovery","requestId":request_id.0,
                "conversationId":conversation.id.0,"round":round
            }));
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                false,
                true,
            );
            continue;
        }
        let unfilled_qwen4_answer = generated.qwen4_answer_exhausted();
        if let Some(mut terminal) =
            terminal_without_tool_calls(&mut generated, &tool_state.plan_policy)
        {
            let report = tool_state.contract_report.after_model_final(
                core,
                &conversation,
                &tool_state.plan_policy,
                &terminal,
                execution_profile,
                (&request_id.0, chat_activity),
            );
            if chat_activity.is_cancelled() {
                return ChatTerminal::Cancelled;
            }
            if let Some(report) = report {
                terminal = report;
                #[cfg(debug_assertions)]
                core.record_development_tool_trace(&serde_json::json!({
                    "event":"host_terminal_report","requestId":request_id.0,
                    "conversationId":conversation.id.0,"source":"nativeContractOutcome",
                    "afterModelFinalDecision":true,"modelPassStarted":true
                }));
            }
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                false,
                false,
            );
            return terminal_after_mutation(
                terminal,
                unfilled_qwen4_answer && tool_state.operation_ledger.workspace_mutation_verified(),
            );
        }
        trace_emitted_tool_calls(core, request_id, &conversation, round, &generated.calls);
        if generated.reason != GenerationCompletion::Stop
            || !tool_state.admits_tool_batch(round, &generated.calls)
        {
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                false,
                false,
            );
            return plan_pending::tool_limit_terminal(tool_state, round, &generated.calls);
        }
        match validate_or_recover_phase_calls(
            app,
            core,
            request_id,
            sequence,
            &mut conversation,
            &workspaces,
            &tools,
            &all_tools,
            tool_state,
            &mut generated,
            round,
            chat_activity,
        ) {
            Ok(true) => {
                telemetry.finish_round_post(
                    core,
                    request_id,
                    &conversation,
                    round,
                    post_round_started,
                    true,
                    true,
                );
                continue;
            }
            Ok(false) => {}
            Err(terminal) => {
                telemetry.finish_round_post(
                    core,
                    request_id,
                    &conversation,
                    round,
                    post_round_started,
                    true,
                    true,
                );
                return terminal;
            }
        }
        if generated
            .calls
            .iter()
            .any(|call| call.name == "orchestration.recall")
        {
            let terminal = dispatch::recall::execute(
                app,
                core,
                request_id,
                sequence,
                &mut conversation,
                generated,
            );
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                false,
            );
            if let Some(terminal) = terminal {
                return terminal;
            }
            continue;
        }
        if generated.calls.iter().any(is_stage_completion_call) {
            let terminal = execute_positioned_stage_completion_round(
                app,
                core,
                request_id,
                sequence,
                &mut conversation,
                &workspaces,
                tool_state,
                telemetry,
                generated,
                round,
                chat_activity,
            );
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                false,
            );
            if let Some(terminal) = terminal {
                return terminal;
            }
            continue;
        }
        if generated.calls.iter().any(is_tool_search_call) {
            let terminal = execute_tool_search_round(
                app,
                core,
                request_id,
                sequence,
                &mut conversation,
                &all_tools,
                tool_state,
                telemetry,
                generated,
                round,
            );
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                false,
            );
            if let Some(terminal) = terminal {
                return terminal;
            }
            continue;
        }
        if generated.calls.first().is_some_and(is_plan_call) {
            let corrections_before = tool_state.argument_corrections;
            let terminal = execute_plan_prefixed_round(
                app,
                core,
                request_id,
                sequence,
                &mut conversation,
                &workspaces,
                &all_tools,
                tool_state,
                telemetry,
                generated,
                round,
                chat_activity,
            );
            let recovered = tool_state.argument_corrections > corrections_before;
            telemetry.set_plan_revision(tool_state.plan_policy.revision());
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                recovered,
            );
            if let Some(terminal) = terminal {
                return terminal;
            }
            continue;
        }
        if generated.calls.first().is_some_and(is_forecast_call) {
            let corrections_before = tool_state.argument_corrections;
            let terminal = execute_forecast_prefixed_round(
                app,
                core,
                request_id,
                sequence,
                &mut conversation,
                &workspaces,
                &all_tools,
                tool_state,
                telemetry,
                generated,
                round,
                chat_activity,
            );
            let recovered = tool_state.argument_corrections > corrections_before;
            telemetry.finish_round_post(
                core,
                request_id,
                &conversation,
                round,
                post_round_started,
                true,
                recovered,
            );
            if let Some(terminal) = terminal {
                return terminal;
            }
            continue;
        }
        let terminal = execute_workspace_tool_round(
            app,
            core,
            request_id,
            sequence,
            &mut conversation,
            &workspaces,
            tool_state,
            telemetry,
            generated,
            round,
            chat_activity,
        );
        telemetry.finish_round_post(
            core,
            request_id,
            &conversation,
            round,
            post_round_started,
            true,
            false,
        );
        if let Some(terminal) = terminal {
            return terminal;
        }
    }
    plan_pending::tool_limit_terminal(tool_state, MAX_CHAT_TOOL_ROUNDS, &[])
}

#[expect(
    clippy::too_many_arguments,
    reason = "generation admission binds independent trusted request components at one boundary"
)]
pub(super) fn prepare_chat_generation(
    app: &tauri::AppHandle,
    core: &AppCore,
    executable: &Path,
    request_id: &RequestId,
    conversation: &Conversation,
    tools: Vec<PromptToolDefinition>,
    presentation: &RichInputPresentationPolicy,
    chat_activity: &Arc<ChatActivityLease>,
    round: usize,
    orchestration: ToolOrchestrationContext,
    execution_profile: ExecutionProfileDecision,
    sequence: &mut u32,
    settings: ChatGenerationSettings,
    continuation: &app_core::ChatPromptContinuation,
) -> Result<(PreparedChatGeneration, u128), ChatTerminal> {
    if chat_activity.is_cancelled() {
        return Err(ChatTerminal::Cancelled);
    }
    let model_admission_started = Instant::now();
    let output_tokens = core
        .conversation_model(&conversation.id)
        .and_then(|selection| selection.ok_or(AppCoreError::InstalledModelNotFound))
        .and_then(|selection| {
            core.ensure_selected_chat_model_loaded_with_output(
                executable,
                &selection,
                conversation_image_count(conversation) > 0,
                settings.context_tokens,
                settings.extended_output,
            )
        })
        .map_err(|error| {
            trace_prompt_preparation_failure(
                core,
                request_id,
                conversation,
                round,
                "model_admission",
                false,
                &error,
            );
            terminal_error(
                generation_error(error),
                GenerationFailureCategory::PromptPreparation,
            )
        })?;
    let model_admission_ms = model_admission_started.elapsed().as_millis();
    emit_chat_phase(
        app,
        &conversation.id,
        request_id,
        sequence,
        ChatGenerationPhase::PreparingConversationContext,
    );
    if chat_activity.is_cancelled() {
        return Err(ChatTerminal::Cancelled);
    }
    let duplicate_tool_definition = has_duplicate_tool_names(&tools);
    let has_skill = orchestration.has_skill_prompt()
        || tools.iter().any(|tool| tool.name == skills::ACTIVATE_SKILL);
    let prepared = core
        .prepare_chat_prompt_for_activity(
            &request_id.0,
            conversation,
            &OffsetDateTime::now_utc().date().to_string(),
            tools,
            output_tokens,
            orchestration,
            execution_profile,
            presentation,
            chat_activity,
            settings.context_tokens,
            Some(continuation),
        )
        .map_err(|error| {
            if chat_activity.is_cancelled()
                || matches!(
                    error,
                    AppCoreError::Inference(InferenceError::Cancelled)
                        | AppCoreError::Ollama(model_runtime::OllamaError::Cancelled)
                )
            {
                ChatTerminal::Cancelled
            } else {
                trace_prompt_preparation_failure(
                    core,
                    request_id,
                    conversation,
                    round,
                    "prompt_render",
                    duplicate_tool_definition,
                    &error,
                );
                let error = if has_skill && matches!(
                    error, AppCoreError::WorkingContext(agent_core::WorkingContextError::ContextCapacityGap)
                        | AppCoreError::ContextAdmission(agent_core::ContextAdmissionError::ContextLimitExceeded { .. })
                ) {
                    IpcError::payload_too_large("The skill context and chat exceed the available context. Choose a larger context or try again without requesting a skill.")
                } else {
                    generation_error(error)
                };
                terminal_error(error, GenerationFailureCategory::PromptPreparation)
            }
        })?;
    if chat_activity.is_cancelled() {
        return Err(ChatTerminal::Cancelled);
    }
    Ok((prepared, model_admission_ms))
}

fn has_duplicate_tool_names(tools: &[PromptToolDefinition]) -> bool {
    let mut names = BTreeSet::new();
    tools.iter().any(|tool| !names.insert(tool.name.as_str()))
}

#[cfg(any(debug_assertions, test))]
fn prompt_preparation_failure_subtype(
    error: &AppCoreError,
    duplicate_tool_definition: bool,
) -> &'static str {
    if duplicate_tool_definition {
        return "duplicate_tool_definition";
    }
    match error {
        AppCoreError::ModelPrompt(error) => match error.kind() {
            PromptAdapterFailureKind::InvalidHistory => "invalid_history",
            PromptAdapterFailureKind::ToolLimit => "tool_limit",
            PromptAdapterFailureKind::InvalidContent => "invalid_content",
            PromptAdapterFailureKind::InputLimit => "input_limit",
            PromptAdapterFailureKind::OutputLimit => "output_limit",
            PromptAdapterFailureKind::InvalidDate => "invalid_date",
            PromptAdapterFailureKind::InvalidToolDefinition => "invalid_tool_definition",
            PromptAdapterFailureKind::InvalidToolCall => "invalid_tool_call",
            PromptAdapterFailureKind::Serialization => "serialization",
        },
        AppCoreError::ContextAdmission(_) => "context_admission",
        AppCoreError::WorkingContext(agent_core::WorkingContextError::ContextCapacityGap) => {
            "context_capacity_gap"
        }
        AppCoreError::WorkingContext(_) => "working_context",
        AppCoreError::Tokenizer(_) => "tokenizer",
        AppCoreError::InstalledModelNotFound => "installed_model_not_found",
        AppCoreError::InstalledModelInvalid => "installed_model_invalid",
        AppCoreError::VisionProjectorNotInstalled => "vision_projector_not_installed",
        AppCoreError::InvalidInferenceLimits => "invalid_inference_limits",
        AppCoreError::UnsupportedConversationContent => "unsupported_conversation_content",
        #[cfg(unix)]
        AppCoreError::GlimmerPrompt(_) => "glimmer_prompt",
        AppCoreError::AgentSystemInstructions(_) => "agent_system_instructions",
        AppCoreError::Inference(InferenceError::Cancelled) => "cancelled",
        AppCoreError::Inference(_) => "model_load",
        _ => "other",
    }
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
fn trace_prompt_preparation_failure(
    core: &AppCore,
    request_id: &RequestId,
    conversation: &Conversation,
    round: usize,
    stage: &'static str,
    duplicate_tool_definition: bool,
    error: &AppCoreError,
) {
    core.record_development_tool_trace(&serde_json::json!({
        "event": "execution_prompt_preparation_failed",
        "requestId": request_id.0,
        "conversationId": conversation.id.0,
        "round": round,
        "stage": stage,
        "subtype": prompt_preparation_failure_subtype(error, duplicate_tool_definition)
    }));
}

#[cfg(not(debug_assertions))]
#[allow(clippy::too_many_arguments)]
fn trace_prompt_preparation_failure(
    _core: &AppCore,
    _request_id: &RequestId,
    _conversation: &Conversation,
    _round: usize,
    _stage: &'static str,
    _duplicate_tool_definition: bool,
    _error: &AppCoreError,
) {
}

fn is_discovery_call(call: &ParsedToolCall) -> bool {
    matches!(
        call.name.as_str(),
        "filesystem.list"
            | "filesystem.find_paths"
            | "filesystem.collect_evidence"
            | "filesystem.stat"
            | "filesystem.read_text"
            | "filesystem.inspect_image"
            | "filesystem.search"
            | "filesystem.scan"
    )
}

#[cfg(test)]
mod tests;
