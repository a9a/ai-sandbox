use crate::sanitize_name;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(crate) struct Workspace {
    pub(crate) name: String,
    pub(crate) mounts: Vec<Mount>,
    pub(crate) docker_ports: Option<PortRange>,
    pub(crate) tools: BTreeMap<String, String>,
    pub(crate) mcp_servers: Vec<McpServer>,
    pub(crate) display_name: Option<String>,
    pub(crate) runtime_name: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct McpServer {
    pub(crate) name: String,
    pub(crate) command: Option<String>,
    pub(crate) args: Vec<String>,
    pub(crate) url: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PortRange {
    pub(crate) start: u16,
    pub(crate) end: u16,
}

pub(crate) const CURRENT_DIRECTORY_DOCKER_PORTS: PortRange = PortRange {
    start: 19000,
    end: 19099,
};

impl PortRange {
    fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

impl fmt::Display for PortRange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}-{}", self.start, self.end)
    }
}

#[derive(Clone)]
pub(crate) struct Mount {
    pub(crate) name: String,
    pub(crate) host: PathBuf,
    pub(crate) container_path: Option<String>,
}

pub(crate) struct Defaults {
    pub(crate) claude_home: Option<PathBuf>,
    pub(crate) codex_home: Option<PathBuf>,
    pub(crate) docker: bool,
}

pub(crate) struct Config {
    pub(crate) defaults: Defaults,
    pub(crate) workspaces: Vec<Workspace>,
    pub(crate) host_forwards: Vec<HostForward>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostForward {
    pub(crate) name: String,
    pub(crate) agent_port: u16,
    pub(crate) target: SocketAddr,
}

impl HostForward {
    pub(crate) fn host_port(&self) -> u16 {
        29000 + (self.agent_port - 19000)
    }
}

pub(crate) fn load_config() -> Result<Config, String> {
    let config_path = config_directory()?.join("box.toml");
    let contents = fs::read_to_string(&config_path)
        .map_err(|error| format!("cannot read {}: {error}", config_path.display()))?;
    parse_config(&config_path, &contents)
}

pub(crate) fn user_allowlist_path() -> Result<PathBuf, String> {
    Ok(config_directory()?.join("allowed-domains.txt"))
}

fn config_directory() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".config").join("ai-sandbox"))
        .ok_or_else(|| "cannot locate ~/.config/ai-sandbox; HOME is not set".to_string())
}

