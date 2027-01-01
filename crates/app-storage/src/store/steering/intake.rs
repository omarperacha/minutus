use ipc_types::{MAX_CHAT_TEXT_BYTES, MessageId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest as _, Sha256};

use super::{
    ApplicationStore, JOURNAL_LIMIT, SteeringOutcome, SteeringProgress, SteeringReceipt,
    SteeringScope, SteeringTaskState, StorageError, scoped_task, validate_key,
};

impl ApplicationStore {
    /// Binds one send to its disposition and commits accepted input in order.
    ///
    /// # Errors
    /// Returns invalid input or database errors. After an ambiguous error, look up
    /// the same send and text before deciding whether it was accepted.
    pub fn accept_steering_turn(
        &mut self,
        scope: &SteeringScope,
        send_id: &str,
        text: &str,
        message_id: &MessageId,
        received_at: &str,
    ) -> Result<SteeringReceipt, StorageError> {
        validate_key(message_id.0.as_str())?;
        validate_timestamp(received_at)?;
        let commitment = commitment(send_id, text)?;
        self.steering_transaction(|tx| {
            accept(
                tx,
                scope,
                send_id,
                text,
                &commitment,
                message_id,
                received_at,
            )
        })
    }

    /// Looks up a send independently of live task ownership.
    ///
    /// # Errors
    /// Returns invalid input or database errors.
    pub fn steering_receipt(
        &self,
        scope: &SteeringScope,
        send_id: &str,
        text: &str,
    ) -> Result<SteeringReceipt, StorageError> {
        let commitment = commitment(send_id, text)?;
        let snapshot = self.connection.unchecked_transaction()?;
        let (receipt, _) = lookup(&snapshot, scope, send_id, &commitment)?;
        snapshot.commit()?;
        Ok(receipt)
    }
}

fn commitment(send_id: &str, text: &str) -> Result<String, StorageError> {
    validate_key(send_id)?;
    if text.trim().is_empty() || text.len() > MAX_CHAT_TEXT_BYTES || text.contains('\0') {
        return Err(StorageError::InvalidRecord("invalid steering text"));
    }
    Ok(format!("{:x}", Sha256::digest(text.as_bytes())))
}

pub(super) fn validate_timestamp(value: &str) -> Result<(), StorageError> {
    validate_key(value)
}

fn accept(
    tx: &Transaction<'_>,
    scope: &SteeringScope,
    send_id: &str,
    text: &str,
    commitment: &str,
    id: &MessageId,
    received_at: &str,
) -> Result<SteeringReceipt, StorageError> {
    let (mut receipt, stored) = lookup(tx, scope, send_id, commitment)?;
    if stored {
        return Ok(receipt);
    }
    match receipt.outcome {
        SteeringOutcome::Unknown => {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1)",
                [&id.0],
                |row| row.get(0),
            )? {
                return Err(StorageError::InvalidRecord(
                    "steering message identity is already in use",
                ));
            }
            let revision: u32 = tx.query_row(
                "UPDATE steering_tasks SET revision=revision+1 WHERE id=?1 AND state='active'
                 RETURNING revision",
                [&scope.task_id.0],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO steering_receipts(task_id,send_id,commitment,disposition,revision,message_id,pending_text,received_at)
                 VALUES (?1,?2,?3,'accepted',?4,?5,?6,?7)",
                params![scope.task_id.0,send_id,commitment,revision,id.0,text,received_at],
            )?;
            receipt.outcome = SteeringOutcome::Accepted {
                revision,
                message_id: id.clone(),
            };
            receipt.progress = Some(SteeringProgress {
                pass_id: None,
                worked_on: false,
            });
        }
        SteeringOutcome::Closed(state) => {
            tx.execute(
                "INSERT INTO steering_receipts(task_id,send_id,commitment,disposition,received_at)
                 VALUES (?1,?2,?3,?4,?5)",
                params![
                    scope.task_id.0,
                    send_id,
                    commitment,
                    state.wire(),
                    received_at
                ],
            )?;
        }
        _ => {}
    }
    Ok(receipt)
}

fn lookup(
    connection: &Connection,
    scope: &SteeringScope,
    send_id: &str,
    commitment: &str,
) -> Result<(SteeringReceipt, bool), StorageError> {
    let Some(task) = scoped_task(connection, scope)? else {
        return Ok((
            SteeringReceipt {
                outcome: SteeringOutcome::Unavailable,
                current_state: None,
                progress: None,
            },
            false,
        ));
    };
    let row = connection
        .query_row(
            "SELECT r.commitment,r.disposition,r.revision,r.message_id,r.incorporated_pass,
                EXISTS(SELECT 1 FROM steering_passes p WHERE p.task_id=r.task_id AND p.revision>=r.revision AND p.worked=1)
         FROM steering_receipts r
         WHERE r.task_id=?1 AND r.send_id=?2",
            params![scope.task_id.0, send_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<u32>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let (outcome, progress, stored) = match row {
        Some((stored, ..)) if stored != commitment => (SteeringOutcome::Conflict, None, true),
        Some((_, disposition, Some(revision), Some(id), pass_id, worked_on))
            if disposition == "accepted" =>
        {
            (
                SteeringOutcome::Accepted {
                    revision,
                    message_id: MessageId(id),
                },
                Some(SteeringProgress { pass_id, worked_on }),
                true,
            )
        }
        Some((_, disposition, None, None, None, false)) => {
            let state = SteeringTaskState::parse(&disposition)?;
            if state == SteeringTaskState::Active {
                return Err(StorageError::CorruptDatabase);
            }
            (SteeringOutcome::Closed(state), None, true)
        }
        Some(_) => return Err(StorageError::CorruptDatabase),
        None => {
            let count: u32 = connection.query_row(
                "SELECT COUNT(*) FROM steering_receipts WHERE task_id=?1",
                [&scope.task_id.0],
                |row| row.get(0),
            )?;
            let disposition = match (count >= JOURNAL_LIMIT, task.state) {
                (true, _) => SteeringOutcome::Full,
                (false, SteeringTaskState::Active) => {
                    if super::owner_window::owner_window_open(connection, &scope.task_id)? {
                        SteeringOutcome::OperationUnavailable
                    } else {
                        SteeringOutcome::Unknown
                    }
                }
                (false, state) => SteeringOutcome::Closed(state),
            };
            (disposition, None, false)
        }
    };
    Ok((
        SteeringReceipt {
            outcome,
            current_state: Some(task.state),
            progress,
        },
        stored,
    ))
}
