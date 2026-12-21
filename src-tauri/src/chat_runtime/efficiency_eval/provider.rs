//! Evaluator composition for an external experiment or the actual packaged provider.

use std::{
    ffi::{OsStr, OsString},
    fs,
    path::Path,
    process::Command,
};

use app_core::AppCore;
use ipc_types::ModelSelection;
use model_runtime::OllamaProviderConfig;

use super::EvalResult;

pub(super) fn initialize(
    directory: &Path,
    application: &Path,
    tokenizer: &Path,
    files: &[OsString],
    glimmer: bool,
) -> EvalResult<(AppCore, Option<ModelSelection>)> {
    if !files.is_empty() {
        let (core, selection) =
            initialize_packaged(directory, application, tokenizer, files, glimmer)?;
        return Ok((core, Some(selection)));
    }
    let models = std::env::var_os("ZETA_DEV_OLLAMA_MODELS")
        .ok_or("ZETA_DEV_OLLAMA_MODELS must name an isolated Qwen store")?;
    let core = initialize_ollama(directory, tokenizer, &models)?;
    let model = core
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.key().id() == "qwen/qwen3.8-27b")
        .ok_or("pinned Qwen catalogue entry missing")?;
    core.set_default_model(
        &ModelSelection {
            model_id: model.key().id().to_owned(),
            model_version: model.key().version().to_owned(),
        },
        &super::trials::timestamp()?,
    )?;
    Ok((core, None))
}

fn initialize_ollama(directory: &Path, tokenizer: &Path, models: &OsStr) -> EvalResult<AppCore> {
    match std::env::var("ZETA_DEV_OLLAMA_ADDRESS") {
        Ok(address) => Ok(AppCore::initialize_with_development_ollama(
            directory.join("app-data"),
            OllamaProviderConfig::loopback(address.parse()?)?,
            tokenizer,
            models,
        )?),
        Err(std::env::VarError::NotPresent) => {
            let executable = std::env::current_exe()?;
            let contents = executable
                .parent()
                .and_then(Path::parent)
                .ok_or("packaged evaluator has no Contents directory")?;
            let runtime = contents.join("Resources/ollama-runtime/ollama");
            if !runtime.is_file() {
                return Err("managed evaluation requires the packaged app runtime".into());
            }
            let data = directory.join("app-data");
            fs::create_dir(&data)?;
            // APFS clones preserve regular model files and isolate provider writes.
            // No fallback to a full multi-gigabyte copy or shared writable store.
            let status = Command::new("/bin/cp")
                .args(["-cR"])
                .arg(Path::new(models).canonicalize()?)
                .arg(data.join("ollama-models"))
                .status()?;
            if !status.success() {
                return Err("could not clone the isolated model store".into());
            }
            Ok(AppCore::initialize_with_guarded_bundled_ollama(
                data, runtime, tokenizer, executable,
            )?)
        }
        Err(error) => Err(error.into()),
    }
}

fn initialize_packaged(
    directory: &Path,
    application: &Path,
    tokenizer: &Path,
    files: &[OsString],
    glimmer: bool,
) -> EvalResult<(AppCore, ModelSelection)> {
    let runtime = application
        .parent()
        .and_then(Path::parent)
        .ok_or("evaluator has no Contents directory")?
        .join("Resources/ollama-runtime/ollama");
    let core = AppCore::initialize_with_guarded_bundled_ollama(
        directory.join("app-data"),
        runtime,
        tokenizer,
        application,
    )?;
    let core = crate::model_file_access::configure(core, application)?;
    let id = if glimmer {
        "meta-models/muse-glimmer-1.5-30b"
    } else {
        "qwen/qwen4-35b-a3b"
    };
    let model = core
        .model_catalogue()
        .models()
        .iter()
        .find(|model| model.key().id() == id)
        .ok_or("pinned packaged model catalogue entry missing")?;
    let artifacts = model
        .required_artifacts()
        .chain(
            model
                .companions()
                .iter()
                .filter(|item| {
                    glimmer
                        && files.len() == 3
                        && item.kind() == model_runtime::CompanionKind::DraftModel
                })
                .map(model_runtime::CompanionArtifact::artifact),
        )
        .collect::<Vec<_>>();
    if artifacts.len() != files.len() {
        return Err("fixture does not match the pinned catalogue".into());
    }
    for (artifact, file) in artifacts.into_iter().zip(files) {
        let path = fs::canonicalize(file)?;
        let bookmark =
            crate::model_file_access::bookmark_for_import(&path).map_err(|error| error.message)?;
        eprintln!("Verifying {id} fixture {}", artifact.key().id());
        core.register_catalogue_module_with_access(
            model.key(),
            artifact.key().id(),
            &path,
            bookmark,
            |_, _| {},
        )?;
    }
    let selection = ModelSelection {
        model_id: model.key().id().to_owned(),
        model_version: model.key().version().to_owned(),
    };
    Ok((core, selection))
}
