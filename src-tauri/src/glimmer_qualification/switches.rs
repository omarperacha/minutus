//! Exercise the same switch admission and commit used by the desktop command.
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use agent_core::{ExecutionProfile, ExecutionProfileDecision, ExecutionWorkKind};
use app_core::{
    AppCore, AppCoreError, ToolOperationBudget, ToolOrchestrationContext, ToolOrchestrationPhase,
};
use ipc_types::{ConversationId, ModelSelection};
use model_runtime::{GenerationEvent, InferenceError, InferenceProviderKind, glimmer_native};
use serde_json::json;

const NOW: &str = "2026-12-20T03:00:00Z";

struct FixtureModel {
    selection: ModelSelection,
    key: model_runtime::ModelKey,
    required_id: String,
    required_file: PathBuf,
    provider: InferenceProviderKind,
}

pub(super) fn execute(soak: bool) -> Result<(), Box<dyn Error>> {
    let fixtures = std::env::current_dir()?
        .join("tmp/glm002-switch-fixtures")
        .canonicalize()?;
    let state = tempfile::Builder::new()
        .prefix("switches-")
        .tempdir_in(&fixtures)?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let bin = executable
        .parent()
        .ok_or("missing bundle executable directory")?;
    let tokenizer = bin.join("zeta-tokenizer");
    let core = AppCore::initialize_with_guarded_bundled_ollama(
        state.path(),
        bin.join("../Resources/ollama-runtime/ollama"),
        &tokenizer,
        &executable,
    )?;
    let core = crate::model_file_access::configure(core, &executable)?;
    let glimmer = install(
        &core,
        &fixtures,
        glimmer_native::MODEL_ID,
        InferenceProviderKind::GlimmerWorker,
    )?;
    let qwen4 = install(
        &core,
        &fixtures,
        "qwen/qwen4-35b-a3b",
        InferenceProviderKind::Qwen4Worker,
    )?;
    let qwen38 = install(
        &core,
        &fixtures,
        "qwen/qwen3.8-27b",
        InferenceProviderKind::Ollama,
    )?;
    let project = core.create_project("Glimmer switching fixture", NOW)?;
    if soak {
        let result = run_soak(&core, &tokenizer, &project.id, [&glimmer, &qwen4, &qwen38]);
        let shutdown = core.shutdown();
        result?;
        return Ok(shutdown?);
    }
    let chat = core.create_project_conversation(&project.id, NOW)?;
    core.set_conversation_model(&chat.id, &glimmer.selection)?;
    let baseline = reply(&core, &chat.id, &glimmer, "glm002-switch-baseline", "maple")?;
    println!(
        "{}",
        json!({"case":"glm002-switch-baseline", "answer":baseline, "provider":"glimmer_worker"})
    );
    let mut previous = &glimmer;
    for (index, (target, word)) in [
        (&qwen4, "birch"),
        (&glimmer, "alder"),
        (&qwen38, "willow"),
        (&glimmer, "cedar"),
    ]
    .into_iter()
    .enumerate()
    {
        exercise_switch(&core, &tokenizer, &chat.id, (previous, target), index, word)?;
        previous = target;
    }
    core.shutdown()?;
    println!(
        "{}",
        json!({"case":"glm002-switches", "outcome":"passed", "successful":4,
                           "missingFileRejected":4, "activeCancellation":4})
    );
    Ok(())
}

