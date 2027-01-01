use ipc_types::{ConversationId, Message, MessageId, MessagePart, MessageRole};
use rusqlite::{Transaction, params};

use super::{
    ApplicationStore, SteeringProgress, SteeringScope, SteeringTaskState, SteeringTurn,
    StorageError, scoped_task, validate_key, validate_scope,
};
use crate::store::conversations::append_message;

impl ApplicationStore {
    /// Settles accepted input for preparation without marking it incorporated.
    ///
    /// # Errors
    /// Returns a storage error if the scope or its history cannot be checked.
    pub fn prepare_steering_prompt_history(
        &mut self,
        scope: &SteeringScope,
        revision: u32,
    ) -> Result<Option<ipc_types::Conversation>, StorageError> {
        let available = self.steering_transaction(|tx| {
            if !is_current(tx, scope, revision)?
                || super::owner_window::owner_window_open(tx, &scope.task_id)?
            {
                return Ok(false);
            }
            settle_pending(tx, &scope.task_id.0, &scope.conversation_id)?;
            Ok(true)
        })?;
        if available {
            self.conversation(&scope.conversation_id)
        } else {
            Ok(None)
        }
    }

    /// Materialises the exact admitted input and binds its pass if the revision is current.
    ///
    /// # Errors
    /// Returns invalid identifiers or persistence failures.
    pub fn bind_steering_pass(
        &mut self,
        scope: &SteeringScope,
        revision: u32,
        pass_id: &str,
    ) -> Result<bool, StorageError> {
        validate_key(pass_id)?;
        self.steering_transaction(|tx| {
            if !is_current(tx, scope, revision)?
                || super::owner_window::owner_window_open(tx, &scope.task_id)?
            {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO steering_passes(task_id,pass_id,revision) VALUES (?1,?2,?3)",
                params![scope.task_id.0, pass_id, revision],
            )?;
            settle_pending(tx, &scope.task_id.0, &scope.conversation_id)?;
            tx.execute(
                "UPDATE steering_receipts SET incorporated_pass=?2
                 WHERE task_id=?1 AND disposition='accepted' AND revision<=?3",
                params![scope.task_id.0, pass_id, revision],
            )?;
            tx.execute(
                "UPDATE steering_tasks SET pass_id=?2 WHERE id=?1",
                params![scope.task_id.0, pass_id],
            )?;
            Ok(true)
        })
    }

