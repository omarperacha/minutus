use std::collections::BTreeMap;

use ipc_types::{IpcError, SkillDetails, SkillSource};
use unicode_normalization::UnicodeNormalization;
use yaml_rust2::parser::{Event, Parser};

const MAX_FRONTMATTER: usize = 16 * 1024;
const MAX_SKILL: usize = 64 * 1024;
const MAX_EVENTS: usize = 1024;
const MAX_DEPTH: usize = 8;
const MAX_IGNORED_FIELDS: usize = 24;

enum Value {
    Text(String),
    Mapping(BTreeMap<String, Self>),
    Sequence,
}

struct Document<'a> {
    parser: Parser<std::str::Chars<'a>>,
    remaining: usize,
}

fn invalid() -> IpcError {
    IpcError::invalid_request("The skill metadata contains invalid or unsupported YAML")
}

impl Document<'_> {
    fn next(&mut self) -> Result<Event, IpcError> {
        self.remaining = self.remaining.checked_sub(1).ok_or_else(invalid)?;
        self.parser
            .next_token()
            .map(|(event, _)| event)
            .map_err(|_| invalid())
    }

    fn value(&mut self, event: Event, depth: usize) -> Result<Value, IpcError> {
        if depth > MAX_DEPTH {
            return Err(invalid());
        }
        match event {
            Event::Scalar(value, _, 0, None) => Ok(Value::Text(value)),
            Event::MappingStart(0, None) => {
                let mut values = BTreeMap::new();
                loop {
                    match self.next()? {
                        Event::MappingEnd => return Ok(Value::Mapping(values)),
                        Event::Scalar(key, _, 0, None)
                            if key != "<<" && !values.contains_key(&key) =>
                        {
                            let event = self.next()?;
                            values.insert(key, self.value(event, depth + 1)?);
                        }
                        _ => return Err(invalid()),
                    }
                }
            }
            Event::SequenceStart(0, None) => loop {
                let event = self.next()?;
                if event == Event::SequenceEnd {
                    return Ok(Value::Sequence);
                }
                self.value(event, depth + 1)?;
            },
            _ => Err(invalid()),
        }
    }
}

fn yaml(input: &str) -> Result<BTreeMap<String, Value>, IpcError> {
    if input.len() > MAX_FRONTMATTER || input.lines().any(|line| line.starts_with('%')) {
        return Err(invalid());
    }
    let mut document = Document {
        parser: Parser::new_from_str(input).keep_tags(true),
        remaining: MAX_EVENTS,
    };
    if document.next()? != Event::StreamStart || document.next()? != Event::DocumentStart {
        return Err(invalid());
    }
    let root = document.next()?;
    let Value::Mapping(values) = document.value(root, 0)? else {
        return Err(invalid());
    };
    if document.next()? != Event::DocumentEnd || document.next()? != Event::StreamEnd {
        return Err(invalid());
    }
    Ok(values)
}

fn text_field(values: &BTreeMap<String, Value>, key: &str) -> Result<Option<String>, IpcError> {
    match values.get(key) {
        Some(Value::Text(text)) => Ok(Some(text.trim().to_owned())),
        None => Ok(None),
        _ => Err(IpcError::invalid_request(format!(
            "Skill field {key} must be text"
        ))),
    }
}

fn required_text(
    values: &BTreeMap<String, Value>,
    key: &'static str,
    maximum: usize,
) -> Result<String, IpcError> {
    text_field(values, key)?
        .filter(|value| !value.is_empty() && value.chars().count() <= maximum)
        .ok_or_else(|| {
            IpcError::invalid_request(format!("Skill field {key} is missing or too long"))
        })
}

fn split_frontmatter(file: &str) -> Result<(&str, &str), IpcError> {
    let file = file.strip_prefix('\u{feff}').unwrap_or(file);
    let mut lines = file.split_inclusive('\n');
    if lines
        .next()
        .is_none_or(|line| line.trim_end_matches(['\r', '\n']) != "---")
    {
        return Err(IpcError::invalid_request(
            "SKILL.md must start with YAML frontmatter",
        ));
    }
    let start = file.len() - lines.clone().map(str::len).sum::<usize>();
    let mut end = start;
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Ok((&file[start..end], &file[end + line.len()..]));
        }
        end += line.len();
    }
    Err(IpcError::invalid_request(
        "SKILL.md is missing its closing frontmatter delimiter",
    ))
}

