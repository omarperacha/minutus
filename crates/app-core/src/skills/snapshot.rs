use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ipc_types::{IpcError, SkillDetails, SkillSource};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use super::metadata;

pub(super) const MAX_FILE: usize = 8 * 1024 * 1024;
pub(super) const MAX_PACKAGE: usize = 32 * 1024 * 1024;
pub(super) const MAX_ENTRIES: usize = 512;
pub(super) const MAX_DEPTH: usize = 8;
const FORMAT: &[u8] = b"minutus-skill-v1\0";

#[derive(Default)]
pub(super) struct Snapshot {
    files: BTreeMap<String, Vec<u8>>,
    names: BTreeSet<String>,
    size: usize,
}

pub(super) fn path_allowed(path: &str) -> Result<(), IpcError> {
    if path.len() > 1024
        || path.split('/').count() > MAX_DEPTH
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':'))
        || filesystem_tools::validate_import_path(Path::new(path)).is_err()
    {
        return Err(IpcError::invalid_request(
            "The skill contains an unsafe or protected path",
        ));
    }
    Ok(())
}

pub(super) fn over_limit() -> IpcError {
    IpcError::payload_too_large("The skill exceeds the package size, depth or file count limit")
}

impl Snapshot {
    pub(super) fn add(&mut self, path: String, data: Vec<u8>) -> Result<(), IpcError> {
        path_allowed(&path)?;
        if self.files.len() >= MAX_ENTRIES
            || data.len() > MAX_FILE
            || self.size.saturating_add(data.len()) > MAX_PACKAGE
        {
            return Err(over_limit());
        }
        let key: String = path.nfkc().collect::<String>().to_lowercase();
        if !self.names.insert(key) {
            return Err(IpcError::invalid_request(
                "Skill paths collide after normalization",
            ));
        }
        self.size += data.len();
        self.files.insert(path, data);
        Ok(())
    }

    pub(super) fn file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
    }

    pub(super) fn remaining(&self) -> usize {
        (MAX_PACKAGE - self.size).min(MAX_FILE)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, IpcError> {
        let mut bytes = Vec::with_capacity(self.size);
        bytes.extend_from_slice(FORMAT);
        for (path, data) in &self.files {
            bytes.extend_from_slice(
                &u16::try_from(path.len())
                    .map_err(|_| over_limit())?
                    .to_be_bytes(),
            );
            bytes.extend_from_slice(
                &u32::try_from(data.len())
                    .map_err(|_| over_limit())?
                    .to_be_bytes(),
            );
            bytes.extend_from_slice(path.as_bytes());
            bytes.extend_from_slice(data);
        }
        Ok(bytes)
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, IpcError> {
        let mut cursor = bytes.strip_prefix(FORMAT).ok_or_else(IpcError::internal)?;
        let mut snapshot = Self::default();
        while !cursor.is_empty() {
            let (path_len, rest) = cursor
                .split_first_chunk::<2>()
                .ok_or_else(IpcError::internal)?;
            let (data_len, rest) = rest
                .split_first_chunk::<4>()
                .ok_or_else(IpcError::internal)?;
            let (path, rest) = rest
                .split_at_checked(usize::from(u16::from_be_bytes(*path_len)))
                .ok_or_else(IpcError::internal)?;
            let (data, rest) = rest
                .split_at_checked(u32::from_be_bytes(*data_len) as usize)
                .ok_or_else(IpcError::internal)?;
            let path = std::str::from_utf8(path).map_err(|_| IpcError::internal())?;
            snapshot.add(path.into(), data.to_vec())?;
            cursor = rest;
        }
        Ok(snapshot)
    }

    pub(super) fn describe(
        &self,
        source: SkillSource,
        folder: &str,
        revision: String,
    ) -> Result<(SkillDetails, String), IpcError> {
        let file = self.files.get("SKILL.md").ok_or_else(|| {
            IpcError::invalid_request("Choose a skill folder containing SKILL.md")
        })?;
        let has_scripts = self.files.keys().any(|path| {
            path.starts_with("scripts/")
                || Path::new(path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "py" | "sh" | "bash" | "js" | "mjs" | "rb" | "ps1"
                        )
                    })
        });
        metadata::parse(
            file,
            self.files.get("agents/openai.yaml").map(Vec::as_slice),
            source,
            folder,
            revision,
            has_scripts,
        )
    }
}

pub(super) fn revision(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
