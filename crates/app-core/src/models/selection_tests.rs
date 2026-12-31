use super::lifecycle::{decode_default_model, resolve_new_conversation_selection};
use ipc_types::ModelSelection;

#[test]
fn legacy_qwen38_default_can_follow_the_recommendation_but_explicit_choices_stay_pinned()
-> Result<(), Box<dyn std::error::Error>> {
    let qwen38 = ModelSelection {
        model_id: "qwen/qwen3.8-27b".into(),
        model_version: "gguf".into(),
    };
    let explicit = serde_json::json!({"explicitModel": qwen38});
    assert_eq!(
        decode_default_model(&serde_json::to_string(&qwen38)?)?,
        None
    );
    assert_eq!(decode_default_model(&explicit.to_string())?, Some(qwen38));
    Ok(())
}

#[test]
fn installed_platform_preference_never_overwrites_an_explicit_choice() {
    let gguf = ModelSelection {
        model_id: "qwen/qwen3.8-27b".to_owned(),
        model_version: "gguf".to_owned(),
    };
    let mlx = ModelSelection {
        model_id: "qwen/qwen3.8-27b-mlx".to_owned(),
        model_version: "mlx".to_owned(),
    };
    let qwen4 = ModelSelection {
        model_id: "qwen/qwen4-35b-a3b".to_owned(),
        model_version: "qwen4".to_owned(),
    };
    let candidates = vec![
        (gguf.clone(), true),
        (mlx.clone(), true),
        (qwen4.clone(), true),
    ];
    let preferred = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &qwen4
    } else {
        &gguf
    };
    assert_eq!(
        resolve_new_conversation_selection(None, &candidates).as_ref(),
        Some(preferred)
    );
    assert_eq!(
        resolve_new_conversation_selection(Some(&gguf), &candidates),
        Some(gguf.clone())
    );
    assert_eq!(
        resolve_new_conversation_selection(Some(&mlx), &candidates),
        Some(mlx.clone())
    );
    // Normal-mode candidates exclude MLX, even when its preference is saved.
    assert_eq!(
        resolve_new_conversation_selection(Some(&mlx), &[(gguf.clone(), true)]),
        Some(gguf.clone())
    );
    assert_eq!(
        resolve_new_conversation_selection(
            None,
            &[(gguf.clone(), true), (mlx, true), (qwen4, false)]
        ),
        Some(gguf)
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn installed_inkling_setup_cannot_replace_chat_binding_or_checkpoints()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::AppCoreError;
    use agent_core::{
        RichEvidenceCheckpoint, RichEvidenceSource, SemanticCompactionCheckpoint,
        UntrustedWorkingContextSummary,
    };
    const NOW: &str = "2026-12-28T18:00:00Z";
    let root = tempfile::tempdir()?;
    let (app, inkling) = installed_inkling_fixture(root.path())?;

    let project = app.create_project("Existing chat", NOW)?;
    let chat = app.create_project_conversation(&project.id, NOW)?;
    let previous = ModelSelection {
        model_id: "qwen/qwen3.8-27b".into(),
        model_version: "previous-release".into(),
    };
    let semantic = SemanticCompactionCheckpoint::new(
        &chat.id.0,
        &project.id.0,
        1,
        "message-1",
        "a".repeat(64),
        "b".repeat(64),
        1,
        "c".repeat(64),
        UntrustedWorkingContextSummary::new(
            "Keep the original request",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )?,
        NOW,
    )?;
    let rich = RichEvidenceCheckpoint::new(
        &chat.id.0,
        &project.id.0,
        1,
        "message-1",
        "a".repeat(64),
        "b".repeat(64),
        1,
        "c".repeat(64),
        vec![RichEvidenceSource::new("asset-1", "d".repeat(64))?],
        "The fixture has a red square.",
        NOW,
    )?;
    app.with_storage(|store| {
        store.set_conversation_model(&chat.id, &previous)?;
        store.save_semantic_compaction_checkpoint(&semantic)?;
        store.save_rich_evidence_checkpoint(&rich)
    })?;

    let activity = app.begin_chat_activity()?;
    let result = app.activate_conversation_model(
        &root.path().join("unavailable-worker"),
        &chat.id,
        &inkling,
        "blocked-inkling-switch",
        &activity,
    );
    assert!(matches!(
        result,
        Err(AppCoreError::UnsupportedConversationContent)
    ));
    assert_eq!(app.conversation_model(&chat.id)?, Some(previous));
    app.with_storage(|store| {
        assert_eq!(
            store.semantic_compaction_checkpoint(&chat.id.0, &project.id.0)?,
            Some(semantic)
        );
        assert_eq!(
            store.rich_evidence_checkpoint(&chat.id.0, &project.id.0)?,
            Some(rich)
        );
        Ok(())
    })?;
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn installed_inkling_fixture(
    root: &std::path::Path,
) -> Result<(crate::AppCore, ModelSelection), Box<dyn std::error::Error>> {
    use crate::AppCore;
    use model_runtime::ModelCatalogue;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::fs;

    let mut app = AppCore::initialize(root.join("app"))?;
    let mut catalogue: Value = serde_json::from_str(include_str!(
        "../../../model-runtime/catalogue/inkling.json"
    ))?;
    catalogue["models"][0]["integrationStatus"] = "providerReady".into();
    let modules = [
        ("/models/0/artifact", b"GGUF target".as_slice()),
        ("/models/0/companions/0", b"GGUF projector".as_slice()),
    ];
    for (pointer, bytes) in modules {
        let artifact = catalogue.pointer_mut(pointer).ok_or("missing module")?;
        artifact["downloadBytes"] = bytes.len().into();
        artifact["installedBytes"] = bytes.len().into();
        artifact["sha256"] = format!("{:x}", Sha256::digest(bytes)).into();
    }
    app.model_catalogue = ModelCatalogue::parse_json(&catalogue.to_string())?;
    let model = &app.model_catalogue().models()[0];
    for (artifact, (_, bytes)) in model.required_artifacts().zip(modules) {
        let path = root.join(artifact.file_name());
        fs::write(&path, bytes)?;
        app.register_catalogue_module(model.key(), artifact.key().id(), &path, |_, _| {})?;
    }
    assert!(app.catalogue_model_installed(model.key())?);
    assert!(!app.catalogue_chat_supported(model));
    let selection = ModelSelection {
        model_id: model.key().id().into(),
        model_version: model.key().version().into(),
    };
    Ok((app, selection))
}
