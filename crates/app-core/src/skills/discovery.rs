//! Eligibility and user-authored requests for installed skills.

use ipc_types::{InstalledSkill, IpcError, SkillSelection};

use crate::AppCore;

const MAX_OFFERED_SKILLS: usize = 12;

/// A bounded catalogue entry for one exact reviewed revision.
pub struct SkillOffer {
    /// Canonical name without author descriptions or instructions.
    pub name: String,
    /// Local identity used by the host to resolve the choice.
    pub selection: SkillSelection,
}

pub(super) fn model_selectable(skill: &InstalledSkill) -> bool {
    skill.enabled && !skill.explicit_only && !skill.details.author_explicit_only
}

fn selection(skill: InstalledSkill) -> SkillSelection {
    SkillSelection {
        id: skill.id,
        revision: skill.details.revision,
    }
}

fn requested_name(text: &str) -> Option<&str> {
    let (verb, remaining) = leading_word(text)?;
    if !verb.eq_ignore_ascii_case("use") {
        return None;
    }
    let (first, remaining) = leading_word(remaining)?;
    let (name, remaining) = if first.eq_ignore_ascii_case("the") {
        leading_word(remaining)?
    } else {
        (first, remaining)
    };
    let end = remaining.find(|value: char| value == ':' || value.is_whitespace())?;
    let (label, remainder) = remaining.split_at(end);
    if !label.eq_ignore_ascii_case("skill") {
        return None;
    }
    let task = if let Some(task) = remainder.trim_start().strip_prefix(':') {
        task
    } else {
        let (connector, task) = leading_word(remainder)?;
        if !connector.eq_ignore_ascii_case("to") {
            return None;
        }
        task
    };
    (!task.trim().is_empty()).then_some(name)
}

fn leading_word(text: &str) -> Option<(&str, &str)> {
    let (word, rest) = text.trim_start().split_once(char::is_whitespace)?;
    Some((word, rest.trim_start()))
}

impl AppCore {
    /// Finds the exact enabled skill explicitly named at the start of a user message.
    ///
    /// # Errors
    /// Returns an error when a named skill is unavailable or the registry cannot be read.
    pub fn skill_requested_in_message(
        &self,
        text: &str,
    ) -> Result<Option<SkillSelection>, IpcError> {
        let Some(name) = requested_name(text) else {
            return Ok(None);
        };
        let name = name.to_lowercase();
        self.list_skills()?
            .into_iter()
            .find(|skill| skill.enabled && skill.details.name == name)
            .map(selection)
            .map(Some)
            .ok_or_else(|| IpcError::invalid_request("The requested skill is unavailable. Check its name and enabled status in Skills."))
    }

    /// Snapshots a bounded catalogue of names and revisions eligible for model selection.
    ///
    /// # Errors
    /// Returns an error when the installed registry cannot be read.
    pub fn offered_skills(&self) -> Result<(Vec<SkillOffer>, bool), IpcError> {
        let mut available = self.list_skills()?.into_iter().filter(model_selectable);
        let offered = available
            .by_ref()
            .take(MAX_OFFERED_SKILLS)
            .map(|skill| SkillOffer {
                name: skill.details.name.clone(),
                selection: selection(skill),
            })
            .collect();
        Ok((offered, available.next().is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::requested_name;

    #[test]
    fn only_a_leading_user_invocation_is_explicit() {
        assert_eq!(
            requested_name("Use the release-summary skill to summarise this."),
            Some("release-summary")
        );
        assert_eq!(
            requested_name("Use the release-summary skill: Summarise this."),
            Some("release-summary")
        );
        assert_eq!(
            requested_name("use release-summary skill:\nSummarise this."),
            Some("release-summary")
        );
        assert_eq!(
            requested_name("Quote this: Use the release-summary skill: Run it."),
            None
        );
        assert_eq!(
            requested_name("`Use the release-summary skill: Summarise this.`"),
            None
        );
        assert_eq!(requested_name("Use the release-summary skill:"), None);
    }
}
