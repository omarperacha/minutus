//! App-owned Qwen4 prompt admission and generation transport.
//!
//! Structured input is prepared by the native tokenizer and projector.
//! It opens no listening ports and accepts no paths over its private channel.

mod chat;
mod process;
mod protocol;
mod stream;

pub use chat::{Qwen4Chat, Qwen4Effort};
pub use process::{
    PinnedQwen4Worker, Qwen4Worker, Qwen4WorkerMode, RegisteredModelFile, open_registered_file,
};
pub use protocol::{
    QWEN4_CONTEXT_TOKENS, QWEN4_EXTENDED_OUTPUT_TOKENS, Qwen4Admission, Qwen4Finish,
    Qwen4WorkerEvent, default_output_tokens, supports_context, supports_extended_output,
    validate_admission,
};
pub use stream::Qwen4StreamDecoder;

/// Exact llama.cpp revision used by this native cohort.
pub const QWEN4_LLAMA_CPP_REVISION: &str = "74e7f44650e264c311e777cd894e24f9847dc050";
/// Exact split-loader patch identity required by the catalogue.
pub const QWEN4_STRICT_SPLIT_SHA256: &str =
    "73fb7dd4bb5afaee82e46da685842dd7ba24e6dc90a140bd9bd58bdd74c19340";

use std::{error::Error, fmt};

/// Content-free reason for rejecting an Inkling worker response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InklingResponseFailure {
    /// The worker sent a structured error frame.
    WorkerErrorFrame,
    /// The accumulated output exceeded the byte cap.
    OutputTooLarge,
    /// A streamed choice, delta or tool fragment had an invalid shape.
    InvalidDelta,
    /// The reported stop reason did not match the emitted calls.
    InvalidFinishReason,
    /// Generation usage was missing or exceeded its admitted allowance.
    InvalidUsage,
    /// Cached prompt tokens exceeded the allowed prefix length.
    InvalidCacheUsage,
    /// A target-only response reported draft use.
    UnexpectedDraftUsage,
    /// Tool-call fragment indexes were not contiguous.
    InvalidToolSequence,
    /// A call named a tool unavailable for the pass.
    UnknownTool,
    /// A tool call had a missing, malformed or repeated ID.
    InvalidToolId,
    /// Tool arguments were not a complete JSON object.
    InvalidToolArguments,
}

/// Failures at the local native worker boundary, without paths or worker text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Qwen4WorkerError {
    /// No supported or valid pinned executable is available.
    Unavailable,
    /// The owned process or its channel failed.
    WorkerFailed,
    /// A request exceeded the supported context or output limit.
    InvalidAdmission,
    /// The peer violated the framing or generation contract.
    InvalidResponse,
    /// The Inkling response violated a specific output contract.
    InklingResponse(InklingResponseFailure),
    /// The host cancelled the operation.
    Cancelled,
    /// The peer exceeded a startup, write or response idle deadline.
    Deadline,
    /// Retirement could not confirm that the owned process exited and was reaped.
    UnconfirmedRetirement,
}

impl fmt::Display for Qwen4WorkerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Unavailable => "The pinned Qwen4 worker is unavailable",
            Self::WorkerFailed => "The Qwen4 worker or its private channel failed",
            Self::InvalidAdmission => "The request exceeds native Qwen4 limits",
            Self::InvalidResponse => "The Qwen4 worker returned an invalid response",
            Self::InklingResponse(_) => "The Inkling worker returned an invalid response",
            Self::Cancelled => "Qwen4 inference was cancelled",
            Self::Deadline => "The Qwen4 worker did not respond before its deadline",
            Self::UnconfirmedRetirement => "The Qwen4 worker's retirement could not be confirmed",
        };
        formatter.write_str(message)
    }
}

impl Error for Qwen4WorkerError {}

#[cfg(test)]
mod tests;
