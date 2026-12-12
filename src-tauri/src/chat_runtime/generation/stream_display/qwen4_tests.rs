use std::{collections::BTreeMap, error::Error};

use app_core::AppCore;
use ipc_types::{
    Conversation, MessagePart, MessageRole, TaskActivity, TaskActivityKind, TaskActivityStatus,
    ToolCallId, ToolName, ToolOutcome, ToolRequest, ToolResult,
};
use model_runtime::{
    GenerationCompletion, ParsedToolCall,
    qwen4::{Qwen4Effort, Qwen4Finish, Qwen4StreamDecoder, Qwen4WorkerError, Qwen4WorkerEvent},
};

use crate::chat_tools::{ChatToolExchange, persist_tool_exchanges};

use super::*;

const NOW: &str = "2026-12-08T00:00:00Z";

struct Round {
    decoder: Qwen4StreamDecoder,
    transcript: Transcript,
}

struct Transcript {
    display: RoundStreamDisplay,
    sequence: u32,
    visible: Vec<GenerationEvent>,
    text: String,
    reasoning: String,
    calls: Vec<ParsedToolCall>,
    completed: Option<GenerationCompletion>,
}

impl Transcript {
    fn receive(&mut self, event: ModelGenerationEvent) {
        if let Some(display) = self.display.project(&event, &mut self.sequence) {
            self.visible.push(display);
        }
        match event {
            ModelGenerationEvent::ReasoningDelta { text } => self.reasoning.push_str(&text),
            ModelGenerationEvent::FinalContentDelta { text } => self.text.push_str(&text),
            ModelGenerationEvent::ToolCall { call } => self.calls.push(call),
            ModelGenerationEvent::Completed { reason } => self.completed = Some(reason),
            _ => {}
        }
    }
}

impl Round {
    fn new(effort: Qwen4Effort) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            decoder: Qwen4StreamDecoder::new("desktop", effort)
                .map_err(model_runtime::ModelOutputFailureKind::code)?,
            transcript: Transcript {
                display: RoundStreamDisplay::new(RequestId("desktop".into()), 0),
                sequence: 0,
                visible: Vec::new(),
                text: String::new(),
                reasoning: String::new(),
                calls: Vec::new(),
                completed: None,
            },
        })
    }

    fn token(&mut self, id: u32, piece: &str) {
        self.decoder.push(
            Qwen4WorkerEvent::Token {
                id,
                piece: piece.as_bytes(),
            },
            |event| self.transcript.receive(event),
        );
    }

    fn finish(&mut self) {
        self.decoder.finish(Qwen4Finish::EndOfGeneration, |event| {
            self.transcript.receive(event);
        });
    }
}

fn conversation(core: &AppCore) -> Result<Conversation, Box<dyn Error>> {
    let project = core.create_project("Qwen4 desktop fixture", NOW)?;
    let conversation = core.create_project_conversation(&project.id, NOW)?;
    Ok(core.append_user_message(
        &conversation.id,
        "Describe the fixture.".into(),
        Vec::new(),
        NOW,
    )?)
}

#[test]
fn qwen4_previews_arrive_in_order_and_only_the_canonical_answer_is_saved()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let core = AppCore::initialize(directory.path())?;
    let chat = conversation(&core)?;
    let mut round = Round::new(Qwen4Effort::High)?;
    round.token(1, "Private reasoning");
    round.token(248_069, "</think>");
    round.token(1, "First sentence.");
    assert!(
        matches!(round.transcript.visible.as_slice(), [GenerationEvent::TextPreviewDelta { sequence: 0, text, .. }] if text == "First sentence.")
    );
    round.token(1, " Second sentence.");
    assert!(round.transcript.text.is_empty());
    assert_eq!(
        core.conversation(&chat.id)?
            .ok_or("missing chat")?
            .messages
            .len(),
        1
    );
    round.finish();
    let transcript = round.transcript;
    assert_eq!(transcript.completed, Some(GenerationCompletion::Stop));
    assert!(matches!(transcript.visible.as_slice(), [
        GenerationEvent::TextPreviewDelta { sequence: 0, text: first, .. },
        GenerationEvent::TextPreviewDelta { sequence: 1, text: second, .. },
    ] if first == "First sentence." && second == " Second sentence."));
    let canonical = "First sentence. Second sentence.";
    assert_eq!(transcript.text, canonical);
    core.append_assistant_message(
        &chat.id,
        Some(transcript.reasoning),
        Vec::new(),
        transcript.text,
        NOW,
    )?;
    let persisted = core.conversation(&chat.id)?.ok_or("missing chat")?;
    assert_eq!(persisted.messages.len(), 2);
    assert_eq!(
        persisted.messages[1].parts,
        vec![
            MessagePart::Reasoning {
                text: "Private reasoning".into()
            },
            MessagePart::Text {
                text: canonical.into()
            },
        ]
    );
    Ok(())
}

