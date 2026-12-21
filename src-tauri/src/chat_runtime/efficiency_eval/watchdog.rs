//! Stop a disposable evaluation turn at its deadline or a durable write receipt.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use app_core::AppCore;
use ipc_types::{ConversationId, MessagePart, RequestId};

use crate::app_state::ChatGenerationControl;

pub(super) fn stop_reason(
    finished: &Receiver<()>,
    timeout: Duration,
    write: Option<(&AppCore, &ConversationId)>,
) -> Option<&'static str> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait = if write.is_some() {
            remaining.min(Duration::from_millis(50))
        } else {
            remaining
        };
        if finished.recv_timeout(wait) != Err(RecvTimeoutError::Timeout) {
            return None;
        }
        if write.is_some_and(|(core, id)| has_persisted_receipt(core, id)) {
            return Some("persisted_fixture_write");
        }
        if Instant::now() >= deadline {
            return Some("timeout");
        }
    }
}

fn has_persisted_receipt(core: &AppCore, id: &ConversationId) -> bool {
    core.conversation(id).ok().flatten().is_some_and(|chat| {
        chat.messages
            .iter()
            .flat_map(|message| &message.parts)
            .any(|part| {
                matches!(
                    part,
                    MessagePart::FilesystemWriteRecord { changes, .. }
                        if changes.iter().any(|change| change.relative_path == "receipt.txt")
                )
            })
    })
}

pub(super) fn cancel(core: &AppCore, control: &ChatGenerationControl, id: &RequestId) -> bool {
    if !control.cancel(id).is_ok_and(|lease| lease.is_some()) {
        return false;
    }
    let _ = core.stop_generation(&id.0);
    true
}