fn run_soak(
    core: &AppCore,
    executable: &Path,
    project: &ipc_types::ProjectId,
    [glimmer, qwen4, qwen38]: [&FixtureModel; 3],
) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let mut cycle = 0;
    println!("{}", json!({"case":"glm004-soak-start", "seconds":1800}));
    while start.elapsed() < Duration::from_mins(30) {
        let chat = core.create_project_conversation(project, NOW)?;
        core.set_conversation_model(&chat.id, &glimmer.selection)?;
        let marker = format!("soak-{cycle}");
        reply(
            core,
            &chat.id,
            glimmer,
            &format!("{marker}-initial"),
            "maple",
        )?;
        let mut previous = glimmer;
        for (position, (target, word)) in [
            (qwen4, "birch"),
            (glimmer, "alder"),
            (qwen38, "willow"),
            (glimmer, "cedar"),
        ]
        .into_iter()
        .enumerate()
        {
            let label = format!("{marker}-{position}");
            cancelled_switch(
                core,
                executable,
                &chat.id,
                target,
                &format!("{label}-cancel"),
            )?;
            assert_selection(core, &chat.id, &previous.selection)?;
            if !attempt_switch(core, executable, &chat.id, &target.selection, &label)? {
                return Err("soak did not switch to the intended provider".into());
            }
            assert_selection(core, &chat.id, &target.selection)?;
            reply(core, &chat.id, target, &label, word)?;
            println!(
                "{}",
                json!({"case":label,"target":target.selection.model_id,
                "cancelledSwitchRetainedSelection":true,"elapsedSeconds":start.elapsed().as_secs_f64()})
            );
            previous = target;
        }
        cycle += 1;
    }
    println!(
        "{}",
        json!({"case":"glm004-soak", "outcome":"passed", "cycles":cycle,
        "elapsedSeconds":start.elapsed().as_secs_f64()})
    );
    Ok(())
}

fn install(
    core: &AppCore,
    fixtures: &Path,
    id: &str,
    provider: InferenceProviderKind,
) -> Result<FixtureModel, Box<dyn Error>> {
    let model = core
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.key().id() == id)
        .ok_or("missing Staging catalogue model")?;
    for artifact in model.artifacts() {
        core.register_catalogue_module(
            model.key(),
            artifact.key().id(),
            &fixtures.join(artifact.file_name()),
            |_, _| {},
        )?;
    }
    println!("{}", json!({"case":"registered","model":id}));
    let required = model
        .required_artifacts()
        .min_by_key(|artifact| artifact.installed_bytes())
        .ok_or("missing required fixture module")?;
    Ok(FixtureModel {
        selection: ModelSelection {
            model_id: id.into(),
            model_version: model.key().version().into(),
        },
        key: model.key().clone(),
        required_id: required.key().id().into(),
        required_file: fixtures.join(required.file_name()),
        provider,
    })
}

fn exercise_switch(
    core: &AppCore,
    executable: &Path,
    chat: &ConversationId,
    (previous, target): (&FixtureModel, &FixtureModel),
    index: usize,
    word: &str,
) -> Result<(), Box<dyn Error>> {
    let label = format!("glm002-switch-{index}");
    let moved = target
        .required_file
        .with_extension("temporarily-unavailable");
    if moved.exists() {
        return Err("fixture already has a temporarily unavailable file".into());
    }
    fs::rename(&target.required_file, &moved)?;
    let failed = attempt_switch(
        core,
        executable,
        chat,
        &target.selection,
        &format!("{label}-missing"),
    );
    fs::rename(moved, &target.required_file)?;
    if !matches!(
        failed,
        Err(AppCoreError::ExternalModel(_) | AppCoreError::InstalledModelNotFound)
    ) {
        return Err(format!("{label}: expected missing-file rejection, got {failed:?}").into());
    }
    assert_selection(core, chat, &previous.selection)?;
    // Renaming a fixture changes the verified file stamp. Re-admit the
    // restored module before testing a different failure mode.
    core.register_catalogue_module(
        &target.key,
        &target.required_id,
        &target.required_file,
        |_, _| {},
    )?;
    cancelled_switch(core, executable, chat, target, &format!("{label}-cancel"))?;
    assert_selection(core, chat, &previous.selection)?;

    let start = Instant::now();
    if !attempt_switch(core, executable, chat, &target.selection, &label)? {
        return Err(format!("{label}: a new binding was not committed").into());
    }
    assert_selection(core, chat, &target.selection)?;
    let activated = start.elapsed().as_secs_f64();
    let answer = reply(core, chat, target, &label, word)?;
    println!(
        "{}",
        json!({
            "case":label, "from":previous.selection.model_id, "to":target.selection.model_id,
            "missingFileRejected":true, "activeCancellationRetainedSelection":true,
            "activationSeconds":activated, "answer":answer,
            "provider": target.provider.diagnostic_name(),
        })
    );
    Ok(())
}

