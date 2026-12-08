#![cfg(unix)]

use jcode::{
    agent::Agent,
    auth::test_sandbox::AuthTestSandbox,
    config::{NamedProviderConfig, NamedProviderModelConfig},
    provider::Provider,
    session::Session,
    tool::Registry,
};
use jcode_provider_openrouter_runtime::OpenRouterProvider;
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

struct WireServer {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl WireServer {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = requests.clone();
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            'connections: while !stopped.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 4096];
                let header_end = loop {
                    let count = match stream.read(&mut chunk) {
                        Ok(0) => continue 'connections,
                        Ok(count) => count,
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue 'connections;
                        }
                        Err(error) => panic!("fixture request read: {error}"),
                    };
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(index) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                        break index + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&bytes[..header_end]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let post = headers.starts_with("POST ");
                while bytes.len() < header_end + length {
                    let count = stream.read(&mut chunk).unwrap();
                    assert_ne!(count, 0);
                    bytes.extend_from_slice(&chunk[..count]);
                }
                let (kind, response) = if post {
                    recorded.lock().unwrap().push(
                        serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap(),
                    );
                    (
                        "text/event-stream",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                } else {
                    ("application/json", "{\"data\":[]}")
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        Self {
            url,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn provider(&self) -> Arc<dyn Provider> {
        Arc::new(
            OpenRouterProvider::new_named_openai_compatible(
                "startup-fixture",
                &NamedProviderConfig {
                    base_url: self.url.clone(),
                    api_key: Some("fixture".into()),
                    default_model: Some("startup-test".into()),
                    models: vec![NamedProviderModelConfig {
                        id: "startup-test".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .unwrap(),
        )
    }
}

impl Drop for WireServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Err(error) = self.thread.take().unwrap().join() {
            assert!(
                std::thread::panicking(),
                "fixture server panicked: {error:?}"
            );
        }
    }
}

struct HookFixture {
    directory: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl HookFixture {
    fn new(body: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("startup.sh");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s %s %s\\n' \"$JCODE_HOOK_SESSION_ID\" \"$JCODE_HOOK_CWD\" \"$JCODE_HOOK_SOURCE\" >> '{}/runs'\n{body}\n", directory.path().display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let previous = [
            "JCODE_HOOK_STARTUP_CONTEXT",
            "JCODE_HOOK_STARTUP_CONTEXT_TIMEOUT_MS",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        unsafe {
            std::env::set_var("JCODE_HOOK_STARTUP_CONTEXT", script);
            std::env::set_var("JCODE_HOOK_STARTUP_CONTEXT_TIMEOUT_MS", "1000");
        }
        jcode::config::invalidate_config_cache();
        Self {
            directory,
            previous,
        }
    }

    fn runs(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("runs")).unwrap_or_default()
    }
}

impl Drop for HookFixture {
    fn drop(&mut self) {
        for (key, value) in &self.previous {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        jcode::config::invalidate_config_cache();
    }
}

const CONTEXT: &str = "ARCHITECTURE_LEDGER_SENTINEL";
const VALID_HOOK: &str = "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"startup_context\",\"additionalContext\":\"ARCHITECTURE_LEDGER_SENTINEL\"}}'";

#[tokio::test]
async fn startup_context_reaches_first_wire_request_and_survives_resume() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let hook = HookFixture::new(VALID_HOOK);
    let server = WireServer::new();
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent.set_working_dir(&hook.directory.path().to_string_lossy());
    agent.set_system_prompt("custom prompt");
    agent.run_once_capture("first").await.unwrap();
    assert!(
        server.requests.lock().unwrap()[0]
            .to_string()
            .contains(CONTEXT)
    );
    agent.run_once_capture("second").await.unwrap();
    let session = Session::load(agent.session_id()).unwrap();
    assert_eq!(
        Session::load_startup_stub(agent.session_id())
            .unwrap()
            .startup_context,
        session.startup_context
    );
    assert_eq!(
        Session::load_for_remote_startup(agent.session_id())
            .unwrap()
            .startup_context,
        session.startup_context
    );
    let id = session.id.clone();
    drop(agent);
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let mut resumed = Agent::new_with_session(provider, registry, session, None);
    resumed.run_once_capture("resumed").await.unwrap();
    assert!(
        server
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.to_string().contains(CONTEXT))
    );
    assert_eq!(hook.runs().lines().count(), 1);
    assert!(hook.runs().contains(&id));
    assert!(
        hook.runs()
            .contains(&hook.directory.path().display().to_string())
    );
    assert!(hook.runs().ends_with(" create\n"));
}

#[test]
fn startup_context_config_accepts_scalar_and_list() {
    let defaults = jcode::config::Config::default().hooks;
    assert!(defaults.startup_context.is_none());
    assert_eq!(defaults.startup_context_timeout_ms, 10_000);
    for value in ["\"ledger-start\"", "[\"ledger-start\", \"extra-context\"]"] {
        let config: jcode::config::Config = toml::from_str(&format!(
            "[hooks]\nstartup_context = {value}\nstartup_context_timeout_ms = 1234\n"
        ))
        .unwrap();
        assert_eq!(
            config.hooks.startup_context.as_ref().unwrap().first(),
            Some("ledger-start")
        );
        assert_eq!(config.hooks.startup_context_timeout_ms, 1234);
        let restored: jcode::config::Config =
            toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.hooks.startup_context, config.hooks.startup_context);
    }
}

#[tokio::test]
async fn startup_context_invalid_resume_cache_is_refreshed() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let hook = HookFixture::new(VALID_HOOK);
    let server = WireServer::new();
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent.set_working_dir(&hook.directory.path().to_string_lossy());
    agent.run_once_capture("first").await.unwrap();
    let session = Session::load(agent.session_id()).unwrap();
    drop(agent);
    for invalid_field in ["session", "cwd", "commands"] {
        let mut stale = session.clone();
        let cache = stale.startup_context.as_mut().unwrap();
        cache.context = "STALE_CONTEXT_MUST_NOT_REACH_PROVIDER".to_string();
        match invalid_field {
            "session" => cache.session_id = "different-session".to_string(),
            "cwd" => cache.cwd = Some("different-cwd".to_string()),
            _ => cache.commands = vec!["different-command".to_string()],
        }
        let provider = server.provider();
        let registry = Registry::new(provider.clone()).await;
        let mut resumed = Agent::new_with_session(provider, registry, stale, None);
        resumed.run_once_capture("resume stale").await.unwrap();
        let requests = server.requests.lock().unwrap();
        let request = requests.last().unwrap().to_string();
        assert!(request.contains(CONTEXT), "{invalid_field}");
        assert!(
            !request.contains("STALE_CONTEXT_MUST_NOT_REACH_PROVIDER"),
            "{invalid_field}"
        );
    }
    assert_eq!(hook.runs().lines().count(), 4);
    assert_eq!(
        hook.runs()
            .lines()
            .filter(|line| line.ends_with(" resume"))
            .count(),
        3
    );
}

#[tokio::test]
async fn startup_context_failures_prevent_wire_requests() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    for body in [
        "exit 9",
        "printf not-json",
        "printf '\\377'",
        "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"startup_context\",\"additionalContext\":42}}'",
        "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"startup_context\",\"additionalContext\":\"context\"}} trailing'",
        "sleep 2",
        "printf '{}'",
        "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"wrong\",\"additionalContext\":\"bad\"}}'",
    ] {
        let hook = HookFixture::new(body);
        let server = WireServer::new();
        let provider = server.provider();
        let registry = Registry::new(provider.clone()).await;
        let mut agent = Agent::new(provider, registry);
        agent.set_working_dir(&hook.directory.path().to_string_lossy());
        let error = agent
            .run_once_capture("must not reach provider")
            .await
            .expect_err(body);
        assert!(error.to_string().contains("startup_context"), "{error:#}");
        assert!(server.requests.lock().unwrap().is_empty(), "{body}");
        assert_eq!(hook.runs().lines().count(), 1);
    }
}

#[tokio::test]
async fn startup_context_empty_stdout_is_cached() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let hook = HookFixture::new("exit 0");
    let server = WireServer::new();
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent.set_working_dir(&hook.directory.path().to_string_lossy());
    agent.run_once_capture("first").await.unwrap();
    agent.run_once_capture("second").await.unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    assert_eq!(hook.runs().lines().count(), 1);
}

#[tokio::test]
async fn startup_context_streaming_is_fail_closed() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    for (body, succeeds) in [(VALID_HOOK, true), ("exit 9", false)] {
        let hook = HookFixture::new(body);
        let server = WireServer::new();
        let provider = server.provider();
        let registry = Registry::new(provider.clone()).await;
        let mut agent = Agent::new(provider, registry);
        agent.set_working_dir(&hook.directory.path().to_string_lossy());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = agent
            .run_once_streaming_mpsc("first", vec![], None, tx)
            .await;
        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), usize::from(succeeds));
        if succeeds {
            assert!(requests[0].to_string().contains(CONTEXT));
        }
        assert_eq!(hook.runs().lines().count(), 1);
    }
}

