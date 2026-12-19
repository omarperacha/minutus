//! Host-owned skill package acquisition and reviewed snapshot lifecycle.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use ipc_types::{
    InspectedSkill, InstalledSkill, IpcError, SkillGitHubImport, SkillGitHubSelection,
    SkillPreview, SkillSource,
};
use uuid::Uuid;

use crate::AppCore;

mod activation;
pub use activation::{ActiveSkill, SkillPrompt, SkillResource, SkillRunOperation, SkillRunOutcome};
mod discovery;
pub use discovery::{SkillCataloguePrompt, SkillOffer};
mod folder;
mod github;
mod metadata;
mod pdf;
pub use pdf::SkillPdfReview;
mod script;
pub use script::{PreparedPythonSkillScript, PythonSkillResult};
mod snapshot;
mod staging;
pub use staging::{PythonSkillInputReview, StagedPythonSkillFiles};

#[cfg(test)]
mod tests;

const REVIEW_LIFETIME: Duration = Duration::from_mins(15);

#[derive(Default)]
pub(crate) struct Skills {
    acquisition: Mutex<()>,
    pending: Mutex<Pending>,
    active: Mutex<Option<activation::SkillLease>>,
}

#[derive(Default)]
struct Pending {
    review: Option<(Instant, SkillPreview, Vec<u8>)>,
    discovery: Option<(Instant, String, github::Discovery)>,
}

pub(super) fn stale() -> IpcError {
    IpcError::scope_correction(
        "The skill or review changed. Refresh the Skills tab or start a new import.",
    )
}

