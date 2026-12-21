//! Sidebar ordering and group mutations, ported from
//! src/shared/workspaceGroups.ts so the Rust backend keeps the same invariants.
use serde_json::{json, Value};
use std::collections::HashMap;

fn order(item: &Value) -> i64 {
    item.get("order").and_then(Value::as_i64).unwrap_or(0)
}

fn name(item: &Value) -> &str {
    item.get("name").and_then(Value::as_str).unwrap_or_default()
}

pub fn sort_by_order(items: Vec<Value>) -> Vec<Value> {
    let mut items = items;
    items.sort_by(|left, right| order(left).cmp(&order(right)).then_with(|| name(left).cmp(name(right))));
    items
}

pub fn workspaces_in_group(workspaces: &[Value], group_id: Option<&str>) -> Vec<Value> {
    sort_by_order(
        workspaces
            .iter()
            .filter(|workspace| workspace.get("groupId").cloned().unwrap_or(Value::Null) == group_id.map(|id| json!(id)).unwrap_or(Value::Null))
            .cloned()
            .collect(),
    )
}

fn renumber(items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .enumerate()
        .map(|(index, mut item)| {
            if let Some(object) = item.as_object_mut() {
                object.insert("order".to_string(), json!(index));
            }
            item
        })
        .collect()
}

