//! Exercises the real Inkling catalogue, image projection and exact count path.

use super::*;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use model_runtime::{
    DownloadCancellation, DownloadPhase, ModelCatalogue, qwen4::PinnedQwen4Worker,
};
use sha2::{Digest, Sha256};
use std::{error::Error, fs, io::Cursor, os::unix::fs::PermissionsExt, path::Path};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const NOW: &str = "2026-12-29T12:00:00Z";

fn test_worker(root: &Path) -> TestResult<PinnedQwen4Worker> {
    let ready = r#"{"ready":4096,"draft":false,"protocol":2}"#;
    let count = r#"{"tokens":700,"positions":700}"#;
    // The fake worker supplies framed counts. Real Inkling request construction
    // must accept the exact projected images before it can send a count request.
    let script = format!(
        "#!/bin/sh\n/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n         printf '\\{:03o}\\000\\000\\000%s' '{ready}'\n         for count in 1 2 3; do printf '\\{:03o}\\000\\000\\000%s' '{count}'; done\n         /bin/cat >/dev/null\n",
        ready.len(),
        count.len()
    );
    let executable = root.join("count-worker");
    fs::write(&executable, &script)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    Ok(PinnedQwen4Worker::new(
        executable,
        format!("{:x}", Sha256::digest(script)),
    )?)
}

fn inkling_fixture(root: &Path) -> TestResult<(AppCore, ModelSelection)> {
    let data = root.join("data");
    let mut app = AppCore::initialize(&data)?.with_glimmer_worker(test_worker(root)?, 0)?;
    let mut catalogue: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../model-runtime/catalogue/inkling.json"
    ))?;
    let target = b"GGUF fixture target";
    let projector = b"GGUF fixture projector";
    for (pointer, bytes) in [
        ("/models/0/artifact", target.as_slice()),
        ("/models/0/companions/0", projector.as_slice()),
    ] {
        let artifact = catalogue
            .pointer_mut(pointer)
            .ok_or("missing test artifact")?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        artifact["downloadBytes"] = bytes.len().into();
        artifact["installedBytes"] = bytes.len().into();
        artifact["sha256"] = digest.clone().into();
        // Promote complete retained downloads through the ordinary verification
        // and registration path without transferring the production weights.
        fs::write(
            data.join("models/partial").join(format!("{digest}.part")),
            bytes,
        )?;
    }
    app.model_catalogue = ModelCatalogue::parse_json(&catalogue.to_string())?;
    let model = &app.model_catalogue().models()[0];
    let key = model.key();
    let selection = ModelSelection {
        model_id: key.id().to_owned(),
        model_version: key.version().to_owned(),
    };
    assert!(app.catalogue_module_setup_supported(key)?);
    let mut installed_modules = Vec::new();
    app.download_required_modules(key, &DownloadCancellation::new(), |id, step, _, _| {
        if step.phase() == DownloadPhase::Installing {
            installed_modules.push(id.to_owned());
        }
    })?;
    assert_eq!(
        installed_modules,
        ["target-iq4-nl", "vision-projector-bf16"]
    );
    assert!(app.catalogue_model_installed(key)?);
    Ok((app, selection))
}

fn test_image(app: &AppCore, color: Rgb<u8>) -> TestResult<AssetId> {
    let mut png = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(8, 6, color))
        .write_to(&mut png, ImageFormat::Png)?;
    Ok(app.import_image(png.get_ref(), NOW)?.id)
}

fn assert_admitted_image(
    app: &AppCore,
    conversation: &Conversation,
    expected: &AssetId,
) -> TestResult {
    let orchestration = ToolOrchestrationContext::new(
        ToolOperationBudget::new(5, 7, 4, 14, 0, 2),
        true,
        crate::ToolOrchestrationPhase::Execution,
    );
    let presentation = RichInputPresentationPolicy::default().with_retained_presentations();
    assert_eq!(
        app.projected_chat_image_ids(conversation, &orchestration, &presentation)?,
        std::slice::from_ref(expected)
    );
    let prepared = app.prepare_chat_prompt_with_tools_and_presentation(
        "inkling-images",
        conversation,
        "2026-12-29",
        Vec::new(),
        512,
        orchestration,
        ExecutionProfileDecision {
            profile: ExecutionProfile::Latency,
            work: agent_core::ExecutionWorkKind::Evidence,
            policy_version: agent_core::EXECUTION_PROFILE_POLICY_VERSION,
            bounded_action: false,
            bulk_arguments: false,
        },
        &presentation,
        None,
        Some(4096),
    )?;
    assert_eq!(prepared.asset_ids, std::slice::from_ref(expected));
    assert_eq!(prepared.admitted_prompt_tokens, 700);
    Ok(())
}

#[test]
fn inkling_second_attachment_and_text_followup_reach_exact_admission() -> TestResult {
    let directory = tempfile::tempdir()?;
    let (app, selection) = inkling_fixture(directory.path().canonicalize()?.as_path())?;
    let project = app.create_project("Image fixture", NOW)?;
    let conversation = app.create_project_conversation(&project.id, NOW)?;
    app.set_conversation_model(&conversation.id, &selection)?;
    assert_eq!(app.conversation_image_limit(&conversation.id)?, 1);

    let first = test_image(&app, Rgb([220, 20, 20]))?;
    let turn = app.append_user_message(
        &conversation.id,
        "First image".into(),
        vec![first.clone()],
        NOW,
    )?;
    assert_admitted_image(&app, &turn, &first)?;
    app.append_assistant_message(&conversation.id, None, Vec::new(), "Red.".into(), NOW)?;

    let second = test_image(&app, Rgb([20, 20, 220]))?;
    let turn = app.append_user_message(
        &conversation.id,
        "Second image".into(),
        vec![second.clone()],
        NOW,
    )?;
    assert_admitted_image(&app, &turn, &second)?;
    app.append_assistant_message(&conversation.id, None, Vec::new(), "Blue.".into(), NOW)?;

    let turn = app.append_user_message(
        &conversation.id,
        "Describe that image".into(),
        Vec::new(),
        NOW,
    )?;
    assert_admitted_image(&app, &turn, &second)?;
    assert_eq!(message_asset_ids(&turn.messages), [first, second]);
    Ok(())
}
