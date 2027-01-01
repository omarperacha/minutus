//! Synchronises a synthetic cancellation against the real Ollama registry.

use std::{sync::Barrier, thread};

use super::{AppCore, AppCoreError, DownloadCancellation, InferenceError};

impl AppCore {
    /// Checks signed-probe cancellation while a registration waits for the registry.
    ///
    /// # Errors
    /// Reports an unavailable registry or an unexpected registration.
    pub fn check_ollama_registration_for_steering_probe(&self) -> Result<(), AppCoreError> {
        let pass = "matrix-blocked-registration";
        let cancellation = DownloadCancellation::new();
        let registry = self
            .ollama_generations
            .lock()
            .map_err(|_| AppCoreError::OllamaServiceUnavailable)?;
        let ready = Barrier::new(2);
        let result = thread::scope(|threads| {
            let contender = threads.spawn(|| {
                ready.wait();
                self.register_ollama_generation(pass, &cancellation)
            });
            ready.wait();
            cancellation.cancel();
            drop(registry);
            contender.join()
        })
        .map_err(|_| AppCoreError::OllamaServiceUnavailable)?;
        if !matches!(
            result,
            Err(AppCoreError::Inference(InferenceError::Cancelled))
        ) || self.stop_generation(pass)?
        {
            return Err(InferenceError::GenerationAlreadyActive.into());
        }
        Ok(())
    }
}
