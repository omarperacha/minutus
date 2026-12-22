//! Installed-model lifecycle, selection, loading, and provider coordination.

mod external;
#[cfg(unix)]
mod glimmer;
pub(crate) use external::DirectFileAccess;
pub use external::ExternalModelAccess;
#[cfg(unix)]
pub(crate) use glimmer::GlimmerPass;
#[cfg(unix)]
pub(super) use glimmer::GlimmerService;
mod lifecycle;
pub(super) mod ollama_service;
#[cfg(unix)]
mod qwen4;
mod retirement;
#[cfg(test)]
mod selection_tests;
pub(super) mod tuning;
#[cfg(unix)]
pub(super) use qwen4::Qwen4Service;
#[cfg(unix)]
pub(crate) use qwen4::{NativeCacheScope, NativeChatRequest};

#[cfg(test)]
pub(crate) use lifecycle::{
    complete_bundle_companions, resolve_new_conversation_selection, validate_inference_limits,
};
