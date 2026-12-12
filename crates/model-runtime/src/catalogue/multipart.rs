//! Immutable split-GGUF release membership and runtime provenance.

use super::validation::{RawModelArtifact, invalid, validate_artifact, validate_sha256};
use super::{
    ArtifactFormat, CATALOGUE_SCHEMA_VERSION, CatalogueError, CompanionKind, Deserialize, HashSet,
    InferenceBackend, MAX_ID_BYTES, ModelArtifact, ModelIntegrationStatus, ModelManifest,
};

// Eight weight shards and one projector fit the existing registration limit of 16 files.
const MAX_WEIGHT_SHARDS: usize = 8;

/// Provenance and remaining weights of one pinned split-GGUF release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MultipartModelBundle {
    additional_shards: Vec<ModelArtifact>,
    source_repository: String,
    source_revision: String,
    conversion_repository: String,
    adapter: String,
    reference_encoder_sha256: String,
    tokenizer_sha256: String,
    tokenizer_config_sha256: String,
    runtime_patch_sha256: String,
}

impl MultipartModelBundle {
    pub(super) fn additional_shards(&self) -> &[ModelArtifact] {
        &self.additional_shards
    }

    /// Returns the publisher repository and revision for the reference encoder and tokenizer.
    #[must_use]
    pub fn source(&self) -> (&str, &str) {
        (&self.source_repository, &self.source_revision)
    }

    /// Returns the conversion repository. Its commit is the enclosing model key's version.
    #[must_use]
    pub fn conversion_repository(&self) -> &str {
        &self.conversion_repository
    }

    /// Returns the adapter contract and the digest of its reference encoder.
    #[must_use]
    pub fn adapter(&self) -> (&str, &str) {
        (&self.adapter, &self.reference_encoder_sha256)
    }

    /// Returns the tokenizer model and configuration digests, respectively.
    #[must_use]
    pub fn tokenizer_digests(&self) -> (&str, &str) {
        (&self.tokenizer_sha256, &self.tokenizer_config_sha256)
    }

