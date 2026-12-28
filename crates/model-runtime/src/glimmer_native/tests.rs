use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

use sha2::{Digest, Sha256};

use crate::{
    PromptContent, PromptMessage, PromptRenderRequest, PromptToolCall, ReasoningStrength,
    external_file_stamp, qwen4::open_registered_file,
};

use super::*;

#[test]
fn glimmer_binds_tool_result_images_in_a_mixed_tool_batch() -> Result<(), Box<dyn Error>> {
    let mut request = PromptRenderRequest {
        messages: vec![
            PromptMessage::User {
                content: vec![PromptContent::Image],
            },
            PromptMessage::Assistant {
                reasoning: None,
                content: Vec::new(),
                tool_calls: [
                    ("inspect", "filesystem.inspect_image"),
                    ("read", "filesystem.read_text"),
                ]
                .into_iter()
                .map(|(id, name)| PromptToolCall {
                    call_id: id.to_owned(),
                    name: name.to_owned(),
                    arguments: BTreeMap::new(),
                })
                .collect(),
            },
            PromptMessage::Tool {
                call_id: "inspect".to_owned(),
                content: vec![
                    PromptContent::Json(json!({"format":"png"})),
                    PromptContent::Image,
                ],
            },
            PromptMessage::Tool {
                call_id: "read".to_owned(),
                content: vec![PromptContent::Text("Month,Net".to_owned())],
            },
        ],
        tools: Vec::new(),
        historical_tool_names: Vec::new(),
        current_date: "2026-12-20".into(),
        reasoning_strength: ReasoningStrength::Low,
        add_generation_prompt: true,
    };
    let images = [b"user".to_vec(), b"tool".to_vec()];
    let chat = GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &images, 128)?;
    let messages = &chat.request["messages"];
    assert_eq!(
        messages[0]["content"][0]["image_url"]["url"],
        "data:image/png;base64,dXNlcg=="
    );
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "inspect");
    assert_eq!(messages[2]["content"][0]["text"], r#"{"format":"png"}"#);
    assert_eq!(
        messages[2]["content"][1]["image_url"]["url"],
        "data:image/png;base64,dG9vbA=="
    );
    assert_eq!(messages[3]["tool_call_id"], "read");
    assert_eq!(messages[3]["content"][0]["text"], "Month,Net");
    let tool_digest: [u8; 32] = Sha256::digest(&images[1]).into();
    assert_eq!(chat.images[1], tool_digest);
    assert_eq!(
        GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &images[..1], 128).err(),
        Some(GlimmerPromptError::ImageBinding)
    );
    request.messages[0] = PromptMessage::System {
        content: vec![PromptContent::Image],
    };
    assert_eq!(
        GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &images, 128).err(),
        Some(GlimmerPromptError::ImageRole)
    );
    Ok(())
}

#[test]
fn inkling_keeps_the_message_separator_out_of_the_stop_list() -> Result<(), GlimmerPromptError> {
    let request = PromptRenderRequest {
        messages: vec![],
        tools: vec![],
        historical_tool_names: vec![],
        current_date: "2026-12-28".into(),
        reasoning_strength: ReasoningStrength::Disabled,
        add_generation_prompt: true,
    };
    let inkling = GlimmerChat::new(DescriptorChatProfile::Inkling, &request, &[], 128)?;
    let glimmer = GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &[], 128)?;
    assert_eq!(
        inkling.request["stop"],
        json!(["<|content_model_end_sampling|>"])
    );
    assert_eq!(
        inkling.request["chat_template_kwargs"]["reasoning_effort"],
        "none"
    );
    assert_eq!(inkling.request["top_k"], 50);
    assert!(glimmer.request.get("stop").is_none());
    assert_eq!(
        glimmer.request["chat_template_kwargs"]["reasoning_effort"],
        "low"
    );
    Ok(())
}

#[test]
fn glimmer_handshake_leaves_transport_available_for_residency() -> Result<(), Box<dyn Error>> {
    let (_directory, mut worker) = start_fixture("read -r unused")?;
    assert!(worker.is_running());
    worker.retire()?;
    assert!(!worker.is_running());
    Ok(())
}

#[test]
fn lost_glimmer_worker_cannot_supply_an_admission() -> Result<(), Box<dyn Error>> {
    let (_directory, mut worker) =
        start_fixture("/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\nexit 7")?;
    let request = PromptRenderRequest {
        messages: Vec::new(),
        tools: Vec::new(),
        historical_tool_names: Vec::new(),
        current_date: "2026-12-20".into(),
        reasoning_strength: ReasoningStrength::Low,
        add_generation_prompt: true,
    };
    let chat = GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &[], 128)?;
    assert_eq!(
        worker.count(&chat, &DownloadCancellation::new()),
        Err(Failure::WorkerFailed)
    );
    worker.retire()?;
    assert!(!worker.is_running());
    Ok(())
}

fn start_fixture(after_ready: &str) -> Result<(tempfile::TempDir, GlimmerWorker), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let payload = json!({"ready": 4096, "draft": false, "protocol": 2}).to_string();
    let executable = root.join("worker");
    let script = format!(
        "#!/bin/sh\n/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
         printf '\\{:03o}\\000\\000\\000'\nprintf '%s' '{}'\n{after_ready}\n",
        payload.len(),
        payload,
    );
    fs::write(&executable, &script)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;

    let weights = root.join("fixture");
    fs::write(&weights, b"descriptor fixture")?;
    let (bytes, modified) = external_file_stamp(&weights)?;
    let metadata = weights.metadata()?;
    let identity = format!(
        "{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec()
    );
    let files = [
        open_registered_file(&weights, bytes, &modified, &identity)?,
        open_registered_file(&weights, bytes, &modified, &identity)?,
    ];
    let pinned = PinnedQwen4Worker::new(executable, format!("{:x}", Sha256::digest(script)))?;
    let worker = GlimmerWorker::start(
        &pinned,
        &files,
        4096,
        &DownloadCancellation::new(),
        DescriptorChatProfile::Glimmer,
    )?;
    Ok((directory, worker))
}
