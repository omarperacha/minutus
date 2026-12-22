//! Bounded, counterbalanced fixture conversations through real agent execution.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use app_core::AppCore;
use ipc_types::{ChatRequest, ConversationId, ModelSelection, RequestId, ValidateIpc};
use serde_json::{Value, json};
use tauri::{Listener, Manager};

use super::{
    EvalResult, images,
    recording::Recording,
    tool_scope::{FixtureScope, RestrictedTools},
    watchdog,
};
use crate::app_state::{CHAT_GENERATION_EVENT, ChatGenerationControl};
use crate::chat_runtime::generation::ChatGenerationSettings;

pub(super) struct Suite {
    cases: Vec<Value>,
    fixture_directory: PathBuf,
    repeats: usize,
    timeout_seconds: u64,
    warmup: bool,
    pub(super) empty_wallet_contract: bool,
}

impl Suite {
    pub(super) fn read(path: &Path) -> EvalResult<Self> {
        let value: Value = serde_json::from_slice(&fs::read(path)?)?;
        if value["schema_version"] != 1
            || (value["synthetic_only"] != true && value["fixture_only"] != true)
        {
            return Err("expected version 1 explicitly scoped evaluation suite".into());
        }
        let repeats = value["repeats"].as_u64().ok_or("repeats missing")?;
        let timeout_seconds = value["timeout_seconds"].as_u64().ok_or("timeout missing")?;
        let warmup = match value.get("warmup") {
            None => true,
            Some(value) => value.as_bool().ok_or("warmup must be boolean")?,
        };
        let empty_wallet_contract = match value.get("empty_wallet_contract") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("empty_wallet_contract must be boolean")?,
        };
        let cases = value["cases"].as_array().ok_or("cases missing")?.clone();
        if !(1..=40).contains(&repeats)
            || !(1..=3_600).contains(&timeout_seconds)
            || cases.is_empty()
            || cases.len() > 16
        {
            return Err("evaluation bounds exceeded".into());
        }
        if empty_wallet_contract
            && (value["synthetic_only"] != true
                || value["fixture_only"] == true
                || cases
                    .iter()
                    .any(|case| case.get("workspace_fixture").is_some()))
        {
            return Err("empty-wallet contract evaluation requires a synthetic suite without a workspace fixture".into());
        }
        for case in &cases {
            case_settings(case)?;
            images::validate(case)?;
            super::history::validate(case)?;
            validate_fixture_behaviors(case, value["fixture_only"] == true)?;
            if value["fixture_only"] == true && case["workspace_fixture"].as_str().is_none() {
                return Err("local fixture cases require an isolated workspace fixture".into());
            }
            if case["id"].as_str().is_none() || case["prompt"].as_str().is_none() {
                return Err("case needs id and prompt".into());
            }
            for field in [
                "workspace_fixture",
                "image",
                "followup",
                "read_only_followup",
            ] {
                if case.get(field).is_some_and(|value| !value.is_string()) {
                    return Err(format!("{field} must be text").into());
                }
            }
            if case.get("read_only_followup").is_some() && case.get("workspace_fixture").is_none() {
                return Err("a read-only follow-up requires an isolated workspace fixture".into());
            }
            if let Some(mode) = case.get("workspace_read_only")
                && (!mode.is_boolean() || case["workspace_fixture"].as_str().is_none())
            {
                return Err(
                    "workspace_read_only requires a boolean and an isolated workspace fixture"
                        .into(),
                );
            }
            if case.get("followups").is_some_and(|value| {
                value.as_array().is_none_or(|items| {
                    items.len() > 8 || items.iter().any(|item| !item.is_string())
                })
            }) {
                return Err("followups must contain at most eight text prompts".into());
            }
        }
        Ok(Self {
            cases,
            fixture_directory: path.parent().ok_or("suite has no parent")?.to_owned(),
            repeats: usize::try_from(repeats)?,
            timeout_seconds,
            warmup,
            empty_wallet_contract,
        })
    }
}

pub(super) fn timestamp() -> EvalResult<String> {
    Ok(time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?)
}

