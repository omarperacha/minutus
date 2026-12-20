//! Exercises the signed Staging model setup path with a real projector transfer.
use app_core::{AppCore, AppCoreError};
use ipc_types::{ModelModuleSource, ModelRegistrationState};
use model_runtime::{DownloadCancellation, DownloadError, DownloadPhase, glimmer_native};
use serde_json::json;
use std::error::Error;

pub(super) fn execute() -> Result<(), Box<dyn Error>> {
    let fixtures = std::env::current_dir()?
        .join("tmp/glm003-fixtures")
        .canonicalize()?;
    let state = tempfile::Builder::new()
        .prefix("setup-")
        .tempdir_in(&fixtures)?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let bin = executable
        .parent()
        .ok_or("missing bundle executable directory")?;
    let initialize = || -> Result<AppCore, AppCoreError> {
        let core = AppCore::initialize_with_guarded_bundled_ollama(
            state.path(),
            bin.join("../Resources/ollama-runtime/ollama"),
            bin.join("zeta-tokenizer"),
            &executable,
        )?;
        crate::model_file_access::configure(core, &executable)
    };
    let core = initialize()?;
    let catalogue = core.model_catalogue().models();
    if catalogue
        .iter()
        .any(|model| model.key().id() == "meta-models/muse-glimmer-30b")
    {
        return Err("retired Glimmer is still in the catalogue".into());
    }
    let model = catalogue
        .iter()
        .find(|model| model.key().id() == glimmer_native::MODEL_ID)
        .ok_or("missing Staging model")?;
    let key = model.key().clone();
    let [projector, draft] = model.companions() else {
        return Err("unexpected companions".into());
    };
    let projector_id = projector.artifact().key().id().to_owned();
    let draft_id = draft.artifact().key().id().to_owned();
    let projector_bytes = projector.artifact().download_bytes();
    let target = model.artifact();
    let target_path = fixtures.join(target.file_name());
    core.register_catalogue_module(&key, target.key().id(), &target_path, |_, _| {})?;
    if core.catalogue_model_installed(&key)? {
        return Err("target alone became ready".into());
    }
    let cancellation = DownloadCancellation::new();
    let mut cancelled_at = 0;
    let interrupted = core.download_required_modules(&key, &cancellation, |_, step, bytes, _| {
        if step.phase() == DownloadPhase::Downloading && bytes >= 32 * 1024 * 1024 {
            cancelled_at = bytes;
            cancellation.cancel();
        }
    });
    if !matches!(
        interrupted,
        Err(AppCoreError::ModelDownload(DownloadError::Cancelled))
    ) {
        return Err(format!("projector cancellation did not complete: {interrupted:?}").into());
    }
    println!(
        "{}",
        json!({"case":"cancelled-projector", "bytes":cancelled_at})
    );
    core.shutdown()?;
    drop(core);

    let core = initialize()?;
    let mut active = None;
    let mut first_transfer = None;
    core.download_required_modules(
        &key,
        &DownloadCancellation::new(),
        |id, step, bytes, total| {
            active = Some((id.to_owned(), total));
            if step.phase() == DownloadPhase::Downloading && first_transfer.is_none() {
                first_transfer = Some(bytes);
            }
        },
    )?;
    let modules = core.catalogue_modules(&key)?;
    if active != Some((projector_id, projector_bytes))
        || first_transfer != Some(cancelled_at)
        || !core.catalogue_model_installed(&key)?
        || modules[0].source != Some(ModelModuleSource::Imported)
        || modules[1].source != Some(ModelModuleSource::Downloaded)
        || modules[2].registration_state != ModelRegistrationState::NotInstalled
        || core
            .register_catalogue_module(&key, &draft_id, &target_path, |_, _| {})
            .is_ok()
        || !core.catalogue_model_installed(&key)?
    {
        return Err("required setup or draft isolation failed".into());
    }
    core.shutdown()?;
    println!(
        "{}",
        json!({"case":"acquisition", "outcome":"passed", "projectorBytes":projector_bytes, "resumedAt":first_transfer})
    );
    Ok(())
}
