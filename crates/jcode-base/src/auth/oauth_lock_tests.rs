//! Child-process regression tests for the real refresh coordinator.
use super::{
    oauth_lock::{self, Policy},
    refresh_coordinator::single_flight_with_policy,
};
use std::{path::Path, process::Command, time::Duration};

fn policy(root: &Path) -> Policy {
    Policy {
        directory: root.join("locks"),
        timeout: Duration::from_millis(150),
        poll: Duration::from_millis(2),
    }
}

#[test]
fn oauth_refresh_process_child() {
    let Some(root) = std::env::var_os("JCODE_OAUTH_LOCK_TEST_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Parent owns this account lock. A separate process must time out without refreshing.
        let result = single_flight_with_policy(
            "fixture:account".into(),
            policy(&root),
            || None::<String>,
            |_| false,
            |_| async { panic!("serialization removed") },
        )
        .await;
        assert!(result.unwrap_err().to_string().contains("timeout"));
        std::fs::write(root.join("contended"), "ready").unwrap();
        while !root.join("released").exists() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let result = single_flight_with_policy(
            "fixture:account".into(),
            policy(&root),
            || Some(std::fs::read_to_string(root.join("credentials")).unwrap()),
            |stored| stored == "rotated",
            |_| async { panic!("persisted rotation was not reread/reused") },
        )
        .await
        .unwrap();
        assert_eq!(result, "rotated");
    });
}

#[test]
fn oauth_refresh_process_serialization_and_rotation_reuse() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(root.join("credentials"), "expired").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let guard = runtime
        .block_on(oauth_lock::acquire(
            &policy(root),
            "fixture:account",
            tokio::time::Instant::now() + Duration::from_secs(1),
        ))
        .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "auth::oauth_lock_tests::oauth_refresh_process_child",
            "--nocapture",
        ])
        .env("JCODE_OAUTH_LOCK_TEST_ROOT", root)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !root.join("contended").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child exited early: {status}");
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            panic!("child handshake timeout");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::fs::write(root.join("credentials"), "rotated").unwrap();
    drop(guard);
    std::fs::write(root.join("released"), "ready").unwrap();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            panic!("child completion timeout");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn oauth_refresh_policy_rejects_missing_and_invalid_bounds() {
    assert!(Policy::parse(&serde_json::json!({})).is_err());
    for (timeout, poll) in [(0, 1), (1, 0), (1, 2)] {
        assert!(
            Policy::parse(&serde_json::json!({"invariants":{"oauth_refresh_lock":{
                "lock_dir":"/fixture/locks", "timeout_ms":timeout, "poll_interval_ms":poll
            }}}))
            .is_err()
        );
    }
    assert!(
        Policy::parse(&serde_json::json!({"invariants":{"oauth_refresh_lock":{
            "lock_dir":"relative", "timeout_ms":100, "poll_interval_ms":1
        }}}))
        .is_err()
    );
}
