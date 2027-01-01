use std::{error::Error, sync::Barrier, thread};

use super::{AppCore, AppCoreError, DownloadCancellation, InferenceError};

#[test]
fn cancelled_and_duplicate_passes_cannot_take_ollama_registration() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let app = AppCore::initialize(directory.path())?;
    let cancelled = DownloadCancellation::new();
    cancelled.cancel();
    assert!(matches!(
        app.register_ollama_generation("old", &cancelled),
        Err(AppCoreError::Inference(InferenceError::Cancelled))
    ));
    assert!(!app.stop_generation("old")?);

    let active = DownloadCancellation::new();
    let duplicate = DownloadCancellation::new();
    app.register_ollama_generation("new", &active)?;
    assert!(matches!(
        app.register_ollama_generation("new", &duplicate),
        Err(AppCoreError::Inference(
            InferenceError::GenerationAlreadyActive
        ))
    ));
    assert!(app.stop_generation("new")?);
    assert!(active.is_cancelled());
    assert!(!duplicate.is_cancelled());
    Ok(())
}

#[test]
fn cancellation_wins_while_ollama_registration_waits_for_the_registry() -> Result<(), Box<dyn Error>>
{
    let directory = tempfile::tempdir()?;
    let app = AppCore::initialize(directory.path())?;
    let cancellation = DownloadCancellation::new();
    let registry = app
        .ollama_generations
        .lock()
        .map_err(|_| "registry poisoned")?;
    let ready = Barrier::new(2);
    let result = thread::scope(|threads| {
        let registration = threads.spawn(|| {
            ready.wait();
            app.register_ollama_generation("pending", &cancellation)
        });
        ready.wait();
        cancellation.cancel();
        drop(registry);
        registration.join()
    })
    .map_err(|_| "registration fixture panicked")?;
    assert!(matches!(
        result,
        Err(AppCoreError::Inference(InferenceError::Cancelled))
    ));
    assert!(!app.stop_generation("pending")?);
    Ok(())
}
