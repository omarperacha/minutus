use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{ModelOutputFailureKind as Failure, ParsedToolCall};

const MAX_IDENTIFIER: usize = 256;
const MAX_DEPTH: usize = 64;
const MAX_STRUCTURE: usize = 32_768;

#[derive(Default)]
pub(super) struct StructureBudget(usize);

impl StructureBudget {
    fn charge(&mut self) -> Result<(), Failure> {
        if self.0 == MAX_STRUCTURE {
            return Err(Failure::InputLimit);
        }
        self.0 += 1;
        Ok(())
    }

    // Bound container allocations before serde sees the value. The scan is
    // conservative for non-JSON strings, which the native syntax also accepts.
    fn inspect(&mut self, raw: &str) -> Result<(), Failure> {
        self.charge()?;
        if !raw.trim_start().starts_with(['[', '{']) {
            return Ok(());
        }
        let mut depth = 0_usize;
        let mut quoted = false;
        let mut escape = false;
        for byte in raw.bytes() {
            if quoted {
                if escape {
                    escape = false;
                } else if byte == b'\\' {
                    escape = true;
                } else if byte == b'"' {
                    quoted = false;
                }
                continue;
            }
            match byte {
                b'"' => quoted = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(Failure::InputLimit);
                    }
                    self.charge()?;
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                b',' | b':' => self.charge()?,
                _ => {}
            }
        }
        Ok(())
    }
}

pub(super) fn parse(
    raw: &str,
    call_id: String,
    budget: &mut StructureBudget,
    fingerprints: &mut BTreeSet<[u8; 32]>,
) -> Result<ParsedToolCall, Failure> {
    let raw = newline(raw).ok_or(Failure::MalformedToolCall)?;
    let (name, mut body) = header(raw, "<function=")?;
    let mut arguments = BTreeMap::new();
    while !body.starts_with("</function>") {
        let (key, value) = header(body, "<parameter=")?;
        let (value, rest) = value
            .split_once("\n</parameter>")
            .ok_or(Failure::MalformedToolCall)?;
        body = newline(rest).ok_or(Failure::MalformedToolCall)?;
        let value = value.strip_suffix('\r').unwrap_or(value);
        budget.inspect(value)?;
        let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.into()));
        validate_value(&value)?;
        if arguments.insert(key.to_owned(), value).is_some() {
            return Err(Failure::DuplicateToolParameter);
        }
    }
    if !matches!(body, "</function>\n" | "</function>\r\n") {
        return Err(Failure::MalformedToolCall);
    }

    let mut fingerprint = Sha256::new();
    fingerprint.update(name);
    fingerprint.update([0]);
    serde_json::to_writer(&mut fingerprint, &arguments).map_err(|_| Failure::MalformedToolCall)?;
    if !fingerprints.insert(fingerprint.finalize().into()) {
        return Err(Failure::MalformedToolCall);
    }
    Ok(ParsedToolCall {
        call_id,
        recipient: name.into(),
        name: name.into(),
        arguments,
    })
}

fn newline(input: &str) -> Option<&str> {
    input
        .strip_prefix("\r\n")
        .or_else(|| input.strip_prefix('\n'))
}

fn header<'a>(input: &'a str, prefix: &str) -> Result<(&'a str, &'a str), Failure> {
    let input = input
        .strip_prefix(prefix)
        .ok_or(Failure::MalformedToolCall)?;
    let end = input
        .as_bytes()
        .iter()
        .take(MAX_IDENTIFIER + 1)
        .position(|byte| *byte == b'>')
        .ok_or(Failure::MalformedToolCall)?;
    let (name, rest) = input.split_at(end);
    if name.is_empty()
        || !name.split('.').all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
    {
        return Err(Failure::MalformedToolCall);
    }
    Ok((name, newline(&rest[1..]).ok_or(Failure::MalformedToolCall)?))
}

fn validate_text(text: &str) -> Result<(), Failure> {
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
    {
        return Err(Failure::MalformedToolCall);
    }
    Ok(())
}

fn validate_value(value: &Value) -> Result<(), Failure> {
    match value {
        Value::String(text) => validate_text(text),
        Value::Array(entries) => entries.iter().try_for_each(validate_value),
        Value::Object(entries) => entries.iter().try_for_each(|(key, value)| {
            validate_text(key)?;
            validate_value(value)
        }),
        _ => Ok(()),
    }
}