#[tokio::test]
async fn startup_context_survives_real_compaction_without_rerunning_hook() {
    let _sandbox = AuthTestSandbox::new().unwrap();
    let hook = HookFixture::new(VALID_HOOK);
    let server = WireServer::new();
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let compaction = registry.compaction();
    compaction
        .write()
        .await
        .set_compaction_provider(Some(provider.clone()));
    let mut agent = Agent::new(provider, registry);
    agent.set_working_dir(&hook.directory.path().to_string_lossy());
    assert!(!agent.request_manual_compaction().1);
    assert!(server.requests.lock().unwrap().is_empty());
    for _ in 0..8 {
        agent
            .run_once_capture(&"history ".repeat(200))
            .await
            .unwrap();
    }
    {
        let mut manager = compaction.write().await;
        manager.set_budget(1000);
        manager.update_observed_input_tokens(500);
    }
    let (message, started) = agent.request_manual_compaction();
    assert!(started, "{message}");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if agent.poll_compaction_completion_event().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let session = Session::load(agent.session_id()).unwrap();
    assert!(session.compaction.is_some());
    assert_eq!(session.startup_context.as_ref().unwrap().context, CONTEXT);
    agent.run_once_capture("after compaction").await.unwrap();
    assert!(
        server
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains(CONTEXT)
    );
    assert_eq!(hook.runs().lines().count(), 1);
    drop(agent);
    let provider = server.provider();
    let registry = Registry::new(provider.clone()).await;
    let mut resumed = Agent::new_with_session(provider, registry, session, None);
    resumed
        .run_once_capture("resumed compacted session")
        .await
        .unwrap();
    assert!(
        server
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains(CONTEXT)
    );
    assert_eq!(hook.runs().lines().count(), 1);
}
