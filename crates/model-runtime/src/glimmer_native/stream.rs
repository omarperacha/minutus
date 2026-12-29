use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::Value;

use crate::{
    GenerationCompletion, GenerationEvent, GenerationMetrics, ParsedToolCall,
    qwen4::{InklingResponseFailure as InklingFailure, Qwen4WorkerError as Failure},
};

use super::{DescriptorChatProfile, GlimmerDraftUsage};

const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOOL_CALLS: u64 = 32;

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub(super) struct Decoder {
    profile: DescriptorChatProfile,
    cached_prefix_limit: u64,
    started: bool,
    content: String,
    bytes: usize,
    calls: BTreeMap<u64, Call>,
    finish: Option<String>,
    metrics: Option<GenerationMetrics>,
    draft: GlimmerDraftUsage,
}

impl Decoder {
    pub(super) fn new(profile: DescriptorChatProfile, cached_prefix_limit: u64) -> Self {
        Self {
            profile,
            cached_prefix_limit,
            ..Self::default()
        }
    }

    pub(super) fn push(
        &mut self,
        chunk: &Value,
        mut emit: impl FnMut(GenerationEvent),
    ) -> Result<(), Failure> {
        self.bytes = self.bytes.saturating_add(chunk.to_string().len());
        if self.bytes > MAX_OUTPUT_BYTES {
            return Err(response_failure(
                self.profile,
                InklingFailure::OutputTooLarge,
            ));
        }
        if chunk.get("error").is_some() {
            return Err(response_failure(
                self.profile,
                InklingFailure::WorkerErrorFrame,
            ));
        }
        if !self.started {
            self.started = true;
            emit(GenerationEvent::OutputStarted);
        }
        if let Some(usage) = chunk.get("usage").filter(|value| value.is_object()) {
            let metrics = self.metrics.get_or_insert_with(GenerationMetrics::default);
            metrics.prompt_tokens = usage["prompt_tokens"].as_u64().or(metrics.prompt_tokens);
            metrics.generated_tokens = usage["completion_tokens"]
                .as_u64()
                .or(metrics.generated_tokens);
        }
        if let Some(timings) = chunk.get("timings").filter(|value| value.is_object()) {
            let metrics = self.metrics.get_or_insert_with(GenerationMetrics::default);
            metrics.cached_prompt_tokens =
                timings["cache_n"].as_u64().or(metrics.cached_prompt_tokens);
            metrics.prompt_evaluation_ns =
                milliseconds_as_ns(&timings["prompt_ms"]).or(metrics.prompt_evaluation_ns);
            metrics.generation_ns =
                milliseconds_as_ns(&timings["predicted_ms"]).or(metrics.generation_ns);
        }
        if let (Some(proposed), Some(accepted)) = (
            chunk["timings"]["draft_n"].as_u64(),
            chunk["timings"]["draft_n_accepted"].as_u64(),
        ) {
            if accepted > proposed
                || (self.profile == DescriptorChatProfile::Inkling && proposed != 0)
            {
                return Err(response_failure(
                    self.profile,
                    InklingFailure::UnexpectedDraftUsage,
                ));
            }
            self.draft = GlimmerDraftUsage { proposed, accepted };
        }
        let choices = chunk["choices"]
            .as_array()
            .ok_or_else(|| response_failure(self.profile, InklingFailure::InvalidDelta))?;
        let choice = match choices.as_slice() {
            [] => return Ok(()),
            [choice] if choice["index"] == 0 && self.finish.is_none() => choice,
            _ => return Err(response_failure(self.profile, InklingFailure::InvalidDelta)),
        };
        let delta = &choice["delta"];
        if self.profile == DescriptorChatProfile::Inkling {
            validate_inkling_delta(choice, delta)?;
        }
        if let Some(reasoning) = delta["reasoning_content"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            emit(GenerationEvent::ReasoningDelta {
                text: reasoning.to_owned(),
            });
        }
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            self.content.push_str(text);
            emit(GenerationEvent::ContentPreviewDelta {
                text: text.to_owned(),
            });
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"]
                    .as_u64()
                    .filter(|index| *index < MAX_TOOL_CALLS)
                    .ok_or_else(|| {
                        response_failure(self.profile, InklingFailure::InvalidToolSequence)
                    })?;
                let entry = self.calls.entry(index).or_default();
                entry.id.push_str(call["id"].as_str().unwrap_or_default());
                entry
                    .name
                    .push_str(call["function"]["name"].as_str().unwrap_or_default());
                entry
                    .arguments
                    .push_str(call["function"]["arguments"].as_str().unwrap_or_default());
            }
        }
        if let Some(finish) = choice["finish_reason"].as_str() {
            self.finish = Some(finish.into());
        }
        Ok(())
    }

    #[cfg(test)]
    fn finish_with_limit(
        self,
        tools: &BTreeMap<String, BTreeSet<String>>,
        limit: u32,
        emit: impl FnMut(GenerationEvent),
    ) -> Result<GlimmerDraftUsage, Failure> {
        self.finish(tools, limit, emit, |_| {})
    }

    pub(super) fn finish(
        self,
        tools: &BTreeMap<String, BTreeSet<String>>,
        limit: u32,
        mut emit: impl FnMut(GenerationEvent),
        mut rejected_tool: impl FnMut(Option<&str>),
    ) -> Result<GlimmerDraftUsage, Failure> {
        if self.profile == DescriptorChatProfile::Inkling {
            self.validate_inkling_finish(limit)?;
        }
        let reason = match (self.finish.as_deref(), self.calls.is_empty()) {
            (Some("stop" | "tool_calls"), _) => GenerationCompletion::Stop,
            (Some("length"), true) => GenerationCompletion::Length,
            _ => return Err(Failure::InvalidResponse),
        };
        if self.finish.as_deref() == Some("tool_calls") && self.calls.is_empty() {
            return Err(Failure::InvalidResponse);
        }
        let mut seen = BTreeSet::new();
        let calls = self
            .calls
            .into_values()
            .map(|call| {
                let Some(nullable_digests) = tools.get(&call.name) else {
                    if self.profile == DescriptorChatProfile::Inkling {
                        rejected_tool(diagnostic_tool_identifier(&call.name));
                    }
                    return Err(response_failure(self.profile, InklingFailure::UnknownTool));
                };
                if call.id.is_empty()
                    || call.id.len() > 128
                    || !call
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                    || !seen.insert(call.id.clone())
                {
                    return Err(response_failure(
                        self.profile,
                        InklingFailure::InvalidToolId,
                    ));
                }
                let mut arguments: BTreeMap<String, Value> = serde_json::from_str(&call.arguments)
                    .map_err(|_| {
                        response_failure(self.profile, InklingFailure::InvalidToolArguments)
                    })?;
                // ATEM's native parser reads nullable strings as raw text. A digest schema
                // excludes the literal string "null", so this wire value is unambiguous.
                for name in nullable_digests {
                    if let Some(value) = arguments.get_mut(name)
                        && value.as_str() == Some("null")
                    {
                        *value = Value::Null;
                    }
                }
                Ok(ParsedToolCall {
                    call_id: call.id,
                    recipient: call.name.clone(),
                    name: call.name,
                    arguments,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        if !self.content.is_empty() {
            emit(GenerationEvent::ContentPreviewReset);
            if calls.is_empty() {
                emit(GenerationEvent::FinalContentDelta { text: self.content });
            }
        }
        for call in calls {
            emit(GenerationEvent::ToolCall { call });
        }
        if let Some(metrics) = self.metrics {
            emit(GenerationEvent::Metrics { metrics });
        }
        emit(GenerationEvent::Completed { reason });
        Ok(self.draft)
    }

    fn validate_inkling_finish(&self, limit: u32) -> Result<(), Failure> {
        if !matches!(
            (self.finish.as_deref(), self.calls.is_empty()),
            (Some("stop" | "length"), true) | (Some("tool_calls"), false)
        ) {
            return Err(Failure::InklingResponse(
                InklingFailure::InvalidFinishReason,
            ));
        }
        let metrics = self
            .metrics
            .as_ref()
            .ok_or(Failure::InklingResponse(InklingFailure::InvalidUsage))?;
        if metrics
            .generated_tokens
            .is_none_or(|tokens| tokens > u64::from(limit))
        {
            return Err(Failure::InklingResponse(InklingFailure::InvalidUsage));
        }
        if metrics
            .cached_prompt_tokens
            .is_none_or(|tokens| tokens > self.cached_prefix_limit)
        {
            return Err(Failure::InklingResponse(InklingFailure::InvalidCacheUsage));
        }
        if self.draft != GlimmerDraftUsage::default() {
            return Err(Failure::InklingResponse(
                InklingFailure::UnexpectedDraftUsage,
            ));
        }
        if !self.calls.keys().copied().eq(0..self.calls.len() as u64) {
            return Err(Failure::InklingResponse(
                InklingFailure::InvalidToolSequence,
            ));
        }
        Ok(())
    }
}

fn diagnostic_tool_identifier(name: &str) -> Option<&str> {
    (name.len() <= 96
        && name.contains('.')
        && name.split('.').all(|segment| {
            segment
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }))
    .then_some(name)
}

fn response_failure(profile: DescriptorChatProfile, reason: InklingFailure) -> Failure {
    match profile {
        DescriptorChatProfile::Inkling => Failure::InklingResponse(reason),
        DescriptorChatProfile::Glimmer => Failure::InvalidResponse,
    }
}

fn validate_inkling_delta(choice: &Value, delta: &Value) -> Result<(), Failure> {
    fn invalid_text(value: &Value) -> bool {
        !value.is_null() && !value.is_string()
    }

    if !delta.is_object()
        || invalid_text(&choice["finish_reason"])
        || invalid_text(&delta["content"])
        || invalid_text(&delta["reasoning_content"])
        || (delta.get("role").is_some() && delta["role"] != "assistant")
    {
        return Err(Failure::InklingResponse(InklingFailure::InvalidDelta));
    }
    if let Some(calls) = delta.get("tool_calls") {
        for call in calls
            .as_array()
            .ok_or(Failure::InklingResponse(InklingFailure::InvalidDelta))?
        {
            let function = &call["function"];
            if !function.is_object()
                || invalid_text(&call["id"])
                || (call.get("type").is_some() && call["type"] != "function")
                || invalid_text(&function["name"])
                || invalid_text(&function["arguments"])
            {
                return Err(Failure::InklingResponse(InklingFailure::InvalidDelta));
            }
        }
    }
    Ok(())
}

fn milliseconds_as_ns(value: &Value) -> Option<u64> {
    let duration = Duration::try_from_secs_f64(value.as_f64()? / 1_000.0).ok()?;
    duration.as_nanos().try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inkling_reports_only_bounded_unknown_identifiers_without_dispatch() -> Result<(), Failure> {
        for (name, expected) in [
            ("filesystem.unavailable", Some("filesystem.unavailable")),
            ("filesystem./private/notes", None),
            ("model output", None),
        ] {
            let mut decoder = Decoder::new(DescriptorChatProfile::Inkling, 0);
            for chunk in [
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_fixture",
                    "function":{"name":name,"arguments":"{}"}}]}}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
                json!({"choices":[],"usage":{"completion_tokens":8},"timings":{"cache_n":0}}),
            ] {
                decoder.push(&chunk, |_| {})?;
            }
            let mut rejected = Vec::new();
            let mut emitted = Vec::new();
            let result = decoder.finish(
                &BTreeMap::new(),
                8,
                |event| emitted.push(event),
                |tool| rejected.push(tool.map(str::to_owned)),
            );
            assert_eq!(
                result,
                Err(Failure::InklingResponse(InklingFailure::UnknownTool))
            );
            assert_eq!(rejected, [expected.map(str::to_owned)]);
            assert!(emitted.is_empty());
        }
        Ok(())
    }

    #[test]
    fn inkling_rejects_malformed_or_unbounded_batches_before_dispatch() -> Result<(), Failure> {
        let tools = BTreeMap::from([("lookup_fixture".into(), BTreeSet::new())]);
        for (index, name, arguments, reason, count, cache, failure) in [
            (
                0,
                "lookup_fixture",
                "{",
                "tool_calls",
                10,
                0,
                InklingFailure::InvalidToolArguments,
            ),
            (
                0,
                "unknown",
                "{}",
                "tool_calls",
                10,
                0,
                InklingFailure::UnknownTool,
            ),
            (
                1,
                "lookup_fixture",
                "{}",
                "tool_calls",
                10,
                0,
                InklingFailure::InvalidToolSequence,
            ),
            (
                0,
                "lookup_fixture",
                "{}",
                "stop",
                10,
                0,
                InklingFailure::InvalidFinishReason,
            ),
            (
                0,
                "lookup_fixture",
                "{}",
                "length",
                10,
                0,
                InklingFailure::InvalidFinishReason,
            ),
            (
                0,
                "lookup_fixture",
                "{}",
                "tool_calls",
                33,
                0,
                InklingFailure::InvalidUsage,
            ),
            (
                0,
                "lookup_fixture",
                "{}",
                "tool_calls",
                10,
                1,
                InklingFailure::InvalidCacheUsage,
            ),
        ] {
            let mut decoder = Decoder::new(DescriptorChatProfile::Inkling, 0);
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":index,"id":"call_fixture","type":"function",
                    "function":{"name":name,"arguments":arguments}
                }]}}]}),
                |_| {},
            )?;
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}),
                |_| {},
            )?;
            decoder.push(
                &json!({"choices":[],"usage":{"completion_tokens":count},
                "timings":{"cache_n":cache}}),
                |_| {},
            )?;
            let mut events = Vec::new();
            assert_eq!(
                decoder.finish_with_limit(&tools, 32, |event| events.push(event)),
                Err(Failure::InklingResponse(failure))
            );
            assert!(events.is_empty());
        }
        Ok(())
    }

    #[test]
    fn inkling_rejects_malformed_or_oversized_stream_chunks() {
        let mut decoder = Decoder::new(DescriptorChatProfile::Inkling, 0);
        assert_eq!(
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{"tool_calls":{}}}]}),
                |_| {}
            ),
            Err(Failure::InklingResponse(InklingFailure::InvalidDelta))
        );
        let oversized = "x".repeat(MAX_OUTPUT_BYTES);
        assert_eq!(
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{"content":oversized}}]}),
                |_| {}
            ),
            Err(Failure::InklingResponse(InklingFailure::OutputTooLarge))
        );
    }

    #[test]
    fn inkling_accepts_cache_only_within_the_admitted_warm_prefix() -> Result<(), Failure> {
        for (cache_limit, cached, expected) in [
            (800, 800, Ok(())),
            (800, 801, Err(InklingFailure::InvalidCacheUsage)),
            (0, 0, Ok(())),
        ] {
            let mut decoder = Decoder::new(DescriptorChatProfile::Inkling, cache_limit);
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                |_| {},
            )?;
            decoder.push(
                &json!({"choices":[],"usage":{"completion_tokens":1},"timings":{"cache_n":cached}}),
                |_| {},
            )?;
            assert_eq!(
                decoder
                    .finish_with_limit(&BTreeMap::new(), 8, |_| {})
                    .map(|_| ()),
                expected.map_err(Failure::InklingResponse)
            );
        }
        Ok(())
    }

    #[test]
    fn inkling_keeps_reasoning_separate_and_accepts_native_length_stop() -> Result<(), Failure> {
        let mut decoder = Decoder::new(DescriptorChatProfile::Inkling, 0);
        let mut events = Vec::new();
        for chunk in [
            json!({"choices":[{"index":0,"delta":{"reasoning_content":"Private"}}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Answer"}}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}),
            json!({"choices":[],"usage":{"completion_tokens":8},"timings":{"cache_n":0}}),
        ] {
            decoder.push(&chunk, |event| events.push(event))?;
        }
        decoder.finish_with_limit(&BTreeMap::new(), 8, |event| events.push(event))?;
        assert!(events.iter().any(|event| matches!(event,
            GenerationEvent::ReasoningDelta { text } if text == "Private")));
        assert!(events.iter().any(|event| matches!(event,
            GenerationEvent::FinalContentDelta { text } if text == "Answer")));
        assert!(matches!(
            events.last(),
            Some(GenerationEvent::Completed {
                reason: GenerationCompletion::Length
            })
        ));
        Ok(())
    }

    #[test]
    fn merges_prefill_and_decode_timings_with_separate_usage() -> Result<(), Failure> {
        let mut decoder = Decoder::default();
        for chunk in [
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                   "timings":{"cache_n":52,"prompt_ms":125.5,"predicted_ms":82.25}}),
            json!({"choices":[],"usage":{"prompt_tokens":60,"completion_tokens":5}}),
            json!({"choices":[],"timings":{"predicted_ms":-1}}),
        ] {
            decoder.push(&chunk, |_| {})?;
        }
        let mut reported = None;
        decoder.finish_with_limit(&BTreeMap::new(), 128, |event| {
            if let GenerationEvent::Metrics { metrics } = event {
                reported = Some(metrics);
            }
        })?;
        assert_eq!(
            reported,
            Some(GenerationMetrics {
                prompt_tokens: Some(60),
                cached_prompt_tokens: Some(52),
                generated_tokens: Some(5),
                prompt_evaluation_ns: Some(125_500_000),
                generation_ns: Some(82_250_000),
                ..GenerationMetrics::default()
            })
        );
        Ok(())
    }

    #[test]
    fn assembles_tool_arguments_and_reports_native_draft_usage() -> Result<(), Failure> {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        for chunk in [
            json!({"choices":[{"index":0,"delta":{"content":"Checking."}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_fixture",
                "function":{"name":"lookup_fixture","arguments":"{\"record_id\":"}}]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,
                "function":{"arguments":"\"A17\"}"}}]}}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"timings":{"draft_n":12,"draft_n_accepted":6}}),
        ] {
            decoder.push(&chunk, |event| events.push(event))?;
        }
        let usage = decoder.finish_with_limit(
            &BTreeMap::from([("lookup_fixture".into(), BTreeSet::new())]),
            128,
            |event| {
                events.push(event);
            },
        )?;
        assert_eq!(
            usage,
            GlimmerDraftUsage {
                proposed: 12,
                accepted: 6
            }
        );
        assert!(events.iter().any(|event| matches!(event, GenerationEvent::ToolCall { call }
            if call.call_id == "call_fixture" && call.arguments.get("record_id") == Some(&json!("A17")))));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, GenerationEvent::FinalContentDelta { .. }))
        );
        Ok(())
    }

    #[test]
    fn incomplete_tool_output_is_rejected_before_dispatch() -> Result<(), Failure> {
        let mut decoder = Decoder::default();
        decoder.push(
            &json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,
            "id":"call_fixture","function":{"name":"lookup_fixture","arguments":"{"}}]}}]}),
            |_| {},
        )?;
        decoder.push(
            &json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}),
            |_| {},
        )?;
        let mut events = Vec::new();
        assert_eq!(
            decoder.finish_with_limit(
                &BTreeMap::from([("lookup_fixture".into(), BTreeSet::new())]),
                128,
                |event| events.push(event)
            ),
            Err(Failure::InvalidResponse)
        );
        assert!(events.is_empty());
        Ok(())
    }

    #[test]
    fn decodes_a_nullable_digest_without_changing_text_or_valid_digests()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{PromptRenderRequest, PromptToolDefinition, ReasoningStrength};

        let request = PromptRenderRequest {
            messages: Vec::new(),
            historical_tool_names: Vec::new(),
            tools: vec![PromptToolDefinition {
                name: "filesystem.write_delimited_table".into(),
                description: String::new(),
                parameters: json!({
                    "type":"object",
                    "properties":{
                        "expectedSha256":{"type":["string","null"],"pattern":"^[0-9a-f]{64}$"},
                        "requiredDigest":{"type":"string","pattern":"^[0-9a-f]{64}$"},
                        "label":{"type":["string","null"]},
                        "rows":{"type":"array"}
                    }
                }),
            }],
            reasoning_strength: ReasoningStrength::Low,
            current_date: "2026-12-20".into(),
            add_generation_prompt: true,
        };
        let chat =
            super::super::GlimmerChat::new(DescriptorChatProfile::Glimmer, &request, &[], 128)?;
        let digest = "a".repeat(64);
        let mut decoder = Decoder::default();
        for (index, expected) in ["null", digest.as_str(), "NULL"].into_iter().enumerate() {
            let arguments = json!({
                "expectedSha256": expected,
                "requiredDigest": "null",
                "label": "null",
                "rows": [["null", null]]
            });
            decoder.push(
                &json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":index,"id":format!("call_{index}"),
                    "function":{"name":"filesystem.write_delimited_table","arguments":arguments.to_string()}
                }]}}]}),
                |_| {},
            )?;
        }
        decoder.push(
            &json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            |_| {},
        )?;
        let mut calls = Vec::new();
        decoder.finish_with_limit(&chat.tools, chat.limit, |event| {
            if let GenerationEvent::ToolCall { call } = event {
                calls.push(call.arguments);
            }
        })?;
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0]["expectedSha256"], Value::Null);
        assert_eq!(calls[0]["requiredDigest"], "null");
        assert_eq!(calls[0]["label"], "null");
        assert_eq!(calls[0]["rows"], json!([["null", null]]));
        assert_eq!(calls[1]["expectedSha256"], digest);
        assert_eq!(calls[2]["expectedSha256"], "NULL");
        Ok(())
    }
}
