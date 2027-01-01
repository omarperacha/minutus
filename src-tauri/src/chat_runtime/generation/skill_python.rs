//! Native execution review and artifact saving for skill scripts.

use super::steering_owner::OwnerWindow;

mod artifact;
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
        description: "Run one Python file from the active skill after native approval. Call this tool alone. For a script with no arguments, inputs or requested artifact, use only its literal bundled path, for example {\"path\":\"scripts/main.py\"}. Supply literal arguments as separate values when needed. If approved project files are needed, supply their exact paths and workspace alias. Refer to staged copies by inputs/1, inputs/2 and so on in the same order. Set textArtifact=true only when the script writes the requested UTF-8 artifact to outputs/result. Native save then asks the user where it belongs. Subprocesses, package installation and network access are unavailable. Never retry automatically.".into(),
        parameters: json!({"type":"object","additionalProperties":false,"required":["path"],"properties":{
            "path":{"type":"string","maxLength":1024}, "workspace":{"type":"string"},
            "arguments":{"type":"array","maxItems":64,"items":{"type":"string"}},
            "inputs":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":1024}},
            "textArtifact":{"anyOf":[{"type":"boolean"},{"type":"string","enum":["true","false"]}]}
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
    owner: Option<&OwnerWindow<'_>>,
) -> Result<Outcome, IpcError> {
    let [call] = calls else {
        return Err(IpcError::invalid_request("Call skill.run_python by itself"));
    };
    let PythonRequest {
        path,
        arguments,
        inputs,
        text_artifact,
        workspace,
    } = parse_call(call)?;
    let arguments = arguments
        .into_iter()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let script = core.prepare_python_skill_script(skill.active(), path, &arguments)?;
    let (review, workspace_label) = if let Some(alias) = workspace {
        let workspace = workspaces
            .iter()
            .find(|workspace| workspace.alias == alias)
            .ok_or_else(|| {
                IpcError::invalid_request(
                    "Choose the workspace containing the exact project inputs",
                )
            })?;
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
    let accept = live_modal_value(activity, || {
        app.dialog().message(format!(
        "Allow this bundled Python script to run once?\n\nSkill: {}\nRevision: {}\nScript: {}\nArguments: {}\nWorkspace: {}\nProject inputs: {}",
        skill.active().name(), skill.active().revision(), json!(path), json!(arguments), json!(workspace_label), json!(input_labels)
    )).title("Run Python skill?").buttons(MessageDialogButtons::OkCancelCustom("Run once".into(), "Cancel".into())).blocking_show()
    });
    if accept != Some(true) {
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
            owner,
        ),
        Ok(PythonSkillResult::Completed(None)) => Ok(Outcome::Completed),
        Ok(PythonSkillResult::MissingModule(name)) => Ok(Outcome::MissingModule(name)),
        Err(error) => Err(error),
    };
    Ok(outcome.unwrap_or_else(Outcome::Failed))
}

struct PythonRequest<'a> {
    path: &'a str,
    arguments: Vec<&'a str>,
    inputs: Vec<&'a str>,
    text_artifact: bool,
    workspace: Option<&'a str>,
}

fn parse_call(call: &ParsedToolCall) -> Result<PythonRequest<'_>, IpcError> {
    let fields = &call.arguments;
    if call.name != NAME
        || fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "path" | "arguments" | "inputs" | "workspace" | "textArtifact"
            )
        })
    {
        return Err(IpcError::invalid_request(
            "Use only the advertised Python skill arguments",
        ));
    }
    let path = fields
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| IpcError::invalid_request("Supply the exact bundled Python path"))?;
    let arguments = strings(fields.get("arguments"), 64)?;
    let inputs = strings(fields.get("inputs"), 8)?;
    let workspace = fields
        .get("workspace")
        .map(|value| {
            value.as_str().ok_or_else(|| {
                IpcError::invalid_request(
                    "Use an exact workspace alias when supplying project inputs",
                )
            })
        })
        .transpose()?;
    if workspace.is_some() == inputs.is_empty() {
        return Err(IpcError::invalid_request(
            "Supply a workspace alias only with nonempty project inputs",
        ));
    }
    // Native tool calls may quote Boolean parameters. Accept only their exact
    // spellings. Neither form bypasses review or authorises an artifact save.
    let text_artifact = match fields.get("textArtifact") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) if value == "true" => true,
        Some(Value::String(value)) if value == "false" => false,
        _ => {
            return Err(IpcError::invalid_request(
                "Omit textArtifact for a status-only run, or set it to true for a text artifact",
            ));
        }
    };
    Ok(PythonRequest {
        path,
        arguments,
        inputs,
        text_artifact,
        workspace,
    })
}

fn strings(value: Option<&Value>, max: usize) -> Result<Vec<&str>, IpcError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let invalid = || IpcError::invalid_request("Provide bounded arrays of literal strings");
    value
        .as_array()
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
    owner: Option<&OwnerWindow<'_>>,
) -> Result<Outcome, IpcError> {
    let destination = live_modal_value(activity, || {
        app.dialog()
            .file()
            .add_filter(file_type, &[extension])
            .set_file_name(default_name)
            .blocking_save_file()
    })
    .flatten();
    let Some(destination) = destination else {
        return Ok(Outcome::SaveCancelled);
    };
    let destination = destination.into_path().map_err(|_| IpcError::internal())?;
    publish_new_artifact(activity, &destination, bytes, owner)
}

