#[test]
fn startup_wire_efforts_exclude_meta_effort() {
    let policy = Policy::from_json(POLICY).unwrap();
    assert_eq!(
        policy.startup_effort_levels(vec!["medium".into(), "swarm".into()]),
        Some(vec!["medium".into()])
    );
    assert_eq!(policy.startup_effort_levels(vec!["swarm".into()]), None);
    assert_eq!(policy.startup_effort_levels(Vec::new()), Some(Vec::new()));
}

#[test]
fn failover_qualification_rejects_unapproved_and_floors_effort() {
    let mut policy = Policy::from_json(POLICY).unwrap();
    let mut target = route("m-approved", "openai-oauth@fixture", "", None, 0);
    let metadata = policy
        .models
        .get_mut(&(target.provider.clone(), target.model.clone()))
        .unwrap();
    metadata.supported_effort_levels = vec!["low".into(), "high".into()];
    metadata.approved = false;
    assert_eq!(policy.failover_effort(&target, None, Some("medium")), None);
    policy
        .models
        .get_mut(&(target.provider.clone(), target.model.clone()))
        .unwrap()
        .approved = true;
    assert_eq!(
        policy.failover_effort(&target, None, Some("medium")),
        Some(Some("low".into()))
    );
    assert_eq!(policy.failover_effort(&target, None, Some("minimal")), None);
    target.api_method.clear();
    assert_eq!(policy.failover_effort(&target, None, Some("medium")), None);
}
