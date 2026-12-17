//! Native picker and frontend-only skill library commands.

use std::sync::Arc;

use app_core::AppCore;
use ipc_types::{InspectedSkill, InstalledSkill, IpcError, SkillGitHubImport, SkillPreview};
use tauri::{AppHandle, State, async_runtime::spawn_blocking};
use tauri_plugin_dialog::DialogExt;

async fn background<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    spawn_blocking(task)
        .await
        .map_err(|_| IpcError::internal())?
}

#[tauri::command]
pub(crate) async fn list_skills(
    core: State<'_, Arc<AppCore>>,
) -> Result<Vec<InstalledSkill>, IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.list_skills()).await
}

#[tauri::command]
pub(crate) async fn pick_skill_folder(
    app: AppHandle,
    core: State<'_, Arc<AppCore>>,
) -> Result<Option<SkillPreview>, IpcError> {
    let core = Arc::clone(core.inner());
    background(move || {
        let Some(folder) = app
            .dialog()
            .file()
            .set_title("Import Skill Folder")
            .blocking_pick_folder()
        else {
            return Ok(None);
        };
        let path = folder
            .into_path()
            .map_err(|_| IpcError::invalid_request("Choose a local skill folder"))?;
        // Hold a local read-only scope through staging. No bookmark or native
        // path is retained after the picker operation returns.
        #[cfg(target_os = "macos")]
        let _access = {
            let bookmark = crate::workspace_bookmark::create_read_only(&path).map_err(|()| {
                IpcError::permission_denied("Minutus could not open the selected skill folder")
            })?;
            crate::workspace_bookmark::access(&bookmark).map_err(|_| {
                IpcError::permission_denied("macOS denied access to the selected skill folder")
            })?
        };
        core.stage_skill_folder(&path).map(Some)
    })
    .await
}

#[tauri::command]
pub(crate) async fn stage_skill_github(
    core: State<'_, Arc<AppCore>>,
    url: String,
) -> Result<SkillGitHubImport, IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.stage_skill_github(&url)).await
}

#[tauri::command]
pub(crate) async fn stage_skill_github_candidate(
    core: State<'_, Arc<AppCore>>,
    discovery_id: String,
    folder: String,
) -> Result<SkillPreview, IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.stage_skill_github_candidate(&discovery_id, &folder)).await
}

#[tauri::command]
pub(crate) async fn discard_skill_review(
    core: State<'_, Arc<AppCore>>,
    id: String,
) -> Result<(), IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.discard_skill_review(&id)).await
}

#[tauri::command]
pub(crate) async fn confirm_skill_install(
    core: State<'_, Arc<AppCore>>,
    review_id: String,
    replace: bool,
) -> Result<(), IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.confirm_skill_install(&review_id, replace)).await
}

#[tauri::command]
pub(crate) async fn inspect_skill(
    core: State<'_, Arc<AppCore>>,
    id: String,
    revision: String,
) -> Result<InspectedSkill, IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.inspect_skill(&id, &revision)).await
}

#[tauri::command]
pub(crate) async fn set_skill_availability(
    core: State<'_, Arc<AppCore>>,
    id: String,
    revision: String,
    enabled: bool,
    explicit_only: bool,
) -> Result<(), IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.set_skill_availability(&id, &revision, enabled, explicit_only)).await
}

#[tauri::command]
pub(crate) async fn remove_skill(
    core: State<'_, Arc<AppCore>>,
    id: String,
    revision: String,
) -> Result<(), IpcError> {
    let core = Arc::clone(core.inner());
    background(move || core.remove_skill(&id, &revision)).await
}
