//! Durable exclusion for a running owner whose final effect handoff is not qualified.

use ipc_types::{ConversationId, ProjectId, RequestId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{ApplicationStore, SteeringScope, StorageError, validate_key};

/// Dispatch identity captured before inference can produce owner work.
#[derive(Debug)]
pub enum SteeringDispatch {
    /// The request has no steering task in this conversation.
    Ordinary,
    /// The request has no current bound pass and must not dispatch.
    Stale,
    /// A bound pass has a concrete input revision.
    Current(SteeringPass),
}

/// Exact prompt admission used to validate later owner entry.
#[derive(Debug)]
pub struct SteeringPass {
    scope: SteeringScope,
    pass_id: String,
    revision: u32,
}

/// Process-owned token for one conservative effect window.
#[derive(Debug)]
pub struct SteeringOwnerWindow {
    task_id: RequestId,
    id: String,
}

/// A durable possible file publication owned by the native skill save path.
pub struct SteeringArtifactAttempt {
    id: String,
}

impl ApplicationStore {
    /// Reads exact bound pass identity at the start of a host round.
    ///
    /// # Errors
    /// Returns a storage error if the scope cannot be checked.
    pub fn steering_dispatch(
        &self,
        scope: SteeringScope,
    ) -> Result<SteeringDispatch, StorageError> {
        super::validate_scope(&scope)?;
        let record = self
            .connection
            .query_row(
                "SELECT t.id,p.pass_id,p.revision
             FROM conversations c LEFT JOIN steering_tasks t ON t.conversation_id=c.id
                 AND (t.id=?3 OR t.state='active'
                     OR EXISTS(SELECT 1 FROM steering_owner_windows w WHERE w.task_id=t.id))
             LEFT JOIN steering_passes p ON p.task_id=t.id AND p.pass_id=t.pass_id
                 AND p.revision=t.revision AND t.state='active'
             WHERE c.id=?1 AND c.project_id=?2
                AND NOT EXISTS(
                    SELECT 1 FROM steering_effects e JOIN steering_tasks owner ON owner.id=e.task_id
                    WHERE owner.conversation_id=c.id AND e.owner IN ('unqualified-owner-window','skill-artifact-save')
                        AND e.disposition='unresolved'
                )
             ORDER BY (t.id=?3) DESC LIMIT 1",
                params![scope.conversation_id.0, scope.project_id.0, scope.task_id.0],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<u32>>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(match record {
            Some((Some(task), Some(pass_id), Some(revision))) if task == scope.task_id.0 => {
                SteeringDispatch::Current(SteeringPass {
                    scope,
                    pass_id,
                    revision,
                })
            }
            Some((None, _, _)) => SteeringDispatch::Ordinary,
            _ => SteeringDispatch::Stale,
        })
    }

    /// Orders entry to an unqualified owner against Steer and Stop.
    ///
    /// # Errors
    /// Returns a storage error if entry cannot be decided durably.
    pub fn enter_steering_owner_window(
        &mut self,
        pass: &SteeringPass,
        window_id: String,
    ) -> Result<Option<SteeringOwnerWindow>, StorageError> {
        validate_key(&window_id)?;
        self.steering_transaction(|tx| {
            if unresolved_predecessor_window(tx, &pass.scope.task_id)? {
                return Ok(None);
            }
            let changed = tx.execute(
                "INSERT INTO steering_owner_windows(id,task_id,pass_id)
                 SELECT ?1,t.id,p.pass_id FROM steering_tasks t
                 JOIN conversations c ON c.id=t.conversation_id
                 JOIN steering_passes p ON p.task_id=t.id AND p.pass_id=t.pass_id AND p.revision=t.revision
                 WHERE c.id=?2 AND c.project_id=?3 AND t.id=?4 AND p.pass_id=?5 AND t.revision=?6 AND t.state='active'
                 AND NOT EXISTS (SELECT 1 FROM steering_owner_windows w WHERE w.task_id=t.id )",
                params![window_id,pass.scope.conversation_id.0,pass.scope.project_id.0, pass.scope.task_id.0,pass.pass_id,pass.revision],
            )?;
            Ok((changed == 1).then(|| SteeringOwnerWindow { task_id: pass.scope.task_id.clone(), id: window_id }))
        })
    }

    /// Ends an owner window after its synchronous owner returns.
    ///
    /// # Errors
    /// A failed write leaves the window unavailable until recovery.
    pub fn leave_steering_owner_window(
        &mut self,
        window: SteeringOwnerWindow,
    ) -> Result<(), StorageError> {
        let SteeringOwnerWindow { task_id, id } = window;
        let pending = self.pending_owner_uncertainty.contains(&task_id.0);
        self.steering_transaction(|tx| {
            if pending {
                retain_unresolved_windows(tx, Some(&task_id))?;
            }
            tx.execute(
                "DELETE FROM steering_owner_windows WHERE task_id=?1 AND id=?2",
                params![task_id.0, id],
            )?;
            Ok(())
        })?;
        self.pending_owner_uncertainty.remove(&task_id.0);
        Ok(())
    }

    /// Admits exact exclusive creation at the native artifact publisher.
    ///
    /// # Errors
    /// Returns errors for invalid commitments or a failure to persist the claim.
    pub fn admit_steering_artifact_save(
        &mut self,
        window: &SteeringOwnerWindow,
        id: String,
        target_commitment: &str,
        content_commitment: &str,
    ) -> Result<Option<SteeringArtifactAttempt>, StorageError> {
        for key in [&id, target_commitment, content_commitment] {
            validate_key(key)?;
        }
        self.steering_transaction(|tx| {
            let claimed = tx.execute(
                "INSERT INTO steering_effects(task_id,pass_id,owner,attempt_id,disposition)
                 SELECT t.id,p.pass_id,'skill-artifact-save',?3,'unresolved'
                 FROM steering_owner_windows w JOIN steering_tasks t ON t.id=w.task_id
                 JOIN steering_passes p ON p.task_id=t.id AND p.pass_id=t.pass_id
                   AND p.pass_id=w.pass_id AND p.revision=t.revision
                 WHERE w.task_id=?1 AND w.id=?2 AND t.state='active'",
                params![window.task_id.0,window.id,id],
            )?;
            if claimed == 0 {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO steering_artifact_attempts(attempt_id,owner,target_commitment,content_commitment)
                 VALUES (?1,'skill-artifact-save',?2,?3)",
                params![id,target_commitment,content_commitment],
            )?;
            Ok(Some(SteeringArtifactAttempt { id }))
        })
    }

    /// Records positive publication after successful file and parent synchronization.
    ///
    /// # Errors
    /// A missing or failed receipt leaves the original possible effect unresolved.
    pub fn verify_steering_artifact_save(
        &mut self,
        attempt: &SteeringArtifactAttempt,
    ) -> Result<(), StorageError> {
        self.steering_transaction(|tx| {
            let updated = tx.execute(
                "UPDATE steering_effects SET disposition='verified'
                 WHERE owner='skill-artifact-save' AND attempt_id=?1 AND disposition IN ('unresolved','verified')",
                [&attempt.id],
            )?;
            if updated != 1 {
                return Err(StorageError::InvalidRecord("skill artifact attempt unavailable"));
            }
            tx.execute(
                "UPDATE steering_passes AS p SET worked=1 WHERE EXISTS(
                   SELECT 1 FROM steering_effects e WHERE e.owner='skill-artifact-save'
                       AND e.attempt_id=?1 AND e.task_id=p.task_id AND e.pass_id=p.pass_id
                 )",
                [&attempt.id],
            )?;
            Ok(())
        })
    }

    /// Retains uncertainty from an owner with a missing or unsuccessful settlement.
    ///
    /// # Errors
    /// A write failure leaves the owner window as the remaining durable evidence.
    pub fn note_steering_owner_uncertainty(
        &mut self,
        task_id: &RequestId,
    ) -> Result<(), StorageError> {
        self.pending_owner_uncertainty.insert(task_id.0.clone());
        self.steering_transaction(|tx| {
            retain_unresolved_windows(tx, Some(task_id))?;
            Ok(())
        })?;
        self.pending_owner_uncertainty.remove(&task_id.0);
        Ok(())
    }

    /// Stops a durable task if the foreground request is registered for steering.
    ///
    /// # Errors
    /// Returns a storage error if the terminal state cannot be read or saved.
    pub fn stop_registered_steering_task(&mut self, id: &RequestId) -> Result<(), StorageError> {
        let scope = self.connection.query_row(
            "SELECT c.project_id,c.id FROM steering_tasks t JOIN conversations c ON c.id=t.conversation_id WHERE t.id=?1",
            [&id.0],
            |row| Ok(SteeringScope {
                project_id: ProjectId(row.get(0)?),
                conversation_id: ConversationId(row.get(1)?),
                task_id: id.clone(),
            }),
        ).optional()?;
        if let Some(scope) = scope {
            self.stop_steering_task(&scope)?;
        }
        Ok(())
    }
}

pub(super) fn owner_window_open(
    tx: &Connection,
    task_id: &RequestId,
) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM steering_owner_windows WHERE task_id=?1 )",
        [&task_id.0],
        |row| row.get(0),
    )?)
}

