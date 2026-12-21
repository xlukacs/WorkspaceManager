// Rust port of the read-only parts of src/main/services/git.ts: the workspace
// git summary. Worktree operations are not ported yet.
use serde_json::{json, Value};
use std::process::Command;

fn run_git(cwd: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn relative_time(timestamp_seconds: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default();
    let delta = (now - timestamp_seconds).max(1);
    for (label, value) in [
        ("y", 60 * 60 * 24 * 365),
        ("mo", 60 * 60 * 24 * 30),
        ("d", 60 * 60 * 24),
        ("h", 60 * 60),
        ("m", 60),
    ] {
        if delta >= value {
            return format!("{}{label} ago", delta / value);
        }
    }
    format!("{delta}s ago")
}

/// Same shape as parseGitStatus in src/main/services/git.ts.
pub fn parse_git_status(status_output: &str, commit_output: Option<&str>) -> Value {
    let mut branch: Option<String> = None;
    let (mut staged, mut unstaged, mut untracked) = (0, 0, 0);

    for line in status_output.lines().filter(|line| !line.is_empty()) {
        if let Some(rest) = line.strip_prefix("## ") {
            let name = rest.split("...").next().unwrap_or_default();
            branch = if name.is_empty() { None } else { Some(name.to_string()) };
            continue;
        }
        let mut chars = line.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        if x == '?' && y == '?' {
            untracked += 1;
            continue;
        }
        if x != ' ' {
            staged += 1;
        }
        if y != ' ' {
            unstaged += 1;
        }
    }

    let mut subject: Option<String> = None;
    let mut timestamp: Option<i64> = None;
    if let Some(commit) = commit_output {
        let mut lines = commit.split(['\n', '\r']);
        subject = lines.next().filter(|line| !line.is_empty()).map(str::to_string);
        timestamp = lines.next().and_then(|line| line.trim().parse::<i64>().ok());
    }

    json!({
        "branch": branch,
        "isDirty": staged + unstaged + untracked > 0,
        "stagedCount": staged,
        "unstagedCount": unstaged,
        "untrackedCount": untracked,
        "lastCommitSubject": subject,
        "lastCommitRelative": timestamp.map(relative_time),
        "lastCommitTimestamp": timestamp
    })
}

pub fn summary(root_path: &str) -> Option<Value> {
    let status = run_git(root_path, &["status", "--short", "--branch"]).ok()?;
    let commit = run_git(root_path, &["log", "-1", "--pretty=format:%s%n%ct"]).ok();
    Some(parse_git_status(&status, commit.as_deref()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_worktree_list_and_marks_the_main_checkout() {
        let output = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /repo/.worktrees/feature\nHEAD def\nbranch refs/heads/feature\nlocked\n\nworktree /repo/bare\nbare\n";
        let list = parse_worktree_list(output, "/repo");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["path"], json!("/repo"));
        assert_eq!(list[0]["isMain"], json!(true));
        assert_eq!(list[0]["branch"], json!("main"));
        assert_eq!(list[1]["isLocked"], json!(true));
        assert_eq!(list[1]["isMain"], json!(false));
    }

    #[test]
    fn classifies_worktrees_for_cleanup() {
        let options = CleanupOptions { max_age_days: 7.0, now: 1_000_000, protect_paths: vec!["/repo".into()], include_dirty: false };
        let base = json!({ "path": "/repo/wt", "isBare": false, "isMain": false, "isLocked": false, "isMissing": false, "isDirty": false, "lastActivityAt": 0 });
        assert_eq!(classify_worktree(&base, &options), (true, "stale"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt", "isMain": true }), &options), (false, "main"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo", "lastActivityAt": 0 }), &options), (false, "protected"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt", "isDirty": true, "lastActivityAt": 0 }), &options), (false, "dirty"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt", "lastActivityAt": 999_000 }), &options), (false, "too-new"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt" }), &options), (false, "unknown-age"));
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt", "isMissing": true }), &options), (true, "missing"));
        let include_dirty = CleanupOptions { max_age_days: 7.0, now: 1_000_000, protect_paths: vec![], include_dirty: true };
        assert_eq!(classify_worktree(&json!({ "path": "/repo/wt", "isDirty": true, "lastActivityAt": 0 }), &include_dirty), (true, "stale"));
    }

    #[test]
    fn sanitizes_branch_names_for_directories() {
        assert_eq!(sanitize_branch_directory_name("refs/heads/feature/login flow"), "feature-login-flow");
        assert_eq!(sanitize_branch_directory_name("///"), "worktree");
    }


    use super::*;

    #[test]
    fn parses_branch_dirty_counts_and_last_commit() {
        let summary = parse_git_status("## main...origin/main\n M src/a.ts\nA  src/b.ts\n?? notes.md\n", Some("Fix login\n1700000000"));
        assert_eq!(summary["branch"], json!("main"));
        assert_eq!(summary["isDirty"], json!(true));
        assert_eq!(summary["stagedCount"], json!(1));
        assert_eq!(summary["unstagedCount"], json!(1));
        assert_eq!(summary["untrackedCount"], json!(1));
        assert_eq!(summary["lastCommitSubject"], json!("Fix login"));
        assert_eq!(summary["lastCommitTimestamp"], json!(1700000000));
        assert!(summary["lastCommitRelative"].as_str().unwrap().ends_with("ago"));
    }
}

