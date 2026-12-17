use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Display provenance for an imported skill snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SkillSource {
    /// A user-selected folder. Only its display name crosses IPC.
    #[serde(rename_all = "camelCase")]
    Folder {
        /// Display name of the selected folder.
        folder: String,
    },
    /// A public GitHub folder at an immutable commit.
    #[serde(rename_all = "camelCase")]
    GitHub {
        /// Public repository in owner/repository form.
        repository: String,
        /// Path inside the repository.
        folder: String,
        /// Resolved commit identifier.
        commit: String,
    },
}

/// Portable metadata and compatibility observations from a reviewed snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillDetails {
    /// Validated canonical name.
    pub name: String,
    /// Description supplied by the author.
    pub description: String,
    /// License declaration, if present.
    pub license: Option<String>,
    /// Environment requirements supplied by the author.
    pub compatibility: Option<String>,
    /// Uninterpreted extension or dependency declarations.
    pub ignored_fields: Vec<String>,
    /// Whether the package contains scripts.
    pub has_scripts: bool,
    /// Whether the author restricts the skill to explicit invocation.
    pub author_explicit_only: bool,
    /// Source of the snapshot.
    pub source: SkillSource,
    /// Snapshot content digest.
    pub revision: String,
}

/// Manageable installed skill.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstalledSkill {
    /// Stable local identity.
    pub id: String,
    /// Installed snapshot information.
    pub details: SkillDetails,
    /// Whether the skill is enabled.
    pub enabled: bool,
    /// Whether the user restricts it to explicit invocation.
    pub explicit_only: bool,
}

/// Exact staged instructions and replacement information for user review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillPreview {
    /// Short-lived identifier issued by the host.
    pub review_id: String,
    /// Snapshot information.
    pub details: SkillDetails,
    /// Markdown instructions, presented as untrusted text.
    pub instructions: String,
    /// Current installation with the same canonical name, if any.
    pub replaces: Option<InstalledSkill>,
}

/// Installed snapshot and its verified instruction text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectedSkill {
    /// Installed snapshot information.
    pub installed: InstalledSkill,
    /// Markdown instructions, presented as untrusted text.
    pub instructions: String,
}

/// Skills found in one bounded GitHub discovery operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillGitHubSelection {
    /// Short-lived host discovery identifier.
    pub discovery_id: String,
    /// Public repository in owner/repository form.
    pub repository: String,
    /// Pinned commit.
    pub commit: String,
    /// Candidate folder paths in the pinned repository. Empty string is the root.
    pub folders: Vec<String>,
}

/// Review or selection produced by opening a public GitHub link.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum SkillGitHubImport {
    /// A direct link or a repository with one candidate.
    Preview(Box<SkillPreview>),
    /// A repository with multiple candidates.
    Selection(SkillGitHubSelection),
}

/// Exact installed revision selected by the user for one message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillSelection {
    /// Opaque installed skill identity.
    pub id: String,
    /// SHA-256 revision shown when the skill was selected.
    pub revision: String,
}
