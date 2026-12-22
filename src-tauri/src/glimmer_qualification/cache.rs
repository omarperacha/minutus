//! Signed preflight and residency checks against a disposable chat database.

use std::{error::Error, fmt::Write as _, sync::Arc, time::Instant};

use agent_core::{ExecutionProfile, ExecutionProfileDecision, ExecutionWorkKind};
use app_core::{
    AppCore, AppCoreError, RichInputPresentationPolicy, ToolOperationBudget,
    ToolOrchestrationContext, ToolOrchestrationPhase,
};
use ipc_types::{Conversation, ModelSelection, ProjectId};
use model_runtime::{GenerationEvent, GenerationMetrics, ModelKey, qwen4::Qwen4WorkerError};
use serde_json::json;

const NOW: &str = "2026-12-20T01:12:00Z";
const WORD: &str = "cedar";

pub(super) fn exercise(
    core: &AppCore,
    project: &ProjectId,
    selection: &ModelSelection,
    key: &ModelKey,
) -> Result<(), Box<dyn Error>> {
    let mut base = String::new();
    for index in 0..36 {
        writeln!(base, "Record {index:02}: maple, river, stone.")?;
    }
    let prompt = format!("{base}\nReply using only this word: {WORD}");
    let chat = create(core, project, selection, &prompt)?;

    let cold = observe(core, &chat, "cold", 16_384, false)?;
    if !core.catalogue_model_installed(key)? || !core.catalogue_provider_available(key)? {
        return Err("catalogue polling lost Glimmer eligibility".into());
    }
    let repeat = observe(core, &chat, "repeat-after-poll", 16_384, false)?;
    if cold.cached_prompt_tokens != Some(0)
        || repeat.cached_prompt_tokens.unwrap_or(0) < 100
        || cold.prompt_tokens != repeat.prompt_tokens
        || repeat.prompt_evaluation_ns >= cold.prompt_evaluation_ns
    {
        return Err("exact same-conversation repeat failed to reuse the admitted prefix".into());
    }

    let appended =
        core.append_user_message(&chat.id, format!("Again, just say {WORD}"), Vec::new(), NOW)?;
    let suffix = observe(core, &appended, "appended", 16_384, false)?;
    if suffix.cached_prompt_tokens.unwrap_or(0) < 100 {
        return Err("appended prompt missed its stable prefix".into());
    }
    let edited = chat_with_early_edit(&chat)?;
    core.update_conversation(&edited)?;
    let edited_result = observe(core, &edited, "early-edit", 16_384, false)?;
    if edited_result.cached_prompt_tokens >= repeat.cached_prompt_tokens {
        return Err("early edit reused through the changed prompt span".into());
    }

    let other = create(core, project, selection, &prompt)?;
    require_cold(observe(core, &other, "other-chat", 16_384, false)?)?;
    require_cold(observe(core, &other, "context-change", 32_768, false)?)?;
    observe(core, &other, "cancel-output-start", 32_768, true)?;
    require_cold(observe(core, &other, "after-cancel", 32_768, false)?)?;

    if !core.delete_conversation(&other.id)? {
        return Err("could not delete cached fixture conversation".into());
    }
    let stale = core.prepare_chat_prompt_with_tools(
        "deleted-chat",
        &other,
        NOW,
        Vec::new(),
        128,
        orchestration(),
        profile(),
    );
    if !matches!(
        stale,
        Err(AppCoreError::ConversationNotFound | AppCoreError::InstalledModelNotFound)
    ) {
        return Err("deleted conversation retained inference admission".into());
    }
    require_cold(observe(core, &edited, "after-deletion", 32_768, false)?)?;
    println!("{}", json!({"case":"cache-lifecycle", "outcome":"passed"}));
    Ok(())
}

