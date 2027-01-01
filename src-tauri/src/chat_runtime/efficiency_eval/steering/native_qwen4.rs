//! Signed Qwen4 steering qualification with ordinary durable intake and exact admission.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use app_core::{
    AppCore, AppCoreError, ChatActivityLease, Qwen4SteeringPhase, RichInputPresentationPolicy,
    SteeringOutcome, SteeringScope,
};
use ipc_types::{Conversation, Message, MessageId, MessagePart, MessageRole, ModelSelection};
use model_runtime::{GenerationEvent, PromptToolDefinition, qwen4::Qwen4WorkerError};

use super::{
    DATE, EvalResult, START, STEER, execution_profile, generate, is_cancelled, orchestration,
};

const DETAIL: &str = "Use only the newest request for the reply.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Case {
    Matrix,
    FollowUp,
    Registration,
    Count,
    Prefill,
    Reasoning,
    Output,
    PartialTool,
    Stop,
    NoReceipt,
}

struct IntakeTiming {
    sent: Instant,
    aborted: Instant,
}

struct Cut {
    core: Arc<AppCore>,
    task: SteeringScope,
    activity: Arc<ChatActivityLease>,
    aborted: Arc<AtomicBool>,
    case: Case,
    result: OnceLock<Result<IntakeTiming, String>>,
    now: String,
}

impl Cut {
    fn accept(&self) {
        self.result
            .get_or_init(|| self.commit().map_err(|error| error.to_string()));
    }

    fn commit(&self) -> EvalResult<IntakeTiming> {
        let sent = Instant::now();
        for (index, text) in [DETAIL, STEER].into_iter().enumerate() {
            let receipt = self.core.accept_steering_turn(
                &self.task,
                &format!("send-{index}"),
                text,
                &self.now,
            )?;
            if !matches!(receipt.outcome, SteeringOutcome::Accepted { revision, .. } if usize::try_from(revision)? == index + 1)
            {
                return Err("unexpected intake disposition".into());
            }
        }
        println!(
            "durable_ack_ms={} accepted_revisions=1,2",
            sent.elapsed().as_millis()
        );
        if self.case == Case::NoReceipt {
            self.core.withhold_qwen4_retirement_for_steering_probe();
        }
        self.aborted.store(true, Ordering::Release);
        if self.case == Case::Stop {
            self.activity.cancel();
            self.core
                .with_storage(|store| store.stop_registered_steering_task(&self.task.task_id))?;
        }
        Ok(IntakeTiming {
            sent,
            aborted: Instant::now(),
        })
    }
}

pub(super) fn run(core: &Arc<AppCore>, selection: &ModelSelection, case: Case) -> EvalResult<()> {
    let cases = if case == Case::Matrix {
        &[
            Case::Count,
            Case::Prefill,
            Case::Stop,
            Case::Reasoning,
            Case::Output,
            Case::NoReceipt,
        ][..]
    } else if case == Case::FollowUp {
        &[Case::Output, Case::PartialTool, Case::NoReceipt][..]
    } else {
        std::slice::from_ref(&case)
    };
    let mut failures = Vec::new();
    for case in cases {
        println!("native_case={case:?} started");
        match run_case(core, selection, *case) {
            Ok(()) => println!("native_case={case:?} passed"),
            Err(error) => {
                println!("native_case={case:?} failed: {error}");
                failures.push(format!("{case:?}: {error}"));
            }
        }
    }
    let shutdown = core.shutdown();
    if !failures.is_empty() {
        return Err(failures.join(", ").into());
    }
    if matches!(case, Case::NoReceipt | Case::Matrix | Case::FollowUp) && unconfirmed(&shutdown) {
        return Ok(());
    }
    Ok(shutdown?)
}

