use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    time::{Duration, Instant},
};

use ipc_types::{IpcError, IpcErrorCode, SkillSource};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use url::Url;

use super::snapshot::{
    MAX_DEPTH, MAX_ENTRIES, MAX_FILE, MAX_PACKAGE, Snapshot, over_limit, path_allowed,
};

const MAX_TREE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TREE_ENTRIES: usize = 2000;

#[derive(Clone)]
struct Source {
    owner: String,
    repository: String,
    target: Option<(String, Vec<String>)>,
}

struct Commit {
    sha: String,
    tree: String,
}

#[derive(Clone)]
struct Entry {
    path: String,
    mode: String,
    sha: String,
    size: Option<usize>,
}

#[derive(Clone)]
pub(super) struct Discovery {
    source: Source,
    pub(super) commit: String,
    pub(super) folders: BTreeMap<String, String>,
}

fn invalid_url() -> IpcError {
    IpcError::invalid_request(
        "Enter a public GitHub repository, skill folder, or SKILL.md HTTPS link",
    )
}

fn inaccessible() -> IpcError {
    IpcError {
        code: IpcErrorCode::Unsupported,
        message: "GitHub could not be reached. Check your connection and try again.".into(),
        retryable: true,
    }
}

fn not_found() -> IpcError {
    IpcError::invalid_request(
        "GitHub could not find a public repository, revision, or skill at this link",
    )
}

fn tree_limit() -> IpcError {
    IpcError::payload_too_large(
        "This GitHub tree is too large to inspect. Use a direct skill folder link.",
    )
}

fn invalid_response() -> IpcError {
    IpcError::invalid_request("GitHub did not return a complete skill tree")
}

fn parse(input: &str) -> Result<Source, IpcError> {
    if input.len() > 2048 {
        return Err(invalid_url());
    }
    let url = Url::parse(input.trim()).map_err(|_| invalid_url())?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || input
            .chars()
            .any(|value| value.is_control() || value == '\\')
        || input
            .split('/')
            .any(|part| matches!(part, "." | "..") || part.to_ascii_lowercase().contains("%2e"))
    {
        return Err(invalid_url());
    }
    let parts = url
        .path()
        .trim_matches('/')
        .split('/')
        .map(decode_segment)
        .collect::<Result<Vec<_>, _>>()?;
    let [owner, repository, tail @ ..] = parts.as_slice() else {
        return Err(invalid_url());
    };
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    if ![owner.as_str(), repository].iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'-' | b'_' | b'.'))
    }) || matches!(repository, "." | "..")
    {
        return Err(invalid_url());
    }
    let target = match tail {
        [] => None,
        [kind, rest @ ..] if matches!(kind.as_str(), "tree" | "blob") && !rest.is_empty() => {
            if rest.len() > MAX_DEPTH + 5
                || (kind == "blob" && rest.last().map(String::as_str) != Some("SKILL.md"))
            {
                return Err(invalid_url());
            }
            Some((kind.clone(), rest.to_vec()))
        }
        _ => return Err(invalid_url()),
    };
    Ok(Source {
        owner: owner.clone(),
        repository: repository.into(),
        target,
    })
}

fn decode_segment(value: &str) -> Result<String, IpcError> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut remaining = value.as_bytes();
    while let Some((head, rest)) = remaining.split_first() {
        remaining = rest;
        if *head == b'%' {
            let (digits, rest) = remaining.split_first_chunk::<2>().ok_or_else(invalid_url)?;
            let hex = std::str::from_utf8(digits).map_err(|_| invalid_url())?;
            decoded.push(u8::from_str_radix(hex, 16).map_err(|_| invalid_url())?);
            remaining = rest;
        } else {
            decoded.push(*head);
        }
    }
    let result = String::from_utf8(decoded).map_err(|_| invalid_url())?;
    if result.is_empty()
        || matches!(result.as_str(), "." | "..")
        || result
            .chars()
            .any(|value| value.is_control() || matches!(value, '/' | '\\' | '%'))
    {
        return Err(invalid_url());
    }
    Ok(result)
}

