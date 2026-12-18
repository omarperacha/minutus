//! Native launcher for the packaged Python role. The caller owns the staged file authority.
#![allow(unsafe_code)]

use std::{path::Path, sync::atomic::AtomicBool};

use crate::Error;

/// The native profile to request. The renderer can invoke only the bundled PDF adapter.
#[derive(Clone, Copy)]
pub enum PythonMode {
    /// A Python process with no descendant processes.
    Script,
    /// The qualified PDF rendering step with supervised Poppler calls.
    PdfRender,
}

/// Whether this host image contains the packaged service identity.
#[must_use]
pub fn packaged_python_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the native function only inspects a fixed section of the loaded host image.
        unsafe { mp_packaged() == 1 }
    }
    #[cfg(not(target_os = "macos"))]
    false
}

/// Runs the fixed packaged Python worker against its private scratch directory.
///
/// # Errors
/// Rejects failed authentication, malformed arguments and unconfirmed termination.
pub fn run_packaged_python(
    mode: PythonMode,
    scratch: &Path,
    script: &str,
    arguments: &[String],
    cancelled: &AtomicBool,
) -> Result<u8, Error> {
    #[cfg(target_os = "macos")]
    {
        use rustix::fs::{Mode, OFlags, openat};
        use std::{
            ffi::CString,
            os::{fd::AsRawFd, unix::ffi::OsStrExt},
        };

        let root = scratch.canonicalize().map_err(|_| Error::Unavailable)?;
        let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let scratch =
            rustix::fs::open(&root, directory, Mode::empty()).map_err(|_| Error::Unavailable)?;
        let support = openat(&scratch, "support", directory, Mode::empty())
            .map_err(|_| Error::Unavailable)?;
        let mode = match mode {
            PythonMode::Script => b"python".as_slice(),
            PythonMode::PdfRender => b"render".as_slice(),
        };
        let values = [root.as_os_str().as_bytes(), mode, script.as_bytes()]
            .into_iter()
            .chain(arguments.iter().map(String::as_bytes))
            .map(CString::new)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::Protocol)?;
        let pointers = values
            .iter()
            .map(|value| value.as_ptr())
            .collect::<Vec<_>>();
        // SAFETY: the synchronous bridge borrows the arguments, directory descriptor
        // and cancellation flag until it returns. Native replies never contain capabilities.
        let status = unsafe {
            mp_run(
                pointers.as_ptr(),
                pointers.len(),
                support.as_raw_fd(),
                is_cancelled,
                std::ptr::from_ref(cancelled).cast(),
            )
        };
        match status {
            -1 => Err(Error::Unavailable),
            -3 => Err(Error::Cancelled),
            _ => u8::try_from(status).map_err(|_| Error::UnconfirmedTermination),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (mode, scratch, script, arguments, cancelled);
        Err(Error::Unavailable)
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mp_packaged() -> i32;
    fn mp_run(
        values: *const *const libc::c_char,
        count: usize,
        support: i32,
        cancelled: extern "C" fn(*const libc::c_void) -> bool,
        context: *const libc::c_void,
    ) -> i32;
}

#[cfg(target_os = "macos")]
extern "C" fn is_cancelled(context: *const libc::c_void) -> bool {
    // SAFETY: only registered by run_packaged_python, which keeps the flag live for the call.
    unsafe { &*context.cast::<AtomicBool>() }.load(std::sync::atomic::Ordering::Acquire)
}
