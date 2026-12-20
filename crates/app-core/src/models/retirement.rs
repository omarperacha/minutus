//! Reopen retired Glimmer chats without changing history or dispatching a turn.
use crate::{AppCore, AppCoreError, ConversationId};
use ipc_types::ConversationModelStatus;
#[cfg(unix)]
use ipc_types::ModelSelection;
use std::path::Path;

#[cfg(unix)]
const RETIRED_GLIMMER: &str = "meta-models/muse-glimmer-30b";

impl AppCore {
    /// Opens the saved model status and activates the Glimmer successor when available.
    ///
    /// # Errors
    /// Returns a persistence error if the durable chat model status cannot be read or saved.
    pub fn reopen_conversation_model(
        &self,
        conversation: &ConversationId,
        executable: &Path,
        request_id: &str,
    ) -> Result<ConversationModelStatus, AppCoreError> {
        #[cfg(unix)]
        if let Some(retired) = self.conversation_model(conversation)?
            && retired.model_id == RETIRED_GLIMMER
        {
            self.replace_retired_glimmer(conversation, &retired, executable, request_id)?;
        }
        #[cfg(not(unix))]
        let _ = (executable, request_id);
        self.with_storage(|storage| {
            Ok(ConversationModelStatus {
                selection: storage.conversation_model(conversation)?,
                glimmer_replaced: storage.conversation_glimmer_replaced(conversation)?,
            })
        })
    }

    #[cfg(unix)]
    fn replace_retired_glimmer(
        &self,
        conversation: &ConversationId,
        retired: &ModelSelection,
        executable: &Path,
        request_id: &str,
    ) -> Result<(), AppCoreError> {
        let Some(model) = self.model_catalogue().models().iter().find(|model| {
            model.key().id() == model_runtime::glimmer_native::MODEL_ID
                && self.catalogue_chat_supported(model)
        }) else {
            return Ok(());
        };
        if !self.catalogue_model_installed(model.key())? {
            return Ok(());
        }
        let Ok(activity) = self.begin_chat_activity() else {
            return Ok(());
        };
        let successor = ModelSelection {
            model_id: model.key().id().to_owned(),
            model_version: model.key().version().to_owned(),
        };
        if self
            .run_switch_startup(executable, &successor, request_id, &activity, model)
            .is_ok()
        {
            self.with_storage(|storage| {
                if !activity.is_cancelled() {
                    storage.replace_retired_conversation_model(
                        conversation,
                        retired,
                        &successor,
                    )?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc_types::ModelSelection;

    #[test]
    fn retired_chat_is_readable_when_replacement_is_absent()
    -> Result<(), Box<dyn std::error::Error>> {
        const NOW: &str = "2026-12-20T00:00:00Z";
        let directory = tempfile::tempdir()?;
        let app = AppCore::initialize(directory.path())?;
        let project = app.create_project("Existing project", NOW)?;
        let chat = app.create_project_conversation(&project.id, NOW)?;
        let chat = app.append_user_message(&chat.id, "Saved message".into(), Vec::new(), NOW)?;
        let retired = ModelSelection {
            model_id: "meta-models/muse-glimmer-30b".into(),
            model_version: "a4e59da52a7bc87ae7251dd5545c0dd437c44b68".into(),
        };
        app.with_storage(|store| store.set_conversation_model(&chat.id, &retired))?;
        let status = app.reopen_conversation_model(&chat.id, directory.path(), "legacy-reopen")?;
        assert_eq!(status.selection.as_ref(), Some(&retired));
        assert!(!status.glimmer_replaced);
        assert_eq!(app.conversation(&chat.id)?, Some(chat));
        assert!(matches!(
            app.validated_chat_selection(&retired),
            Err(AppCoreError::CatalogueModelNotFound)
        ));
        Ok(())
    }
}
