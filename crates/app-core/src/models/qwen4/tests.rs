use std::error::Error;

use super::*;
use ipc_types::ModelSelection;

#[test]
fn legacy_routes_cannot_select_or_prepare_qwen4() -> Result<(), Box<dyn Error>> {
    let temporary = tempfile::tempdir()?;
    let app = AppCore::initialize(temporary.path())?;
    let model = app
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.multipart().is_some())
        .ok_or("Qwen4 profile not present")?;
    let selection = ModelSelection {
        model_id: model.key().id().into(),
        model_version: model.key().version().into(),
    };
    assert!(matches!(
        app.validated_chat_selection(&selection),
        Err(AppCoreError::UnsupportedConversationContent)
    ));
    assert!(matches!(
        app.ensure_glimmer_ollama_model(model),
        Err(AppCoreError::UnsupportedConversationContent)
    ));
    assert!(matches!(
        app.prepare_external_runtime_references(model),
        Err(AppCoreError::UnsupportedConversationContent)
    ));
    let legacy_binding = model_runtime::GenerationBinding::qwen_ollama(
        model.key().id(),
        model.key().version(),
        model.artifact().sha256(),
        model.backend_compatibility_version(),
        model.capabilities().clone(),
    );
    let legacy_prompt = crate::PreparedChatPrompt::Qwen(model_runtime::PromptRenderRequest {
        messages: Vec::new(),
        tools: Vec::new(),
        historical_tool_names: Vec::new(),
        current_date: "2026-12-07".to_owned(),
        reasoning_strength: model_runtime::ReasoningStrength::Low,
        add_generation_prompt: true,
    });
    assert!(matches!(
        app.start_generation_with_assets(
            "fixture",
            legacy_prompt,
            32768,
            64,
            &legacy_binding,
            &[],
            |_| {}
        ),
        Err(AppCoreError::UnsupportedConversationContent)
    ));
    assert!(matches!(
        app.generate_admitted_qwen4(model.key(), "fixture", &[1], 1, |_| {}),
        Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::Unavailable))
    ));
    Ok(())
}

#[test]
fn exclusive_residency_and_generation_specific_cancellation_are_enforced()
-> Result<(), Box<dyn Error>> {
    let service = Qwen4Service::default();
    let legacy = service.legacy_admission()?;
    assert!(service.residency.try_write().is_err());
    drop(legacy);
    let native = service
        .residency
        .try_write()
        .map_err(|_| "fixture residency is busy")?;
    assert!(matches!(
        service.legacy_admission(),
        Err(AppCoreError::ForegroundActivityBusy)
    ));
    let cancel = DownloadCancellation::new();
    *service.active.lock().map_err(|_| "poisoned fixture")? = Some(ActiveRequest {
        id: "current".into(),
        cancel: cancel.clone(),
    });
    assert!(!service.cancel(Some("previous"))?);
    assert!(!cancel.is_cancelled());
    assert!(service.cancel(Some("current"))?);
    assert!(cancel.is_cancelled());
    drop(native);
    service.unconfirmed.store(true, Ordering::Release);
    assert!(matches!(
        service.legacy_admission(),
        Err(AppCoreError::Qwen4Worker(
            Qwen4WorkerError::UnconfirmedRetirement
        ))
    ));
    Ok(())
}

#[test]
fn native_passes_reuse_the_desktop_lease_and_observe_stop_between_workers()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let app = AppCore::initialize(directory.path().join("app"))?;
    let other = AppCore::initialize(directory.path().join("other"))?;
    let key = app
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.multipart().is_some())
        .ok_or("Qwen4 profile not present")?
        .key()
        .clone();
    let activity = app.begin_chat_activity()?;
    let foreign = other.begin_chat_activity()?;
    let tokens = [1];
    let execute = |activity| {
        app.with_active_qwen4_worker(
            &key,
            ("request", activity),
            None,
            Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
            |worker, cancel| worker.generate(&tokens, 1, cancel, |_| {}),
        )
    };
    // With no configured executable, reaching Unavailable proves that the
    // existing desktop admission passed the foreground gate.
    assert!(matches!(
        execute(Some(&activity)),
        Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::Unavailable))
    ));
    assert!(matches!(
        execute(None),
        Err(AppCoreError::ForegroundActivityBusy)
    ));
    assert!(matches!(
        execute(Some(&foreign)),
        Err(AppCoreError::ForegroundActivityBusy)
    ));

    let local_stop = activity.worker_cancellation();
    local_stop.cancel();
    assert!(!activity.is_cancelled());
    let next_worker = activity.worker_cancellation();
    assert!(!app.qwen4.cancel(Some("request"))?);
    activity.cancel();
    assert!(next_worker.is_cancelled());
    assert!(matches!(
        execute(Some(&activity)),
        Err(AppCoreError::Qwen4Worker(Qwen4WorkerError::Cancelled))
    ));
    assert!(app.begin_chat_activity().is_err());
    Ok(())
}

#[test]
fn successful_terminal_observes_cancellation_after_worker_retirement() {
    let cancel = DownloadCancellation::new();
    let stop = AtomicBool::new(false);
    let terminal = Ok(Qwen4Finish::EndOfGeneration);
    assert_eq!(
        complete_retired_request(terminal, &cancel, Some(&stop)),
        terminal
    );

    stop.store(true, Ordering::Release);
    assert_eq!(
        complete_retired_request(terminal, &cancel, Some(&stop)),
        Err(Qwen4WorkerError::Cancelled)
    );
    cancel.cancel();
    assert_eq!(
        complete_retired_request(terminal, &cancel, None),
        Err(Qwen4WorkerError::Cancelled)
    );
    let parser_error = Err::<Qwen4Finish, _>(Qwen4WorkerError::InvalidResponse);
    assert_eq!(
        complete_retired_request(parser_error, &cancel, None),
        parser_error
    );
}
