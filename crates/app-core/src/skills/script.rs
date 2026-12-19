//! Resolve local Python script requests to inert data from a reviewed snapshot.

use std::path::Path;

use ipc_types::{IpcError, IpcErrorCode};
use worker_transport::{PythonMode, packaged_python_available, run_packaged_python};

use crate::AppCore;

use super::{ActiveSkill, PythonSkillInputReview, snapshot};

const MAX_ARGUMENTS: usize = 64;
const MAX_ARGUMENT_BYTES: usize = 16 * 1024;

/// Observed result of an approved standalone Python skill run.
pub enum PythonSkillResult {
    /// The script ran to completion, optionally producing a text artifact.
    Completed(Option<Vec<u8>>),
    /// The script reported a missing import. An optional name is untrusted display data.
    MissingModule(Option<String>),
}

fn missing_module(log: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(
        log.rsplit(|byte| *byte == b'\n')
            .find(|line| !line.is_empty())?,
    )
    .ok()?
    .strip_prefix("MINUTUS_MISSING_MODULE=")?;
    if name.len() > 128
        || !name.split('.').all(|part| {
            let mut bytes = part.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return None;
    }
    Some(name.into())
}

/// Host-only script data borrowed from one active skill. A future execution
/// boundary must revalidate the activation and authorize the run and its inputs.
pub struct PreparedPythonSkillScript<'a> {
    skill: &'a ActiveSkill,
    relative_path: &'a str,
    source: &'a [u8],
    arguments: &'a [String],
}

impl<'a> PreparedPythonSkillScript<'a> {
    /// The activation whose reviewed revision supplied the script.
    #[must_use]
    pub const fn skill(&self) -> &'a ActiveSkill {
        self.skill
    }

    /// The exact script path relative to the installed skill root.
    #[must_use]
    pub const fn relative_path(&self) -> &'a str {
        self.relative_path
    }

    /// The original script bytes from the reviewed snapshot.
    #[must_use]
    pub const fn source(&self) -> &'a [u8] {
        self.source
    }

    /// Literal argument values. These confer no access to files or other capabilities.
    #[must_use]
    pub const fn arguments(&self) -> &'a [String] {
        self.arguments
    }
}

impl AppCore {
    /// Whether the active snapshot can offer a packaged Python script operation.
    #[must_use]
    pub fn can_run_skill_python(&self, skill: &ActiveSkill) -> bool {
        packaged_python_available()
            && skill
                .snapshot
                .entries()
                .any(|(path, _)| is_python_path(path))
    }

    /// Consumes one approved standalone Python run. The optional text artifact has a single
    /// fixed scratch name, and the script receives copies of only the reviewed inputs.
    ///
    /// # Errors
    /// Rejects stale grants, unqualified runtimes, cancelled runs and invalid text results.
    pub fn run_confirmed_python_skill(
        &self,
        review: PythonSkillInputReview<'_>,
        expect_text: bool,
    ) -> Result<PythonSkillResult, IpcError> {
        let activity = self.skill_execution_activity(review.script().skill())?;
        let staged = self.stage_confirmed_python_skill_inputs(review)?;
        let script = staged.script();
        self.validate_staged_python_skill(&staged)?;
        match run_packaged_python(
            PythonMode::Script,
            staged.root(),
            &format!("skill/{}", script.relative_path()),
            script.arguments(),
            activity.cancellation_flag(),
        ) {
            Ok(0) => (),
            Ok(79) => {
                self.validate_staged_python_skill(&staged)?;
                let name = filesystem_tools::WorkspaceDirectory::open(staged.root())
                    .ok()
                    .and_then(|workspace| {
                        filesystem_tools::read_bytes(&workspace, "outputs/worker.log", 16 * 1024)
                            .ok()
                    })
                    .and_then(|log| missing_module(&log.bytes));
                return Ok(PythonSkillResult::MissingModule(name));
            }
            Ok(78) | Err(worker_transport::Error::Unavailable) => return Err(IpcError {
                code: IpcErrorCode::Unsupported,
                message:
                    "The packaged Python worker or its approved local dependencies are unavailable"
                        .into(),
                retryable: false,
            }),
            _ => {
                return Err(IpcError::invalid_request(
                    "The isolated Python run could not be completed",
                ));
            }
        }
        self.validate_staged_python_skill(&staged)?;
        if !expect_text {
            return Ok(PythonSkillResult::Completed(None));
        }
        let workspace = filesystem_tools::WorkspaceDirectory::open(staged.root())
            .map_err(|_| IpcError::internal())?;
        let data = filesystem_tools::read_bytes(&workspace, "outputs/result", 1024 * 1024)
            .map_err(|_| {
                IpcError::invalid_request(
                    "The script did not produce the requested bounded text artifact",
                )
            })?;
        std::str::from_utf8(&data.bytes)
            .map_err(|_| IpcError::invalid_request("The script output must be UTF-8 text"))?;
        Ok(PythonSkillResult::Completed(Some(data.bytes)))
    }

