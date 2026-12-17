//! Resolve local Python script requests to inert data from a reviewed snapshot.

use std::path::Path;

use ipc_types::{IpcError, IpcErrorCode};

use crate::AppCore;

use super::{ActiveSkill, snapshot};

const MAX_ARGUMENTS: usize = 64;
const MAX_ARGUMENT_BYTES: usize = 16 * 1024;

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
        if !path.starts_with("scripts/")
            || !Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("py"))
        {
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
