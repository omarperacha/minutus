//! Pure production schema qualification before app setup. No execution owners,
//! wallet, endpoint, native window or signing capabilities are constructed here.
use super::{FORECAST_TOOL, PlanPolicy};
use std::{ffi::OsStr, process::ExitCode};

pub(crate) fn run() -> ExitCode {
    let mut arguments = std::env::args_os().skip(2);
    let expect_available = match (arguments.next().as_deref(), arguments.next()) {
        (None, None) => true,
        (Some(flag), None) if flag == OsStr::new("--expect-unavailable") => false,
        _ => {
            eprintln!("Usage: --qualify-contract-release [--expect-unavailable]");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = check(expect_available) {
        eprintln!("Contract release qualification failed: {error}");
        return ExitCode::FAILURE;
    }
    let status = if expect_available {
        "version 2 writes available after plan admission"
    } else {
        "writes unavailable without packaged helpers"
    };
    println!("contract release surface: {status}");
    ExitCode::SUCCESS
}

fn check(expect_available: bool) -> Result<(), String> {
    if crate::evm_approval::contracts::generic_available() != expect_available {
        return Err(
            "Packaged contract helper admission did not match expected availability".into(),
        );
    }
    let catalogue = crate::chat_tools::chat_tool_definitions(&[]).map_err(|error| error.message)?;
    let workflow = catalogue
        .iter()
        .find(|tool| tool.name == "contract.request_workflow");
    if workflow.is_some() != expect_available {
        return Err("The release catalogue did not match expected workflow availability".into());
    }
    if let Some(tool) = workflow
        && tool.parameters.pointer("/properties/contractVersion/const")
            != Some(&serde_json::json!(2))
    {
        return Err("The release catalogue omitted the version 2 workflow schema".into());
    }
    let startup = PlanPolicy::default().tools(&catalogue);
    if startup
        .iter()
        .any(|tool| tool.name == "contract.request_workflow")
    {
        return Err("The release startup schema advertised contract workflows".into());
    }
    let forecast = catalogue
        .iter()
        .find(|tool| tool.name == FORECAST_TOOL)
        .ok_or("The release catalogue omitted its forecast schema")?;
    let routes = forecast
        .parameters
        .pointer("/properties/entries/items/properties/routes/items/oneOf")
        .and_then(serde_json::Value::as_array)
        .ok_or("The release forecast omitted its closed operation routes")?;
    let forecast_advertises_workflow = routes.iter().any(|route| {
        route.pointer("/properties/operation/const")
            == Some(&serde_json::json!("contract.request_workflow"))
    });
    if forecast_advertises_workflow != expect_available {
        return Err("The release forecast did not match expected workflow availability".into());
    }
    Ok(())
}