fn run_case(core: &Arc<AppCore>, selection: &ModelSelection, case: Case) -> EvalResult<()> {
    let now = super::super::trials::timestamp()?;
    let project = core.create_project("Signed Qwen4", &now)?;
    let first = fixture(core, selection, &project.id, &now, case)?;
    let fresh = fixture(core, selection, &project.id, &now, case)?;
    for text in [DETAIL, STEER] {
        core.append_user_message(&fresh.id, text.into(), Vec::new(), &now)?;
    }
    let cut = Arc::new(Cut {
        core: Arc::clone(core),
        task: core.begin_steering_task(project.id.clone(), first.id.clone())?,
        activity: Arc::new(core.begin_chat_activity()?),
        aborted: Arc::new(AtomicBool::new(false)),
        case,
        result: OnceLock::new(),
        now,
    });
    let interrupted = interrupt(&cut, &first);
    let timing = cut
        .result
        .get()
        .ok_or_else(|| format!("native phase was never reached: {interrupted:?}"))?
        .as_ref()
        .map_err(String::as_str)?;
    if case == Case::NoReceipt {
        let aborted = timing.aborted;
        return check_quarantine(core, cut, &fresh, &interrupted, aborted);
    }
    if !is_cancelled(&interrupted) {
        return Err(format!("expected clean cancellation, got {interrupted:?}").into());
    }
    println!(
        "abort_to_confirmed_retirement_ms={}",
        timing.aborted.elapsed().as_millis()
    );
    if core.with_storage(|store| store.steering_pass_is_current(&cut.task, 0, "native-original"))? {
        return Err("old callback still has a live pass binding".into());
    }
    println!("late_callback_fenced=true");
    let retry = core.prepare_qwen4_steering_probe(
        &cut.task,
        (0, "native-original"),
        DATE,
        orchestration(),
        (execution_profile(&first), Vec::new()),
        &cut.activity,
        &cut.aborted,
        Arc::new(|_| {}),
    );
    if !is_cancelled(&retry.map(|_| ())) {
        return Err("old pass retry crossed preparation".into());
    }
    println!("old_pass_retry_fenced=true");

    if case == Case::Stop {
        return check_stop(&cut, &first);
    }
    if core.with_storage(|store| {
        store.finish_steering_task(
            &cut.task,
            0,
            "native-original",
            &answer_message(&first, "stale"),
        )
    })? {
        return Err("a stale final response committed".into());
    }
    let (revised, tokens) = measure(
        core,
        &cut.task,
        &first,
        &cut.activity,
        2,
        "native-successor",
        timing.sent,
    )?;
    println!("successor_count=1 send_to_revised_visible_ms={revised}");
    drop(cut);

    let fresh = core.conversation(&fresh.id)?.ok_or("fresh chat missing")?;
    let scope = core.begin_steering_task(project.id, fresh.id.clone())?;
    let activity = Arc::new(core.begin_chat_activity()?);
    let (baseline, fresh_tokens) = measure(
        core,
        &scope,
        &fresh,
        &activity,
        0,
        "native-fresh",
        Instant::now(),
    )?;
    if tokens != fresh_tokens {
        return Err("fresh and revised exact prompt counts differ".into());
    }
    println!("fresh_to_visible_ms={baseline} matched_prompt_tokens={tokens}");
    Ok(())
}

fn fixture(
    core: &AppCore,
    selection: &ModelSelection,
    project: &ipc_types::ProjectId,
    now: &str,
    case: Case,
) -> EvalResult<Conversation> {
    let chat = core.create_project_conversation(project, now)?;
    core.set_conversation_model(&chat.id, selection)?;
    let prompt = match case {
        Case::Output => "Reply with exactly the single word RED.".to_owned(),
        Case::PartialTool => "Use web.search once now. Search for the exact phrase sample red paint. Wait for the search result before answering.".to_owned(),
        _ => format!(
            "{START}\nTest data follows. Continue answering the request above.\n{}",
            "Red blue green yellow orange violet white black. ".repeat(160)
        ),
    };
    Ok(core.append_user_message(&chat.id, prompt, Vec::new(), now)?)
}

fn interrupt(cut: &Arc<Cut>, conversation: &Conversation) -> Result<(), AppCoreError> {
    if cut.case == Case::Registration {
        cut.accept();
    }
    let observed = Arc::clone(cut);
    let prepared = cut.core.prepare_qwen4_steering_probe(
        &cut.task,
        (0, "native-original"),
        DATE,
        orchestration(),
        (
            execution_profile(conversation),
            if cut.case == Case::PartialTool {
                vec![PromptToolDefinition {
                    name: "web.search".into(),
                    description: "Search for an exact phrase.".into(),
                    parameters: serde_json::json!({
                        "type": "object", "properties": {"query": {"type": "string"}},
                        "required": ["query"], "additionalProperties": false
                    }),
                }]
            } else {
                Vec::new()
            },
        ),
        &cut.activity,
        &cut.aborted,
        Arc::new(move |phase| {
            if matches!(
                (observed.case, phase),
                (Case::Count, Qwen4SteeringPhase::CountReturned)
                    | (Case::PartialTool, Qwen4SteeringPhase::PartialToolCall)
                    | (
                        Case::Prefill | Case::Stop | Case::NoReceipt,
                        Qwen4SteeringPhase::PrefillProgress { .. }
                    )
            ) {
                if let Qwen4SteeringPhase::PrefillProgress { positions, total } = phase {
                    println!("native_prefill_progress={positions}/{total}");
                }
                observed.accept();
            }
        }),
    )?;
    generate(&cut.core, "native-original", prepared, |event| {
        if matches!(
            (cut.case, event),
            (Case::Reasoning, GenerationEvent::ReasoningDelta { .. })
                | (
                    Case::Output,
                    GenerationEvent::ContentPreviewDelta { .. }
                        | GenerationEvent::FinalContentDelta { .. }
                )
        ) {
            cut.accept();
        }
    })
}

