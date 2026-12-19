//! Native approval and execution boundary for the qualified published PDF workflow.

use std::{collections::BTreeSet, fs, path::Path};

use filesystem_tools::WorkspaceDirectory;
use ipc_types::{IpcError, IpcErrorCode, ProjectId, WorkspaceGrantId};
use serde_json::{Value, json};
use worker_transport::{PythonMode, packaged_python_available, run_packaged_python};

use crate::AppCore;

use super::{ActiveSkill, PythonSkillInputReview};

const PDF_REVISION: &str = "b4a8d907e3d52cec430ee667318974bc5b5716ccb899b6c94e1c9e97b9619778";
const FIRST_SCRIPT: &str = "scripts/check_fillable_fields.py";
const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

/// The exact PDF input and field data for a single native confirmation.
pub struct SkillPdfReview<'a> {
    input: PythonSkillInputReview<'a>,
    fields: String,
}

impl SkillPdfReview<'_> {
    /// The exact fields displayed and subsequently passed to the script.
    #[must_use]
    pub fn fields(&self) -> &str {
        &self.fields
    }
}

impl AppCore {
    /// Whether this skill is the exact published PDF snapshot with a packaged worker.
    #[must_use]
    pub fn can_fill_skill_pdf(&self, active: &ActiveSkill) -> bool {
        active.revision() == PDF_REVISION && packaged_python_available()
    }

    /// Prepares the immutable input and values for a native PDF execution review.
    ///
    /// # Errors
    /// Rejects unsupported skill revisions, invalid fields and files outside the active grant.
    #[allow(clippy::too_many_arguments)]
    pub fn review_skill_pdf<'a>(
        &self,
        active: &'a ActiveSkill,
        project: &ProjectId,
        grant: &WorkspaceGrantId,
        resolved_root: &Path,
        input: &str,
        fields: &Value,
    ) -> Result<SkillPdfReview<'a>, IpcError> {
        if !self.can_fill_skill_pdf(active) {
            return Err(unavailable());
        }
        let fields = qualified_fields(fields)?;
        let script = self.prepare_python_skill_script(active, FIRST_SCRIPT, &[])?;
        let input =
            self.review_python_skill_inputs(script, project, grant, resolved_root, &[input])?;
        Ok(SkillPdfReview { input, fields })
    }

    /// Consumes one approved review and returns the validated scratch artifact by value.
    /// The native caller should invoke this only after affirmative user confirmation.
    ///
    /// # Errors
    /// Rejects revoked grants, cancellations, unavailable toolchains and invalid results.
    pub fn fill_confirmed_skill_pdf(
        &self,
        review: SkillPdfReview<'_>,
    ) -> Result<Vec<u8>, IpcError> {
        let activity = self.skill_execution_activity(review.input.script().skill())?;
        let staged = self.stage_confirmed_python_skill_inputs(review.input)?;
        let root = staged.root();
        fs::create_dir(root.join("outputs/original")).map_err(|_| IpcError::internal())?;
        fs::create_dir(root.join("outputs/filled")).map_err(|_| IpcError::internal())?;
        fs::write(root.join("support/values.json"), review.fields)
            .map_err(|_| IpcError::internal())?;
        let steps: &[(&str, &str, PythonMode, &[&str])] = &[
            (
                "check whether the PDF is fillable",
                FIRST_SCRIPT,
                PythonMode::Script,
                &["inputs/1"],
            ),
            (
                "extract the form fields",
                "scripts/extract_form_field_info.py",
                PythonMode::Script,
                &["inputs/1", "outputs/fields.json"],
            ),
            (
                "render the source PDF",
                "scripts/convert_pdf_to_images.py",
                PythonMode::PdfRender,
                &["inputs/1", "outputs/original"],
            ),
            (
                "fill the PDF form",
                "scripts/fill_fillable_fields.py",
                PythonMode::Script,
                &["inputs/1", "support/values.json", "outputs/filled.pdf"],
            ),
            (
                "render the filled copy",
                "scripts/convert_pdf_to_images.py",
                PythonMode::PdfRender,
                &["outputs/filled.pdf", "outputs/filled"],
            ),
        ];
        for &(phase, path, mode, arguments) in steps {
            self.validate_staged_python_skill(&staged)?;
            let arguments = arguments
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            let script =
                self.prepare_python_skill_script(staged.script().skill(), path, &arguments)?;
            let result = run_packaged_python(
                mode,
                root,
                &format!("skill/{}", script.relative_path()),
                script.arguments(),
                activity.cancellation_flag(),
            );
            match result {
                Ok(0) => (),
                Ok(78) | Err(worker_transport::Error::Unavailable) => return Err(unavailable()),
                Err(worker_transport::Error::Cancelled) => {
                    return Err(IpcError::invalid_request("PDF execution was cancelled"));
                }
                _ => {
                    return Err(IpcError::invalid_request(format!(
                        "The isolated PDF worker could not {phase}"
                    )));
                }
            }
        }
        self.validate_staged_python_skill(&staged)?;
        let workspace = WorkspaceDirectory::open(root).map_err(|_| IpcError::internal())?;
        let artifact =
            filesystem_tools::read_bytes(&workspace, "outputs/filled.pdf", MAX_ARTIFACT_BYTES)
                .map_err(|_| {
                    IpcError::invalid_request("The PDF worker did not return a bounded artifact")
                })?;
        if !artifact.bytes.starts_with(b"%PDF-") {
            return Err(IpcError::invalid_request(
                "The PDF worker returned an invalid artifact",
            ));
        }
        Ok(artifact.bytes)
    }
}

fn qualified_fields(fields: &Value) -> Result<String, IpcError> {
    let invalid = || {
        IpcError::invalid_request(
            "Supply 1–16 distinct field IDs with a page from 1–4 and a text value of up to 256 bytes",
        )
    };
    let entries = fields
        .as_array()
        .filter(|values| (1..=16).contains(&values.len()))
        .ok_or_else(invalid)?;
    let mut unique = BTreeSet::new();
    let mut normalized = Vec::with_capacity(entries.len());
    for entry in entries {
        let object = entry
            .as_object()
            .filter(|object| object.len() == 3)
            .ok_or_else(invalid)?;
        let field = object
            .get("fieldId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
            .ok_or_else(invalid)?;
        let page = object
            .get("page")
            .and_then(Value::as_u64)
            .filter(|page| (1..=4).contains(page))
            .ok_or_else(invalid)?;
        let value = object
            .get("value")
            .and_then(Value::as_str)
            .filter(|value| value.len() <= 256 && !value.chars().any(char::is_control))
            .ok_or_else(invalid)?;
        if !unique.insert((field, page)) {
            return Err(invalid());
        }
        normalized.push(json!({"field_id": field, "page": page, "value": value}));
    }
    serde_json::to_string(&normalized).map_err(|_| IpcError::internal())
}

fn unavailable() -> IpcError {
    IpcError {
        code: IpcErrorCode::Unsupported,
        message: "PDF execution requires the exact qualified PDF skill and a packaged local Python worker with its approved dependencies".into(),
        retryable: false,
    }
}