    /// Returns the patch digest applied to the enclosing model's runtime commit.
    #[must_use]
    pub fn runtime_patch_sha256(&self) -> &str {
        &self.runtime_patch_sha256
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct RawMultipartBundle {
    shard_count: usize,
    additional_shards: Vec<RawModelArtifact>,
    source_repository: String,
    source_revision: String,
    conversion_repository: String,
    weight_quantization: String,
    projector_quantization: String,
    adapter: String,
    reference_encoder_sha256: String,
    tokenizer_sha256: String,
    tokenizer_config_sha256: String,
    runtime_patch_sha256: String,
}

impl RawMultipartBundle {
    pub(super) fn deserialize_present<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        Self::deserialize(deserializer).map(Some)
    }
}

pub(super) fn validate_multipart(
    raw: Option<RawMultipartBundle>,
    model: &ModelManifest,
    schema_version: u32,
    index: usize,
) -> Result<Option<MultipartModelBundle>, CatalogueError> {
    let error = |reason| invalid(index, "multipart", reason);
    let Some(raw) = raw else {
        if model.artifact().format() == ArtifactFormat::Gguf
            && is_split_filename(model.artifact().file_name())
        {
            return Err(error(
                "split GGUF weights require a complete multipart declaration",
            ));
        }
        return Ok(None);
    };
    if schema_version != CATALOGUE_SCHEMA_VERSION {
        return Err(error("multipart bundles require catalogue schema 5"));
    }
    if model.backend() != InferenceBackend::LlamaCpp
        || model.integration_status() != ModelIntegrationStatus::BaselineOnly
    {
        return Err(error("split GGUF requires a baseline llama.cpp profile"));
    }
    if !(2..=MAX_WEIGHT_SHARDS).contains(&raw.shard_count)
        || raw.additional_shards.len() != raw.shard_count - 1
    {
        return Err(error(
            "must declare all of the 2 to 8 required weight shards",
        ));
    }
    let [projector] = model.companions() else {
        return Err(error("must declare exactly one required vision projector"));
    };
    if projector.kind() != CompanionKind::VisionProjector
        || !projector.required()
        || !model.capabilities().native_image_input()
        || model.multimodal_profile().is_none()
    {
        return Err(error(
            "must declare a required projector and native vision profile",
        ));
    }
    validate_provenance(&raw, model, index)?;
    let (_, name) = raw
        .source_repository
        .split_once('/')
        .ok_or_else(|| error("source repository must contain a publisher and model name"))?;
    let url_prefix = format!(
        "https://huggingface.co/{}/resolve/{}/",
        raw.conversion_repository,
        model.key().version(),
    );
    let additional_shards = raw
        .additional_shards
        .into_iter()
        .map(|artifact| validate_artifact(artifact, model.key(), index))
        .collect::<Result<Vec<_>, _>>()?;
    let weights = std::iter::once(model.artifact()).chain(&additional_shards);
    for (offset, shard) in weights.clone().enumerate() {
        let filename = format!(
            "{name}-{}-{:05}-of-{:05}.gguf",
            raw.weight_quantization,
            offset + 1,
            raw.shard_count,
        );
        if !matches_pinned_file(shard, &filename, &url_prefix) {
            return Err(error(
                "weight shards must have canonical file names, order and revision URLs",
            ));
        }
    }
    let projector_name = format!("mmproj-{name}-{}.gguf", raw.projector_quantization);
    if !matches_pinned_file(projector.artifact(), &projector_name, &url_prefix) {
        return Err(error(
            "projector must match the bundle's model, quantisation and revision",
        ));
    }
    let mut digests = HashSet::new();
    let mut bundle_bytes = 0_u64;
    for artifact in weights.chain(std::iter::once(projector.artifact())) {
        if !digests.insert(artifact.sha256()) {
            return Err(error("bundle files must have distinct digests"));
        }
        bundle_bytes = bundle_bytes
            .checked_add(artifact.installed_bytes())
            .ok_or_else(|| error("combined artifact bytes exceed the supported range"))?;
    }
    Ok(Some(MultipartModelBundle {
        additional_shards,
        source_repository: raw.source_repository,
        source_revision: raw.source_revision,
        conversion_repository: raw.conversion_repository,
        adapter: raw.adapter,
        reference_encoder_sha256: raw.reference_encoder_sha256,
        tokenizer_sha256: raw.tokenizer_sha256,
        tokenizer_config_sha256: raw.tokenizer_config_sha256,
        runtime_patch_sha256: raw.runtime_patch_sha256,
    }))
}

fn validate_provenance(
    raw: &RawMultipartBundle,
    model: &ModelManifest,
    index: usize,
) -> Result<(), CatalogueError> {
    let revision = model.key().version();
    if !valid_repository(&raw.source_repository)
        || !raw.source_repository.eq_ignore_ascii_case(model.key().id())
        || !valid_repository(&raw.conversion_repository)
        || model.companion_compatibility_version() != revision
        || ![
            revision,
            &raw.source_revision,
            model.backend_compatibility_version(),
        ]
        .into_iter()
        .all(|value| value.len() == 40 && value.bytes().all(is_lower_hex))
    {
        return Err(invalid(
            index,
            "multipart",
            "requires exact source, conversion and runtime commits",
        ));
    }
    if raw.adapter != "qwen4-reference-v1"
        || ![&raw.weight_quantization, &raw.projector_quantization]
            .into_iter()
            .all(|value| {
                !value.is_empty()
                    && value.len() <= 16
                    && value.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
    {
        return Err(invalid(
            index,
            "multipart",
            "requires a supported adapter and bounded quantisation identifiers",
        ));
    }
    for (field, digest) in [
        (
            "multipart.referenceEncoderSha256",
            &raw.reference_encoder_sha256,
        ),
        ("multipart.tokenizerSha256", &raw.tokenizer_sha256),
        (
            "multipart.tokenizerConfigSha256",
            &raw.tokenizer_config_sha256,
        ),
        ("multipart.runtimePatchSha256", &raw.runtime_patch_sha256),
    ] {
        validate_sha256(digest).map_err(|reason| invalid(index, field, reason))?;
    }
    Ok(())
}

fn valid_repository(value: &str) -> bool {
    value.len() <= MAX_ID_BYTES
        && value.split_once('/').is_some_and(|(owner, name)| {
            [owner, name].into_iter().all(|part| {
                part.as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
            })
        })
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn is_split_filename(value: &str) -> bool {
    value
        .strip_suffix(".gguf")
        .and_then(|name| name.rsplit_once("-of-"))
        .and_then(|(stem, count)| stem.rsplit_once('-').map(|(_, position)| (position, count)))
        .is_some_and(|(position, count)| {
            [position, count]
                .into_iter()
                .all(|number| number.len() == 5 && number.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

fn matches_pinned_file(artifact: &ModelArtifact, filename: &str, url_prefix: &str) -> bool {
    artifact.file_name() == filename
        && artifact.format() == ArtifactFormat::Gguf
        && artifact.download_bytes() == artifact.installed_bytes()
        && artifact.download_url().as_str().strip_prefix(url_prefix) == Some(filename)
}

#[cfg(test)]
mod tests;
