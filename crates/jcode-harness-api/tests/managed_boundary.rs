#[path = "support/boundary_fixture.rs"]
mod boundary_fixture;
use boundary_fixture::OwnerFixture;
use jcode_harness_api::{ApiRequest, HarnessClient};
use serde_json::json;
use std::io::Cursor;

#[test]
#[ignore = "requires explicit BOUNDARY_TEST_CONFIG and BOUNDARY_TEST_ID"]
fn real_registry_owner_denies_dispatch_without_bytes() {
    let boundary = jcode_harness_api::ManagedBoundary::new(
        std::env::var_os("BOUNDARY_TEST_CONFIG").expect("explicit owner config"),
        std::env::var("BOUNDARY_TEST_ID").expect("explicit registry identifier"),
    );
    let mut output = Vec::new();
    let error = HarnessClient::new_managed(Cursor::new([]), &mut output, boundary)
        .send(ApiRequest::Ping)
        .unwrap_err();
    assert!(matches!(error, jcode_harness_api::FrameError::Io(ref cause)
        if cause.kind() == std::io::ErrorKind::PermissionDenied));
    assert!(output.is_empty());
}

#[test]
fn owner_timeout_is_bounded_and_unmanaged_dispatch_has_no_owner_dependency() {
    let owner = OwnerFixture::new(env!("CARGO_PKG_NAME"), "worker_protocol");
    std::fs::write(
        owner.root.join("scripts/control-plane.py"),
        "import time\ntime.sleep(30)\n",
    )
    .unwrap();
    let start = std::time::Instant::now();
    let error = owner
        .boundary()
        .admit(
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            "worker_protocol",
        )
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    let mut output = Vec::new();
    let start = std::time::Instant::now();
    let mut client = HarnessClient::new(Cursor::new([]), &mut output);
    for _ in 0..1000 {
        client.send(ApiRequest::Ping).unwrap();
    }
    eprintln!(
        "unmanaged 1000 dispatches: {:?}; owner not invoked",
        start.elapsed()
    );
}

#[test]
fn managed_dispatch_refuses_missing_unapproved_and_drift_without_bytes() {
    let owner = OwnerFixture::new(env!("CARGO_PKG_NAME"), "worker_protocol");
    let approved = owner.entry();
    for entry in [
        json!({"owner_denied":true}),
        json!({}),
        {
            let mut value = approved.clone();
            value["approved"] = json!(false);
            value
        },
        {
            let mut value = approved.clone();
            value["version"] = json!("drift");
            value
        },
        {
            let mut value = approved.clone();
            value["kind"] = json!("typed_sdk");
            value
        },
    ] {
        owner.set(entry);
        let mut output = Vec::new();
        let mut client = HarnessClient::new_managed(Cursor::new([]), &mut output, owner.boundary());
        assert!(client.send(ApiRequest::Ping).is_err());
        assert!(output.is_empty(), "denied dispatch wrote bytes");
    }
    std::fs::remove_file(owner.root.join("config.json")).unwrap();
    let mut output = Vec::new();
    assert!(
        HarnessClient::new_managed(Cursor::new([]), &mut output, owner.boundary())
            .send(ApiRequest::Ping)
            .is_err()
    );
    assert!(output.is_empty());
}

#[test]
fn approved_dispatch_rechecks_revocation_and_unmanaged_flow_stays_available() {
    let owner = OwnerFixture::new(env!("CARGO_PKG_NAME"), "worker_protocol");
    let mut output = Vec::new();
    {
        let mut client = HarnessClient::new_managed(Cursor::new([]), &mut output, owner.boundary());
        assert_eq!(client.send(ApiRequest::Ping).unwrap(), 1);
        owner.set(json!({"owner_denied":true}));
        assert!(client.send(ApiRequest::Ping).is_err());
    }
    assert_eq!(output.iter().filter(|&&b| b == b'\n').count(), 1);
    assert_eq!(
        HarnessClient::new(Cursor::new([]), &mut output)
            .send(ApiRequest::Ping)
            .unwrap(),
        1
    );
    assert_eq!(output.iter().filter(|&&b| b == b'\n').count(), 2);
}
