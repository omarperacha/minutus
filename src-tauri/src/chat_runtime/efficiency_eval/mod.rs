//! Opt-in fixture evaluation using the production desktop generation loop.
//!
//! This debug-only composition entry point creates a new private store and has
//! no webview or IPC surface. It does not replace admission, tools or inference.

mod history;
mod images;
mod provider;
mod recording;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod steering;
mod tool_scope;
mod trials;
mod watchdog;
mod workspace;
pub(crate) use tool_scope::tool_denial;

use std::{error::Error, ffi::OsStr, fs, path::PathBuf, sync::Arc};

use crate::{
    app_state::ChatGenerationControl, evm_approval::EvmApprovalControl,
    wallet_lifecycle::WalletControl, x402_approval::X402ApprovalControl,
};

type EvalResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

fn packaged_model(flag: Option<&OsStr>, file_count: usize) -> EvalResult<Option<&'static str>> {
    match (flag.and_then(OsStr::to_str), file_count) {
        (Some("--inkling-usability-eval"), 2) => Ok(Some("thinkingmachines/inkling-2-mini")),
        (Some("--glimmer-usability-eval"), 2 | 3) => Ok(Some("meta-models/muse-glimmer-1.5-30b")),
        (Some("--qwen-efficiency-eval"), 4) => Ok(Some("qwen/qwen4-35b-a3b")),
        (Some("--qwen-efficiency-eval"), 0) => Ok(None),
        _ => Err("the requested evaluator received the wrong number of model files".into()),
    }
}

pub(crate) fn run() -> EvalResult<()> {
    let argument = std::env::args_os().nth(1);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if argument.as_deref() == Some(OsStr::new("--steering-provider-probe")) {
        return steering::run();
    }
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [suite_path, directory, files @ ..] = args.as_slice() else {
        return Err("pass the suite, a new run directory and the required model files".into());
    };
    let packaged = packaged_model(argument.as_deref(), files.len())?;
    let suite_path = fs::canonicalize(suite_path)?;
    let suite = trials::Suite::read(&suite_path)?;
    let directory = PathBuf::from(directory);
    // Exclusive creation prevents accidental reuse of ordinary application data.
    fs::create_dir(&directory)?;
    let directory = fs::canonicalize(directory)?;
    let application = std::env::current_exe()?;
    let executable = application
        .parent()
        .ok_or("executable has no parent")?
        .join("zeta-tokenizer");
    let (core, selection) =
        provider::initialize(&directory, &application, &executable, files, packaged)?;
    let core = Arc::new(core);
    core.create_project("Local model evaluation", &trials::timestamp()?)?;
    fs::copy(&suite_path, directory.join("suite.json"))?;
    let control = Arc::new(ChatGenerationControl::new());
    let shutdown_core = Arc::clone(&core);
    let shutdown_control = Arc::clone(&control);
    let outcome = Arc::new(std::sync::Mutex::new(None));
    let worker_outcome = Arc::clone(&outcome);
    let mut context = crate::app_context();
    context.config_mut().app.windows.clear();
    let workspace_tools = selection.is_some() && !suite.empty_wallet_contract;
    let app = tauri::Builder::default()
        .manage(Arc::clone(&core))
        .manage(tool_scope::RestrictedTools::new(workspace_tools))
        .manage(
            WalletControl::initialize(directory.join("wallets"), None)
                .map_err(|error| error.to_string())?,
        )
        .manage(X402ApprovalControl::new())
        .manage(EvmApprovalControl::new())
        .setup(move |app| {
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("qwen-efficiency-eval".to_owned())
                .spawn(move || {
                    // A failed worker must exit the evaluator, not leave an
                    // event loop and its inference process resident indefinitely.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        trials::run(
                            &handle,
                            &core,
                            &control,
                            &executable,
                            &directory,
                            &suite,
                            selection.as_ref(),
                        )
                    }))
                    .unwrap_or_else(|_| Err("Evaluation worker panicked".into()));
                    let exit_status = i32::from(result.is_err());
                    if let Ok(mut outcome) = worker_outcome.lock() {
                        *outcome = Some(result.map_err(|error| error.to_string()));
                    }
                    handle.exit(exit_status);
                })?;
            Ok(())
        })
        .build(context)?;
    app.run_return(move |_, event| match event {
        // A windowless evaluator stays alive until its worker explicitly exits.
        tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        tauri::RunEvent::Exit => {
            shutdown_control.cancel_active();
            if let Err(error) = shutdown_core.shutdown() {
                eprintln!("Evaluation shutdown failed: {error}");
            }
        }
        _ => {}
    });
    outcome
        .lock()
        .map_err(|_| "evaluation outcome unavailable")?
        .take()
        .ok_or("evaluation interrupted before completion")?
        .map_err(Into::into)
}