pub(super) fn may_have_legacy_invocation_policy(details: &SkillDetails) -> bool {
    details.ignored_fields.len() >= MAX_IGNORED_FIELDS
        || details
            .ignored_fields
            .iter()
            .any(|field| field == "disable-model-invocation")
}

fn claude_explicit_only(values: &BTreeMap<String, Value>) -> bool {
    match values.get("disable-model-invocation") {
        None => false,
        Some(Value::Text(value)) => !value.eq_ignore_ascii_case("false"),
        Some(_) => true,
    }
}

pub(super) fn parse(
    file: &[u8],
    codex: Option<&[u8]>,
    source: SkillSource,
    folder_name: &str,
    revision: String,
    has_scripts: bool,
) -> Result<(SkillDetails, String), IpcError> {
    if file.len() > MAX_SKILL {
        return Err(IpcError::payload_too_large("SKILL.md exceeds 64 KiB"));
    }
    let text = std::str::from_utf8(file)
        .map_err(|_| IpcError::invalid_request("SKILL.md must be UTF-8"))?;
    let (frontmatter, body) = split_frontmatter(text)?;
    let values = yaml(frontmatter)?;
    build_details(
        &values,
        body,
        codex,
        source,
        folder_name,
        revision,
        has_scripts,
    )
}

fn build_details(
    values: &BTreeMap<String, Value>,
    body: &str,
    codex: Option<&[u8]>,
    source: SkillSource,
    folder_name: &str,
    revision: String,
    has_scripts: bool,
) -> Result<(SkillDetails, String), IpcError> {
    let name: String = required_text(values, "name", 64)?.nfkc().collect();
    if name.chars().count() > 64
        || name != name.to_lowercase()
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .chars()
            .all(|value| value.is_alphanumeric() || value == '-')
        || !folder_name.nfkc().eq(name.chars())
    {
        return Err(IpcError::invalid_request(
            "Skill name must be lowercase, use letters, numbers and single hyphens, and match its folder",
        ));
    }
    let description = required_text(values, "description", 1024)?;
    let license = text_field(values, "license")?;
    let compatibility = if values.contains_key("compatibility") {
        Some(required_text(values, "compatibility", 500)?)
    } else {
        None
    };
    if values.get("metadata").is_some_and(|value| !matches!(value, Value::Mapping(items) if items.values().all(|item| matches!(item, Value::Text(_))))) {
        return Err(IpcError::invalid_request("Skill metadata must contain string keys and values"));
    }
    text_field(values, "allowed-tools")?;
    let mut ignored_fields: Vec<String> = values
        .keys()
        .filter(|key| {
            !matches!(
                key.as_str(),
                "name" | "description" | "license" | "compatibility" | "metadata"
            )
        })
        .map(|key| {
            key.chars()
                .filter(|value| !value.is_control())
                .take(80)
                .collect()
        })
        .take(MAX_IGNORED_FIELDS)
        .collect();
    let codex_explicit_only = codex.is_some_and(|data| codex_controls(data, &mut ignored_fields));
    let author_explicit_only = codex_explicit_only || claude_explicit_only(values);
    Ok((
        SkillDetails {
            name,
            description,
            license,
            compatibility,
            ignored_fields,
            has_scripts,
            author_explicit_only,
            source,
            revision,
        },
        body.to_owned(),
    ))
}

fn codex_controls(data: &[u8], ignored: &mut Vec<String>) -> bool {
    let Ok(values) = std::str::from_utf8(data)
        .map_err(|_| invalid())
        .and_then(yaml)
    else {
        ignored.push("Invalid agents/openai.yaml (explicit only)".into());
        return true;
    };
    if values.keys().any(|key| key != "policy") {
        ignored.push("Other agents/openai.yaml settings".into());
    }
    match values.get("policy") {
        Some(Value::Mapping(policy)) => {
            if policy.keys().any(|key| key != "allow_implicit_invocation") {
                ignored.push("Other Codex invocation policies".into());
            }
            policy
                .get("allow_implicit_invocation")
                .is_some_and(|value| !matches!(value, Value::Text(text) if text == "true"))
        }
        Some(_) => true,
        None => false,
    }
}
