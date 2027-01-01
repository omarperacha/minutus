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
        conversation: None,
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
    assert!(matches!(
        service.native_admission(),
        Err(AppCoreError::Qwen4Worker(
            Qwen4WorkerError::UnconfirmedRetirement
        ))
    ));
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn app_with_resident_worker(
    root: &std::path::Path,
) -> Result<(AppCore, NativeCacheScope, ModelKey), Box<dyn Error>> {
    use model_runtime::qwen4::open_registered_file;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        time::UNIX_EPOCH,
    };

    let executable = root.join("worker");
    let body = "#!/bin/sh\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n\
        read -r unused\n";
    fs::write(&executable, body)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    let executable = PinnedQwen4Worker::new(executable, format!("{:x}", Sha256::digest(body)))?;
    let weights = root.join("weights");
    fs::write(&weights, b"worker pipe fixture")?;
    let metadata = weights.metadata()?;
    let modified = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .to_string();
    let identity = format!(
        "{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec()
    );
    let file = || open_registered_file(&weights, metadata.len(), &modified, &identity);
    let files = [file()?, file()?, file()?, file()?];
    let cancellation = DownloadCancellation::new();
    let mut worker = executable.start(
        &files,
        &cancellation,
        Qwen4WorkerMode::CachedInference(32768),
    )?;
    assert!(worker.is_running());
    let mut app = AppCore::initialize(root.join("app"))?.with_qwen4_worker(executable.clone());
    let ollama = root.join("ollama");
    fs::write(&ollama, "#!/bin/sh\nexit 23\n")?;
    fs::set_permissions(&ollama, fs::Permissions::from_mode(0o700))?;
    let store = root.join("ollama-models");
    let service = crate::models::ollama_service::OllamaService::bundled(
        model_runtime::OllamaProvider::new(model_runtime::OllamaProviderConfig::default())?,
        model_runtime::OllamaSidecar::new(),
        model_runtime::OllamaSidecarConfig::new(ollama, &store),
    );
    app.ollama_shutdown = service.shutdown_handle();
    app.ollama_service = Mutex::new(service);
    app.ollama_models_directory = Some(store);
    let key = app
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.multipart().is_some())
        .ok_or("Qwen4 profile not present")?
        .key()
        .clone();
    let date = "2026-12-14T00:00:00Z";
    let project = app.create_project("Qwen4 fixture", date)?;
    let conversation = app.create_project_conversation(&project.id, date)?;
    let scope = NativeCacheScope {
        conversation: conversation.id,
        project: conversation.project_id,
    };
    *app.qwen4
        .resident
        .lock()
        .map_err(|_| "resident lock poisoned")? = Some(NativeResident::Qwen4(Resident {
        worker,
        files,
        cancellation,
        key: key.clone(),
        worker_sha256: executable.sha256().into(),
        context: 32768,
        scope: scope.clone(),
    }));
    Ok((app, scope, key))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn catalogue_polling_preserves_the_worker_until_legacy_admission() -> Result<(), Box<dyn Error>> {
    let fixture = tempfile::tempdir()?;
    let (app, _, _) = app_with_resident_worker(&fixture.path().canonicalize()?)?;
    for model in app
        .model_catalogue()
        .models()
        .iter()
        .filter(|model| model.backend() == model_runtime::InferenceBackend::Ollama)
    {
        assert!(app.catalogue_provider_available(model.key())?);
        assert!(!app.catalogue_model_installed(model.key())?);
        for companion in model.companions() {
            assert!(!app.catalogue_companion_installed_by_id(
                model.key(),
                companion.artifact().key().id()
            )?);
        }
    }
    let model = app
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.key().id() == "qwen/qwen3.8-27b")
        .ok_or("Qwen3.8 profile not present")?;
    let store = app.ollama_models_directory.as_deref().ok_or("no store")?;
    std::fs::create_dir_all(store)?;
    model_runtime::register_external_qwen_metadata(store, model)?;
    assert!(app.catalogue_model_installed(model.key())?);
    assert_eq!(
        app.managed_ollama_status_for_test()?,
        Some(model_runtime::OllamaSidecarStatus::Stopped)
    );
    assert!(
        app.qwen4
            .resident
            .lock()
            .map_err(|_| "resident lock poisoned")?
            .is_some()
    );
    let _legacy = app.qwen4.legacy_admission()?;
    assert!(
        app.qwen4
            .resident
            .lock()
            .map_err(|_| "resident lock poisoned")?
            .is_none()
    );
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn deleting_a_conversation_during_admission_evicts_its_worker_and_rejects_the_pass()
-> Result<(), Box<dyn Error>> {
    let fixture = tempfile::tempdir()?;
    let (app, deleted, key) = app_with_resident_worker(&fixture.path().canonicalize()?)?;
    let stale_snapshot = app
        .conversation(&deleted.conversation)?
        .ok_or("missing conversation fixture")?;
    let native_starting = app
        .qwen4
        .residency
        .try_write()
        .map_err(|_| "fixture residency is busy")?;
    assert!(
        app.qwen4
            .active
            .lock()
            .map_err(|_| "active lock poisoned")?
            .is_none()
    );
    assert!(app.delete_conversation(&deleted.conversation)?);
    assert!(matches!(
        app.update_conversation(&stale_snapshot),
        Err(AppCoreError::ConversationNotFound)
    ));
    assert!(
        app.qwen4
            .resident
            .lock()
            .map_err(|_| "resident lock poisoned")?
            .is_none()
    );
    drop(native_starting);
    let result = app.with_active_qwen4_worker(
        &key,
        NativeChatRequest {
            id: "stale-pass",
            activity: None,
            cache: Some(&deleted),
        },
        (None, None),
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
        |_, _| Ok(()),
    );
    assert!(matches!(result, Err(AppCoreError::ConversationNotFound)));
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
            NativeChatRequest::isolated("request", activity),
            (None, None),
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
        complete_worker_request(terminal, &cancel, Some(&stop)),
        terminal
    );

    stop.store(true, Ordering::Release);
    assert_eq!(
        complete_worker_request(terminal, &cancel, Some(&stop)),
        Err(Qwen4WorkerError::Cancelled)
    );
    cancel.cancel();
    assert_eq!(
        complete_worker_request(terminal, &cancel, None),
        Err(Qwen4WorkerError::Cancelled)
    );
    let parser_error = Err::<Qwen4Finish, _>(Qwen4WorkerError::InvalidResponse);
    assert_eq!(
        complete_worker_request(parser_error, &cancel, None),
        parser_error
    );
}