fn parse_config(config_path: &Path, contents: &str) -> Result<Config, String> {
    enum Section {
        None,
        Defaults,
        Workspace,
        Mount,
        HostForward,
        WorkspaceTools,
        WorkspaceMcpServer(usize),
    }

    let mut defaults = Defaults {
        claude_home: None,
        codex_home: None,
        docker: true,
    };
    let mut workspaces = Vec::new();
    let mut host_forwards = Vec::new();
    let mut current_workspace: Option<Workspace> = None;
    let mut current_mount: Option<Mount> = None;
    let mut section = Section::None;

    for (line_number, line) in contents.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        match trimmed {
            "[defaults]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                finish_workspace(&mut workspaces, &mut current_workspace);
                section = Section::Defaults;
                continue;
            }
            "[[workspaces]]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                finish_workspace(&mut workspaces, &mut current_workspace);
                current_workspace = Some(Workspace {
                    name: String::new(),
                    mounts: Vec::new(),
                    docker_ports: None,
                    tools: BTreeMap::new(),
                    mcp_servers: Vec::new(),
                    display_name: None,
                    runtime_name: None,
                });
                section = Section::Workspace;
                continue;
            }
            "[[workspaces.mounts]]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                if current_workspace.is_none() {
                    return Err(format!(
                        "{}:{}: mount defined before workspace",
                        config_path.display(),
                        line_number + 1
                    ));
                }
                current_mount = Some(Mount {
                    name: String::new(),
                    host: PathBuf::new(),
                    container_path: None,
                });
                section = Section::Mount;
                continue;
            }
            "[workspaces.tools]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                if current_workspace.is_none() {
                    return Err(format!(
                        "{}:{}: tools defined before workspace",
                        config_path.display(),
                        line_number + 1
                    ));
                }
                section = Section::WorkspaceTools;
                continue;
            }
            "[[workspaces.mcp_servers]]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                let workspace = current_workspace.as_mut().ok_or_else(|| {
                    format!(
                        "{}:{}: MCP server defined before workspace",
                        config_path.display(),
                        line_number + 1
                    )
                })?;
                workspace.mcp_servers.push(McpServer::default());
                section = Section::WorkspaceMcpServer(workspace.mcp_servers.len() - 1);
                continue;
            }
            "[[host_forwards]]" => {
                finish_mount(&mut current_workspace, &mut current_mount)?;
                finish_workspace(&mut workspaces, &mut current_workspace);
                host_forwards.push(HostForward {
                    name: String::new(),
                    agent_port: 0,
                    target: "127.0.0.1:0".parse().unwrap(),
                });
                section = Section::HostForward;
                continue;
            }
            _ => {}
        }

        let Some((key, value)) = trimmed.split_once('=') else {
            return Err(format!(
                "{}:{}: expected key = value",
                config_path.display(),
                line_number + 1
            ));
        };

        let key = key.trim();
        let value = parse_value(value.trim());

        match section {
            Section::Defaults => match key {
                "claude_home" => defaults.claude_home = Some(PathBuf::from(expand_home(&value))),
                "codex_home" => defaults.codex_home = Some(PathBuf::from(expand_home(&value))),
                "docker" => defaults.docker = parse_bool(config_path, line_number + 1, &value)?,
                _ => return Err(unknown_key(config_path, line_number + 1, key)),
            },
            Section::Workspace => {
                let workspace = current_workspace.as_mut().ok_or_else(|| {
                    format!(
                        "{}:{}: workspace key outside workspace section",
                        config_path.display(),
                        line_number + 1
                    )
                })?;
                match key {
                    "name" => workspace.name = value,
                    "docker_ports" => {
                        workspace.docker_ports =
                            Some(parse_port_range(config_path, line_number + 1, &value)?)
                    }
                    _ => return Err(unknown_key(config_path, line_number + 1, key)),
                }
            }
            Section::WorkspaceTools => {
                let workspace = current_workspace.as_mut().ok_or_else(|| {
                    format!(
                        "{}:{}: tools key outside workspace section",
                        config_path.display(),
                        line_number + 1
                    )
                })?;
                if key.is_empty() || value.is_empty() {
                    return Err(format!(
                        "{}:{}: tool name and version must not be empty",
                        config_path.display(),
                        line_number + 1
                    ));
                }
                workspace.tools.insert(key.to_string(), value);
            }
            Section::WorkspaceMcpServer(index) => {
                let server = &mut current_workspace
                    .as_mut()
                    .expect("MCP server section requires workspace")
                    .mcp_servers[index];
                match key {
                    "name" => server.name = value,
                    "command" => server.command = Some(value),
                    "url" => server.url = Some(value),
                    "args" => {
                        server.args = parse_string_array(config_path, line_number + 1, &value)?
                    }
                    _ => return Err(unknown_key(config_path, line_number + 1, key)),
                }
            }
            Section::Mount => {
                let mount = current_mount.as_mut().ok_or_else(|| {
                    format!(
                        "{}:{}: mount key outside mount section",
                        config_path.display(),
                        line_number + 1
                    )
                })?;
                match key {
                    "name" => mount.name = value,
                    "host" => mount.host = PathBuf::from(expand_home(&value)),
                    _ => return Err(unknown_key(config_path, line_number + 1, key)),
                }
            }
            Section::HostForward => {
                let forward = host_forwards
                    .last_mut()
                    .expect("host forward section exists");
                match key {
                    "name" => forward.name = value,
                    "agent_port" => {
                        forward.agent_port = parse_port(config_path, line_number + 1, &value)?
                    }
                    "target" => {
                        forward.target = value.parse().map_err(|_| {
                            format!(
                                "{}:{}: target must be an IP:port such as 10.0.1.96:22",
                                config_path.display(),
                                line_number + 1
                            )
                        })?
                    }
                    _ => return Err(unknown_key(config_path, line_number + 1, key)),
                }
            }
            Section::None => {
                return Err(format!(
                    "{}:{}: key outside a section",
                    config_path.display(),
                    line_number + 1
                ));
            }
        }
    }

    finish_mount(&mut current_workspace, &mut current_mount)?;
    finish_workspace(&mut workspaces, &mut current_workspace);
    validate_config(config_path, &workspaces)?;
    validate_host_forwards(config_path, &host_forwards)?;

    Ok(Config {
        defaults,
        workspaces,
        host_forwards,
    })
}

