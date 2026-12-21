//! Additional tool scope for the isolated debug evaluator. Passing this scope
//! leaves every production permission and operation gate in force.
use ipc_types::{ConversationId, IpcError, IpcErrorCode};
use serde_json::Value;
use std::sync::Mutex;
use tauri::Manager as _;

pub(super) struct RestrictedTools {
    workspace_fixture: bool,
    current_case: Mutex<Option<(ConversationId, FixtureScope)>>,
}

#[derive(Clone, Copy)]
pub(super) enum FixtureScope {
    ComputeReport,
    FailFirstSummaryRead,
}
impl RestrictedTools {
    pub(super) const fn new(workspace_fixture: bool) -> Self {
        Self {
            workspace_fixture,
            current_case: Mutex::new(None),
        }
    }

    pub(super) fn begin_fixture(
        &self,
        chat: &ConversationId,
        fixture: Option<FixtureScope>,
    ) -> Result<(), &'static str> {
        *self
            .current_case
            .lock()
            .map_err(|_| "evaluation scope is unavailable")? =
            fixture.map(|scope| (chat.clone(), scope));
        Ok(())
    }
}
pub(crate) fn tool_denial(
    app: &tauri::AppHandle,
    conversation: &ConversationId,
    name: &str,
    path: Option<&Value>,
) -> Option<IpcError> {
    let scope = app.try_state::<RestrictedTools>()?;
    if scope.workspace_fixture
        && let Ok(mut fixture) = scope.current_case.lock()
        && let Some((chat, kind)) = fixture.as_ref()
        && chat == conversation
    {
        match kind {
            FixtureScope::ComputeReport if name == "computation.run" => return None,
            FixtureScope::FailFirstSummaryRead
                if name == "filesystem.read_text"
                    && path.and_then(Value::as_str) == Some("summary.txt") =>
            {
                *fixture = None;
                return Some(IpcError {
                    code: IpcErrorCode::Internal,
                    message: "The fixture summary is temporarily unavailable".to_owned(),
                    retryable: true,
                });
            }
            _ => {}
        }
    }
    let wallet_absent = app
        .try_state::<crate::wallet_lifecycle::WalletControl>()
        .is_some_and(|wallet| wallet.public_state().is_ok_and(|state| no_wallet(&state)));
    if allowed(name, wallet_absent, scope.workspace_fixture) {
        None
    } else {
        Some(IpcError::permission_denied(
            "This tool is outside the isolated evaluation's scope; no operation ran",
        ))
    }
}
fn no_wallet(state: &ipc_types::PublicWalletState) -> bool {
    state.availability == ipc_types::WalletAvailability::Unavailable
        && state.wallet_id.is_none()
        && state.address.is_none()
}
fn allowed(name: &str, wallet_absent: bool, workspace_fixture: bool) -> bool {
    matches!(
        name,
        "orchestration.search_tools"
            | "orchestration.submit_plan"
            | "orchestration.submit_forecast"
            | "orchestration.complete_stage"
            | "orchestration.refine_stage"
            | "orchestration.recall"
    ) || (name == "contract.request_workflow" && wallet_absent && !workspace_fixture)
        || (workspace_fixture
            && matches!(
                name,
                "filesystem.list"
                    | "filesystem.find_paths"
                    | "filesystem.collect_evidence"
                    | "filesystem.inspect_image"
                    | "filesystem.read_text"
                    | "filesystem.stat"
                    | "filesystem.search"
                    | "filesystem.scan"
                    | "filesystem.create_directory"
                    | "filesystem.write_text"
                    | "filesystem.replace_text"
                    | "filesystem.write_delimited_table"
            ))
}
#[cfg(test)]
mod tests {
    #[test]
    fn only_proven_absence_can_reach_the_empty_wallet_fixture() {
        let mut state = ipc_types::PublicWalletState {
            wallet_id: None,
            address: None,
            network: None,
            availability: ipc_types::WalletAvailability::Unavailable,
        };
        assert!(super::no_wallet(&state));
        state.availability = ipc_types::WalletAvailability::Locked;
        assert!(!super::no_wallet(&state));
        state.availability = ipc_types::WalletAvailability::Ready;
        assert!(!super::no_wallet(&state));
        state.availability = ipc_types::WalletAvailability::Unavailable;
        state.wallet_id = Some(ipc_types::WalletId("fixture".into()));
        assert!(!super::no_wallet(&state));
        state.wallet_id = None;
        state.address = Some("0x1111111111111111111111111111111111111111".into());
        assert!(!super::no_wallet(&state));
    }

    use super::*;
    #[test]
    fn evaluation_scope_has_no_permissive_effect_or_namespace_override() {
        for name in [
            "contract.inspect",
            "contract.read",
            "wallet.request_transfer",
            "web.search",
            "web.retrieve",
            "filesystem.read_file",
            "filesystem.write_file",
            "computation.run",
            "orchestration.transform_artifact",
            "orchestration.future_effect",
        ] {
            assert!(!allowed(name, true, false));
            assert!(!allowed(name, false, true));
        }
        assert!(allowed("orchestration.search_tools", false, false));
        assert!(allowed("orchestration.submit_plan", false, false));
        assert!(allowed("contract.request_workflow", true, false));
        assert!(!allowed("contract.request_workflow", true, true));
        assert!(!allowed("contract.request_workflow", false, true));
        assert!(allowed("filesystem.write_delimited_table", false, true));
        assert!(!allowed("filesystem.write_delimited_table", false, false));
    }
}