#[test]
fn qwen4_tool_preamble_resets_display_and_replays_once_with_the_matched_result()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let core = AppCore::initialize(directory.path())?;
    let mut chat = conversation(&core)?;
    let mut round = Round::new(Qwen4Effort::Low)?;
    round.token(248_069, "</think>");
    round.token(1, "I will check.");
    round.token(248_058, "<tool_call>");
    round.token(1, "\n<function=filesystem.list>\n</function>\n");
    round.token(248_059, "</tool_call>");
    assert!(round.transcript.calls.is_empty());
    round.finish();
    let mut transcript = round.transcript;
    assert!(matches!(
        transcript.visible.as_slice(),
        [
            GenerationEvent::TextPreviewDelta { .. },
            GenerationEvent::TextPreviewReset { .. }
        ]
    ));
    assert_eq!(transcript.completed, Some(GenerationCompletion::Stop));
    let call = transcript.calls.pop().ok_or("expected tool call")?;
    assert_eq!(call.name, "filesystem.list");
    let call_id = ToolCallId(call.call_id);
    persist_tool_exchanges(
        &core,
        &RequestId("desktop".into()),
        &mut chat,
        &[],
        transcript.reasoning,
        transcript.text,
        vec![Ok(ChatToolExchange {
            request: ToolRequest {
                call_id: call_id.clone(),
                name: ToolName::FilesystemList,
                arguments: BTreeMap::new(),
            },
            result: ToolResult {
                call_id: call_id.clone(),
                outcome: ToolOutcome::Completed {
                    content: Vec::new(),
                },
            },
            activity: TaskActivity {
                id: "scope".into(),
                kind: TaskActivityKind::FileRead,
                title: "Fixture response".into(),
                detail: None,
                status: TaskActivityStatus::Completed,
            },
            workspace_grant_id: None,
            undo_changes: Vec::new(),
            inspected_asset_id: None,
            computation_reuse_digest: None,
        })],
        &[],
        "",
    )
    .map_err(|error| error.message)?;
    let persisted = core.conversation(&chat.id)?.ok_or("missing chat")?;
    assert_eq!(persisted.messages.len(), 3);
    assert_eq!(persisted.messages[1].role, MessageRole::Assistant);
    assert_eq!(persisted.messages[2].role, MessageRole::Tool);
    assert_eq!(
        persisted.messages[1]
            .parts
            .iter()
            .filter(|part| {
                matches!(part, MessagePart::Text { text } if text == "I will check.")
            })
            .count(),
        1
    );
    assert!(persisted.messages[2].parts.iter().any(|part| {
        matches!(part, MessagePart::ToolResult { result } if result.call_id == call_id)
    }));
    Ok(())
}

#[test]
fn qwen4_cancelled_or_failed_previews_emit_a_reset_without_canonical_content()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let core = AppCore::initialize(directory.path())?;
    let chat = conversation(&core)?;
    for error in [Qwen4WorkerError::Cancelled, Qwen4WorkerError::WorkerFailed] {
        let mut round = Round::new(Qwen4Effort::Low)?;
        round.token(248_069, "</think>");
        round.token(1, "Only a preview");
        round
            .decoder
            .transport_failed(error, |event| round.transcript.receive(event));
        round.finish();
        assert!(matches!(
            round.transcript.visible.as_slice(),
            [
                GenerationEvent::TextPreviewDelta { .. },
                GenerationEvent::TextPreviewReset { .. }
            ]
        ));
        assert!(round.transcript.text.is_empty());
        assert_eq!(round.transcript.completed, None);
        assert_eq!(
            core.conversation(&chat.id)?
                .ok_or("missing chat")?
                .messages
                .len(),
            1
        );
    }
    Ok(())
}
