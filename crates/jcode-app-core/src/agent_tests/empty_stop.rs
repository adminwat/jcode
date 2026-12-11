use super::*;

#[derive(Clone, Default)]
struct EmptyStopProvider {
    calls: Arc<std::sync::Mutex<usize>>,
}

#[async_trait]
impl Provider for EmptyStopProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        let (tx, rx) = tokio_mpsc::channel(8);
        tokio::spawn(async move {
            if call > 1 {
                let _ = tx
                    .send(Ok(StreamEvent::TextDelta("recovered".into())))
                    .await;
            }
            let _ = tx
                .send(Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("stop".into()),
                }))
                .await;
        });
        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn empty_stop_continues_in_both_turn_loops() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("routing-policy.json");
    let policy = serde_json::json!({"invariants": {
        "empty_stop": {"max_empty_stop_retries": 1},
        "directive": {
            "schema_version": 1, "precedence": "latest_user",
            "mode_pattern": r"(?im)^execution mode:\s*([^\r\n]+)",
            "default_mode": "Unspecified", "inherit_mode_without_declaration": true,
            "reject_summary_mode_change": true,
            "authority_template": "Execution Mode: {execution_mode}\nHash: {directive_hash}\n{directive}",
            "telemetry": {"hook": "directive", "transition": "mode_transition", "continuity": "continuity", "rejected": "rejected"}
        }
    }});
    std::fs::write(&path, policy.to_string()).unwrap();
    let previous = std::env::var_os("JCODE_ROUTING_POLICY");
    unsafe {
        std::env::set_var("JCODE_ROUTING_POLICY", &path);
    }
    let mut results = Vec::new();
    for streaming in [false, true] {
        let fixture = EmptyStopProvider::default();
        let calls = fixture.calls.clone();
        let provider: Arc<dyn Provider> = Arc::new(fixture);
        let registry = Registry::new(provider.clone()).await;
        let mut agent = Agent::new(provider, registry);
        let result = if streaming {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let result = agent
                .run_once_streaming_mpsc("continue task", Vec::new(), None, tx)
                .await;
            let mut text = String::new();
            while let Ok(event) = rx.try_recv() {
                if let ServerEvent::TextDelta { text: delta } = event {
                    text.push_str(&delta);
                }
            }
            result.map(|_| text)
        } else {
            agent.run_once_capture("continue task").await
        };
        results.push((result, *calls.lock().unwrap()));
    }
    unsafe {
        match previous {
            Some(value) => std::env::set_var("JCODE_ROUTING_POLICY", value),
            None => std::env::remove_var("JCODE_ROUTING_POLICY"),
        }
    }
    for (result, calls) in results {
        assert!(result.unwrap().contains("recovered"));
        assert_eq!(calls, 2);
    }
}