fn parse_port(config_path: &Path, line_number: usize, value: &str) -> Result<u16, String> {
    value
        .parse()
        .ok()
        .filter(|port: &u16| *port > 0)
        .ok_or_else(|| {
            format!(
                "{}:{}: invalid port '{}'",
                config_path.display(),
                line_number,
                value
            )
        })
}

fn validate_host_forwards(config_path: &Path, forwards: &[HostForward]) -> Result<(), String> {
    let mut ports = HashMap::new();
    for forward in forwards {
        if forward.name.is_empty()
            || !(19000..=19099).contains(&forward.agent_port)
            || forward.target.port() == 0
        {
            return Err(format!(
                "{}: host forward requires name, agent_port in 19000-19099, and target IP:port",
                config_path.display()
            ));
        }
        if let Some(existing) = ports.insert(forward.agent_port, &forward.name) {
            return Err(format!(
                "{}: host forwards '{}' and '{}' use agent_port {}",
                config_path.display(),
                existing,
                forward.name,
                forward.agent_port
            ));
        }
    }
    Ok(())
}

fn validate_config(config_path: &Path, workspaces: &[Workspace]) -> Result<(), String> {
    let mut runtime_names = HashMap::new();
    let mut workspace_port_ranges = Vec::new();
    for workspace in workspaces {
        if workspace.name.is_empty() {
            return Err(format!(
                "{}: workspace name is required",
                config_path.display()
            ));
        }
        let runtime_name = sanitize_name(&workspace.name).to_ascii_lowercase();
        if let Some(existing_name) = runtime_names.insert(runtime_name.clone(), &workspace.name) {
            return Err(format!(
                "{}: workspace names '{}' and '{}' normalize to the same runtime name '{}'",
                config_path.display(),
                existing_name,
                workspace.name,
                runtime_name
            ));
        }
        if workspace.mounts.is_empty() {
            return Err(format!(
                "{}: workspace '{}' has no mounts",
                config_path.display(),
                workspace.name
            ));
        }
        for mount in &workspace.mounts {
            if mount.name.is_empty() || !mount.host.is_absolute() {
                return Err(format!(
                    "{}: mount in workspace '{}' requires name and absolute host path",
                    config_path.display(),
                    workspace.name
                ));
            }
        }
        let mut mcp_names = std::collections::BTreeSet::new();
        for server in &workspace.mcp_servers {
            if server.name.trim().is_empty()
                || !mcp_names.insert(server.name.as_str())
                || (server.command.is_some() == server.url.is_some())
                || server
                    .command
                    .as_deref()
                    .is_some_and(|command| command.trim().is_empty())
                || server
                    .url
                    .as_deref()
                    .is_some_and(|url| !url.starts_with("http://") && !url.starts_with("https://"))
                || (server.url.is_some() && !server.args.is_empty())
            {
                return Err(format!(
                    "{}: workspace '{}' has an invalid MCP server (require a unique name and exactly one of command or url; url servers cannot have args)",
                    config_path.display(), workspace.name
                ));
            }
        }
        if let Some(port_range) = workspace.docker_ports {
            if port_range.overlaps(CURRENT_DIRECTORY_DOCKER_PORTS) {
                return Err(format!(
                    "{}: docker port range for workspace '{}' ({}) overlaps the reserved Current directory range ({})",
                    config_path.display(),
                    workspace.name,
                    port_range,
                    CURRENT_DIRECTORY_DOCKER_PORTS
                ));
            }
            if let Some((existing_name, existing_range)) = workspace_port_ranges
                .iter()
                .find(|(_, existing_range)| port_range.overlaps(*existing_range))
            {
                return Err(format!(
                    "{}: docker port ranges for workspaces '{}' ({}) and '{}' ({}) overlap",
                    config_path.display(),
                    existing_name,
                    existing_range,
                    workspace.name,
                    port_range
                ));
            }
            workspace_port_ranges.push((&workspace.name, port_range));
        }
    }

    Ok(())
}

