//! Bounded classification of the pinned Qwen4 vocabulary's native token pieces.

mod tools;

use std::{collections::BTreeSet, str};

use crate::{
    GenerationCompletion, GenerationEvent, ModelOutputFailureKind as Failure, ParsedToolCall,
};

use super::{Qwen4Effort, Qwen4Finish, Qwen4WorkerError, Qwen4WorkerEvent, protocol::MAX_PIECE};

const FIRST_SPECIAL_ID: u32 = 248_044;
const TOOL_OPEN: u32 = 248_058;
const TOOL_CLOSE: u32 = 248_059;
const THINK_CLOSE: u32 = 248_069;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CALLS: usize = 64;
const MAX_TOOL_RECORD: usize = 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Channel {
    Thinking,
    Content,
    Tool,
    BetweenCalls,
    Closed,
}

/// One request's bounded Qwen4 assistant output. Tool calls require native EOS.
pub struct Qwen4StreamDecoder {
    scope: String,
    channel: Channel,
    output_started: bool,
    preview_visible: bool,
    source_bytes: usize,
    partial_utf8: Vec<u8>,
    content: String,
    tool: String,
    calls: Vec<ParsedToolCall>,
    fingerprints: BTreeSet<[u8; 32]>,
    structure: tools::StructureBudget,
}

