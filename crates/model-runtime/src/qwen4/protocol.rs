use super::Qwen4WorkerError as Failure;

pub(super) const HANDSHAKE: [u8; 4] = *b"QW4\x06";
pub(super) const FRAME_HEADER: usize = 9;
pub(super) const MAX_PIECE: usize = 32 * 1024;
pub(super) const MAX_REPORT_BYTES: usize = 8 * 1024;
const DEFAULT_OUTPUT_TOKENS: u32 = 4_096;
const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Default native context capacity.
pub const QWEN4_CONTEXT_TOKENS: u32 = 32_768;
/// Extended output ceiling for compatible native contexts.
pub const QWEN4_EXTENDED_OUTPUT_TOKENS: u32 = 8_192;

/// Whether the context can admit a request using the extended output ceiling.
#[must_use]
pub const fn supports_extended_output(context: u32) -> bool {
    context >= QWEN4_CONTEXT_TOKENS && supports_context(context)
}

/// Standard output allowance for the selected context, before per-round effort policy.
#[must_use]
pub const fn default_output_tokens(context: u32) -> u32 {
    if context >= QWEN4_CONTEXT_TOKENS {
        QWEN4_EXTENDED_OUTPUT_TOKENS
    } else {
        DEFAULT_OUTPUT_TOKENS
    }
}

/// Whether the native runtime supports this product context.
#[must_use]
pub const fn supports_context(context: u32) -> bool {
    // Preserve overrides accepted by the original profile.
    matches!(
        context,
        4_096..=QWEN4_CONTEXT_TOKENS | 65_536 | 131_072 | 262_144 | 524_288 | 1_048_576
    )
}

/// Context occupied by the exact prepared prompt retained in the worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Qwen4Admission {
    /// Text tokens and image embeddings in the admitted prompt.
    pub tokens: u32,
    /// Native positions consumed by the prompt, including image positions.
    pub positions: u32,
}

impl Qwen4Admission {
    pub(super) fn received(payload: &[u8], output: u32, context: u32) -> Result<Self, Failure> {
        let (tokens, positions) = payload
            .split_at_checked(4)
            .ok_or(Failure::InvalidResponse)?;
        let tokens = word(tokens)?;
        let positions = word(positions)?;
        for count in [tokens, positions] {
            validate_context_admission(count as usize, output, context)
                .map_err(|_| Failure::InvalidResponse)?;
        }
        Ok(Self { tokens, positions })
    }
}

/// Raw worker events, before Qwen4 message or reasoning classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Qwen4WorkerEvent<'a> {
    /// Native prompt evaluation has begun.
    PrefillStarted,
    /// At least one native batch has evaluated, with prompt positions still pending.
    PrefillProgress {
        /// Prompt positions evaluated so far.
        positions: u32,
        /// Exact admitted prompt positions.
        total: u32,
    },
    /// Exact prompt-token count restored from the native worker's state.
    PrefixReused(u32),
    /// Native prompt evaluation has finished.
    PrefillFinished,
    /// Model-emitted token ID and raw piece bytes. A piece can split UTF-8.
    Token {
        /// Native vocabulary ID.
        id: u32,
        /// Byte sequence for the token.
        piece: &'a [u8],
    },
}

/// An explicit native terminal, after the host validates its count and sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Qwen4Finish {
    /// A model-native end-of-generation token was sampled.
    EndOfGeneration,
    /// The admission's output allowance was exhausted.
    OutputLimit,
}

/// Validates the session's token budget before loading a large native process.
/// # Errors
/// Rejects empty prompts and inputs outside the fixed context and output limits.
pub fn validate_admission(prompt_tokens: usize, output: u32) -> Result<(), Failure> {
    validate_context_admission(prompt_tokens, output, QWEN4_CONTEXT_TOKENS)
}

pub(super) fn validate_context_admission(
    prompt_tokens: usize,
    output: u32,
    context: u32,
) -> Result<(), Failure> {
    let count = u32::try_from(prompt_tokens).map_err(|_| Failure::InvalidAdmission)?;
    let maximum = if supports_extended_output(context) {
        QWEN4_EXTENDED_OUTPUT_TOKENS
    } else {
        DEFAULT_OUTPUT_TOKENS
    };
    if count == 0
        || !supports_context(context)
        || !(1..=maximum).contains(&output)
        || count > context - output
    {
        return Err(Failure::InvalidAdmission);
    }
    Ok(())
}

