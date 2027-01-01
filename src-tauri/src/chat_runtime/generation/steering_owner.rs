//! Conservative exclusion around owner dispatch until each final handoff is qualified.

use app_core::{
    AppCore, AppCoreError, SteeringArtifactAttempt, SteeringDispatch, SteeringOwnerWindow,
    SteeringScope,
};
use ipc_types::{Conversation, RequestId};
use model_runtime::ParsedToolCall;

pub(super) fn dispatch_identity(
    core: &AppCore,
    conversation: &Conversation,
    request: &RequestId,
) -> Result<SteeringDispatch, AppCoreError> {
    core.with_storage(|store| {
        store.steering_dispatch(SteeringScope {
            project_id: conversation.project_id.clone(),
            conversation_id: conversation.id.clone(),
            task_id: request.clone(),
        })
    })
}

pub(super) enum OwnerEntry<'a> {
    Allowed(Option<OwnerWindow<'a>>),
    Stale,
}

pub(super) fn enter<'a>(
    core: &'a AppCore,
    dispatch: &SteeringDispatch,
    calls: &[ParsedToolCall],
) -> Result<OwnerEntry<'a>, AppCoreError> {
    if calls.is_empty() {
        return Ok(OwnerEntry::Allowed(None));
    }
    let pass = match dispatch {
        SteeringDispatch::Ordinary => return Ok(OwnerEntry::Allowed(None)),
        SteeringDispatch::Stale => return Ok(OwnerEntry::Stale),
        SteeringDispatch::Current(pass) => pass,
    };
    let window = core.with_storage(|store| {
        store.enter_steering_owner_window(pass, uuid::Uuid::now_v7().to_string())
    })?;
    Ok(match window {
        Some(window) => OwnerEntry::Allowed(Some(OwnerWindow {
            core,
            window: Some(window),
        })),
        None => OwnerEntry::Stale,
    })
}

pub(super) struct OwnerWindow<'a> {
    core: &'a AppCore,
    window: Option<SteeringOwnerWindow>,
}

impl Drop for OwnerWindow<'_> {
    fn drop(&mut self) {
        // An unwinding owner may have crossed its effect boundary without settling.
        if !std::thread::panicking()
            && let Some(window) = self.window.take()
        {
            // Failure retains the open window. A later admission cannot replace it.
            let _ = self
                .core
                .with_storage(|store| store.leave_steering_owner_window(window));
        }
    }
}

impl OwnerWindow<'_> {
    pub(super) fn admit_artifact_save(
        &self,
        target_commitment: &str,
        content_commitment: &str,
    ) -> Result<Option<SteeringArtifactAttempt>, AppCoreError> {
        let Some(window) = self.window.as_ref() else {
            return Ok(None);
        };
        self.core.with_storage(|store| {
            store.admit_steering_artifact_save(
                window,
                uuid::Uuid::now_v7().to_string(),
                target_commitment,
                content_commitment,
            )
        })
    }

    pub(super) fn verify_artifact_save(
        &self,
        attempt: &SteeringArtifactAttempt,
    ) -> Result<(), AppCoreError> {
        self.core
            .with_storage(|store| store.verify_steering_artifact_save(attempt))
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use app_core::SteeringScope;
    use ipc_types::ProjectId;

    use super::*;

    #[test]
    fn stale_round_cannot_enter_owner_dispatch_and_rejected_input_can_be_retried()
    -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let core = AppCore::initialize(directory.path())?;
        let now = "2026-08-14T12:00:00Z";
        core.create_project("Owner fixture", now)?;
        let conversation = core.create_conversation(now)?;
        let scope =
            core.begin_steering_task(conversation.project_id.clone(), conversation.id.clone())?;
        let calls = [
            "filesystem.replace_text",
            "filesystem.create_directory",
            "skill.run_python",
            "skill.fill_pdf",
            "web.search",
            "web.retrieve",
            "contract.read",
            "wallet.request_transfer",
            "contract.request_workflow",
            "x402.request",
        ];
        for (index, name) in calls.into_iter().enumerate() {
            let revision = u32::try_from(index)?;
            let call = ParsedToolCall {
                call_id: format!("synthetic-{index}"),
                recipient: name.into(),
                name: name.into(),
                arguments: std::collections::BTreeMap::new(),
            };
            let pass = format!("pass-{index}");
            assert!(core.with_storage(|store| store.bind_steering_pass(&scope, revision, &pass))?);
            let identity = dispatch_identity(&core, &conversation, &scope.task_id)?;
            {
                let OwnerEntry::Allowed(Some(_window)) =
                    enter(&core, &identity, std::slice::from_ref(&call))?
                else {
                    return Err("owner admission unexpectedly fenced".into());
                };
                let withheld = core.accept_steering_turn(&scope, &pass, "Keep this draft", now)?;
                assert_eq!(
                    withheld.outcome,
                    app_core::SteeringOutcome::OperationUnavailable
                );
            }
            let accepted = core.accept_steering_turn(&scope, &pass, "Keep this draft", now)?;
            assert!(matches!(
                accepted.outcome,
                app_core::SteeringOutcome::Accepted { .. }
            ));
            assert!(matches!(
                enter(&core, &identity, &[call])?,
                OwnerEntry::Stale
            ));
        }
        let wrong_scope = SteeringScope {
            project_id: ProjectId("other-project".into()),
            ..scope
        };
        assert!(matches!(
            core.with_storage(|store| store.steering_dispatch(wrong_scope))?,
            SteeringDispatch::Stale
        ));
        Ok(())
    }
}
