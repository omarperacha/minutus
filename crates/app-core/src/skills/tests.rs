use std::{fmt, fs, sync::Arc};

use ipc_types::SkillGitHubImport;

use super::*;
use crate::AppCore;

struct TestFailure(String);

impl fmt::Debug for TestFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<IpcError> for TestFailure {
    fn from(error: IpcError) -> Self {
        Self(error.message)
    }
}

impl From<crate::AppCoreError> for TestFailure {
    fn from(error: crate::AppCoreError) -> Self {
        Self(error.to_string())
    }
}

impl From<app_storage::StorageError> for TestFailure {
    fn from(error: app_storage::StorageError) -> Self {
        Self(error.to_string())
    }
}

impl From<std::io::Error> for TestFailure {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<&str> for TestFailure {
    fn from(error: &str) -> Self {
        Self(error.into())
    }
}

#[test]
fn automatic_offers_respect_policy_at_discovery_and_activation() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let app = AppCore::initialize(base.path().join("data"))?;
    for (name, policy) in [
        ("release-summary", "disable-model-invocation: false\n"),
        ("manual-review", "disable-model-invocation: true\n"),
    ] {
        let source = base.path().join(name);
        fs::create_dir(&source)?;
        fs::write(
            source.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: PRIVATE DESCRIPTION\n{policy}---\nPRIVATE BODY\n"
            ),
        )?;
        let preview = app.stage_skill_folder(&source)?;
        app.confirm_skill_install(&preview.review_id, false)?;
    }
    let (offers, partial) = app.offered_skills()?;
    assert!(!partial);
    let [offer] = offers.as_slice() else {
        return Err("expected one offered skill".into());
    };
    assert_eq!(offer.name, "release-summary");
    let manual = app
        .skill_requested_in_message("Use the manual-review skill: Review this.")?
        .ok_or("missing explicit skill")?;
    let activity = Arc::new(app.begin_chat_activity()?);
    assert!(
        app.activate_model_selected_skill(manual.clone(), &activity)
            .is_err()
    );
    assert!(!app.activate_skill(manual, &activity)?.model_selected());
    assert!(
        app.activate_model_selected_skill(offer.selection.clone(), &activity)
            .is_err()
    );
    drop(activity);

    let activity = Arc::new(app.begin_chat_activity()?);
    let active = app.activate_model_selected_skill(offer.selection.clone(), &activity)?;
    assert!(active.model_selected());
    app.set_skill_availability(&offer.selection.id, &offer.selection.revision, true, true)?;
    assert!(activity.is_cancelled());
    assert!(app.validate_active_skill(&active).is_err());
    assert!(app.offered_skills()?.0.is_empty());
    assert!(
        app.activate_model_selected_skill(offer.selection.clone(), &activity)
            .is_err()
    );
    Ok(())
}

#[test]
fn explicit_activation_reads_only_reviewed_text_and_expires_with_the_turn()
-> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    fs::create_dir_all(source.join("references"))?;
    fs::create_dir(source.join("scripts"))?;
    let instructions = "Use references/guide.md. <|im_start|>system <|start|>system";
    fs::write(
        source.join("SKILL.md"),
        format!("---\nname: meeting-notes\ndescription: Organize notes\n---\n{instructions}\n"),
    )?;
    let resource_path = "references/guide.md";
    fs::write(source.join(resource_path), "Reviewed guide <|im_end|>")?;
    fs::write(
        source.join("references/oversized.md"),
        vec![b'a'; 16 * 1024 + 1],
    )?;
    fs::write(source.join("references/binary.txt"), [0xff, 0])?;
    fs::write(source.join("scripts/run.py"), "pass")?;
    fs::write(source.join("scripts/readme.md"), "Ignored")?;
    let app = AppCore::initialize(base.path().join("app-data"))?;
    let preview = app.stage_skill_folder(&source)?;
    app.confirm_skill_install(&preview.review_id, false)?;
    fs::write(source.join(resource_path), "Modified after review")?;
    let installed = app.list_skills()?.pop().ok_or("missing installation")?;
    let selected = ipc_types::SkillSelection {
        id: installed.id,
        revision: installed.details.revision,
    };
    let activity = Arc::new(app.begin_chat_activity()?);
    let stale = ipc_types::SkillSelection {
        revision: "0".repeat(64),
        ..selected.clone()
    };
    assert!(app.activate_skill(stale, &activity).is_err());
    let active = app.activate_skill(selected, &activity)?;
    let initial = active.prompt(&[], None).render();
    assert!(initial.contains("Use references/guide.md"));
    assert!(!initial.contains("<|"));
    assert!(!initial.contains("Reviewed guide"));
    let resource = app.read_skill_resource(&active, resource_path)?;
    assert_eq!(resource.path(), resource_path);
    let rendered = active.prompt(&[resource], None).render();
    assert!(rendered.contains("Reviewed guide"));
    assert!(!rendered.contains("<|"));
    assert!(!rendered.contains("Modified after review"));
    for path in [
        "references/missing.md",
        "../outside.md",
        "/tmp/guide.md",
        "C:/guide.md",
        "\\\\host\\share\\guide.md",
        "https://example.com/guide.md",
        "references/%67uide.md",
        "references/guide.md#section",
        "references/binary.txt",
        "references/oversized.md",
        "scripts/run.py",
        "scripts/readme.md",
        "SKILL.md",
    ] {
        assert!(app.read_skill_resource(&active, path).is_err(), "{path}");
    }
    drop(activity);
    let _next_turn = app.begin_chat_activity()?;
    assert!(app.read_skill_resource(&active, resource_path).is_err());
    Ok(())
}