fn finish_workspace(workspaces: &mut Vec<Workspace>, current_workspace: &mut Option<Workspace>) {
    if let Some(workspace) = current_workspace.take() {
        workspaces.push(workspace);
    }
}

fn finish_mount(
    current_workspace: &mut Option<Workspace>,
    current_mount: &mut Option<Mount>,
) -> Result<(), String> {
    if let Some(mount) = current_mount.take() {
        let workspace = current_workspace
            .as_mut()
            .ok_or_else(|| "mount defined before workspace".to_string())?;
        workspace.mounts.push(mount);
    }
    Ok(())
}

fn parse_value(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_string()
}

fn parse_string_array(
    config_path: &Path,
    line_number: usize,
    value: &str,
) -> Result<Vec<String>, String> {
    let value = value.trim();
    if !value.starts_with('[') || !value.ends_with(']') {
        return Err(format!(
            "{}:{}: expected an array of quoted strings",
            config_path.display(),
            line_number
        ));
    }
    let inner = &value[1..value.len() - 1];
    let mut result = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if ch == ',' && !quoted {
            push_string_array_item(config_path, line_number, &inner[start..index], &mut result)?;
            start = index + ch.len_utf8();
        }
    }
    if quoted || escaped {
        return Err(format!(
            "{}:{}: unterminated string in MCP args",
            config_path.display(),
            line_number
        ));
    }
    push_string_array_item(config_path, line_number, &inner[start..], &mut result)?;
    Ok(result)
}

fn push_string_array_item(
    config_path: &Path,
    line_number: usize,
    value: &str,
    output: &mut Vec<String>,
) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    if !value.starts_with('"') || !value.ends_with('"') {
        return Err(format!(
            "{}:{}: MCP args must be quoted strings",
            config_path.display(),
            line_number
        ));
    }
    output.push(
        value[1..value.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\"),
    );
    Ok(())
}

fn parse_bool(config_path: &Path, line_number: usize, value: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "{}:{}: expected true or false",
            config_path.display(),
            line_number
        )),
    }
}

fn parse_port_range(
    config_path: &Path,
    line_number: usize,
    value: &str,
) -> Result<PortRange, String> {
    let Some((start, end)) = value.split_once('-') else {
        return Err(format!(
            "{}:{}: expected docker port range in START-END format",
            config_path.display(),
            line_number
        ));
    };
    let parse_port = |port: &str| {
        port.parse::<u16>().map_err(|_| {
            format!(
                "{}:{}: invalid Docker port '{}'",
                config_path.display(),
                line_number,
                port
            )
        })
    };
    let start = parse_port(start)?;
    let end = parse_port(end)?;
    if start < 1024 || start > end {
        return Err(format!(
            "{}:{}: Docker port range must be ordered and use ports 1024-65535",
            config_path.display(),
            line_number
        ));
    }
    Ok(PortRange { start, end })
}

fn unknown_key(config_path: &Path, line_number: usize, key: &str) -> String {
    format!(
        "{}:{}: unknown key '{}'",
        config_path.display(),
        line_number,
        key
    )
}

