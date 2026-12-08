use super::*;

/// Spawn `script` exactly as a background task does (own session/process group,
/// stdin closed, piped output) and stream it through the reaping helper.
async fn run_reaped(
    script: &str,
    limits: BackgroundLimits,
) -> (BackgroundEnd, Option<std::process::ExitStatus>, String) {
    let mut cmd = build_shell_command(script);
    cmd.kill_on_drop(true);
    configure_background_command_stdio(&mut cmd);
    let child = cmd.spawn().expect("spawn background probe");
    let dir = tempfile::tempdir().expect("temp dir");
    let output_path = dir.path().join("out.txt");
    let mut file = tokio::fs::File::create(&output_path)
        .await
        .expect("output file");
    let (end, status) = tokio::time::timeout(
        Duration::from_secs(10),
        stream_and_reap_background(child, limits, &output_path, &mut file),
    )
    .await
    .expect(
        "a background task must end when its command exits, even if a descendant holds the pipes",
    )
    .expect("stream background output");
    file.flush().await.ok();
    let output = tokio::fs::read_to_string(&output_path)
        .await
        .unwrap_or_default();
    (end, status, output)
}

async fn assert_process_gone(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if !crate::platform::is_process_running(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("descendant process {pid} survived the background task's process-group reap");
}

#[tokio::test]
async fn background_task_ends_and_reaps_a_descendant_holding_the_pipes() {
    // The primary command exits at once, leaving a child that inherited both
    // pipes and never closes them. Ending on pipe EOF hangs forever here.
    let (end, status, output) = run_reaped(
        "sleep 300 & echo \"desc=$!\"; echo primary-done",
        BackgroundLimits::default(),
    )
    .await;
    assert_eq!(end, BackgroundEnd::Exited);
    assert!(
        status.is_some_and(|s| s.success()),
        "primary exit status kept: {status:?}"
    );
    assert!(
        output.contains("primary-done"),
        "output written before exit is kept: {output}"
    );
    let pid: u32 = output
        .lines()
        .find_map(|l| l.strip_prefix("desc="))
        .expect("descendant pid line")
        .trim()
        .parse()
        .expect("numeric pid");
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn background_runtime_limit_kills_the_whole_group() {
    let (end, _, output) = run_reaped(
        "sleep 300 & echo \"desc=$!\"; sleep 300",
        BackgroundLimits {
            runtime: Some(Duration::from_millis(300)),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(end, BackgroundEnd::RuntimeLimit);
    let pid: u32 = output
        .lines()
        .find_map(|l| l.strip_prefix("desc="))
        .expect("descendant pid line")
        .trim()
        .parse()
        .expect("numeric pid");
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn background_idle_limit_fires_only_after_silence() {
    // Output every 100ms for ~600ms keeps resetting a 400ms idle limit, then
    // the command goes silent and the limit fires.
    let (end, _, output) = run_reaped(
        "for i in 1 2 3 4 5 6; do echo tick$i; sleep 0.1; done; sleep 300",
        BackgroundLimits {
            idle: Some(Duration::from_millis(400)),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(end, BackgroundEnd::IdleLimit);
    assert!(
        output.contains("tick6"),
        "steady output resets the idle limit: {output}"
    );
}

#[tokio::test]
async fn background_line_cap_bounds_a_newline_free_stream() {
    let (end, _, output) = run_reaped(
        "head -c 200000 /dev/zero | tr '\\0' x; echo; echo after",
        BackgroundLimits {
            max_line_bytes: Some(64),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(end, BackgroundEnd::Exited);
    let longest = output.lines().map(str::len).max().unwrap_or(0);
    assert!(longest <= 64, "a single line kept {longest} bytes");
    assert!(
        output.contains("after"),
        "lines after the capped one still arrive: {output}"
    );
}
