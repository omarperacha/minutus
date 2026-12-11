use super::*;

struct Fixture {
    decoder: Qwen4StreamDecoder,
    events: Vec<GenerationEvent>,
}

impl Fixture {
    fn new(scope: &str, effort: Qwen4Effort) -> Result<Self, Failure> {
        Ok(Self {
            decoder: Qwen4StreamDecoder::new(scope, effort)?,
            events: Vec::new(),
        })
    }

    fn token(&mut self, id: u32, piece: &[u8]) {
        self.decoder
            .push(Qwen4WorkerEvent::Token { id, piece }, |event| {
                self.events.push(event);
            });
    }

    fn text(&mut self, piece: &[u8]) {
        for chunk in piece.chunks(MAX_PIECE) {
            self.token(10, chunk);
        }
    }

    fn tool(&mut self, name: &str, parameters: &str) {
        self.token(TOOL_OPEN, b"<tool_call>");
        self.text(format!("\n<function={name}>\n{parameters}</function>\n").as_bytes());
        self.token(TOOL_CLOSE, b"</tool_call>");
    }

    fn finish(&mut self, reason: Qwen4Finish) {
        self.decoder.finish(reason, |event| self.events.push(event));
    }

    fn failure(&self, expected: Failure) {
        assert_eq!(
            self.events.last(),
            Some(&GenerationEvent::Failed { failure: expected })
        );
        assert!(
            !self
                .events
                .iter()
                .any(|event| matches!(event, GenerationEvent::ToolCall { .. }))
        );
    }

    fn call(&self) -> Option<&ParsedToolCall> {
        self.events.iter().find_map(|event| match event {
            GenerationEvent::ToolCall { call } => Some(call),
            _ => None,
        })
    }
}

#[test]
fn reasoning_and_answers_follow_control_ids_and_keep_literal_delimiters() -> Result<(), Failure> {
    let mut f = Fixture::new("request", Qwen4Effort::High)?;
    f.text(b"Private");
    f.token(THINK_CLOSE, b"</think>");
    f.text(b"Sentence one. Literal <tool_call>. Caf\xc3");
    f.text(b"\xa9.");
    assert_eq!(
        f.events[1],
        GenerationEvent::ReasoningDelta {
            text: "Private".into()
        }
    );
    assert_eq!(
        f.events[2],
        GenerationEvent::ContentPreviewDelta {
            text: "Sentence one. Literal <tool_call>. Caf".into()
        }
    );
    assert_eq!(
        f.events[3],
        GenerationEvent::ContentPreviewDelta { text: "é.".into() }
    );
    assert_eq!(f.events.len(), 4);
    f.finish(Qwen4Finish::EndOfGeneration);
    assert_eq!(
        f.events[4],
        GenerationEvent::FinalContentDelta {
            text: "Sentence one. Literal <tool_call>. Café.".into()
        }
    );
    assert_eq!(
        f.events[5],
        GenerationEvent::Completed {
            reason: GenerationCompletion::Stop
        }
    );
    f.finish(Qwen4Finish::OutputLimit);
    f.text(b"late");
    assert_eq!(f.events.len(), 6);
    Ok(())
}

#[test]
fn native_calls_wait_for_eos_and_receive_distinct_scoped_ids() -> Result<(), Failure> {
    let parameter = "<parameter=query>\n{\"cities\": [\"Zürich\", \"東京\"]}\n</parameter>\n";
    let mut first = Fixture::new("request-a", Qwen4Effort::Low)?;
    first.token(THINK_CLOSE, b"</think>");
    first.text(b"One moment.");
    first.tool("records.lookup", parameter);
    first.tool("records.other", "");
    assert!(first.events.contains(&GenerationEvent::ContentPreviewReset));
    assert!(first.call().is_none());
    first.finish(Qwen4Finish::EndOfGeneration);
    let calls = first
        .events
        .iter()
        .filter_map(|event| match event {
            GenerationEvent::ToolCall { call } => Some(call),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].call_id, "qw4:request-a:1");
    assert_eq!(calls[1].call_id, "qw4:request-a:2");
    assert_eq!(
        calls[0].arguments.get("query"),
        Some(&serde_json::json!({"cities":["Zürich","東京"]}))
    );
    let mut second = Fixture::new("request-b", Qwen4Effort::Off)?;
    second.tool("records.lookup", parameter);
    second.finish(Qwen4Finish::EndOfGeneration);
    assert_eq!(
        second.call().map(|call| call.call_id.as_str()),
        Some("qw4:request-b:1")
    );
    Ok(())
}

