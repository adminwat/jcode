// Policy-bounded transport recovery, end to end through the public `Provider::complete`.
// Synthetic loopback servers only; no live account, model, or transcript data.

/// Write a routing policy into an isolated JCODE_HOME and point discovery at it.
struct PolicyHome {
    dir: tempfile::TempDir,
    _home: EnvVarGuard,
    _policy: EnvVarGuard,
}

impl PolicyHome {
    fn new(transport: Option<Value>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = serde_json::json!({"tiers": {}, "invariants": {}});
        if let Some(t) = transport {
            doc["invariants"]["transport"] = t;
        }
        let path = dir.path().join("routing-policy.json");
        std::fs::write(&path, doc.to_string()).unwrap();
        let home = EnvVarGuard::set_path("JCODE_HOME", dir.path());
        let policy = EnvVarGuard::set_path("JCODE_ROUTING_POLICY", &path);
        Self {
            dir,
            _home: home,
            _policy: policy,
        }
    }

    fn ledger(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("logs/hook-telemetry.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|row| row["hook"] == "transport")
            .collect()
    }

    fn events(&self) -> Vec<String> {
        self.ledger()
            .iter()
            .map(|row| row["event"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

fn transport_block(persistent: u64, stateless: u64) -> Value {
    serde_json::json!({
        "cooldown_base_s": 30, "cooldown_max_s": 600, "jitter_fraction": 0.2,
        "context_ceiling_tokens": {"persistent": persistent, "stateless": stateless}
    })
}

/// Read one HTTP request (headers + body) from a loopback client.
async fn read_http_request(tcp: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    use tokio::io::AsyncReadExt;
    let mut data = Vec::new();
    loop {
        let mut buf = [0; 8192];
        let n = tcp.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&data[..end]).to_string();
            let length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse::<usize>()
                        .ok()
                })
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return (headers, data[end + 4..end + 4 + length].to_vec());
            }
        }
    }
    (String::from_utf8_lossy(&data).to_string(), Vec::new())
}

#[derive(Default)]
struct Seen {
    ws_upgrades: usize,
    https_bodies: Vec<Value>,
    ws_requests: Vec<Value>,
}

/// One loopback endpoint serving both transports. While `refuse_ws` is set, websocket
/// upgrades are answered 503 (a real handshake failure); otherwise they are accepted.
fn spawn_dual_server(
    listener: tokio::net::TcpListener,
    refuse_ws: Arc<std::sync::atomic::AtomicBool>,
    seen: Arc<std::sync::Mutex<Seen>>,
) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncWriteExt;
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let refuse_ws = Arc::clone(&refuse_ws);
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut peek = [0u8; 4096];
                let n = tcp.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]).to_ascii_lowercase();
                if head.contains("upgrade: websocket") {
                    seen.lock().unwrap().ws_upgrades += 1;
                    if refuse_ws.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = read_http_request(&mut tcp).await;
                        let _ = tcp
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    while let Some(Ok(msg)) = ws.next().await {
                        match msg {
                            WsMessage::Text(text) => {
                                let req: Value = serde_json::from_str(&text).unwrap();
                                seen.lock().unwrap().ws_requests.push(req);
                                for event in [
                                    serde_json::json!({"type":"response.created","response":{"id":"resp_ws"}}),
                                    serde_json::json!({"type":"response.output_text.delta","delta":"ws"}),
                                    serde_json::json!({"type":"response.completed","response":{"id":"resp_ws","status":"completed","output":[]}}),
                                ] {
                                    ws.send(WsMessage::Text(event.to_string())).await.unwrap();
                                }
                            }
                            WsMessage::Ping(p) => {
                                let _ = ws.send(WsMessage::Pong(p)).await;
                            }
                            WsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                    return;
                }
                let (headers, body) = read_http_request(&mut tcp).await;
                if headers.starts_with("GET /v1/models") {
                    let _ = tcp.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}").await;
                    return;
                }
                if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                    seen.lock().unwrap().https_bodies.push(v);
                }
                let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"https\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
                let _ = tcp
                    .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len()).as_bytes())
                    .await;
            });
        }
    })
}

async fn complete_text(provider: &OpenAIProvider, prompt: &str) -> String {
    let messages = [ChatMessage::user(prompt)];
    let mut stream = provider
        .complete(&messages, &[], "static system prefix", None)
        .await
        .unwrap();
    let mut text = String::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = stream.next().await {
            match event.unwrap() {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::RetryRollback { .. } => text.clear(),
                _ => {}
            }
        }
    })
    .await
    .expect("completion finished");
    text
}

async fn auto_provider() -> (OpenAIProvider, String) {
    let provider = OpenAIProvider::new(prewarm_test_credentials());
    *provider.credentials.write().await = prewarm_test_credentials();
    *provider.model.write().await = "transport-fixture-model".into();
    provider.set_transport("auto").unwrap();
    // Key on the model the request will carry: a catalog cached by an earlier test in the same
    // process may substitute an available model for the fixture name.
    let model = provider.model_id().await;
    // Isolate from cooldown state left by other tests sharing the process-wide maps.
    clear_websocket_cooldown(&provider.websocket_cooldowns, &model).await;
    provider.websocket_failure_streaks.write().await.remove(&model);
    (provider, model)
}