fn id_of(item: &Value) -> String {
    item.get("id").and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Move a workspace into `group_id` (None = ungrouped) at `index`, renumbering
/// the source and target groups. Other workspaces are untouched.
pub fn move_workspace(workspaces: Vec<Value>, workspace_id: &str, group_id: Option<&str>, index: usize) -> Vec<Value> {
    let Some(mut moving) = workspaces.iter().find(|workspace| id_of(workspace) == workspace_id).cloned() else {
        return workspaces;
    };
    let target_group = group_id.map(|id| json!(id)).unwrap_or(Value::Null);
    let source_group = moving.get("groupId").cloned().unwrap_or(Value::Null);

    let mut target: Vec<Value> = workspaces_in_group(&workspaces, group_id).into_iter().filter(|workspace| id_of(workspace) != workspace_id).collect();
    let index = index.min(target.len());
    if let Some(object) = moving.as_object_mut() {
        object.insert("groupId".to_string(), target_group.clone());
    }
    target.insert(index, moving);

    let mut updates: HashMap<String, Value> = renumber(target).into_iter().map(|workspace| (id_of(&workspace), workspace)).collect();
    if source_group != target_group {
        for workspace in renumber(workspaces_in_group(&workspaces, source_group.as_str()).into_iter().filter(|workspace| id_of(workspace) != workspace_id).collect()) {
            updates.insert(id_of(&workspace), workspace);
        }
    }
    workspaces
        .into_iter()
        .map(|workspace| updates.get(&id_of(&workspace)).cloned().unwrap_or(workspace))
        .collect()
}

/// Deleting a group keeps its workspaces: they move, in order, to the end of
/// the ungrouped list.
pub fn ungroup_workspaces(workspaces: Vec<Value>, group_id: &str) -> Vec<Value> {
    let ungrouped = workspaces_in_group(&workspaces, None).len();
    let updates: HashMap<String, Value> = workspaces_in_group(&workspaces, Some(group_id))
        .into_iter()
        .enumerate()
        .map(|(index, mut workspace)| {
            if let Some(object) = workspace.as_object_mut() {
                object.insert("groupId".to_string(), Value::Null);
                object.insert("order".to_string(), json!(ungrouped + index));
            }
            (id_of(&workspace), workspace)
        })
        .collect();
    workspaces
        .into_iter()
        .map(|workspace| updates.get(&id_of(&workspace)).cloned().unwrap_or(workspace))
        .collect()
}

/// Next `order` for a workspace appended to `group_id`.
pub fn next_order_in_group(workspaces: &[Value], group_id: Option<&str>) -> i64 {
    workspaces
        .iter()
        .filter(|workspace| workspace.get("groupId").cloned().unwrap_or(Value::Null) == group_id.map(|id| json!(id)).unwrap_or(Value::Null))
        .map(order)
        .max()
        .unwrap_or(-1)
        + 1
}

/// Apply a full group order; unknown ids are ignored and unlisted groups keep
/// their place at the end.
pub fn reorder_groups(groups: Vec<Value>, ids: &[String]) -> Vec<Value> {
    let listed: Vec<Value> = ids.iter().filter_map(|id| groups.iter().find(|group| group.get("id").and_then(Value::as_str) == Some(id.as_str())).cloned()).collect();
    let listed_ids: Vec<String> = listed.iter().map(id_of).collect();
    let rest: Vec<Value> = groups.into_iter().filter(|group| !listed_ids.contains(&id_of(group))).collect();
    listed
        .into_iter()
        .chain(sort_by_order(rest))
        .enumerate()
        .map(|(index, mut group)| {
            if let Some(object) = group.as_object_mut() {
                object.insert("order".to_string(), json!(index));
            }
            group
        })
        .collect()
}

/// Group colors are `#rrggbb` or null; anything else is rejected.
pub fn normalize_group_color(color: Option<&Value>) -> Result<Value, String> {
    let Some(color) = color else { return Ok(Value::Null) };
    if color.is_null() {
        return Ok(Value::Null);
    }
    let text = color.as_str().ok_or_else(|| format!("Invalid group color: {color}"))?;
    if text.is_empty() {
        return Ok(Value::Null);
    }
    let trimmed = text.trim();
    let valid = trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].chars().all(|character| character.is_ascii_hexdigit());
    if !valid {
        return Err(format!("Invalid group color: {text}"));
    }
    Ok(json!(trimmed.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(id: &str, group: Option<&str>, order: i64) -> Value {
        json!({ "id": id, "name": id, "groupId": group, "order": order })
    }

    #[test]
    fn moving_a_workspace_renumbers_both_groups() {
        let workspaces = vec![workspace("a", Some("g1"), 0), workspace("b", Some("g1"), 1), workspace("c", None, 0)];
        let moved = move_workspace(workspaces, "b", None, 0);
        let by_id = |id: &str| moved.iter().find(|workspace| workspace["id"] == json!(id)).unwrap().clone();
        assert_eq!(by_id("b")["groupId"], Value::Null);
        assert_eq!(by_id("b")["order"], json!(0));
        assert_eq!(by_id("c")["order"], json!(1));
        assert_eq!(by_id("a")["order"], json!(0));
    }

    #[test]
    fn deleting_a_group_appends_its_workspaces_to_the_ungrouped_list() {
        let workspaces = vec![workspace("u", None, 0), workspace("a", Some("g1"), 0), workspace("b", Some("g1"), 1)];
        let ungrouped = ungroup_workspaces(workspaces, "g1");
        let by_id = |id: &str| ungrouped.iter().find(|workspace| workspace["id"] == json!(id)).unwrap().clone();
        assert_eq!(by_id("a")["order"], json!(1));
        assert_eq!(by_id("b")["order"], json!(2));
        assert_eq!(by_id("a")["groupId"], Value::Null);
    }

    #[test]
    fn group_reorder_keeps_unlisted_groups_at_the_end() {
        let groups = vec![json!({ "id": "a", "name": "A", "order": 0 }), json!({ "id": "b", "name": "B", "order": 1 }), json!({ "id": "c", "name": "C", "order": 2 })];
        let reordered = reorder_groups(groups, &["c".to_string(), "a".to_string(), "unknown".to_string()]);
        let ids: Vec<&str> = reordered.iter().map(|group| group["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["c", "a", "b"]);
        assert_eq!(reordered[2]["order"], json!(2));
    }

    #[test]
    fn group_colors_are_validated() {
        assert_eq!(normalize_group_color(Some(&json!("#AABBCC"))).unwrap(), json!("#aabbcc"));
        assert_eq!(normalize_group_color(Some(&Value::Null)).unwrap(), Value::Null);
        assert!(normalize_group_color(Some(&json!("red"))).is_err());
    }
}
