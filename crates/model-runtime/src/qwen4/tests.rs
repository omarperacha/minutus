use std::{
    error::Error,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

use super::{
    PinnedQwen4Worker, QWEN4_CONTEXT_TOKENS, Qwen4Admission, Qwen4Chat, Qwen4Effort, Qwen4Finish,
    Qwen4WorkerError, Qwen4WorkerEvent, Qwen4WorkerMode, RegisteredModelFile, open_registered_file,
    protocol::{self, Generation, Header},
};
use crate::{
    DownloadCancellation, PromptContent, PromptMessage, PromptRenderRequest, ReasoningStrength,
};

fn event(kind: u8, id: u32, length: u32) -> Result<Header, Qwen4WorkerError> {
    let mut bytes = [0; 9];
    bytes[0] = kind;
    bytes[1..5].copy_from_slice(&id.to_le_bytes());
    bytes[5..].copy_from_slice(&length.to_le_bytes());
    Header::parse(bytes)
}

#[test]
fn native_terminal_is_explicit_and_generation_scoped() -> Result<(), Qwen4WorkerError> {
    let mut run = Generation::new(
        1,
        2,
        Qwen4Admission {
            tokens: 5,
            positions: 5,
        },
        false,
    );
    let token = [0x24, 0, 0, 0, 0xc3];
    assert_eq!(
        run.accept(event(4, 1, 5)?, &token, |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(
        run.accept(event(2, 2, 0)?, &[], |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(run.accept(event(2, 1, 0)?, &[], |_| {})?, None);
    assert_eq!(
        run.accept(event(3, 1, 0)?, &[], |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(
        run.accept(event(9, 1, 4)?, &2_u32.to_le_bytes(), |_| {})?,
        None
    );
    for invalid in [1_u32, 2, 6] {
        assert_eq!(
            run.accept(event(9, 1, 4)?, &invalid.to_le_bytes(), |_| {}),
            Err(Qwen4WorkerError::InvalidResponse)
        );
    }
    assert_eq!(
        run.accept(event(9, 1, 4)?, &5_u32.to_le_bytes(), |_| {})?,
        None
    );
    assert_eq!(run.accept(event(3, 1, 0)?, &[], |_| {})?, None);
    run.accept(event(4, 1, 5)?, &token, |event| {
        assert_eq!(
            event,
            Qwen4WorkerEvent::Token {
                id: 36,
                piece: &[0xc3]
            }
        );
    })?;
    assert_eq!(
        run.accept(event(5, 1, 5)?, &[0, 2, 0, 0, 0], |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(
        run.accept(event(5, 1, 5)?, &[0, 1, 0, 0, 0], |_| {})?,
        Some(Qwen4Finish::EndOfGeneration)
    );
    assert_eq!(
        run.accept(event(5, 1, 5)?, &[0, 1, 0, 0, 0], |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    Ok(())
}

#[test]
fn native_admission_and_frame_boundaries_fail_before_allocation() {
    assert!(protocol::request(1, &vec![1; 32767], 1, QWEN4_CONTEXT_TOKENS).is_ok());
    assert_eq!(
        protocol::request(1, &vec![1; 32768], 1, QWEN4_CONTEXT_TOKENS),
        Err(Qwen4WorkerError::InvalidAdmission)
    );
    assert_eq!(
        protocol::request(1, &[1], 8193, QWEN4_CONTEXT_TOKENS),
        Err(Qwen4WorkerError::InvalidAdmission)
    );
    assert!(event(4, 1, 32772).is_ok());
    assert_eq!(event(4, 1, 32773), Err(Qwen4WorkerError::InvalidResponse));
    assert_eq!(event(5, 0, 5), Err(Qwen4WorkerError::InvalidResponse));
    assert_eq!(
        Qwen4Admission::received(&[255, 127, 0, 0, 255, 127, 0, 0], 1, QWEN4_CONTEXT_TOKENS),
        Ok(Qwen4Admission {
            tokens: 32767,
            positions: 32767
        })
    );
    assert_eq!(
        Qwen4Admission::received(&[255, 127, 0, 0, 0, 128, 0, 0], 1, QWEN4_CONTEXT_TOKENS),
        Err(Qwen4WorkerError::InvalidResponse)
    );
}

#[test]
fn selected_capacity_bounds_prompt_positions_and_output_together() {
    let output = 4096;
    for context in [
        16_384_u32, 32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576,
    ] {
        let available = context - output;
        let mut receipt = [0; 8];
        receipt[..4].copy_from_slice(&available.to_le_bytes());
        receipt[4..].copy_from_slice(&available.to_le_bytes());
        assert!(Qwen4Admission::received(&receipt, output, context).is_ok());
        receipt[4..].copy_from_slice(&(available + 1).to_le_bytes());
        assert_eq!(
            Qwen4Admission::received(&receipt, output, context),
            Err(Qwen4WorkerError::InvalidResponse)
        );
    }
}

#[test]
fn extended_output_requires_a_compatible_context_and_reserves_its_full_budget() {
    use protocol::validate_context_admission as admit;

    assert!(admit(1, 4_096, 16_384).is_ok());
    assert_eq!(
        admit(1, 4_097, 16_384),
        Err(Qwen4WorkerError::InvalidAdmission)
    );
    for context in [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576] {
        let maximum_prompt = context as usize - 8_192;
        assert!(admit(maximum_prompt, 8_192, context).is_ok());
        assert_eq!(
            admit(maximum_prompt + 1, 8_192, context),
            Err(Qwen4WorkerError::InvalidAdmission)
        );
        assert_eq!(
            admit(1, 8_193, context),
            Err(Qwen4WorkerError::InvalidAdmission)
        );
    }
}

#[test]
fn default_output_is_8k_at_32k_and_above() -> Result<(), Box<dyn Error>> {
    assert_eq!(protocol::default_output_tokens(16_384), 4_096);
    for context in [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576] {
        assert_eq!(protocol::default_output_tokens(context), 8_192);
    }
    let catalogue = crate::bundled_catalogue()?;
    let model = catalogue
        .models()
        .iter()
        .find(|model| model.key().id() == "qwen/qwen4-35b-a3b")
        .ok_or("missing Qwen4 catalogue entry")?;
    assert_eq!(
        model.defaults().output_tokens(),
        protocol::default_output_tokens(model.defaults().context_tokens())
    );
    Ok(())
}

#[test]
fn extended_output_stream_requires_its_exact_terminal_count() -> Result<(), Qwen4WorkerError> {
    let mut generation = Generation::new(
        1,
        8_192,
        Qwen4Admission {
            tokens: 1,
            positions: 1,
        },
        false,
    );
    generation.accept(event(2, 1, 0)?, &[], |_| {})?;
    generation.accept(event(9, 1, 4)?, &1_u32.to_le_bytes(), |_| {})?;
    generation.accept(event(3, 1, 0)?, &[], |_| {})?;
    for _ in 0..8_192 {
        generation.accept(event(4, 1, 5)?, &[0, 0, 0, 0, b'x'], |_| {})?;
    }
    assert_eq!(
        generation.accept(event(5, 1, 5)?, &[1, 0xff, 0x1f, 0, 0], |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(
        generation.accept(event(5, 1, 5)?, &[1, 0, 0x20, 0, 0], |_| {})?,
        Some(Qwen4Finish::OutputLimit)
    );
    Ok(())
}

#[test]
fn cached_prefix_is_reported_once_and_limited_by_exact_admission() -> Result<(), Qwen4WorkerError> {
    let prompt = Qwen4Admission {
        tokens: 10,
        positions: 5,
    };
    let mut run = Generation::new(1, 2, prompt, true);
    run.accept(event(2, 1, 0)?, &[], |_| {})?;
    let prefix = event(10, 1, 8)?;
    let report =
        |positions: u32, tokens: u32| [positions.to_le_bytes(), tokens.to_le_bytes()].concat();
    for payload in [report(5, 9), report(4, 10), report(0, 1)] {
        assert_eq!(
            run.accept(prefix, &payload, |_| {}),
            Err(Qwen4WorkerError::InvalidResponse)
        );
    }
    let mut observed = false;
    run.accept(prefix, &report(4, 9), |event| {
        observed = event == Qwen4WorkerEvent::PrefixReused(9);
    })?;
    assert!(observed);
    assert_eq!(
        run.accept(prefix, &report(4, 9), |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    assert_eq!(
        run.accept(event(9, 1, 4)?, &4_u32.to_le_bytes(), |_| {}),
        Err(Qwen4WorkerError::InvalidResponse)
    );
    run.accept(event(9, 1, 4)?, &5_u32.to_le_bytes(), |_| {})?;
    run.accept(event(3, 1, 0)?, &[], |_| {})?;
    Ok(())
}

#[test]
fn worker_must_confirm_the_selected_capacity() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::worker(
        "#!/bin/sh\n\
        [ \"$1\" = --context ] && [ \"$2\" = 65536 ] || exit 1\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n",
    )?;
    assert!(matches!(
        fixture.pinned.start(
            &fixture.files()?,
            &DownloadCancellation::new(),
            Qwen4WorkerMode::Inference(65_536),
        ),
        Err(Qwen4WorkerError::InvalidResponse)
    ));
    Ok(())
}

fn chat_request(content: Vec<PromptContent>) -> PromptRenderRequest {
    PromptRenderRequest {
        messages: vec![PromptMessage::User { content }],
        tools: Vec::new(),
        historical_tool_names: Vec::new(),
        current_date: "2026-12-08".into(),
        reasoning_strength: ReasoningStrength::Low,
        add_generation_prompt: true,
    }
}

#[test]
fn exact_prompt_rejects_unmatched_images_and_oversized_serialisation() {
    let request = chat_request(vec![PromptContent::Image]);
    assert!(matches!(
        Qwen4Chat::new(&request, Qwen4Effort::Low, &[]),
        Err(Qwen4WorkerError::InvalidAdmission)
    ));
    let request = chat_request(vec![PromptContent::Text("a".repeat(16 * 1024 * 1024))]);
    assert!(matches!(
        Qwen4Chat::new(&request, Qwen4Effort::Low, &[]),
        Err(Qwen4WorkerError::InvalidAdmission)
    ));
}

#[test]
fn structured_prefill_waits_for_the_current_admission_receipt() -> Result<(), Box<dyn Error>> {
    let request = chat_request(vec![PromptContent::Text("A literal <think>.".into())]);
    let chat = Qwen4Chat::new(&request, Qwen4Effort::Low, &[])?;
    let fixture = Fixture::worker(&format!(
        "#!/bin/sh\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n\
        /bin/dd bs=1 count={} of=/dev/null 2>/dev/null\n\
        printf '\\006\\001\\000\\000\\000\\010\\000\\000\\000\\042\\000\\000\\000\\041\\000\\000\\000'\n\
        ack=$(/bin/dd bs=1 count=5 2>/dev/null | /usr/bin/od -An -tx1 | /usr/bin/tr -d '[:space:]')\n\
        [ \"$ack\" = '0301000000' ] || exit 1\n\
        printf '\\002\\001\\000\\000\\000\\000\\000\\000\\000'\n\
        printf '\\011\\001\\000\\000\\000\\004\\000\\000\\000\\041\\000\\000\\000'\n\
        printf '\\003\\001\\000\\000\\000\\000\\000\\000\\000'\n\
        printf '\\005\\001\\000\\000\\000\\005\\000\\000\\000\\000\\000\\000\\000\\000'\n",
        17 + chat.json.len()
    ))?;
    let cancel = DownloadCancellation::new();
    for accept in [false, true] {
        let mut worker = fixture.pinned.start(
            &fixture.files()?,
            &cancel,
            Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
        )?;
        let mut admitted = None;
        let mut prefill = false;
        let finish = worker.generate_chat(
            &chat,
            8,
            &cancel,
            |receipt| {
                admitted = Some(receipt);
                accept
            },
            |event| prefill |= event == Qwen4WorkerEvent::PrefillStarted,
        );
        assert_eq!(
            admitted,
            Some(Qwen4Admission {
                tokens: 34,
                positions: 33
            })
        );
        assert_eq!(prefill, accept);
        assert_eq!(
            finish,
            if accept {
                Ok(Qwen4Finish::EndOfGeneration)
            } else {
                Err(Qwen4WorkerError::InvalidAdmission)
            }
        );
        worker.retire()?;
    }
    Ok(())
}

#[test]
fn cached_count_requests_keep_the_pipe_open_and_advance_its_request_id()
-> Result<(), Box<dyn Error>> {
    let request = chat_request(vec![PromptContent::Text("Read this once.".into())]);
    let chat = Qwen4Chat::new(&request, Qwen4Effort::Off, &[])?;
    let fixture = Fixture::worker(&format!(
        "#!/bin/sh\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n\
        operation() {{ /bin/dd bs=1 count=5 2>/dev/null | /usr/bin/od -An -tx1 | /usr/bin/tr -d '[:space:]'; }}\n\
        discard() {{ /bin/dd bs=1 count={} of=/dev/null 2>/dev/null; }}\n\
        [ \"$(operation)\" = '0501000000' ] || exit 1\n\
        discard\n\
        printf '\\006\\001\\000\\000\\000\\010\\000\\000\\000\\042\\000\\000\\000\\041\\000\\000\\000'\n\
        [ \"$(operation)\" = '0502000000' ] || exit 1\n\
        discard\n\
        printf '\\007\\002\\000\\000\\000\\000\\000\\000\\000'\n\
        [ \"$(operation)\" = '0203000000' ] || exit 1\n\
        discard\n\
        printf '\\006\\003\\000\\000\\000\\010\\000\\000\\000\\042\\000\\000\\000\\041\\000\\000\\000'\n\
        [ \"$(operation)\" = '0303000000' ] || exit 1\n\
        printf '\\002\\003\\000\\000\\000\\000\\000\\000\\000'\n\
        printf '\\012\\003\\000\\000\\000\\010\\000\\000\\000\\040\\000\\000\\000\\041\\000\\000\\000'\n\
        printf '\\011\\003\\000\\000\\000\\004\\000\\000\\000\\041\\000\\000\\000'\n\
        printf '\\003\\003\\000\\000\\000\\000\\000\\000\\000'\n\
        printf '\\005\\003\\000\\000\\000\\005\\000\\000\\000\\000\\000\\000\\000\\000'\n",
        12 + chat.json.len()
    ))?;
    let cancel = DownloadCancellation::new();
    let mut worker = fixture.pinned.start(
        &fixture.files()?,
        &cancel,
        Qwen4WorkerMode::CachedInference(QWEN4_CONTEXT_TOKENS),
    )?;
    let admitted = worker.count_chat(&chat, 8, &cancel)?;
    assert_eq!(
        admitted,
        Qwen4Admission {
            tokens: 34,
            positions: 33
        }
    );
    assert_eq!(
        worker.count_chat(&chat, 8, &cancel),
        Err(Qwen4WorkerError::InvalidAdmission)
    );
    assert!(worker.is_running());
    let mut reused = None;
    let finish = worker.generate_chat(
        &chat,
        8,
        &cancel,
        |receipt| receipt == admitted,
        |event| {
            if let Qwen4WorkerEvent::PrefixReused(tokens) = event {
                reused = Some(tokens);
            }
        },
    )?;
    assert_eq!(reused, Some(33));
    assert_eq!(finish, Qwen4Finish::EndOfGeneration);
    worker.retire()?;
    Ok(())
}

struct Fixture {
    directory: tempfile::TempDir,
    executable: std::path::PathBuf,
    pinned: PinnedQwen4Worker,
}

impl Fixture {
    fn worker(body: &str) -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().canonicalize()?.join("fixture-worker");
        fs::write(&executable, body)?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let pinned = PinnedQwen4Worker::for_test(
            executable.clone(),
            format!("{:x}", Sha256::digest(body.as_bytes())),
        );
        Ok(Self {
            directory,
            executable,
            pinned,
        })
    }

    fn files(&self) -> Result<[RegisteredModelFile; 4], Box<dyn Error>> {
        let path = self.directory.path().canonicalize()?.join("fixture");
        if !path.exists() {
            fs::write(&path, b"GGUF fixture")?;
        }
        let metadata = path.metadata()?;
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_string();
        let identity = format!(
            "{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        );
        let open = || open_registered_file(&path, metadata.len(), &modified, &identity);
        Ok([open()?, open()?, open()?, open()?])
    }
}

#[test]
fn a_changed_executable_cannot_spawn() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::worker("#!/bin/sh\nexit 0\n")?;
    fs::write(&fixture.executable, "#!/bin/sh\nexit 1\n")?;
    let result = fixture.pinned.start(
        &fixture.files()?,
        &DownloadCancellation::new(),
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
    );
    assert!(matches!(result, Err(Qwen4WorkerError::Unavailable)));
    fs::remove_file(&fixture.executable)?;
    let result = fixture.pinned.start(
        &fixture.files()?,
        &DownloadCancellation::new(),
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
    );
    assert!(matches!(result, Err(Qwen4WorkerError::Unavailable)));
    Ok(())
}

#[test]
fn tokenizer_counts_one_literal_request_and_checks_its_response_id() -> Result<(), Box<dyn Error>> {
    let cancel = DownloadCancellation::new();
    for (response_id, expected) in [
        ("001", Ok(2)),
        ("002", Err(Qwen4WorkerError::InvalidResponse)),
    ] {
        let fixture = Fixture::worker(&format!(
            "#!/bin/sh\n\
            [ \"$1\" = --count-output ] || exit 1\n\
            /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
            printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\000\\000\\000'\n\
            /bin/dd bs=9 count=1 of=/dev/null 2>/dev/null\n\
            [ \"$(/bin/dd bs=3 count=1 2>/dev/null)\" = 'abc' ] || exit 1\n\
            printf '\\010\\{response_id}\\000\\000\\000\\004\\000\\000\\000\\002\\000\\000\\000'\n"
        ))?;
        let mut worker =
            fixture
                .pinned
                .start(&fixture.files()?, &cancel, Qwen4WorkerMode::OutputTokenizer)?;
        assert_eq!(
            worker.count_output(&"x".repeat(8193), &cancel),
            Err(Qwen4WorkerError::InvalidAdmission)
        );
        assert_eq!(worker.count_output("abc", &cancel), expected);
        if expected.is_ok() {
            assert_eq!(
                worker.count_output("abc", &cancel),
                Err(Qwen4WorkerError::InvalidAdmission)
            );
        }
        worker.retire()?;
    }
    Ok(())
}

#[test]
fn cancelled_native_startup_cannot_publish_readiness() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::worker(
        "#!/bin/sh\n/bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\nwhile :; do :; done\n",
    )?;
    let cancel = DownloadCancellation::new();
    let signal = cancel.clone();
    let observer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        signal.cancel();
    });
    let start = Instant::now();
    let result = fixture.pinned.start(
        &fixture.files()?,
        &cancel,
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
    );
    assert!(matches!(result, Err(Qwen4WorkerError::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(observer.join().is_ok());
    Ok(())
}

#[test]
fn worker_eof_during_prefill_cannot_complete_a_generation() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::worker(
        "#!/bin/sh\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n\
        /bin/dd bs=17 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\002\\001\\000\\000\\000\\000\\000\\000\\000'\n\
        exit 17\n",
    )?;
    let cancel = DownloadCancellation::new();
    let mut worker = fixture.pinned.start(
        &fixture.files()?,
        &cancel,
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
    )?;
    let mut events = 0;
    assert_eq!(
        worker.generate(&[1], 1, &cancel, |event| {
            assert_eq!(event, Qwen4WorkerEvent::PrefillStarted);
            events += 1;
        }),
        Err(Qwen4WorkerError::WorkerFailed)
    );
    assert_eq!(events, 1);
    assert_eq!(
        worker.generate(&[1], 1, &cancel, |_| {}),
        Err(Qwen4WorkerError::Unavailable)
    );
    Ok(())
}

#[test]
fn cancelling_a_silent_worker_reaps_without_a_new_frame() -> Result<(), Box<dyn Error>> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let fixture = Fixture::worker(
        "#!/bin/sh\n\
        /bin/dd bs=4 count=1 of=/dev/null 2>/dev/null\n\
        printf '\\001\\000\\000\\000\\000\\004\\000\\000\\000\\000\\200\\000\\000'\n\
        trap '' TERM\n\
        while :; do :; done\n",
    )?;
    let mut worker = fixture.pinned.start(
        &fixture.files()?,
        &DownloadCancellation::new(),
        Qwen4WorkerMode::Inference(QWEN4_CONTEXT_TOKENS),
    )?;
    let signal = Arc::new(AtomicBool::new(false));
    let cancel = DownloadCancellation::for_request(Arc::clone(&signal));
    let observed = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        signal.store(true, Ordering::Release);
    });
    let start = Instant::now();
    assert_eq!(
        worker.generate(&[1], 1, &cancel, |_| {}),
        Err(Qwen4WorkerError::Cancelled)
    );
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(observed.join().is_ok());
    assert!(worker.retire().is_ok());
    Ok(())
}