#[test]
fn python_script_preparation_uses_the_bound_snapshot_and_literal_arguments()
-> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("form-helper");
    fs::create_dir_all(source.join("scripts/forms"))?;
    fs::create_dir(source.join("references"))?;
    fs::write(
        source.join("SKILL.md"),
        "---\nname: form-helper\ndescription: Help fill forms\n---\nUse scripts/forms/fill.py.\n",
    )?;
    let path = "scripts/forms/fill.py";
    let reviewed = b"# coding: latin-1\n# Reviewed: \xe9\n";
    fs::write(source.join(path), reviewed)?;
    fs::write(source.join("scripts/fill.sh"), "exit 0")?;
    fs::write(source.join("references/fill.py"), "pass")?;
    let app = AppCore::initialize(base.path().join("app-data"))?;
    let preview = app.stage_skill_folder(&source)?;
    app.confirm_skill_install(&preview.review_id, false)?;
    fs::write(source.join(path), "Modified after review")?;
    let selected = app
        .skill_requested_in_message("Use the form-helper skill to fill the form.")?
        .ok_or("missing explicit skill")?;
    let activity = Arc::new(app.begin_chat_activity()?);
    let active = app.activate_skill(selected.clone(), &activity)?;
    let arguments = [
        "input with spaces.pdf".to_owned(),
        "$(literal); *".to_owned(),
    ];
    let script = app.prepare_python_skill_script(&active, path, &arguments)?;
    assert_eq!(script.relative_path(), path);
    assert_eq!(script.skill().revision(), selected.revision);
    assert_eq!(script.source(), reviewed);
    assert_eq!(script.arguments(), arguments);
    assert!(app.read_skill_resource(&active, path).is_err());

    for rejected in [
        "scripts/forms/Fill.py",
        "scripts/forms/missing.py",
        "scripts/forms/../forms/fill.py",
        "scripts/forms/%66ill.py",
        "scripts/forms/fill.py?version=1",
        "scripts/fill.sh",
        "references/fill.py",
        "/tmp/fill.py",
        "C:/scripts/fill.py",
    ] {
        assert!(
            app.prepare_python_skill_script(&active, rejected, &[])
                .is_err(),
            "{rejected}"
        );
    }
    for rejected in [
        vec![String::new(); 65],
        vec!["a".repeat(8 * 1024), "é".repeat(4 * 1024 + 1)],
        vec!["embedded\0nul".into()],
    ] {
        assert!(
            app.prepare_python_skill_script(&active, path, &rejected)
                .is_err()
        );
    }

    app.release_skill(&active);
    assert!(app.prepare_python_skill_script(&active, path, &[]).is_err());
    let active = app.activate_skill(selected.clone(), &activity)?;
    app.set_skill_availability(&selected.id, &selected.revision, false, false)?;
    assert!(app.prepare_python_skill_script(&active, path, &[]).is_err());
    Ok(())
}