pub(super) fn run(
    app: &tauri::AppHandle,
    core: &Arc<AppCore>,
    control: &Arc<ChatGenerationControl>,
    executable: &Path,
    directory: &Path,
    suite: &Suite,
    selection: Option<&ModelSelection>,
) -> EvalResult<()> {
    if suite.cases.iter().any(uses_release_summary_fixture) {
        install_release_summary_fixture(core, &suite.fixture_directory)?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("measurements.jsonl"))?;
    // Latency studies retain block zero by default. Correctness-only probes can
    // explicitly omit warmup; this never changes production inference settings.
    for block in usize::from(!suite.warmup)..=suite.repeats {
        for offset in 0..suite.cases.len() {
            let case = &suite.cases[(offset + block) % suite.cases.len()];
            let settings = case_settings(case)?;
            let conversation = conversation_for_case(
                core,
                case,
                &suite.fixture_directory,
                &directory.join(format!("workspace-{block}-{offset}")),
            )?;
            if let Some(model) = selection {
                core.set_conversation_model(&conversation.id, model)?;
            }
            app.state::<RestrictedTools>()
                .begin_fixture(&conversation.id, fixture_scope(case)?)?;
            super::history::seed(core, &conversation.id, &suite.fixture_directory, case)?;
            let asset_ids = images::initial(core, &suite.fixture_directory, case)?;
            for (index, (phase, prompt)) in case_prompts(case)?.into_iter().enumerate() {
                if index == 1
                    && let Some(path) = case["replacement_image"].as_str()
                {
                    let mut updated = core
                        .conversation(&conversation.id)?
                        .ok_or("fixture chat is missing")?;
                    images::replace(
                        core,
                        &suite.fixture_directory,
                        &mut updated,
                        &asset_ids,
                        path,
                    )?;
                }
                if phase == "read_only_continuation" {
                    super::workspace::downgrade_to_read_only(core, &conversation.project_id)?;
                }
                let turn_assets = match phase {
                    "initial" => asset_ids.clone(),
                    "continuation" => images::followup(core, &suite.fixture_directory, case)?,
                    _ => Vec::new(),
                };
                let started_at = timestamp()?;
                ChatRequest {
                    project_id: conversation.project_id.clone(),
                    conversation_id: Some(conversation.id.clone()),
                    text: prompt.to_owned(),
                    asset_ids: turn_assets.clone(),
                    model_selection: None,
                    skill_selection: None,
                    context_tokens: settings.context_tokens,
                    extended_output: settings.extended_output,
                    effort: settings.effort,
                }
                .validate()
                .map_err(|error| format!("invalid fixture: {error:?}"))?;
                let conversation = core.append_user_message(
                    &conversation.id,
                    prompt.to_owned(),
                    turn_assets,
                    &timestamp()?,
                )?;
                let row = trial(
                    app,
                    core,
                    control,
                    executable,
                    conversation,
                    suite.timeout_seconds,
                    (
                        settings,
                        uses_release_summary_fixture(case),
                        phase == "initial" && case["stop_after_write_receipt"] == true,
                    ),
                )?;
                let completed = row["terminal"]["type"] == "final"
                    || row["stop_reason"] == "persisted_fixture_write";
                let row = json!({"schema_version": 1, "case": case["id"], "block": block,
                    "warmup": block == 0, "phase": phase, "started_at": started_at,
                    "context_tokens": settings.context_tokens, "extended_output": settings.extended_output,
                    "measurement": row});
                writeln!(output, "{row}")?;
                output.flush()?;
                eprintln!(
                    "Local model evaluation: block {block}, {} / {phase}",
                    case["id"]
                );
                if !completed {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn case_settings(case: &Value) -> EvalResult<ChatGenerationSettings> {
    let context_tokens = case
        .get("context_tokens")
        .map(|value| -> EvalResult<u32> {
            let tokens = value.as_u64().ok_or("context_tokens must be an integer")?;
            Ok(u32::try_from(tokens)?)
        })
        .transpose()?;
    let extended_output = case
        .get("extended_output")
        .map(|value| value.as_bool().ok_or("extended_output must be boolean"))
        .transpose()?
        .unwrap_or_default();
    let effort = case
        .get("effort")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?;
    Ok(ChatGenerationSettings {
        context_tokens,
        extended_output,
        effort,
    })
}

fn uses_release_summary_fixture(case: &Value) -> bool {
    case["fixture_skill"] == "release-summary"
}

fn install_release_summary_fixture(core: &AppCore, directory: &Path) -> EvalResult<()> {
    let directory = directory.canonicalize()?;
    let root = directory.join("release-summary").canonicalize()?;
    if root.parent() != Some(directory.as_path()) {
        return Err("the release-summary fixture must live inside the evaluation directory".into());
    }
    let preview = core
        .stage_skill_folder(&root)
        .map_err(|error| error.message)?;
    if preview.details.name != "release-summary"
        || preview.details.has_scripts
        || preview.replaces.is_some()
    {
        return Err("expected a new, instructions-only release-summary fixture".into());
    }
    core.confirm_skill_install(&preview.review_id, false)
        .map_err(|error| error.message)?;
    Ok(())
}

fn fixture_scope(case: &Value) -> EvalResult<Option<FixtureScope>> {
    let Some(scope) = case.get("fixture_scope") else {
        return Ok(None);
    };
    match scope.as_str() {
        Some("compute_report") => Ok(Some(FixtureScope::ComputeReport)),
        Some("fail_first_summary_read") if case["workspace_read_only"] == true => {
            Ok(Some(FixtureScope::FailFirstSummaryRead))
        }
        _ => Err("unrecognised specialised test scope".into()),
    }
}

fn validate_fixture_behaviors(case: &Value, fixture_only: bool) -> EvalResult<()> {
    let disposable = fixture_only && case["workspace_fixture"].as_str().is_some();
    if fixture_scope(case)?.is_some() && !disposable {
        return Err("the specialised test scope requires a disposable workspace".into());
    }
    if case.get("stop_after_write_receipt").is_some()
        && !(disposable
            && case["workspace_read_only"] != true
            && case["followup"].as_str().is_some()
            && case["stop_after_write_receipt"] == true)
    {
        return Err(
            "the write-receipt stop requires a writable workspace fixture and a follow-up".into(),
        );
    }
    if case.get("fixture_skill").is_some()
        && !(disposable
            && uses_release_summary_fixture(case)
            && case["workspace_read_only"] == true)
    {
        return Err(
            "the instructions-only fixture skill requires a read-only workspace fixture".into(),
        );
    }
    Ok(())
}

fn case_prompts(case: &Value) -> EvalResult<Vec<(&'static str, &str)>> {
    let mut prompts = vec![("initial", case["prompt"].as_str().ok_or("prompt missing")?)];
    if let Some(followup) = case["followup"].as_str() {
        prompts.push(("continuation", followup));
    }
    if let Some(followups) = case["followups"].as_array() {
        for followup in followups {
            prompts.push((
                "continuation",
                followup.as_str().ok_or("followup must be text")?,
            ));
        }
    }
    if let Some(followup) = case["read_only_followup"].as_str() {
        prompts.push(("read_only_continuation", followup));
    }
    Ok(prompts)
}

fn conversation_for_case(
    core: &AppCore,
    case: &Value,
    fixtures: &Path,
    destination: &Path,
) -> EvalResult<ipc_types::Conversation> {
    if let Some(relative) = case["workspace_fixture"].as_str() {
        let project = core.create_project("Isolated trajectory fixture", &timestamp()?)?;
        super::workspace::install(core, &project.id, fixtures, relative, destination)?;
        if case["workspace_read_only"] == true {
            super::workspace::downgrade_to_read_only(core, &project.id)?;
        }
        Ok(core.create_project_conversation(&project.id, &timestamp()?)?)
    } else {
        Ok(core.create_conversation(&timestamp()?)?)
    }
}

fn trial(
    app: &tauri::AppHandle,
    core: &Arc<AppCore>,
    control: &Arc<ChatGenerationControl>,
    executable: &Path,
    conversation: ipc_types::Conversation,
    timeout_seconds: u64,
    (settings, use_fixture_skill, stop_after_write_receipt): (ChatGenerationSettings, bool, bool),
) -> EvalResult<Value> {
    let request_id = RequestId(uuid::Uuid::now_v7().to_string());
    let conversation_id: ConversationId = conversation.id.clone();
    let cancellation = control
        .begin(request_id.clone(), core.begin_chat_activity()?)
        .map_err(|error| format!("evaluation admission failed: {error:?}"))?;
    let skill = if use_fixture_skill {
        let prompt = super::super::generation::latest_user_text(&conversation).unwrap_or_default();
        core.skill_requested_in_message(prompt)
            .and_then(|selection| {
                selection
                    .map(|selection| core.activate_skill(selection, &cancellation))
                    .transpose()
            })
    } else {
        Ok(None)
    };
    let active_skill = match skill {
        Ok(skill) => skill,
        Err(error) => {
            control.finish(&request_id);
            return Err(error.message.into());
        }
    };
    let recording = Arc::new(Mutex::new(Recording::new()));
    let listener_recording = Arc::clone(&recording);
    let listener = app.listen(CHAT_GENERATION_EVENT, move |event| {
        if let Ok(mut recording) = listener_recording.lock() {
            recording.observe(event.payload());
        }
    });
    let (finished, receiver) = mpsc::channel();
    let watchdog_core = Arc::clone(core);
    let watchdog_control = Arc::clone(control);
    let watchdog_id = request_id.clone();
    let watchdog_conversation = conversation_id.clone();
    let watchdog = std::thread::spawn(move || {
        watchdog::stop_reason(
            &receiver,
            Duration::from_secs(timeout_seconds),
            stop_after_write_receipt.then_some((&*watchdog_core, &watchdog_conversation)),
        )
        .filter(|_| watchdog::cancel(&watchdog_core, &watchdog_control, &watchdog_id))
    });
    super::super::generation::run_chat_generation(
        app.clone(),
        Arc::clone(core),
        Arc::clone(control),
        executable.to_owned(),
        request_id.clone(),
        conversation,
        cancellation,
        None,
        settings,
        active_skill,
    );
    let _ = finished.send(());
    let stop_reason = watchdog
        .join()
        .map_err(|_| "evaluation watchdog panicked")?;
    app.unlisten(listener);
    let mut result = recording
        .lock()
        .map_err(|_| "recording unavailable")?
        .finish();
    result["request_id"] = json!(request_id.0);
    result["conversation_id"] = json!(conversation_id.0);
    if let Some(stop_reason) = stop_reason {
        result["stop_reason"] = json!(stop_reason);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_behaviors_depend_on_scope_and_permissions_instead_of_case_names() -> EvalResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("suite.json");
        let mut suite = json!({"schema_version":1,"fixture_only":true,"repeats":1,
        "timeout_seconds":300,"cases":[
            {"id":"one","prompt":"OK","workspace_fixture":"data","fixture_scope":"compute_report"},
            {"id":"two","prompt":"OK","workspace_fixture":"data","fixture_scope":"fail_first_summary_read","workspace_read_only":true},
            {"id":"three","prompt":"OK","workspace_fixture":"data","stop_after_write_receipt":true,"followup":"Continue"},
            {"id":"four","prompt":"OK","workspace_fixture":"data","fixture_skill":"release-summary","workspace_read_only":true}
        ]});
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        let parsed = Suite::read(&path)?;
        assert!(matches!(
            fixture_scope(&parsed.cases[0])?,
            Some(FixtureScope::ComputeReport)
        ));
        assert!(uses_release_summary_fixture(&parsed.cases[3]));
        for (index, key, invalid) in [
            (0, "workspace_fixture", Value::Null),
            (1, "workspace_read_only", json!(false)),
            (2, "workspace_read_only", json!(true)),
            (2, "followup", Value::Null),
            (3, "fixture_skill", json!("arbitrary-skill")),
        ] {
            let previous = std::mem::replace(&mut suite["cases"][index][key], invalid);
            fs::write(&path, serde_json::to_vec(&suite)?)?;
            assert!(Suite::read(&path).is_err());
            suite["cases"][index][key] = previous;
        }
        suite["fixture_only"] = json!(false);
        suite["synthetic_only"] = json!(true);
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path).is_err());
        Ok(())
    }

    #[test]
    fn suite_requires_explicit_input_scope_and_bounded_execution() -> EvalResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("suite.json");
        let mut suite = json!({"schema_version":1,"synthetic_only":true,"repeats":20,
            "timeout_seconds":300,"cases":[{"id":"text","prompt":"OK"}]});
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path)?.warmup);
        suite["warmup"] = json!(false);
        suite["timeout_seconds"] = json!(1800);
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        let parsed = Suite::read(&path)?;
        assert!(!parsed.warmup);
        assert!(!parsed.empty_wallet_contract);
        assert_eq!(parsed.timeout_seconds, 1800);
        for (key, invalid) in [
            ("synthetic_only", json!(false)),
            ("repeats", json!(41)),
            ("timeout_seconds", json!(3601)),
            ("warmup", json!("false")),
        ] {
            let previous = suite[key].clone();
            suite[key] = invalid;
            fs::write(&path, serde_json::to_vec(&suite)?)?;
            assert!(Suite::read(&path).is_err());
            suite[key] = previous;
        }
        suite["synthetic_only"] = json!(false);
        suite["fixture_only"] = json!(true);
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path).is_err());
        suite["cases"][0]["workspace_fixture"] = json!("source");
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path).is_ok());
        suite["cases"][0]["followups"] = json!(["first reply", 42]);
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path).is_err());
        Ok(())
    }

    #[test]
    fn empty_wallet_contract_scope_requires_an_explicit_synthetic_suite() -> EvalResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("suite.json");
        let mut suite = json!({"schema_version":1,"synthetic_only":true,"repeats":1,
            "timeout_seconds":300,"empty_wallet_contract":true,
            "cases":[{"id":"contract","prompt":"OK"}]});
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path)?.empty_wallet_contract);

        for (field, invalid) in [
            ("empty_wallet_contract", json!("yes")),
            ("fixture_only", json!(true)),
            (
                "cases",
                json!([{"id":"contract","prompt":"OK","workspace_fixture":"source"}]),
            ),
        ] {
            let mut invalid_suite = suite.clone();
            invalid_suite[field] = invalid;
            fs::write(&path, serde_json::to_vec(&invalid_suite)?)?;
            assert!(Suite::read(&path).is_err());
        }
        suite["synthetic_only"] = json!(false);
        fs::write(&path, serde_json::to_vec(&suite)?)?;
        assert!(Suite::read(&path).is_err());
        Ok(())
    }
}
