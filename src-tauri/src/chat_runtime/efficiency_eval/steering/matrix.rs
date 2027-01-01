//! Signed managed-GGUF feasibility checks with a separate synthetic driver.

use std::{
    fs::{self, File},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use app_core::{AppCore, AppCoreError, ChatActivityLease, OllamaProbeAdmissionPhase};
use ipc_types::{Conversation, MessagePart};
use model_runtime::{GenerationEvent, OllamaSidecarError, qwen4::Qwen4WorkerError};

use super::{
    DATE, EvalResult, START, STEER, acknowledge, execution_profile, is_cancelled, measure,
    orchestration, prepare,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Case {
    Prefill,
    Stop,
    NoReceipt,
    Admission,
}

pub(super) fn run(core: &AppCore, directory: &Path, case: Case) -> EvalResult<()> {
    let result = run_case(core, directory, case);
    let shutdown = core.shutdown();
    result?;
    if case == Case::NoReceipt
        && matches!(
            shutdown,
            Err(AppCoreError::Qwen4Worker(
                Qwen4WorkerError::UnconfirmedRetirement
            ))
        )
    {
        // The timeout was reported before shutdown. The shared quarantine
        // remains latched through cleanup of the supervised processes.
        println!("shutdown_quarantine_retained=true");
        return Ok(());
    }
    Ok(shutdown?)
}

fn run_case(core: &AppCore, directory: &Path, case: Case) -> EvalResult<()> {
    let timestamp = super::super::trials::timestamp()?;
    let project = core.create_project("Signed steering matrix", &timestamp)?;
    if case == Case::Admission {
        let conversation = core.create_project_conversation(&project.id, &timestamp)?;
        let conversation =
            core.append_user_message(&conversation.id, START.into(), Vec::new(), &timestamp)?;
        return check_admission(core, &conversation);
    }
    // The fresh comparison (or competing chat in the quarantine case) is
    // created before the original pass can change admission state.
    let first = core.create_project_conversation(&project.id, &timestamp)?;
    let second = core.create_project_conversation(&project.id, &timestamp)?;
    let original = format!(
        "{START}\nFixture data follows. Continue to answer the task above.\n{}",
        "Red blue green yellow orange violet indigo white black cyan. ".repeat(220)
    );
    let first = core.append_user_message(&first.id, original.clone(), Vec::new(), &timestamp)?;
    core.append_user_message(&second.id, original, Vec::new(), &timestamp)?;
    let second = core.append_user_message(&second.id, STEER.into(), Vec::new(), &timestamp)?;
    let lease = Arc::new(core.begin_chat_activity()?);
    let (sent, revised) = interrupt_prefill(core, directory, &first, &lease, &timestamp)?;
    let began = Instant::now();
    if case == Case::Stop {
        // Interpose Stop after the stream unwinds and before the retiring
        // provider can grant the replacement admission.
        lease.cancel();
        println!("stop_during_unwind=true");
    }
    let retirement = core.retire_ollama_for_steering_probe(case == Case::NoReceipt);
    if case == Case::NoReceipt {
        drop(lease);
        return check_quarantine(core, &revised, &second, &retirement, began);
    }
    retirement?;
    println!(
        "guardian_confirmed_retirement_ms={}",
        began.elapsed().as_millis()
    );
    if lease.is_cancelled() {
        check_retained(core, &revised)?;
        println!("stopped_while_unwinding=true successor_count=0 accepted_input_retained=true");
        return Ok(());
    }
    if core.begin_chat_activity().is_ok() {
        return Err("original task lease lost exclusivity".into());
    }
    let first_visible = measure(core, &revised, &lease, "successor", sent)?;
    println!("successor_count=1");
    drop(lease);
    core.retire_ollama_for_steering_probe(false)?;
    if first.messages.len() != 1 || revised.messages.len() != second.messages.len() {
        return Err("fresh baseline history does not match".into());
    }
    let lease = Arc::new(core.begin_chat_activity()?);
    let baseline = measure(core, &second, &lease, "fresh", Instant::now())?;
    println!("send_to_revised_visible_ms={first_visible} fresh_to_visible_ms={baseline}");
    Ok(())
}

fn check_admission(core: &AppCore, conversation: &Conversation) -> EvalResult<()> {
    use OllamaProbeAdmissionPhase::{CountReturned, RenderResponse};
    let lease = Arc::new(core.begin_chat_activity()?);
    core.check_ollama_registration_for_steering_probe()?;
    println!("registration_contention_cancelled=true");
    for phase in [RenderResponse, CountReturned] {
        let cancelled = AtomicBool::new(false);
        let checkpoint_reached = std::cell::Cell::new(false);
        let cancel_at_checkpoint = |position| {
            if phase == position {
                checkpoint_reached.set(true);
                cancelled.store(true, Ordering::Release);
            }
        };
        let result = core.prepare_ollama_admission_for_steering_probe(
            "matrix-exact-admission",
            conversation,
            DATE,
            orchestration(),
            execution_profile(conversation),
            &lease,
            &cancelled,
            &cancel_at_checkpoint,
        );
        if !checkpoint_reached.get() || !is_cancelled(&result.map(|_| ())) {
            return Err(format!("{phase:?} was not observed and cancelled").into());
        }
        println!("exact_admission_checkpoint={phase:?} cancelled=true");
    }
    if lease.is_cancelled() || core.begin_chat_activity().is_ok() {
        return Err("exact admission cancellation changed the task lease".into());
    }
    Ok(())
}
fn interrupt_prefill(
    core: &AppCore,
    directory: &Path,
    conversation: &Conversation,
    lease: &Arc<ChatActivityLease>,
    timestamp: &str,
) -> EvalResult<(Instant, Conversation)> {
    let pass = "matrix-original";
    let prepared = prepare(core, conversation, lease, pass)?;
    println!(
        "original_admitted_prompt_tokens={}",
        prepared.admitted_prompt_tokens
    );
    fs::write(directory.join("prefill-armed"), b"matrix-original")?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let finished = AtomicBool::new(false);
    let output = AtomicBool::new(false);
    let mut dropped = 0_u32;
    thread::scope(|threads| {
        let observer = threads.spawn(|| -> EvalResult<(Instant, Instant, Conversation)> {
            wait_for_driver(directory, &finished)?;
            let sent = Instant::now();
            let revised =
                core.append_user_message(&conversation.id, STEER.into(), Vec::new(), timestamp)?;
            acknowledge(&mut File::create_new(directory.join("probe-ack.txt"))?)?;
            println!(
                "accept_and_sync_while_held_ms={}",
                sent.elapsed().as_millis()
            );
            let stop_started = Instant::now();
            cancelled.store(true, Ordering::Release);
            fs::write(directory.join("cancel-issued"), b"matrix-original")?;
            Ok((sent, stop_started, revised))
        });
        let result = core.generate_ollama_for_steering_probe(
            pass,
            prepared,
            lease,
            Arc::clone(&cancelled),
            |event| {
                observe_original(&cancelled, &output, &mut dropped, &event);
            },
        );
        finished.store(true, Ordering::Release);
        let (sent, stop_started, revised) =
            observer.join().map_err(|_| "prefill observer panicked")??;
        if !is_cancelled(&result) || output.load(Ordering::Acquire) {
            return Err(format!("prefill interruption missed its window: {result:?}").into());
        }
        let before = dropped;
        observe_original(
            &cancelled,
            &output,
            &mut dropped,
            &GenerationEvent::FinalContentDelta {
                text: "STALE".into(),
            },
        );
        if dropped != before + 1 || output.load(Ordering::Acquire) {
            return Err("late callback crossed the old pass fence".into());
        }
        println!(
            "prefill_cancelled_before_output=true injected_late_callback_dropped=true original_unwind_ms={}",
            stop_started.elapsed().as_millis()
        );
        Ok((sent, revised))
    })
}

fn wait_for_driver(directory: &Path, finished: &AtomicBool) -> EvalResult<()> {
    let deadline = Instant::now() + Duration::from_secs(95);
    while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
        if directory.join("provider-held").is_file() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(2));
    }
    Err("no signed provider prefill hold was observed".into())
}