struct GitHub {
    client: Client,
    deadline: Instant,
}

impl GitHub {
    fn new() -> Result<Self, IpcError> {
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .user_agent("Minutus-Agent-Skills")
            .build()
            .map_err(|_| inaccessible())?;
        Ok(Self {
            client,
            deadline: Instant::now() + Duration::from_secs(45),
        })
    }

    fn read(&self, url: Url, limit: usize) -> Result<Option<Vec<u8>>, IpcError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(inaccessible());
        }
        let response = self
            .client
            .get(url)
            .timeout(remaining.min(Duration::from_secs(15)))
            .send()
            .map_err(|_| inaccessible())?;
        match response.status() {
            StatusCode::OK => {}
            // GitHub uses 422 for some unresolved slash-qualified ref candidates.
            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => return Ok(None),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN => {
                return Err(IpcError { code: IpcErrorCode::Unsupported, message: "GitHub denied or rate-limited the request. Try again later or import a local folder.".into(), retryable: true });
            }
            status if status.is_redirection() => {
                return Err(IpcError::invalid_request(
                    "GitHub redirected the request. Use the current public repository link.",
                ));
            }
            _ => return Err(inaccessible()),
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(over_limit());
        }
        let mut bytes = Vec::new();
        response
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| inaccessible())?;
        if bytes.len() > limit {
            return Err(over_limit());
        }
        Ok(Some(bytes))
    }

    fn json(&self, source: &Source, route: &[&str]) -> Result<Option<Value>, IpcError> {
        let url = location(
            "api.github.com",
            &["repos", &source.owner, &source.repository],
            route,
        )?;
        self.read(url, MAX_TREE_BYTES)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| invalid_response()))
            .transpose()
    }

    fn commit(&self, source: &Source, reference: &str) -> Result<Option<Commit>, IpcError> {
        self.json(source, &["commits", reference])?
            .map(|value| {
                Ok(Commit {
                    sha: sha(&value["sha"])?,
                    tree: sha(&value["commit"]["tree"]["sha"])?,
                })
            })
            .transpose()
    }

    fn tree(&self, source: &Source, tree: &str, recursive: bool) -> Result<Vec<Entry>, IpcError> {
        let mut url = location(
            "api.github.com",
            &["repos", &source.owner, &source.repository],
            &["git", "trees", tree],
        )?;
        if recursive {
            url.query_pairs_mut().append_pair("recursive", "1");
        }
        let response = self
            .read(url, MAX_TREE_BYTES)
            .map_err(|error| {
                if error.code == IpcErrorCode::PayloadTooLarge {
                    tree_limit()
                } else {
                    error
                }
            })?
            .ok_or_else(not_found)?;
        let value: Value = serde_json::from_slice(&response).map_err(|_| invalid_response())?;
        if value["truncated"].as_bool() != Some(false) {
            return Err(tree_limit());
        }
        let entries = value["tree"].as_array().ok_or_else(invalid_response)?;
        if entries.len() > MAX_TREE_ENTRIES {
            return Err(tree_limit());
        }
        let mut paths = BTreeSet::new();
        entries
            .iter()
            .map(|entry| {
                let path = entry["path"]
                    .as_str()
                    .filter(|path| !path.is_empty() && path.len() <= 4096)
                    .ok_or_else(invalid_response)?;
                if !paths.insert(path) {
                    return Err(invalid_response());
                }
                Ok(Entry {
                    path: path.into(),
                    mode: entry["mode"].as_str().ok_or_else(invalid_response)?.into(),
                    sha: sha(&entry["sha"])?,
                    size: entry["size"]
                        .as_u64()
                        .and_then(|size| usize::try_from(size).ok()),
                })
            })
            .collect()
    }

    fn descend(
        &self,
        source: &Source,
        mut root: String,
        path: &[String],
    ) -> Result<Option<String>, IpcError> {
        for part in path {
            let Some(entry) = self
                .tree(source, &root, false)?
                .into_iter()
                .find(|entry| entry.path == *part)
            else {
                return Ok(None);
            };
            if entry.mode != "040000" {
                return Err(IpcError::invalid_request(
                    "The GitHub skill path contains a link, submodule, or non-directory entry",
                ));
            }
            root = entry.sha;
        }
        Ok(Some(root))
    }
}

