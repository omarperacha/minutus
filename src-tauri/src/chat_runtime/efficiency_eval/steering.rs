//! Windowless, debug-only pass interruption probe. This does not dispatch tools.

use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use agent_core::{
    ExecutionComplexity, ExecutionProfileDecision, ExecutionProfileSignals, ExecutionRisk,
    ExecutionWorkKind,
};
use app_core::{
    AppCore, AppCoreError, ChatActivityLease, PreparedChatGeneration, RichInputPresentationPolicy,
    ToolOperationBudget, ToolOrchestrationContext, ToolOrchestrationPhase,
};
use ipc_types::Conversation;
use model_runtime::{GenerationEvent, InferenceError};

use super::{EvalResult, packaged_model, provider};

mod matrix;
mod native_qwen4;

const DATE: &str = "2026-12-31";
const START: &str = "List a numbered sequence of 200 short colour names. Begin with red.";
const STEER: &str = "Change the request. Reply with only the word AZURE.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Registration,
    Count,
    BeforeOutput,
    Output,
    Matrix(matrix::Case),
    Native(native_qwen4::Case),
}

fn parse_phase(trigger: Option<&str>) -> EvalResult<Trigger> {
    let phase = match trigger {
        Some("registration") => Trigger::Registration,
        Some("count") => Trigger::Count,
        Some("before-output") => Trigger::BeforeOutput,
        Some("output") => Trigger::Output,
        Some("prefill") => Trigger::Matrix(matrix::Case::Prefill),
        Some("prefill-stop") => Trigger::Matrix(matrix::Case::Stop),
        Some("prefill-no-receipt") => Trigger::Matrix(matrix::Case::NoReceipt),
        Some("admission") => Trigger::Matrix(matrix::Case::Admission),
        Some("native-matrix") => Trigger::Native(native_qwen4::Case::Matrix),
        Some("native-registration") => Trigger::Native(native_qwen4::Case::Registration),
        Some("native-count") => Trigger::Native(native_qwen4::Case::Count),
        Some("native-prefill") => Trigger::Native(native_qwen4::Case::Prefill),
        Some("native-reasoning") => Trigger::Native(native_qwen4::Case::Reasoning),
        Some("native-partial-tool") => Trigger::Native(native_qwen4::Case::PartialTool),
        Some("native-follow-up") => Trigger::Native(native_qwen4::Case::FollowUp),
        Some("native-output") => Trigger::Native(native_qwen4::Case::Output),
        Some("native-stop") => Trigger::Native(native_qwen4::Case::Stop),
        Some("native-no-receipt") => Trigger::Native(native_qwen4::Case::NoReceipt),
        _ => return Err("unknown probe phase".into()),
    };
    Ok(phase)
}

pub(super) fn run() -> EvalResult<()> {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [profile, trigger, directory, files @ ..] = args.as_slice() else {
        return Err(
            "pass a packaged evaluator flag, phase, new run directory and model files".into(),
        );
    };
    let trigger = parse_phase(trigger.to_str())?;
    if std::env::var_os("ZETA_DEV_OLLAMA_ADDRESS").is_some() {
        return Err("the steering probe requires the bundled provider".into());
    }
    let packaged = packaged_model(Some(profile.as_os_str()), files.len())?;
    let directory = PathBuf::from(directory);
    fs::create_dir(&directory)?;
    let directory = directory.canonicalize()?;
    let application = std::env::current_exe()?;
    let tokenizer = application
        .parent()
        .ok_or("missing bundle executable directory")?
        .join("zeta-tokenizer");
    let (core, selection) =
        provider::initialize(&directory, &application, &tokenizer, files, packaged)?;
    if let Trigger::Native(case) = trigger {
        let selection = selection
            .filter(|selection| selection.model_id == "qwen/qwen4-35b-a3b")
            .ok_or("the signed native matrix requires Qwen4")?;
        return native_qwen4::run(&Arc::new(core), &selection, case);
    }
    if let Trigger::Matrix(case) = trigger {
        if packaged.is_some() {
            return Err("the signed matrix requires managed Ollama GGUF".into());
        }
        return matrix::run(&core, &directory, case);
    }
    let result: EvalResult<()> = (|| {
        let timestamp = super::trials::timestamp()?;
        let project = core.create_project("Provider interruption fixture", &timestamp)?;
        let conversation = core.create_project_conversation(&project.id, &timestamp)?;
        if let Some(selection) = selection.as_ref() {
            core.set_conversation_model(&conversation.id, selection)?;
        }
        let base =
            core.append_user_message(&conversation.id, START.into(), Vec::new(), &timestamp)?;
        let lease = Arc::new(core.begin_chat_activity()?);
        let mut journal = File::create_new(directory.join("probe-ack.txt"))?;
        let accepted_at = if packaged.is_none() && trigger == Trigger::Registration {
            interrupt_ollama_registration(&core, &base, &lease, &mut journal)?
        } else {
            interrupt(&core, &base, &lease, trigger, &mut journal)?
        };
        if packaged.is_none() {
            let began = Instant::now();
            core.retire_ollama_for_steering_probe(false)?;
            println!(
                "Ollama guardian confirmed retirement in {} ms",
                began.elapsed().as_millis()
            );
        }
        if lease.is_cancelled() || core.begin_chat_activity().is_ok() {
            return Err("original task lease lost exclusivity".into());
        }
        let revised =
            core.append_user_message(&conversation.id, STEER.into(), Vec::new(), &timestamp)?;
        let first = measure(&core, &revised, &lease, "successor", accepted_at);
        drop(lease);

        if packaged.is_none() {
            core.retire_ollama_for_steering_probe(false)?;
        }
        let fresh = core.create_project_conversation(&project.id, &timestamp)?;
        if let Some(selection) = selection.as_ref() {
            core.set_conversation_model(&fresh.id, selection)?;
        }
        core.append_user_message(&fresh.id, START.into(), Vec::new(), &timestamp)?;
        let fresh = core.append_user_message(&fresh.id, STEER.into(), Vec::new(), &timestamp)?;
        let baseline_lease = Arc::new(core.begin_chat_activity()?);
        let baseline = measure(&core, &fresh, &baseline_lease, "fresh", Instant::now());
        let first = first?;
        let baseline = baseline?;
        println!("send_to_revised_visible_ms={first} fresh_to_visible_ms={baseline}");
        Ok(())
    })();
    let shutdown = core.shutdown();
    result?;
    Ok(shutdown?)
}

