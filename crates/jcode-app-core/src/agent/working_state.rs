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

/// Next unfinished plan step (first in_progress, else first pending) and the completed steps,
/// read from the session's persisted todos so a resumed turn continues instead of re-verifying.
pub(super) fn plan_continuity(session_id: &str) -> (Option<String>, Vec<String>) {
    let todos = match crate::todo::load_todos(session_id) {
        Ok(todos) => todos,
        Err(err) => {
            logging::warn(&format!("[compaction] working_state todos: {err}"));
            return (None, Vec::new());
        }
    };
    let next = ["in_progress", "pending"].iter().find_map(|status| {
        todos
            .iter()
            .find(|t| t.status == *status)
            .map(|t| t.content.clone())
    });
    let done = todos
        .iter()
        .filter(|t| t.status == "completed")
        .map(|t| format!("completed: {}", t.content))
        .collect();
    (next, done)
}

impl Agent {
    /// Worktree, branch, diff stat and HEAD read live from git in the session
    /// cwd, plus the last edit target and the plan's next step. None outside a git checkout.
    pub(super) fn working_state_snapshot(
        session_id: &str,
        cwd: Option<&str>,
        all_messages: &[Message],
    ) -> Option<crate::compaction::WorkingState> {
        let cwd = cwd?;
        let root = git_out(cwd, &["rev-parse", "--show-toplevel"])?;
        let field = |args: &[&str]| git_out(cwd, args).unwrap_or_else(|| "(unavailable)".into());
        let (next_pending_step, completed) = plan_continuity(session_id);
        let mut verified_facts = vec![format!(
            "HEAD={} (git rev-parse at compaction)",
            field(&["rev-parse", "HEAD"])
        )];
        verified_facts.extend(completed);
        let files_modified: Vec<String> = git_out(cwd, &["status", "--porcelain"])
            .map(|s| {
                s.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.trim().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let exact_next_action = next_pending_step.clone();
        Some(crate::compaction::WorkingState {
            active_branch: field(&["branch", "--show-current"]),
            modified_files_stat: field(&["diff", "--stat", "HEAD"]),
            verified_facts,
            next_exact_edit_target: last_edit_target(all_messages),
            next_pending_step,
            active_worktree_path: root,
            files_modified,
            tests_passed: Vec::new(),
            exact_next_action,
        })
    }
}
