#![cfg(unix)]
#[path = "../../jcode-harness-api/tests/support/boundary_fixture.rs"]
mod boundary_fixture;
use boundary_fixture::OwnerFixture;
use jcode_harness_api::{
    API_VERSION_MAJOR, ApiEvent, ApiRequest, ClientFrame, ServerFrame, read_frame, write_frame,
};
use jcode_sdk::{ConnectOptions, JcodeClient, Transport};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

struct Pair(UnixStream);
impl Transport for Pair {
    fn split(
        self: Box<Self>,
    ) -> jcode_sdk::Result<(Box<dyn BufRead + Send>, Box<dyn Write + Send>)> {
        Ok((
            Box::new(BufReader::new(self.0.try_clone().unwrap())),
            Box::new(self.0),
        ))
    }
}
fn server() -> (Box<dyn Transport>, Arc<AtomicUsize>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(theirs.try_clone().unwrap());
        let mut writer = theirs;
        while let Ok(frame) = read_frame::<_, ClientFrame>(&mut reader) {
            seen.fetch_add(1, Ordering::SeqCst);
            let event = if matches!(frame.request, ApiRequest::Hello { .. }) {
                ApiEvent::HelloOk {
                    version: API_VERSION_MAJOR,
                    server: "fixture".into(),
                    capabilities: vec![],
                }
            } else {
                ApiEvent::Pong
            };
            if write_frame(
                &mut writer,
                &ServerFrame {
                    v: API_VERSION_MAJOR,
                    reply_to: Some(frame.id),
                    event,
                },
            )
            .is_err()
            {
                break;
            }
        }
    });
    (Box::new(Pair(ours)), count)
}
fn options() -> ConnectOptions {
    ConnectOptions {
        ensure_runtime: false,
        request_timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    }
}

#[test]
fn managed_sdk_refuses_missing_unapproved_and_drift_before_handshake() {
    let owner = OwnerFixture::new(env!("CARGO_PKG_NAME"), "typed_sdk");
    let approved = owner.entry();
    for entry in [
        serde_json::json!({"owner_denied":true}),
        serde_json::json!({}),
        {
            let mut entry = approved.clone();
            entry["approved"] = false.into();
            entry
        },
        {
            let mut entry = approved.clone();
            entry["version"] = "drift".into();
            entry
        },
    ] {
        owner.set(entry);
        let (transport, seen) = server();
        let error = JcodeClient::connect_with_managed(transport, options(), owner.boundary())
            .err()
            .expect("managed boundary must refuse before handshake");
        assert!(
            error.message.contains("managed boundary admission denied"),
            "expected approval denial, got {error:?}"
        );
        assert_eq!(seen.load(Ordering::SeqCst), 0);
    }
    std::fs::remove_file(owner.root.join("config.json")).unwrap();
    let (transport, seen) = server();
    assert!(JcodeClient::connect_with_managed(transport, options(), owner.boundary()).is_err());
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

#[test]
fn managed_sdk_rechecks_request_and_notify_and_unmanaged_stays_available() {
    let owner = OwnerFixture::new(env!("CARGO_PKG_NAME"), "typed_sdk");
    let (transport, seen) = server();
    let client = JcodeClient::connect_with_managed(transport, options(), owner.boundary()).unwrap();
    client.request(ApiRequest::Ping).unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    owner.set(serde_json::json!({"owner_denied":true}));
    assert!(client.request(ApiRequest::Ping).is_err());
    assert!(client.notify(ApiRequest::Ping).is_err());
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    let (transport, _) = server();
    JcodeClient::connect_with(transport, options())
        .unwrap()
        .request(ApiRequest::Ping)
        .unwrap();
}
