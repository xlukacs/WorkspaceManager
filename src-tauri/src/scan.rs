// Basic Rust port of workspaceDiscovery/projectDiscovery for the Tauri spike:
// one workspace record from a folder, with its detected projects. It is
// intentionally simpler than the Electron scan (no monorepo glob expansion).
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const IGNORED: [&str; 14] = [
    "node_modules", ".git", ".venv", "venv", "env", "__pycache__", "dist", "build", "out", ".next", ".turbo",
    ".cache", "coverage", ".worktrees",
];
const PYTHON_MARKERS: [&str; 3] = ["requirements.txt", "pyproject.toml", "setup.py"];
const DOCKER_MARKERS: [&str; 5] = ["Dockerfile", "compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];
const MAX_DEPTH: usize = 2;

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

fn basename(path: &str) -> String {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn package_manager(root: &str, manifest: Option<&Value>) -> &'static str {
    if let Some(field) = manifest.and_then(|manifest| manifest.get("packageManager")).and_then(Value::as_str) {
        if field.starts_with("pnpm") { return "pnpm"; }
        if field.starts_with("yarn") { return "yarn"; }
        if field.starts_with("npm") { return "npm"; }
    }
    if Path::new(&format!("{root}/pnpm-lock.yaml")).exists() { return "pnpm"; }
    if Path::new(&format!("{root}/yarn.lock")).exists() { return "yarn"; }
    if Path::new(&format!("{root}/package-lock.json")).exists() { return "npm"; }
    if manifest.is_some() { "npm" } else { "unknown" }
}

fn docker_config(path: &str) -> Value {
    let compose = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"]
        .iter()
        .find(|file| Path::new(&format!("{path}/{file}")).exists())
        .map(|file| file.to_string());
    let dockerfile = if Path::new(&format!("{path}/Dockerfile")).exists() { Some("Dockerfile".to_string()) } else { None };
    if compose.is_none() && dockerfile.is_none() {
        return Value::Null;
    }
    json!({ "composeFile": compose, "dockerfile": dockerfile, "services": [] })
}

fn python_environment(path: &str) -> Value {
    for name in [".venv", "venv", "env"] {
        let root = format!("{path}/{name}");
        let scripts = format!("{root}/bin");
        let python = format!("{scripts}/python");
        if Path::new(&python).exists() {
            return json!({ "id": create_id(&root), "name": name, "kind": "venv", "rootPath": root, "scriptsPath": scripts, "pythonPath": python });
        }
    }
    Value::Null
}

fn project(path: &str, relative: &str, source: &str, is_root: bool) -> Option<Value> {
    let manifest = read_json(Path::new(&format!("{path}/package.json")));
    let python_marker = PYTHON_MARKERS.iter().any(|file| Path::new(&format!("{path}/{file}")).exists());
    let docker = docker_config(path);
    let has_docker = !docker.is_null();
    if manifest.is_none() && !python_marker && !has_docker && !is_root {
        return None;
    }
    let python = python_environment(path);
    let mut capabilities: Vec<&str> = Vec::new();
    if manifest.is_some() { capabilities.push("node"); }
    if python_marker || !python.is_null() { capabilities.push("python"); }
    if has_docker { capabilities.push("docker"); }
    let scripts = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("scripts"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Some(json!({
        "id": if is_root { "root".to_string() } else { create_id(path) },
        "name": manifest.as_ref().and_then(|manifest| manifest.get("name")).and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| basename(path)),
        "relativePath": relative,
        "capabilities": capabilities,
        "source": source,
        "packageManager": manifest.as_ref().map(|_| package_manager(path, manifest.as_ref())),
        "scripts": scripts,
        "docker": docker,
        "python": if python_marker || !python.is_null() {
            json!({ "venvRelativePath": python.get("name"), "installSource": if PYTHON_MARKERS.iter().any(|file| Path::new(&format!("{path}/{file}")).exists()) { "requirements" } else { "pyproject" } })
        } else { Value::Null }
    }))
}

fn walk(root: &str, depth: usize, found: &mut Vec<(String, String)>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) || IGNORED.contains(&name.as_str()) {
            continue;
        }
        let path = format!("{root}/{name}");
        let relative = path.trim_start_matches(&format!("{}/", root.trim_end_matches('/'))).to_string();
        found.push((path.clone(), relative));
        walk(&path, depth + 1, found);
    }
}

/// Scan one folder into a workspace record (the shape of WorkspaceRecord).
pub fn scan_workspace(root_path: &str, group_id: Option<&str>) -> Value {
    let root = root_path.trim_end_matches(['/', '\\']).to_string();
    let manifest = read_json(Path::new(&format!("{root}/package.json")));
    let mut projects: Vec<Value> = Vec::new();
    if let Some(root_project) = project(&root, ".", "root", true) {
        projects.push(root_project);
    }
    let mut children = Vec::new();
    walk(&root, 1, &mut children);
    for (path, relative) in children {
        if let Some(found) = project(&path, &relative, "scanned", false) {
            projects.push(found);
        }
    }
    json!({
        "version": 14,
        "id": create_id(&root),
        "name": manifest.as_ref().and_then(|manifest| manifest.get("name")).and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| basename(&root)),
        "nameOverride": null,
        "order": 0,
        "rootPath": root,
        "groupId": group_id,
        "openTarget": null,
        "projects": projects,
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
    let has_git = Path::new(&format!("{path}/.git")).exists();
    let has_package = Path::new(&format!("{path}/package.json")).exists();
    let has_python = PYTHON_MARKERS.iter().any(|file| Path::new(&format!("{path}/{file}")).exists());
    let has_docker = DOCKER_MARKERS.iter().any(|file| Path::new(&format!("{path}/{file}")).exists());
    if !has_git && !has_package && !has_python && !has_docker {
        return None;
    }
    Some(json!({ "rootPath": path, "name": basename(path), "hasGit": has_git, "hasPackageJson": has_package }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_the_typescript_hash() {
        // createId('/repos/demo') computed by src/main/services/discoveryMetadata.ts
        assert_eq!(create_id(""), "45h");
        assert_eq!(create_id("/repos/demo"), "2oj1m7");
    }

    #[test]
    fn scans_projects_and_ignores_node_modules() {
        let root = std::env::temp_dir().join(format!("wsm-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("apps/web")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"demo","scripts":{"dev":"vite"}}"#).unwrap();
        fs::write(root.join("apps/web/package.json"), r#"{"name":"web"}"#).unwrap();
        fs::write(root.join("node_modules/pkg/package.json"), r#"{"name":"ignored"}"#).unwrap();
        let scanned = scan_workspace(root.to_str().unwrap(), Some("g1"));
        let names: Vec<String> = scanned["projects"].as_array().unwrap().iter().map(|project| project["name"].as_str().unwrap_or_default().to_string()).collect();
        assert_eq!(names, vec!["demo", "web"]);
        assert_eq!(scanned["groupId"], json!("g1"));
        assert_eq!(scanned["projects"][0]["source"], json!("root"));
        assert_eq!(scanned["projects"][1]["source"], json!("scanned"));
        let _ = fs::remove_dir_all(&root);
    }
}
