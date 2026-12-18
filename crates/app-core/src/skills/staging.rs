//! Request-local review and staging of copies of files from a granted project.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{collections::BTreeSet, fs, path::Path};

use filesystem_tools::{FilesystemReadBytesResult, FilesystemToolError};
use ipc_types::{IpcError, ProjectId, WorkspaceGrantId};
use tempfile::TempDir;

use crate::{AppCore, workspace::project_read_capability_revision};

use super::PreparedPythonSkillScript;

const MAX_INPUT_FILES: usize = 8;
const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;

/// Immutable input copies pending a trusted caller's confirmation of this exact run.
pub struct PythonSkillInputReview<'a> {
    script: PreparedPythonSkillScript<'a>,
    authority: Option<ProjectReadAuthority>,
    inputs: Vec<FilesystemReadBytesResult>,
}

struct ProjectReadAuthority {
    project: ProjectId,
    grant: WorkspaceGrantId,
    capability_revision: String,
}

impl<'a> PythonSkillInputReview<'a> {
    /// The reviewed script, revision and arguments for the native confirmation.
    #[must_use]
    pub const fn script(&self) -> &PreparedPythonSkillScript<'a> {
        &self.script
    }

    /// Exact sources and their identities in staging order, with no host paths or bytes.
    pub fn inputs(&self) -> impl Iterator<Item = (&str, u64, &str)> {
        self.inputs.iter().map(|input| {
            (
                input.relative_path.as_str(),
                input.byte_size,
                input.content_sha256.as_str(),
            )
        })
    }
}

/// Private scratch ownership for one run. Dropping it removes staged files.
pub struct StagedPythonSkillFiles<'a> {
    scratch: TempDir,
    script: PreparedPythonSkillScript<'a>,
    authority: Option<ProjectReadAuthority>,
}

impl<'a> StagedPythonSkillFiles<'a> {
    /// The run's private scratch directory for the native worker boundary.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.scratch.path()
    }

    /// The exact script and literal arguments bound to this run.
    #[must_use]
    pub const fn script(&self) -> &PreparedPythonSkillScript<'a> {
        &self.script
    }
}

