//! Populate the frozen long-history fixture through ordinary conversation storage.
use std::{fs, path::Path};

use app_core::AppCore;
use ipc_types::{ConversationId, MAX_CHAT_TEXT_BYTES};
use serde::Deserialize;
use serde_json::Value;

use super::{EvalResult, trials::timestamp};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    user: String,
    assistant: String,
}

pub(super) fn validate(case: &Value) -> EvalResult<()> {
    if let Some(history) = case.get("seed_history")
        && (case["workspace_fixture"].as_str().is_none() || history.as_str().is_none())
    {
        return Err("seed history requires a fixture workspace and a file name".into());
    }
    Ok(())
}

pub(super) fn seed(
    core: &AppCore,
    chat: &ConversationId,
    directory: &Path,
    case: &Value,
) -> EvalResult<()> {
    let Some(relative) = case["seed_history"].as_str() else {
        return Ok(());
    };
    let path = directory.join(relative).canonicalize()?;
    if !path.starts_with(directory) || !path.is_file() || path.metadata()?.len() > 256 * 1024 {
        return Err("seed history must be a bounded regular file in the fixture directory".into());
    }
    let exchanges: Vec<Exchange> = serde_json::from_slice(&fs::read(path)?)?;
    if exchanges.len() > 24
        || exchanges.iter().any(|pair| {
            pair.user.len() > MAX_CHAT_TEXT_BYTES || pair.assistant.len() > MAX_CHAT_TEXT_BYTES
        })
    {
        return Err("seed history is too large".into());
    }
    for Exchange { user, assistant } in exchanges {
        core.append_user_message(chat, user, Vec::new(), &timestamp()?)?;
        core.append_assistant_message(chat, None, Vec::new(), assistant, &timestamp()?)?;
    }
    Ok(())
}
