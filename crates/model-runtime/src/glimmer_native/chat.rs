use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{PromptContent, PromptMessage, PromptRenderRequest, ReasoningStrength};

use super::DescriptorChatProfile;

// The pinned Jinja template ends an assistant sample with this marker.
// <|end_message|> also separates reasoning and tool messages inside a sample.
const INKLING_END_SAMPLE: &str = "<|content_model_end_sampling|>";

/// A Glimmer prompt that the host can reject before contacting the worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GlimmerPromptError {
    /// The requested output limit is invalid.
    OutputLimit,
    /// The prompt exceeds Glimmer's image count or byte limit.
    ImageLimit,
    /// An image appears outside a user message or a tool result.
    ImageRole,
    /// The managed images do not match their placeholders.
    ImageBinding,
}

impl fmt::Display for GlimmerPromptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::OutputLimit => "The requested output exceeds the local model’s limits",
            Self::ImageLimit => "The conversation exceeds the local model’s image limits. Reduce the number or size of images",
            Self::ImageRole => "Images can appear in user messages and tool results",
            Self::ImageBinding => "The local model could not match the conversation’s images to its messages",
        })
    }
}

impl std::error::Error for GlimmerPromptError {}

/// Typed Glimmer request built only from host-selected messages and local image bytes.
pub struct GlimmerChat {
    pub(super) profile: DescriptorChatProfile,
    pub(super) request: Value,
    pub(super) tools: BTreeMap<String, BTreeSet<String>>,
    pub(super) limit: u32,
    pub(super) images: Vec<[u8; 32]>,
}

impl GlimmerChat {
    /// Renders a typed prompt and binds its exact managed images.
    ///
    /// # Errors
    /// Rejects invalid output limits, image roles, image bindings and oversized image input.
    pub fn new(
        profile: DescriptorChatProfile,
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        limit: u32,
    ) -> Result<Self, GlimmerPromptError> {
        if !(1..=super::OUTPUT_TOKENS).contains(&limit) {
            return Err(GlimmerPromptError::OutputLimit);
        }
        let max_images = match profile {
            DescriptorChatProfile::Glimmer => 4,
            DescriptorChatProfile::Inkling => 1,
        };
        if images.len() > max_images
            || images.iter().map(Vec::len).sum::<usize>() > 25 * 1024 * 1024
        {
            return Err(GlimmerPromptError::ImageLimit);
        }
        let mut remaining = images.iter();
        let mut messages = Vec::with_capacity(prompt.messages.len());
        for message in &prompt.messages {
            let (role, content) = match message {
                PromptMessage::System { content } => ("system", content),
                PromptMessage::User { content } => ("user", content),
                PromptMessage::Assistant { content, .. } => ("assistant", content),
                PromptMessage::Tool { content, .. } => ("tool", content),
            };
            let mut parts = Vec::with_capacity(content.len());
            for part in content {
                parts.push(match part {
                    PromptContent::Text(text) => json!({"type":"text","text":text}),
                    PromptContent::Json(value) => json!({"type":"text","text":value.to_string()}),
                    PromptContent::Image if matches!(role, "user" | "tool") => {
                        let image = remaining.next().ok_or(GlimmerPromptError::ImageBinding)?;
                        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", STANDARD.encode(image))}})
                    }
                    PromptContent::Image => return Err(GlimmerPromptError::ImageRole),
                });
            }
            let mut native = json!({"role": role, "content": parts});
            match message {
                PromptMessage::Assistant {
                    reasoning,
                    tool_calls,
                    ..
                } => {
                    if let Some(reasoning) = reasoning {
                        native["reasoning_content"] = json!(reasoning);
                    }
                    if !tool_calls.is_empty() {
                        native["tool_calls"] = json!(tool_calls.iter().map(|call| json!({
                            "id":call.call_id, "type":"function",
                            "function":{"name":call.name, "arguments":json!(call.arguments).to_string()},
                        })).collect::<Vec<_>>());
                    }
                }
                PromptMessage::Tool { call_id, .. } => native["tool_call_id"] = json!(call_id),
                _ => {}
            }
            messages.push(native);
        }
        if remaining.next().is_some() {
            return Err(GlimmerPromptError::ImageBinding);
        }
        let tools = prompt
            .tools
            .iter()
            .map(|tool| {
                json!({"type":"function","function":{
                    "name":tool.name,"description":tool.description,"parameters":tool.parameters,
                }})
            })
            .collect::<Vec<_>>();
        let mut request = json!({
            "messages":messages,"tools":tools,"max_tokens":limit,
            "temperature":1.0,
        });
        profile.apply_chat_policy(prompt, &mut request);
        Ok(Self {
            profile,
            request,
            tools: prompt
                .tools
                .iter()
                .map(|tool| {
                    (
                        tool.name.clone(),
                        match profile {
                            DescriptorChatProfile::Glimmer => {
                                nullable_digest_arguments(&tool.parameters)
                            }
                            DescriptorChatProfile::Inkling => BTreeSet::new(),
                        },
                    )
                })
                .collect(),
            limit,
            images: images
                .iter()
                .map(|image| Sha256::digest(image).into())
                .collect(),
        })
    }
}

impl DescriptorChatProfile {
    fn apply_chat_policy(self, prompt: &PromptRenderRequest, request: &mut Value) {
        let effort = match self {
            Self::Glimmer => {
                request["top_p"] = json!(0.95);
                request["top_k"] = json!(64);
                match prompt.reasoning_strength {
                    ReasoningStrength::Disabled | ReasoningStrength::Low => "low",
                    ReasoningStrength::Medium => "medium",
                    ReasoningStrength::High => "high",
                }
            }
            Self::Inkling => {
                request["top_p"] = json!(1.0);
                request["top_k"] = json!(50);
                request["min_p"] = json!(0.0);
                request["stop"] = json!([INKLING_END_SAMPLE]);
                match prompt.reasoning_strength {
                    ReasoningStrength::Disabled => "none",
                    ReasoningStrength::Low | ReasoningStrength::Medium => "low",
                    ReasoningStrength::High => "high",
                }
            }
        };
        request["chat_template_kwargs"] = json!({
            "reasoning_effort":effort,"current_date":prompt.current_date,
        });
    }
}

fn nullable_digest_arguments(parameters: &Value) -> BTreeSet<String> {
    let Some(properties) = parameters["properties"].as_object() else {
        return BTreeSet::new();
    };
    properties
        .iter()
        .filter(|(_, schema)| {
            let types = schema["type"].as_array().map(Vec::as_slice);
            matches!(types, Some([first, second])
                if matches!((first.as_str(), second.as_str()),
                    (Some("string"), Some("null")) | (Some("null"), Some("string"))))
                && schema["pattern"] == "^[0-9a-f]{64}$"
        })
        .map(|(name, _)| name.clone())
        .collect()
}