impl Qwen4StreamDecoder {
    /// Whether the decoder has emitted its final event.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.channel == Channel::Closed
    }

    /// Starts in the channel established by the exact assistant generation prefix.
    ///
    /// # Errors
    /// Rejects malformed or oversized generation scopes.
    pub fn new(scope: &str, effort: Qwen4Effort) -> Result<Self, Failure> {
        if scope.is_empty()
            || scope.len() > 128
            || !scope
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
        {
            return Err(Failure::InvalidRequestScope);
        }
        Ok(Self {
            scope: scope.into(),
            channel: if effort == Qwen4Effort::Off {
                Channel::Content
            } else {
                Channel::Thinking
            },
            output_started: false,
            preview_visible: false,
            source_bytes: 0,
            partial_utf8: Vec::new(),
            content: String::new(),
            tool: String::new(),
            calls: Vec::new(),
            fingerprints: BTreeSet::new(),
            structure: tools::StructureBudget::default(),
        })
    }

    /// Whether the decoder has accumulated an incomplete native tool invocation.
    #[must_use]
    pub fn is_buffering_tool_call(&self) -> bool {
        self.channel == Channel::Tool && !self.tool.is_empty()
    }

    /// Classifies one validated worker event and emits bounded UTF-8 fragments.
    pub fn push(&mut self, event: Qwen4WorkerEvent<'_>, mut emit: impl FnMut(GenerationEvent)) {
        if self.channel == Channel::Closed {
            return;
        }
        let Qwen4WorkerEvent::Token { id, piece } = event else {
            return;
        };
        if !self.output_started {
            self.output_started = true;
            emit(GenerationEvent::OutputStarted);
        }
        if let Err(failure) = self.push_token(id, piece, &mut emit) {
            self.fail(failure, emit);
        }
    }

    fn push_token(
        &mut self,
        id: u32,
        piece: &[u8],
        emit: &mut impl FnMut(GenerationEvent),
    ) -> Result<(), Failure> {
        self.source_bytes = self.source_bytes.saturating_add(piece.len());
        if piece.len() > MAX_PIECE || self.source_bytes > MAX_SOURCE_BYTES {
            return Err(Failure::OutputLimit);
        }
        if id >= FIRST_SPECIAL_ID {
            if !self.partial_utf8.is_empty() {
                return Err(Failure::InvalidEncoding);
            }
            return self.control(id, piece, emit);
        }
        if self.partial_utf8.is_empty() {
            return self.decode(piece, emit);
        }
        let mut bytes = std::mem::take(&mut self.partial_utf8);
        bytes.extend_from_slice(piece);
        self.decode(&bytes, emit)
    }

    fn decode(
        &mut self,
        bytes: &[u8],
        emit: &mut impl FnMut(GenerationEvent),
    ) -> Result<(), Failure> {
        let complete = match str::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) if error.error_len().is_none() => {
                self.partial_utf8
                    .extend_from_slice(&bytes[error.valid_up_to()..]);
                str::from_utf8(&bytes[..error.valid_up_to()])
                    .map_err(|_| Failure::InvalidEncoding)?
            }
            Err(_) => return Err(Failure::InvalidEncoding),
        };
        self.text(complete, emit)
    }

    fn control(
        &mut self,
        id: u32,
        piece: &[u8],
        emit: &mut impl FnMut(GenerationEvent),
    ) -> Result<(), Failure> {
        match (self.channel, id, piece) {
            (Channel::Thinking, THINK_CLOSE, b"</think>") => self.channel = Channel::Content,
            (Channel::Content | Channel::BetweenCalls, TOOL_OPEN, b"<tool_call>") => {
                if self.calls.len() == MAX_CALLS {
                    return Err(Failure::ToolCallLimit);
                }
                self.reset_preview(emit);
                self.channel = Channel::Tool;
            }
            (Channel::Tool, TOOL_CLOSE, b"</tool_call>") => {
                let call = tools::parse(
                    &self.tool,
                    format!("qw4:{}:{}", self.scope, self.calls.len() + 1),
                    &mut self.structure,
                    &mut self.fingerprints,
                )?;
                self.tool.clear();
                self.calls.push(call);
                self.channel = Channel::BetweenCalls;
            }
            _ => return Err(Failure::InvalidProtocol),
        }
        Ok(())
    }

    fn text(&mut self, text: &str, emit: &mut impl FnMut(GenerationEvent)) -> Result<(), Failure> {
        match self.channel {
            Channel::Thinking => {
                deltas(text, |text| emit(GenerationEvent::ReasoningDelta { text }));
            }
            Channel::Content => {
                self.content.push_str(text);
                self.preview_visible |= !text.is_empty();
                deltas(text, |text| {
                    emit(GenerationEvent::ContentPreviewDelta { text });
                });
            }
            Channel::Tool => {
                if text.len() > MAX_TOOL_RECORD - self.tool.len() {
                    return Err(Failure::InputLimit);
                }
                self.tool.push_str(text);
            }
            Channel::BetweenCalls if text.trim().is_empty() => {}
            Channel::BetweenCalls | Channel::Closed => return Err(Failure::InvalidProtocol),
        }
        Ok(())
    }

    /// Completes or fails this request after the worker's explicit native terminal.
    pub fn finish(&mut self, finish: Qwen4Finish, mut emit: impl FnMut(GenerationEvent)) {
        if self.channel == Channel::Closed {
            return;
        }
        if !self.partial_utf8.is_empty() {
            self.fail(Failure::InvalidEncoding, emit);
            return;
        }
        let reason = match (self.channel, finish) {
            (Channel::Tool, _)
            | (Channel::Thinking, Qwen4Finish::EndOfGeneration)
            | (Channel::BetweenCalls, Qwen4Finish::OutputLimit) => {
                self.fail(Failure::UnexpectedEnd, emit);
                return;
            }
            (_, Qwen4Finish::EndOfGeneration) => GenerationCompletion::Stop,
            (_, Qwen4Finish::OutputLimit) => GenerationCompletion::Length,
        };
        self.channel = Channel::Closed;
        deltas(&self.content, |text| {
            emit(GenerationEvent::FinalContentDelta { text });
        });
        for call in self.calls.drain(..) {
            emit(GenerationEvent::ToolCall { call });
        }
        self.clear();
        emit(GenerationEvent::Completed { reason });
    }

    /// Marks an interrupted transport and discards provisional content and calls.
    pub fn transport_failed(
        &mut self,
        error: Qwen4WorkerError,
        mut emit: impl FnMut(GenerationEvent),
    ) {
        if self.channel == Channel::Closed {
            return;
        }
        if error == Qwen4WorkerError::Cancelled {
            self.close(&mut emit);
            emit(GenerationEvent::Cancelled);
            return;
        }
        let failure = match error {
            Qwen4WorkerError::Deadline => Failure::ProviderTimeout,
            Qwen4WorkerError::InvalidResponse => Failure::InvalidProviderResponse,
            Qwen4WorkerError::InvalidAdmission => Failure::ProviderRejected,
            Qwen4WorkerError::WorkerFailed => Failure::UnexpectedEnd,
            _ => Failure::ProviderUnavailable,
        };
        self.fail(failure, emit);
    }

    fn fail(&mut self, failure: Failure, mut emit: impl FnMut(GenerationEvent)) {
        self.close(&mut emit);
        emit(GenerationEvent::Failed { failure });
    }

    fn close(&mut self, emit: &mut impl FnMut(GenerationEvent)) {
        self.channel = Channel::Closed;
        self.reset_preview(emit);
        self.clear();
    }

    fn reset_preview(&mut self, emit: &mut impl FnMut(GenerationEvent)) {
        if std::mem::take(&mut self.preview_visible) {
            emit(GenerationEvent::ContentPreviewReset);
        }
    }

    fn clear(&mut self) {
        self.content = String::new();
        self.tool = String::new();
        self.partial_utf8.clear();
        self.calls.clear();
        self.fingerprints.clear();
    }
}

fn deltas(mut text: &str, mut emit: impl FnMut(String)) {
    while !text.is_empty() {
        let mut end = text.len().min(MAX_PIECE);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, remaining) = text.split_at(end);
        emit(chunk.into());
        text = remaining;
    }
}

#[cfg(test)]
mod tests;
