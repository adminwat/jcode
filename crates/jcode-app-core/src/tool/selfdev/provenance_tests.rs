use super::*;

#[test]
fn recovery_budget_is_policy_driven_and_fresh_builds_do_not_consume_it() {
    let mut source = MergedSource {
        merged_head: "synthetic-merged-commit".into(),
        max_recovery_rebuilds: 2,
        repo: PathBuf::new(),
        short_hash: String::new(),
        git_date: String::new(),
        recovery_required: true,
    };
    let mut attempts = std::collections::HashMap::new();
    for _ in 0..source.max_recovery_rebuilds {
        reserve(&mut attempts, &source).unwrap();
    }
    assert!(reserve(&mut attempts, &source).is_err());
    source.recovery_required = false;
    reserve(&mut attempts, &source).unwrap();
    assert_eq!(attempts[&source.merged_head], source.max_recovery_rebuilds);
    source.recovery_required = true;
    source.merged_head = "next-synthetic-commit".into();
    source.max_recovery_rebuilds = 0;
    assert!(reserve(&mut attempts, &source).is_err());
}