fn create(
    core: &AppCore,
    project: &ProjectId,
    selection: &ModelSelection,
    prompt: &str,
) -> Result<Conversation, AppCoreError> {
    let chat = core.create_project_conversation(project, NOW)?;
    core.set_conversation_model(&chat.id, selection)?;
    core.append_user_message(
        &chat.id,
        "Keep this chat for the archive fixture.".into(),
        Vec::new(),
        NOW,
    )?;
    core.append_assistant_message(&chat.id, None, Vec::new(), "Ready.".into(), NOW)?;
    core.append_user_message(&chat.id, prompt.into(), Vec::new(), NOW)
}

fn chat_with_early_edit(chat: &Conversation) -> Result<Conversation, Box<dyn Error>> {
    let mut edited = chat.clone();
    let text = edited
        .messages
        .last_mut()
        .and_then(|message| message.parts.first_mut());
    let Some(ipc_types::MessagePart::Text { text }) = text else {
        return Err("missing early text fixture".into());
    };
    *text = text.replacen("maple", "birch", 1);
    Ok(edited)
}

fn profile() -> ExecutionProfileDecision {
    ExecutionProfileDecision {
        profile: ExecutionProfile::Latency,
        work: ExecutionWorkKind::FinalResponse,
        policy_version: 1,
        bounded_action: false,
        bulk_arguments: false,
    }
}

fn orchestration() -> ToolOrchestrationContext {
    ToolOrchestrationContext::new(
        ToolOperationBudget::new(1, 1, 0, 1, 0, 1),
        false,
        ToolOrchestrationPhase::WebAnswer,
    )
}

fn require_cold(metrics: GenerationMetrics) -> Result<(), Box<dyn Error>> {
    if metrics.cached_prompt_tokens != Some(0) {
        return Err("expected full prefill after residency changed".into());
    }
    Ok(())
}

fn observe(
    core: &AppCore,
    chat: &Conversation,
    label: &str,
    context: u32,
    cancel: bool,
) -> Result<GenerationMetrics, Box<dyn Error>> {
    let start = Instant::now();
    let activity = Arc::new(core.begin_chat_activity()?);
    let prepared = core.prepare_chat_prompt_for_activity(
        label,
        chat,
        "2026-12-20",
        Vec::new(),
        128,
        orchestration(),
        profile(),
        &RichInputPresentationPolicy::default(),
        &activity,
        Some(context),
        None,
    )?;
    let mut answer = String::new();
    let mut metrics = None;
    let mut first_ms = None;
    let result = core.start_generation_with_assets(
        label,
        prepared.prompt,
        prepared.context_tokens,
        prepared.output_tokens,
        &prepared.binding,
        &prepared.asset_ids,
        |event| match event {
            GenerationEvent::OutputStarted => {
                first_ms = Some(start.elapsed().as_millis());
                if cancel {
                    activity.cancel();
                }
            }
            GenerationEvent::FinalContentDelta { text } => answer.push_str(&text),
            GenerationEvent::Metrics { metrics: observed } => metrics = Some(observed),
            _ => {}
        },
    );
    if cancel {
        if first_ms.is_none()
            || !matches!(
                result,
                Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::Cancelled))
            )
        {
            return Err("cancelled generation did not terminate at its next worker frame".into());
        }
        println!("{}", json!({"case": label, "cancelled": true}));
        return Ok(GenerationMetrics::default());
    }
    result?;
    let metrics = metrics.ok_or("missing native Glimmer metrics")?;
    if answer.trim().to_ascii_lowercase() != WORD {
        return Err(format!("{label}: expected {WORD}, got {answer:?}").into());
    }
    println!(
        "{}",
        json!({"case": label, "answer": answer, "context": context,
        "admitted": prepared.admitted_prompt_tokens, "cached": metrics.cached_prompt_tokens,
        "prefill_ns": metrics.prompt_evaluation_ns, "first_ms": first_ms,
        "decode_ns": metrics.generation_ns, "wall_ms": start.elapsed().as_millis()})
    );
    Ok(metrics)
}
