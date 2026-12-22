use std::collections::BTreeSet;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    PromptContent, PromptMessage, PromptRenderRequest, ReasoningStrength,
    qwen4::Qwen4WorkerError as Failure,
};

/// Typed Glimmer request built only from host-selected messages and local image bytes.
pub struct GlimmerChat {
    pub(super) request: Value,
    pub(super) tools: BTreeSet<String>,
    pub(super) limit: u32,
    pub(super) images: Vec<[u8; 32]>,
}

impl GlimmerChat {
    /// Renders a typed prompt and binds its exact managed images.
    ///
    /// # Errors
    /// Rejects an invalid output limit, missing, extra or oversized image input.
    pub fn new(
        prompt: &PromptRenderRequest,
        images: &[Vec<u8>],
        limit: u32,
    ) -> Result<Self, Failure> {
        if !(1..=super::OUTPUT_TOKENS).contains(&limit)
            || images.len() > 4
            || images.iter().map(Vec::len).sum::<usize>() > 25 * 1024 * 1024
        {
            return Err(Failure::InvalidAdmission);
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
                    PromptContent::Image if role == "user" => {
                        let image = remaining.next().ok_or(Failure::InvalidAdmission)?;
                        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", STANDARD.encode(image))}})
                    }
                    PromptContent::Image => return Err(Failure::InvalidAdmission),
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
            return Err(Failure::InvalidAdmission);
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
        let effort = match prompt.reasoning_strength {
            ReasoningStrength::Disabled | ReasoningStrength::Low => "low",
            ReasoningStrength::Medium => "medium",
            ReasoningStrength::High => "high",
        };
        Ok(Self {
            request: json!({
                "messages":messages,"tools":tools,"max_tokens":limit,
                "temperature":1.0,"top_p":0.95,"top_k":64,
                "chat_template_kwargs":{"reasoning_effort":effort,"current_date":prompt.current_date},
            }),
            tools: prompt.tools.iter().map(|tool| tool.name.clone()).collect(),
            limit,
            images: images
                .iter()
                .map(|image| Sha256::digest(image).into())
                .collect(),
        })
    }
}
