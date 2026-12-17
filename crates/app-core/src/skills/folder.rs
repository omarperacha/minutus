use std::{fs::File, io::Read, os::unix::fs::MetadataExt, path::Path};

use filesystem_tools::{PrivateDirectory, WorkspaceDirectory};
use ipc_types::IpcError;
use rustix::fs::{AtFlags, Dir, FileType, statat};

use super::snapshot::{MAX_DEPTH, MAX_ENTRIES, Snapshot, over_limit, path_allowed};

fn access_error() -> IpcError {
    IpcError::permission_denied(
        "The skill folder changed or contains an unreadable file, a link, or a special file",
    )
}

pub(super) fn read(root: &Path, private: &PrivateDirectory) -> Result<Snapshot, IpcError> {
    let workspace =
        WorkspaceDirectory::open_import_source(root, private).map_err(|_| access_error())?;
    let directory = workspace.open_import_root().map_err(|_| access_error())?;
    let mut walker = Walker {
        workspace,
        snapshot: Snapshot::default(),
        entries: 0,
        names: std::collections::BTreeSet::new(),
    };
    walker.directory(&directory, "", 0)?;
    Ok(walker.snapshot)
}

struct Walker {
    workspace: WorkspaceDirectory,
    snapshot: Snapshot,
    entries: usize,
    names: std::collections::BTreeSet<String>,
}

impl Walker {
    fn directory(&mut self, directory: &File, prefix: &str, depth: usize) -> Result<(), IpcError> {
        use unicode_normalization::UnicodeNormalization;
        if depth > MAX_DEPTH {
            return Err(over_limit());
        }
        let before = stamp(directory)?;
        let entries = Dir::read_from(directory).map_err(|_| access_error())?;
        for entry in entries {
            let entry = entry.map_err(|_| access_error())?;
            let name = entry.file_name().to_str().map_err(|_| access_error())?;
            if matches!(name, "." | "..") {
                continue;
            }
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return Err(over_limit());
            }
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            path_allowed(&path)?;
            if !self
                .names
                .insert(path.nfkc().collect::<String>().to_lowercase())
            {
                return Err(IpcError::invalid_request(
                    "Skill paths collide after normalization",
                ));
            }
            let metadata = statat(directory, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| access_error())?;
            match FileType::from_raw_mode(metadata.st_mode) {
                FileType::Directory => {
                    let opened = self
                        .workspace
                        .open_directory(&path)
                        .map_err(|_| access_error())?;
                    if opened.metadata().map_err(|_| access_error())?.ino() != metadata.st_ino {
                        return Err(access_error());
                    }
                    self.directory(&opened, &path, depth + 1)?;
                }
                FileType::RegularFile => {
                    let opened = self
                        .workspace
                        .open_file(&path)
                        .map_err(|_| access_error())?;
                    if opened.metadata().map_err(|_| access_error())?.ino() != metadata.st_ino {
                        return Err(access_error());
                    }
                    let data = read_regular(&opened, self.snapshot.remaining())?;
                    self.snapshot.add(path, data)?;
                }
                _ => return Err(access_error()),
            }
        }
        if stamp(directory)? != before {
            return Err(access_error());
        }
        Ok(())
    }
}

fn stamp(file: &File) -> Result<(u64, i64, i64, i64, i64), IpcError> {
    let data = file.metadata().map_err(|_| access_error())?;
    Ok((
        data.len(),
        data.mtime(),
        data.mtime_nsec(),
        data.ctime(),
        data.ctime_nsec(),
    ))
}

fn read_regular(file: &File, limit: usize) -> Result<Vec<u8>, IpcError> {
    let before = stamp(file)?;
    if file.metadata().map_err(|_| access_error())?.nlink() != 1 {
        return Err(access_error());
    }
    if before.0 > limit as u64 {
        return Err(over_limit());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| access_error())?;
    if bytes.len() > limit {
        return Err(over_limit());
    }
    if bytes.len() as u64 != before.0
        || stamp(file)? != before
        || file.metadata().map_err(|_| access_error())?.nlink() != 1
    {
        return Err(access_error());
    }
    Ok(bytes)
}