// ---- worktrees ----

fn sanitize_branch_directory_name(branch: &str) -> String {
    let trimmed = branch.trim().trim_start_matches("refs/heads/");
    let sanitized: String = trimmed
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c == '/' || c == '\\' || c.is_whitespace() { '-' } else { c })
        .collect();
    let collapsed = sanitized.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    if collapsed.is_empty() { "worktree".to_string() } else { collapsed }
}

pub fn default_worktrees_root(root: &str) -> String {
    format!("{}/.worktrees", root.trim_end_matches(['/', '\\']))
}

/// parseGitWorktreeList from git.ts.
pub fn parse_worktree_list(output: &str, workspace_root: &str) -> Vec<Value> {
    let normalized_root = workspace_root.replace('\\', "/").trim_end_matches('/').to_lowercase();
    let mut worktrees: Vec<Value> = Vec::new();
    let mut current: Option<Value> = None;

    for line in output.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(previous) = current.take() {
                if !previous.get("isBare").and_then(Value::as_bool).unwrap_or(false) {
                    worktrees.push(previous);
                }
            }
            let path = path.replace('\\', "/");
            current = Some(json!({
                "path": path.clone(),
                "branch": null,
                "head": null,
                "isMain": path.trim_end_matches('/').to_lowercase() == normalized_root,
                "isBare": false,
                "isLocked": false,
                "isDirty": false,
                "isMissing": false,
                "lastActivityAt": null,
                "lastActivityRelative": null
            }));
            continue;
        }
        let Some(entry) = current.as_mut() else { continue };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry["head"] = json!(head);
        } else if let Some(branch) = line.strip_prefix("branch ") {
            entry["branch"] = json!(branch.strip_prefix("refs/heads/").unwrap_or(branch));
        } else if line == "bare" {
            entry["isBare"] = json!(true);
        } else if line.starts_with("locked") {
            entry["isLocked"] = json!(true);
        }
    }
    if let Some(last) = current {
        if !last.get("isBare").and_then(Value::as_bool).unwrap_or(false) {
            worktrees.push(last);
        }
    }
    if !worktrees.is_empty() && !worktrees.iter().any(|entry| entry.get("isMain").and_then(Value::as_bool).unwrap_or(false)) {
        worktrees[0]["isMain"] = json!(true);
    }
    worktrees.sort_by(|left, right| {
        let main = right.get("isMain").and_then(Value::as_bool).unwrap_or(false)
            .cmp(&left.get("isMain").and_then(Value::as_bool).unwrap_or(false));
        main.then_with(|| {
            let label = |entry: &Value| entry.get("branch").and_then(Value::as_str).map(str::to_string)
                .unwrap_or_else(|| entry.get("path").and_then(Value::as_str).unwrap_or_default().to_string());
            label(left).cmp(&label(right))
        })
    });
    worktrees
}

