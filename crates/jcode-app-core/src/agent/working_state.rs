//! Machine-verified working state attached to compaction summaries.

use super::*;

/// Trimmed stdout of `git -C <cwd> <args>`, or None when git fails.
fn git_out(cwd: &str, args: &[&str]) -> Option<String> {
    match std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
    {
        Ok(out) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(_) => None,
        Err(err) => {
            logging::warn(&format!("[compaction] working_state git {args:?}: {err}"));
            None
        }
    }
}

/// Path argument of the most recent file-mutating tool call.
fn last_edit_target(all_messages: &[Message]) -> Option<String> {
    all_messages
        .iter()
        .rev()
        .flat_map(|m| m.content.iter().rev())
        .find_map(|block| match block {
            ContentBlock::ToolUse { name, input, .. }
                if crate::compaction::FILE_MUTATING_TOOLS
                    .contains(&name.to_ascii_lowercase().as_str()) =>
            {
                input
                    .get("file_path")
                    .or_else(|| input.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }
            _ => None,
        })
}

impl Agent {
    /// Worktree, branch, diff stat and HEAD read live from git in the session
    /// cwd, plus the last edit target. None outside a git checkout.
    pub(super) fn working_state_snapshot(
        cwd: Option<&str>,
        all_messages: &[Message],
    ) -> Option<crate::compaction::WorkingState> {
        let cwd = cwd?;
        let root = git_out(cwd, &["rev-parse", "--show-toplevel"])?;
        let field = |args: &[&str]| git_out(cwd, args).unwrap_or_else(|| "(unavailable)".into());
        Some(crate::compaction::WorkingState {
            active_branch: field(&["branch", "--show-current"]),
            modified_files_stat: field(&["diff", "--stat", "HEAD"]),
            verified_facts: vec![format!(
                "HEAD={} (git rev-parse at compaction)",
                field(&["rev-parse", "HEAD"])
            )],
            next_exact_edit_target: last_edit_target(all_messages),
            active_worktree_path: root,
        })
    }
}
