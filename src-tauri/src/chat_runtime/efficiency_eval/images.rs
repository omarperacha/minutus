//! Managed attachment admission for disposable evaluation conversations.
use std::{fs, path::Path};

use app_core::AppCore;
use ipc_types::{AssetId, Conversation, MAX_CHAT_ASSETS, MessagePart};
use serde_json::Value;

use super::{EvalResult, trials::timestamp};

pub(super) fn validate(case: &Value) -> EvalResult<()> {
    if let Some(paths) = case.get("images")
        && (case.get("image").is_some()
            || paths.as_array().is_none_or(|items| {
                items.is_empty()
                    || items.len() > MAX_CHAT_ASSETS
                    || items.iter().any(|item| !item.is_string())
            }))
    {
        return Err("images requires one to four file names, independently of image".into());
    }
    if let Some(replacement) = case.get("replacement_image")
        && (!replacement.is_string()
            || case["image"].as_str().is_none()
            || case["followup"].as_str().is_none())
    {
        return Err("replacement_image requires one initial image and a follow-up".into());
    }
    if let Some(followup) = case.get("followup_image")
        && (!followup.is_string()
            || case["followup"].as_str().is_none()
            || case.get("replacement_image").is_some())
    {
        return Err("followup_image requires a follow-up without a historical replacement".into());
    }
    Ok(())
}

pub(super) fn initial(core: &AppCore, fixtures: &Path, case: &Value) -> EvalResult<Vec<AssetId>> {
    if let Some(path) = case["image"].as_str() {
        return Ok(vec![import(core, fixtures, path)?]);
    }
    case["images"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|path| import(core, fixtures, path.as_str().ok_or("invalid image path")?))
        .collect()
}

pub(super) fn followup(core: &AppCore, fixtures: &Path, case: &Value) -> EvalResult<Vec<AssetId>> {
    match case["followup_image"].as_str() {
        Some(path) => Ok(vec![import(core, fixtures, path)?]),
        None => Ok(Vec::new()),
    }
}

pub(super) fn replace(
    core: &AppCore,
    fixtures: &Path,
    conversation: &mut Conversation,
    original: &[AssetId],
    path: &str,
) -> EvalResult<()> {
    let [original] = original else {
        return Err("expected a single original attachment".into());
    };
    let attachment = conversation
        .messages
        .iter_mut()
        .flat_map(|message| &mut message.parts)
        .find(|part| matches!(part, MessagePart::Asset { asset_id } if asset_id == original))
        .ok_or("original attachment is missing")?;
    *attachment = MessagePart::Asset {
        asset_id: import(core, fixtures, path)?,
    };
    core.update_conversation(conversation)?;
    Ok(())
}

fn import(core: &AppCore, fixtures: &Path, file: &str) -> EvalResult<AssetId> {
    let path = fixtures.join(file).canonicalize()?;
    if !path.starts_with(fixtures) || !path.is_file() {
        return Err("evaluation images must be regular files within the fixture directory".into());
    }
    Ok(core.import_image(&fs::read(path)?, &timestamp()?)?.id)
}