fn observe_original(
    cancelled: &AtomicBool,
    output: &AtomicBool,
    dropped: &mut u32,
    event: &GenerationEvent,
) {
    if matches!(
        event,
        GenerationEvent::OutputStarted
            | GenerationEvent::ContentPreviewDelta { .. }
            | GenerationEvent::FinalContentDelta { .. }
    ) {
        if cancelled.load(Ordering::Acquire) {
            *dropped += 1;
        } else {
            output.store(true, Ordering::Release);
        }
    }
}

fn check_retained(core: &AppCore, revised: &Conversation) -> EvalResult<()> {
    let saved = core
        .conversation(&revised.id)?
        .ok_or("accepted chat is missing")?;
    if !saved.messages.last().is_some_and(|message| {
        message
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::Text { text } if text == STEER))
    }) {
        return Err("accepted input was lost".into());
    }
    Ok(())
}

fn check_quarantine(
    core: &AppCore,
    revised: &Conversation,
    second: &Conversation,
    retirement: &Result<(), AppCoreError>,
    began: Instant,
) -> EvalResult<()> {
    if !matches!(
        retirement,
        Err(AppCoreError::OllamaSidecar(
            OllamaSidecarError::UnconfirmedRetirement
        ))
    ) {
        return Err(format!("withheld receipt returned {retirement:?}").into());
    }
    println!(
        "visible_failure=unconfirmed_retirement retirement_deadline_ms={}",
        began.elapsed().as_millis()
    );
    check_retained(core, revised)?;
    let competing_lease = Arc::new(core.begin_chat_activity()?);
    let competing = prepare(core, second, &competing_lease, "competing");
    if !matches!(
        competing,
        Err(
            AppCoreError::Qwen4Worker(Qwen4WorkerError::UnconfirmedRetirement)
                | AppCoreError::OllamaSidecar(OllamaSidecarError::UnconfirmedRetirement)
        )
    ) {
        return Err("a second chat crossed the quarantined provider admission".into());
    }
    println!("accepted_input_retained=true successor_count=0 competing_chat_blocked=true");
    Ok(())
}