    /// Verifies the current exact pass before generation or terminal delivery.
    ///
    /// # Errors
    /// Returns validation or database failures.
    pub fn steering_pass_is_current(
        &self,
        scope: &SteeringScope,
        revision: u32,
        pass: &str,
    ) -> Result<bool, StorageError> {
        validate_scope(scope)?;
        validate_key(pass)?;
        Ok(self.connection.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM steering_tasks t JOIN conversations c ON c.id=t.conversation_id
                JOIN steering_passes p ON p.task_id=t.id AND p.pass_id=t.pass_id AND p.revision=t.revision
                WHERE t.id=?1 AND c.id=?2 AND c.project_id=?3 AND t.state='active'
                    AND t.revision=?4 AND t.pass_id=?5
            )",
            params![scope.task_id.0, scope.conversation_id.0, scope.project_id.0, revision, pass],
            |row| row.get(0),
        )?)
    }

    /// Commits a final assistant message and terminal disposition atomically.
    ///
    /// # Errors
    /// Returns invalid message or persistence failures.
    pub fn finish_steering_task(
        &mut self,
        scope: &SteeringScope,
        revision: u32,
        pass_id: &str,
        message: &Message,
    ) -> Result<bool, StorageError> {
        validate_key(pass_id)?;
        if message.role != MessageRole::Assistant
            || !message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Text { text } if !text.trim().is_empty()))
            || message.parts.iter().any(|part| {
                !matches!(
                    part,
                    MessagePart::Text { .. } | MessagePart::Reasoning { .. }
                )
            })
        {
            return Err(StorageError::InvalidRecord(
                "steering final must be a visible answer",
            ));
        }
        self.steering_transaction(|tx| {
            if !is_current(tx, scope, revision)?
                || super::owner_window::owner_window_open(tx, &scope.task_id)?
            {
                return Ok(false);
            }
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM steering_tasks t JOIN steering_passes p
                 ON p.task_id=t.id AND p.pass_id=t.pass_id
                 WHERE t.id=?1 AND t.pass_id=?2 AND p.revision=?3)",
                params![scope.task_id.0, pass_id, revision],
                |row| row.get(0),
            )?;
            if !matches {
                return Ok(false);
            }
            append_message(tx, &scope.conversation_id, message)?;
            tx.execute(
                "UPDATE steering_passes SET worked=1 WHERE task_id=?1 AND pass_id=?2",
                params![scope.task_id.0, pass_id],
            )?;
            close(tx, &scope.task_id.0, SteeringTaskState::Final)?;
            Ok(true)
        })
    }

    /// Commits Stop and preserves any accepted input that had not reached a pass.
    ///
    /// # Errors
    /// Returns invalid scope or persistence failures.
    pub fn stop_steering_task(&mut self, scope: &SteeringScope) -> Result<bool, StorageError> {
        self.steering_transaction(|tx| {
            if !scoped_task(tx, scope)?.is_some_and(|task| task.state == SteeringTaskState::Active)
            {
                return Ok(false);
            }
            settle_pending(tx, &scope.task_id.0, &scope.conversation_id)?;
            close(tx, &scope.task_id.0, SteeringTaskState::Stopped)?;
            Ok(true)
        })
    }

    /// Recovers abandoned tasks after the host has established exclusive recovery ownership.
    ///
    /// This transaction materialises pending messages and closes tasks. It has no execution effects.
    ///
    /// # Errors
    /// Returns persistence errors, with no partially recovered batch.
    pub fn recover_steering_after_restart(&mut self) -> Result<usize, StorageError> {
        self.steering_transaction(|tx| {
            super::owner_window::recover_owner_windows(tx)?;
            let mut statement = tx.prepare(
                "SELECT id,conversation_id FROM steering_tasks WHERE state='active' ORDER BY id",
            )?;
            let tasks = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(statement);
            for (task_id, conversation_id) in &tasks {
                settle_pending(tx, task_id, &ConversationId(conversation_id.clone()))?;
                close(tx, task_id, SteeringTaskState::Interrupted)?;
            }
            Ok(tasks.len())
        })
    }

    /// Reads accepted input for the task and its explicit predecessors.
    ///
    /// # Errors
    /// Returns malformed history or database errors. Unavailable scope returns no rows.
    pub fn steering_turns(&self, scope: &SteeringScope) -> Result<Vec<SteeringTurn>, StorageError> {
        validate_scope(scope)?;
        let mut statement = self.connection.prepare(
            "WITH RECURSIVE chain(id,predecessor) AS (
                SELECT t.id,t.predecessor FROM steering_tasks t JOIN conversations c ON t.conversation_id=c.id
                WHERE t.id=?1 AND c.id=?2 AND c.project_id=?3
                UNION
                SELECT t.id,t.predecessor FROM steering_tasks t JOIN chain c ON t.id=c.predecessor
                WHERE t.conversation_id=?2
             )
             SELECT r.task_id,r.revision,r.message_id,r.pending_text,m.parts_json,r.incorporated_pass,EXISTS(SELECT 1 FROM steering_passes p WHERE p.task_id=r.task_id AND p.revision>=r.revision AND p.worked=1)
             FROM steering_receipts r JOIN chain c ON r.task_id=c.id
             LEFT JOIN messages m ON m.id=r.message_id AND m.conversation_id=?2
             WHERE r.disposition='accepted'
             ORDER BY m.position IS NULL,m.position,r.revision",
        )?;
        let rows = statement.query_map(
            params![scope.task_id.0, scope.conversation_id.0, scope.project_id.0],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (task_id, revision, message_id, pending, parts, pass_id, worked_on) = row?;
            let text = match (pending, parts) {
                (Some(text), None) => text,
                (None, Some(parts)) => {
                    let mut parts: Vec<MessagePart> = serde_json::from_str(&parts)?;
                    match (parts.pop(), parts.is_empty()) {
                        (Some(MessagePart::Text { text }), true) => text,
                        _ => return Err(StorageError::CorruptDatabase),
                    }
                }
                _ => return Err(StorageError::CorruptDatabase),
            };
            Ok(SteeringTurn {
                task_id: ipc_types::RequestId(task_id),
                revision,
                message_id: MessageId(message_id),
                text,
                progress: SteeringProgress { pass_id, worked_on },
            })
        })
        .collect()
    }
}

fn is_current(
    tx: &Transaction<'_>,
    scope: &SteeringScope,
    revision: u32,
) -> Result<bool, StorageError> {
    Ok(scoped_task(tx, scope)?
        .is_some_and(|task| task.state == SteeringTaskState::Active && task.revision == revision))
}

fn close(tx: &Transaction<'_>, task: &str, state: SteeringTaskState) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE steering_tasks SET state=?2 WHERE id=?1 AND state='active'",
        params![task, state.wire()],
    )?;
    Ok(())
}

fn settle_pending(
    tx: &Transaction<'_>,
    task: &str,
    conversation: &ConversationId,
) -> Result<(), StorageError> {
    let mut statement = tx.prepare(
        "SELECT message_id,pending_text,received_at FROM steering_receipts
         WHERE task_id=?1 AND pending_text IS NOT NULL ORDER BY revision",
    )?;
    let messages = statement
        .query_map([task], |row| {
            Ok(Message {
                id: MessageId(row.get(0)?),
                conversation_id: conversation.clone(),
                role: MessageRole::User,
                parts: vec![MessagePart::Text { text: row.get(1)? }],
                created_at: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    for message in messages {
        append_message(tx, conversation, &message)?;
        tx.execute(
            "UPDATE steering_receipts SET pending_text=NULL WHERE task_id=?1 AND message_id=?2",
            params![task, message.id.0],
        )?;
    }
    Ok(())
}