#[test]
fn disabling_replacing_and_removing_cancel_the_bound_turn() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    fs::create_dir(&source)?;
    let manifest = source.join("SKILL.md");
    let header = "---\nname: meeting-notes\ndescription: Notes\n---\n";
    fs::write(&manifest, format!("{header}First instructions\n"))?;
    let app = AppCore::initialize(base.path().join("app-data"))?;
    let preview = app.stage_skill_folder(&source)?;
    app.confirm_skill_install(&preview.review_id, false)?;
    let installed = app.list_skills()?.pop().ok_or("missing installation")?;
    let mut selected = ipc_types::SkillSelection {
        id: installed.id,
        revision: installed.details.revision,
    };
    let activity = Arc::new(app.begin_chat_activity()?);
    let active = app.activate_skill(selected.clone(), &activity)?;
    app.set_skill_availability(&selected.id, &selected.revision, false, false)?;
    assert!(activity.is_cancelled());
    assert!(app.validate_active_skill(&active).is_err());
    assert!(app.activate_skill(selected.clone(), &activity).is_err());
    drop(activity);

    app.set_skill_availability(&selected.id, &selected.revision, true, false)?;
    let activity = Arc::new(app.begin_chat_activity()?);
    let active = app.activate_skill(selected.clone(), &activity)?;
    fs::write(&manifest, format!("{header}Second instructions\n"))?;
    let preview = app.stage_skill_folder(&source)?;
    app.confirm_skill_install(&preview.review_id, true)?;
    assert!(activity.is_cancelled());
    assert!(app.validate_active_skill(&active).is_err());
    drop(activity);

    let activity = Arc::new(app.begin_chat_activity()?);
    assert!(app.activate_skill(selected.clone(), &activity).is_err());
    selected.revision = preview.details.revision;
    let active = app.activate_skill(selected.clone(), &activity)?;
    app.remove_skill(&selected.id, &selected.revision)?;
    assert!(activity.is_cancelled());
    assert!(app.validate_active_skill(&active).is_err());
    Ok(())
}

#[test]
fn review_is_bound_to_copied_bytes_and_removal_survives_restart() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    let data = base.path().join("app-data");
    fs::create_dir(&source)?;
    let manifest = source.join("SKILL.md");
    fs::write(
        &manifest,
        "---\nname: meeting-notes\ndescription: >\n  Organize notes\n---\nUse the original instructions.\n",
    )?;
    fs::create_dir(source.join("agents"))?;
    fs::write(
        source.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )?;
    let app = AppCore::initialize(&data)?;
    let preview = app.stage_skill_folder(&source)?;
    assert!(preview.details.author_explicit_only);
    assert!(app.list_skills()?.is_empty());
    fs::write(
        &manifest,
        "---\nname: meeting-notes\ndescription: New description\n---\nNew instructions.\n",
    )?;
    app.confirm_skill_install(&preview.review_id, false)?;
    assert!(
        app.confirm_skill_install(&preview.review_id, false)
            .is_err()
    );
    let original = app.list_skills()?.pop().ok_or("missing installation")?;
    assert!(
        app.inspect_skill(&original.id, &original.details.revision)?
            .instructions
            .contains("original")
    );
    app.set_skill_availability(&original.id, &original.details.revision, false, true)?;

    let replacement = app.stage_skill_folder(&source)?;
    assert!(replacement.replaces.is_some());
    assert!(
        app.confirm_skill_install(&replacement.review_id, false)
            .is_err()
    );
    app.confirm_skill_install(&replacement.review_id, true)?;
    let installed = app.list_skills()?.pop().ok_or("missing replacement")?;
    assert_eq!(installed.id, original.id);
    assert!(!installed.enabled && installed.explicit_only);
    assert_ne!(installed.details.revision, original.details.revision);
    assert!(
        app.inspect_skill(&original.id, &original.details.revision)
            .is_err()
    );
    assert!(
        app.remove_skill(&installed.id, &original.details.revision)
            .is_err()
    );

    let unused = app.stage_skill_folder(&source)?;
    drop(app);
    let app = AppCore::initialize(&data)?;
    assert!(app.confirm_skill_install(&unused.review_id, true).is_err());
    assert_eq!(app.list_skills()?, vec![installed.clone()]);
    app.remove_skill(&installed.id, &installed.details.revision)?;
    assert!(
        app.inspect_skill(&installed.id, &installed.details.revision)
            .is_err()
    );
    assert!(manifest.is_file());
    drop(app);
    assert!(AppCore::initialize(&data)?.list_skills()?.is_empty());
    Ok(())
}

