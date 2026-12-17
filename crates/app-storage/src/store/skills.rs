use ipc_types::{InstalledSkill, SkillDetails};
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::{ApplicationStore, StorageError};

const COLUMNS: &str = "id, name, revision, details, enabled, explicit_only";

fn installed(row: &Row<'_>) -> rusqlite::Result<InstalledSkill> {
    let details: SkillDetails =
        serde_json::from_str(&row.get::<_, String>(3)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    if details.name != row.get::<_, String>(1)? || details.revision != row.get::<_, String>(2)? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(InstalledSkill {
        id: row.get(0)?,
        details,
        enabled: row.get(4)?,
        explicit_only: row.get(5)?,
    })
}

impl ApplicationStore {
    /// Lists installed skills without reading their snapshot bytes.
    ///
    /// # Errors
    /// Returns a storage error on database or record validation failure.
    pub fn installed_skills(&self) -> Result<Vec<InstalledSkill>, StorageError> {
        let mut query = self.connection.prepare(&format!(
            "SELECT {COLUMNS} FROM installed_skills ORDER BY name LIMIT 128"
        ))?;
        Ok(query
            .query_map([], installed)?
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// Reads an installed skill and its snapshot together.
    ///
    /// # Errors
    /// Returns a storage error on database or record validation failure.
    pub fn installed_skill_snapshot(
        &self,
        id: &str,
    ) -> Result<Option<(InstalledSkill, Vec<u8>)>, StorageError> {
        Ok(self
            .connection
            .query_row(
                &format!("SELECT {COLUMNS}, snapshot FROM installed_skills WHERE id = ?1"),
                [id],
                |row| Ok((installed(row)?, row.get(6)?)),
            )
            .optional()?)
    }

    /// Checks the live availability of the exact installed skill revision.
    ///
    /// # Errors
    /// Returns a storage error if the check fails.
    pub fn skill_enabled(
        &self,
        id: &str,
        revision: &str,
        model_selected: bool,
    ) -> Result<bool, StorageError> {
        Ok(self
            .connection
            .query_row(
                "SELECT enabled AND (NOT ?3 OR NOT explicit_only) FROM installed_skills WHERE id = ?1 AND revision = ?2",
                params![id, revision, model_selected],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Publishes or replaces exactly the reviewed skill revision in one transaction.
    ///
    /// # Errors
    /// Returns a storage error on database or serialization failure.
    pub fn publish_skill(
        &mut self,
        id: &str,
        details: &SkillDetails,
        snapshot: &[u8],
        expected: Option<(&str, &str)>,
    ) -> Result<bool, StorageError> {
        let json = serde_json::to_string(details)
            .map_err(|_| StorageError::InvalidRecord("invalid skill details"))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = if let Some((previous_id, previous_revision)) = expected {
            transaction.execute(
                "UPDATE installed_skills SET revision = ?1, details = ?2, snapshot = ?3 WHERE name = ?4 AND id = ?5 AND revision = ?6",
                params![details.revision, json, snapshot, details.name, previous_id, previous_revision],
            )?
        } else {
            transaction.execute(
                "INSERT INTO installed_skills(id, name, revision, details, snapshot, enabled, explicit_only)
                 SELECT ?1, ?2, ?3, ?4, ?5, 1, 0
                 WHERE (SELECT count(*) FROM installed_skills) < 128 ON CONFLICT(name) DO NOTHING",
                params![id, details.name, details.revision, json, snapshot],
            )?
        };
        transaction.commit()?;
        Ok(changed == 1)
    }

    /// Changes the availability of exactly the specified installed revision.
    ///
    /// # Errors
    /// Returns a storage error if the update fails.
    pub fn set_skill_availability(
        &self,
        id: &str,
        revision: &str,
        enabled: bool,
        explicit_only: bool,
    ) -> Result<bool, StorageError> {
        Ok(self.connection.execute(
            "UPDATE installed_skills SET enabled = ?1, explicit_only = ?2 WHERE id = ?3 AND revision = ?4",
            params![enabled, explicit_only, id, revision],
        )? == 1)
    }

    /// Removes the specified revision and its owned snapshot atomically.
    ///
    /// # Errors
    /// Returns a storage error if removal fails.
    pub fn remove_skill(&self, id: &str, revision: &str) -> Result<bool, StorageError> {
        Ok(self.connection.execute(
            "DELETE FROM installed_skills WHERE id = ?1 AND revision = ?2",
            params![id, revision],
        )? == 1)
    }
}
