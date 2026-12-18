//! Ephemeral skill activity and the phase-local bundled-text operation.

use std::sync::Arc;

use app_core::{
    ActiveSkill, AppCore, ChatActivityLease, GenerationFailureCategory, SkillCataloguePrompt,
    SkillOffer, SkillPrompt, SkillResource,
};
use ipc_types::{
    Conversation, ConversationId, GenerationEvent, IpcError, IpcErrorCode, RequestId, TaskActivity,
    TaskActivityKind, TaskActivityStatus,
};
use model_runtime::{GenerationBinding, ParsedToolCall, PromptToolDefinition};

use super::{ChatTerminal, terminal_error};
use crate::error_mapping::generation_error;

pub(super) const READ_SKILL_RESOURCE: &str = "skill.read_resource";
pub(super) const ACTIVATE_SKILL: &str = "skill.activate";

pub(super) fn is_run_call(call: &ParsedToolCall) -> bool {
    matches!(
        call.name.as_str(),
        super::skill_pdf::NAME | super::skill_python::NAME
    )
}

pub(super) struct SkillCatalogue {
    offers: Vec<SkillOffer>,
    partial: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ActivationCorrection {
    MixedCalls,
    InvalidName,
}

impl ActivationCorrection {
    pub(super) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::MixedCalls => "mixed_batch",
            Self::InvalidName => "invalid_name",
        }
    }

    pub(super) const fn detail(self) -> &'static str {
        match self {
            Self::MixedCalls => "The model bundled skill activation with another tool call.",
            Self::InvalidName => "The activation call requires one exact offered skill name.",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::MixedCalls => {
                "The earlier skill activation was batched with another call. No call from that batch ran. Call skill.activate alone if you still need the skill."
            }
            Self::InvalidName => {
                "The earlier skill activation did not specify an offered name. If you still need the skill, send only the name field with the exact name from the available choices."
            }
        }
    }
}

pub(super) enum ActivationFailure {
    InvalidCall(ActivationCorrection),
    Unavailable(IpcError),
}

impl SkillCatalogue {
    pub(super) fn for_conversation(core: &AppCore, conversation: &Conversation) -> Option<Self> {
        let selection = core.conversation_model(&conversation.id).ok()??;
        let model = core.model_catalogue().models().iter().find(|model| {
            model.key().id() == selection.model_id
                && model.key().version() == selection.model_version
        })?;
        if !model.capabilities().structured_tool_calls() {
            return None;
        }
        let (offers, partial) = core.offered_skills().ok()?;
        (!offers.is_empty()).then_some(Self { offers, partial })
    }

    pub(super) fn prompt(&self) -> SkillCataloguePrompt {
        SkillCataloguePrompt::new(&self.offers, self.partial)
    }

    pub(super) fn tool(&self, correction: Option<ActivationCorrection>) -> PromptToolDefinition {
        let names: Vec<_> = self.offers.iter().map(|offer| &offer.name).collect();
        let guidance = correction.map_or("", ActivationCorrection::message);
        PromptToolDefinition {
            name: ACTIVATE_SKILL.into(),
            description: format!(
                "Load one installed workflow by its exact offered name before planning or using other tools. Call this by itself if an installed workflow or bundled template is relevant to the request. Activation and bundled references are separate from project files and do not require project folder access. Continue normally if there is no clear match. {guidance}"
            ),
            parameters: serde_json::json!({
                "type": "object", "properties": { "name": { "type": "string", "enum": names } },
                "required": ["name"], "additionalProperties": false,
            }),
        }
    }

    pub(super) fn activate(
        &self,
        core: &AppCore,
        activity: &Arc<ChatActivityLease>,
        calls: &[ParsedToolCall],
    ) -> Result<SkillTurn, ActivationFailure> {
        let offer = offered_choice(calls, &self.offers).map_err(ActivationFailure::InvalidCall)?;
        core.activate_model_selected_skill(offer.selection.clone(), activity)
            .map(SkillTurn::new)
            .map_err(ActivationFailure::Unavailable)
    }
}

fn offered_choice<'a>(
    calls: &[ParsedToolCall],
    offers: &'a [SkillOffer],
) -> Result<&'a SkillOffer, ActivationCorrection> {
    let [call] = calls else {
        return Err(ActivationCorrection::MixedCalls);
    };
    if call.name != ACTIVATE_SKILL || call.arguments.len() != 1 {
        return Err(ActivationCorrection::InvalidName);
    }
    let name = call
        .arguments
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or(ActivationCorrection::InvalidName)?;
    offers
        .iter()
        .find(|offer| offer.name == name)
        .ok_or(ActivationCorrection::InvalidName)
}

