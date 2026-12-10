use super::*;

fn inputs() -> HeadroomInputs {
    HeadroomInputs {
        active_tokens: 0,
        static_prefix_tokens: 95_000,
        budget: 200_000,
        reclaimable_tokens: 50_000,
        working_trigger: 0.8,
        working_token_ceiling: 120000,
        safety_ceiling: 0.9,
        min_reclaim_tokens: 8_000,
        thrash_open: false,
    }
}

#[test]
fn large_static_prefix_does_not_collapse_working_room() {
    // 95k static prefix + 60k conversation = 155k of 200k: 77.5% total, which the old raw-ratio
    // trigger (0.75) compacted. Working room is 105k with 60k used: 57%, so it holds.
    let i = HeadroomInputs {
        active_tokens: 155_000,
        ..inputs()
    };
    assert!(155_000.0 / 200_000.0 > 0.75);
    assert_eq!(
        working_usage(155_000, 95_000, 200_000),
        Some(60_000.0 / 105_000.0)
    );
    assert_eq!(decide(i), HeadroomDecision::Hold);
}

#[test]
fn working_trigger_fires_on_conversation_growth() {
    // 85k of 105k working room = 81% >= 0.8; total 180k/200k = 90% would also be safety, so use
    // a lower total: budget 250k -> working room 155k, 125k used = 80.6%, total 220/250 = 88%.
    let i = HeadroomInputs {
        active_tokens: 220_000,
        budget: 250_000,
        ..inputs()
    };
    assert_eq!(decide(i), HeadroomDecision::Working);
}

#[test]
fn safety_ceiling_fires_even_when_working_room_is_small_and_thrash_is_open() {
    let i = HeadroomInputs {
        active_tokens: 182_000,
        thrash_open: true,
        ..inputs()
    };
    assert_eq!(decide(i), HeadroomDecision::Safety);
}

#[test]
fn prefix_filling_the_budget_falls_back_to_the_safety_ceiling() {
    assert_eq!(working_usage(10, 200_000, 200_000), None);
    let i = HeadroomInputs {
        active_tokens: 199_000,
        static_prefix_tokens: 200_000,
        ..inputs()
    };
    assert_eq!(decide(i), HeadroomDecision::Safety);
}

#[test]
fn low_yield_compaction_never_fires() {
    let i = HeadroomInputs {
        active_tokens: 220_000,
        budget: 250_000,
        reclaimable_tokens: 7_999,
        ..inputs()
    };
    assert_eq!(decide(i), HeadroomDecision::LowYield);
    let i = HeadroomInputs {
        reclaimable_tokens: 8_000,
        ..i
    };
    assert_eq!(decide(i), HeadroomDecision::Working);
}

#[test]
fn open_thrash_breaker_defers_the_working_trigger_to_the_safety_ceiling() {
    let i = HeadroomInputs {
        active_tokens: 220_000,
        budget: 250_000,
        thrash_open: true,
        ..inputs()
    };
    assert_eq!(decide(i), HeadroomDecision::Thrashing);
}

#[test]
fn thrash_window_counts_only_recent_compactions() {
    assert!(!thrash_open(&[], 50, 12, 2));
    assert!(!thrash_open(&[40], 50, 12, 2));
    assert!(thrash_open(&[40, 48], 50, 12, 2));
    // The older one ages out: round 38 is 12 rounds back, outside a 12-round window.
    assert!(!thrash_open(&[38, 48], 50, 12, 2));
    assert!(
        !thrash_open(&[40, 48], 50, 12, 0),
        "max 0 disables the breaker"
    );
}
#[test]
fn conversational_ceiling_preserves_prefix_and_allows_full_working_window() {
    let mut input = inputs();
    input.budget = 1_000_000;
    input.working_token_ceiling = 140_000;
    input.active_tokens = input.static_prefix_tokens + 139_999;
    assert_eq!(decide(input), HeadroomDecision::Hold);
    input.active_tokens += 1;
    assert_eq!(decide(input), HeadroomDecision::Working);
}