fn mtime_seconds(path: &str) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() as i64)
}

/// Enrich with the facts the UI shows: on disk, dirty, and last activity
/// (newest of the last commit and the checkout's filesystem mtimes).
fn enrich(mut worktree: Value) -> Value {
    let path = worktree.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
    if !std::path::Path::new(&path).exists() {
        worktree["isMissing"] = json!(true);
        return worktree;
    }
    worktree["isDirty"] = json!(run_git(&path, &["status", "--porcelain"]).map(|out| !out.trim().is_empty()).unwrap_or(false));
    let mut stamps: Vec<i64> = Vec::new();
    if let Ok(commit) = run_git(&path, &["log", "-1", "--pretty=format:%ct"]) {
        if let Ok(timestamp) = commit.trim().parse::<i64>() {
            stamps.push(timestamp);
        }
    }
    for target in [path.clone(), format!("{path}/.git")] {
        stamps.extend(mtime_seconds(&target));
    }
    let last = stamps.into_iter().max();
    worktree["lastActivityAt"] = json!(last);
    worktree["lastActivityRelative"] = json!(last.map(relative_time));
    worktree
}

pub fn list_worktrees(root: &str) -> Vec<Value> {
    run_git(root, &["worktree", "list", "--porcelain"])
        .map(|output| parse_worktree_list(&output, root).into_iter().map(enrich).collect())
        .unwrap_or_default()
}

fn ensure_worktrees_gitignore(root: &str) -> Result<(), String> {
    use std::io::Write;
    let path = format!("{}/.gitignore", root.trim_end_matches(['/', '\\']));
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    let listed = content.lines().any(|line| matches!(line.trim(), ".worktrees" | ".worktrees/" | "/.worktrees" | "/.worktrees/"));
    if listed {
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|error| error.to_string())?;
    let leading = if content.is_empty() || content.ends_with('\n') { "" } else { "\n" };
    write!(file, "{leading}# Local git worktrees managed by Workspace Manager\n.worktrees/\n").map_err(|error| error.to_string())
}

pub fn convert_repo_to_worktrees(root: &str, worktrees_root: Option<&str>) -> Result<String, String> {
    let target = worktrees_root.map(str::to_string).unwrap_or_else(|| default_worktrees_root(root));
    std::fs::create_dir_all(&target).map_err(|error| error.to_string())?;
    ensure_worktrees_gitignore(root)?;
    Ok(target)
}

pub fn create_worktree(root: &str, worktrees_root: &str, branch: &str, create_branch: bool) -> Result<String, String> {
    let branch = branch.trim().trim_start_matches("refs/heads/");
    if branch.is_empty() {
        return Err("Branch name is required.".to_string());
    }
    std::fs::create_dir_all(worktrees_root).map_err(|error| error.to_string())?;
    ensure_worktrees_gitignore(root)?;
    let target = format!("{}/{}", worktrees_root.trim_end_matches(['/', '\\']), sanitize_branch_directory_name(branch));
    if std::path::Path::new(&target).exists() {
        return Err(format!("A worktree already exists at {target}"));
    }
    let args = if create_branch {
        vec!["worktree", "add", "-b", branch, &target]
    } else {
        vec!["worktree", "add", &target, branch]
    };
    run_git(root, &args)?;
    Ok(target)
}

pub fn remove_worktree(root: &str, worktree: &str, force: bool) -> Result<(), String> {
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(worktree);
    run_git(root, &args)?;
    let _ = run_git(root, &["worktree", "prune", "--expire", "now"]);
    Ok(())
}

// ---- cleanup ----

pub const DEFAULT_CLEANUP_MAX_AGE_DAYS: f64 = 7.0;

