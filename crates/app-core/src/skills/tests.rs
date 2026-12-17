use std::{fmt, fs};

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
