//! Durable steering intake and recovery, scoped to one stored conversation.

use ipc_types::{ConversationId, MessageId, ProjectId, RequestId};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{ApplicationStore, StorageError};

mod effects;
mod history;
mod intake;
mod owner_window;
pub use owner_window::{SteeringArtifactAttempt, SteeringDispatch, SteeringOwnerWindow};

#[cfg(test)]
mod tests;

const JOURNAL_LIMIT: u32 = 64;

/// Persisted binding for a single host task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringScope {
    /// Owning project.
    pub project_id: ProjectId,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Unique host task identifier.
    pub task_id: RequestId,
}

/// Durable task state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SteeringTaskState {
    /// Accepting input.
    Active,
    /// Explicitly stopped.
    Stopped,
    /// Final response committed.
    Final,
    /// Interrupted by host recovery.
    Interrupted,
}

/// Scoped task state and current intake revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringTask {
    /// Durable task state.
    pub state: SteeringTaskState,
    /// Number of accepted steering turns in this task.
    pub revision: u32,
    /// Previous task when explicitly continued.
    pub predecessor: Option<RequestId>,
}

/// Original receipt disposition, or an unrecorded scope-derived result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SteeringOutcome {
    /// Durable acceptance, with its stable message identity and position.
    Accepted {
        /// The acceptance revision within the task.
        revision: u32,
        /// Message reserved for this accepted turn.
        message_id: MessageId,
    },
    /// The task was already closed.
    Closed(SteeringTaskState),
    /// The retained per-task journal is full.
    Full,
    /// The supplied ID is already bound to another text.
    Conflict,
    /// The current operation cannot safely accept steering. No input was accepted.
    OperationUnavailable,
    /// The task or conversation is unavailable in this scope.
    Unavailable,
    /// No recorded receipt exists for this input in an active task.
    Unknown,
}

/// Progress reported separately from the original send disposition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringProgress {
    /// Pass that incorporated the accepted turn, if any.
    pub pass_id: Option<String>,
    /// An incorporating pass has a persisted visible answer or verified effect.
    pub worked_on: bool,
}

/// Result of submitting or looking up one send.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringReceipt {
    /// Original disposition or unrecorded lookup result.
    pub outcome: SteeringOutcome,
    /// Current task status independently of the original disposition.
    pub current_state: Option<SteeringTaskState>,
    /// Current progress for recorded accepted turns.
    pub progress: Option<SteeringProgress>,
}

/// Recovered accepted turn, backed by a saved user message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringTurn {
    /// Host task that originally accepted the turn.
    pub task_id: RequestId,
    /// Stable conversation message.
    pub message_id: MessageId,
    /// Acceptance revision in the originating task.
    pub revision: u32,
    /// Exact accepted text.
    pub text: String,
    /// Current incorporation and execution progress.
    pub progress: SteeringProgress,
}

/// Durable state from an effect owner, independent of steering revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectDisposition {
    /// Outcome unresolved. Related work remains blocked at the broker.
    Unresolved,
    /// The owning broker verified the effect.
    Verified,
    /// A one-shot authorisation or attempt was consumed.
    Consumed,
}

/// Reference to an owner-controlled effect attempt or outcome.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteeringEffect {
    /// Opaque broker owner name.
    pub owner: String,
    /// Opaque attempt identity within that broker.
    pub attempt_id: String,
    /// Broker-reported disposition.
    pub disposition: EffectDisposition,
}

impl ApplicationStore {
    /// Registers a task for an existing conversation.
    ///
    /// # Errors
    /// Rejects malformed scope, replacement of a task, or conflicting live ownership.
    pub fn begin_steering_task(&mut self, scope: &SteeringScope) -> Result<(), StorageError> {
        self.steering_transaction(|tx| insert_task(tx, scope, None))
    }

