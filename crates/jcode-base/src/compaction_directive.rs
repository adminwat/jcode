//! Latest user authority stays outside lossy summary prose.
use super::*;
use crate::active_directive::{ActiveDirective, DirectivePolicy};

#[derive(Clone)]
pub(super) struct DirectiveContext {
    state: ActiveDirective,
    policy: DirectivePolicy,
    authority: String,
    session_id: String,
}
impl DirectiveContext {
    fn new(state: &ActiveDirective, session_id: &str) -> Result<Self> {
        let policy = DirectivePolicy::load()?;
        let authority = state.authority(&policy)?;
        Ok(Self {
            state: state.clone(),
            policy,
            authority,
            session_id: session_id.into(),
        })
    }
    fn verify(&self, summary: &str) -> Result<()> {
        let result = self.state.verify_summary(summary, &self.policy);
        self.state
            .emit(&self.policy, &self.session_id, false, result.is_err());
        result
    }
}
impl CompactionManager {
    pub fn set_active_directive(
        &mut self,
        state: Option<&ActiveDirective>,
        session_id: &str,
    ) -> Result<()> {
        self.active_directive = state
            .map(|state| DirectiveContext::new(state, session_id))
            .transpose()?;
        Ok(())
    }
    pub(super) fn accept_directive_summary(&mut self, summary: &str) -> bool {
        if let Some(context) = &self.active_directive
            && let Err(error) = context.verify(summary)
        {
            crate::logging::warn(&format!("compaction directive rejected: {error}"));
            self.pending_cutoff = 0;
            self.pending_trigger = None;
            return false;
        }
        true
    }
    pub(super) fn authoritative_content(
        &self,
        mut content: Vec<ContentBlock>,
    ) -> Vec<ContentBlock> {
        if let Some(context) = &self.active_directive {
            content.insert(
                0,
                ContentBlock::Text {
                    text: context.authority.clone(),
                    cache_control: None,
                },
            );
            context
                .state
                .emit(&context.policy, &context.session_id, false, false);
        }
        content
    }
}

pub(super) async fn generate_compaction_artifact_directed(
    provider: Arc<dyn Provider>,
    mut messages: Vec<Message>,
    existing_summary: Option<Summary>,
    directive: Option<DirectiveContext>,
) -> Result<CompactionResult> {
    if let Some(context) = &directive {
        // Pass authority to both native and text summarizers without changing the static system prefix.
        messages.insert(
            0,
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: context.authority.clone(),
                    cache_control: None,
                }],
                timestamp: None,
                tool_duration_ms: None,
            },
        );
    }
    let count = messages
        .len()
        .saturating_sub(usize::from(directive.is_some()));
    let mut result = generate_compaction_artifact(provider, messages, existing_summary).await?;
    if let Some(context) = &directive {
        context.verify(&result.summary_text)?;
    }
    result.covers_up_to_turn = count;
    result.summarized_messages = count;
    Ok(result)
}

/// Legacy sessions without a directive checkpoint retain their original prompt.
pub(super) fn pinned_root_prompt(
    all_messages: &[Message],
    compacted_count: usize,
) -> Vec<ContentBlock> {
    let is_reminder = |b: &ContentBlock| matches!(b, ContentBlock::Text { text, .. } if text.trim_start().starts_with("<system-reminder>"));
    all_messages
        .iter()
        .take(compacted_count)
        .find(|m| {
            m.role == Role::User
                && m.content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { .. }) && !is_reminder(b))
        })
        .map_or_else(Vec::new, |m| {
            m.content
                .iter()
                .filter(|b| matches!(b, ContentBlock::Text { .. }) && !is_reminder(b))
                .cloned()
                .collect()
        })
}
