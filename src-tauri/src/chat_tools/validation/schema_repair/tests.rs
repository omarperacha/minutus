use std::collections::BTreeMap;

use super::*;
use crate::chat_tools::{
    ChatToolWorkspace, chat_tool_definitions, validation::validated_chat_tool_request,
};

#[test]
fn evidence_repair_uses_the_selected_operation_and_preserves_selector_alternatives()
-> Result<(), IpcError> {
    let workspaces = [ChatToolWorkspace {
        alias: "primary".to_owned(),
        display_name: "Wiki".to_owned(),
        grant_id: ipc_types::WorkspaceGrantId("wiki".to_owned()),
        permission_level: ipc_types::WorkspacePermissionLevel::ReadOnly,
    }];
    let catalogue = chat_tool_definitions(&workspaces)?;
    let mut call = ParsedToolCall {
        call_id: "wiki-evidence".to_owned(),
        recipient: "filesystem.collect_evidence".to_owned(),
        name: "filesystem.collect_evidence".to_owned(),
        arguments: BTreeMap::from([
            ("workspace".to_owned(), serde_json::json!("primary")),
            (
                "items".to_owned(),
                serde_json::json!([
                    {"id":"readme","requirement":"Read the guide","operation":"load_exact_text_semantic","path":"wiki/README.md","maxDepth":2},
                    {"id":"source","requirement":"Find notes","operation":"find_matches","path":"wiki/source","extensions":["md"]},
                ]),
            ),
        ]),
    };
    let base = validated_chat_tool_request(&call, &workspaces)
        .err()
        .ok_or_else(IpcError::internal)?;
    let repair = exact_argument_repair_error(&call, &catalogue, &base);
    assert!(repair.message.contains("`$.items[0].maxDepth`"));
    assert!(repair.message.contains("no additional field"));
    assert!(!repair.message.contains("nameContains"));

    let items = call
        .arguments
        .get_mut("items")
        .ok_or_else(IpcError::internal)?;
    items[0]
        .as_object_mut()
        .ok_or_else(IpcError::internal)?
        .remove("maxDepth");
    assert!(validated_chat_tool_request(&call, &workspaces).is_ok());
    call.arguments
        .get_mut("items")
        .ok_or_else(IpcError::internal)?[1]["extensions"] = serde_json::json!([]);

    let base = validated_chat_tool_request(&call, &workspaces)
        .err()
        .ok_or_else(IpcError::internal)?;
    let repair = exact_argument_repair_error(&call, &catalogue, &base);
    assert!(repair.message.contains("`$.items[1]`"));
    assert!(repair.message.contains("at least one alternative"));
    assert!(
        repair
            .message
            .contains("must include a non-empty nameContains or at least one extension")
    );
    assert!(
        !repair
            .message
            .contains("`$.items[1].nameContains`; expected a required field")
    );
    Ok(())
}

#[test]
fn computation_output_repair_exposes_all_nested_requirements_without_changing_source()
-> Result<(), IpcError> {
    let catalogue = chat_tool_definitions(&[])?;
    let source = "export default function compute(zeta) { return [4, 6].length; }";
    let mut call = ParsedToolCall {
        call_id: "output-repair".to_owned(),
        recipient: "computation.run".to_owned(),
        name: "computation.run".to_owned(),
        arguments: BTreeMap::from([
            ("source".to_owned(), serde_json::json!(source)),
            ("output".to_owned(), serde_json::json!({"kind": "number"})),
        ]),
    };
    let original = call.arguments.clone();
    let error = validated_chat_tool_request(&call, &[])
        .err()
        .ok_or_else(IpcError::internal)?;
    let repair = exact_argument_repair_error(&call, &catalogue, &error);
    assert!(repair.message.contains("$.output.maxBytes"));
    assert!(repair.message.contains("\"enum\":[\"text\",\"json\"]"));
    assert!(
        repair
            .message
            .contains("\"required\":[\"kind\",\"maxBytes\",\"maxItems\"]")
    );
    assert_eq!(call.arguments, original);

    call.arguments.insert(
        "output".to_owned(),
        serde_json::json!({"kind":"json", "maxBytes":128, "maxItems":1}),
    );
    assert!(validated_chat_tool_request(&call, &[]).is_ok());
    assert_eq!(call.arguments["source"], source);
    Ok(())
}
