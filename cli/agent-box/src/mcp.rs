use crate::config::McpServer;
use crate::Agent;
use dialoguer::{theme::ColorfulTheme, FuzzySelect};
use similar::TextDiff;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(crate) fn apply_workspace_mcp_config(
    agent: Agent,
    project: &Path,
    servers: &[McpServer],
) -> Result<(), String> {
    if servers.is_empty() {
        return Ok(());
    }
    let path = match agent {
        Agent::Codex => project.join(".codex/config.toml"),
        Agent::Claude => project.join(".mcp.json"),
    };
    let existing = match fs::read_to_string(&path) {
        Ok(existing) => Some(existing),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let (merged, changed_servers) = match agent {
        Agent::Codex => merge_codex_mcp_config(existing.as_deref(), servers)?,
        Agent::Claude => merge_claude_mcp_config(existing.as_deref(), servers)?,
    };
    if changed_servers.is_empty() {
        println!("Workspace MCP config already matches {}", path.display());
        return Ok(());
    }
    println!("Workspace MCP changes: {}", changed_servers.join(", "));
    print!(
        "{}",
        workspace_mcp_diff(&path, existing.as_deref(), &merged)
    );
    if existing.is_some() {
        let choices = [
            "Apply workspace MCP changes (box.toml wins conflicts)",
            "Keep existing file (skip workspace MCP changes)",
            "Cancel launch",
        ];
        let selected = FuzzySelect::with_theme(&ColorfulTheme::default())
            .with_prompt(format!("Merge workspace MCPs into {}?", path.display()))
            .items(&choices)
            .default(0)
            .interact_opt()
            .map_err(|error| format!("cannot choose MCP config action: {error}"))?;
        match selected {
            Some(0) => {
                backup_file(&path)?;
            }
            Some(1) => {
                println!("Keeping existing MCP entries; workspace MCP changes were skipped");
                return Ok(());
            }
            _ => return Err("launch cancelled while resolving project MCP config".to_string()),
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    fs::write(&path, merged)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    println!("Merged workspace MCP config into {}", path.display());
    Ok(())
}

fn workspace_mcp_diff(path: &Path, existing: Option<&str>, merged: &str) -> String {
    let current_label = if existing.is_some() {
        format!("{} (current)", path.display())
    } else {
        "/dev/null".to_string()
    };
    let merged_label = format!("{} (workspace MCP)", path.display());
    TextDiff::from_lines(existing.unwrap_or_default(), merged)
        .unified_diff()
        .header(&current_label, &merged_label)
        .to_string()
}

fn backup_file(path: &Path) -> Result<PathBuf, String> {
    let content =
        fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let base = path.with_extension(format!("{extension}.agent-box-backup"));
    let mut backup = base.clone();
    let mut suffix = 1u32;
    while backup.exists() {
        backup = PathBuf::from(format!("{}.{}", base.display(), suffix));
        suffix += 1;
    }
    fs::write(&backup, content)
        .map_err(|error| format!("cannot create backup {}: {error}", backup.display()))?;
    println!("Backed up existing config to {}", backup.display());
    Ok(backup)
}

fn merge_codex_mcp_config(
    existing: Option<&str>,
    servers: &[McpServer],
) -> Result<(String, Vec<String>), String> {
    let mut document = existing
        .unwrap_or_default()
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| format!("invalid Codex project TOML: {error}"))?;
    if document.as_table().get("mcp_servers").is_none() {
        document.as_table_mut().insert(
            "mcp_servers",
            toml_edit::Item::Table(toml_edit::Table::new()),
        );
    }
    let mcp_servers = document
        .as_table_mut()
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_mut)
        .ok_or_else(|| "Codex project config mcp_servers must be a TOML table".to_string())?;
    let mut changed = Vec::new();
    for server in servers {
        let matches = mcp_servers
            .get(&server.name)
            .is_some_and(|existing| codex_server_matches(existing, server));
        if !matches {
            mcp_servers.insert(&server.name, codex_server_item(server));
            changed.push(server.name.clone());
        }
    }
    Ok((document.to_string(), changed))
}

fn codex_server_item(server: &McpServer) -> toml_edit::Item {
    let mut table = toml_edit::Table::new();
    if let Some(command) = &server.command {
        table.insert("command", toml_edit::value(command.clone()));
        let args = server.args.iter().cloned().collect::<toml_edit::Array>();
        table.insert("args", toml_edit::value(args));
    } else if let Some(url) = &server.url {
        table.insert("url", toml_edit::value(url.clone()));
    }
    toml_edit::Item::Table(table)
}

fn codex_server_matches(existing: &toml_edit::Item, desired: &McpServer) -> bool {
    match (&desired.command, &desired.url) {
        (Some(command), None) => {
            existing.get("command").and_then(toml_edit::Item::as_str) == Some(command.as_str())
                && existing.get("url").is_none()
                && existing
                    .get("args")
                    .and_then(toml_edit::Item::as_array)
                    .map(|args| {
                        args.iter()
                            .filter_map(toml_edit::Value::as_str)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                    == desired.args.iter().map(String::as_str).collect::<Vec<_>>()
        }
        (None, Some(url)) => {
            existing.get("url").and_then(toml_edit::Item::as_str) == Some(url.as_str())
                && existing.get("command").is_none()
        }
        _ => false,
    }
}

fn merge_claude_mcp_config(
    existing: Option<&str>,
    servers: &[McpServer],
) -> Result<(String, Vec<String>), String> {
    let mut document = match existing {
        Some(contents) => serde_json::from_str::<serde_json::Value>(contents)
            .map_err(|error| format!("invalid Claude project MCP JSON: {error}"))?,
        None => serde_json::json!({}),
    };
    let root = document
        .as_object_mut()
        .ok_or_else(|| "Claude project MCP config must be a JSON object".to_string())?;
    let mcp_servers = root
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "Claude project config mcpServers must be a JSON object".to_string())?;
    let mut changed = Vec::new();
    for server in servers {
        let desired = claude_server_value(server);
        let matches = mcp_servers
            .get(&server.name)
            .is_some_and(|existing| claude_server_matches(existing, server));
        if !matches {
            mcp_servers.insert(server.name.clone(), desired);
            changed.push(server.name.clone());
        }
    }
    let contents = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("cannot serialize Claude project MCP config: {error}"))?;
    Ok((format!("{contents}\n"), changed))
}

fn claude_server_value(server: &McpServer) -> serde_json::Value {
    if let Some(command) = &server.command {
        serde_json::json!({ "command": command, "args": server.args.clone() })
    } else {
        serde_json::json!({ "type": "http", "url": server.url.clone() })
    }
}

fn claude_server_matches(existing: &serde_json::Value, desired: &McpServer) -> bool {
    match (&desired.command, &desired.url) {
        (Some(command), None) => {
            existing.get("command").and_then(serde_json::Value::as_str) == Some(command.as_str())
                && existing.get("url").is_none()
                && existing
                    .get("args")
                    .and_then(serde_json::Value::as_array)
                    .map(|args| {
                        args.iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                    == desired.args.iter().map(String::as_str).collect::<Vec<_>>()
        }
        (None, Some(url)) => {
            existing.get("type").and_then(serde_json::Value::as_str) == Some("http")
                && existing.get("url").and_then(serde_json::Value::as_str) == Some(url.as_str())
                && existing.get("command").is_none()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_shows_all_changes_and_missing_newline() {
        let current = "setting = 1\n[mcp_servers.docs]\nurl = \"old\"";
        let merged = "setting = 1\n[mcp_servers.docs]\nurl = \"new\"\n";
        let diff = workspace_mcp_diff(Path::new("config.toml"), Some(current), merged);
        assert!(diff.contains("--- config.toml (current)\n+++ config.toml (workspace MCP)\n"));
        assert!(diff.contains("-url = \"old\"\n\\ No newline at end of file\n+url = \"new\"\n"));
    }

    #[test]
    fn diff_shows_new_file() {
        let diff = workspace_mcp_diff(Path::new(".mcp.json"), None, "{\n  \"mcpServers\": {}\n}\n");
        assert!(diff.starts_with("--- /dev/null\n+++ .mcp.json (workspace MCP)\n"));
        assert!(diff.contains("+{\n+  \"mcpServers\": {}\n+}\n"));
    }

    #[test]
    fn merges_codex_mcp_config_without_losing_project_settings() {
        let servers = vec![McpServer {
            name: "docs".to_string(),
            command: None,
            args: Vec::new(),
            url: Some("https://example.com/mcp".to_string()),
        }];
        let existing =
            "model = \"test-model\"\n\n[mcp_servers.other]\nurl = \"https://other.example/mcp\"\n";
        let (merged, changed) = merge_codex_mcp_config(Some(existing), &servers).unwrap();
        assert_eq!(changed, vec!["docs".to_string()]);
        assert!(merged.contains("model = \"test-model\""));
        assert!(merged.contains("[mcp_servers.other]"));
        assert!(merged.contains("[mcp_servers.docs]"));
        assert!(merge_codex_mcp_config(Some(&merged), &servers)
            .unwrap()
            .1
            .is_empty());
        let conflict = "[mcp_servers.docs]\nurl = \"https://old.example/mcp\"\n";
        let (updated, changed) = merge_codex_mcp_config(Some(conflict), &servers).unwrap();
        assert_eq!(changed, vec!["docs".to_string()]);
        assert!(updated.contains("https://example.com/mcp"));
    }

    #[test]
    fn merges_claude_mcp_config_without_losing_project_settings() {
        let servers = vec![McpServer {
            name: "docs".to_string(),
            command: None,
            args: Vec::new(),
            url: Some("https://example.com/mcp".to_string()),
        }];
        let existing = r#"{"otherSetting":true,"mcpServers":{"existing":{"command":"tool"}}}"#;
        let (merged, changed) = merge_claude_mcp_config(Some(existing), &servers).unwrap();
        assert_eq!(changed, vec!["docs".to_string()]);
        let parsed: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["otherSetting"], true);
        assert_eq!(parsed["mcpServers"]["existing"]["command"], "tool");
        assert_eq!(
            parsed["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert!(merge_claude_mcp_config(Some(&merged), &servers)
            .unwrap()
            .1
            .is_empty());
        let conflict = r#"{"mcpServers":{"docs":{"command":"old-tool"}}}"#;
        let (updated, changed) = merge_claude_mcp_config(Some(conflict), &servers).unwrap();
        assert_eq!(changed, vec!["docs".to_string()]);
        let updated: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            updated["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
    }
}