#[tokio::test]
async fn transport_policy_degrades_cools_down_and_promotes_back_to_persistent() {
    let _lock = jcode_base::storage::lock_test_env();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let home = PolicyHome::new(Some(transport_block(120_000, 120_000)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _base = EnvVarGuard::set("JCODE_OPENAI_API_BASE", &format!("http://{addr}/v1"));
    let _prewarm = EnvVarGuard::set("JCODE_OPENAI_PREWARM", "0");
    jcode_base::config::invalidate_config_cache();
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let seen = Arc::new(std::sync::Mutex::new(Seen::default()));
    let server = spawn_dual_server(listener, Arc::clone(&refuse), Arc::clone(&seen));
    let (provider, model) = auto_provider().await;

    // Turn 1: handshake refused -> stateless fallback, policy-bounded cooldown.
    assert_eq!(complete_text(&provider, "turn one").await, "https");
    let remaining = websocket_cooldown_remaining(&provider.websocket_cooldowns, &model)
        .await
        .expect("degraded model is cooling down");
    assert!(
        remaining <= Duration::from_secs(30) && remaining >= Duration::from_secs(23),
        "cooldown comes from the policy (base 30s, jitter 0.2): {remaining:?}"
    );
    assert_eq!(home.events(), ["degraded", "cooldown"]);
    let cooldown_row = &home.ledger()[1];
    assert_eq!(cooldown_row["cooldown_base_s"], 30);
    assert_eq!(cooldown_row["streak"], 1);

    // Turn 2, still cooling down: no reconnect storm, stays stateless without probing.
    let upgrades_before = seen.lock().unwrap().ws_upgrades;
    assert_eq!(complete_text(&provider, "turn two").await, "https");
    assert_eq!(
        seen.lock().unwrap().ws_upgrades,
        upgrades_before,
        "no websocket probe while the cooldown holds"
    );

    // Cooldown expires and the endpoint recovers: the next turn probes and re-promotes.
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    set_websocket_cooldown_for(&provider.websocket_cooldowns, &model, Duration::ZERO).await;
    assert_eq!(complete_text(&provider, "turn three").await, "ws");
    assert_eq!(home.events(), ["degraded", "cooldown", "promoted"]);
    let promoted = home.ledger().pop().unwrap();
    assert_eq!(promoted["to"], "persistent");
    assert_eq!(promoted["cleared_streak"], 1);
    assert!(
        provider
            .websocket_failure_streaks
            .read()
            .await
            .get(&model)
            .is_none(),
        "promotion clears the streak"
    );

    // Steady state on the persistent transport writes no further transitions.
    assert_eq!(complete_text(&provider, "turn four").await, "ws");
    assert_eq!(home.events().len(), 3);
    server.abort();
}

#[tokio::test]
async fn transport_policy_missing_fails_closed_to_stateless_without_probing() {
    let _lock = jcode_base::storage::lock_test_env();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let home = PolicyHome::new(None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _base = EnvVarGuard::set("JCODE_OPENAI_API_BASE", &format!("http://{addr}/v1"));
    let _prewarm = EnvVarGuard::set("JCODE_OPENAI_PREWARM", "0");
    jcode_base::config::invalidate_config_cache();
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::new(std::sync::Mutex::new(Seen::default()));
    let server = spawn_dual_server(listener, refuse, Arc::clone(&seen));
    let (provider, model) = auto_provider().await;

    assert_eq!(complete_text(&provider, "no policy").await, "https");
    assert_eq!(
        seen.lock().unwrap().ws_upgrades,
        0,
        "auto mode must not open a persistent socket without a transport policy"
    );
    let rows = home.ledger();
    assert_eq!(home.events(), ["policy_unavailable"]);
    assert!(
        rows[0]["reason"]
            .as_str()
            .unwrap()
            .contains("invariants.transport missing")
    );
    // A missing policy is not a degradation: no cooldown is invented.
    assert!(
        websocket_cooldown_remaining(&provider.websocket_cooldowns, &model)
            .await
            .is_none()
    );

    // An explicit operator choice of websocket is not overridden by the policy gate.
    provider.set_transport("websocket").unwrap();
    assert_eq!(complete_text(&provider, "explicit").await, "ws");
    server.abort();
}

#[tokio::test]
async fn transport_ceiling_changes_only_context_management_never_the_cached_prefix() {
    let _lock = jcode_base::storage::lock_test_env();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    // Distinct ceilings make each transport's request observable.
    let _home = PolicyHome::new(Some(transport_block(90_000, 60_000)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _base = EnvVarGuard::set("JCODE_OPENAI_API_BASE", &format!("http://{addr}/v1"));
    let _prewarm = EnvVarGuard::set("JCODE_OPENAI_PREWARM", "0");
    let _mode = EnvVarGuard::set("JCODE_OPENAI_NATIVE_COMPACTION_MODE", "auto");
    jcode_base::config::invalidate_config_cache();
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let seen = Arc::new(std::sync::Mutex::new(Seen::default()));
    let server = spawn_dual_server(listener, Arc::clone(&refuse), Arc::clone(&seen));
    let (provider, model) = auto_provider().await;

    assert_eq!(complete_text(&provider, "same prompt").await, "https");
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    set_websocket_cooldown_for(&provider.websocket_cooldowns, &model, Duration::ZERO).await;
    assert_eq!(complete_text(&provider, "same prompt").await, "ws");

    let seen = seen.lock().unwrap();
    let https = seen.https_bodies.last().expect("stateless request").clone();
    let ws = seen.ws_requests.last().expect("persistent request").clone();
    assert_eq!(
        https["context_management"][0]["compact_threshold"], 60_000,
        "stateless transport uses its policy ceiling"
    );
    assert_eq!(
        ws["context_management"][0]["compact_threshold"], 90_000,
        "persistent transport uses its policy ceiling"
    );
    for key in ["instructions", "tools", "input", "prompt_cache_key", "model"] {
        assert_eq!(
            https[key], ws[key],
            "the cached prefix field `{key}` must be identical across transports"
        );
    }
    server.abort();
}

/// Open file descriptors of this process (Unix). Counting entries of the fd directory is the
/// same observation `lsof -p` makes, without a subprocess.
#[cfg(unix)]
fn open_fd_count() -> usize {
    let dir = if cfg!(target_os = "macos") {
        "/dev/fd"
    } else {
        "/proc/self/fd"
    };
    std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_dropped_persistent_sockets_leak_no_descriptors_or_tasks() {
    let _lock = jcode_base::storage::lock_test_env();
    const SESSIONS: usize = 24;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // The server accepts every socket, holds them until told, then drops each connection
    // abruptly (no close frame), the way a load balancer or idle reaper does.
    let (drop_tx, drop_rx) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(async move {
        let mut peers = Vec::new();
        for _ in 0..SESSIONS {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut drop_rx = drop_rx.clone();
            // Answer keepalive pings until the drop signal, then vanish without a close frame.
            peers.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = drop_rx.changed() => return,
                        msg = ws.next() => match msg {
                            Some(Ok(WsMessage::Ping(p))) => {
                                let _ = ws.send(WsMessage::Pong(p)).await;
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        },
                    }
                }
            }));
        }
        for peer in peers {
            let _ = peer.await;
        }
    });

    let baseline = open_fd_count();
    let mut sessions = Vec::new();
    for _ in 0..SESSIONS {
        let (ws_stream, _) = connect_ws(format!("ws://{addr}")).await.unwrap();
        let connected_at = Instant::now();
        let persistent = Arc::new(Mutex::new(Some(PersistentWsState {
            ws_stream,
            identity: openai_websocket_prewarm::prewarm_identity(
                &prewarm_test_credentials(),
                None,
                None,
            ),
            cache_key: None,
            last_response_id: "resp".into(),
            connected_at,
            // Old enough that every keepalive tick runs a real ping round trip.
            last_activity_at: connected_at - Duration::from_secs(60),
            last_response_completed_at: connected_at,
            message_count: 1,
            last_input_item_count: 0,
            last_response_output: Vec::new(),
            last_input_item_hashes: vec![],
        })));
        let keepalive = spawn_persistent_ws_keepalive_with_interval(
            Arc::downgrade(&persistent),
            connected_at,
            "fixture".into(),
            Duration::from_millis(5),
        );
        sessions.push((persistent, keepalive));
    }
    // Server pings are answered, so every keepalive stays healthy until the drop.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let opened = open_fd_count();
    assert!(
        opened >= baseline + SESSIONS,
        "every session holds a live socket (baseline {baseline}, opened {opened})"
    );
    for (persistent, _) in &sessions {
        assert!(persistent.lock().await.is_some(), "healthy sockets stay reusable");
    }
    drop_tx.send(true).unwrap();
    server.await.unwrap();

    // Every keepalive must observe the drop, invalidate its slot, and exit on its own. A pong
    // resets the idle clock, so a keepalive skips the ping for up to the healthcheck idle window
    // (15s) after its last pong; detection is bounded by that window plus one healthcheck.
    for (persistent, keepalive) in &mut sessions {
        tokio::time::timeout(Duration::from_secs(20), keepalive)
            .await
            .expect("keepalive task exits after the socket drops (no orphan task)")
            .expect("keepalive task did not panic");
        assert!(
            persistent.lock().await.is_none(),
            "a dropped socket is never left reusable"
        );
    }
    drop(sessions);
    // Socket teardown is synchronous on drop; allow the runtime one tick to finish reclaiming.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let after = open_fd_count();
    assert!(
        after <= baseline,
        "leaked {} file descriptors across {SESSIONS} dropped sessions (baseline {baseline}, after {after})",
        after.saturating_sub(baseline)
    );
}
