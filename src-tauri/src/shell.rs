//! Shell selection and environment for spawned consoles: the Rust counterpart
//! of src/shared/shellEnv.ts, kept small but covering the cases the app relies
//! on (preferred shell, Python venv, Node CA certificate, user tool paths).
use serde_json::Value;
use std::path::Path;

pub struct Invocation {
    pub shell: String,
    pub args: Vec<String>,
}

fn command_exists(command: &str) -> bool {
    if command.contains('/') || command.contains('\\') {
        return Path::new(command).exists();
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|entry| entry.join(command).exists()))
        .unwrap_or(false)
}

fn home() -> Option<String> {
    std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok())
}

fn user_path_entries() -> Vec<String> {
    let Some(home) = home() else { return Vec::new() };
    let candidates = [
        format!("{home}/.local/share/pnpm"),
        format!("{home}/.volta/bin"),
        format!("{home}/.bun/bin"),
        format!("{home}/.yarn/bin"),
        format!("{home}/.npm-global/bin"),
        format!("{home}/.cargo/bin"),
        format!("{home}/.local/go/bin"),
        format!("{home}/go/bin"),
        "/usr/local/go/bin".to_string(),
    ];
    let mut entries: Vec<String> = candidates.into_iter().filter(|entry| Path::new(entry).exists()).collect();
    // Newest nvm Node first, like the TypeScript helper.
    let versions = format!("{home}/.nvm/versions/node");
    if let Ok(read) = std::fs::read_dir(&versions) {
        let version_key = |name: &str| -> Vec<u64> { name.trim_start_matches('v').split('.').map(|part| part.parse().unwrap_or(0)).collect() };
        let mut names: Vec<String> = read.flatten().filter(|entry| entry.path().is_dir()).map(|entry| entry.file_name().to_string_lossy().to_string()).collect();
        names.sort_by_key(|name| version_key(name));
        names.reverse();
        entries.extend(names.into_iter().map(|name| format!("{versions}/{name}/bin")).filter(|entry| Path::new(entry).exists()));
    }
    entries
}

fn augmented_path(existing: &str) -> String {
    let separator = if cfg!(target_os = "windows") { ';' } else { ':' };
    let mut entries: Vec<String> = existing.split(separator).filter(|entry| !entry.is_empty()).map(str::to_string).collect();
    for entry in user_path_entries() {
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries.join(&separator.to_string())
}

/// Environment overrides for a console. The parent environment is inherited
/// by the pty; only what differs is returned here.
pub fn build_env(python: Option<&Value>, node_ca: Option<&str>, interactive: bool) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vec![
        ("FORCE_COLOR".into(), "1".into()),
        ("CLICOLOR".into(), "1".into()),
        ("CLICOLOR_FORCE".into(), "1".into()),
        ("PY_COLORS".into(), "1".into()),
        ("COMPOSE_ANSI".into(), "always".into()),
    ];
    if interactive {
        env.push(("COLORTERM".into(), "truecolor".into()));
        env.push(("TERM".into(), "xterm-256color".into()));
    }
    if let Some(certificate) = node_ca.filter(|value| !value.is_empty()) {
        env.push(("NODE_EXTRA_CA_CERTS".into(), certificate.to_string()));
    }
    let path_key = std::env::vars().map(|(key, _)| key).find(|key| key.eq_ignore_ascii_case("PATH")).unwrap_or_else(|| "PATH".to_string());
    let existing = std::env::var(&path_key).unwrap_or_default();
    let mut path = augmented_path(&existing);
    if let Some(python) = python {
        if let Some(scripts) = python.get("scriptsPath").and_then(Value::as_str) {
            let separator = if cfg!(target_os = "windows") { ';' } else { ':' };
            path = format!("{scripts}{separator}{path}");
            env.push(("VIRTUAL_ENV".into(), python.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string()));
        }
    }
    env.push((path_key.clone(), path.clone()));
    if path_key != "PATH" {
        env.push(("PATH".into(), path));
    }
    env
}

/// Environment variables an active Python environment should not inherit.
pub fn env_removals(python: Option<&Value>) -> Vec<String> {
    if python.is_some() { vec!["PYTHONHOME".to_string()] } else { Vec::new() }
}

/// The shell and arguments that run one command line (a script or a stored command).
pub fn invocation(preferred_shell: &str, shell_line: &str) -> Invocation {
    #[cfg(target_os = "windows")]
    {
        let via_cmd = preferred_shell == "cmd" || shell_line.trim_start().to_lowercase().starts_with("docker");
        if via_cmd {
            return Invocation { shell: "cmd.exe".into(), args: vec!["/d".into(), "/s".into(), "/c".into(), format!("\"{shell_line}\"")] };
        }
        return Invocation { shell: "powershell.exe".into(), args: vec!["-NoLogo".into(), "-Command".into(), shell_line.to_string()] };
    }
    #[cfg(not(target_os = "windows"))]
    {
        if preferred_shell == "powershell" && command_exists("pwsh") {
            return Invocation { shell: "pwsh".into(), args: vec!["-NoLogo".into(), "-Command".into(), shell_line.to_string()] };
        }
        let shell = if Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        Invocation { shell: shell.into(), args: vec!["-lc".into(), shell_line.to_string()] }
    }
}

/// The shell for an interactive console (restored sessions).
pub fn interactive_invocation(preferred_shell: &str) -> Invocation {
    #[cfg(target_os = "windows")]
    {
        if preferred_shell == "cmd" {
            return Invocation { shell: "cmd.exe".into(), args: Vec::new() };
        }
        return Invocation { shell: "powershell.exe".into(), args: vec!["-NoLogo".into()] };
    }
    #[cfg(not(target_os = "windows"))]
    {
        if preferred_shell == "powershell" && command_exists("pwsh") {
            return Invocation { shell: "pwsh".into(), args: vec!["-NoLogo".into()] };
        }
        let shell = if Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        Invocation { shell: shell.into(), args: vec!["-i".into()] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn unix_commands_run_through_a_login_shell() {
        let invocation = invocation("bash", "pnpm install");
        assert!(invocation.shell.ends_with("bash") || invocation.shell.ends_with("sh"));
        assert_eq!(invocation.args, vec!["-lc", "pnpm install"]);
    }

    #[test]
    fn a_python_environment_is_prepended_to_path() {
        let python = serde_json::json!({ "rootPath": "/tmp/venv", "scriptsPath": "/tmp/venv/bin" });
        let env = build_env(Some(&python), Some("/tmp/ca.pem"), true);
        assert!(env.iter().any(|(key, value)| key == "NODE_EXTRA_CA_CERTS" && value == "/tmp/ca.pem"));
        assert!(env.iter().any(|(key, value)| key == "VIRTUAL_ENV" && value == "/tmp/venv"));
        assert!(env.iter().any(|(key, value)| (key == "PATH" || key == "Path") && value.starts_with("/tmp/venv/bin")));
    }
}