pub(super) fn live_modal_value<T>(
    activity: &ChatActivityLease,
    run_modal: impl FnOnce() -> T,
) -> Option<T> {
    if activity.is_cancelled() {
        return None;
    }
    let result = run_modal();
    (!activity.is_cancelled()).then_some(result)
}

fn publish_new_artifact(
    activity: &ChatActivityLease,
    destination: &std::path::Path,
    bytes: &[u8],
    owner: Option<&OwnerWindow<'_>>,
) -> Result<Outcome, IpcError> {
    if activity.is_cancelled() {
        return Ok(Outcome::SaveCancelled);
    }
    if let Some(owner) = owner {
        if !artifact::publish(activity, destination, bytes, owner)? {
            return Ok(Outcome::SaveCancelled);
        }
    } else {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|_| {
                IpcError::permission_denied("Choose a new file name in a writable folder")
            })?;
        if output
            .write_all(bytes)
            .and_then(|()| output.sync_all())
            .is_err()
        {
            drop(output);
            let _ = fs::remove_file(destination);
            return Err(IpcError::internal());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_native_approval_and_destination_after_stop_cannot_publish()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let core = AppCore::initialize(directory.path().join("profile"))?;
        let activity = core.begin_chat_activity()?;
        assert_eq!(
            live_modal_value(&activity, || {
                activity.cancel();
                true
            }),
            None
        );
        let destination = directory.path().join("stale.txt");
        assert!(matches!(
            publish_new_artifact(&activity, &destination, b"stale", None)
                .map_err(|error| error.message)?,
            Outcome::SaveCancelled
        ));
        assert!(!destination.exists());
        Ok(())
    }

    #[test]
    fn scoped_skill_save_records_verified_publication_and_fences_stop()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::chat_runtime::generation::steering_owner::{
            OwnerEntry, dispatch_identity, enter,
        };
        let directory = tempfile::tempdir()?;
        let core = AppCore::initialize(directory.path().join("profile"))?;
        let now = "2026-08-14T12:00:00Z";
        core.create_project("Artifact fixture", now)?;
        let conversation = core.create_conversation(now)?;
        let scope =
            core.begin_steering_task(conversation.project_id.clone(), conversation.id.clone())?;
        assert!(core.with_storage(|store| store.bind_steering_pass(&scope, 0, "pass"))?);
        let identity = dispatch_identity(&core, &conversation, &scope.task_id)?;
        let OwnerEntry::Allowed(Some(owner)) = enter(&core, &identity, &[call(&json!({}))])? else {
            return Err("skill window unavailable".into());
        };
        let activity = core.begin_chat_activity()?;
        let destination = directory.path().join("selected.txt");
        assert!(matches!(
            publish_new_artifact(&activity, &destination, b"artifact bytes", Some(&owner))
                .map_err(|error| error.message)?,
            Outcome::Saved { .. }
        ));
        assert_eq!(fs::read(destination)?, b"artifact bytes");
        let effects = core.with_storage(|store| store.steering_effects(&scope))?;
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].owner, "skill-artifact-save");
        assert_eq!(
            effects[0].disposition,
            app_core::EffectDisposition::Verified
        );

        core.with_storage(|store| store.stop_registered_steering_task(&scope.task_id))?;
        let after_stop = directory.path().join("must-not-exist.txt");
        assert!(matches!(
            publish_new_artifact(&activity, &after_stop, b"stale", Some(&owner))
                .map_err(|error| error.message)?,
            Outcome::SaveCancelled
        ));
        assert!(!after_stop.exists());
        Ok(())
    }

    fn call(arguments: &Value) -> ParsedToolCall {
        ParsedToolCall {
            call_id: "python-test".into(),
            recipient: NAME.into(),
            name: NAME.into(),
            arguments: arguments
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        }
    }

    #[test]
    fn a_status_only_python_call_needs_only_the_path() -> Result<(), String> {
        assert_eq!(tool().parameters["required"], json!(["path"]));
        let call = call(&json!({"path": "scripts/check.py"}));
        let request = parse_call(&call).map_err(|error| error.message)?;
        assert_eq!(request.path, "scripts/check.py");
        assert!(request.arguments.is_empty() && request.inputs.is_empty());
        assert!(request.workspace.is_none() && !request.text_artifact);
        Ok(())
    }

    #[test]
    fn only_literal_boolean_values_select_a_text_artifact() -> Result<(), String> {
        for (value, expected) in [
            (json!(false), false),
            (json!("false"), false),
            (json!(true), true),
            (json!("true"), true),
        ] {
            let call = call(
                &json!({"path":"scripts/run.py","arguments":[],"inputs":[],"textArtifact":value}),
            );
            let request = parse_call(&call).map_err(|error| error.message)?;
            assert_eq!(request.text_artifact, expected);
        }
        for value in [json!(null), json!(1), json!("yes"), json!(" true ")] {
            assert!(
                parse_call(&call(
                    &json!({"path":"scripts/run.py","textArtifact":value})
                ))
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn inputs_still_require_a_workspace_and_unknown_fields_fail_closed() {
        for args in [
            json!({"path":"scripts/run.py","inputs":["notes.txt"]}),
            json!({"path":"scripts/run.py","workspace":"primary"}),
            json!({"path":"scripts/run.py","arbitrary":true}),
        ] {
            assert!(parse_call(&call(&args)).is_err());
        }
        assert!(
            parse_call(&call(
                &json!({"path":"scripts/run.py","workspace":"primary","inputs":["notes.txt"]})
            ))
            .is_ok()
        );
    }
}