fn expand_home(path: &str) -> String {
    if path == "~" {
        return env::var("HOME").unwrap_or_else(|_| path.to_string());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_colliding_runtime_names() {
        let contents = r#"
[[workspaces]]
name = "API"

[[workspaces.mounts]]
name = "service-a"
host = "/workspace/service-a"

[[workspaces]]
name = "api"

[[workspaces.mounts]]
name = "service-b"
host = "/workspace/service-b"
"#;

        let error = match parse_config(Path::new("box.toml"), contents) {
            Ok(_) => panic!("colliding workspace names should be rejected"),
            Err(error) => error,
        };

        assert!(error.contains("'API' and 'api' normalize to the same runtime name 'api'"));
    }

    #[test]
    fn parses_workspace_docker_port_range() {
        let contents = r#"
[[workspaces]]
name = "api"
docker_ports = "18000-18099"

[[workspaces.mounts]]
name = "api"
host = "/workspace/api"
"#;

        let config = parse_config(Path::new("box.toml"), contents).unwrap();

        assert_eq!(
            config.workspaces[0].docker_ports,
            Some(PortRange {
                start: 18000,
                end: 18099
            })
        );
    }

    #[test]
    fn parses_workspace_tools() {
        let contents = r#"
[[workspaces]]
name = "tools"

[workspaces.tools]
rust = "1.85.0"
node = "22.14.0"

[[workspaces.mounts]]
name = "source"
host = "/workspace/source"
"#;

        let config = parse_config(Path::new("box.toml"), contents).unwrap();

        assert_eq!(
            config.workspaces[0].tools.get("rust"),
            Some(&"1.85.0".to_string())
        );
        assert_eq!(
            config.workspaces[0].tools.get("node"),
            Some(&"22.14.0".to_string())
        );
    }

    #[test]
    fn parses_workspace_mcp_servers() {
        let contents = r#"
[[workspaces]]
name = "tools"

[[workspaces.mcp_servers]]
name = "local-helper"
command = "npx"
args = ["-y", "@example/mcp-server"]

[[workspaces.mcp_servers]]
name = "docs"
url = "https://example.com/mcp"

[[workspaces.mounts]]
name = "source"
host = "/workspace/source"
"#;

        let config = parse_config(Path::new("box.toml"), contents).unwrap();
        let servers = &config.workspaces[0].mcp_servers;
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].name, "local-helper");
        assert_eq!(servers[0].command.as_deref(), Some("npx"));
        assert_eq!(
            servers[0].args,
            vec!["-y".to_string(), "@example/mcp-server".to_string()]
        );
        assert_eq!(servers[1].url.as_deref(), Some("https://example.com/mcp"));
    }

    #[test]
    fn rejects_overlapping_workspace_docker_port_ranges() {
        let contents = r#"
[[workspaces]]
name = "api"
docker_ports = "18000-18099"

[[workspaces.mounts]]
name = "api"
host = "/workspace/api"

[[workspaces]]
name = "web"
docker_ports = "18099-18199"

[[workspaces.mounts]]
name = "web"
host = "/workspace/web"
"#;

        let error = match parse_config(Path::new("box.toml"), contents) {
            Ok(_) => panic!("overlapping Docker port ranges should be rejected"),
            Err(error) => error,
        };

        assert!(error.contains("docker port ranges for workspaces 'api'"));
        assert!(error.contains("and 'web' (18099-18199) overlap"));
    }

    #[test]
    fn rejects_privileged_docker_port_range() {
        let contents = r#"
[[workspaces]]
name = "api"
docker_ports = "80-100"

[[workspaces.mounts]]
name = "api"
host = "/workspace/api"
"#;

        let error = match parse_config(Path::new("box.toml"), contents) {
            Ok(_) => panic!("privileged Docker ports should be rejected"),
            Err(error) => error,
        };

        assert!(error.contains("ports 1024-65535"));
    }

    #[test]
    fn rejects_docker_port_range_reserved_for_current_directory() {
        let contents = r#"
[[workspaces]]
name = "api"
docker_ports = "18999-19000"

[[workspaces.mounts]]
name = "api"
host = "/workspace/api"
"#;

        let error = match parse_config(Path::new("box.toml"), contents) {
            Ok(_) => panic!("reserved Current directory ports should be rejected"),
            Err(error) => error,
        };

        assert!(error.contains("workspace 'api' (18999-19000)"));
        assert!(error.contains("reserved Current directory range (19000-19099)"));
    }

    #[test]
    fn allows_defaults_without_configured_workspaces() {
        let config = parse_config(Path::new("box.toml"), "[defaults]\ndocker = true\n").unwrap();

        assert!(config.workspaces.is_empty());
        assert!(config.defaults.docker);
    }
}
