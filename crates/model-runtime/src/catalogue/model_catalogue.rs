use super::{
    ArtifactKey, CATALOGUE_SCHEMA_VERSION, CatalogueError, HashSet, MAX_CATALOGUE_BYTES,
    MAX_MODELS, ModelArtifact, ModelKey, ModelManifest, RawCatalogue, validate_model,
};

/// Validated, immutable catalogue owned by Rust.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCatalogue {
    schema_version: u32,
    models: Vec<ModelManifest>,
}

impl ModelCatalogue {
    /// Parses untrusted JSON into validated runtime values.
    ///
    /// # Errors
    ///
    /// Returns a typed error for malformed, incompatible, incomplete, duplicate
    /// or semantically invalid catalogue data.
    pub fn parse_json(json: &str) -> Result<Self, CatalogueError> {
        if json.len() > MAX_CATALOGUE_BYTES {
            return Err(CatalogueError::TooLarge);
        }
        let raw: RawCatalogue = serde_json::from_str(json).map_err(CatalogueError::Json)?;
        if !matches!(raw.schema_version, 4 | CATALOGUE_SCHEMA_VERSION) {
            return Err(CatalogueError::UnsupportedSchema {
                found: raw.schema_version,
                supported: CATALOGUE_SCHEMA_VERSION,
            });
        }
        if raw.models.is_empty() {
            return Err(CatalogueError::NoModels);
        }
        if raw.models.len() > MAX_MODELS {
            return Err(CatalogueError::TooManyModels);
        }

        let mut model_keys = HashSet::with_capacity(raw.models.len());
        let mut artifact_keys = HashSet::with_capacity(raw.models.len());
        let mut models = Vec::with_capacity(raw.models.len());
        for (index, model) in raw.models.into_iter().enumerate() {
            let validated = validate_model(model, index, raw.schema_version)?;
            if !model_keys.insert(validated.key.clone()) {
                return Err(CatalogueError::DuplicateModel(validated.key));
            }
            for artifact in validated.artifacts() {
                if !artifact_keys.insert(artifact.key.clone()) {
                    return Err(CatalogueError::DuplicateArtifact(artifact.key.clone()));
                }
            }
            models.push(validated);
        }
        Ok(Self {
            schema_version: raw.schema_version,
            models,
        })
    }

    /// Adds the separately gated Glimmer release.
    ///
    /// # Errors
    /// Rejects an invalid or duplicate release.
    pub fn add_glimmer_release(&mut self) -> Result<(), CatalogueError> {
        self.append_release(include_str!("../../catalogue/glimmer.json"))
    }

    /// Adds the separately gated Inkling Staging release.
    ///
    /// # Errors
    /// Rejects an invalid or duplicate release.
    pub fn add_inkling_release(&mut self) -> Result<(), CatalogueError> {
        self.append_release(include_str!("../../catalogue/inkling.json"))
    }

    fn append_release(&mut self, json: &str) -> Result<(), CatalogueError> {
        let catalogue = Self::parse_json(json)?;
        for model in catalogue.models {
            if self.model(model.key()).is_some() {
                return Err(CatalogueError::DuplicateModel(model.key().clone()));
            }
            self.models.push(model);
        }
        Ok(())
    }

    /// Returns the validated schema version.
    #[must_use]
    pub const fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// Returns all validated releases in display order.
    #[must_use]
    pub fn models(&self) -> &[ModelManifest] {
        &self.models
    }

    /// Resolves one exact model release.
    #[must_use]
    pub fn model(&self, key: &ModelKey) -> Option<&ModelManifest> {
        self.models.iter().find(|model| model.key() == key)
    }

    /// Resolves one exact artifact.
    #[must_use]
    pub fn artifact(&self, key: &ArtifactKey) -> Option<&ModelArtifact> {
        self.model(key.model())?
            .artifacts()
            .find(|artifact| artifact.key() == key)
    }
}