fn interrupt_ollama_registration(
    core: &AppCore,
    conversation: &Conversation,
    lease: &Arc<ChatActivityLease>,
    journal: &mut File,
) -> EvalResult<Instant> {
    let pass = "steering-probe-original";
    let pass_cancelled = Arc::new(AtomicBool::new(false));
    let prepared = prepare(core, conversation, lease, pass)?;
    let accepted_at = acknowledge(journal)?;
    pass_cancelled.store(true, Ordering::Release);
    // Check both ways the old pass could be retried after its cancellation.
    let preparation = core.prepare_chat_prompt_with_continuation(
        pass,
        conversation,
        DATE,
        Vec::new(),
        256,
        orchestration(),
        execution_profile(conversation),
        &RichInputPresentationPolicy::default(),
        Some(&pass_cancelled),
        Some(32_768),
        None,
    );
    let mut provider_event = false;
    let registration =
        core.generate_ollama_for_steering_probe(pass, prepared, lease, pass_cancelled, |_| {
            provider_event = true;
        });
    let preparation_cancelled = is_cancelled(&preparation.map(|_| ()));
    let registration_cancelled = is_cancelled(&registration);
    let still_registered = core.stop_generation(pass)?;
    println!(
        "preparation_cancelled={preparation_cancelled} registration_cancelled={registration_cancelled} provider_event={provider_event} still_registered={still_registered}"
    );
    if !preparation_cancelled || !registration_cancelled || provider_event || still_registered {
        return Err("superseded Ollama pass crossed its admission boundary".into());
    }
    Ok(accepted_at)
}

fn prepare(
    core: &AppCore,
    conversation: &Conversation,
    lease: &Arc<ChatActivityLease>,
    pass: &str,
) -> Result<PreparedChatGeneration, app_core::AppCoreError> {
    core.prepare_chat_prompt_for_activity(
        pass,
        conversation,
        DATE,
        Vec::new(),
        256,
        orchestration(),
        execution_profile(conversation),
        &RichInputPresentationPolicy::default(),
        lease,
        Some(32_768),
        None,
    )
}

fn orchestration() -> ToolOrchestrationContext {
    ToolOrchestrationContext::new(
        ToolOperationBudget::new(0, 0, 0, 0, 0, 0),
        false,
        ToolOrchestrationPhase::EvidenceCollection,
    )
}

fn execution_profile(conversation: &Conversation) -> ExecutionProfileDecision {
    ExecutionProfileDecision::select(ExecutionProfileSignals {
        work: ExecutionWorkKind::FinalResponse,
        risk: ExecutionRisk::Routine,
        complexity: ExecutionComplexity {
            message_count: conversation.messages.len(),
            image_count: 0,
            rich_input_reinspection: false,
            unfinished_calls: 0,
            deviations: 0,
        },
    })
}

fn generate(
    core: &AppCore,
    pass: &str,
    prepared: PreparedChatGeneration,
    emit: impl FnMut(GenerationEvent),
) -> Result<(), app_core::AppCoreError> {
    core.start_generation_with_assets(
        pass,
        prepared.prompt,
        prepared.context_tokens,
        prepared.output_tokens,
        &prepared.binding,
        &prepared.asset_ids,
        emit,
    )
}

fn acknowledge(journal: &mut File) -> std::io::Result<Instant> {
    let sent = Instant::now();
    writeln!(journal, "accepted synthetic steering message")?;
    journal.sync_all()?;
    println!("synthetic_durable_ack_ms={}", sent.elapsed().as_millis());
    Ok(sent)
}

