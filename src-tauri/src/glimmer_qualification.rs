//! Signed Staging smoke test through `AppCore` using only disposable fixtures.
use std::{ffi::OsStr, process::ExitCode};

#[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
mod acquisition;
#[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
mod cache;
#[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
mod switches;

pub(crate) fn dispatch() -> Option<ExitCode> {
    let argument = std::env::args_os().nth(1);
    let switching = argument.as_deref() == Some(OsStr::new("--qualify-glimmer-switches"));
    let soaking = argument.as_deref() == Some(OsStr::new("--qualify-glimmer-soak"));
    let acquiring = argument.as_deref() == Some(OsStr::new("--qualify-glimmer-acquisition"));
    let caching = argument.as_deref() == Some(OsStr::new("--qualify-glimmer-cache"));
    if !switching
        && !soaking
        && !acquiring
        && !caching
        && argument.as_deref() != Some(OsStr::new("--qualify-glimmer-staging"))
    {
        return None;
    }
    #[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
    let result = match if switching || soaking {
        switches::execute(soaking)
    } else if acquiring {
        acquisition::execute()
    } else {
        live::execute(caching)
    } {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Signed Glimmer qualification failed: {error}");
            ExitCode::FAILURE
        }
    };
    #[cfg(not(all(debug_assertions, target_os = "macos", target_arch = "aarch64")))]
    let result = ExitCode::FAILURE;
    Some(result)
}

#[cfg(all(debug_assertions, target_os = "macos", target_arch = "aarch64"))]
mod live {
    use std::{error::Error, fs, path::Path, time::Instant};

    use agent_core::{ExecutionProfile, ExecutionProfileDecision, ExecutionWorkKind};
    use app_core::{
        AppCore, PreparedChatPrompt, ToolOperationBudget, ToolOrchestrationContext,
        ToolOrchestrationPhase,
    };
    use ipc_types::{AssetId, ModelSelection, ProjectId};
    use model_runtime::{
        GenerationBinding, GenerationEvent, InferenceProviderKind, PromptContent, PromptMessage,
        PromptRenderRequest, PromptToolCall, PromptToolDefinition, ReasoningStrength,
        glimmer_native,
    };
    use serde_json::{Value, json};

    const NOW: &str = "2026-12-20T01:12:00Z";
    const DATE: &str = "2026-12-20";

    pub(super) fn execute(caching: bool) -> Result<(), Box<dyn Error>> {
        // A sandboxed process starts in its container Data directory. Do not
        // read a live project or share the normal application database.
        let fixtures = std::env::current_dir()?
            .join("tmp/glm002-fixtures")
            .canonicalize()?;
        let state = tempfile::Builder::new()
            .prefix("qualification-")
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
        let _ = core.set_diagnostic_logging(true, NOW)?;
        let model = core
            .model_catalogue()
            .models()
            .iter()
            .find(|model| model.key().id() == glimmer_native::MODEL_ID)
            .ok_or("signed Staging worker was not admitted")?;
        println!("Qualification state: {}", state.path().display());
        let selection = ModelSelection {
            model_id: model.key().id().into(),
            model_version: model.key().version().into(),
        };
        for artifact in model.required_artifacts() {
            core.register_catalogue_module(
                model.key(),
                artifact.key().id(),
                &fixtures.join(artifact.file_name()),
                |_, _| {},
            )?;
        }
        let project = core.create_project("Glimmer Staging fixture", NOW)?;
        if caching {
            let result = super::cache::exercise(&core, &project.id, &selection, model.key());
            let shutdown = core.shutdown();
            result?;
            return Ok(shutdown?);
        }
        let result = run_profile_smoke(
            &core,
            &project.id,
            &selection,
            model,
            &fixtures,
            state.path(),
        );
        let shutdown = core.shutdown();
        result?;
        Ok(shutdown?)
    }

    fn run_profile_smoke(
        core: &AppCore,
        project: &ProjectId,
        selection: &ModelSelection,
        model: &model_runtime::ModelManifest,
        fixtures: &Path,
        state: &Path,
    ) -> Result<(), Box<dyn Error>> {
        let draft = model
            .companions()
            .iter()
            .find(|item| item.kind() == model_runtime::CompanionKind::DraftModel)
            .ok_or("missing matching draft")?
            .artifact();
        check_unavailable_draft(core, model, draft, fixtures)?;
        let (answer, binding) = reply(
            core,
            project,
            selection,
            "glm002-target",
            "Reply with exactly this word: cedar",
            Vec::new(),
        )?;
        if answer.trim() != "cedar" || !binding.provider_version().ends_with(":target-only") {
            return Err("target-only control failed".into());
        }
        core.register_catalogue_module(
            model.key(),
            draft.key().id(),
            &fixtures.join(draft.file_name()),
            |_, _| {},
        )?;
        let (answer, binding) = reply(
            core,
            project,
            selection,
            "glm002-auto",
            "Reply with exactly this word: cedar",
            Vec::new(),
        )?;
        if answer.trim() != "cedar" || !binding.provider_version().ends_with(draft.sha256()) {
            return Err("installed draft was not automatically selected".into());
        }
        let asset = core.import_image(&fs::read(fixtures.join("status.png"))?, NOW)?;
        let (answer, _) = reply(
            core,
            project,
            selection,
            "glm002-vision",
            "Read the status and reason shown in this screenshot.",
            vec![asset.id],
        )?;
        if !answer.contains("BLOCKED")
            || !answer
                .to_ascii_lowercase()
                .contains("awaiting design approval")
        {
            return Err("vision fixture failed".into());
        }
        let answer = tool_round_trip(core, &binding)?;
        println!(
            "{}",
            json!({"case":"glm002-tool-replay","answer":answer,"draftEvidence":draft_events(state)?})
        );
        Ok(())
    }