fn attempt_switch(
    core: &AppCore,
    executable: &Path,
    chat: &ConversationId,
    selection: &ModelSelection,
    request_id: &str,
) -> Result<bool, AppCoreError> {
    let activity = core.begin_chat_activity()?;
    core.activate_conversation_model(executable, chat, selection, request_id, &activity)
}

fn cancelled_switch(
    core: &AppCore,
    executable: &Path,
    chat: &ConversationId,
    target: &FixtureModel,
    request_id: &str,
) -> Result<(), Box<dyn Error>> {
    thread::scope(|scope| {
        let activation =
            scope.spawn(|| attempt_switch(core, executable, chat, &target.selection, request_id));
        let deadline = Instant::now() + Duration::from_secs(15);
        if target.provider != InferenceProviderKind::Ollama {
            thread::sleep(Duration::from_millis(75));
        }
        let mut observed = false;
        while !activation.is_finished() && Instant::now() < deadline {
            if core.stop_generation(request_id)? {
                observed = true;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let result = activation.join().map_err(|_| "switch thread panicked")?;
        if !observed
            || !matches!(
                result,
                Err(AppCoreError::Inference(InferenceError::Cancelled))
            )
        {
            return Err(
                format!("{request_id}: expected active cancellation, got {result:?}").into(),
            );
        }
        Ok(())
    })
}

fn assert_selection(
    core: &AppCore,
    chat: &ConversationId,
    selected: &ModelSelection,
) -> Result<(), Box<dyn Error>> {
    if core.conversation_model(chat)?.as_ref() != Some(selected) {
        return Err("the stored conversation selection changed unexpectedly".into());
    }
    Ok(())
}

fn reply(
    core: &AppCore,
    chat: &ConversationId,
    target: &FixtureModel,
    label: &str,
    word: &str,
) -> Result<String, Box<dyn Error>> {
    let chat = core.append_user_message(
        chat,
        format!("For this message, reply with exactly this word: {word}"),
        Vec::new(),
        NOW,
    )?;
    let activity = Arc::new(core.begin_chat_activity()?);
    let prepared = core.prepare_chat_prompt_for_activity(
        label,
        &chat,
        "2026-12-20",
        Vec::new(),
        384,
        ToolOrchestrationContext::new(
            ToolOperationBudget::new(1, 1, 0, 1, 0, 1),
            false,
            ToolOrchestrationPhase::WebAnswer,
        ),
        ExecutionProfileDecision {
            profile: ExecutionProfile::Latency,
            work: ExecutionWorkKind::FinalResponse,
            policy_version: 1,
            bounded_action: false,
            bulk_arguments: false,
        },
        &app_core::RichInputPresentationPolicy::default(),
        &activity,
        None,
        None,
    )?;
    if prepared.binding.provider() != target.provider
        || prepared.binding.model_id() != target.selection.model_id
        || prepared.binding.model_version() != target.selection.model_version
    {
        return Err("generation bound to the wrong target release or provider".into());
    }
    let mut answer = String::new();
    let mut completed = false;
    core.start_generation_with_assets(
        label,
        prepared.prompt,
        prepared.context_tokens,
        prepared.output_tokens,
        &prepared.binding,
        &prepared.asset_ids,
        |event| match event {
            GenerationEvent::FinalContentDelta { text } => answer.push_str(&text),
            GenerationEvent::Completed { .. } => completed = true,
            _ => {}
        },
    )?;
    if !completed || answer.trim() != word {
        return Err(format!(
            "{label}: wrong generation outcome, expected {word:?}, got {answer:?}"
        )
        .into());
    }
    core.append_assistant_message(&chat.id, None, Vec::new(), answer.clone(), NOW)?;
    Ok(answer)
}