fn check_stop(cut: &Cut, conversation: &Conversation) -> EvalResult<()> {
    let successor = cut.core.prepare_qwen4_steering_probe(
        &cut.task,
        (2, "native-stopped-successor"),
        DATE,
        orchestration(),
        (execution_profile(conversation), Vec::new()),
        &cut.activity,
        &Arc::new(AtomicBool::new(false)),
        Arc::new(|_| {}),
    );
    if !is_cancelled(&successor.map(|_| ()))
        || cut
            .core
            .with_storage(|store| store.steering_turns(&cut.task))?
            .len()
            != 2
    {
        return Err("Stop failed to fence successor or retain inputs".into());
    }
    println!("stopped_during_unwind=true successor_count=0 accepted_input_retained=true");
    Ok(())
}

fn check_quarantine(
    core: &AppCore,
    cut: Arc<Cut>,
    fresh: &Conversation,
    result: &Result<(), AppCoreError>,
    began: Instant,
) -> EvalResult<()> {
    if !unconfirmed(result) {
        return Err(format!("retirement probe did not quarantine the slot: {result:?}").into());
    }
    println!(
        "abort_to_retirement_failure_ms={}",
        began.elapsed().as_millis()
    );
    let task = cut.task.clone();
    if core
        .with_storage(|store| store.steering_turns(&task))?
        .len()
        != 2
    {
        return Err("accepted input missing after retirement failure".into());
    }
    core.with_storage(|store| store.stop_registered_steering_task(&task.task_id))?;
    drop(cut);
    let activity = Arc::new(core.begin_chat_activity()?);
    let second = core.prepare_chat_prompt_for_activity(
        "native-quarantine-second",
        fresh,
        DATE,
        Vec::new(),
        256,
        orchestration(),
        execution_profile(fresh),
        &RichInputPresentationPolicy::default(),
        &activity,
        Some(32_768),
        None,
    );
    if !unconfirmed(&second.map(|_| ())) {
        return Err("a second chat crossed the quarantined slot".into());
    }
    println!("quarantine_blocks_second_chat=true successor_count=0 accepted_input_retained=true");
    Ok(())
}

fn unconfirmed(result: &Result<(), AppCoreError>) -> bool {
    matches!(
        result,
        Err(AppCoreError::Qwen4Worker(
            Qwen4WorkerError::UnconfirmedRetirement
        ))
    )
}

fn measure(
    core: &AppCore,
    scope: &SteeringScope,
    conversation: &Conversation,
    activity: &Arc<ChatActivityLease>,
    revision: u32,
    pass: &str,
    began: Instant,
) -> EvalResult<(u128, u64)> {
    let prepared = core.prepare_qwen4_steering_probe(
        scope,
        (revision, pass),
        DATE,
        orchestration(),
        (execution_profile(conversation), Vec::new()),
        activity,
        &Arc::new(AtomicBool::new(false)),
        Arc::new(|_| {}),
    )?;
    let tokens = prepared.admitted_prompt_tokens;
    let mut visible = None;
    let mut answer = String::new();
    let mut completed = false;
    generate(core, pass, prepared, |event| match event {
        GenerationEvent::ContentPreviewDelta { .. } => {
            visible.get_or_insert_with(|| began.elapsed().as_millis());
        }
        GenerationEvent::FinalContentDelta { text } => {
            visible.get_or_insert_with(|| began.elapsed().as_millis());
            answer.push_str(&text);
        }
        GenerationEvent::Completed { .. } => completed = true,
        _ => {}
    })?;
    if !completed || answer.trim() != "AZURE" {
        return Err("native revised prompt did not return the expected result".into());
    }
    if !core.with_storage(|store| {
        store.finish_steering_task(
            scope,
            revision,
            pass,
            &answer_message(conversation, &answer),
        )
    })? {
        return Err("current native final was fenced".into());
    }
    Ok((visible.ok_or("no visible answer")?, tokens))
}

fn answer_message(conversation: &Conversation, answer: &str) -> Message {
    Message {
        id: MessageId(uuid::Uuid::now_v7().to_string()),
        conversation_id: conversation.id.clone(),
        role: MessageRole::Assistant,
        parts: vec![MessagePart::Text {
            text: answer.to_owned(),
        }],
        created_at: conversation.updated_at.clone(),
    }
}
