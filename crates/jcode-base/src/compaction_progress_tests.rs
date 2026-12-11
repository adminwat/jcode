use super::super::*;
use crate::message::{ContentBlock, Message, Role};

fn make_text_message(role: Role, text: &str) -> Message {
    Message {
        role,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
            cache_control: None,
        }],
        timestamp: None,
        tool_duration_ms: None,
    }
}

fn zero_progress_fixture(limit: Option<usize>) -> (CompactionManager, Vec<Message>) {
    let mut manager = CompactionManager::new().with_budget(1_000);
    manager.set_mode(crate::config::CompactionMode::Reactive);
    manager.compaction_config.max_zero_progress_compactions = limit;
    let messages: Vec<_> = (0..(RECENT_TURNS_TO_KEEP + 8))
        .map(|i| make_text_message(Role::User, &format!("turn {i}")))
        .collect();
    for m in &messages {
        manager.notify_message_added_with(m);
    }
    (manager, messages)
}

#[test]
fn zero_progress_compactions_trip_handoff() {
    let (mut manager, messages) = zero_progress_fixture(Some(2));
    manager.hard_compact_with(&messages).unwrap();
    assert!(!manager.zero_progress_handoff_required(), "1 < limit");
    manager.compacted_count = 0;
    manager.hard_compact_with(&messages).unwrap();
    assert!(
        manager.zero_progress_handoff_required(),
        "2 zero-progress compactions trip"
    );
    manager.update_observed_input_tokens(990);
    assert!(
        !manager.should_compact_with(&messages),
        "a tripped breaker must not compact again"
    );
}

#[test]
fn file_mutation_between_compactions_resets_breaker() {
    let (mut manager, messages) = zero_progress_fixture(Some(2));
    manager.hard_compact_with(&messages).unwrap();
    manager.notify_message_added_blocks(&[ContentBlock::ToolUse {
        id: "t".into(),
        name: "edit".into(),
        input: serde_json::json!({"file_path": "a.rs"}),
        thought_signature: None,
    }]);
    manager.compacted_count = 0;
    manager.hard_compact_with(&messages).unwrap();
    assert!(!manager.zero_progress_handoff_required());
}

#[test]
fn zero_progress_breaker_off_when_unset() {
    let (mut manager, messages) = zero_progress_fixture(None);
    for _ in 0..3 {
        manager.compacted_count = 0;
        manager.hard_compact_with(&messages).unwrap();
    }
    assert!(!manager.zero_progress_handoff_required());
}

#[test]
fn working_state_survives_compaction_intact() {
    let (mut manager, messages) = zero_progress_fixture(None);
    let state = WorkingState {
        active_worktree_path: "/wt/x".into(),
        active_branch: "fix/y".into(),
        modified_files_stat: " a.rs | 2 +-".into(),
        verified_facts: vec![
            "HEAD=abc".into(),
            "completed: cargo test -p x -> 5 passed".into(),
        ],
        next_exact_edit_target: Some("a.rs".into()),
        next_pending_step: Some("ship jcode PR".into()),
        files_modified: vec!["M a.rs".into()],
        tests_passed: vec!["test_working_state".into()],
        exact_next_action: Some("ship jcode PR".into()),
    };
    manager.set_working_state(state.clone());
    manager.hard_compact_with(&messages).unwrap();
    manager.compacted_count = 0;
    manager.hard_compact_with(&messages).unwrap();
    let text = &manager.active_summary.as_ref().unwrap().text;
    assert!(
        text.contains(&state.render()),
        "block carried verbatim: {text}"
    );
    // Post-compaction continuity: the resumed turn sees the next step and the completed checks.
    assert!(
        text.contains("- next_pending_step: ship jcode PR"),
        "{text}"
    );
    assert!(
        text.contains("completed: cargo test -p x -> 5 passed"),
        "{text}"
    );
    assert_eq!(
        text.matches(jcode_compaction_core::WORKING_STATE_HEADER)
            .count(),
        1,
        "exactly one current block after repeated compactions"
    );
}
