//! Local signed-app qualification with entirely disposable inputs supplied over stdin.

use std::{ffi::OsStr, process::ExitCode};

pub(crate) fn dispatch() -> Option<ExitCode> {
    let argument = std::env::args_os().nth(1);
    if argument.as_deref() == Some(OsStr::new("--qualify-skill-python-release")) {
        return Some(match qualify_release() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Signed skill release qualification failed: {error}");
                ExitCode::FAILURE
            }
        });
    }
    if argument.as_deref() != Some(OsStr::new("--qualify-skill-pdf")) {
        return None;
    }
    let result = match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Signed PDF qualification failed: {error}");
            ExitCode::FAILURE
        }
    };
    Some(result)
}

fn execute() -> Result<(), Box<dyn std::error::Error>> {
    use std::{
        collections::BTreeMap,
        fs,
        io::{Read, Write},
        path::{Component, Path},
        sync::Arc,
    };

    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        snapshot: BTreeMap<String, String>,
        document: String,
    }

    let fixture: Fixture = serde_json::from_reader(std::io::stdin().take(24 * 1024 * 1024))?;
    let document = STANDARD.decode(fixture.document)?;
    #[cfg(not(debug_assertions))]
    {
        use sha2::{Digest, Sha256};
        if format!("{:x}", Sha256::digest(&document))
            != "09aa24b0a15f90a7f645c4cd6c51deaf74d05d08bdf930f79b886ed6cfeaf95a"
        {
            return Err("release PDF qualification only accepts the fixed disposable PDF".into());
        }
    }
    let root = tempfile::tempdir()?;
    let skill = root.path().join("pdf");
    fs::create_dir(&skill)?;
    for (name, content) in fixture.snapshot {
        if name.is_empty()
            || !Path::new(&name)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err("invalid qualification fixture path".into());
        }
        let file = skill.join(name);
        fs::create_dir_all(file.parent().ok_or("fixture has no parent")?)?;
        fs::write(file, STANDARD.decode(content)?)?;
    }
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace)?;
    let source = workspace.join("input.pdf");
    fs::write(&source, &document)?;

    let core = qualification_core(root.path())?;
    let now = "2026-12-17T12:00:00Z";
    let project = core.create_project("Signed PDF qualification", now)?;
    let grant = core.add_project_workspace(&project.id, &workspace, vec![1], now)?;
    let preview = core
        .stage_skill_folder(&skill)
        .map_err(|error| error.message)?;
    core.confirm_skill_install(&preview.review_id, false)
        .map_err(|error| error.message)?;
    let selection = core
        .skill_requested_in_message("Use the pdf skill to fill the form.")
        .map_err(|error| error.message)?
        .ok_or("missing pinned PDF skill")?;
    let activity = Arc::new(core.begin_chat_activity()?);
    let active = core
        .activate_skill(selection, &activity)
        .map_err(|error| error.message)?;
    let review = core
        .review_skill_pdf(
            &active,
            &project.id,
            &grant.grant_id,
            &workspace,
            "input.pdf",
            &serde_json::json!([{"fieldId":"participant", "page":1, "value":"Minutus Fixture"}]),
        )
        .map_err(|error| error.message)?;
    let output = core
        .fill_confirmed_skill_pdf(review)
        .map_err(|error| error.message)?;
    if fs::read(&source)? != document {
        return Err("signed qualification changed the source form".into());
    }
    drop(activity);
    qualify_standalone_python(&core, root.path())?;
    std::io::stdout().write_all(&output)?;
    Ok(())
}

fn qualification_core(
    root: &std::path::Path,
) -> Result<app_core::AppCore, Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)]
    let core = app_core::AppCore::initialize(root.join("app-data"))?;
    #[cfg(not(debug_assertions))]
    let core = {
        let executable = std::env::current_exe()?;
        let bin = executable
            .parent()
            .ok_or("the executable has no parent directory")?;
        app_core::AppCore::initialize_with_guarded_bundled_ollama(
            root.join("app-data"),
            bin.join("../Resources/ollama-runtime/ollama"),
            bin.join("zeta-tokenizer"),
            &executable,
        )?
    };
    Ok(core)
}