impl AppCore {
    /// Prepares a review for a script that receives no project files.
    ///
    /// # Errors
    /// Rejects revoked or cancelled activations.
    pub fn review_python_skill_without_inputs<'a>(
        &self,
        script: PreparedPythonSkillScript<'a>,
    ) -> Result<PythonSkillInputReview<'a>, IpcError> {
        self.validate_skill_script_activation(script.skill())?;
        Ok(PythonSkillInputReview {
            script,
            authority: None,
            inputs: Vec::new(),
        })
    }

    /// Copies the exact requested files from a live project read grant in preparation for
    /// trusted confirmation. Input files will be named `inputs/1`, `inputs/2`, and so on.
    ///
    /// # Errors
    /// Rejects expired activation, stale or unrelated grants, unsafe paths and oversized input.
    pub fn review_python_skill_inputs<'a>(
        &self,
        script: PreparedPythonSkillScript<'a>,
        project: &ProjectId,
        grant_id: &WorkspaceGrantId,
        resolved_root: &Path,
        paths: &[&str],
    ) -> Result<PythonSkillInputReview<'a>, IpcError> {
        self.validate_skill_script_activation(script.skill())?;
        if paths.len() > MAX_INPUT_FILES {
            return Err(IpcError::payload_too_large(
                "A skill run accepts at most eight project inputs",
            ));
        }
        let _gate = self
            .read_workspace_operations()
            .map_err(|_| IpcError::internal())?;
        let grant = self
            .current_project_read_grant(project, grant_id)
            .map_err(|_| stale_grant())?;
        let workspace = self
            .open_workspace(resolved_root)
            .map_err(|_| stale_grant())?;
        let persisted = self
            .open_workspace(&grant.canonical_root)
            .map_err(|_| stale_grant())?;
        if workspace.identity() != persisted.identity() {
            return Err(stale_grant());
        }
        let mut remaining = MAX_INPUT_BYTES;
        let mut seen = BTreeSet::new();
        let mut inputs = Vec::with_capacity(paths.len());
        for &path in paths {
            if !seen.insert(path) {
                return Err(IpcError::invalid_request(
                    "A project input path was supplied twice",
                ));
            }
            let input =
                filesystem_tools::read_bytes(&workspace, path, remaining).map_err(|error| {
                    match error {
                        FilesystemToolError::FileTooLarge => {
                            IpcError::payload_too_large("Skill project inputs exceed 16 MiB")
                        }
                        _ => IpcError::invalid_request(
                            "Could not safely read an exact skill project input",
                        ),
                    }
                })?;
            remaining -= input.bytes.len();
            inputs.push(input);
        }
        self.validate_skill_script_activation(script.skill())?;
        Ok(PythonSkillInputReview {
            script,
            authority: Some(ProjectReadAuthority {
                project: project.clone(),
                grant: grant_id.clone(),
                capability_revision: project_read_capability_revision(project, &grant),
            }),
            inputs,
        })
    }

    /// Consumes the exact review after a native confirmation. Only a trusted native run
    /// coordinator should call this method, never a model or frontend IPC handler directly.
    ///
    /// # Errors
    /// Rejects revoked activation or project authority and staging failures.
    pub fn stage_confirmed_python_skill_inputs<'a>(
        &self,
        review: PythonSkillInputReview<'a>,
    ) -> Result<StagedPythonSkillFiles<'a>, IpcError> {
        self.validate_skill_script_activation(review.script.skill())?;
        let _gate = self
            .read_workspace_operations()
            .map_err(|_| IpcError::internal())?;
        self.validate_python_project_authority(review.authority.as_ref())?;
        let mut directory = tempfile::Builder::new();
        directory.prefix("minutus-python-skill-");
        #[cfg(unix)]
        directory.permissions(fs::Permissions::from_mode(0o700));
        let scratch = directory.tempdir().map_err(|_| IpcError::internal())?;
        stage_files(scratch.path(), &review).map_err(|_| IpcError::internal())?;
        self.validate_skill_script_activation(review.script.skill())?;
        Ok(StagedPythonSkillFiles {
            scratch,
            script: review.script,
            authority: review.authority,
        })
    }

    pub(super) fn validate_staged_python_skill(
        &self,
        staged: &StagedPythonSkillFiles<'_>,
    ) -> Result<(), IpcError> {
        self.validate_skill_script_activation(staged.script.skill())?;
        let _read = self
            .read_workspace_operations()
            .map_err(|_| IpcError::internal())?;
        self.validate_python_project_authority(staged.authority.as_ref())
    }

    fn validate_python_project_authority(
        &self,
        authority: Option<&ProjectReadAuthority>,
    ) -> Result<(), IpcError> {
        let Some(authority) = authority else {
            return Ok(());
        };
        let grant = self
            .current_project_read_grant(&authority.project, &authority.grant)
            .map_err(|_| stale_grant())?;
        if project_read_capability_revision(&authority.project, &grant)
            != authority.capability_revision
        {
            return Err(stale_grant());
        }
        Ok(())
    }
}

fn stage_files(root: &Path, review: &PythonSkillInputReview<'_>) -> std::io::Result<()> {
    let inputs = root.join("inputs");
    fs::create_dir(&inputs)?;
    for (index, input) in review.inputs.iter().enumerate() {
        fs::write(inputs.join((index + 1).to_string()), &input.bytes)?;
    }
    fs::create_dir(root.join("outputs"))?;
    fs::create_dir(root.join("support"))?;
    let skill = root.join("skill");
    fs::create_dir(&skill)?;
    for (relative, bytes) in review.script.skill().snapshot.entries() {
        let path = skill.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn stale_grant() -> IpcError {
    IpcError::permission_denied("The project read grant changed or does not authorize these inputs")
}
