//! Local signed-app qualification with entirely disposable inputs supplied over stdin.

use std::{ffi::OsStr, process::ExitCode};

pub(crate) fn dispatch() -> Option<ExitCode> {
    if std::env::args_os().nth(1).as_deref() != Some(OsStr::new("--qualify-skill-pdf")) {
        return None;
    }
    #[cfg(debug_assertions)]
    let result = match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Signed PDF qualification failed: {error}");
            ExitCode::FAILURE
        }
    };
    #[cfg(not(debug_assertions))]
    let result = {
        eprintln!("Signed PDF qualification requires a debug build");
        ExitCode::FAILURE
    };
    Some(result)
}

#[cfg(debug_assertions)]
fn execute() -> Result<(), Box<dyn std::error::Error>> {
    use std::{
        collections::BTreeMap,
        fs,
        io::{Read, Write},
        path::{Component, Path},
        sync::Arc,
    };

    use app_core::AppCore;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        snapshot: BTreeMap<String, String>,
        document: String,
    }

    let fixture: Fixture = serde_json::from_reader(std::io::stdin().take(24 * 1024 * 1024))?;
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
    let document = STANDARD.decode(fixture.document)?;
    let source = workspace.join("input.pdf");
    fs::write(&source, &document)?;

    let core = AppCore::initialize(root.path().join("app-data"))?;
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

#[cfg(debug_assertions)]
fn qualify_standalone_python(
    core: &app_core::AppCore,
    root: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, sync::Arc};

    let generic = root.join("text-result");
    fs::create_dir_all(generic.join("scripts"))?;
    fs::write(
        generic.join("SKILL.md"),
        "---\nname: text-result\ndescription: Exercise isolated text output\n---\nUse scripts/run.py.\n",
    )?;
    fs::write(
        generic.join("scripts/run.py"),
        "from pathlib import Path\nPath('outputs/result').write_text('packaged Python')\n",
    )?;
    let preview = core
        .stage_skill_folder(&generic)
        .map_err(|error| error.message)?;
    core.confirm_skill_install(&preview.review_id, false)
        .map_err(|error| error.message)?;
    let selection = core
        .skill_requested_in_message("Use the text-result skill to run the script.")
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
    let result = core
        .run_confirmed_python_skill(review, true)
        .map_err(|error| error.message)?;
    if result.as_deref() != Some(b"packaged Python".as_slice()) {
        return Err("standalone Python returned an unexpected artifact".into());
    }
    Ok(())
}