fn location(host: &str, prefix: &[&str], suffix: &[&str]) -> Result<Url, IpcError> {
    let mut url = Url::parse(&format!("https://{host}")).map_err(|_| IpcError::internal())?;
    url.path_segments_mut()
        .map_err(|()| IpcError::internal())?
        .extend(prefix)
        .extend(suffix);
    Ok(url)
}

fn sha(value: &Value) -> Result<String, IpcError> {
    value
        .as_str()
        .filter(|value| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(invalid_response)
}

pub(super) fn discover(input: &str) -> Result<Discovery, IpcError> {
    let source = parse(input)?;
    let github = GitHub::new()?;
    let (commit, folders) = if let Some((kind, parts)) = &source.target {
        direct(&github, &source, kind, parts)?
    } else {
        let head = github.commit(&source, "HEAD")?.ok_or_else(not_found)?;
        let entries = github.tree(&source, &head.tree, true)?;
        let trees: BTreeMap<_, _> = entries
            .iter()
            .filter(|entry| entry.mode == "040000")
            .map(|entry| (entry.path.as_str(), entry.sha.as_str()))
            .collect();
        let folders = entries
            .iter()
            .filter_map(|entry| {
                let (folder, name) = entry
                    .path
                    .rsplit_once('/')
                    .unwrap_or(("", entry.path.as_str()));
                if name != "SKILL.md"
                    || !matches!(entry.mode.as_str(), "100644" | "100755")
                    || (!folder.is_empty() && path_allowed(folder).is_err())
                {
                    return None;
                }
                let hash = if folder.is_empty() {
                    head.tree.as_str()
                } else {
                    trees.get(folder).copied()?
                };
                Some((folder.into(), hash.into()))
            })
            .collect();
        (head.sha, folders)
    };
    if folders.is_empty() {
        return Err(IpcError::invalid_request(
            "No skill folders containing SKILL.md were found at this GitHub source",
        ));
    }
    Ok(Discovery {
        source,
        commit,
        folders,
    })
}

fn direct(
    github: &GitHub,
    source: &Source,
    kind: &str,
    parts: &[String],
) -> Result<(String, BTreeMap<String, String>), IpcError> {
    let path_end = parts.len() - usize::from(kind == "blob");
    let mut matches = Vec::new();
    let fixed_commit = parts
        .first()
        .is_some_and(|part| part.len() == 40 && part.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let last_split = if fixed_commit {
        path_end.min(1)
    } else {
        path_end
    };
    for split in 1..=last_split {
        let folder_parts = &parts[split..path_end];
        if folder_parts.len() >= MAX_DEPTH {
            continue;
        }
        let folder = folder_parts.join("/");
        if !folder.is_empty() && path_allowed(&folder).is_err() {
            continue;
        }
        let Some(commit) = github.commit(source, &parts[..split].join("/"))? else {
            continue;
        };
        let Some(tree) = github.descend(source, commit.tree, folder_parts)? else {
            continue;
        };
        if github.tree(source, &tree, false)?.iter().any(|entry| {
            entry.path == "SKILL.md" && matches!(entry.mode.as_str(), "100644" | "100755")
        }) {
            matches.push((commit.sha, folder, tree));
        }
    }
    if matches.len() > 1 {
        return Err(IpcError::invalid_request(
            "The GitHub link matches more than one ref and folder. Use a link with a full commit SHA.",
        ));
    }
    let (commit, folder, tree) = matches.pop().ok_or_else(not_found)?;
    Ok((commit, BTreeMap::from([(folder, tree)])))
}

impl Discovery {
    pub(super) fn repository(&self) -> String {
        format!("{}/{}", self.source.owner, self.source.repository)
    }

    pub(super) fn fetch(&self, folder: &str) -> Result<(Snapshot, SkillSource, String), IpcError> {
        let tree = self.folders.get(folder).ok_or_else(super::stale)?;
        let github = GitHub::new()?;
        let entries = github.tree(&self.source, tree, true)?;
        validate_entries(&entries)?;
        let mut snapshot = Snapshot::default();
        for entry in entries.into_iter().filter(|entry| entry.mode != "040000") {
            let path = if folder.is_empty() {
                entry.path.clone()
            } else {
                format!("{folder}/{}", entry.path)
            };
            let parts: Vec<_> = path.split('/').collect();
            let url = location(
                "raw.githubusercontent.com",
                &[&self.source.owner, &self.source.repository, &self.commit],
                &parts,
            )?;
            let expected = entry.size.ok_or_else(invalid_response)?;
            let bytes = github.read(url, expected)?.ok_or_else(not_found)?;
            if bytes.len() != expected {
                return Err(invalid_response());
            }
            snapshot.add(entry.path, bytes)?;
        }
        let folder_name = folder
            .rsplit('/')
            .next()
            .filter(|path| !path.is_empty())
            .unwrap_or(&self.source.repository);
        Ok((
            snapshot,
            SkillSource::GitHub {
                repository: self.repository(),
                folder: folder.to_owned(),
                commit: self.commit.clone(),
            },
            folder_name.into(),
        ))
    }
}

fn validate_entries(entries: &[Entry]) -> Result<(), IpcError> {
    if entries.len() > MAX_ENTRIES {
        return Err(over_limit());
    }
    let mut names = BTreeSet::new();
    let mut total = 0usize;
    for entry in entries {
        path_allowed(&entry.path)?;
        if !names.insert(entry.path.nfkc().collect::<String>().to_lowercase()) {
            return Err(IpcError::invalid_request(
                "Skill paths collide after normalization",
            ));
        }
        match entry.mode.as_str() {
            "040000" => {}
            "100644" | "100755" => {
                let size = entry.size.ok_or_else(invalid_response)?;
                total = total.saturating_add(size);
                if size > MAX_FILE || total > MAX_PACKAGE {
                    return Err(over_limit());
                }
            }
            _ => {
                return Err(IpcError::invalid_request(
                    "Skill packages cannot contain links, submodules, or special files",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_public_links_and_rejects_alternate_destinations() -> Result<(), IpcError> {
        assert!(parse("https://github.com/anthropic/skills").is_ok());
        assert!(
            parse("https://github.com/org/repo/blob/main/skill/SKILL.md")?
                .target
                .is_some()
        );
        for input in [
            "http://github.com/org/repo",
            "https://user@github.com/org/repo",
            "https://github.com.example.org/org/repo",
            "https://github.com/org/repo/tree/main/%2e%2e/skill",
            "https://github.com/org/repo/tree/main/%2fetc",
            "https://github.com/org/repo?token=secret",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
        Ok(())
    }

    #[test]
    fn rejects_links_and_normalized_duplicates_before_download() {
        let entry = |path: &str, mode: &str| Entry {
            path: path.into(),
            mode: mode.into(),
            sha: String::new(),
            size: Some(0),
        };
        assert!(
            validate_entries(&[entry("SKILL.md", "100644"), entry("skill.md", "100644")]).is_err()
        );
        assert!(validate_entries(&[entry("scripts/helper", "120000")]).is_err());
        assert!(validate_entries(&[entry("resources", "160000")]).is_err());
    }
}