impl AppCore {
    fn skill_pending(&self) -> Result<MutexGuard<'_, Pending>, IpcError> {
        self.skills.pending.lock().map_err(|_| IpcError::internal())
    }

    fn skill_acquisition(&self) -> Result<MutexGuard<'_, ()>, IpcError> {
        self.skills
            .acquisition
            .try_lock()
            .map_err(|_| IpcError::scope_correction("A skill import is already in progress"))
    }

    fn skill_store(&self) -> Result<MutexGuard<'_, app_storage::ApplicationStore>, IpcError> {
        self.storage.lock().map_err(|_| IpcError::internal())
    }

    /// Lists installed skills and their library settings.
    ///
    /// # Errors
    /// Returns a sanitized storage error on failure.
    pub fn list_skills(&self) -> Result<Vec<InstalledSkill>, IpcError> {
        let mut installed = self
            .skill_store()?
            .installed_skills()
            .map_err(|_| IpcError::internal())?;
        for skill in &mut installed {
            if !skill.details.author_explicit_only
                && metadata::may_have_legacy_invocation_policy(&skill.details)
            {
                // Older registry rows treated the Claude control as an ignored field.
                skill.details.author_explicit_only = self
                    .read_skill_snapshot(&skill.id, &skill.details.revision)
                    .map_or(true, |(verified, _, _)| {
                        verified.details.author_explicit_only
                    });
            }
        }
        Ok(installed)
    }

    /// Stages a skill selected by the native folder picker.
    ///
    /// # Errors
    /// Returns an error for an invalid, unsafe or unreadable package.
    pub fn stage_skill_folder(&self, root: &Path) -> Result<SkillPreview, IpcError> {
        let _guard = self.skill_acquisition()?;
        *self.skill_pending()? = Pending::default();
        let name = root
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| IpcError::invalid_request("Select the skill folder itself"))?
            .to_owned();
        let snapshot = folder::read(root, &self.private_data)?;
        self.stage_skill(
            &snapshot,
            SkillSource::Folder {
                folder: name.clone(),
            },
            &name,
        )
    }

    /// Resolves a user-supplied public GitHub link to a reviewed snapshot or candidate picker.
    ///
    /// # Errors
    /// Returns an error for invalid sources, fetch failures, or packages that fail validation.
    pub fn stage_skill_github(&self, url: &str) -> Result<SkillGitHubImport, IpcError> {
        let _guard = self.skill_acquisition()?;
        *self.skill_pending()? = Pending::default();
        let found = github::discover(url)?;
        if found.folders.len() == 1 {
            let folder = found
                .folders
                .first_key_value()
                .ok_or_else(IpcError::internal)?
                .0;
            let (snapshot, source, name) = found.fetch(folder)?;
            return self
                .stage_skill(&snapshot, source, &name)
                .map(Box::new)
                .map(SkillGitHubImport::Preview);
        }
        let discovery_id = Uuid::now_v7().to_string();
        let result = SkillGitHubSelection {
            discovery_id: discovery_id.clone(),
            repository: found.repository(),
            commit: found.commit.clone(),
            folders: found.folders.keys().cloned().collect(),
        };
        self.skill_pending()?.discovery = Some((Instant::now(), discovery_id, found));
        Ok(SkillGitHubImport::Selection(result))
    }

    /// Stages one previously enumerated candidate from a pinned discovery.
    ///
    /// # Errors
    /// Returns an error if discovery is stale or the snapshot cannot be staged.
    pub fn stage_skill_github_candidate(
        &self,
        discovery_id: &str,
        folder: &str,
    ) -> Result<SkillPreview, IpcError> {
        let _guard = self.skill_acquisition()?;
        let discovery = self
            .skill_pending()?
            .discovery
            .as_ref()
            .filter(|(time, id, _)| time.elapsed() < REVIEW_LIFETIME && id == discovery_id)
            .map(|(_, _, discovery)| discovery.clone())
            .ok_or_else(stale)?;
        let (snapshot, source, name) = discovery.fetch(folder)?;
        {
            let mut pending = self.skill_pending()?;
            if pending
                .discovery
                .as_ref()
                .is_none_or(|(time, id, _)| time.elapsed() >= REVIEW_LIFETIME || id != discovery_id)
            {
                return Err(stale());
            }
            pending.discovery = None;
        }
        self.stage_skill(&snapshot, source, &name)
    }

    fn stage_skill(
        &self,
        snapshot: &snapshot::Snapshot,
        source: SkillSource,
        folder: &str,
    ) -> Result<SkillPreview, IpcError> {
        let bytes = snapshot.encode()?;
        let (details, instructions) =
            snapshot.describe(source, folder, snapshot::revision(&bytes))?;
        let replaces = self
            .list_skills()?
            .into_iter()
            .find(|skill| skill.details.name == details.name);
        let preview = SkillPreview {
            review_id: Uuid::now_v7().to_string(),
            details,
            instructions,
            replaces,
        };
        self.skill_pending()?.review = Some((Instant::now(), preview.clone(), bytes));
        Ok(preview)
    }

    /// Discards the matching review or GitHub discovery, if it is still pending.
    ///
    /// # Errors
    /// Returns an error if the review state is unavailable.
    pub fn discard_skill_review(&self, id: &str) -> Result<(), IpcError> {
        let mut pending = self.skill_pending()?;
        if pending
            .review
            .as_ref()
            .is_some_and(|(_, review, _)| review.review_id == id)
        {
            pending.review = None;
        }
        if pending
            .discovery
            .as_ref()
            .is_some_and(|(_, discovery, _)| discovery == id)
        {
            pending.discovery = None;
        }
        Ok(())
    }

    /// Publishes the matching reviewed bytes. Replacement needs explicit confirmation.
    ///
    /// # Errors
    /// Returns an error if review is stale, replacement was not confirmed, or storage fails.
    pub fn confirm_skill_install(&self, review_id: &str, replace: bool) -> Result<(), IpcError> {
        let mut pending = self.skill_pending()?;
        let (_, preview, bytes) = pending
            .review
            .as_ref()
            .filter(|(time, review, _)| {
                time.elapsed() < REVIEW_LIFETIME && review.review_id == review_id
            })
            .ok_or_else(stale)?;
        if preview.replaces.is_some() != replace {
            return Err(stale());
        }
        if snapshot::revision(bytes) != preview.details.revision {
            return Err(IpcError::internal());
        }
        let expected = preview
            .replaces
            .as_ref()
            .map(|old| (old.id.as_str(), old.details.revision.as_str()));
        let active = self
            .skills
            .active
            .lock()
            .map_err(|_| IpcError::internal())?;
        if !self
            .skill_store()?
            .publish_skill(
                &Uuid::now_v7().to_string(),
                &preview.details,
                bytes,
                expected,
            )
            .map_err(|_| IpcError::internal())?
        {
            return Err(IpcError::scope_correction(
                "The installation changed or the skill library is full. Refresh the list and review the skill again.",
            ));
        }
        if let (Some(active), Some((id, revision))) = (active.as_ref(), expected)
            && revision != preview.details.revision
        {
            active.revoke(id, revision);
        }
        pending.review = None;
        Ok(())
    }

    /// Returns the verified instructions of exactly one installed revision.
    ///
    /// # Errors
    /// Returns an error for stale, unavailable or corrupted snapshots.
    pub fn inspect_skill(
        &self,
        id: &str,
        expected_revision: &str,
    ) -> Result<InspectedSkill, IpcError> {
        let (installed, _, instructions) = self.read_skill_snapshot(id, expected_revision)?;
        Ok(InspectedSkill {
            installed,
            instructions,
        })
    }

    fn read_skill_snapshot(
        &self,
        id: &str,
        expected_revision: &str,
    ) -> Result<(InstalledSkill, snapshot::Snapshot, String), IpcError> {
        let (mut installed, bytes) = self
            .skill_store()?
            .installed_skill_snapshot(id)
            .map_err(|_| IpcError::internal())?
            .ok_or_else(stale)?;
        if installed.details.revision != expected_revision {
            return Err(stale());
        }
        if snapshot::revision(&bytes) != expected_revision {
            return Err(IpcError::invalid_request(
                "The installed skill is damaged. Import it again to replace the snapshot.",
            ));
        }
        let content = snapshot::Snapshot::decode(&bytes).map_err(|_| IpcError::internal())?;
        let (details, instructions) = content.describe(
            installed.details.source.clone(),
            &installed.details.name,
            expected_revision.into(),
        )?;
        if metadata::may_have_legacy_invocation_policy(&installed.details)
            && details.author_explicit_only
        {
            installed.details.author_explicit_only = true;
        }
        if details != installed.details {
            return Err(IpcError::internal());
        }
        Ok((installed, content, instructions))
    }

    /// Changes availability of the exact installed revision selected by the user.
    ///
    /// # Errors
    /// Returns an error for stale selection or storage failure.
    pub fn set_skill_availability(
        &self,
        id: &str,
        revision: &str,
        enabled: bool,
        explicit_only: bool,
    ) -> Result<(), IpcError> {
        let active = self
            .skills
            .active
            .lock()
            .map_err(|_| IpcError::internal())?;
        if !self
            .skill_store()?
            .set_skill_availability(id, revision, enabled, explicit_only)
            .map_err(|_| IpcError::internal())?
        {
            return Err(stale());
        }
        if let Some(active) = active.as_ref()
            && (!enabled || (explicit_only && active.model_selected()))
        {
            active.revoke(id, revision);
        }
        Ok(())
    }

    /// Removes the exact installed revision and its managed snapshot.
    ///
    /// # Errors
    /// Returns an error for stale selection or storage failure.
    pub fn remove_skill(&self, id: &str, revision: &str) -> Result<(), IpcError> {
        // Also invalidate a review staged as a replacement for this row.
        let mut pending = self.skill_pending()?;
        let active = self
            .skills
            .active
            .lock()
            .map_err(|_| IpcError::internal())?;
        if !self
            .skill_store()?
            .remove_skill(id, revision)
            .map_err(|_| IpcError::internal())?
        {
            return Err(stale());
        }
        if let Some(active) = active.as_ref() {
            active.revoke(id, revision);
        }
        if pending.review.as_ref().is_some_and(|(_, review, _)| {
            review.replaces.as_ref().is_some_and(|skill| skill.id == id)
        }) {
            pending.review = None;
        }
        Ok(())
    }
}
