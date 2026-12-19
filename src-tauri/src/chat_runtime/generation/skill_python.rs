//! Native execution review and artifact saving for skill scripts.

use std::{fs, io::Write};

use app_core::{AppCore, ChatActivityLease, PythonSkillResult};
use ipc_types::{Conversation, IpcError};
use model_runtime::{ParsedToolCall, PromptToolDefinition};
use serde_json::{Value, json};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::{chat_tools::ChatToolWorkspace, workspace_bookmark};

use super::skills::SkillTurn;

pub(super) const NAME: &str = "skill.run_python";

pub(super) enum Outcome {
    Saved { file_name: Option<String> },
    Completed,
    Declined,
    SaveCancelled,
    MissingModule(Option<String>),
    Failed(IpcError),
}

pub(super) fn tool() -> PromptToolDefinition {
    PromptToolDefinition {
        name: NAME.into(),
        description: "Run one Python file from the active skill after native approval. Call alone for a standalone run. Use a literal bundled scripts/ path and the script's arguments as separate values. If approved project files are needed, supply their exact paths and workspace alias. Refer to staged copies by inputs/1, inputs/2 and so on in the same order. For a UTF-8 artifact, ask the script to write outputs/result and set textArtifact=true. Native save then asks the user where it belongs. Subprocesses, package installation and network access are unavailable. Never retry automatically.".into(),
        parameters: json!({"type":"object","additionalProperties":false,"required":["path","arguments","inputs","textArtifact"],"properties":{
            "path":{"type":"string","maxLength":1024}, "workspace":{"type":"string"},
            "arguments":{"type":"array","maxItems":64,"items":{"type":"string"}},
            "inputs":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":1024}},
            "textArtifact":{"type":"boolean"}
        }}),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    app: &tauri::AppHandle,
    core: &AppCore,
    conversation: &Conversation,
    activity: &ChatActivityLease,
    workspaces: &[ChatToolWorkspace],
    skill: &SkillTurn,
    calls: &[ParsedToolCall],
) -> Result<Outcome, IpcError> {
    let [call] = calls else {
        return Err(IpcError::invalid_request("Call skill.run_python by itself"));
    };
    let invalid = || {
        IpcError::invalid_request(
            "Provide a bundled Python path, literal arguments and exact project input paths",
        )
    };
    let path = call
        .arguments
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let arguments = strings(call.arguments.get("arguments"), 64)?;
    let inputs = strings(call.arguments.get("inputs"), 8)?;
    let text_artifact = call
        .arguments
        .get("textArtifact")
        .and_then(Value::as_bool)
        .ok_or_else(invalid)?;
    let alias = call
        .arguments
        .get("workspace")
        .map(|value| value.as_str().ok_or_else(invalid))
        .transpose()?;
    if call.name != NAME
        || call.arguments.len() != 4 + usize::from(alias.is_some())
        || alias.is_some() == inputs.is_empty()
    {
        return Err(invalid());
    }
    let arguments = arguments
        .into_iter()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let script = core.prepare_python_skill_script(skill.active(), path, &arguments)?;
    let (review, workspace_label) = if let Some(alias) = alias {
        let workspace = workspaces
            .iter()
            .find(|workspace| workspace.alias == alias)
            .ok_or_else(invalid)?;
        let bookmark = core
            .project_workspace_bookmark_data(&conversation.project_id, &workspace.grant_id)
            .map_err(super::generation_error)?;
        let access = workspace_bookmark::access(&bookmark).map_err(|_| {
            IpcError::permission_denied("The project workspace could not be opened")
        })?;
        let review = core.review_python_skill_inputs(
            script,
            &conversation.project_id,
            &workspace.grant_id,
            access.path(),
            &inputs,
        )?;
        (review, workspace.display_name.as_str())
    } else {
        (
            core.review_python_skill_without_inputs(script)?,
            "No project inputs",
        )
    };
    let input_labels = review
        .inputs()
        .map(|(path, bytes, _)| json!({"path":path,"bytes":bytes}))
        .collect::<Vec<_>>();
    let accept = !activity.is_cancelled() && app.dialog().message(format!(
        "Allow this bundled Python script to run once?\n\nSkill: {}\nRevision: {}\nScript: {}\nArguments: {}\nWorkspace: {}\nProject inputs: {}",
        skill.active().name(), skill.active().revision(), json!(path), json!(arguments), json!(workspace_label), json!(input_labels)
    )).title("Run Python skill?").buttons(MessageDialogButtons::OkCancelCustom("Run once".into(), "Cancel".into())).blocking_show();
    if !accept || activity.is_cancelled() {
        return Ok(Outcome::Declined);
    }
    let outcome = match core.run_confirmed_python_skill(review, text_artifact) {
        Ok(PythonSkillResult::Completed(Some(bytes))) => save_new_artifact(
            app,
            activity,
            &bytes,
            "Skill result.txt",
            "Text document",
            "txt",
        ),
        Ok(PythonSkillResult::Completed(None)) => Ok(Outcome::Completed),
        Ok(PythonSkillResult::MissingModule(name)) => Ok(Outcome::MissingModule(name)),
        Err(error) => Err(error),
    };
    Ok(outcome.unwrap_or_else(Outcome::Failed))
}

fn strings(value: Option<&Value>, max: usize) -> Result<Vec<&str>, IpcError> {
    let invalid = || IpcError::invalid_request("Provide bounded arrays of literal strings");
    value
        .and_then(Value::as_array)
        .filter(|values| values.len() <= max)
        .ok_or_else(invalid)?
        .iter()
        .map(|value| value.as_str().ok_or_else(invalid))
        .collect()
}

pub(super) fn save_new_artifact(
    app: &tauri::AppHandle,
    activity: &ChatActivityLease,
    bytes: &[u8],
    default_name: &str,
    file_type: &str,
    extension: &str,
) -> Result<Outcome, IpcError> {
    if activity.is_cancelled() {
        return Ok(Outcome::SaveCancelled);
    }
    let Some(destination) = app
        .dialog()
        .file()
        .add_filter(file_type, &[extension])
        .set_file_name(default_name)
        .blocking_save_file()
    else {
        return Ok(Outcome::SaveCancelled);
    };
    if activity.is_cancelled() {
        return Ok(Outcome::SaveCancelled);
    }
    // The panel authorises creation, while create_new also rejects replacements
    // and links that appeared after selection.
    let destination = destination.into_path().map_err(|_| IpcError::internal())?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&destination)
        .map_err(|_| IpcError::permission_denied("Choose a new file name in a writable folder"))?;
    if output
        .write_all(bytes)
        .and_then(|()| output.sync_all())
        .is_err()
    {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(IpcError::internal());
    }
    // Return a display name as data. Save Panel destinations can be outside
    // every workspace, and their directory paths are private.
    let file_name = destination
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|name| name.len() <= 255 && !name.chars().any(char::is_control))
        .map(ToOwned::to_owned);
    Ok(Outcome::Saved { file_name })
}