// Both release probes use disposable application data. The PDF probe also
// binds the fixed input and the existing qualified publisher snapshot.
fn qualify_release() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let core = qualification_core(root.path())?;
    qualify_standalone_python(&core, root.path())?;
    let missing = run_standalone_fixture(
        &core,
        root.path(),
        "missing-import-fixture",
        "import minutus_missing_dependency_probe\n",
    )?;
    if !matches!(missing, app_core::PythonSkillResult::MissingModule(Some(ref name)) if name == "minutus_missing_dependency_probe")
    {
        return Err("the missing import was not reported as a bounded module name".into());
    }
    println!(
        "The packaged Python worker produced the control artifact and classified the missing import."
    );
    qualify_packaged_quickjs()?;
    Ok(())
}

fn qualify_packaged_quickjs() -> Result<(), Box<dyn std::error::Error>> {
    use computation_runtime::{
        ComputationCancellation, ComputationOutput, ComputationRequest, ComputationRunner,
        OutputExpectation, OutputKind, RunnerStatus,
    };

    let executable = std::env::current_exe()?;
    let broker = executable.with_file_name("zeta-computation-broker");
    let runner = ComputationRunner::new(broker);
    let cancellation = ComputationCancellation::new();
    let output = OutputExpectation::new(OutputKind::Json, 128, 1)?;
    let success = ComputationRequest::new(
        "skill-release-quickjs-success",
        "export default function compute(zeta) { return 6 * 7; }",
        Vec::new(),
        output.clone(),
    )?;
    let success = runner
        .execute(&success, &cancellation)
        .map_err(|error| format!("Packaged QuickJS control failed to execute: {error}"))?;
    if success.status() != RunnerStatus::Completed
        || success.output() != Some(&ComputationOutput::Json(serde_json::json!(42)))
    {
        return Err(format!("Packaged QuickJS control returned {:?}", success.status()).into());
    }

    let failure = ComputationRequest::new(
        "skill-release-quickjs-failure",
        "export default function compute(zeta) { throw new Error('Qualification failure'); }",
        Vec::new(),
        output,
    )?;
    let failure = runner.execute(&failure, &cancellation)?;
    if failure.status() != RunnerStatus::RuntimeFailed || failure.output().is_some() {
        return Err(format!("Packaged QuickJS failure returned {:?}", failure.status()).into());
    }
    println!(
        "The packaged QuickJS broker returned 42 and reported an intentional runtime failure."
    );
    Ok(())
}

fn qualify_standalone_python(
    core: &app_core::AppCore,
    root: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let result = run_standalone_fixture(
        core,
        root,
        "text-result",
        "from pathlib import Path\nPath('outputs/result').write_text('packaged Python')\n",
    )?;
    if !matches!(result, app_core::PythonSkillResult::Completed(Some(ref bytes)) if bytes == b"packaged Python")
    {
        return Err("standalone Python returned an unexpected artifact".into());
    }
    Ok(())
}

fn run_standalone_fixture(
    core: &app_core::AppCore,
    root: &std::path::Path,
    name: &str,
    source: &str,
) -> Result<app_core::PythonSkillResult, Box<dyn std::error::Error>> {
    use std::{fs, sync::Arc};

    let generic = root.join(name);
    fs::create_dir_all(generic.join("scripts"))?;
    fs::write(
        generic.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Exercise isolated Python\n---\nUse scripts/run.py.\n"
        ),
    )?;
    fs::write(generic.join("scripts/run.py"), source)?;
    let preview = core
        .stage_skill_folder(&generic)
        .map_err(|error| error.message)?;
    core.confirm_skill_install(&preview.review_id, false)
        .map_err(|error| error.message)?;
    let selection = core
        .skill_requested_in_message(&format!("Use the {name} skill to run the script."))
        .map_err(|error| error.message)?
        .ok_or("missing standalone Python fixture")?;
    let activity = Arc::new(core.begin_chat_activity()?);
    let active = core
        .activate_skill(selection, &activity)
        .map_err(|error| error.message)?;
    if !core.can_run_skill_python(&active) {
        return Err("standalone Python was unavailable in the signed host".into());
    }
    let script = core
        .prepare_python_skill_script(&active, "scripts/run.py", &[])
        .map_err(|error| error.message)?;
    let review = core
        .review_python_skill_without_inputs(script)
        .map_err(|error| error.message)?;
    core.run_confirmed_python_skill(review, true)
        .map_err(|error| error.message.into())
}