fn interrupt(
    core: &AppCore,
    conversation: &Conversation,
    lease: &Arc<ChatActivityLease>,
    trigger: Trigger,
    journal: &mut File,
) -> EvalResult<Instant> {
    let pass = "steering-probe-original";
    if trigger == Trigger::Registration {
        let _ = acknowledge(journal)?;
        let registered = core.stop_generation(pass)?;
        let prepared_after_stop = prepare(core, conversation, lease, pass).is_ok();
        println!(
            "pre_registration_stop_matched={registered} subsequent_preparation_succeeded={prepared_after_stop}"
        );
        return Err(
            "the existing runtime has no pass-scoped pre-registration cancellation latch".into(),
        );
    }
    if trigger == Trigger::Output {
        let prepared = prepare(core, conversation, lease, pass)?;
        let mut stopped = None;
        let mut cancelled = false;
        let result = generate(core, pass, prepared, |event| match event {
            GenerationEvent::OutputStarted if stopped.is_none() => {
                stopped = Some((|| -> EvalResult<Instant> {
                    let sent = acknowledge(journal)?;
                    if !core.stop_generation(pass)? {
                        return Err("no provider registered at first output".into());
                    }
                    Ok(sent)
                })());
            }
            GenerationEvent::Cancelled => cancelled = true,
            _ => {}
        });
        println!("original_result={result:?} cancellation_terminal={cancelled}");
        let sent = stopped.ok_or("provider produced no first output")??;
        if !cancelled || !is_cancelled(&result) {
            return Err("provider did not confirm a clean cancellation".into());
        }
        println!("original_unwind_ms={}", sent.elapsed().as_millis());
        return Ok(sent);
    }

    let prepared = if trigger == Trigger::BeforeOutput {
        Some(prepare(core, conversation, lease, pass)?)
    } else {
        None
    };
    let finished = AtomicBool::new(false);
    let output_started = AtomicBool::new(false);
    thread::scope(|threads| {
        let observer = threads.spawn(|| -> EvalResult<Option<(Instant, Instant)>> {
            let sent = acknowledge(journal)?;
            let deadline = Instant::now() + Duration::from_secs(15);
            while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
                let stop_started = Instant::now();
                if core.stop_generation(pass)? {
                    let before_output = !output_started.load(Ordering::Acquire);
                    println!(
                        "cancel_matched_active_call=true before_output_observed={before_output}"
                    );
                    if !before_output {
                        return Err("cancellation missed the pre-output window".into());
                    }
                    return Ok(Some((sent, stop_started)));
                }
                thread::sleep(Duration::from_millis(2));
            }
            Ok(None)
        });
        let interrupted = match prepared {
            Some(prepared) => generate(core, pass, prepared, |event| {
                if matches!(event, GenerationEvent::OutputStarted) {
                    output_started.store(true, Ordering::Release);
                }
            }),
            None => prepare(core, conversation, lease, pass).map(|_| ()),
        };
        finished.store(true, Ordering::Release);
        let sent = observer
            .join()
            .map_err(|_| "probe cancellation observer panicked")??;
        println!("original_result={interrupted:?}");
        if !is_cancelled(&interrupted) {
            return Err("existing cancellation did not unwind this phase".into());
        }
        let (sent, stop_started) = sent.ok_or("no phase-matched cancellation was observed")?;
        println!("original_unwind_ms={}", stop_started.elapsed().as_millis());
        Ok(sent)
    })
}

fn is_cancelled(result: &Result<(), AppCoreError>) -> bool {
    matches!(
        result,
        Err(AppCoreError::Inference(InferenceError::Cancelled)
            | AppCoreError::Ollama(model_runtime::OllamaError::Cancelled)
            | AppCoreError::Qwen4Worker(model_runtime::qwen4::Qwen4WorkerError::Cancelled))
    )
}

fn measure(
    core: &AppCore,
    conversation: &Conversation,
    lease: &Arc<ChatActivityLease>,
    pass: &str,
    sent: Instant,
) -> EvalResult<u128> {
    let prepared = prepare(core, conversation, lease, pass)?;
    println!(
        "{pass}_admitted_prompt_tokens={}",
        prepared.admitted_prompt_tokens
    );
    let mut first_visible = None;
    let mut answer = String::new();
    let mut completed = false;
    generate(core, pass, prepared, |event| match event {
        GenerationEvent::ContentPreviewDelta { .. } => {
            first_visible.get_or_insert_with(|| sent.elapsed().as_millis());
        }
        GenerationEvent::FinalContentDelta { text } => {
            first_visible.get_or_insert_with(|| sent.elapsed().as_millis());
            answer.push_str(&text);
        }
        GenerationEvent::Completed { .. } => completed = true,
        _ => {}
    })?;
    if !completed || answer.trim() != "AZURE" {
        return Err(
            format!("{pass} did not complete with the revised fixture answer: {answer:?}").into(),
        );
    }
    let first_visible = first_visible.ok_or("no visible answer event")?;
    println!("{pass}_to_first_visible_ms={first_visible}");
    Ok(first_visible)
}