    /// Creates an explicit continuation with no provider or tool dispatch.
    /// A retry for the same predecessor recovers the previously allocated successor.
    ///
    /// # Errors
    /// Rejects an unavailable or active predecessor, reused ID or conflicting live task.
    pub fn continue_steering_task(
        &mut self,
        previous: &SteeringScope,
        next_id: RequestId,
    ) -> Result<SteeringScope, StorageError> {
        self.steering_transaction(|tx| {
            let task = scoped_task(tx, previous)?
                .ok_or(StorageError::InvalidRecord("steering task unavailable"))?;
            if task.state == SteeringTaskState::Active {
                return Err(StorageError::InvalidRecord("steering task is active"));
            }
            let successor = tx
                .query_row(
                    "SELECT id FROM steering_tasks WHERE predecessor=?1 AND conversation_id=?2",
                    params![previous.task_id.0, previous.conversation_id.0],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(id) = successor {
                return Ok(SteeringScope {
                    task_id: RequestId(id),
                    ..previous.clone()
                });
            }
            let next = SteeringScope {
                task_id: next_id,
                ..previous.clone()
            };
            insert_task(tx, &next, Some(&previous.task_id))?;
            Ok(next)
        })
    }

    /// Reads authoritative state without consulting any worker.
    ///
    /// # Errors
    /// Returns invalid-record or database errors.
    pub fn steering_task(
        &self,
        scope: &SteeringScope,
    ) -> Result<Option<SteeringTask>, StorageError> {
        scoped_task(&self.connection, scope)
    }

    fn steering_transaction<T>(
        &mut self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let previous: i64 = self
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        self.connection.pragma_update(None, "synchronous", "FULL")?;
        let result: Result<T, StorageError> = (|| {
            let tx = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = operation(&tx)?;
            tx.commit()?;
            Ok(value)
        })();
        let restore = self.connection.pragma_update(None, "synchronous", previous);
        let value = result?;
        restore?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_steering_ack) {
            return Err(StorageError::InvalidRecord(
                "injected failure after steering commit",
            ));
        }
        Ok(value)
    }
}

fn insert_task(
    tx: &Transaction<'_>,
    scope: &SteeringScope,
    predecessor: Option<&RequestId>,
) -> Result<(), StorageError> {
    validate_scope(scope)?;
    let inserted = tx.execute(
        "INSERT INTO steering_tasks (id, conversation_id, predecessor, state)
         SELECT ?1,c.id,?4,'active' FROM conversations c WHERE c.id=?2 AND c.project_id=?3
         AND NOT EXISTS (SELECT 1 FROM steering_owner_windows w JOIN steering_tasks t
            ON t.id=w.task_id WHERE t.conversation_id=c.id)",
        params![
            scope.task_id.0,
            scope.conversation_id.0,
            scope.project_id.0,
            predecessor.map(|id| id.0.as_str()),
        ],
    )?;
    if inserted != 1 {
        return Err(StorageError::InvalidRecord(
            "steering conversation unavailable",
        ));
    }
    Ok(())
}

fn scoped_task(
    connection: &rusqlite::Connection,
    scope: &SteeringScope,
) -> Result<Option<SteeringTask>, StorageError> {
    validate_scope(scope)?;
    connection
        .query_row(
            "SELECT t.state,t.revision,t.predecessor FROM steering_tasks t
         JOIN conversations c ON t.conversation_id=c.id
         WHERE t.id=?1 AND c.id=?2 AND c.project_id=?3",
            params![scope.task_id.0, scope.conversation_id.0, scope.project_id.0],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
        .map(|(state, revision, predecessor)| {
            Ok(SteeringTask {
                state: SteeringTaskState::parse(&state)?,
                revision,
                predecessor: predecessor.map(RequestId),
            })
        })
        .transpose()
}

fn validate_scope(scope: &SteeringScope) -> Result<(), StorageError> {
    for id in [
        &scope.task_id.0,
        &scope.conversation_id.0,
        &scope.project_id.0,
    ] {
        validate_key(id)?;
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<(), StorageError> {
    if key.is_empty() || key.len() > 128 || key.chars().any(char::is_control) || key.trim() != key {
        return Err(StorageError::InvalidRecord("invalid steering identity"));
    }
    Ok(())
}

impl SteeringTaskState {
    const fn wire(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stopped => "stopped",
            Self::Final => "final",
            Self::Interrupted => "interrupted",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "active" => Ok(Self::Active),
            "stopped" => Ok(Self::Stopped),
            "final" => Ok(Self::Final),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(StorageError::CorruptDatabase),
        }
    }
}
