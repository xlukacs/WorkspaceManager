// Rust port of src/main/services/workspaceCommands.ts (commandIndex and
// listWorkspaceCommands) for the Tauri spike. Input is a v12 WorkspaceRecord
// from the store; output matches CommandListResponse / DockerCommandListResponse.
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

const REQUIREMENTS: [&str; 3] = ["requirements.txt", "requirements-dev.txt", "requirements.in"];

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn join_paths(base: &str, parts: &[&str]) -> String {
    let mut result = base.trim_end_matches(['/', '\\']).to_string();
    for part in parts {
        let part = part.trim_matches(['/', '\\']);
        if part.is_empty() || part == "." {
            continue;
        }
        result = format!("{result}/{part}");
    }
    result
}

fn normalize_compare_path(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn quoted(value: &str) -> String {
    if value.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '$' | '`')) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn rank_script_name(name: &str) -> i64 {
    let normalized = name.to_lowercase();
    if normalized == "dev" { 100 }
    else if normalized == "start" { 90 }
    else if normalized.ends_with(":dev") { 85 }
    else if normalized.contains("dev") { 82 }
    else if normalized.contains("serve") { 78 }
    else if normalized.contains("watch") { 76 }
    else if normalized.contains("build") { 48 }
    else if normalized.contains("test") { 42 }
    else { 20 }
}

fn install_source(path: &str) -> Option<&'static str> {
    if REQUIREMENTS.iter().any(|file| Path::new(&join_paths(path, &[file])).exists()) {
        Some("requirements")
    } else if Path::new(&join_paths(path, &["pyproject.toml"])).exists() {
        Some("pyproject")
    } else {
        None
    }
}

fn project_config_path(workspace: &Value, project: &Value, value: &str) -> String {
    let root = join_paths(field(workspace, "rootPath"), &[field(project, "relativePath")])
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let path = value.replace('\\', "/");
    let prefix = format!("{}/", normalize_compare_path(&root));
    if normalize_compare_path(&path).starts_with(&prefix) {
        path[root.len() + 1..].to_string()
    } else {
        value.to_string()
    }
}

