//! Exact native-artifact publication inside a restricted skill owner window.

use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use app_core::ChatActivityLease;
use ipc_types::IpcError;
use rustix::fs::{self, Mode, OFlags};
use sha2::{Digest, Sha256};

use super::OwnerWindow;

pub(super) fn publish(
    activity: &ChatActivityLease,
    destination: &Path,
    bytes: &[u8],
    owner: &OwnerWindow<'_>,
) -> Result<bool, IpcError> {
    let directory = destination.parent().ok_or_else(IpcError::internal)?;
    let basename = destination.file_name().ok_or_else(IpcError::internal)?;
    let parent = fs::open(
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| IpcError::permission_denied("The save folder is unavailable"))?;
    let directory_identity = fs::fstat(&parent).map_err(|_| IpcError::internal())?;
    let mut target = Sha256::new();
    target.update(directory_identity.st_dev.to_le_bytes());
    target.update(directory_identity.st_ino.to_le_bytes());
    target.update(destination.as_os_str().as_encoded_bytes());
    let target = format!("{:x}", target.finalize());
    let content = format!("{:x}", Sha256::digest(bytes));
    if activity.is_cancelled() {
        return Ok(false);
    }
    let Some(attempt) = owner
        .admit_artifact_save(&target, &content)
        .map_err(super::super::generation_error)?
    else {
        return Ok(false);
    };

    // The durable claim ordered at the owner is the handoff. Creation is the
    // next operation on the already opened directory capability.
    let output = fs::openat(
        &parent,
        basename,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|_| IpcError::permission_denied("Choose a new file name in a writable folder"))?;
    let mut output = File::from(output);
    output
        .write_all(bytes)
        .and_then(|()| output.sync_all())
        .map_err(|_| IpcError::internal())?;

    let reopened = fs::openat(
        &parent,
        basename,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|_| IpcError::internal())?;
    let before = fs::fstat(&output).map_err(|_| IpcError::internal())?;
    let after = fs::fstat(&reopened).map_err(|_| IpcError::internal())?;
    if (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino) {
        return Err(IpcError::internal());
    }
    let mut observed = Vec::with_capacity(bytes.len());
    File::from(reopened)
        .take(
            u64::try_from(bytes.len())
                .map_err(|_| IpcError::internal())?
                .saturating_add(1),
        )
        .read_to_end(&mut observed)
        .map_err(|_| IpcError::internal())?;
    if observed != bytes {
        return Err(IpcError::internal());
    }
    fs::fsync(&parent).map_err(|_| IpcError::internal())?;
    owner
        .verify_artifact_save(&attempt)
        .map_err(super::super::generation_error)?;
    Ok(true)
}
