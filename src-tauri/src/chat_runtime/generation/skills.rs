//! Ephemeral skill activity and the phase-local bundled-text operation.

use app_core::{
    ActiveSkill, AppCore, ChatActivityLease, GenerationFailureCategory, SkillPrompt, SkillResource,
};
use ipc_types::{
    Conversation, IpcError, RequestId, TaskActivity, TaskActivityKind, TaskActivityStatus,
};
use model_runtime::{GenerationBinding, ParsedToolCall, PromptToolDefinition};

use super::{ChatTerminal, terminal_error};
use crate::error_mapping::generation_error;

pub(super) const READ_SKILL_RESOURCE: &str = "skill.read_resource";

pub(super) fn resource_tool() -> PromptToolDefinition {
    PromptToolDefinition {
        name: READ_SKILL_RESOURCE.into(),
        description: "Read one UTF-8 reference or template from the skill explicitly selected for this message. Use the exact relative path named by that skill, for example references/guide.md. Call this tool alone, only when that resource is needed. It reads the installed snapshot and has no project, network or execution access.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "path": { "type": "string", "minLength": 1, "maxLength": 1024 } },
            "required": ["path"], "additionalProperties": false,
        }),
    }
}

pub(super) fn is_resource_call(call: &ParsedToolCall) -> bool {
    call.name == READ_SKILL_RESOURCE
}

pub(super) fn not_available() -> IpcError {
    IpcError::permission_denied("Skill resource reading is unavailable in this round")
}

pub(super) fn check_active(
    core: &AppCore,
    skill: Option<&SkillTurn>,
    activity: &ChatActivityLease,
) -> Result<(), ChatTerminal> {
    if let Some(skill) = skill
        && let Err(error) = core.validate_active_skill(&skill.active)
    {
        return if activity.is_cancelled() && error.retryable {
            Err(ChatTerminal::Cancelled)
        } else {
            Err(terminal_error(
                error,
                GenerationFailureCategory::PromptPreparation,
            ))
        };
    }
    if activity.is_cancelled() {
        return Err(ChatTerminal::Cancelled);
    }
    Ok(())
}

pub(super) struct SkillTurn {
    active: ActiveSkill,
    resources: Vec<SkillResource>,
    feedback: Option<String>,
    announced: bool,
    tokenizer: Option<(GenerationBinding, u32)>,
}

impl SkillTurn {
    pub(super) const fn new(active: ActiveSkill) -> Self {
        Self {
            active,
            resources: Vec::new(),
            feedback: None,
            announced: false,
            tokenizer: None,
        }
    }

    pub(super) fn bind_tokenizer(&mut self, binding: &GenerationBinding, context: u32) {
        self.tokenizer = Some((binding.clone(), context));
    }

    pub(super) fn prompt(&self) -> SkillPrompt {
        self.active.prompt(&self.resources, self.feedback.clone())
    }

    pub(super) fn activation_activity(&mut self, request_id: &RequestId) -> Option<TaskActivity> {
        if std::mem::replace(&mut self.announced, true) {
            return None;
        }
        Some(activity(
            format!("{}:skill-activation", request_id.0),
            format!("Activated {} explicitly", self.active.name()),
            Some(format!("Revision {}", self.active.revision())),
            TaskActivityStatus::Completed,
        ))
    }

    pub(super) fn read_round(
        &mut self,
        core: &AppCore,
        (request_id, chat_activity, conversation): (&RequestId, &ChatActivityLease, &Conversation),
        round: usize,
        calls: &[ParsedToolCall],
    ) -> TaskActivity {
        let result = self.read(core, (&request_id.0, chat_activity, conversation), calls);
        self.feedback = result.as_ref().err().map(|error| error.message.clone());
        activity(
            format!("{}:skill-resource-{round}", request_id.0),
            "Read bundled skill text".into(),
            self.feedback.clone(),
            match result {
                Ok(true) => TaskActivityStatus::Reused,
                Ok(false) => TaskActivityStatus::Completed,
                Err(_) => TaskActivityStatus::Failed,
            },
        )
    }

    fn read(
        &mut self,
        core: &AppCore,
        request: (&str, &ChatActivityLease, &Conversation),
        calls: &[ParsedToolCall],
    ) -> Result<bool, IpcError> {
        let path = read_path(calls)?;
        core.validate_active_skill(&self.active)?;
        if self
            .resources
            .iter()
            .any(|resource| resource.path() == path)
        {
            return Ok(true);
        }
        let (binding, context) = self.tokenizer.as_ref().ok_or_else(not_available)?;
        let resource = core.read_skill_resource(&self.active, path)?;
        self.resources.push(resource);
        if let Err(error) = core.check_skill_resource_budget(
            &self.active.prompt(&self.resources, None),
            (binding, *context),
            request,
        ) {
            self.resources.pop();
            return Err(generation_error(error));
        }
        Ok(false)
    }
}

fn read_path(calls: &[ParsedToolCall]) -> Result<&str, IpcError> {
    let [call] = calls else {
        return Err(IpcError::invalid_request(
            "Call skill.read_resource by itself. Resubmit any other actions separately.",
        ));
    };
    if !is_resource_call(call) || call.arguments.len() != 1 {
        return Err(IpcError::invalid_request(
            "skill.read_resource accepts only the path field",
        ));
    }
    call.arguments
        .get("path")
        .and_then(serde_json::Value::as_str)
        .filter(|path| !path.is_empty() && path.len() <= 1024)
        .ok_or_else(|| {
            IpcError::invalid_request(
                "Provide a non-empty skill-relative path of at most 1,024 bytes",
            )
        })
}

fn activity(
    id: String,
    title: String,
    detail: Option<String>,
    status: TaskActivityStatus,
) -> TaskActivity {
    TaskActivity {
        id,
        kind: TaskActivityKind::Skill,
        title,
        detail,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, arguments: &[(&str, serde_json::Value)]) -> ParsedToolCall {
        ParsedToolCall {
            call_id: "test-call".into(),
            recipient: name.into(),
            name: name.into(),
            arguments: arguments
                .iter()
                .cloned()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        }
    }

    #[test]
    fn resource_call_requires_one_path_and_rejects_mixed_actions() {
        let path = ("path", serde_json::json!("references/guide.md"));
        let valid = call(READ_SKILL_RESOURCE, std::slice::from_ref(&path));
        assert_eq!(
            read_path(std::slice::from_ref(&valid)).ok(),
            Some("references/guide.md")
        );
        for batch in [
            vec![call(
                READ_SKILL_RESOURCE,
                &[path, ("id", serde_json::json!("another-skill"))],
            )],
            vec![call(READ_SKILL_RESOURCE, &[("path", serde_json::json!(4))])],
            vec![valid, call("filesystem.write_file", &[])],
        ] {
            assert!(read_path(&batch).is_err());
        }
    }
}
