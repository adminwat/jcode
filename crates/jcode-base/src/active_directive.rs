//! Canonical latest-user authority, independent of summarizer prose.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectivePolicy {
    schema_version: u64,
    precedence: String,
    mode_pattern: String,
    default_mode: String,
    inherit_mode_without_declaration: bool,
    reject_summary_mode_change: bool,
    authority_template: String,
    telemetry: DirectiveTelemetry,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectiveTelemetry {
    hook: String,
    transition: String,
    continuity: String,
    rejected: String,
}
impl DirectivePolicy {
    pub fn from_policy(raw: &serde_json::Value) -> Result<Self> {
        let policy: Self = serde_json::from_value(
            raw.pointer("/invariants/directive")
                .context("missing invariants.directive")?
                .clone(),
        )?;
        ensure!(
            policy.schema_version == 1 && policy.precedence == "latest_user",
            "unsupported directive schema or precedence"
        );
        ensure!(
            policy.inherit_mode_without_declaration && policy.reject_summary_mode_change,
            "directive continuity protections must be enabled"
        );
        ensure!(
            !policy.default_mode.trim().is_empty(),
            "missing directive default mode"
        );
        let regex = Regex::new(&policy.mode_pattern)?;
        ensure!(
            regex.captures_len() == 2,
            "directive mode pattern requires one capture"
        );
        for field in ["{execution_mode}", "{directive_hash}", "{directive}"] {
            ensure!(
                policy.authority_template.contains(field),
                "missing authority placeholder {field}"
            );
        }
        for value in [
            &policy.telemetry.hook,
            &policy.telemetry.transition,
            &policy.telemetry.continuity,
            &policy.telemetry.rejected,
        ] {
            ensure!(
                !value.trim().is_empty(),
                "missing directive telemetry metadata"
            );
        }
        Ok(policy)
    }
    pub fn load() -> Result<Self> {
        Self::from_policy(
            &crate::routing_policy::load_raw().context("directive policy unavailable")?,
        )
    }
    fn mode(&self, text: &str) -> Result<Option<String>> {
        let regex = Regex::new(&self.mode_pattern)?;
        Ok(regex
            .captures_iter(text)
            .last()
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().trim_matches('*').trim().to_owned()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActiveDirective {
    pub message_id: String,
    pub execution_mode: String,
    pub directive: String,
    pub directive_hash: String,
    pub historical_directive_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_error: Option<String>,
}
impl ActiveDirective {
    fn hash(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }
    pub fn advance(
        previous: Option<&Self>,
        message_id: &str,
        text: &str,
        policy: &DirectivePolicy,
    ) -> Result<Self> {
        let mut historical_directive_hashes =
            previous.map_or_else(Vec::new, |p| p.historical_directive_hashes.clone());
        if let Some(previous) = previous {
            historical_directive_hashes.push(previous.directive_hash.clone());
        }
        Ok(Self {
            message_id: message_id.into(),
            execution_mode: policy
                .mode(text)?
                .or_else(|| previous.map(|p| p.execution_mode.clone()))
                .unwrap_or_else(|| policy.default_mode.clone()),
            directive: text.into(),
            directive_hash: Self::hash(text),
            historical_directive_hashes,
            validation_error: None,
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.validation_error.is_none(),
            "directive checkpoint invalid: {:?}",
            self.validation_error
        );
        ensure!(
            self.directive_hash == Self::hash(&self.directive),
            "directive checkpoint hash mismatch"
        );
        Ok(())
    }
    pub fn authority(&self, policy: &DirectivePolicy) -> Result<String> {
        self.validate()?;
        ensure!(
            !self.execution_mode.is_empty(),
            "directive checkpoint mode missing"
        );
        if let Some(mode) = policy.mode(&self.directive)? {
            ensure!(
                mode == self.execution_mode,
                "directive checkpoint mode mismatch"
            );
        }
        Ok(policy
            .authority_template
            .replace("{execution_mode}", &self.execution_mode)
            .replace("{directive_hash}", &self.directive_hash)
            .replace("{directive}", &self.directive))
    }
    pub fn verify_summary(&self, summary: &str, policy: &DirectivePolicy) -> Result<()> {
        self.validate()?;
        if let Some(mode) = policy.mode(summary)? {
            ensure!(
                mode == self.execution_mode,
                "compaction summary attempted execution-mode change"
            );
        }
        Ok(())
    }
    pub fn emit(
        &self,
        policy: &DirectivePolicy,
        session_id: &str,
        transition: bool,
        rejected: bool,
    ) {
        let event = if rejected {
            &policy.telemetry.rejected
        } else if transition {
            &policy.telemetry.transition
        } else {
            &policy.telemetry.continuity
        };
        crate::routing_policy::telemetry(
            &policy.telemetry.hook,
            serde_json::json!({
                "event": event, "session_id": session_id, "execution_mode": self.execution_mode,
                "directive_hash": self.directive_hash, "message_id": self.message_id,
            }),
        );
    }
}

impl crate::session::Session {
    pub(crate) fn record_active_directive(&mut self, message: &crate::session::StoredMessage) {
        if !crate::session::is_authoritative_user_message(message) {
            return;
        }
        let text = message
            .content
            .iter()
            .filter_map(|b| match b {
                crate::message::ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        match DirectivePolicy::load().and_then(|policy| {
            let next = ActiveDirective::advance(
                self.active_directive.as_ref(),
                &message.id,
                &text,
                &policy,
            )?;
            next.emit(&policy, &self.id, true, false);
            Ok(next)
        }) {
            Ok(next) => self.active_directive = Some(next),
            Err(error) => {
                self.active_directive = Some(ActiveDirective {
                    message_id: message.id.clone(),
                    execution_mode: String::new(),
                    directive_hash: ActiveDirective::hash(&text),
                    directive: text,
                    historical_directive_hashes: Vec::new(),
                    validation_error: Some(error.to_string()),
                })
            }
        }
    }
    pub fn ensure_active_directive(&mut self) -> Result<()> {
        let latest = self
            .messages
            .iter()
            .rev()
            .find(|m| crate::session::is_authoritative_user_message(m));
        if latest.is_some_and(|m| {
            self.active_directive
                .as_ref()
                .is_none_or(|active| active.message_id != m.id)
        }) {
            self.active_directive = None;
            let messages: Vec<_> = self
                .messages
                .iter()
                .filter(|m| crate::session::is_authoritative_user_message(m))
                .cloned()
                .collect();
            for message in messages {
                self.record_active_directive(&message);
            }
        }
        self.validate_active_directive()
    }
    pub fn validate_active_directive(&self) -> Result<()> {
        if let Some(active) = &self.active_directive {
            active.validate()?;
            active.authority(&DirectivePolicy::load()?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "active_directive_tests.rs"]
mod tests;