#[test]
fn cancellation_transport_eof_and_length_cannot_release_pending_calls() -> Result<(), Failure> {
    for error in [Qwen4WorkerError::Cancelled, Qwen4WorkerError::WorkerFailed] {
        let mut f = Fixture::new("request", Qwen4Effort::Off)?;
        f.text(b"Provisional.");
        f.tool("lookup", "");
        f.decoder
            .transport_failed(error, |event| f.events.push(event));
        let terminal = f.events.len();
        f.finish(Qwen4Finish::EndOfGeneration);
        f.tool("late", "");
        assert_eq!(f.events.len(), terminal);
        assert!(f.call().is_none());
        assert!(
            !f.events
                .iter()
                .any(|event| matches!(event, GenerationEvent::FinalContentDelta { .. }))
        );
    }
    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool("lookup", "");
    f.finish(Qwen4Finish::OutputLimit);
    f.failure(Failure::UnexpectedEnd);
    Ok(())
}

#[test]
fn malformed_controls_utf8_and_repeated_calls_fail_closed() -> Result<(), Failure> {
    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.token(4, &[0xc3]);
    f.token(TOOL_OPEN, b"<tool_call>");
    f.failure(Failure::InvalidEncoding);

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool("lookup", "");
    f.tool("lookup", "");
    f.failure(Failure::MalformedToolCall);

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool("lookup", &"<parameter=a>\n1\n</parameter>\n".repeat(2));
    f.failure(Failure::DuplicateToolParameter);

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.token(TOOL_OPEN, b"<tool_call>");
    f.finish(Qwen4Finish::EndOfGeneration);
    f.failure(Failure::UnexpectedEnd);
    Ok(())
}

#[test]
fn exact_record_depth_call_and_cumulative_limits() -> Result<(), Failure> {
    let scaffold = "\n<function=lookup>\n<parameter=x>\n\n</parameter>\n</function>\n";
    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool(
        "lookup",
        &format!(
            "<parameter=x>\n{}\n</parameter>\n",
            "a".repeat(MAX_TOOL_RECORD - scaffold.len())
        ),
    );
    assert_eq!(f.decoder.calls.len(), 1);
    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool(
        "lookup",
        &format!(
            "<parameter=x>\n{}\n</parameter>\n",
            "a".repeat(MAX_TOOL_RECORD - scaffold.len() + 1)
        ),
    );
    f.failure(Failure::InputLimit);

    for depth in [64, 65] {
        let mut f = Fixture::new("request", Qwen4Effort::Off)?;
        f.tool(
            "lookup",
            &format!(
                "<parameter=x>\n{}0{}\n</parameter>\n",
                "[".repeat(depth),
                "]".repeat(depth)
            ),
        );
        if depth == 64 {
            assert_eq!(f.decoder.calls.len(), 1);
        } else {
            f.failure(Failure::InputLimit);
        }
    }

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    for n in 0..MAX_CALLS {
        f.tool(&format!("call{n}"), "");
    }
    assert_eq!(f.decoder.calls.len(), MAX_CALLS);
    f.tool("extra", "");
    f.failure(Failure::ToolCallLimit);

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.text(&vec![b'x'; MAX_SOURCE_BYTES]);
    assert_eq!(f.decoder.content.len(), MAX_SOURCE_BYTES);
    f.text(b"x");
    f.failure(Failure::OutputLimit);
    assert_eq!(f.decoder.content.capacity(), 0);
    Ok(())
}

#[test]
fn identifier_and_json_cardinality_limits_apply_before_pending_calls_are_released()
-> Result<(), Failure> {
    assert!(Qwen4StreamDecoder::new(&"a".repeat(128), Qwen4Effort::Low).is_ok());
    assert!(matches!(
        Qwen4StreamDecoder::new(&"a".repeat(129), Qwen4Effort::Low),
        Err(Failure::InvalidRequestScope)
    ));
    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool(&"a".repeat(256), "");
    assert_eq!(f.decoder.calls.len(), 1);
    f.tool(&"a".repeat(257), "");
    f.failure(Failure::MalformedToolCall);

    let mut f = Fixture::new("request", Qwen4Effort::Off)?;
    f.tool(
        "lookup",
        &format!("<parameter=x>\n[{}0]\n</parameter>\n", "0,".repeat(32_767)),
    );
    f.failure(Failure::InputLimit);
    assert_eq!(f.decoder.tool.capacity(), 0);
    assert!(f.decoder.calls.is_empty());
    Ok(())
}
