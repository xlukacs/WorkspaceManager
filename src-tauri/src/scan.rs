// Workspace discovery, ported from workspaceDiscovery.ts / projectDiscovery.ts.
// One folder becomes a WorkspaceRecord: a root project plus declared monorepo
// packages and nested projects found by a bounded breadth-first scan.
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const MAX_DEPTH: usize = 4;
const IGNORED: [&str; 16] = [
    "node_modules", ".git", ".venv", "venv", "env", "pycache", "__pycache__", "dist", "build", "out",
    ".next", ".turbo", ".cache", "coverage", ".worktrees", "target",
];
const PYTHON_MARKERS: [&str; 3] = ["requirements.txt", "pyproject.toml", "setup.py"];
const ROOT_PYTHON_MARKERS: [&str; 9] = [
    "requirements.txt", "pyproject.toml", "setup.py", "requirements-dev.txt", "requirements.in",
    "Pipfile", "setup.cfg", "environment.yml", "environment.yaml",
];
const COMPOSE_FILES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];
const DOCKER_MARKERS: [&str; 5] = ["Dockerfile", "compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];

/// createId from discoveryMetadata.ts (djb2 over char codes, base36).
pub fn create_id(input: &str) -> String {
    let mut hash: i64 = 5381;
    for ch in input.chars() {
        let coerced = hash as i32;
        hash = (coerced.wrapping_shl(5) as i64) + hash + ch as i64;
    }
    let mut value = hash.unsigned_abs();
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = String::new();
    while value > 0 {
        let digit = (value % 36) as u32;
        digits.insert(0, char::from_digit(digit, 36).unwrap_or('0'));
        value /= 36;
    }
    digits
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn basename(path: &str) -> String {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn join(base: &str, parts: &[&str]) -> String {
    let mut path = base.trim_end_matches(['/', '\\']).to_string();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        path.push('/');
        path.push_str(part.trim_matches('/'));
    }
    path
}

fn relative_path(root: &str, path: &str) -> String {
    // Windows paths mix separators; compare and store them with forward slashes.
    let root = root.trim_end_matches(['/', '\\']).replace('\\', "/");
    let path = path.trim_end_matches(['/', '\\']).replace('\\', "/");
    if path == root {
        String::new()
    } else {
        path.strip_prefix(&format!("{root}/")).unwrap_or(&path).to_string()
    }
}

fn normalize_for_compare(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']).replace('\\', "/");
    if cfg!(target_os = "windows") { trimmed.to_lowercase() } else { trimmed }
}

// ---------------------------------------------------------------------------
// Workspace patterns and a small glob matcher (fast-glob is Node-only).

fn workspace_patterns(root: &str, manifest: Option<&Value>) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    if let Some(workspaces) = manifest.and_then(|manifest| manifest.get("workspaces")) {
        let list = match workspaces {
            Value::Array(items) => items.clone(),
            Value::Object(object) => object.get("packages").and_then(Value::as_array).cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        patterns.extend(list.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(yaml) = read_text(Path::new(&join(root, &["pnpm-workspace.yaml"]))) {
        let mut in_packages = false;
        for line in yaml.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("packages:") {
                in_packages = true;
                continue;
            }
            if in_packages {
                if !line.starts_with([' ', '-']) && !trimmed.is_empty() {
                    in_packages = false;
                    continue;
                }
                if let Some(value) = trimmed.strip_prefix('-') {
                    patterns.push(value.trim().trim_matches(['\'', '"']).to_string());
                }
            }
        }
    }
    patterns.into_iter().map(|pattern| pattern.trim_end_matches('/').to_string()).filter(|pattern| !pattern.is_empty()).collect()
}

fn segment_matches(pattern: &str, value: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let value: Vec<char> = value.chars().collect();
    let mut table = vec![vec![false; value.len() + 1]; pattern.len() + 1];
    table[0][0] = true;
    for index in 0..pattern.len() {
        if pattern[index] == '*' {
            table[index + 1][0] = table[index][0];
        }
        for position in 0..value.len() {
            table[index + 1][position + 1] = match pattern[index] {
                '*' => table[index][position + 1] || table[index + 1][position],
                '?' => table[index][position],
                character => table[index][position] && character == value[position],
            };
        }
    }
    table[pattern.len()][value.len()]
}

#[cfg(test)]
fn glob_matches(pattern: &str, path: &str) -> bool {
    fn walk(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.first() {
            None => path.is_empty(),
            Some(&"**") => (0..=path.len()).any(|skip| walk(&pattern[1..], &path[skip..])),
            Some(segment) => !path.is_empty() && segment_matches(segment, path[0]) && walk(&pattern[1..], &path[1..]),
        }
    }
    let pattern: Vec<&str> = pattern.split('/').filter(|segment| !segment.is_empty()).collect();
    let path: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    walk(&pattern, &path)
}

// ---------------------------------------------------------------------------
// Metadata detection

fn docker_config(path: &str) -> Value {
    let compose = COMPOSE_FILES.iter().find(|file| exists(&join(path, &[file]))).map(|file| file.to_string());
    let dockerfile = if exists(&join(path, &["Dockerfile"])) { Some("Dockerfile".to_string()) } else { None };
    if compose.is_none() && dockerfile.is_none() {
        return Value::Null;
    }
    let services = compose
        .as_ref()
        .and_then(|file| read_text(Path::new(&join(path, &[file]))))
        .map(|text| compose_services(&text))
        .unwrap_or_default();
    json!({ "composeFile": compose, "dockerfile": dockerfile, "services": services })
}

/// Top-level keys under `services:` in a compose file.
fn compose_services(text: &str) -> Vec<String> {
    let mut services = Vec::new();
    let mut in_services = false;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.starts_with("services:") {
            in_services = true;
            continue;
        }
        if !in_services {
            continue;
        }
        if !line.starts_with(' ') || trimmed.trim().is_empty() || trimmed.trim_start().starts_with('#') {
            if !trimmed.trim().is_empty() && !line.starts_with(' ') {
                in_services = false;
            }
            continue;
        }
        // Exactly one level of indentation: the service name.
        let indent = line.len() - line.trim_start().len();
        if indent == 2 {
            let name = trimmed.trim().trim_end_matches(':');
            if !name.is_empty() {
                services.push(name.to_string());
            }
        }
    }
    services
}

fn python_environment(path: &str) -> Value {
    for name in [".venv", "venv", "env"] {
        let root = join(path, &[name]);
        for scripts_dir in ["bin", "Scripts"] {
            let scripts = join(&root, &[scripts_dir]);
            for python in ["python", "python.exe"] {
                let python = join(&scripts, &[python]);
                if exists(&python) {
                    return json!({
                        "id": create_id(&root), "name": name, "kind": "venv",
                        "rootPath": root, "scriptsPath": scripts, "pythonPath": python
                    });
                }
            }
        }
    }
    Value::Null
}

fn python_name_from_pyproject(text: &str) -> Option<String> {
    let mut relevant = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            relevant = trimmed == "[project]" || trimmed == "[tool.poetry]";
            continue;
        }
        if !relevant {
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("name") {
            if let Some(value) = value.trim_start().strip_prefix('=') {
                let name = value.trim().trim_matches(['\'', '"']);
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn package_manager(path: &str, manifest: Option<&Value>, fallback: &str) -> String {
    if let Some(field) = manifest.and_then(|manifest| manifest.get("packageManager")).and_then(Value::as_str) {
        if field.starts_with("pnpm") { return "pnpm".to_string(); }
        if field.starts_with("yarn") { return "yarn".to_string(); }
        if field.starts_with("npm") { return "npm".to_string(); }
    }
    if exists(&join(path, &["pnpm-lock.yaml"])) { return "pnpm".to_string(); }
    if exists(&join(path, &["yarn.lock"])) { return "yarn".to_string(); }
    if exists(&join(path, &["package-lock.json"])) || exists(&join(path, &["npm-shrinkwrap.json"])) { return "npm".to_string(); }
    // Nested packages inherit the repository's manager, like the TypeScript
    // helper walking up to the parent manifest.
    if manifest.is_some() { fallback.to_string() } else { "unknown".to_string() }
}

// ---------------------------------------------------------------------------
// Discovery

fn should_ignore(name: &str) -> bool {
    IGNORED.contains(&name)
}

fn walk_directories(root: &str, excluded: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_string()];
    for _depth in 0..MAX_DEPTH {
        let mut children = Vec::new();
        for directory in pending {
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            for entry in entries.flatten() {
                if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if should_ignore(&name) {
                    continue;
                }
                let path = entry.path().to_string_lossy().to_string();
                let key = normalize_for_compare(&path);
                if excluded.iter().any(|entry| key == *entry || key.starts_with(&format!("{entry}/"))) {
                    continue;
                }
                found.push(path.clone());
                children.push(path);
            }
        }
        pending = children;
        if pending.is_empty() {
            break;
        }
    }
    found
}

fn child_directories(path: &str, excluded: &[String]) -> Vec<String> {
    let Ok(entries) = fs::read_dir(path) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| !should_ignore(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path().to_string_lossy().to_string())
        .filter(|child| {
            let key = normalize_for_compare(child);
            !excluded.iter().any(|entry| key == *entry || key.starts_with(&format!("{entry}/")))
        })
        .collect()
}

fn walk_pattern(current: &str, segments: &[&str], depth: usize, found: &mut std::collections::HashSet<String>, excluded: &[String]) {
    if depth > 16 {
        return;
    }
    let Some((head, rest)) = segments.split_first() else {
        found.insert(current.to_string());
        return;
    };
    if *head == "**" {
        walk_pattern(current, rest, depth + 1, found, excluded);
        for child in child_directories(current, excluded) {
            walk_pattern(&child, segments, depth + 1, found, excluded);
        }
        return;
    }
    if head.contains('*') || head.contains('?') {
        for child in child_directories(current, excluded) {
            if segment_matches(head, &basename(&child)) {
                walk_pattern(&child, rest, depth + 1, found, excluded);
            }
        }
        return;
    }
    let next = join(current, &[head]);
    if Path::new(&next).is_dir() {
        walk_pattern(&next, rest, depth + 1, found, excluded);
    }
}

/// Package directories declared by workspace patterns, with no depth limit
/// (the ordinary scan stops at MAX_DEPTH, the glob did not).
fn declared_dirs(root: &str, patterns: &[String], excluded: &[String]) -> std::collections::HashSet<String> {
    let mut found = std::collections::HashSet::new();
    for pattern in patterns {
        let segments: Vec<&str> = pattern.split('/').filter(|segment| !segment.is_empty()).collect();
        walk_pattern(root, &segments, 0, &mut found, excluded);
    }
    found.retain(|path| exists(&join(path, &["package.json"])));
    found
}

fn project(path: &str, root: &str, is_root: bool, is_declared: bool, patterns_empty: bool, root_manager: &str) -> Option<Value> {
    let manifest = read_json(Path::new(&join(path, &["package.json"])));
    let files: Vec<String> = fs::read_dir(path).ok().map(|entries| entries.flatten().filter(|entry| entry.file_type().map(|kind| kind.is_file()).unwrap_or(false)).map(|entry| entry.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
    let has = |file: &str| files.iter().any(|entry| entry == file);
    let node = has("package.json") && (is_root || is_declared || patterns_empty);
    let python_markers: &[&str] = if is_root { &ROOT_PYTHON_MARKERS } else { &PYTHON_MARKERS };
    let python_marker = python_markers.iter().any(|file| has(file));
    let docker_marker = DOCKER_MARKERS.iter().any(|file| has(file));
    if !is_root && !node && !python_marker && !docker_marker {
        return None;
    }
    let environment = if python_marker || is_root { python_environment(path) } else { Value::Null };
    let python = python_marker || (is_root && !environment.is_null());
    let pyproject = if python_marker { read_text(Path::new(&join(path, &["pyproject.toml"]))) } else { None };
    let scripts = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("scripts"))
        .and_then(Value::as_object)
        .map(|scripts| scripts.iter().filter(|(_, value)| value.is_string()).map(|(key, value)| (key.clone(), value.clone())).collect::<serde_json::Map<_, _>>())
        .unwrap_or_default();
    let mut capabilities: Vec<&str> = Vec::new();
    if node { capabilities.push("node"); }
    if python { capabilities.push("python"); }
    if docker_marker { capabilities.push("docker"); }
    let install_source = if ["requirements.txt", "requirements-dev.txt", "requirements.in"].iter().any(|file| has(file)) {
        json!("requirements")
    } else if has("pyproject.toml") {
        json!("pyproject")
    } else {
        Value::Null
    };
    let venv = if environment.is_null() { Value::Null } else { json!(relative_path(path, environment.get("rootPath").and_then(Value::as_str).unwrap_or_default())) };
    Some(json!({
        "id": if is_root { "root".to_string() } else { create_id(path) },
        "name": manifest.as_ref().and_then(|manifest| manifest.get("name")).and_then(Value::as_str).map(str::to_string)
            .or_else(|| pyproject.as_deref().and_then(python_name_from_pyproject))
            .unwrap_or_else(|| basename(path)),
        "relativePath": relative_path(root, path),
        "capabilities": capabilities,
        "source": if is_root { "root" } else if is_declared { "declared" } else { "scanned" },
        "packageManager": if node { json!(package_manager(path, manifest.as_ref(), root_manager)) } else { Value::Null },
        "scripts": scripts,
        "docker": if docker_marker { docker_config(path) } else { Value::Null },
        "python": if python { json!({ "venvRelativePath": venv, "installSource": install_source }) } else { Value::Null }
    }))
}

/// scanWorkspace + discoverProjects: every project in the main checkout.
pub fn discover_projects(root_path: &str) -> Vec<Value> {
    let root = root_path.trim_end_matches(['/', '\\']).to_string();
    let manifest = read_json(Path::new(&join(&root, &["package.json"])));
    let patterns = workspace_patterns(&root, manifest.as_ref());
    let excluded: Vec<String> = crate::git::list_worktrees(&root)
        .into_iter()
        .filter(|worktree| !worktree.get("isMain").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|worktree| worktree.get("path").and_then(Value::as_str).map(normalize_for_compare))
        .chain(std::iter::once(normalize_for_compare(&crate::git::default_worktrees_root(&root))))
        .collect();
    let directories = walk_directories(&root, &excluded);
    let declared = declared_dirs(&root, &patterns, &excluded);
    let patterns_empty = patterns.is_empty();
    let root_manager = package_manager(&root, manifest.as_ref(), "npm");
    let mut all_directories = directories.clone();
    for path in &declared {
        if !all_directories.contains(path) {
            all_directories.push(path.clone());
        }
    }
    let mut projects: Vec<Value> = all_directories
        .iter()
        .filter_map(|path| project(path, &root, false, declared.contains(path), patterns_empty, &root_manager))
        .collect();
    if let Some(root_project) = project(&root, &root, true, false, patterns_empty, &root_manager) {
        projects.push(root_project);
    }
    projects.sort_by(|left, right| {
        let key = |project: &Value| (project.get("source").and_then(Value::as_str) != Some("root"), project.get("relativePath").and_then(Value::as_str).unwrap_or_default().to_string());
        key(left).cmp(&key(right))
    });
    projects
}

/// Scan one folder into a workspace record (the shape of WorkspaceRecord).
pub fn scan_workspace(root_path: &str, group_id: Option<&str>) -> Value {
    let root = root_path.trim_end_matches(['/', '\\']).to_string();
    let manifest = read_json(Path::new(&join(&root, &["package.json"])));
    let pyproject = read_text(Path::new(&join(&root, &["pyproject.toml"])));
    let name = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| pyproject.as_deref().and_then(python_name_from_pyproject))
        .unwrap_or_else(|| basename(&root));
    json!({
        "version": 14,
        "id": create_id(&root),
        "name": name,
        "nameOverride": null,
        "order": 0,
        "rootPath": root,
        "groupId": group_id,
        "openTarget": null,
        "projects": discover_projects(&root),
        "commandChains": {},
        "favoriteCommandIds": [],
        "runActions": [],
        "defaultRunActionId": null,
        "pinnedEndpoints": [],
        "quickLinks": [],
        "gitSummary": crate::git::summary(&root),
        "gitWorktrees": crate::git::list_worktrees(&root),
        "gitWorktreesRoot": null,
        "lastScanAt": crate::ipc::now_ms() as u64
    })
}

/// detectWorkspaceCandidate: a folder is importable if it looks like a project.
pub fn detect_candidate(path: &str) -> Option<Value> {
    let has_git = exists(&join(path, &[".git"]));
    let has_package = exists(&join(path, &["package.json"]));
    let has_python = PYTHON_MARKERS.iter().any(|file| exists(&join(path, &[file])));
    let has_docker = DOCKER_MARKERS.iter().any(|file| exists(&join(path, &[file])));
    if !has_git && !has_package && !has_python && !has_docker {
        return None;
    }
    Some(json!({ "rootPath": path, "name": basename(path), "hasGit": has_git, "hasPackageJson": has_package }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_root(suffix: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("wsm-scan-{}-{suffix}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn ids_match_the_typescript_hash() {
        assert_eq!(create_id(""), "45h");
        assert_eq!(create_id("/repos/demo"), "2oj1m7");
    }

    #[test]
    fn glob_patterns_match_like_fast_glob() {
        assert!(glob_matches("apps/*", "apps/web"));
        assert!(glob_matches("packages/**", "packages/a/b"));
        assert!(glob_matches("**/web", "apps/web"));
        assert!(!glob_matches("apps/*", "apps/web/nested"));
        assert!(!glob_matches("apps/*", "services/api"));
        assert!(glob_matches("*", "anything"));
    }

    #[test]
    fn scans_declared_packages_and_ignores_node_modules() {
        let root = temp_root("monorepo");
        fs::create_dir_all(root.join("apps/web")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join(".worktrees/branch")).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"demo","workspaces":["apps/*"],"scripts":{"dev":"vite"}}"#).unwrap();
        fs::write(root.join("apps/web/package.json"), r#"{"name":"web"}"#).unwrap();
        fs::write(root.join("node_modules/pkg/package.json"), r#"{"name":"ignored"}"#).unwrap();
        fs::write(root.join(".worktrees/branch/package.json"), r#"{"name":"worktree"}"#).unwrap();
        let scanned = scan_workspace(root.to_str().unwrap(), Some("g1"));
        let names: Vec<String> = scanned["projects"].as_array().unwrap().iter().map(|project| project["name"].as_str().unwrap_or_default().to_string()).collect();
        assert_eq!(names, vec!["demo", "web"]);
        assert_eq!(scanned["groupId"], json!("g1"));
        assert_eq!(scanned["projects"][0]["source"], json!("root"));
        assert_eq!(scanned["projects"][0]["relativePath"], json!(""));
        assert_eq!(scanned["projects"][1]["source"], json!("declared"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_declared_packages_below_the_scan_depth() {
        let root = temp_root("deep-monorepo");
        let deep = root.join("packages/a/b/c/d/e/web");
        fs::create_dir_all(&deep).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"demo","workspaces":["packages/**"]}"#).unwrap();
        fs::write(deep.join("package.json"), r#"{"name":"deep-web"}"#).unwrap();
        let scanned = scan_workspace(root.to_str().unwrap(), None);
        let project = scanned["projects"].as_array().unwrap().iter().find(|project| project["name"] == json!("deep-web")).expect("deep package");
        assert_eq!(project["source"], json!("declared"));
        assert_eq!(project["relativePath"], json!("packages/a/b/c/d/e/web"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_paths_use_forward_slashes_on_every_platform() {
        assert_eq!(relative_path("/repo", "/repo/apps/web"), "apps/web");
        assert_eq!(relative_path("C:\\repo", "C:\\repo\\apps\\web"), "apps/web");
        assert_eq!(relative_path("C:\\repo", "C:\\other"), "C:/other");
        assert_eq!(relative_path("/repo", "/repo"), "");
    }

    #[test]
    fn detects_compose_services_and_python_environments() {
        let root = temp_root("metadata");
        fs::create_dir_all(root.join("infra")).unwrap();
        fs::create_dir_all(root.join("api/.venv/bin")).unwrap();
        fs::write(root.join("infra/compose.yaml"), "services:\n  db:\n    image: postgres\n  cache:\n    image: redis\n").unwrap();
        fs::write(root.join("api/requirements.txt"), "requests\n").unwrap();
        fs::write(root.join("api/.venv/bin/python"), "").unwrap();
        let projects = discover_projects(root.to_str().unwrap());
        let infra = projects.iter().find(|project| project["relativePath"] == json!("infra")).expect("infra project");
        assert_eq!(infra["docker"]["services"], json!(["db", "cache"]));
        let api = projects.iter().find(|project| project["relativePath"] == json!("api")).expect("api project");
        assert_eq!(api["python"]["venvRelativePath"], json!(".venv"));
        assert_eq!(api["python"]["installSource"], json!("requirements"));
        let _ = fs::remove_dir_all(&root);
    }
}
