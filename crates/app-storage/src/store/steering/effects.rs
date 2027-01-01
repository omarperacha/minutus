use rusqlite::{OptionalExtension, params};

use super::{
    ApplicationStore, EffectDisposition, SteeringEffect, SteeringScope, StorageError, scoped_task,
    validate_key, validate_scope,
};

impl ApplicationStore {
    /// Persists a reference supplied by the owning broker, including late outcomes.
    ///
    /// Only a recorded pass can originate a reference. This does not grant authority
    /// to execute an effect and stores no approval or payload material.
    ///
    /// # Errors
    /// Returns scope, ownership, transition or database errors.
    pub fn record_steering_effect(
        &mut self,
        scope: &SteeringScope,
        pass_id: &str,
        effect: &SteeringEffect,
    ) -> Result<(), StorageError> {
        for key in [pass_id, effect.owner.as_str(), effect.attempt_id.as_str()] {
            validate_key(key)?;
        }
        self.steering_transaction(|tx| {
            if scoped_task(tx, scope)?.is_none() {
                return Err(StorageError::InvalidRecord("steering task unavailable"));
            }
            let existing: Option<(String, String, String)> = tx.query_row(
                "SELECT task_id,pass_id,disposition FROM steering_effects WHERE owner=?1 AND attempt_id=?2",
                params![effect.owner,effect.attempt_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            ).optional()?;
            if let Some((task, pass, disposition)) = existing {
                if task != scope.task_id.0 || pass != pass_id {
                    return Err(StorageError::InvalidRecord("effect attempt belongs to another pass"));
                }
                let disposition = EffectDisposition::parse(&disposition)?;
                if disposition == effect.disposition {
                    return Ok(());
                }
                if disposition != EffectDisposition::Unresolved {
                    return Err(StorageError::InvalidRecord("terminal effect disposition cannot be replaced"));
                }
                tx.execute(
                    "UPDATE steering_effects SET disposition=?3 WHERE owner=?1 AND attempt_id=?2",
                    params![effect.owner,effect.attempt_id,effect.disposition.wire()],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO steering_effects(task_id,pass_id,owner,attempt_id,disposition) VALUES (?1,?2,?3,?4,?5)",
                    params![scope.task_id.0,pass_id,effect.owner,effect.attempt_id,effect.disposition.wire()],
                )?;
            }
            if effect.disposition == EffectDisposition::Verified {
                tx.execute(
                    "UPDATE steering_passes SET worked=1 WHERE task_id=?1 AND pass_id=?2",
                    params![scope.task_id.0,pass_id],
                )?;
            }
            Ok(())
        })
    }

    /// Reads durable references from this task and its explicit predecessors.
    ///
    /// # Errors
    /// Returns invalid stored dispositions or database errors.
    pub fn steering_effects(
        &self,
        scope: &SteeringScope,
    ) -> Result<Vec<SteeringEffect>, StorageError> {
        validate_scope(scope)?;
        let mut statement = self.connection.prepare(
            "WITH RECURSIVE chain(id,predecessor) AS (
                SELECT t.id,t.predecessor FROM steering_tasks t JOIN conversations c ON t.conversation_id=c.id
                WHERE t.id=?1 AND c.id=?2 AND c.project_id=?3
                UNION
                SELECT t.id,t.predecessor FROM steering_tasks t JOIN chain c ON t.id=c.predecessor
                WHERE t.conversation_id=?2
             )
             SELECT e.owner,e.attempt_id,e.disposition FROM steering_effects e
             JOIN chain c ON e.task_id=c.id ORDER BY e.owner,e.attempt_id",
        )?;
        let rows = statement.query_map(
            params![scope.task_id.0, scope.conversation_id.0, scope.project_id.0],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (owner, attempt_id, disposition) = row?;
            Ok(SteeringEffect {
                owner,
                attempt_id,
                disposition: EffectDisposition::parse(&disposition)?,
            })
        })
        .collect()
    }
}

impl EffectDisposition {
    const fn wire(self) -> &'static str {
        match self {
            Self::Unresolved => "unresolved",
            Self::Verified => "verified",
            Self::Consumed => "consumed",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "unresolved" => Ok(Self::Unresolved),
            "verified" => Ok(Self::Verified),
            "consumed" => Ok(Self::Consumed),
            _ => Err(StorageError::CorruptDatabase),
        }
    }
}