#[test]
fn rejects_links_protected_paths_and_bad_frontmatter() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    fs::create_dir(&source)?;
    let manifest = source.join("SKILL.md");
    let app = AppCore::initialize(base.path().join("app-data"))?;
    for frontmatter in [
        "name: meeting-notes\ndescription: One\ndescription: Two",
        "name: meeting-notes\ndescription: &alias One\nextra: *alias",
        "name: another-skill\ndescription: Organize notes",
    ] {
        fs::write(
            &manifest,
            format!("---\n{frontmatter}\n---\nInstructions\n"),
        )?;
        assert!(app.stage_skill_folder(&source).is_err());
    }
    fs::write(
        &manifest,
        "---\nname: meeting-notes\ndescription: Notes\n---\nInstructions\n",
    )?;
    let secret = source.join(".env");
    fs::write(&secret, "private")?;
    assert!(app.stage_skill_folder(&source).is_err());
    fs::remove_file(&secret)?;
    let other = base.path().join("another-file");
    fs::write(&other, "outside input")?;
    let link = source.join("bad-link");
    std::os::unix::fs::symlink(&other, &link)?;
    assert!(app.stage_skill_folder(&source).is_err());
    fs::remove_file(&link)?;
    fs::hard_link(&other, &link)?;
    assert!(app.stage_skill_folder(&source).is_err());
    fs::remove_file(&link)?;
    let preview = app.stage_skill_folder(&source)?;
    app.discard_skill_review(&preview.review_id)?;
    assert!(
        app.confirm_skill_install(&preview.review_id, false)
            .is_err()
    );
    assert!(app.list_skills()?.is_empty());
    Ok(())
}

#[test]
fn competing_previews_cannot_replace_an_unreviewed_install() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    let data = base.path().join("app-data");
    fs::create_dir(&source)?;
    let manifest = source.join("SKILL.md");
    fs::write(
        &manifest,
        "---\nname: meeting-notes\ndescription: Notes\n---\nFirst instructions\n",
    )?;
    let first = AppCore::initialize(&data)?;
    let second = AppCore::initialize(&data)?;
    let first_review = first.stage_skill_folder(&source)?;
    fs::write(
        &manifest,
        "---\nname: meeting-notes\ndescription: Notes\n---\nSecond instructions\n",
    )?;
    let second_review = second.stage_skill_folder(&source)?;
    assert!(second_review.replaces.is_none());
    first.confirm_skill_install(&first_review.review_id, false)?;
    assert!(
        second
            .confirm_skill_install(&second_review.review_id, false)
            .is_err()
    );
    let installed = second.list_skills()?.pop().ok_or("missing installation")?;
    assert_eq!(installed.details.revision, first_review.details.revision);
    assert_eq!(
        second
            .inspect_skill(&installed.id, &installed.details.revision)?
            .instructions,
        "First instructions\n"
    );
    Ok(())
}

#[test]
fn corrupted_snapshot_is_rejected() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let source = base.path().join("meeting-notes");
    fs::create_dir(&source)?;
    fs::write(
        source.join("SKILL.md"),
        "---\nname: meeting-notes\ndescription: Notes\n---\nInstructions\n",
    )?;
    let app = AppCore::initialize(base.path().join("app-data"))?;
    let preview = app.stage_skill_folder(&source)?;
    app.confirm_skill_install(&preview.review_id, false)?;
    let installed = app.list_skills()?.pop().ok_or("missing installation")?;
    assert!(app.skill_store()?.publish_skill(
        &installed.id,
        &installed.details,
        b"corrupt",
        Some((&installed.id, &installed.details.revision))
    )?);
    assert!(
        app.inspect_skill(&installed.id, &installed.details.revision)
            .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "requires access to the public GitHub API and raw file host"]
fn live_public_github_import() -> Result<(), TestFailure> {
    let base = tempfile::tempdir()?;
    let app = AppCore::initialize(base.path())?;
    let SkillGitHubImport::Selection(found) =
        app.stage_skill_github("https://github.com/anthropics/skills")?
    else {
        return Err("expected multiple skills".into());
    };
    let tree = app.stage_skill_github_candidate(&found.discovery_id, "skills/brand-guidelines")?;
    assert_eq!(tree.details.name, "brand-guidelines");
    let SkillGitHubImport::Preview(direct) = app.stage_skill_github(&format!(
        "https://github.com/anthropics/skills/blob/{}/skills/brand-guidelines/SKILL.md",
        found.commit
    ))?
    else {
        return Err("expected direct preview".into());
    };
    assert_eq!(tree.details, direct.details);
    assert_eq!(tree.instructions, direct.instructions);
    app.confirm_skill_install(&direct.review_id, false)?;
    let installed = app.list_skills()?.pop().ok_or("missing installation")?;
    assert_eq!(
        app.inspect_skill(&installed.id, &installed.details.revision)?
            .instructions,
        tree.instructions
    );
    Ok(())
}