fn python_install_line(workspace: &Value, project: &Value, source: Option<&str>) -> String {
    let main_path = join_paths(field(workspace, "rootPath"), &[field(project, "relativePath")]);
    let requirements = REQUIREMENTS
        .iter()
        .find(|name| Path::new(&join_paths(&main_path, &[name])).exists())
        .copied()
        .unwrap_or("requirements.txt");
    if source == Some("requirements") {
        format!("python -m pip install -r {}", quoted(requirements))
    } else {
        "python -m pip install -e .".to_string()
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

struct Index {
    commands: Vec<Value>,
    by_id: HashMap<String, usize>,
}

impl Index {
    fn get(&self, id: &str) -> Option<&Value> {
        self.by_id.get(id).map(|index| &self.commands[*index])
    }
}

fn command_index(workspace: &Value, checkout: &str) -> Index {
    let root_path = field(workspace, "rootPath");
    let workspace_id = field(workspace, "id");
    let favorites = string_list(workspace.get("favoriteCommandIds"));
    let projects = workspace.get("projects").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut commands: Vec<Value> = Vec::new();

    for project in &projects {
        let is_root = field(project, "id") == "root";
        let prefix = if is_root { workspace_id.to_string() } else { format!("{workspace_id}::{}", field(project, "id")) };
        let cwd = join_paths(checkout, &[field(project, "relativePath")]);
        let capabilities = string_list(project.get("capabilities"));
        let scripts = project.get("scripts").and_then(Value::as_object).cloned().unwrap_or_default();
        let package_manager = project.get("packageManager").and_then(Value::as_str).unwrap_or("unknown");

        let mut add = |key: &str, name: &str, script: &str, kind: &str, rank: i64, synthetic: Option<&str>, description: &str| {
            let id = format!("{prefix}::{key}");
            let mut command = Map::new();
            command.insert("id".into(), json!(id));
            command.insert("workspaceId".into(), json!(workspace_id));
            command.insert("projectId".into(), project.get("id").cloned().unwrap_or(Value::Null));
            command.insert("projectName".into(), project.get("name").cloned().unwrap_or(Value::Null));
            command.insert("scope".into(), json!(if is_root { "root" } else { "project" }));
            command.insert("kind".into(), json!(kind));
            command.insert("name".into(), json!(name));
            command.insert("script".into(), json!(script));
            command.insert("description".into(), json!(description));
            command.insert("title".into(), json!(if is_root { name.to_string() } else { format!("{} · {name}", field(project, "name")) }));
            command.insert("cwd".into(), json!(cwd));
            command.insert("packageManager".into(), json!(package_manager));
            command.insert("rank".into(), json!(rank));
            command.insert("favorite".into(), json!(favorites.contains(&id)));
            command.insert("prerequisiteCommandIds".into(), json!([]));
            command.insert("prerequisiteTitles".into(), json!([]));
            command.insert("hasChain".into(), json!(false));
            if let Some(synthetic) = synthetic {
                command.insert("synthetic".into(), json!(synthetic));
            }
            commands.push(Value::Object(command));
        };

        for (name, script) in &scripts {
            let script = script.as_str().unwrap_or_default();
            add(&format!("{}{name}", if is_root { "root::" } else { "" }), name, script, "script", rank_script_name(name), None, script);
        }

        if capabilities.iter().any(|capability| capability == "node") && !scripts.contains_key("install") {
            let manager = if package_manager == "unknown" { "npm" } else { package_manager };
            add("synthetic::node-install", "install", &format!("{manager} install"), "script", 72, Some("node-install"), "");
        }

        let python_source = project
            .pointer("/python/installSource")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| if is_root { install_source(root_path).map(str::to_string) } else { None });
        if python_source.is_some() && !scripts.contains_key("python:install") {
            let line = python_install_line(workspace, project, python_source.as_deref());
            add("synthetic::python-install", "python:install", &line, "script", 68, Some("python-install"), "");
        }

        if let Some(docker) = project.get("docker").filter(|docker| !docker.is_null()) {
            if let Some(compose) = docker.get("composeFile").and_then(Value::as_str) {
                let base = format!("docker compose -f {}", quoted(&project_config_path(workspace, project, compose)));
                for (key, name, args, rank, description) in [
                    ("compose-up", "Compose Up", "up", 100, "Start the stack in attached mode"),
                    ("compose-build", "Compose Build", "build", 86, "Build compose services"),
                    ("compose-logs", "Compose Logs", "logs -f", 82, "Stream logs for all services"),
                    ("compose-ps", "Compose Ps", "ps", 60, "List service state"),
                    ("compose-down", "Compose Down", "down", 42, "Stop and remove the stack"),
                ] {
                    add(&format!("docker::{key}"), name, &format!("{base} {args}"), "docker", rank, None, description);
                }
                for service in string_list(docker.get("services")) {
                    add(&format!("docker::service-up-{service}"), &format!("{service} Up"), &format!("{base} up {service}"), "docker", 88, None, &format!("Start {service} only"));
                    add(&format!("docker::service-logs-{service}"), &format!("{service} Logs"), &format!("{base} logs -f {service}"), "docker", 76, None, &format!("Stream logs for {service}"));
                }
            }
            if let Some(dockerfile) = docker.get("dockerfile").and_then(Value::as_str) {
                let base = join_paths(root_path, &[field(project, "relativePath")]);
                let image = base
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .to_lowercase()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                    .collect::<String>();
                add(
                    "docker::docker-build",
                    "Build Image",
                    &format!("docker build -t {image}:local -f {} .", quoted(&project_config_path(workspace, project, dockerfile))),
                    "docker",
                    84,
                    None,
                    &format!("Build {image} from Dockerfile"),
                );
            }
        }
    }

    let root = projects.iter().find(|project| field(project, "id") == "root");
    for action in workspace.get("runActions").and_then(Value::as_array).cloned().unwrap_or_default() {
        let action_id = field(&action, "id");
        let id = format!("{workspace_id}::run-action::{action_id}");
        commands.push(json!({
            "id": id,
            "workspaceId": workspace_id,
            "projectId": root.map(|root| root.get("id").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null),
            "projectName": root.map(|root| root.get("name").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null),
            "scope": "root",
            "kind": "run-action",
            "name": field(&action, "description"),
            "title": field(&action, "description"),
            "cwd": root_path,
            "script": field(&action, "command"),
            "description": field(&action, "command"),
            "rank": 110,
            "packageManager": root.map(|root| root.get("packageManager").cloned().unwrap_or(json!("unknown"))).unwrap_or(json!("unknown")),
            "favorite": workspace.get("defaultRunActionId").and_then(Value::as_str) == Some(action_id),
            "prerequisiteCommandIds": [],
            "prerequisiteTitles": [],
            "hasChain": false
        }));
    }

    let by_id = commands
        .iter()
        .enumerate()
        .map(|(index, command)| (field(command, "id").to_string(), index))
        .collect();
    Index { commands, by_id }
}

/// CommandListResponse for one workspace.
pub fn list_commands(workspace: &Value) -> Value {
    if workspace.is_null() {
        return json!({ "favorites": [], "groups": [] });
    }
    let index = command_index(workspace, field(workspace, "rootPath"));
    let chains = workspace.get("commandChains").and_then(Value::as_object).cloned().unwrap_or_default();
    let commands: Vec<Value> = index
        .commands
        .iter()
        .map(|command| {
            let id = field(command, "id");
            let ids: Vec<String> = string_list(chains.get(id))
                .into_iter()
                .filter(|prerequisite| index.by_id.contains_key(prerequisite))
                .collect();
            let mut command = command.clone();
            command["prerequisiteTitles"] = json!(ids
                .iter()
                .map(|prerequisite| field(index.get(prerequisite).unwrap(), "title").to_string())
                .collect::<Vec<_>>());
            command["hasChain"] = json!(!ids.is_empty());
            command["prerequisiteCommandIds"] = json!(ids);
            command
        })
        .collect();

    let projects = workspace.get("projects").and_then(Value::as_array).cloned().unwrap_or_default();
    let groups: Vec<Value> = projects
        .iter()
        .filter_map(|project| {
            let project_id = field(project, "id");
            let mut grouped: Vec<Value> = commands
                .iter()
                .filter(|command| field(command, "projectId") == project_id)
                .cloned()
                .collect();
            if grouped.is_empty() {
                return None;
            }
            grouped.sort_by(|left, right| {
                let rank = right.get("rank").and_then(Value::as_i64).unwrap_or(0)
                    .cmp(&left.get("rank").and_then(Value::as_i64).unwrap_or(0));
                rank.then_with(|| field(left, "name").cmp(field(right, "name")))
            });
            Some(json!({
                "key": project_id,
                "title": field(project, "name"),
                "projectId": project_id,
                "relativePath": field(project, "relativePath"),
                "capabilities": project.get("capabilities").cloned().unwrap_or(json!([])),
                "commands": grouped
            }))
        })
        .collect();

    let favorites: Vec<Value> = commands
        .iter()
        .filter(|command| command.get("favorite").and_then(Value::as_bool).unwrap_or(false))
        .cloned()
        .collect();
    json!({ "favorites": favorites, "groups": groups })
}

/// DockerCommandListResponse: the docker commands of CommandListResponse.
pub fn list_docker(workspace: &Value) -> Value {
    let list = list_commands(workspace);
    let groups: Vec<Value> = list
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|group| {
            let commands: Vec<Value> = group
                .get("commands")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|command| field(command, "kind") == "docker")
                .map(|mut command| {
                    command["shellLine"] = command.get("script").cloned().unwrap_or(Value::Null);
                    command
                })
                .collect();
            if commands.is_empty() {
                return None;
            }
            let mut group = group;
            group["commands"] = json!(commands);
            Some(group)
        })
        .collect();
    json!({ "groups": groups })
}