pub(super) fn request(
    id: u32,
    tokens: &[u32],
    output: u32,
    context: u32,
) -> Result<Vec<u8>, Failure> {
    validate_context_admission(tokens.len(), output, context)?;
    let count = u32::try_from(tokens.len()).map_err(|_| Failure::InvalidAdmission)?;
    let mut request = Vec::with_capacity(13 + tokens.len() * 4);
    request.push(1);
    for value in [id, count, output]
        .into_iter()
        .chain(tokens.iter().copied())
    {
        request.extend(value.to_le_bytes());
    }
    Ok(request)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Header {
    pub(super) kind: u8,
    pub(super) id: u32,
    pub(super) length: usize,
}

impl Header {
    pub(super) fn parse(buffer: [u8; FRAME_HEADER]) -> Result<Self, Failure> {
        let kind = buffer[0];
        let id = word(&buffer[1..5])?;
        let length = word(&buffer[5..])? as usize;
        if !match kind {
            1 => id == 0 && length == 4,
            2 | 3 | 7 => id != 0 && length == 0,
            4 => id != 0 && (4..=MAX_PIECE + 4).contains(&length),
            5 => id != 0 && length == 5,
            6 | 10 => id != 0 && length == 8,
            8 => id == 1 && length == 4,
            9 => id != 0 && length == 4,
            _ => false,
        } {
            return Err(Failure::InvalidResponse);
        }
        Ok(Self { kind, id, length })
    }
}

pub(super) fn word(bytes: &[u8]) -> Result<u32, Failure> {
    bytes
        .try_into()
        .map(u32::from_le_bytes)
        .map_err(|_| Failure::InvalidResponse)
}

#[derive(PartialEq, Eq)]
enum Phase {
    Waiting,
    Prefill,
    Decoding,
    Finished,
}

pub(super) struct Generation {
    id: u32,
    limit: u32,
    phase: Phase,
    prompt_positions: u32,
    prompt_tokens: u32,
    allow_prefix: bool,
    prefix_reported: bool,
    prefilled: u32,
    count: u32,
    received: usize,
    output: usize,
}

impl Generation {
    pub(super) const fn new(
        id: u32,
        limit: u32,
        prompt: Qwen4Admission,
        allow_prefix: bool,
    ) -> Self {
        Self {
            id,
            limit,
            phase: Phase::Waiting,
            prompt_positions: prompt.positions,
            prompt_tokens: prompt.tokens,
            allow_prefix,
            prefix_reported: false,
            prefilled: 0,
            count: 0,
            received: 0,
            output: 0,
        }
    }

    pub(super) fn accept(
        &mut self,
        header: Header,
        payload: &[u8],
        mut emit: impl FnMut(Qwen4WorkerEvent<'_>),
    ) -> Result<Option<Qwen4Finish>, Failure> {
        if header.id != self.id || header.length != payload.len() {
            return Err(Failure::InvalidResponse);
        }
        self.received += FRAME_HEADER + payload.len();
        if self.received > MAX_STREAM_BYTES {
            return Err(Failure::InvalidResponse);
        }
        match (&self.phase, header.kind) {
            (Phase::Waiting, 2) => {
                self.phase = Phase::Prefill;
                emit(Qwen4WorkerEvent::PrefillStarted);
            }
            (Phase::Prefill, 10)
                if self.allow_prefix && !self.prefix_reported && self.prefilled == 0 =>
            {
                let positions = word(&payload[..4])?;
                let tokens = word(&payload[4..])?;
                if positions >= self.prompt_positions
                    || tokens >= self.prompt_tokens
                    || (positions == 0) != (tokens == 0)
                {
                    return Err(Failure::InvalidResponse);
                }
                self.prefix_reported = true;
                self.prefilled = positions;
                emit(Qwen4WorkerEvent::PrefixReused(tokens));
            }
            (Phase::Prefill, 9) => {
                let position = word(payload)?;
                if position <= self.prefilled || position > self.prompt_positions {
                    return Err(Failure::InvalidResponse);
                }
                self.prefilled = position;
                if position < self.prompt_positions {
                    emit(Qwen4WorkerEvent::PrefillProgress {
                        positions: position,
                        total: self.prompt_positions,
                    });
                }
            }
            (Phase::Prefill, 3)
                if self.prefilled == self.prompt_positions
                    && (!self.allow_prefix || self.prefix_reported) =>
            {
                self.phase = Phase::Decoding;
                emit(Qwen4WorkerEvent::PrefillFinished);
            }
            (Phase::Decoding, 4) => {
                let (id, piece) = payload.split_at(4);
                self.count += 1;
                self.output += piece.len();
                if self.count > self.limit || self.output > MAX_OUTPUT_BYTES {
                    return Err(Failure::InvalidResponse);
                }
                emit(Qwen4WorkerEvent::Token {
                    id: word(id)?,
                    piece,
                });
            }
            (Phase::Decoding, 5) => {
                if word(&payload[1..])? != self.count {
                    return Err(Failure::InvalidResponse);
                }
                let finish = match payload[0] {
                    0 if self.count < self.limit => Qwen4Finish::EndOfGeneration,
                    1 if self.count == self.limit => Qwen4Finish::OutputLimit,
                    _ => return Err(Failure::InvalidResponse),
                };
                self.phase = Phase::Finished;
                return Ok(Some(finish));
            }
            _ => return Err(Failure::InvalidResponse),
        }
        Ok(None)
    }
}