    /// Resolves a Python entry point and literal arguments without launching a process.
    ///
    /// # Errors
    /// Rejects inactive revisions, invalid paths or arguments, and unsupported scripts.
    pub fn prepare_python_skill_script<'a>(
        &self,
        skill: &'a ActiveSkill,
        path: &'a str,
        arguments: &'a [String],
    ) -> Result<PreparedPythonSkillScript<'a>, IpcError> {
        self.validate_skill_script_activation(skill)?;
        snapshot::path_allowed(path)?;
        if path.contains(['%', '#', '?']) {
            return Err(IpcError::invalid_request(
                "Use the exact skill-relative script path without URL encoding, fragments, or query parameters",
            ));
        }
        if !is_python_path(path) {
            return Err(IpcError {
                code: IpcErrorCode::Unsupported,
                message: "Choose a bundled .py file under scripts/".into(),
                retryable: false,
            });
        }
        let source = skill.snapshot.file(path).ok_or_else(|| {
            IpcError::invalid_request("That exact script path is not bundled in the active skill")
        })?;
        validate_arguments(arguments)?;
        Ok(PreparedPythonSkillScript {
            skill,
            relative_path: path,
            source,
            arguments,
        })
    }
}

fn is_python_path(path: &str) -> bool {
    path.starts_with("scripts/")
        && Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("py"))
}

fn validate_arguments(arguments: &[String]) -> Result<(), IpcError> {
    if arguments.len() > MAX_ARGUMENTS {
        return Err(IpcError::payload_too_large(
            "A Python skill script accepts at most 64 arguments",
        ));
    }
    let mut bytes = 0_usize;
    for argument in arguments {
        bytes = bytes.saturating_add(argument.len());
        if bytes > MAX_ARGUMENT_BYTES {
            return Err(IpcError::payload_too_large(
                "Python skill script arguments exceed 16 KiB in total",
            ));
        }
        if argument.contains('\0') {
            return Err(IpcError::invalid_request(
                "Python skill script arguments cannot contain NUL bytes",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::missing_module;

    #[test]
    fn missing_import_exposes_only_a_bounded_identifier() {
        assert_eq!(
            missing_module(b"private diagnostic\nMINUTUS_MISSING_MODULE=package._module\n")
                .as_deref(),
            Some("package._module")
        );
        for rejected in [
            b"MINUTUS_MISSING_MODULE=package; run this\n".as_slice(),
            b"MINUTUS_MISSING_MODULE=package..module\n",
            b"MINUTUS_MISSING_MODULE=package\nsome other diagnostic\n",
        ] {
            assert!(missing_module(rejected).is_none());
        }
        assert!(
            missing_module(format!("MINUTUS_MISSING_MODULE={}\n", "a".repeat(129)).as_bytes())
                .is_none()
        );
    }
}
