use ipc_types::{FilesystemUndoResult, MessageId, RequestId, ToolCallId};
use rusqlite::Transaction;

use super::{
    ApplicationStore, AssetId, Conversation, ConversationId, ConversationSummary,
    MAX_CONVERSATION_TITLE_BYTES, Message, MessagePart, MessageRole, ModelSelection,
    OptionalExtension, ProjectId, StorageError, TransactionBehavior, params,
};

impl ApplicationStore {
    /// Atomically replaces a conversation and its ordered message metadata.
    ///
    /// Asset parts are persisted as stable IDs and foreign-keyed references;
    /// asset bytes and base64 data are never stored in the conversation rows.
    ///
    /// # Errors
    ///
    /// Returns an error when identifiers are inconsistent, serialization
    /// fails, a referenced asset is absent, or the transaction fails.
    pub fn save_conversation(&mut self, conversation: &Conversation) -> Result<(), StorageError> {
        validate_conversation(conversation)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM steering_tasks WHERE conversation_id = ?1)",
            [&conversation.id.0],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(StorageError::InvalidRecord(
                "steering history requires an ordered write",
            ));
        }
        transaction.execute(
            "INSERT INTO conversations (id, title, created_at, updated_at, project_id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at,
                project_id = excluded.project_id",
            params![
                conversation.id.0,
                conversation.title,
                conversation.created_at,
                conversation.updated_at,
                conversation.project_id.0
            ],
        )?;
        transaction.execute(
            "DELETE FROM messages WHERE conversation_id = ?1",
            [&conversation.id.0],
        )?;

        for (position, message) in conversation.messages.iter().enumerate() {
            let position = i64::try_from(position)
                .map_err(|_| StorageError::InvalidRecord("too many conversation messages"))?;
            let parts_json = serde_json::to_string(&message.parts)?;
            transaction.execute(
                "INSERT INTO messages
                    (id, conversation_id, position, role, parts_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    message.id.0,
                    message.conversation_id.0,
                    position,
                    role_name(&message.role),
                    parts_json,
                    message.created_at
                ],
            )?;
            for asset_id in message.parts.iter().flat_map(message_part_asset_ids) {
                transaction.execute(
                    "INSERT OR IGNORE INTO message_assets (message_id, asset_id)
                         VALUES (?1, ?2)",
                    params![message.id.0, asset_id.0],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Appends a specific suffix to an existing conversation in one transaction.
    /// An in-flight steered task permits only settlement from its current owner window.
    ///
    /// # Errors
    /// Returns an error for a stale tail, unavailable owner, invalid record or database failure.
    pub fn append_conversation_suffix(
        &mut self,
        conversation: &Conversation,
        previous_len: usize,
        owner_request: Option<&RequestId>,
        automatic_title: Option<(&str, &str)>,
    ) -> Result<(), StorageError> {
        validate_conversation(conversation)?;
        let (previous, suffix) = conversation
            .messages
            .split_at_checked(previous_len)
            .ok_or(StorageError::InvalidRecord("invalid history suffix"))?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let available: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations c WHERE c.id=?1 AND c.project_id=?2
              AND NOT EXISTS (
                SELECT 1 FROM steering_tasks t LEFT JOIN steering_owner_windows w ON w.task_id=t.id
                WHERE t.conversation_id=c.id
                  AND (t.state='active' OR w.id IS NOT NULL)
                  AND (w.id IS NULL OR ?3 IS NULL OR t.id<>?3)
              ))",
            params![
                conversation.id.0,
                conversation.project_id.0,
                owner_request.map(|request| &request.0)
            ],
            |row| row.get(0),
        )?;
        if !available {
            return Err(StorageError::InvalidRecord(
                "conversation history is unavailable for append",
            ));
        }
        let tail = tx.query_row(
            "SELECT position,id FROM messages WHERE conversation_id=?1 ORDER BY position DESC LIMIT 1",
            [&conversation.id.0], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        let previous_len = i64::try_from(previous_len)
            .map_err(|_| StorageError::InvalidRecord("too many conversation messages"))?;
        let expected_tail = previous
            .last()
            .map(|message| (previous_len - 1, message.id.0.as_str()));
        if tail.as_ref().map(|(position, id)| (*position, id.as_str())) != expected_tail {
            return Err(StorageError::InvalidRecord(
                "stale conversation history tail",
            ));
        }
        for message in suffix {
            append_message(&tx, &conversation.id, message)?;
        }
        if let Some((prior, next)) = automatic_title {
            validate_conversation_title(next)?;
            tx.execute(
                "UPDATE conversations SET title=?3 WHERE id=?1 AND title=?2",
                params![conversation.id.0, prior, next],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a user-requested undo against its existing tool result by stable message ID.
    ///
    /// # Errors
    /// Returns an error if the scoped write record is missing or the result conflicts.
    pub fn record_filesystem_undo(
        &mut self,
        project: &ProjectId,
        conversation: &ConversationId,
        message: &MessageId,
        call: &ToolCallId,
        result: FilesystemUndoResult,
        updated_at: &str,
    ) -> Result<(), StorageError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let json: String = tx.query_row(
            "SELECT m.parts_json FROM messages m JOIN conversations c ON c.id=m.conversation_id
             WHERE m.id=?1 AND c.id=?2 AND c.project_id=?3 AND m.role='tool'",
            params![message.0, conversation.0, project.0],
            |row| row.get(0),
        )?;
        let mut parts: Vec<MessagePart> = serde_json::from_str(&json)?;
        if !parts.iter().any(|part| matches!(part, MessagePart::FilesystemWriteRecord { write_call_id, .. } if write_call_id == call)) {
            return Err(StorageError::InvalidRecord("filesystem undo has no matching write record"));
        }
        for part in &parts {
            if let MessagePart::FilesystemUndo {
                write_call_id,
                result: existing,
            } = part
                && write_call_id == call
            {
                return if *existing == result {
                    Ok(())
                } else {
                    Err(StorageError::InvalidRecord(
                        "filesystem undo already recorded",
                    ))
                };
            }
        }
        parts.push(MessagePart::FilesystemUndo {
            write_call_id: call.clone(),
            result,
        });
        tx.execute(
            "UPDATE messages SET parts_json=?2 WHERE id=?1",
            params![message.0, serde_json::to_string(&parts)?],
        )?;
        tx.execute(
            "UPDATE conversations SET updated_at=MAX(updated_at,?2) WHERE id=?1",
            params![conversation.0, updated_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Checks a conversation binding without loading its messages.
    ///
    /// # Errors
    /// Returns an error if the database query fails.
    pub fn conversation_in_project(
        &self,
        conversation_id: &ConversationId,
        project_id: &ProjectId,
    ) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1 AND project_id = ?2)",
            params![conversation_id.0, project_id.0],
            |row| row.get(0),
        )?)
    }

    /// Loads a complete conversation in its persisted message order.
    ///
    /// # Errors
    ///
    /// Returns an error when stored roles or message parts are malformed, or
    /// the database read fails.
    pub fn conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<Conversation>, StorageError> {
        let header = self
            .connection
            .query_row(
                "SELECT project_id, title, created_at, updated_at
                 FROM conversations WHERE id = ?1",
                [&conversation_id.0],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((project_id, title, created_at, updated_at)) = header else {
            return Ok(None);
        };

        let mut statement = self.connection.prepare(
            "SELECT id, role, parts_json, created_at
             FROM messages WHERE conversation_id = ?1 ORDER BY position",
        )?;
        let rows = statement.query_map([&conversation_id.0], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut messages = Vec::new();
        for row in rows {
            let (id, role, parts_json, message_created_at) = row?;
            messages.push(Message {
                id: ipc_types::MessageId(id),
                conversation_id: conversation_id.clone(),
                role: parse_role(&role)?,
                parts: serde_json::from_str(&parts_json)?,
                created_at: message_created_at,
            });
        }

        Ok(Some(Conversation {
            id: conversation_id.clone(),
            project_id: ProjectId(project_id),
            title,
            messages,
            created_at,
            updated_at,
        }))
    }

    /// Loads the exact model release bound to a conversation.
    ///
    /// # Errors
    ///
    /// Returns an error for an incomplete stored identity or database failure.
    pub fn conversation_model(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<ModelSelection>, StorageError> {
        self.connection
            .query_row(
                "SELECT model_id, model_version FROM conversations WHERE id = ?1",
                [&conversation_id.0],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .optional()?
            .map(|(id, version)| match (id, version) {
                (Some(model_id), Some(model_version)) => Ok(Some(ModelSelection {
                    model_id,
                    model_version,
                })),
                (None, None) => Ok(None),
                _ => Err(StorageError::InvalidRecord(
                    "conversation model identity is incomplete",
                )),
            })
            .transpose()
            .map(Option::flatten)
    }

    /// Atomically binds a conversation to one exact catalogue release.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid identity or transaction failure.
    pub fn set_conversation_model(
        &mut self,
        conversation_id: &ConversationId,
        selection: &ModelSelection,
    ) -> Result<bool, StorageError> {
        self.update_conversation_model(conversation_id, selection, None)
    }

    /// Records a retirement notice with the replacement, if the retired choice still owns the chat.
    ///
    /// # Errors
    /// Returns an error if the replacement or transaction is invalid.
    pub fn replace_retired_conversation_model(
        &mut self,
        conversation_id: &ConversationId,
        retired: &ModelSelection,
        successor: &ModelSelection,
    ) -> Result<bool, StorageError> {
        self.update_conversation_model(conversation_id, successor, Some(retired))
    }

    /// Returns whether this chat was automatically moved from retired Glimmer.
    ///
    /// # Errors
    /// Returns an error if the record cannot be read.
    pub fn conversation_glimmer_replaced(&self, id: &ConversationId) -> Result<bool, StorageError> {
        Ok(self
            .connection
            .query_row(
                "SELECT glimmer_replaced FROM conversations WHERE id = ?1",
                [&id.0],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    fn update_conversation_model(
        &mut self,
        conversation_id: &ConversationId,
        selection: &ModelSelection,
        retired: Option<&ModelSelection>,
    ) -> Result<bool, StorageError> {
        if selection.model_id.is_empty() || selection.model_version.is_empty() {
            return Err(StorageError::InvalidRecord(
                "model identity must not be empty",
            ));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE conversations SET model_id = ?1, model_version = ?2,
                 glimmer_replaced = CASE WHEN ?4 IS NOT NULL THEN 1 ELSE glimmer_replaced END
             WHERE id = ?3 AND (model_id IS NOT ?1 OR model_version IS NOT ?2)
               AND (?4 IS NULL OR (model_id = ?4 AND model_version = ?5))",
            params![
                selection.model_id,
                selection.model_version,
                conversation_id.0,
                retired.map(|model| &model.model_id),
                retired.map(|model| &model.model_version),
            ],
        )?;
        if changed != 0 {
            transaction.execute(
                "DELETE FROM semantic_compaction_checkpoints WHERE conversation_id = ?1",
                [&conversation_id.0],
            )?;
            transaction.execute(
                "DELETE FROM rich_evidence_checkpoints WHERE conversation_id = ?1",
                [&conversation_id.0],
            )?;
        }
        transaction.commit()?;
        Ok(changed != 0)
    }

    /// Lists conversations newest-first without loading message bodies.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query or record decoding fails.
    pub fn conversations(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<ConversationSummary>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, title, updated_at FROM conversations
             WHERE project_id = ?1 ORDER BY updated_at DESC, id ASC",
        )?;
        let rows = statement.query_map([&project_id.0], |row| {
            Ok(ConversationSummary {
                id: ConversationId(row.get(0)?),
                project_id: project_id.clone(),
                title: row.get(1)?,
                updated_at: row.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Renames a conversation and moves it to the top of the recent-history order.
    ///
    /// # Errors
    ///
    /// Returns an error when the title or timestamp is invalid, or the update fails.
    pub fn rename_conversation(
        &self,
        conversation_id: &ConversationId,
        title: &str,
        updated_at: &str,
    ) -> Result<Option<ConversationSummary>, StorageError> {
        validate_conversation_title(title)?;
        if conversation_id.0.is_empty() || updated_at.is_empty() {
            return Err(StorageError::InvalidRecord(
                "conversation identifiers and timestamps must not be empty",
            ));
        }
        let changed = self.connection.execute(
            "UPDATE conversations SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, updated_at, conversation_id.0],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let project_id = self.connection.query_row(
            "SELECT project_id FROM conversations WHERE id = ?1",
            [&conversation_id.0],
            |row| row.get::<_, String>(0).map(ProjectId),
        )?;
        Ok(Some(ConversationSummary {
            id: conversation_id.clone(),
            project_id,
            title: title.to_owned(),
            updated_at: updated_at.to_owned(),
        }))
    }
}

pub(super) fn message_part_asset_ids(part: &MessagePart) -> Vec<&AssetId> {
    match part {
        MessagePart::Asset { asset_id } => vec![asset_id],
        MessagePart::ToolResult { result } => match &result.outcome {
            ipc_types::ToolOutcome::Completed { content } => content
                .iter()
                .filter_map(|part| match part {
                    ipc_types::ToolResultPart::Asset { asset_id } => Some(asset_id),
                    ipc_types::ToolResultPart::Text { .. }
                    | ipc_types::ToolResultPart::Json { .. } => None,
                })
                .collect(),
            ipc_types::ToolOutcome::Failed { .. } => Vec::new(),
        },
        MessagePart::Activity { .. }
        | MessagePart::Reasoning { .. }
        | MessagePart::Text { .. }
        | MessagePart::ToolCall { .. }
        | MessagePart::FilesystemUndo { .. }
        | MessagePart::FilesystemWriteRecord { .. } => Vec::new(),
    }
}

fn validate_conversation(conversation: &Conversation) -> Result<(), StorageError> {
    if conversation.id.0.is_empty()
        || conversation.project_id.0.is_empty()
        || conversation.created_at.is_empty()
        || conversation.updated_at.is_empty()
    {
        return Err(StorageError::InvalidRecord(
            "conversation identifiers and timestamps must not be empty",
        ));
    }
    validate_conversation_title(&conversation.title)?;
    if conversation
        .messages
        .iter()
        .any(|message| message.conversation_id != conversation.id || message.id.0.is_empty())
    {
        return Err(StorageError::InvalidRecord(
            "message identifiers must be non-empty and match their conversation",
        ));
    }
    Ok(())
}

fn validate_conversation_title(title: &str) -> Result<(), StorageError> {
    if title.is_empty() || title.trim() != title || title.len() > MAX_CONVERSATION_TITLE_BYTES {
        return Err(StorageError::InvalidRecord(
            "conversation title must be non-empty, trimmed and within the size limit",
        ));
    }
    Ok(())
}

pub(super) const fn role_name(role: &MessageRole) -> &'static str {
    match role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}
fn parse_role(role: &str) -> Result<MessageRole, StorageError> {
    match role {
        "user" => Ok(MessageRole::User),
        "assistant" => Ok(MessageRole::Assistant),
        "tool" => Ok(MessageRole::Tool),
        _ => Err(StorageError::CorruptDatabase),
    }
}

pub(super) fn append_message(
    tx: &Transaction<'_>,
    conversation: &ConversationId,
    message: &Message,
) -> Result<(), StorageError> {
    if message.conversation_id != *conversation {
        return Err(StorageError::InvalidRecord(
            "steering message scope mismatch",
        ));
    }
    let position: i64 = tx
        .query_row(
            "SELECT position FROM messages WHERE conversation_id=?1 ORDER BY position DESC LIMIT 1",
            [&conversation.0],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(-1);
    let position = position
        .checked_add(1)
        .ok_or(StorageError::CorruptDatabase)?;
    tx.execute(
        "INSERT INTO messages(id,conversation_id,position,role,parts_json,created_at)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            message.id.0,
            conversation.0,
            position,
            role_name(&message.role),
            serde_json::to_string(&message.parts)?,
            message.created_at
        ],
    )?;
    for asset in message.parts.iter().flat_map(message_part_asset_ids) {
        tx.execute(
            "INSERT OR IGNORE INTO message_assets(message_id,asset_id) VALUES (?1,?2)",
            params![message.id.0, asset.0],
        )?;
    }
    tx.execute(
        "UPDATE conversations SET updated_at=MAX(updated_at,?2) WHERE id=?1",
        params![conversation.0, message.created_at],
    )?;
    Ok(())
}
