use super::*;

fn reserve(
    attempts: &mut std::collections::HashMap<String, u64>,
    source: &MergedSource,
) -> Result<()> {
    if source.recovery_required {
        let used = attempts.entry(source.merged_head.clone()).or_default();
        anyhow::ensure!(
            *used < source.max_recovery_rebuilds,
            "selfdev recovery rebuild budget exhausted"
        );
        *used += 1;
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct MergedSource {
    pub merged_head: String,
    pub max_recovery_rebuilds: u64,
    pub repo: PathBuf,
    pub short_hash: String,
    pub git_date: String,
    pub recovery_required: bool,
}

impl SelfDevTool {
    pub(super) fn reserve_recovery(source: &MergedSource) -> Result<()> {
        static ATTEMPTS: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<String, u64>>,
        > = std::sync::OnceLock::new();
        let mut attempts = ATTEMPTS
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| anyhow::anyhow!("selfdev recovery state poisoned"))?;
        reserve(&mut attempts, source)
    }

    pub(super) async fn do_guarded_build(
        &self,
        reason: Option<String>,
        target: Option<String>,
        notify: Option<bool>,
        wake: Option<bool>,
        ctx: &ToolContext,
    ) -> Result<ToolOutput> {
        if !Self::is_test_session() {
            let repo = Self::resolve_repo_dir(ctx.working_dir.as_deref())
                .ok_or_else(|| anyhow::anyhow!("missing selfdev repository"))?;
            if Self::merged_source(&repo).await?.recovery_required {
                return self.do_build_reload(reason, target, None, ctx).await;
            }
        }
        self.do_build(reason, target, notify, wake, ctx).await
    }

    pub(super) async fn merged_source(repo: &Path) -> Result<MergedSource> {
        let policy = crate::routing_policy::policy_path()
            .ok_or_else(|| anyhow::anyhow!("selfdev requires canonical routing policy"))?
            .canonicalize()?;
        let control_plane = policy
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid policy path"))?
            .join("scripts/control-plane.py");
        let output = tokio::process::Command::new("python3")
            .arg(control_plane)
            .arg("selfdev-prebuild")
            .arg("--repo")
            .arg(repo)
            .arg("--running-commit")
            .arg(jcode_build_meta::git_hash())
            .kill_on_drop(true)
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    pub(super) async fn do_guarded_reload(
        &self,
        context: Option<String>,
        ctx: &ToolContext,
    ) -> Result<ToolOutput> {
        if !Self::is_test_session() {
            let repo = Self::resolve_repo_dir(ctx.working_dir.as_deref())
                .ok_or_else(|| anyhow::anyhow!("missing selfdev repository"))?;
            let source = Self::merged_source(&repo).await?;
            if source.recovery_required {
                return self
                    .do_build_reload(
                        Some("Recover runtime from merged default-branch source".into()),
                        None,
                        context,
                        ctx,
                    )
                    .await;
            }
        }
        self.do_reload(
            context,
            &ctx.session_id,
            ctx.execution_mode,
            ctx.working_dir.as_deref(),
        )
        .await
    }
}

#[cfg(test)]
#[path = "provenance_tests.rs"]
mod tests;