    fn check_unavailable_draft(
        core: &AppCore,
        model: &model_runtime::ModelManifest,
        draft: &model_runtime::ModelArtifact,
        fixtures: &Path,
    ) -> Result<(), Box<dyn Error>> {
        let id = draft.key().id();
        let wrong_file = fixtures.join(model.artifact().file_name());
        let cancellation = model_runtime::DownloadCancellation::new();
        cancellation.cancel();
        if !matches!(
            core.register_catalogue_module(model.key(), id, &wrong_file, |_, _| {}),
            Err(app_core::AppCoreError::ExternalModel(
                model_runtime::ExternalModelError::Mismatch(_)
            ))
        ) || !matches!(
            core.download_catalogue_module(model.key(), id, &cancellation, |_| {}),
            Err(app_core::AppCoreError::ModelDownload(
                model_runtime::DownloadError::Cancelled
            ))
        ) || !core.catalogue_model_installed(model.key())?
            || core.catalogue_companion_installed_by_id(model.key(), id)?
        {
            return Err("invalid or cancelled optional draft changed target eligibility".into());
        }
        println!(
            "{}",
            json!({"case":"invalid-or-cancelled-draft", "outcome":"passed"})
        );
        Ok(())
    }

    fn reply(
        core: &AppCore,
        project: &ProjectId,
        selection: &ModelSelection,
        label: &str,
        text: &str,
        assets: Vec<AssetId>,
    ) -> Result<(String, GenerationBinding), Box<dyn Error>> {
        let start = Instant::now();
        let conversation = core.create_project_conversation(project, NOW)?;
        core.set_conversation_model(&conversation.id, selection)?;
        let conversation = core.append_user_message(&conversation.id, text.into(), assets, NOW)?;
        let prepared = core.prepare_chat_prompt_with_tools(
            label,
            &conversation,
            DATE,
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
        )?;
        if prepared.binding.provider() != InferenceProviderKind::GlimmerWorker {
            return Err("unexpected provider".into());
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
        if !completed {
            return Err("generation did not complete".into());
        }
        println!(
            "{}",
            json!({
                "case":label, "answer":answer, "tokens":prepared.admitted_prompt_tokens,
                "draftProfile":!prepared.binding.provider_version().ends_with(":target-only"),
                "seconds":start.elapsed().as_secs_f64(),
            })
        );
        Ok((answer, prepared.binding))
    }

    fn tool_round_trip(
        core: &AppCore,
        binding: &GenerationBinding,
    ) -> Result<String, Box<dyn Error>> {
        let mut prompt = PromptRenderRequest {
            messages: vec![PromptMessage::User { content: vec![PromptContent::Text(
                "Use lookup_fixture with record_id set to A17. Then tell me its recorded colour.".into(),
            )] }],
            tools: vec![PromptToolDefinition {
                name: "lookup_fixture".into(), description: "Returns one synthetic fixture record by ID.".into(),
                parameters: json!({"type":"object","properties":{"record_id":{"type":"string"}},"required":["record_id"]}),
            }],
            historical_tool_names: Vec::new(),
            current_date: DATE.to_owned(),
            reasoning_strength: ReasoningStrength::Low,
            add_generation_prompt: true,
        };
        let mut calls = Vec::new();
        core.start_generation_with_assets(
            "glm002-tool",
            PreparedChatPrompt::Glimmer15(app_core::GlimmerPrompt::isolated(prompt.clone())),
            32768,
            384,
            binding,
            &[],
            |event| {
                if let GenerationEvent::ToolCall { call } = event {
                    calls.push(call);
                }
            },
        )?;
        let [call] = calls.as_slice() else {
            return Err("expected one structured fixture call".into());
        };
        if call.name != "lookup_fixture" || call.arguments.get("record_id") != Some(&json!("A17")) {
            return Err("wrong structured fixture arguments".into());
        }
        prompt.messages.extend([
            PromptMessage::Assistant {
                reasoning: None,
                content: Vec::new(),
                tool_calls: vec![PromptToolCall {
                    call_id: call.call_id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                }],
            },
            PromptMessage::Tool {
                call_id: call.call_id.clone(),
                content: vec![PromptContent::Json(
                    json!({"record_id":"A17","colour":"violet"}),
                )],
            },
        ]);
        let mut answer = String::new();
        core.start_generation_with_assets(
            "glm002-tool-replay",
            PreparedChatPrompt::Glimmer15(app_core::GlimmerPrompt::isolated(prompt)),
            32768,
            384,
            binding,
            &[],
            |event| {
                if let GenerationEvent::FinalContentDelta { text } = event {
                    answer.push_str(&text);
                }
            },
        )?;
        if !answer.to_ascii_lowercase().contains("violet") {
            return Err("tool result was not used by the model".into());
        }
        Ok(answer)
    }

    fn draft_events(state: &Path) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut accepted = Vec::new();
        for entry in fs::read_dir(state.join("diagnostics"))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                for line in fs::read_to_string(entry.path())?.lines() {
                    if let Ok(value) = serde_json::from_str::<Value>(line)
                        && value["data"]["event"] == "glimmer_draft_completed"
                    {
                        accepted.push(value["data"].clone());
                    }
                }
            }
        }
        if !accepted
            .iter()
            .any(|event| event["enabled"] == false && event["accepted"] == 0)
            || !accepted.iter().any(|event| {
                event["enabled"] == true
                    && event["accepted"].as_u64().is_some_and(|value| value > 0)
            })
        {
            return Err(format!("missing native draft-use evidence: {accepted:?}").into());
        }
        Ok(accepted)
    }
}
