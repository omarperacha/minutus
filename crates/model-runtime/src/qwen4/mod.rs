//! App-owned Qwen4 transport for already-admitted token IDs.
//!
//! The transport leaves chat formatting and tool classification to the adapter.
//! It opens no listening ports and accepts no paths over its private channel.

mod process;
mod protocol;

pub use process::{PinnedQwen4Worker, Qwen4Worker, open_registered_file};
pub use protocol::{QWEN4_CONTEXT_TOKENS, Qwen4Finish, Qwen4WorkerEvent, validate_admission};

/// Exact llama.cpp revision used by this native cohort.
pub const QWEN4_LLAMA_CPP_REVISION: &str = "74e7f44650e264c311e777cd894e24f9847dc050";
/// Exact split-loader patch identity required by the catalogue.
pub const QWEN4_STRICT_SPLIT_SHA256: &str =
    "73fb7dd4bb5afaee82e46da685842dd7ba24e6dc90a140bd9bd58bdd74c19340";

use std::{error::Error, fmt};

/// Failures at the local native Qwen4 boundary, without paths or worker text.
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