#[allow(dead_code)]
fn exists(path: &str) -> bool {
    fs::metadata(path).is_ok()
}

// ---- run plans (resolveRunPlan) ----

fn workspace_worktrees(workspace: &Value) -> Vec<Value> {
    let list: Vec<Value> = workspace
        .get("gitWorktrees")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|worktree| !worktree.get("isBare").and_then(Value::as_bool).unwrap_or(false))
        .collect();
    if !list.is_empty() {
        return list;
    }
    json!([{
        "path": field(workspace, "rootPath"),
        "branch": workspace.pointer("/gitSummary/branch").cloned().unwrap_or(Value::Null),
        "isMain": true,
        "isMissing": false
    }])
    .as_array()
    .cloned()
    .unwrap()
}

/// resolveRunWorktreePath: main checkout by default, else a known, present worktree.
pub fn resolve_worktree_path(workspace: &Value, worktree: Option<&str>) -> Result<String, String> {
    let worktrees = workspace_worktrees(workspace);
    let main = worktrees
        .iter()
        .find(|worktree| worktree.get("isMain").and_then(Value::as_bool).unwrap_or(false))
        .or_else(|| worktrees.first())
        .map(|worktree| field(worktree, "path").to_string())
        .unwrap_or_else(|| field(workspace, "rootPath").to_string());

    let query = worktree.unwrap_or_default().trim();
    if query.is_empty() {
        return Ok(main);
    }
    let target = normalize_compare_path(query);
    let found = worktrees
        .iter()
        .find(|worktree| normalize_compare_path(field(worktree, "path")) == target)
        .or_else(|| worktrees.iter().find(|worktree| field(worktree, "branch") == query));
    let Some(found) = found else {
        return Err(format!("Unknown worktree \"{query}\"."));
    };
    if found.get("isMissing").and_then(Value::as_bool).unwrap_or(false) {
        return Err(format!("Worktree \"{query}\" is missing on disk."));
    }
    let path = field(found, "path").to_string();
    if !exists(&path) {
        return Err(format!("Worktree \"{query}\" is missing on disk."));
    }
    Ok(path)
}

