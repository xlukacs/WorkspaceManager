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
