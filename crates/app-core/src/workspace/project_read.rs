//! Shared project read authorization and revalidation for copied inputs.

use app_storage::WorkspaceGrant;
use filesystem_tools::WorkspaceOperation;
use ipc_types::{ProjectId, WorkspaceGrantId, WorkspacePermissionLevel};
use sha2::{Digest, Sha256};

use crate::{AppCore, AppCoreError};

impl AppCore {
    pub(crate) fn current_project_read_grant(
        &self,
        project_id: &ProjectId,
        grant_id: &WorkspaceGrantId,
    ) -> Result<WorkspaceGrant, AppCoreError> {
        let grant = self.with_storage(|storage| {
            if !storage.project_has_workspace(project_id, grant_id)? {
                return Ok(None);
            }
            storage.workspace_grant(grant_id)
        })?;
        let grant = grant.ok_or(AppCoreError::WorkspaceGrantNotFound)?;
        filesystem_tools::authorize_workspace_operation(
            grant.permission_level,
            WorkspaceOperation::Read,
        )
        .map_err(AppCoreError::WorkspaceAuthorization)?;
        Ok(grant)
    }
}

pub(crate) fn project_read_capability_revision(
    project_id: &ProjectId,
    grant: &WorkspaceGrant,
) -> String {
    let permission = match grant.permission_level {
        WorkspacePermissionLevel::ReadOnly => b"read-only".as_slice(),
        WorkspacePermissionLevel::ReadAndWrite => b"read-write".as_slice(),
    };
    let mut digest = Sha256::new();
    for field in [
        b"zeta-project-computation-capability-v1".as_slice(),
        project_id.0.as_bytes(),
        grant.id.0.as_bytes(),
        grant.canonical_root.as_bytes(),
        grant.created_at.as_bytes(),
        permission,
        &grant.bookmark_data,
    ] {
        digest.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
        digest.update(field);
    }
    format!("{:x}", digest.finalize())
}
