use std::{
    fs::File,
    io::{self, IoSlice, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    fs::{Mode, OFlags, fcntl_getfl, fcntl_setfl, open},
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
    process::{Pid, Signal, kill_process},
};
use sha2::{Digest, Sha256};

use super::{
    Qwen4Admission, Qwen4Chat, Qwen4Finish, Qwen4WorkerError as Failure, Qwen4WorkerEvent,
    protocol::{
        FRAME_HEADER, Generation, HANDSHAKE, Header, MAX_REPORT_BYTES, request, supports_context,
        validate_context_admission, word,
    },
};
use crate::DownloadCancellation;

const MAX_EXECUTABLE_BYTES: u64 = 32 * 1024 * 1024;
const STARTUP_DEADLINE: Duration = Duration::from_mins(6);
const WRITE_DEADLINE: Duration = Duration::from_secs(10);
const STREAM_IDLE: Duration = Duration::from_mins(2);
const STOP_GRACE: Duration = Duration::from_secs(2);
const REAP_DEADLINE: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// A native model descriptor bound to its verification receipt.
pub struct RegisteredModelFile {
    file: File,
    bytes: u64,
    modified_nanos: String,
    identity: String,
}

impl RegisteredModelFile {
    /// Reopens the same verified revision at its current registered path.
    ///
    /// # Errors
    /// Rejects missing or changed file revisions.
    pub fn reopen(&self, path: &Path) -> Result<Self, crate::ExternalModelError> {
        open_registered_file(path, self.bytes, &self.modified_nanos, &self.identity)
    }

    /// Whether two verified descriptors are bound to the same on-disk revision.
    #[must_use]
    pub fn same_revision(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.bytes == other.bytes
            && self.modified_nanos == other.modified_nanos
    }

    pub(crate) fn checked(&self) -> Result<&File, Failure> {
        crate::external::validate_model_descriptor(
            &self.file,
            self.bytes,
            &self.modified_nanos,
            Some(&self.identity),
        )
        .map_err(|_| Failure::Unavailable)?;
        Ok(&self.file)
    }
}

/// Opens a verified registration at its exact canonical path.
///
/// # Errors
/// Rejects an unavailable file or a descriptor that differs from the receipt.
pub fn open_registered_file(
    path: &Path,
    bytes: u64,
    modified_nanos: &str,
    identity: &str,
) -> Result<RegisteredModelFile, crate::ExternalModelError> {
    use crate::ExternalModelError;
    if path
        .canonicalize()
        .map_err(|_| ExternalModelError::Unavailable)?
        != path
    {
        return Err(ExternalModelError::Unavailable);
    }
    let file = crate::open_verified_model_file(path, bytes, modified_nanos, Some(identity))?;
    Ok(RegisteredModelFile {
        file,
        bytes,
        modified_nanos: modified_nanos.into(),
        identity: identity.into(),
    })
}

/// Fixed startup mode for the pinned native executable.
#[derive(Clone, Copy)]
pub enum Qwen4WorkerMode {
    /// Prepares native text and image input and runs generation.
    Inference(u32),
    /// Enables same-conversation in-memory prefix reuse and count-only requests.
    CachedInference(u32),
    /// Loads only the verified vocabulary to count a host-rendered answer.
    OutputTokenizer,
}

/// Host-pinned identity of the independently built Qwen4 executable.
#[derive(Clone)]
pub struct PinnedQwen4Worker {
    executable: PathBuf,
    sha256: String,
}

impl PinnedQwen4Worker {
    pub(crate) fn command(&self) -> Command {
        Command::new(&self.executable)
    }

    /// Digest of the trusted executable associated with this fixed worker slot.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Binds the bundle-owned worker slot and its trusted executable digest.
    ///
    /// # Errors
    /// Rejects unsupported platforms, relative paths and invalid SHA-256 pins.
    pub fn new(executable: impl Into<PathBuf>, sha256: impl Into<String>) -> Result<Self, Failure> {
        let executable = executable.into();
        let sha256 = sha256.into();
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || !executable.is_absolute()
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Failure::Unavailable);
        }
        Ok(Self { executable, sha256 })
    }

    /// Verifies the regular executable at the fixed slot without launching it.
    ///
    /// # Errors
    /// Returns unavailable for a missing, non-canonical, changed or oversized file.
    pub fn verify(&self) -> Result<(), Failure> {
        if self
            .executable
            .canonicalize()
            .map_err(|_| Failure::Unavailable)?
            != self.executable
        {
            return Err(Failure::Unavailable);
        }
        let descriptor = open(
            &self.executable,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| Failure::Unavailable)?;
        let mut file = File::from(descriptor);
        let metadata = file.metadata().map_err(|_| Failure::Unavailable)?;
        if !metadata.is_file() || metadata.len() > MAX_EXECUTABLE_BYTES {
            return Err(Failure::Unavailable);
        }
        let mut hasher = Sha256::new();
        let bytes = io::copy(&mut (&mut file).take(MAX_EXECUTABLE_BYTES + 1), &mut hasher)
            .map_err(|_| Failure::Unavailable)?;
        if bytes != metadata.len() || format!("{:x}", hasher.finalize()) != self.sha256 {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    /// Starts the pinned worker with read-only handles in exact catalogue order.
    ///
    /// # Errors
    /// Rejects bad executable identity, failed readiness, cancellation or unconfirmed retirement.
    pub fn start(
        &self,
        files: &[RegisteredModelFile; 4],
        cancel: &DownloadCancellation,
        mode: Qwen4WorkerMode,
    ) -> Result<Qwen4Worker, Failure> {
        check(cancel)?;
        self.verify()?;
        check(cancel)?;
        let mut worker = Qwen4Worker::spawn(&self.executable, mode)?;
        let result = (|| {
            let [a, b, c, d] = files;
            worker.initialise(
                [a.checked()?, b.checked()?, c.checked()?, d.checked()?],
                cancel,
            )
        })();
        worker.cleanup_failure(result)?;
        Ok(worker)
    }

    #[cfg(test)]
    pub(super) fn for_test(executable: PathBuf, sha256: String) -> Self {
        Self { executable, sha256 }
    }
}

/// One owned native process and its exclusive private pipes.
pub struct Qwen4Worker {
    child: Child,
    channel: UnixStream,
    output: Option<ChildStdout>,
    next_id: u32,
    context: u32,
    prefix_cache: bool,
    ready: bool,
}

impl Qwen4Worker {
    fn spawn(executable: &Path, mode: Qwen4WorkerMode) -> Result<Self, Failure> {
        let mut command = Command::new(executable);
        let context = match mode {
            Qwen4WorkerMode::Inference(context) | Qwen4WorkerMode::CachedInference(context)
                if supports_context(context) =>
            {
                command.arg("--context").arg(context.to_string());
                context
            }
            Qwen4WorkerMode::Inference(_) | Qwen4WorkerMode::CachedInference(_) => {
                return Err(Failure::InvalidAdmission);
            }
            Qwen4WorkerMode::OutputTokenizer => {
                command.arg("--count-output");
                0
            }
        };
        let prefix_cache = matches!(mode, Qwen4WorkerMode::CachedInference(_));
        if prefix_cache {
            command.arg("--prefix-cache");
        }
        Self::spawn_command(command, context, prefix_cache)
    }

    pub(crate) fn spawn_command(
        mut command: Command,
        context: u32,
        prefix_cache: bool,
    ) -> Result<Self, Failure> {
        let (channel, peer) = UnixStream::pair().map_err(|_| Failure::WorkerFailed)?;
        channel
            .set_nonblocking(true)
            .map_err(|_| Failure::WorkerFailed)?;
        let child = command
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear()
            .current_dir("/")
            .spawn()
            .map_err(|_| Failure::Unavailable)?;
        let mut worker = Self {
            child,
            channel,
            output: None,
            next_id: 1,
            context,
            prefix_cache,
            ready: false,
        };
        let prepared = worker.prepare_output();
        worker.cleanup_failure(prepared)?;
        Ok(worker)
    }

    fn prepare_output(&mut self) -> Result<(), Failure> {
        let output = self.child.stdout.take().ok_or(Failure::WorkerFailed)?;
        let flags = fcntl_getfl(&output).map_err(|_| Failure::WorkerFailed)?;
        fcntl_setfl(&output, flags | OFlags::NONBLOCK).map_err(|_| Failure::WorkerFailed)?;
        self.output = Some(output);
        Ok(())
    }

    fn initialise(
        &mut self,
        files: [&File; 4],
        cancel: &DownloadCancellation,
    ) -> Result<(), Failure> {
        check(cancel)?;
        self.send_descriptors(&HANDSHAKE, &files)?;
        let (header, payload) = self.frame(cancel, STARTUP_DEADLINE)?;
        if header.kind != 1 || word(&payload)? != self.context {
            return Err(Failure::InvalidResponse);
        }
        self.ready = true;
        Ok(())
    }

    pub(crate) fn send_descriptors(
        &self,
        handshake: &[u8],
        files: &[&File],
    ) -> Result<(), Failure> {
        let descriptors = files.iter().map(AsFd::as_fd).collect::<Vec<_>>();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(&descriptors))
            || sendmsg(
                &self.channel,
                &[IoSlice::new(handshake)],
                &mut ancillary,
                SendFlags::empty(),
            )
            .map_err(|_| Failure::WorkerFailed)?
                != handshake.len()
        {
            return Err(Failure::WorkerFailed);
        }
        Ok(())
    }

    pub(crate) fn read_bytes(
        &mut self,
        bytes: &mut [u8],
        cancel: &DownloadCancellation,
        deadline: Instant,
    ) -> Result<(), Failure> {
        read(
            self.output.as_mut().ok_or(Failure::WorkerFailed)?,
            bytes,
            cancel,
            deadline,
        )
    }

    /// Drives one admitted token sequence through the native worker.
    ///
    /// # Errors
    /// Invalid admission never reaches the worker. Runtime, protocol or cancellation
    /// failures retire this worker before another generation can use it.
    pub fn generate(
        &mut self,
        tokens: &[u32],
        output: u32,
        cancel: &DownloadCancellation,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, Failure> {
        if !self.ready {
            return Err(Failure::Unavailable);
        }
        let id = self.next_id;
        let payload = request(id, tokens, output, self.context)?;
        let count = u32::try_from(tokens.len()).map_err(|_| Failure::InvalidAdmission)?;
        let receipt = Qwen4Admission {
            tokens: count,
            positions: count,
        };
        self.next_id = id.checked_add(1).ok_or(Failure::Unavailable)?;
        let result = self
            .write(&payload, cancel, Instant::now() + WRITE_DEADLINE)
            .and_then(|()| self.receive_generation(id, output, receipt, false, cancel, emit));
        self.cleanup_failure(result)
    }

    /// Prepares and counts a structured prompt, then evaluates the same worker-owned chunks
    /// only if the host accepts that admission receipt.
    ///
    /// # Errors
    /// Rejects over-budget or unaccepted admissions and retires on worker or protocol failure.
    pub fn generate_chat(
        &mut self,
        chat: &Qwen4Chat<'_>,
        output: u32,
        cancel: &DownloadCancellation,
        admit: impl FnOnce(Qwen4Admission) -> bool,
        emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, Failure> {
        if !self.ready {
            return Err(Failure::Unavailable);
        }
        validate_context_admission(1, output, self.context)?;
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Failure::Unavailable)?;
        let result = self
            .prepare_chat(id, chat, output, cancel, 2)
            .and_then(|receipt| {
                let receipt = receipt.ok_or(Failure::InvalidAdmission)?;
                if !admit(receipt) {
                    return Err(Failure::InvalidAdmission);
                }
                let mut acceptance = [3; 5];
                acceptance[1..].copy_from_slice(&id.to_le_bytes());
                self.write(&acceptance, cancel, Instant::now() + WRITE_DEADLINE)?;
                self.receive_generation(id, output, receipt, self.prefix_cache, cancel, emit)
            });
        self.cleanup_failure(result)
    }

    /// Performs exact preparation for host context admission without prefill.
    /// Cached workers keep their previous state after a complete count receipt.
    ///
    /// # Errors
    /// Rejects invalid or rejected admissions, cancellation and worker failures.
    pub fn count_chat(
        &mut self,
        chat: &Qwen4Chat<'_>,
        output: u32,
        cancel: &DownloadCancellation,
    ) -> Result<Qwen4Admission, Failure> {
        if !self.ready {
            return Err(Failure::Unavailable);
        }
        validate_context_admission(1, output, self.context)?;
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Failure::Unavailable)?;
        let operation = if self.prefix_cache { 5 } else { 2 };
        let result = self.prepare_chat(id, chat, output, cancel, operation);
        if self.prefix_cache {
            return self
                .cleanup_failure(result)?
                .ok_or(Failure::InvalidAdmission);
        }
        self.retire()?;
        result?.ok_or(Failure::InvalidAdmission)
    }

    /// Counts literal output text using the verified native vocabulary.
    ///
    /// # Errors
    /// Rejects an invalid count, bounded-text violations or an incomplete worker response.
    pub fn count_output(
        &mut self,
        text: &str,
        cancel: &DownloadCancellation,
    ) -> Result<u32, Failure> {
        if !self.ready
            || self.context != 0
            || self.next_id != 1
            || text.is_empty()
            || text.len() > MAX_REPORT_BYTES
        {
            return Err(Failure::InvalidAdmission);
        }
        let bytes = u32::try_from(text.len()).map_err(|_| Failure::InvalidAdmission)?;
        let mut command = [4; 9];
        command[1..5].copy_from_slice(&1_u32.to_le_bytes());
        command[5..9].copy_from_slice(&bytes.to_le_bytes());
        let deadline = Instant::now() + WRITE_DEADLINE;
        self.write(&command, cancel, deadline)?;
        self.write(text.as_bytes(), cancel, deadline)?;
        let (header, payload) = self.frame(cancel, WRITE_DEADLINE)?;
        let count = word(&payload)?;
        if header.kind != 8 || header.id != self.next_id || !(1..=bytes).contains(&count) {
            return Err(Failure::InvalidResponse);
        }
        self.next_id = 2;
        Ok(count)
    }

    fn prepare_chat(
        &mut self,
        id: u32,
        chat: &Qwen4Chat<'_>,
        output: u32,
        cancel: &DownloadCancellation,
        operation: u8,
    ) -> Result<Option<Qwen4Admission>, Failure> {
        let word_length = |size| {
            u32::try_from(size)
                .map(u32::to_le_bytes)
                .map_err(|_| Failure::InvalidAdmission)
        };
        let mut command = [operation; 17];
        command[1..5].copy_from_slice(&id.to_le_bytes());
        command[5..9].copy_from_slice(&output.to_le_bytes());
        command[9..13].copy_from_slice(&word_length(chat.json.len())?);
        command[13..].copy_from_slice(&word_length(chat.images.len())?);
        let deadline = Instant::now() + WRITE_DEADLINE;
        self.write(&command, cancel, deadline)?;
        self.write(&chat.json, cancel, deadline)?;
        for image in chat.images {
            self.write(&word_length(image.len())?, cancel, deadline)?;
            self.write(image, cancel, deadline)?;
        }
        let (header, payload) = self.frame(cancel, STREAM_IDLE)?;
        check(cancel)?;
        match (header.id == id, header.kind) {
            (true, 6) => Qwen4Admission::received(&payload, output, self.context).map(Some),
            (true, 7) => Ok(None),
            _ => Err(Failure::InvalidResponse),
        }
    }

    pub(crate) fn write(
        &mut self,
        mut remaining: &[u8],
        cancel: &DownloadCancellation,
        deadline: Instant,
    ) -> Result<(), Failure> {
        while !remaining.is_empty() {
            check_deadline(cancel, deadline)?;
            match self.channel.write(remaining) {
                Ok(0) => return Err(Failure::WorkerFailed),
                Ok(written) => remaining = &remaining[written..],
                Err(error) => await_io(&error)?,
            }
        }
        Ok(())
    }

    fn receive_generation(
        &mut self,
        id: u32,
        output: u32,
        receipt: Qwen4Admission,
        allow_prefix: bool,
        cancel: &DownloadCancellation,
        mut emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Qwen4Finish, Failure> {
        let mut generation = Generation::new(id, output, receipt, allow_prefix);
        loop {
            let (header, payload) = self.frame(cancel, STREAM_IDLE)?;
            check(cancel)?;
            if let Some(terminal) = generation.accept(header, &payload, &mut emit)? {
                return Ok(terminal);
            }
        }
    }

    fn frame(
        &mut self,
        cancel: &DownloadCancellation,
        timeout: Duration,
    ) -> Result<(Header, Vec<u8>), Failure> {
        let output = self.output.as_mut().ok_or(Failure::WorkerFailed)?;
        let deadline = Instant::now() + timeout;
        let mut buffer = [0; FRAME_HEADER];
        read(output, &mut buffer, cancel, deadline)?;
        let header = Header::parse(buffer)?;
        let mut payload = vec![0; header.length];
        read(output, &mut payload, cancel, deadline)?;
        Ok((header, payload))
    }

    /// Confirms that this owned process has exited and was reaped.
    ///
    /// # Errors
    /// Returns unconfirmed retirement when the operating system cannot confirm exit.
    pub fn retire(&mut self) -> Result<(), Failure> {
        self.ready = false;
        let deadline = Instant::now() + REAP_DEADLINE;
        if self.wait_until(Instant::now())? {
            return Ok(());
        }
        // A child PID cannot be recycled before its exit status is reaped by us.
        let _ = kill_process(Pid::from_child(&self.child), Signal::TERM);
        if self.wait_until(Instant::now() + STOP_GRACE)? {
            return Ok(());
        }
        let _ = self.child.kill();
        if self.wait_until(deadline)? {
            return Ok(());
        }
        Err(Failure::UnconfirmedRetirement)
    }

    /// Whether the owned process is still alive and ready for another request.
    #[must_use]
    pub fn is_running(&mut self) -> bool {
        self.ready && self.is_alive()
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn wait_until(&mut self, deadline: Instant) -> Result<bool, Failure> {
        loop {
            if self
                .child
                .try_wait()
                .map_err(|_| Failure::UnconfirmedRetirement)?
                .is_some()
            {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn cleanup_failure<T>(&mut self, result: Result<T, Failure>) -> Result<T, Failure> {
        if result.is_err() {
            self.retire()?;
        }
        result
    }
}

impl Drop for Qwen4Worker {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.wait_until(Instant::now() + POLL_INTERVAL);
        }
    }
}

fn read(
    output: &mut impl Read,
    mut buffer: &mut [u8],
    cancel: &DownloadCancellation,
    deadline: Instant,
) -> Result<(), Failure> {
    while !buffer.is_empty() {
        check_deadline(cancel, deadline)?;
        match output.read(buffer) {
            Ok(0) => return Err(Failure::WorkerFailed),
            Ok(used) => buffer = &mut buffer[used..],
            Err(error) => await_io(&error)?,
        }
    }
    Ok(())
}

fn check_deadline(cancel: &DownloadCancellation, deadline: Instant) -> Result<(), Failure> {
    check(cancel)?;
    if Instant::now() >= deadline {
        return Err(Failure::Deadline);
    }
    Ok(())
}

fn check(cancel: &DownloadCancellation) -> Result<(), Failure> {
    if cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    Ok(())
}

fn await_io(error: &io::Error) -> Result<(), Failure> {
    match error.kind() {
        io::ErrorKind::WouldBlock => thread::sleep(POLL_INTERVAL),
        io::ErrorKind::Interrupted => {}
        _ => return Err(Failure::WorkerFailed),
    }
    Ok(())
}
