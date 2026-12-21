//! Fixed, path-free protocol for the signed Glimmer inference worker.

mod chat;
mod stream;

pub use chat::GlimmerChat;

use std::{
    fs::File,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    DownloadCancellation, GenerationEvent,
    qwen4::{PinnedQwen4Worker, Qwen4Worker, Qwen4WorkerError as Failure},
};

/// Catalogue identity of the admitted Glimmer release.
pub const MODEL_ID: &str = "meta-models/muse-glimmer-1.5-30b";
/// Pinned native engine revision.
pub const REVISION: &str = "b4db4ebf88c515e9d525c4065748741e0912e829";
/// Minimum unified memory tested for draft activation.
pub const DRAFT_MEMORY_BYTES: u64 = 32 * 1024 * 1024 * 1024;
/// Maximum context of the initial Staging profile.
pub const CONTEXT_TOKENS: u32 = 32_768;
/// Maximum per-round generated tokens.
pub const OUTPUT_TOKENS: u32 = 4_096;
const MAX_REQUEST: usize = 40 * 1024 * 1024;
const MAX_RESPONSE: usize = 256 * 1024;
// The worker sends no generation frames while it prefills the admitted prompt.
const PREFILL_TIMEOUT: Duration = Duration::from_mins(10);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_mins(2);

fn frame(
    process: &mut Qwen4Worker,
    cancel: &DownloadCancellation,
    timeout: Duration,
) -> Result<Value, Failure> {
    let deadline = Instant::now() + timeout;
    let mut length = [0; 4];
    process.read_bytes(&mut length, cancel, deadline)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_RESPONSE {
        return Err(Failure::InvalidResponse);
    }
    let mut bytes = vec![0; length];
    process.read_bytes(&mut bytes, cancel, deadline)?;
    serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidResponse)
}

/// Native draft counters for one completed request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GlimmerDraftUsage {
    /// Tokens proposed by the paired draft.
    pub proposed: u64,
    /// Proposed tokens accepted by the target.
    pub accepted: u64,
}

/// One app-owned worker with an admitted target and image projector.
pub struct GlimmerWorker {
    process: Qwen4Worker,
    context: u32,
}

impl GlimmerWorker {
    /// Starts a sealed executable with the exact read-only file descriptors.
    ///
    /// # Errors
    /// Rejects worker, startup or descriptor protocol failures.
    pub fn start(
        pinned: &PinnedQwen4Worker,
        files: &[&File],
        context: u32,
        cancel: &DownloadCancellation,
    ) -> Result<Self, Failure> {
        if !(4096..=CONTEXT_TOKENS).contains(&context) || !(2..=3).contains(&files.len()) {
            return Err(Failure::InvalidAdmission);
        }
        if cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        pinned.verify()?;
        let draft = files.len() == 3;
        let mut command = pinned.command();
        command.arg("--context").arg(context.to_string());
        if draft {
            command.arg("--draft");
        }
        let mut process = Qwen4Worker::spawn_command(command, context, false)?;
        let ready = process
            .send_descriptors(b"GLM1", files)
            .and_then(|()| frame(&mut process, cancel, Duration::from_mins(6)));
        match ready {
            Ok(message) if message == json!({"ready": context, "draft": draft}) => {
                Ok(Self { process, context })
            }
            result => {
                process.retire()?;
                Err(result.err().unwrap_or(Failure::InvalidResponse))
            }
        }
    }

    fn request(
        &mut self,
        operation: &str,
        chat: &GlimmerChat,
        cancel: &DownloadCancellation,
    ) -> Result<u64, Failure> {
        let bytes = serde_json::to_vec(&json!({"op": operation, "chat": chat.request}))
            .map_err(|_| Failure::InvalidAdmission)?;
        if bytes.len() > MAX_REQUEST {
            return Err(Failure::InvalidAdmission);
        }
        let size = u32::try_from(bytes.len()).map_err(|_| Failure::InvalidAdmission)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        self.process.write(&size.to_le_bytes(), cancel, deadline)?;
        self.process.write(&bytes, cancel, deadline)?;
        let admitted = frame(&mut self.process, cancel, Duration::from_mins(2))?;
        if admitted["rejected"] == true {
            return Err(Failure::InvalidAdmission);
        }
        let tokens = admitted["tokens"]
            .as_u64()
            .ok_or(Failure::InvalidResponse)?;
        let positions = admitted["positions"]
            .as_u64()
            .ok_or(Failure::InvalidResponse)?;
        let occupied = tokens.max(positions);
        if tokens == 0
            || positions == 0
            || occupied > u64::from(self.context.saturating_sub(chat.limit))
        {
            return Err(Failure::InvalidAdmission);
        }
        Ok(occupied)
    }

    /// Performs exact prompt admission without generation.
    ///
    /// # Errors
    /// Returns an error when admission or the private channel fails.
    pub fn count(
        &mut self,
        chat: &GlimmerChat,
        cancel: &DownloadCancellation,
    ) -> Result<u64, Failure> {
        self.request("count", chat, cancel)
    }

    /// Streams one admitted prompt through the private channel.
    ///
    /// # Errors
    /// Rejects malformed, unapproved or incomplete output and propagates cancellation.
    pub fn generate(
        &mut self,
        chat: &GlimmerChat,
        cancel: &DownloadCancellation,
        mut emit: impl FnMut(GenerationEvent),
    ) -> Result<GlimmerDraftUsage, Failure> {
        self.request("chat", chat, cancel)?;
        let mut decoder = stream::Decoder::default();
        let mut response_timeout = PREFILL_TIMEOUT;
        loop {
            let response = frame(&mut self.process, cancel, response_timeout)?;
            if response["end"] == true {
                return decoder.finish(&chat.tools, emit);
            }
            decoder.push(
                response.get("chunk").ok_or(Failure::InvalidResponse)?,
                &mut emit,
            )?;
            response_timeout = STREAM_IDLE_TIMEOUT;
        }
    }

    /// Stops the owned inference child before changing the loaded profile.
    ///
    /// # Errors
    /// Fails when native process retirement cannot be confirmed.
    pub fn retire(&mut self) -> Result<(), Failure> {
        self.process.retire()
    }
}