fn project_python_environment(workspace: &Value, project: &Value, checkout: &str, windows: bool) -> Option<Value> {
    let venv = project.pointer("/python/venvRelativePath")?.as_str()?;
    let root = join_paths(checkout, &[field(project, "relativePath"), venv]);
    let scripts = join_paths(&root, &[if windows { "Scripts" } else { "bin" }]);
    Some(json!({
        "id": format!("{}::{}::venv", field(workspace, "id"), field(project, "id")),
        "name": venv.rsplit(['/', '\\']).next().unwrap_or(venv),
        "kind": "venv",
        "rootPath": root,
        "scriptsPath": scripts,
        "pythonPath": join_paths(&scripts, &[if windows { "python.exe" } else { "python" }])
    }))
}

fn expand(index: &Index, chains: &Map<String, Value>, id: &str) -> Result<Vec<Value>, String> {
    fn visit(
        index: &Index,
        chains: &Map<String, Value>,
        id: &str,
        visiting: &mut Vec<String>,
        seen: &mut Vec<String>,
        ordered: &mut Vec<Value>,
    ) -> Result<(), String> {
        if visiting.iter().any(|entry| entry == id) {
            return Err("Command prerequisite cycle detected.".to_string());
        }
        if seen.iter().any(|entry| entry == id) {
            return Ok(());
        }
        let command = index.get(id).ok_or_else(|| format!("Unknown prerequisite command: {id}"))?;
        visiting.push(id.to_string());
        for prerequisite in string_list(chains.get(id)) {
            visit(index, chains, &prerequisite, visiting, seen, ordered)?;
        }
        visiting.pop();
        seen.push(id.to_string());
        ordered.push(command.clone());
        Ok(())
    }
    let mut ordered = Vec::new();
    visit(index, chains, id, &mut Vec::new(), &mut Vec::new(), &mut ordered)?;
    Ok(ordered)
}