pub(super) fn retry_activity(
    request_id: &RequestId,
    correction: ActivationCorrection,
) -> TaskActivity {
    activity(
        format!("{}:skill-retry", request_id.0),
        "First skill activation rejected".into(),
        Some(correction.detail().into()),
        TaskActivityStatus::Failed,
    )
}

pub(super) fn activation_failed_activity(request_id: &RequestId, detail: &str) -> TaskActivity {
    activity(
        format!("{}:skill-activation-failed", request_id.0),
        "Skill activation failed".into(),
        Some(detail.to_owned()),
        TaskActivityStatus::Failed,
    )
}

pub(super) fn context_limit_activity(request_id: &RequestId, error: &IpcError) -> TaskActivity {
    activity(
        format!("{}:skill-context-limit", request_id.0),
        "Skill context did not fit".into(),
        Some(error.message.clone()),
        TaskActivityStatus::Failed,
    )
}

pub(super) fn emit_activity(
    app: &tauri::AppHandle,
    conversation_id: &ConversationId,
    request_id: &RequestId,
    sequence: &mut u32,
    model_passes: &mut Vec<TaskActivity>,
    activity: TaskActivity,
) {
    super::emit_chat_event(
        app,
        conversation_id,
        GenerationEvent::Activity {
            request_id: request_id.clone(),
            sequence: super::next_sequence(sequence),
            activity: activity.clone(),
        },
    );
    model_passes.push(activity);
}

pub(super) fn trace_operation(
    core: &AppCore,
    (request_id, conversation_id): (&RequestId, &ConversationId),
    round: usize,
    operation: &'static str,
    outcome: &'static str,
    batch_call_count: usize,
) {
    #[cfg(debug_assertions)]
    core.record_development_tool_trace(&serde_json::json!({
        "event": "execution_skill_operation",
        "requestId": request_id.0,
        "conversationId": conversation_id.0,
        "round": round,
        "operation": operation,
        "outcome": outcome,
        "batchCallCount": batch_call_count,
    }));
    #[cfg(not(debug_assertions))]
    let _ = (
        core,
        request_id,
        conversation_id,
        round,
        operation,
        outcome,
        batch_call_count,
    );
}

