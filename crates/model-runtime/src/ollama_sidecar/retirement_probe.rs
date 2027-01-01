//! Requires a successful guardian exit before a qualification successor.

use std::{
    thread,
    time::{Duration, Instant},
};

use super::{
    GRACEFUL_SHUTDOWN_TIMEOUT, HEALTH_RETRY_DELAY, OllamaSidecar, OllamaSidecarError,
    SupervisorState,
};

impl OllamaSidecar {
    /// Waits for the owned guardian to confirm retirement and fences restart on failure.
    ///
    /// # Errors
    ///
    /// Returns an error when the guardian is unavailable or retirement cannot be confirmed.
    pub fn confirm_retirement_for_steering_probe(&self) -> Result<(), OllamaSidecarError> {
        self.observe_steering_retirement(false)
    }

    /// Withholds the real guardian receipt in the signed qualification harness.
    ///
    /// # Errors
    ///
    /// The deadline returns unconfirmed retirement and fences this supervisor.
    pub fn withhold_retirement_receipt_for_steering_probe(&self) -> Result<(), OllamaSidecarError> {
        self.observe_steering_retirement(true)
    }

    fn observe_steering_retirement(
        &self,
        withhold_receipt: bool,
    ) -> Result<(), OllamaSidecarError> {
        self.confirm_retirement_before(
            Instant::now() + 2 * GRACEFUL_SHUTDOWN_TIMEOUT + Duration::from_secs(1),
            withhold_receipt,
        )
    }

    fn confirm_retirement_before(
        &self,
        deadline: Instant,
        withhold_receipt: bool,
    ) -> Result<(), OllamaSidecarError> {
        let mut state = self.lock_state()?;
        if state.retirement_unconfirmed {
            return Err(OllamaSidecarError::UnconfirmedRetirement);
        }
        state.retirement_unconfirmed = true;
        if !state.graceful_shutdown {
            return Err(OllamaSidecarError::UnconfirmedRetirement);
        }
        let process = state
            .process
            .as_mut()
            .ok_or(OllamaSidecarError::UnconfirmedRetirement)?;
        drop(process.stdin.take());
        loop {
            let status = if withhold_receipt {
                None
            } else {
                process
                    .try_wait()
                    .map_err(|source| OllamaSidecarError::Io {
                        operation: "inspect the retiring Ollama guardian",
                        source,
                    })?
            };
            match status {
                Some(exit) if exit.success() => {
                    *state = SupervisorState::default();
                    return Ok(());
                }
                Some(_) => return Err(OllamaSidecarError::UnconfirmedRetirement),
                None if Instant::now() >= deadline => {
                    return Err(OllamaSidecarError::UnconfirmedRetirement);
                }
                None => thread::sleep(
                    HEALTH_RETRY_DELAY.min(deadline.saturating_duration_since(Instant::now())),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use super::{OllamaSidecar, OllamaSidecarError};
    use crate::OllamaSidecarConfig;

    #[test]
    fn failed_guardian_receipt_blocks_subsequent_inference() -> Result<(), Box<dyn Error>> {
        let sidecar = OllamaSidecar::new();
        {
            let mut state = sidecar.lock_state()?;
            state.process = Some(
                Command::new("/bin/sh")
                    .args(["-c", "cat >/dev/null; exit 1"])
                    .stdin(Stdio::piped())
                    .spawn()?,
            );
            state.graceful_shutdown = true;
        }
        assert!(matches!(
            sidecar.confirm_retirement_for_steering_probe(),
            Err(OllamaSidecarError::UnconfirmedRetirement)
        ));
        assert!(matches!(
            sidecar.start(&OllamaSidecarConfig::new("unused", "unused")),
            Err(OllamaSidecarError::UnconfirmedRetirement)
        ));
        assert!(matches!(
            sidecar.status(),
            Err(OllamaSidecarError::UnconfirmedRetirement)
        ));
        sidecar.stop()?;
        assert!(sidecar.confirm_retirement_for_steering_probe().is_err());
        Ok(())
    }

    #[test]
    fn silent_guardian_deadline_quarantines_the_slot() -> Result<(), Box<dyn Error>> {
        let sidecar = OllamaSidecar::new();
        {
            let mut state = sidecar.lock_state()?;
            state.process = Some(Command::new("/bin/sleep").arg("30").spawn()?);
            state.graceful_shutdown = true;
        }
        let result =
            sidecar.confirm_retirement_before(Instant::now() + Duration::from_millis(35), false);
        {
            let mut state = sidecar.lock_state()?;
            state
                .process
                .as_mut()
                .ok_or("fixture process missing")?
                .kill()?;
        }
        sidecar.stop()?;
        assert!(matches!(
            result,
            Err(OllamaSidecarError::UnconfirmedRetirement)
        ));
        assert!(matches!(
            sidecar.start(&OllamaSidecarConfig::new("unused", "unused")),
            Err(OllamaSidecarError::UnconfirmedRetirement)
        ));
        Ok(())
    }
}
