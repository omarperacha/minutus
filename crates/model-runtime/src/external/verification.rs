//! Read-only verification of user-owned catalogue artifacts. No file mutation APIs.
use std::{
    error::Error,
    fmt,
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use sha2::{Digest, Sha256};

use crate::{DownloadCancellation, ModelArtifact};

/// A read-only verification result, suitable for persistence by the application owner.
pub struct ExternalFileVerification {
    /// Absolute source location, never a managed copy.
    pub path: PathBuf,
    /// File modification hint used only for cheap availability checks.
    pub modified_nanos: String,
    /// Opaque identity of the opened file during verification on Unix.
    pub file_identity: Option<String>,
}

/// External-file failure with no host paths in its presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExternalModelError {
    /// Missing or inaccessible file.
    Unavailable,
    /// Selected bytes do not match this catalogue artifact.
    Mismatch(String),
    /// Files changed during verification or since registration.
    Changed,
    /// The runtime cannot reference external files on this platform/configuration.
    Unsupported,
    /// An explicit external registration must be removed before managed download.
    Registered,
    /// The host cancelled verification.
    Cancelled,
}

impl fmt::Display for ExternalModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Model unavailable: a file is missing or inaccessible. Use Locate files to restore access."),
            Self::Mismatch(expected) => write!(f, "This file does not match {expected}. Choose the exact supported model revision and quantisation; companion files must also match."),
            Self::Changed => f.write_str("Model verification failed: a registered file changed. Use Locate files to verify replacement files."),
            Self::Registered => f.write_str("Remove the external file registration before downloading this model. Your existing files will remain untouched."),
            Self::Cancelled => f.write_str("Model file verification was cancelled."),
            Self::Unsupported => f.write_str("This runtime cannot use external files in this configuration."),
        }
    }
}
impl Error for ExternalModelError {}

#[derive(Eq, PartialEq)]
struct FileStamp {
    bytes: u64,
    modified_nanos: String,
    identity: Option<String>,
}

fn stamp(metadata: &Metadata) -> Result<FileStamp, ExternalModelError> {
    if !metadata.is_file() {
        return Err(ExternalModelError::Unavailable);
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .ok_or(ExternalModelError::Unavailable)?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt as _;
        Some(format!(
            "{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ))
    };
    #[cfg(not(unix))]
    let identity = None;
    Ok(FileStamp {
        bytes: metadata.len(),
        modified_nanos: modified.as_nanos().to_string(),
        identity,
    })
}

fn open_regular(path: &Path) -> Result<File, ExternalModelError> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|_| ExternalModelError::Unavailable)
    }
    #[cfg(not(unix))]
    {
        path_stamp(path)?;
        File::open(path).map_err(|_| ExternalModelError::Unavailable)
    }
}

fn descriptor_stamp(file: &File) -> Result<FileStamp, ExternalModelError> {
    stamp(
        &file
            .metadata()
            .map_err(|_| ExternalModelError::Unavailable)?,
    )
}

fn path_stamp(path: &Path) -> Result<FileStamp, ExternalModelError> {
    stamp(&fs::symlink_metadata(path).map_err(|_| ExternalModelError::Unavailable)?)
}

/// Current read-only file attributes for an availability check.
///
/// # Errors
/// Rejects symlinks, nonregular files, inaccessible paths and unsupported timestamps.
pub fn external_file_stamp(path: &Path) -> Result<(u64, String), ExternalModelError> {
    let opened = descriptor_stamp(&open_regular(path)?)?;
    Ok((opened.bytes, opened.modified_nanos))
}

/// Opens the file and compares the descriptor against its verification receipt.
///
/// Records without an identity can be checked for ordinary availability. The
/// native worker requires a verified identity before it receives a descriptor.
///
/// # Errors
/// Rejects missing, inaccessible, nonregular or changed files.
pub fn open_verified_model_file(
    path: &Path,
    bytes: u64,
    modified_nanos: &str,
    file_identity: Option<&str>,
) -> Result<File, ExternalModelError> {
    let file = open_regular(path)?;
    validate_model_descriptor(&file, bytes, modified_nanos, file_identity)?;
    Ok(file)
}

pub(crate) fn validate_model_descriptor(
    file: &File,
    bytes: u64,
    modified_nanos: &str,
    file_identity: Option<&str>,
) -> Result<(), ExternalModelError> {
    let current = descriptor_stamp(file)?;
    if current.bytes != bytes
        || current.modified_nanos != modified_nanos
        || file_identity.is_some_and(|expected| current.identity.as_deref() != Some(expected))
    {
        return Err(ExternalModelError::Changed);
    }
    Ok(())
}

/// Hashes an exact catalogue artifact without writing to it or creating a copy.
///
/// # Errors
/// Rejects mismatches, changed sources and inaccessible/nonregular paths.
pub fn verify_external_file(
    artifact: &ModelArtifact,
    path: &Path,
    progress: impl FnMut(u64),
) -> Result<ExternalFileVerification, ExternalModelError> {
    verify_external_model_descriptor(artifact, path, progress, &DownloadCancellation::new())
        .map(|(_, verification)| verification)
}

/// Verifies one opened descriptor and returns it rewound with its receipt.
///
/// # Errors
/// Rejects mismatches, changed sources, inaccessible paths and cancellation.
pub fn verify_external_model_descriptor(
    artifact: &ModelArtifact,
    path: &Path,
    mut progress: impl FnMut(u64),
    cancellation: &DownloadCancellation,
) -> Result<(File, ExternalFileVerification), ExternalModelError> {
    let mut file = open_regular(path)?;
    let before = descriptor_stamp(&file)?;
    if before.bytes != artifact.installed_bytes() {
        return Err(ExternalModelError::Mismatch(
            artifact.file_name().to_owned(),
        ));
    }
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    let mut read_bytes = 0_u64;
    progress(0);
    loop {
        if cancellation.is_cancelled() {
            return Err(ExternalModelError::Cancelled);
        }
        let count = file
            .read(&mut buffer)
            .map_err(|_| ExternalModelError::Unavailable)?;
        if count == 0 {
            break;
        }
        read_bytes = read_bytes.saturating_add(count as u64);
        if read_bytes > before.bytes {
            return Err(ExternalModelError::Changed);
        }
        digest.update(&buffer[..count]);
        progress(read_bytes);
    }
    if read_bytes != before.bytes
        || descriptor_stamp(&file)? != before
        || path_stamp(path)? != before
    {
        return Err(ExternalModelError::Changed);
    }
    if format!("{:x}", digest.finalize()) != artifact.sha256() {
        return Err(ExternalModelError::Mismatch(
            artifact.file_name().to_owned(),
        ));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| ExternalModelError::Unavailable)?;
    Ok((
        file,
        ExternalFileVerification {
            path: path.to_owned(),
            modified_nanos: before.modified_nanos,
            file_identity: before.identity,
        },
    ))
}
