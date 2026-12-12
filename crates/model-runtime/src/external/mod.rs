//! User-owned catalogue files: read-only verification and private runtime references.
mod glimmer;
mod ollama;
pub use glimmer::register_external_glimmer_metadata;
mod verification;
pub use ollama::{
    link_external_blob, register_external_qwen_metadata, unlink_external_blob,
    unregister_external_model_metadata,
};
#[cfg(unix)]
pub(crate) use verification::validate_model_descriptor;
pub use verification::{
    ExternalFileVerification, ExternalModelError, external_file_stamp, open_verified_model_file,
    verify_external_file, verify_external_model_descriptor,
};
