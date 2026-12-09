use std::io::{self, Write};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::Qwen4WorkerError as Failure;
use crate::{
    PromptContent, PromptMessage, PromptRenderRequest, PromptToolCall, ReasoningStrength,
    inference::validate_normalized_image_bytes,
};

const MAX_PROMPT_BYTES: usize = 16 * 1024 * 1024;

/// Qwen4's native effort controls. Product effort selection is owned by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Qwen4Effort {
    /// Prefill an empty reasoning block.
    Off,
    /// Use native low effort.
    Low,
    /// Use native high effort.
    High,
    /// Use native extra-high effort.
    Xhigh,
}

impl Qwen4Effort {
    /// Maps the host's latency, balanced and deep settings to native effort.
    #[must_use]
    pub const fn for_strength(strength: ReasoningStrength) -> Self {
        match strength {
            ReasoningStrength::Disabled | ReasoningStrength::Low => Self::Low,
            ReasoningStrength::Medium => Self::High,
            ReasoningStrength::High => Self::Xhigh,
        }
    }
}

/// Ordered structured chat and the normalised PNGs for its image markers.
pub struct Qwen4Chat<'a> {
    pub(super) json: Vec<u8>,
    pub(super) images: &'a [Vec<u8>],
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content<'a> {
    Text { text: &'a str },
    Image,
    Json { value: &'a Value },
}

fn content_parts(parts: &[PromptContent]) -> Vec<Content<'_>> {
    parts
        .iter()
        .map(|part| match part {
            PromptContent::Text(text) => Content::Text { text },
            PromptContent::Image => Content::Image,
            PromptContent::Json(value) => Content::Json { value },
        })
        .collect()
}

#[derive(Serialize)]
struct Call<'a> {
    id: &'a str,
    function: CallFunction<'a>,
}

#[derive(Serialize)]
struct CallFunction<'a> {
    name: &'a str,
    arguments: &'a std::collections::BTreeMap<String, Value>,
}

impl<'a> From<&'a PromptToolCall> for Call<'a> {
    fn from(call: &'a PromptToolCall) -> Self {
        Self {
            id: &call.call_id,
            function: CallFunction {
                name: &call.name,
                arguments: &call.arguments,
            },
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
enum Message<'a> {
    System {
        content: Vec<Content<'a>>,
    },
    User {
        content: Vec<Content<'a>>,
    },
    Assistant {
        reasoning_content: Option<&'a str>,
        content: Vec<Content<'a>>,
        tool_calls: Vec<Call<'a>>,
    },
    Tool {
        tool_call_id: &'a str,
        content: Vec<Content<'a>>,
    },
}

impl<'a> From<&'a PromptMessage> for Message<'a> {
    fn from(message: &'a PromptMessage) -> Self {
        match message {
            PromptMessage::System { content } => Self::System {
                content: content_parts(content),
            },
            PromptMessage::User { content } => Self::User {
                content: content_parts(content),
            },
            PromptMessage::Assistant {
                reasoning,
                content,
                tool_calls,
            } => Self::Assistant {
                reasoning_content: reasoning.as_deref(),
                content: content_parts(content),
                tool_calls: tool_calls.iter().map(Call::from).collect(),
            },
            PromptMessage::Tool { call_id, content } => Self::Tool {
                tool_call_id: call_id,
                content: content_parts(content),
            },
        }
    }
}

impl Message<'_> {
    fn images(&self) -> usize {
        let (Self::System { content }
        | Self::User { content }
        | Self::Assistant { content, .. }
        | Self::Tool { content, .. }) = self;
        content
            .iter()
            .filter(|part| matches!(part, Content::Image))
            .count()
    }
}

#[derive(Serialize)]
struct Function<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Tool<'a> {
    Function { function: Function<'a> },
}

#[derive(Serialize)]
struct Request<'a> {
    messages: Vec<Message<'a>>,
    tools: Vec<Tool<'a>>,
    reasoning_effort: Qwen4Effort,
    add_generation_prompt: bool,
}

struct PromptBytes(Vec<u8>);

impl Write for PromptBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_PROMPT_BYTES - self.0.len() {
            return Err(io::Error::other("Qwen4 prompt exceeds the wire limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> Qwen4Chat<'a> {
    /// Serialises the actual chat history, tool schemas and image positions for the native worker.
    ///
    /// # Errors
    /// Rejects missing generation prefixes, unmatched or invalid images and oversized prompts.
    pub fn new(
        request: &PromptRenderRequest,
        effort: Qwen4Effort,
        images: &'a [Vec<u8>],
    ) -> Result<Self, Failure> {
        validate_normalized_image_bytes(images).map_err(|_| Failure::InvalidAdmission)?;
        let messages: Vec<_> = request.messages.iter().map(Message::from).collect();
        if !request.add_generation_prompt
            || messages.is_empty()
            || messages.iter().map(Message::images).sum::<usize>() != images.len()
        {
            return Err(Failure::InvalidAdmission);
        }
        let tools = request
            .tools
            .iter()
            .map(|tool| Tool::Function {
                function: Function {
                    name: &tool.name,
                    description: &tool.description,
                    parameters: &tool.parameters,
                },
            })
            .collect();
        let request = Request {
            messages,
            tools,
            reasoning_effort: effort,
            add_generation_prompt: true,
        };
        let mut json = PromptBytes(Vec::new());
        serde_json::to_writer(&mut json, &request).map_err(|_| Failure::InvalidAdmission)?;
        Ok(Self {
            json: json.0,
            images,
        })
    }

    /// Digest of the exact wire representation and ordered image bytes.
    #[must_use]
    pub fn input_digest(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        for bytes in
            std::iter::once(self.json.as_slice()).chain(self.images.iter().map(Vec::as_slice))
        {
            digest.update(bytes.len().to_le_bytes());
            digest.update(bytes);
        }
        digest.finalize().into()
    }
}
