use super::*;

fn reactive_manager_at(threshold: f32) -> (CompactionManager, Vec<Message>) {
    let mut manager = CompactionManager::new().with_budget(1_000);
    manager.compaction_config.mode = crate::config::CompactionMode::Reactive;
    manager.compaction_config.reactive_threshold = threshold;
    let mut messages = Vec::new();
    for i in 0..(RECENT_TURNS_TO_KEEP + 2) {
        messages.push(make_text_message(Role::User, &format!("turn {}", i)));
        manager.notify_message_added();
    }
    (manager, messages)
}

#[test]
fn test_reactive_threshold_default_fires_at_eighty_percent() {
    let (mut manager, messages) =
        reactive_manager_at(CompactionConfig::default().reactive_threshold);
    manager.update_observed_input_tokens(790);
    assert!(
        !manager.should_compact_with(&messages),
        "79% must not compact"
    );
    manager.update_observed_input_tokens(800);
    assert!(manager.should_compact_with(&messages), "80% must compact");
}

#[test]
fn test_reactive_threshold_config_lowers_trigger() {
    let (mut manager, messages) = reactive_manager_at(0.30);
    manager.update_observed_input_tokens(290);
    assert!(
        !manager.should_compact_with(&messages),
        "29% must not compact at 0.30"
    );
    manager.update_observed_input_tokens(300);
    assert!(
        manager.should_compact_with(&messages),
        "30% must compact at 0.30"
    );
}

#[test]
fn test_reactive_threshold_clamps_out_of_range_values() {
    let (manager, _) = reactive_manager_at(0.0);
    assert_eq!(manager.reactive_threshold(), MANUAL_COMPACT_MIN_THRESHOLD);
    let (manager, _) = reactive_manager_at(1.5);
    assert_eq!(manager.reactive_threshold(), COMPACTION_THRESHOLD);
    let (manager, _) = reactive_manager_at(f32::NAN);
    assert_eq!(manager.reactive_threshold(), COMPACTION_THRESHOLD);
}

#[test]
fn reactive_thrash_gate_blocks_back_to_back_tool_calls_after_negligible_compaction() {
    // Fixture-only numbers: the policy comes from config, never from code.
    let (mut manager, messages) = reactive_manager_at(0.30);
    manager.compaction_config.compaction_cooldown_turns = Some(3);
    manager.compaction_config.min_reclaim_tokens = Some(200);
    manager.last_compaction = Some(CompactionEvent {
        trigger: "reactive".into(),
        pre_tokens: Some(950),
        post_tokens: Some(900),
        tokens_saved: Some(50),
        duration_ms: None,
        messages_dropped: None,
        messages_compacted: None,
        summary_chars: None,
        active_messages: None,
    });
    manager.update_observed_input_tokens(950);
    for call in 0..6 {
        assert!(
            !manager.should_compact_with(&messages),
            "tool call {call} re-triggered compaction"
        );
        manager.push_token_snapshot(950);
        manager.update_observed_input_tokens(950);
    }
    manager.update_observed_input_tokens(1_100);
    assert!(
        manager.should_compact_with(&messages),
        "regrowth past min_reclaim must re-enable"
    );
}

#[test]
fn partial_thrash_policy_fails_closed() {
    let (mut manager, messages) = reactive_manager_at(0.30);
    manager.compaction_config.compaction_cooldown_turns = Some(3);
    manager.compaction_config.min_reclaim_tokens = None;
    manager.update_observed_input_tokens(900);
    assert!(!manager.should_compact_with(&messages));
}