pub(super) fn resource_tool() -> PromptToolDefinition {
    PromptToolDefinition {
        name: READ_SKILL_RESOURCE.into(),
        description: "Read an unread UTF-8 reference or template from the active skill for this message. Use the exact skill-relative path, for example references/guide.md, and call this alone. A path already present under resources has been read successfully. Use the text already returned for it. The reader has access only to the installed snapshot.".into(),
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
    IpcError::permission_denied("That skill operation is unavailable in this round")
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
    feedback: Option<IpcError>,
    duplicate_correction: bool,
    reader_closed: bool,
    announced: bool,
    tokenizer: Option<(GenerationBinding, u32)>,
}

impl SkillTurn {
    pub(super) const fn new(active: ActiveSkill) -> Self {
        Self {
            active,
            resources: Vec::new(),
            feedback: None,
            duplicate_correction: false,
            reader_closed: false,
            announced: false,
            tokenizer: None,
        }
    }

    pub(super) fn bind_tokenizer(&mut self, binding: &GenerationBinding, context: u32) {
        self.tokenizer = Some((binding.clone(), context));
    }

    pub(super) fn prompt(&self) -> SkillPrompt {
        let notice = if self.reader_closed {
            Some("The bundled reader is closed for this request after repeated duplicate reads. Use the results already returned and continue with the task.".into())
        } else if let Some(error) = &self.feedback {
            Some(error.message.clone())
        } else if self.duplicate_correction {
            Some("The requested file was already read successfully. Use its existing entry under resources and continue with the task.".into())
        } else {
            None
        };
        self.active.prompt(&self.resources, notice)
    }

    pub(super) fn admission_state(&self) -> (usize, Option<&IpcErrorCode>, bool, bool) {
        (
            self.resources.len(),
            self.feedback.as_ref().map(|error| &error.code),
            self.duplicate_correction,
            self.reader_closed,
        )
    }

    pub(super) const fn active(&self) -> &ActiveSkill {
        &self.active
    }

    pub(super) fn can_read_resources(&self) -> bool {
        !self.reader_closed && self.active.has_unread_text(&self.resources)
    }

    pub(super) fn can_acknowledge_duplicate(&self, calls: &[ParsedToolCall]) -> bool {
        !self.reader_closed
            && !self.duplicate_correction
            && read_path(calls).is_ok_and(|path| self.has_resource(path))
    }

    fn has_resource(&self, path: &str) -> bool {
        self.resources
            .iter()
            .any(|resource| resource.path() == path)
    }

    pub(super) fn activation_activity(&mut self, request_id: &RequestId) -> Option<TaskActivity> {
        if std::mem::replace(&mut self.announced, true) {
            return None;
        }
        let label = if self.active.model_selected() {
            format!("Model selected {}", self.active.name())
        } else {
            format!("Activated {} explicitly", self.active.name())
        };
        Some(activity(
            format!("{}:skill-activation", request_id.0),
            label,
            Some(format!("Revision {}", self.active.revision())),
            TaskActivityStatus::Completed,
        ))
    }

    pub(super) fn release_if_unadmitted(&self, core: &AppCore) -> bool {
        if self.announced || !self.active.model_selected() {
            return false;
        }
        core.release_skill(&self.active);
        true
    }

    pub(super) fn read_round(
        &mut self,
        core: &AppCore,
        (request_id, chat_activity, conversation): (&RequestId, &ChatActivityLease, &Conversation),
        round: usize,
        calls: &[ParsedToolCall],
    ) -> TaskActivity {
        let result = self.read(core, (&request_id.0, chat_activity, conversation), calls);
        self.feedback = result.as_ref().err().cloned();
        let (title, detail, status) = match result {
            Ok(true) => {
                self.reader_closed |= self.duplicate_correction;
                self.duplicate_correction = true;
                (
                    "Used retained bundled text",
                    Some("This file was already read in this request.".into()),
                    TaskActivityStatus::Reused,
                )
            }
            Ok(false) => {
                self.duplicate_correction = false;
                (
                    "Read bundled skill text",
                    None,
                    TaskActivityStatus::Completed,
                )
            }
            Err(error) => (
                "Read bundled skill text",
                Some(error.message),
                TaskActivityStatus::Failed,
            ),
        };
        activity(
            format!("{}:skill-resource-{round}", request_id.0),
            title.into(),
            detail,
            status,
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
        if self.has_resource(path) {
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

pub(super) fn activity(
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

    fn conversation() -> Conversation {
        Conversation {
            id: ConversationId("skill-chat".into()),
            project_id: ipc_types::ProjectId("skill-project".into()),
            title: "Release notes".into(),
            messages: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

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
    fn catalogue_accepts_only_exact_offered_names_and_exposes_a_bounded_correction() {
        let catalogue = SkillCatalogue {
            offers: vec![SkillOffer {
                name: "release-summary".into(),
                description: "publisher metadata".into(),
                selection: ipc_types::SkillSelection {
                    id: "private-install-id".into(),
                    revision: "private-revision".into(),
                },
            }],
            partial: true,
        };
        let tool = catalogue.tool(None);
        assert!(!tool.description.contains("publisher metadata"));
        assert!(!tool.parameters.to_string().contains("private-install-id"));
        assert_eq!(
            tool.parameters["properties"]["name"]["enum"],
            serde_json::json!(["release-summary"])
        );
        let valid = call(
            ACTIVATE_SKILL,
            &[("name", serde_json::json!("release-summary"))],
        );
        assert!(offered_choice(std::slice::from_ref(&valid), &catalogue.offers).is_ok());
        for (field, value) in [
            ("id", "release-summary"),
            ("name", "0"),
            ("name", "private-install-id"),
            ("name", "unknown-skill"),
        ] {
            assert_eq!(
                offered_choice(
                    &[call(ACTIVATE_SKILL, &[(field, serde_json::json!(value))])],
                    &catalogue.offers
                )
                .err(),
                Some(ActivationCorrection::InvalidName)
            );
        }
        assert_eq!(
            offered_choice(
                &[valid, call("filesystem.write_file", &[])],
                &catalogue.offers
            )
            .err(),
            Some(ActivationCorrection::MixedCalls)
        );
        let retry = catalogue.tool(Some(ActivationCorrection::MixedCalls));
        assert!(retry.description.contains("No call from that batch ran"));
        assert_eq!(retry.parameters, tool.parameters);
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

    #[test]
    fn admitted_bundled_resource_allows_next_pass_with_the_same_tool_surface()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::fs;

        let fixture = tempfile::tempdir()?;
        let folder = fixture.path().join("release-summary");
        fs::create_dir_all(folder.join("references"))?;
        fs::write(
            folder.join("SKILL.md"),
            "---\nname: release-summary\ndescription: Release notes\n---\nRead the template.\n",
        )?;
        fs::write(folder.join("references/template.md"), "## Highlights\n")?;
        fs::write(
            folder.join("references/glossary.txt"),
            "Release terminology\n",
        )?;
        let core = AppCore::initialize(fixture.path().join("app-data"))?;
        let preview = core
            .stage_skill_folder(&folder)
            .map_err(|error| error.message)?;
        core.confirm_skill_install(&preview.review_id, false)
            .map_err(|error| error.message)?;
        let (offers, _) = core.offered_skills().map_err(|error| error.message)?;
        let offer = offers.first().ok_or("missing offered skill")?;
        let lease = Arc::new(core.begin_chat_activity()?);
        let active = core
            .activate_model_selected_skill(offer.selection.clone(), &lease)
            .map_err(|error| error.message)?;
        let mut state = super::super::GenerationToolState {
            skill: Some(SkillTurn::new(active)),
            ..Default::default()
        };
        let conversation = conversation();
        let profile = state.execution_profile(&conversation, 0, false);
        let tools = [resource_tool()];
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_ok()
        );

        let skill = state.skill.as_mut().ok_or("missing active skill")?;
        assert!(skill.can_read_resources());
        let resource = core
            .read_skill_resource(&skill.active, "references/template.md")
            .map_err(|error| error.message)?;
        skill.resources.push(resource);
        assert!(skill.can_read_resources());
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_ok()
        );
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_err()
        );

        let request = RequestId("skill-request".into());
        let calls = [call(
            READ_SKILL_RESOURCE,
            &[("path", serde_json::json!("references/template.md"))],
        )];
        let first_duplicate = state
            .skill
            .as_mut()
            .ok_or("missing active skill")?
            .read_round(&core, (&request, &lease, &conversation), 2, &calls);
        assert_eq!(first_duplicate.status, TaskActivityStatus::Reused);
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_ok()
        );

        let skill = state.skill.as_mut().ok_or("missing active skill")?;
        assert!(skill.can_read_resources());
        let glossary = core
            .read_skill_resource(&skill.active, "references/glossary.txt")
            .map_err(|error| error.message)?;
        skill.resources.push(glossary);
        assert!(!skill.can_read_resources());
        skill.resources.pop();
        let repeated_duplicate =
            skill.read_round(&core, (&request, &lease, &conversation), 3, &calls);
        assert_eq!(repeated_duplicate.status, TaskActivityStatus::Reused);
        assert!(!skill.can_read_resources());
        assert!(!skill.can_acknowledge_duplicate(&calls));
        assert_eq!(skill.resources.len(), 1);
        assert!(
            state
                .admit_inference(&conversation, &[], 0, profile, false, None)
                .is_ok()
        );
        assert!(
            state
                .admit_inference(&conversation, &[], 0, profile, false, None)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn skill_execution_argument_repair_can_continue_without_consuming_the_run() {
        use super::super::{GenerationToolState, RecoveryKind};

        let conversation = conversation();
        let mut state = GenerationToolState::default();
        let profile = state.execution_profile(&conversation, 0, false);
        let tools = [super::super::skill_pdf::tool()];
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_ok()
        );
        assert!(
            state
                .recover_skill_execution(
                    RecoveryKind::InvalidArguments,
                    "digest-of-invalid-call".into(),
                    "Supply the missing page number."
                )
                .is_ok()
        );
        assert!(state.operation_ledger.skill_receipt().is_none());
        assert_eq!(state.operation_ledger.useful_result_sequence(), 0);
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_ok()
        );
        assert!(
            state
                .admit_inference(&conversation, &tools, 0, profile, false, None)
                .is_err()
        );
    }

    #[test]
    fn skill_call_correction_is_a_distinct_inference_input() {
        let conversation = conversation();
        let mut state = super::super::GenerationToolState::default();
        let profile = state.execution_profile(&conversation, 0, false);
        let catalogue = SkillCatalogue {
            offers: vec![SkillOffer {
                name: "release-summary".into(),
                description: "Write release notes".into(),
                selection: ipc_types::SkillSelection {
                    id: "skill-id".into(),
                    revision: "revision".into(),
                },
            }],
            partial: false,
        };
        let corrected = Some(ActivationCorrection::InvalidName);
        assert!(
            state
                .admit_inference(
                    &conversation,
                    &[catalogue.tool(None)],
                    0,
                    profile,
                    false,
                    None
                )
                .is_ok()
        );
        assert!(
            state
                .admit_inference(
                    &conversation,
                    &[catalogue.tool(corrected)],
                    0,
                    profile,
                    false,
                    corrected
                )
                .is_ok()
        );
        assert!(
            state
                .admit_inference(
                    &conversation,
                    &[catalogue.tool(corrected)],
                    0,
                    profile,
                    false,
                    corrected
                )
                .is_err()
        );
    }
}