pub struct CleanupOptions {
    pub max_age_days: f64,
    pub now: i64,
    pub protect_paths: Vec<String>,
    pub include_dirty: bool,
}

impl CleanupOptions {
    fn cutoff(&self) -> i64 {
        let days = if self.max_age_days.is_finite() && self.max_age_days > 0.0 { self.max_age_days } else { DEFAULT_CLEANUP_MAX_AGE_DAYS };
        self.now - (days * 86_400.0).floor() as i64
    }
}

fn normalize(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// classifyWorktreeForCleanup from worktreeCleanup.ts: eligible, or why not.
pub fn classify_worktree(worktree: &Value, options: &CleanupOptions) -> (bool, &'static str) {
    let flag = |key: &str| worktree.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isBare") { return (false, "bare"); }
    if flag("isMain") { return (false, "main"); }
    if flag("isLocked") { return (false, "locked"); }
    let path = worktree.get("path").and_then(Value::as_str).unwrap_or_default();
    if options.protect_paths.iter().any(|protect| normalize(protect) == normalize(path)) {
        return (false, "protected");
    }
    if flag("isMissing") { return (true, "missing"); }
    if flag("isDirty") && !options.include_dirty { return (false, "dirty"); }
    let Some(activity) = worktree.get("lastActivityAt").and_then(Value::as_i64) else {
        return (false, "unknown-age");
    };
    if activity > options.cutoff() { return (false, "too-new"); }
    (true, "stale")
}

pub struct CleanupResult {
    pub removed_paths: Vec<String>,
    pub skipped: Vec<(String, &'static str)>,
    pub errors: Vec<String>,
}

pub fn cleanup_worktrees(
    root: &str,
    options: CleanupOptions,
    requested: Option<Vec<String>>,
    mut on_progress: impl FnMut(usize, usize, &[String], &[String], Option<&str>),
) -> CleanupResult {
    let requested: Option<Vec<String>> = requested.map(|paths| paths.iter().map(|path| normalize(path)).collect());
    let protect = options.protect_paths.clone();
    let worktrees: Vec<Value> = list_worktrees(root)
        .into_iter()
        .filter(|worktree| match &requested {
            None => true,
            Some(paths) => {
                let path = worktree.get("path").and_then(Value::as_str).unwrap_or_default();
                paths.contains(&normalize(path))
            }
        })
        .collect();

    let mut skipped: Vec<(String, &'static str)> = Vec::new();
    let mut candidates: Vec<Value> = Vec::new();
    for worktree in worktrees {
        let (eligible, reason) = classify_worktree(&worktree, &options);
        if eligible {
            candidates.push(worktree);
        } else if reason != "stale" && reason != "missing" {
            skipped.push((worktree.get("path").and_then(Value::as_str).unwrap_or_default().to_string(), reason));
        }
    }

    let total = candidates.len();
    let mut removed_paths: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut completed = 0;
    on_progress(completed, total, &removed_paths, &errors, None);

    for candidate in candidates {
        let path = candidate.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
        on_progress(completed, total, &removed_paths, &errors, Some(&path));
        // Re-check: a long run can outlive the first inspection.
        let fresh = enrich(candidate.clone());
        let (eligible, reason) = classify_worktree(&fresh, &options);
        if !eligible {
            if reason != "stale" && reason != "missing" {
                skipped.push((path.clone(), reason));
            }
            continue;
        }
        let force = options.include_dirty
            || fresh.get("isMissing").and_then(Value::as_bool).unwrap_or(false);
        match remove_worktree(root, &path, force) {
            Ok(()) => removed_paths.push(path),
            Err(error) => errors.push(error),
        }
        completed += 1;
        on_progress(completed, total, &removed_paths, &errors, None);
    }

    let _ = run_git(root, &["worktree", "prune", "--expire", "now"]);
    let _ = protect;
    CleanupResult { removed_paths, skipped, errors }
}