/// validateWorkspaceCommandChain: reject unknown/self prerequisites and cycles
/// before storing a chain.
pub fn validate_chain(workspace: &Value, command_id: &str, prerequisites: &[String]) -> Result<Vec<String>, String> {
    let index = command_index(workspace, field(workspace, "rootPath"));
    if index.get(command_id).is_none() {
        return Err(format!("Unknown command: {command_id}"));
    }
    let mut ids: Vec<String> = Vec::new();
    for id in prerequisites {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    if ids.iter().any(|id| id == command_id) {
        return Err("A command cannot depend on itself.".to_string());
    }
    let mut chains = workspace.get("commandChains").and_then(Value::as_object).cloned().unwrap_or_default();
    chains.insert(command_id.to_string(), serde_json::json!(ids));
    expand(&index, &chains, command_id)?;
    Ok(ids)
}

/// resolveRunPlan: the shell steps for a command, expanding prerequisite chains.
pub fn resolve_run_plan(workspace: &Value, command_id: &str, worktree: Option<&str>) -> Result<Option<Value>, String> {
    let checkout = resolve_worktree_path(workspace, worktree)?;
    let index = command_index(workspace, &checkout);
    let Some(target) = index.get(command_id) else {
        return Ok(None);
    };
    let chains = workspace.get("commandChains").and_then(Value::as_object).cloned().unwrap_or_default();
    let ordered = expand(&index, &chains, command_id)?;
    let projects = workspace.get("projects").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut environments: HashMap<String, Value> = HashMap::new();
    let mut steps: Vec<Value> = Vec::new();

    for command in &ordered {
        let project_id = field(command, "projectId");
        let project = projects
            .iter()
            .find(|project| field(project, "id") == project_id)
            .or_else(|| projects.iter().find(|project| field(project, "id") == "root"))
            .or_else(|| projects.first())
            .cloned()
            .ok_or_else(|| format!("Project not found for command: {}", field(command, "id")))?;
        let cwd = join_paths(&checkout, &[field(&project, "relativePath")]);
        if worktree.is_some_and(|value| !value.trim().is_empty()) && !Path::new(&cwd).is_dir() {
            return Err(format!("Project folder \"{}\" is missing in checkout: {checkout}", field(&project, "relativePath")));
        }
        let environment = project_python_environment(workspace, &project, &checkout, cfg!(windows))
            .or_else(|| environments.get(project_id).cloned());
        let execution = |shell_line: &str, python: Option<Value>| {
            json!({
                "commandId": field(command, "id"),
                "title": field(command, "title"),
                "cwd": cwd,
                "shellLine": shell_line,
                "pythonEnvironment": python
            })
        };

        let synthetic = command.get("synthetic").and_then(Value::as_str);
        if synthetic == Some("python-install") {
            let venv = project.pointer("/python/venvRelativePath").and_then(Value::as_str).unwrap_or(".venv");
            let python = project_python_environment(
                workspace,
                &json!({ "id": field(&project, "id"), "relativePath": field(&project, "relativePath"),
                         "python": { "venvRelativePath": venv } }),
                &checkout,
                cfg!(windows),
            );
            if let Some(python) = python {
                environments.insert(project_id.to_string(), python.clone());
                let install = execution(&python_install_line(workspace, &project, project.pointer("/python/installSource").and_then(Value::as_str)), Some(python.clone()));
                if exists(field(&python, "pythonPath")) {
                    steps.push(install);
                } else {
                    let mut create = execution(&format!("{} -m venv {}", if cfg!(windows) { "py -3" } else { "python3" }, quoted(venv)), None);
                    create["commandId"] = json!(format!("{}::create-env", field(command, "id")));
                    create["title"] = json!("Create .venv");
                    steps.push(create);
                    steps.push(install);
                }
                continue;
            }
        }
        if field(command, "kind") != "script" || synthetic == Some("node-install") {
            steps.push(execution(field(command, "script"), environment));
            continue;
        }
        let manager = match field(&project, "packageManager") {
            "unknown" | "" => "npm",
            other => other,
        };
        steps.push(execution(&format!("{manager} run {}", field(command, "name")), environment));
    }

    let shell_line = if ordered.len() > 1 {
        steps.iter().map(|step| field(step, "title").to_string()).collect::<Vec<_>>().join(" -> ")
    } else if steps.len() > 1 {
        field(target, "script").to_string()
    } else {
        steps.first().map(|step| field(step, "shellLine").to_string()).unwrap_or_default()
    };
    Ok(Some(json!({
        "kind": if steps.len() > 1 { "chain" } else { "single" },
        "commandId": command_id,
        "title": field(target, "title"),
        "shellLine": shell_line,
        "steps": steps
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Value {
        json!({
            "id": "w1",
            "rootPath": "/repo",
            "favoriteCommandIds": ["w1::root::dev"],
            "commandChains": { "w1::root::build": ["w1::root::test"] },
            "runActions": [{ "id": "a1", "command": "make ship", "description": "Ship it" }],
            "defaultRunActionId": "a1",
            "projects": [
                {
                    "id": "root", "name": "repo", "relativePath": ".", "capabilities": ["node", "docker"],
                    "packageManager": "pnpm",
                    "scripts": { "dev": "vite", "build": "tsc", "test": "vitest" },
                    "docker": { "composeFile": "compose.yml", "dockerfile": null, "services": ["db"] }
                },
                {
                    "id": "pkg", "name": "web", "relativePath": "apps/web", "capabilities": ["node"],
                    "packageManager": "npm", "scripts": {}, "docker": null
                }
            ]
        })
    }

    #[test]
    fn lists_script_docker_run_action_and_synthetic_commands() {
        let list = list_commands(&workspace());
        let groups = list["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        let ids = |group: &Value| -> Vec<String> {
            group["commands"].as_array().unwrap().iter().map(|command| field(command, "id").to_string()).collect()
        };
        // rank: dev 100 > compose-up 100 (name tie-break) > build 48 > test 42
        let root = ids(&groups[0]);
        assert!(root.contains(&"w1::root::dev".to_string()));
        assert!(root.contains(&"w1::docker::compose-up".to_string()));
        assert!(root.contains(&"w1::docker::service-up-db".to_string()));
        assert!(root.contains(&"w1::run-action::a1".to_string()), "run actions belong to the root project group");
        // Empty scripts still get the synthetic installer.
        assert_eq!(ids(&groups[1]), vec!["w1::pkg::synthetic::node-install"]);
        assert_eq!(list["favorites"].as_array().unwrap().len(), 2);
        let build = groups[0]["commands"].as_array().unwrap().iter().find(|c| field(c, "id") == "w1::root::build").unwrap();
        assert_eq!(build["hasChain"], json!(true));
        assert_eq!(build["prerequisiteTitles"], json!(["test"]));
    }

    #[test]
    fn docker_list_keeps_only_docker_commands() {
        let docker = list_docker(&workspace());
        let commands = docker["groups"][0]["commands"].as_array().unwrap();
        assert!(commands.iter().all(|command| field(command, "kind") == "docker"));
        assert_eq!(commands[0]["shellLine"], commands[0]["script"]);
    }

    #[test]
    fn run_plans_expand_prerequisites_in_order() {
        let plan = resolve_run_plan(&workspace(), "w1::root::build", None).unwrap().expect("plan");
        let ids: Vec<&str> = plan["steps"].as_array().unwrap().iter().map(|step| step["commandId"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["w1::root::test", "w1::root::build"]);
        assert_eq!(plan["kind"], json!("chain"));
        assert!(resolve_run_plan(&workspace(), "w1::root::missing", None).unwrap().is_none());
    }

    #[test]
    fn a_worktree_must_belong_to_the_workspace_and_exist() {
        let root = std::env::temp_dir().join(format!("wsm-commands-{}", std::process::id()));
        let worktree = root.join(".worktrees/feature");
        std::fs::create_dir_all(&worktree).unwrap();
        let mut workspace = workspace();
        workspace["rootPath"] = json!(root.to_string_lossy());
        workspace["gitWorktrees"] = json!([
            { "path": root.to_string_lossy(), "branch": "main", "isMain": true, "isBare": false },
            { "path": worktree.to_string_lossy(), "branch": "feature", "isMain": false, "isBare": false }
        ]);
        let plan = resolve_run_plan(&workspace, "w1::root::dev", Some(worktree.to_str().unwrap())).unwrap().expect("plan");
        assert_eq!(plan["steps"][0]["cwd"], json!(worktree.to_string_lossy()));
        assert!(resolve_run_plan(&workspace, "w1::root::dev", Some("/unknown-worktree")).unwrap_err().contains("Unknown worktree"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validates_chains_before_storing() {
        let workspace = workspace();
        assert_eq!(
            validate_chain(&workspace, "w1::root::dev", &["w1::root::test".into(), "w1::root::test".into()]).unwrap(),
            vec!["w1::root::test"]
        );
        assert!(validate_chain(&workspace, "w1::root::dev", &["w1::root::dev".into()]).unwrap_err().contains("cannot depend on itself"));
        assert!(validate_chain(&workspace, "w1::root::dev", &["unknown".into()]).unwrap_err().contains("Unknown prerequisite"));
        // build already depends on test, so test -> build is a cycle.
        assert!(validate_chain(&workspace, "w1::root::test", &["w1::root::build".into()]).unwrap_err().contains("cycle"));
    }
}


