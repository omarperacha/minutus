//! Host-only steering intake. The caller owns worker admission and restart recovery.

use app_storage::{SteeringReceipt, SteeringScope};
use ipc_types::{ConversationId, MessageId, ProjectId, RequestId};
use uuid::Uuid;

use crate::{AppCore, AppCoreError};

impl AppCore {
    /// Registers a new task in an existing stored conversation.
    ///
    /// # Errors
    /// Returns a storage error if the scope is unavailable or a task already owns it.
    pub fn begin_steering_task(
        &self,
        project_id: ProjectId,
        conversation_id: ConversationId,
    ) -> Result<SteeringScope, AppCoreError> {
        let scope = SteeringScope {
            project_id,
            conversation_id,
            task_id: RequestId(Uuid::now_v7().to_string()),
        };
        self.with_storage(|storage| storage.begin_steering_task(&scope))?;
        Ok(scope)
    }

    /// Durably accepts one plain-text send. A caller retries with the same send ID and text.
    ///
    /// # Errors
    /// Returns validation or persistence errors. An ambiguous write requires receipt lookup.
    pub fn accept_steering_turn(
        &self,
        scope: &SteeringScope,
        send_id: &str,
        text: &str,
        received_at: &str,
    ) -> Result<SteeringReceipt, AppCoreError> {
        let id = MessageId(Uuid::now_v7().to_string());
        self.with_storage(|storage| {
            storage.accept_steering_turn(scope, send_id, text, &id, received_at)
        })
    }

    /// Resolves a send against durable state independently of any live worker.
    ///
    /// # Errors
    /// Returns validation or persistence errors.
    pub fn steering_receipt(
        &self,
        scope: &SteeringScope,
        send_id: &str,
        text: &str,
    ) -> Result<SteeringReceipt, AppCoreError> {
        self.with_storage(|storage| storage.steering_receipt(scope, send_id, text))
    }

    /// Recovers accepted input once the caller has exclusive ownership of the reopened history.
    ///
    /// # Errors
    /// Returns a storage error if recovery cannot commit.
    pub fn recover_steering_after_restart(&self) -> Result<usize, AppCoreError> {
        self.with_storage(app_storage::ApplicationStore::recover_steering_after_restart)
    }

    /// Gives an explicit continuation its own task identity. No work is dispatched here.
    ///
    /// # Errors
    /// Returns a storage error if the predecessor cannot be continued.
    pub fn continue_steering_task(
        &self,
        previous: &SteeringScope,
    ) -> Result<SteeringScope, AppCoreError> {
        let id = RequestId(Uuid::now_v7().to_string());
        self.with_storage(|storage| storage.continue_steering_task(previous, id))
    }
}

#[cfg(test)]
mod tests {
    use app_storage::{SteeringOutcome, SteeringTaskState};

    use super::*;

    #[test]
    fn reopened_host_recovers_and_explicitly_continues_with_a_fresh_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let now = "2026-08-14T12:00:00Z";
        let host = AppCore::initialize(directory.path())?;
        host.with_storage(|storage| {
            storage.save_project(&app_storage::Project {
                id: ProjectId("steering-test-project".into()),
                name: "Steering test".into(),
                created_at: now.into(),
                updated_at: now.into(),
            })
        })?;
        let conversation = host.create_conversation(now)?;
        let scope = host.begin_steering_task(conversation.project_id, conversation.id.clone())?;
        let original = host.accept_steering_turn(&scope, "one", "Keep this exact text.", now)?;
        assert!(matches!(
            original.outcome,
            SteeringOutcome::Accepted { revision: 1, .. }
        ));
        drop(host);

        let host = AppCore::initialize(directory.path())?;
        assert_eq!(host.recover_steering_after_restart()?, 1);
        assert_eq!(host.recover_steering_after_restart()?, 0);
        let retry = host.accept_steering_turn(&scope, "one", "Keep this exact text.", now)?;
        assert_eq!(retry.outcome, original.outcome);
        assert_eq!(retry.current_state, Some(SteeringTaskState::Interrupted));

        let next = host.continue_steering_task(&scope)?;
        assert_ne!(next.task_id, scope.task_id);
        assert_eq!(host.continue_steering_task(&scope)?, next);
        let turns = host.with_storage(|storage| storage.steering_turns(&next))?;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].text, "Keep this exact text.");
        assert_eq!(turns[0].progress.pass_id, None);
        assert_eq!(
            host.conversation(&conversation.id)?
                .ok_or("missing chat")?
                .messages
                .len(),
            1
        );
        assert!(
            host.with_storage(|storage| storage.steering_effects(&next))?
                .is_empty()
        );
        host.with_storage(|store| store.stop_steering_task(&next))?;
        let ordinary = host.append_user_message(
            &conversation.id,
            "A fresh chat turn.".into(),
            Vec::new(),
            now,
        )?;
        assert_eq!(ordinary.messages.len(), 2);
        host.append_assistant_message(
            &conversation.id,
            None,
            Vec::new(),
            "An ordinary reply.".into(),
            now,
        )?;
        let saved = host.conversation(&conversation.id)?.ok_or("missing chat")?;
        assert_eq!(saved.messages.len(), 3);
        assert_eq!(saved.messages[0].id, turns[0].message_id);
        Ok(())
    }
}