pub(super) fn recover_owner_windows(tx: &Transaction<'_>) -> Result<(), StorageError> {
    // A process exit does not establish which operations reached their owner.
    retain_unresolved_windows(tx, None)?;
    tx.execute("DELETE FROM steering_owner_windows", [])?;
    Ok(())
}

fn retain_unresolved_windows(
    tx: &Transaction<'_>,
    task: Option<&RequestId>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO steering_effects(task_id,pass_id,owner,attempt_id,disposition)
         SELECT task_id,pass_id,'unqualified-owner-window',id,'unresolved'
         FROM steering_owner_windows WHERE (?1 IS NULL OR task_id=?1)
         ON CONFLICT(owner,attempt_id) DO NOTHING",
        [task.map(|id| id.0.as_str())],
    )?;
    Ok(())
}

fn unresolved_predecessor_window(
    tx: &Transaction<'_>,
    task: &RequestId,
) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "WITH RECURSIVE chain(id,predecessor) AS (
             SELECT id,predecessor FROM steering_tasks WHERE id=?1
             UNION SELECT t.id,t.predecessor FROM steering_tasks t JOIN chain c ON c.predecessor=t.id
         )
         SELECT EXISTS(SELECT 1 FROM steering_effects e JOIN chain c ON c.id=e.task_id
            WHERE e.owner IN ('unqualified-owner-window','skill-artifact-save') AND e.disposition='unresolved')",
        [&task.0],
        |row| row.get(0),
    )?)
}
