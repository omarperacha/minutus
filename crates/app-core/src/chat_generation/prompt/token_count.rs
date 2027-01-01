//! Selects the verified vocabulary representation without exposing backend details.

use std::sync::atomic::{AtomicBool, Ordering};

use model_runtime::{InferenceBackend, InferenceError, ModelManifest};

use crate::{AppCore, AppCoreError};

impl AppCore {
    pub(super) fn count_ollama_prompt_tokens(
        &self,
        model: &ModelManifest,
        text: &str,
        cancellation: Option<&AtomicBool>,
        on_counted: impl FnOnce(),
    ) -> Result<u64, AppCoreError> {
        cancellable_admission_count(cancellation, || {
            let result = self.count_model_text_tokens(model, text)?;
            on_counted();
            Ok(result)
        })
    }

    pub(super) fn count_model_text_tokens(
        &self,
        model: &ModelManifest,
        text: &str,
    ) -> Result<u64, AppCoreError> {
        if model.multipart().is_some() {
            return Err(AppCoreError::UnsupportedConversationContent);
        }
        if let Some(metadata) = self.external_primary(model)? {
            return self
                .exact_tokenizer
                .count(metadata.local_path, text)
                .map_err(Into::into);
        }
        if model.backend() == InferenceBackend::Ollama {
            let blobs = self
                .ollama_models_directory
                .as_ref()
                .ok_or(AppCoreError::InstalledModelInvalid)?
                .join("blobs");
            if let Some(tokenizer) = model
                .ollama_distribution()
                .and_then(model_runtime::OllamaDistribution::tokenizer_blob)
            {
                return self
                    .exact_tokenizer
                    .count_ollama_tensor(
                        blobs.join(format!("sha256-{}", tokenizer.sha256())),
                        tokenizer.sha256(),
                        text,
                    )
                    .map_err(Into::into);
            }
            return self
                .exact_tokenizer
                .count(
                    blobs.join(format!("sha256-{}", model.artifact().sha256())),
                    text,
                )
                .map_err(Into::into);
        }
        let path = self
            .with_storage(|storage| storage.model(&model.artifact().key().to_string()))?
            .ok_or(AppCoreError::InstalledModelNotFound)?
            .local_path;
        self.exact_tokenizer.count(path, text).map_err(Into::into)
    }
}

fn cancellable_admission_count(
    cancellation: Option<&AtomicBool>,
    count: impl FnOnce() -> Result<u64, AppCoreError>,
) -> Result<u64, AppCoreError> {
    let cancelled = || cancellation.is_some_and(|flag| flag.load(Ordering::Acquire));
    if cancelled() {
        return Err(InferenceError::Cancelled.into());
    }
    let result = count();
    if cancelled() {
        return Err(InferenceError::Cancelled.into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{AppCoreError, AtomicBool, InferenceError, Ordering, cancellable_admission_count};

    #[test]
    fn a_cancelled_token_count_cannot_admit_the_old_prompt() {
        let stopped = AtomicBool::new(false);
        let result = cancellable_admission_count(Some(&stopped), || {
            stopped.store(true, Ordering::Release);
            Ok(64)
        });
        assert!(matches!(
            result,
            Err(AppCoreError::Inference(InferenceError::Cancelled))
        ));
        let entered = std::cell::Cell::new(false);
        let result = cancellable_admission_count(Some(&stopped), || {
            entered.set(true);
            Ok(64)
        });
        assert!(matches!(
            result,
            Err(AppCoreError::Inference(InferenceError::Cancelled))
        ));
        assert!(!entered.get());
    }
}
