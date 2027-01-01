//! Native approval and artifact delivery for the pinned PDF skill operation.

use super::steering_owner::OwnerWindow;
use app_core::{AppCore, ChatActivityLease};
use ipc_types::{Conversation, IpcError};
use model_runtime::{ParsedToolCall, PromptToolDefinition};
use serde_json::json;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::{chat_tools::ChatToolWorkspace, workspace_bookmark};

use super::{
    skill_python::{Outcome, live_modal_value, save_new_artifact},
    skills::SkillTurn,
};

pub(super) const NAME: &str = "skill.fill_pdf";

pub(super) fn tool() -> PromptToolDefinition {
    PromptToolDefinition {
        name: NAME.into(),
        description: "Fill a new copy of one PDF using the active PDF skill. This operation runs the bundled field extraction, validation, filling and rendering steps internally. Call it alone with the known project-relative path, workspace alias, and requested field IDs, pages and values. Use an explicit field name from the user verbatim as fieldId; the bundled workflow checks it against the PDF. Ask a clarifying question if the user only gives an ambiguous field description or omits a required value. This call needs no separate plan and remains callable during an active plan. Native approval and the save panel run once. Report the recorded result.".into(),
        parameters: json!({"type":"object","additionalProperties":false,"required":["workspace","path","fields"],"properties":{
            "workspace":{"type":"string"},"path":{"type":"string","maxLength":1024},
            "fields":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","additionalProperties":false,
                "required":["fieldId","page","value"],"properties":{"fieldId":{"type":"string"},"page":{"type":"integer","minimum":1,"maximum":4},"value":{"type":"string"}}}}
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
        return Err(IpcError::invalid_request("Call skill.fill_pdf by itself"));
    };
    if call.name != NAME || call.arguments.len() != 3 {
        return Err(IpcError::invalid_request(
            "Specify the workspace, exact PDF path and fields",
        ));
    }
    let workspace = call
        .arguments
        .get("workspace")
        .and_then(serde_json::Value::as_str)
        .and_then(|alias| workspaces.iter().find(|workspace| workspace.alias == alias))
        .ok_or_else(|| {
            IpcError::invalid_request("Choose the workspace that contains the source PDF")
        })?;
    let input = call
        .arguments
        .get("path")
        .and_then(serde_json::Value::as_str)
        .filter(|path| {
            !path.is_empty() && path.len() <= 1024 && !path.chars().any(char::is_control)
        })
        .ok_or_else(|| IpcError::invalid_request("Supply an exact project-relative PDF path"))?;
    let fields = call
        .arguments
        .get("fields")
        .ok_or_else(|| IpcError::invalid_request("Specify exact fields"))?;
    let bookmark = core
        .project_workspace_bookmark_data(&conversation.project_id, &workspace.grant_id)
        .map_err(super::generation_error)?;
    let access = workspace_bookmark::access(&bookmark)
        .map_err(|_| IpcError::permission_denied("The project workspace could not be opened"))?;
    let review = core.review_skill_pdf(
        skill.active(),
        &conversation.project_id,
        &workspace.grant_id,
        access.path(),
        input,
        fields,
    )?;
    drop(access);
    let accepted = live_modal_value(activity, || {
        app.dialog().message(format!(
        "Allow the reviewed PDF skill to fill a copy of this form?\n\nWorkspace: {}\nSource: {input}\nSkill revision: {}\nFields: {}\n\nMinutus will ask where to save the filled copy.",
        workspace.display_name, skill.active().revision(), review.fields()
    )).title("Run PDF skill?").buttons(MessageDialogButtons::OkCancelCustom("Run once".into(), "Cancel".into())).blocking_show()
    });
    if accepted != Some(true) {
        return Ok(Outcome::Declined);
    }
    let outcome = core.fill_confirmed_skill_pdf(review).and_then(|bytes| {
        save_new_artifact(
            app,
            activity,
            &bytes,
            "Filled form.pdf",
            "PDF document",
            "pdf",
            owner,
        )
    });
    Ok(outcome.unwrap_or_else(Outcome::Failed))
}
