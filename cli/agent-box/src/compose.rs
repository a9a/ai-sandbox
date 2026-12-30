use crate::config::{Defaults, HostForward, Mount, PortRange, Workspace};
use crate::{agent_home, sanitize_name, Agent};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn write_compose_override(
    agent: Agent,
    sandbox_dir: &Path,
    output_dir: &Path,
    defaults: &Defaults,
    workspace: &Workspace,
    docker_enabled: bool,
    host_forwards: &[HostForward],
) -> Result<PathBuf, String> {
    fs::create_dir_all(output_dir).map_err(|error| error.to_string())?;

    let output_path = output_dir.join(format!(
        "{}-{}.yml",
        agent.command(),
        workspace_runtime_name(workspace)
    ));
    let instruction_path = write_runtime_instructions(
        agent,
        sandbox_dir,
        output_dir,
        defaults,
        workspace,
        docker_enabled,
        host_forwards,
    )?;

    let mut contents = String::from("services:\n");
    write_service_mounts(&mut contents, agent.service(), workspace);
    write_instruction_mount(&mut contents, agent, &instruction_path);
    write_skill_mounts(&mut contents, agent, &skill_directories(sandbox_dir)?);
    contents.push_str("    command: [\"sleep\", \"infinity\"]\n");
    if let Some(port_range) = workspace.docker_ports.filter(|_| docker_enabled) {
        write_port_environment(&mut contents, port_range);
    }
    contents.push_str("    depends_on: !reset {}\n");
    contents.push_str(
        "networks:\n  agent_net: !override\n    external: true\n    name: ai-sandbox_agent_net\n",
    );

    fs::write(&output_path, contents).map_err(|error| error.to_string())?;
    Ok(output_path)
}

pub(crate) fn write_shared_dind_override(
    output_dir: &Path,
    workspaces: &[Workspace],
) -> Result<PathBuf, String> {
    fs::create_dir_all(output_dir).map_err(|error| error.to_string())?;

    let output_path = output_dir.join("shared-dind.yml");
    let contents = render_shared_dind_override(workspaces);
    fs::write(&output_path, contents).map_err(|error| error.to_string())?;
    Ok(output_path)
}

pub(crate) fn write_proxy_override(
    output_dir: &Path,
    built_in_allowlist_path: &Path,
    user_allowlist_path: &Path,
) -> Result<PathBuf, String> {
    fs::create_dir_all(output_dir).map_err(|error| error.to_string())?;

    let built_in_allowlist = fs::read_to_string(built_in_allowlist_path)
        .map_err(|error| format!("cannot read {}: {error}", built_in_allowlist_path.display()))?;
    let user_allowlist = match fs::read_to_string(user_allowlist_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "cannot read {}: {error}",
                user_allowlist_path.display()
            ))
        }
    };
    let combined_allowlist = combine_allowlists(&built_in_allowlist, user_allowlist.as_deref());
    let combined_allowlist_path = output_dir.join("allowed-domains.txt");
    fs::write(&combined_allowlist_path, &combined_allowlist).map_err(|error| error.to_string())?;

    let output_path = output_dir.join("proxy-allowlist.yml");
    let contents = render_proxy_override(&combined_allowlist_path, &combined_allowlist);
    fs::write(&output_path, contents).map_err(|error| error.to_string())?;
    Ok(output_path)
}

fn combine_allowlists(built_in: &str, user: Option<&str>) -> String {
    let mut combined = built_in.trim_end().to_string();
    if let Some(user) = user.map(str::trim).filter(|user| !user.is_empty()) {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(user);
    }
    combined.push('\n');
    combined
}

fn render_proxy_override(combined_allowlist_path: &Path, combined_allowlist: &str) -> String {
    let config_hash = stable_hash(combined_allowlist);
    format!(
        "services:\n  proxy:\n    labels:\n      ai-sandbox.allowlist-config: \"{config_hash:016x}\"\n    volumes:\n      - type: bind\n        source: {}\n        target: /etc/squid/allowed-domains.txt\n        read_only: true\n",
        yaml_path(combined_allowlist_path)
    )
}

fn render_shared_dind_override(workspaces: &[Workspace]) -> String {
    let mut mounts = String::new();
    for workspace in workspaces {
        write_mounts(&mut mounts, workspace);
    }
    let config_hash = stable_hash(&mounts);
    let mut contents = format!(
        "services:\n  docker-daemon:\n    labels:\n      ai-sandbox.mount-config: \"{config_hash:016x}\"\n"
    );
    if !mounts.is_empty() {
        contents.push_str("    volumes:\n");
        contents.push_str(&mounts);
    }
    contents
}

pub(crate) fn write_forwarder_override(
    output_dir: &Path,
    workspaces: &[Workspace],
) -> Result<Option<PathBuf>, String> {
    let forwarded_workspaces = workspaces
        .iter()
        .filter_map(|workspace| workspace.docker_ports.map(|ports| (workspace, ports)))
        .collect::<Vec<_>>();
    if forwarded_workspaces.is_empty() {
        return Ok(None);
    }

    fs::create_dir_all(output_dir).map_err(|error| error.to_string())?;

    let haproxy_config = render_haproxy_config(&forwarded_workspaces);
    let config_hash = stable_hash(&haproxy_config);
    let haproxy_path = output_dir.join(format!("haproxy-{config_hash:016x}.cfg"));
    fs::write(&haproxy_path, haproxy_config).map_err(|error| error.to_string())?;

    let override_path = output_dir.join("host-dind-forwarder.yml");
    let contents = render_forwarder_override(&forwarded_workspaces, &haproxy_path, config_hash);
    fs::write(&override_path, contents).map_err(|error| error.to_string())?;

    Ok(Some(override_path))
}

pub(crate) fn write_host_forwarder_override(
    output_dir: &Path,
    forwards: &[HostForward],
) -> Result<Option<PathBuf>, String> {
    if forwards.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(output_dir).map_err(|error| error.to_string())?;
    let config = render_host_forwarder_config(forwards);
    let hash = stable_hash(&config);
    let config_path = output_dir.join(format!("host-forwarder-{hash:016x}.cfg"));
    fs::write(&config_path, config).map_err(|error| error.to_string())?;
    let output_path = output_dir.join("host-ssh-forwarder.yml");
    let contents = format!(
        "services:\n  host-ssh-forwarder:\n    volumes:\n      - type: bind\n        source: {}\n        target: /usr/local/etc/haproxy/host-ssh-forwarder.cfg\n        read_only: true\n    labels:\n      ai-sandbox.host-forwarder-config: \"{hash:016x}\"\n",
        yaml_path(&config_path)
    );
    fs::write(&output_path, contents).map_err(|error| error.to_string())?;
    Ok(Some(output_path))
}

fn render_host_forwarder_config(forwards: &[HostForward]) -> String {
    let mut contents = String::from("global\n  maxconn 64\n\ndefaults\n  mode tcp\n  timeout connect 10s\n  timeout client 1h\n  timeout server 1h\n");
    for forward in forwards {
        let name = sanitize_name(&forward.name).to_ascii_lowercase();
        contents.push_str(&format!(
            "\nfrontend {name}\n  bind :{}\n  default_backend {name}_backend\n\nbackend {name}_backend\n  server host host.docker.internal:{}\n",
            forward.agent_port,
            forward.host_port(),
        ));
    }
    contents
}

fn render_forwarder_override(
    workspaces: &[(&Workspace, PortRange)],
    haproxy_path: &Path,
    config_hash: u64,
) -> String {
    let mut contents = String::from("services:\n  host-dind-forwarder:\n    ports:\n");
    for (_, port_range) in workspaces {
        contents.push_str(&format!(
            "      - \"127.0.0.1:{port_range}:{port_range}\"\n"
        ));
    }
    contents.push_str(&format!(
        "    volumes:\n      - type: bind\n        source: {}\n        target: /usr/local/etc/haproxy/haproxy.cfg\n        read_only: true\n    labels:\n      ai-sandbox.forwarder-config: \"{config_hash:016x}\"\n",
        yaml_path(haproxy_path)
    ));
    contents
}

pub(crate) fn runtime_project_name(workspace: &Workspace, docker_enabled: bool) -> String {
    let workspace_name = workspace_runtime_name(workspace);
    let mode = if docker_enabled { "docker" } else { "plain" };
    format!("agent-box-{workspace_name}-{mode}")
}

pub(crate) fn container_context(workspace_name: &str, mount_name: &str) -> String {
    format!(
        "/home/devops/project/{}/{}",
        sanitize_name(workspace_name).to_ascii_lowercase(),
        yaml_segment(mount_name)
    )
}

fn write_instruction_mount(contents: &mut String, agent: Agent, path: &Path) {
    contents.push_str(&format!(
        "      - type: bind\n        source: {}\n        target: {}\n        read_only: true\n",
        yaml_path(path),
        agent.instruction_container_path()
    ));
}

fn skill_directories(sandbox_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let skills_dir = sandbox_dir.join("skills");
    let entries = match fs::read_dir(&skills_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", skills_dir.display())),
    };
    let mut directories = entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    directories.retain(|path| path.join("SKILL.md").is_file());
    directories.sort();
    Ok(directories)
}

fn write_skill_mounts(contents: &mut String, agent: Agent, directories: &[PathBuf]) {
    let skills_container_dir = agent.skills_container_dir();
    for directory in directories {
        let Some(name) = directory.file_name() else {
            continue;
        };
        contents.push_str(&format!(
            "      - type: bind\n        source: {}\n        target: {}\n        read_only: true\n",
            yaml_path(directory),
            yaml_quote(&format!(
                "{skills_container_dir}/{}",
                name.to_string_lossy()
            ))
        ));
    }
}

fn workspace_runtime_name(workspace: &Workspace) -> String {
    sanitize_name(workspace.runtime_name.as_deref().unwrap_or(&workspace.name)).to_ascii_lowercase()
}

fn write_port_environment(contents: &mut String, port_range: PortRange) {
    contents.push_str(&format!(
        "    environment:\n      SANDBOX_DOCKER_PORT_RANGE: \"{port_range}\"\n"
    ));
}

fn render_haproxy_config(workspaces: &[(&Workspace, PortRange)]) -> String {
    let mut contents = String::from(
        "global\n    log stdout format raw local0\n\ndefaults\n    log global\n    mode tcp\n    timeout connect 5s\n    timeout client 1h\n    timeout server 1h\n\nresolvers docker\n    nameserver dns 127.0.0.11:53\n    resolve_retries 3\n    timeout resolve 1s\n    timeout retry 1s\n    hold other 10s\n    hold refused 10s\n    hold nx 10s\n    hold timeout 10s\n    hold valid 10s\n    hold obsolete 10s\n",
    );

    for (workspace, port_range) in workspaces {
        let listener_name = sanitize_name(&workspace.name).to_ascii_lowercase();
        for port in port_range.start..=port_range.end {
            contents.push_str(&format!(
                "\nlisten {listener_name}-{port}\n    bind :{port}\n    server dind ai-sandbox-docker-daemon:{port} resolvers docker init-addr libc,none\n"
            ));
        }
    }

    contents
}

fn stable_hash(value: &str) -> u64 {
    value
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

fn write_runtime_instructions(
    agent: Agent,
    sandbox_dir: &Path,
    output_dir: &Path,
    defaults: &Defaults,
    workspace: &Workspace,
    docker_enabled: bool,
    host_forwards: &[HostForward],
) -> Result<PathBuf, String> {
    let instruction_dir = output_dir.join("instructions");
    fs::create_dir_all(&instruction_dir).map_err(|error| error.to_string())?;
    let mode = if docker_enabled { "docker" } else { "plain" };
    let instruction_path = instruction_dir.join(format!(
        "{}-{}-{mode}-{}",
        agent.command(),
        workspace_runtime_name(workspace),
        agent.instruction_filename()
    ));

    let existing_instructions = agent_home(agent, defaults)
        .map(|home| home.join(agent.instruction_filename()))
        .filter(|path| path.is_file())
        .map(|path| fs::read_to_string(&path).map_err(|error| error.to_string()))
        .transpose()?
        .unwrap_or_default();
    let global_templates = read_instruction_templates(&sandbox_dir.join("instructions/global"))?;
    let port_range = workspace.docker_ports.filter(|_| docker_enabled);
    let docker_templates = port_range
        .map(|_| read_instruction_templates(&sandbox_dir.join("instructions/docker")))
        .transpose()?;
    let host_forward_templates = (!host_forwards.is_empty())
        .then(|| read_instruction_templates(&sandbox_dir.join("instructions/host-forwards")))
        .transpose()?;
    let contents = combined_runtime_instructions(
        &existing_instructions,
        &global_templates,
        docker_templates.as_deref().zip(port_range),
        host_forward_templates
            .as_deref()
            .map(|templates| (templates, host_forwards)),
    );
    fs::write(&instruction_path, contents).map_err(|error| error.to_string())?;
    Ok(instruction_path)
}

fn combined_runtime_instructions(
    existing: &str,
    global_templates: &[String],
    docker_templates: Option<(&[String], PortRange)>,
    host_forward_templates: Option<(&[String], &[HostForward])>,
) -> String {
    let mut contents = existing.trim_end().to_string();
    append_instruction_sections(&mut contents, global_templates);
    if let Some((templates, port_range)) = docker_templates {
        let rendered = templates
            .iter()
            .map(|template| {
                template
                    .replace("{{docker_port_range}}", &port_range.to_string())
                    .replace("{{example_port}}", &port_range.start.to_string())
            })
            .collect::<Vec<_>>();
        append_instruction_sections(&mut contents, &rendered);
    }
    if let Some((templates, host_forwards)) = host_forward_templates {
        let rendered = templates
            .iter()
            .map(|template| host_forward_instructions(template, host_forwards))
            .collect::<Vec<_>>();
        append_instruction_sections(&mut contents, &rendered);
    }
    contents.push('\n');
    contents
}

fn read_instruction_templates(directory: &Path) -> Result<Vec<String>, String> {
    let mut paths = fs::read_dir(directory)
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    paths.retain(|path| path.extension().is_some_and(|extension| extension == "md"));
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            fs::read_to_string(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))
        })
        .collect()
}

fn host_forward_instructions(template: &str, forwards: &[HostForward]) -> String {
    let mut mappings = String::new();
    for forward in forwards {
        mappings.push_str(&format!(
            "- `{}` → `host-ssh-forwarder:{}` ({})\n",
            forward.target, forward.agent_port, forward.name
        ));
    }
    template.replace("{{host_forwards}}", mappings.trim_end())
}

fn append_instruction_section(contents: &mut String, section: &str) {
    if !contents.is_empty() {
        contents.push_str("\n\n");
    }
    contents.push_str(section.trim());
}

fn append_instruction_sections(contents: &mut String, sections: &[String]) {
    for section in sections {
        append_instruction_section(contents, section);
    }
}

fn write_service_mounts(contents: &mut String, service: &str, workspace: &Workspace) {
    contents.push_str(&format!("  {service}:\n"));
    contents.push_str("    volumes:\n");
    write_mounts(contents, workspace);
}

fn write_mounts(contents: &mut String, workspace: &Workspace) {
    for mount in &workspace.mounts {
        contents.push_str(&format!(
            "      - type: bind\n        source: {}\n        target: {}\n",
            yaml_path(&mount.host),
            workspace_container_context(workspace, mount)
        ));
    }
}

pub(crate) fn workspace_container_context(workspace: &Workspace, mount: &Mount) -> String {
    mount
        .container_path
        .clone()
        .unwrap_or_else(|| container_context(&workspace_runtime_name(workspace), &mount.name))
}

fn yaml_path(path: &Path) -> String {
    yaml_quote(&path.display().to_string())
}

fn yaml_segment(value: &str) -> String {
    value.replace(':', "-")
}

fn yaml_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(name: &str) -> Workspace {
        Workspace {
            name: name.to_string(),
            mounts: Vec::new(),
            docker_ports: None,
            tools: Default::default(),
            mcp_servers: Default::default(),
            display_name: None,
            runtime_name: None,
        }
    }

    #[test]
    fn bundled_skills_are_mounted_read_only_for_both_agents() {
        let directories = vec![PathBuf::from("/runtime/skills/branch-review")];

        let mut claude = String::new();
        write_skill_mounts(&mut claude, Agent::Claude, &directories);
        assert_eq!(
            claude,
            "      - type: bind\n        source: \"/runtime/skills/branch-review\"\n        target: \"/home/devops/.claude/skills/branch-review\"\n        read_only: true\n"
        );

        let mut codex = String::new();
        write_skill_mounts(&mut codex, Agent::Codex, &directories);
        assert_eq!(
            codex,
            "      - type: bind\n        source: \"/runtime/skills/branch-review\"\n        target: \"/home/devops/.codex/skills/branch-review\"\n        read_only: true\n"
        );
    }

    #[test]
    fn skill_directories_require_skill_manifest() {
        let root = std::env::temp_dir().join(format!(
            "ai-sandbox-skills-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("skills/with-manifest")).unwrap();
        fs::create_dir_all(root.join("skills/without-manifest")).unwrap();
        fs::write(
            root.join("skills/with-manifest/SKILL.md"),
            "---\nname: x\n---\n",
        )
        .unwrap();

        assert_eq!(
            skill_directories(&root).unwrap(),
            vec![root.join("skills/with-manifest")]
        );
        assert!(skill_directories(&root.join("missing")).unwrap().is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_project_is_scoped_by_workspace_and_mode() {
        let workspace = workspace("Kubernetes API");

        assert_eq!(
            runtime_project_name(&workspace, true),
            "agent-box-kubernetes-api-docker"
        );
        assert_eq!(
            runtime_project_name(&workspace, false),
            "agent-box-kubernetes-api-plain"
        );
    }

    #[test]
    fn explicit_runtime_name_disambiguates_dynamic_workspace() {
        let mut workspace = workspace("current");
        workspace.runtime_name = Some("current-deadbeef".to_string());

        assert_eq!(
            runtime_project_name(&workspace, true),
            "agent-box-current-deadbeef-docker"
        );
        assert_eq!(
            workspace_container_context(
                &workspace,
                &Mount {
                    name: "api".to_string(),
                    host: PathBuf::from("/host/api"),
                    container_path: None,
                }
            ),
            "/home/devops/project/current-deadbeef/api"
        );
    }

    #[test]
    fn mount_targets_are_stable_inside_agent_and_dind() {
        let mounts = vec![Mount {
            name: "api".to_string(),
            host: PathBuf::from("/host/workspace/api"),
            container_path: None,
        }];
        let mut agent = String::new();
        let mut workspace = workspace("Platform");
        workspace.mounts = mounts;

        write_service_mounts(&mut agent, "codex-agent", &workspace);
        let mut daemon = String::new();
        write_mounts(&mut daemon, &workspace);

        assert!(agent.contains("target: /home/devops/project/platform/api"));
        assert!(daemon.contains("target: /home/devops/project/platform/api"));
    }

    #[test]
    fn shared_dind_override_contains_all_workspace_mounts() {
        let mut platform = workspace("Platform");
        platform.mounts.push(Mount {
            name: "api".to_string(),
            host: PathBuf::from("/host/platform/api"),
            container_path: None,
        });
        let mut website = workspace("Website");
        website.mounts.push(Mount {
            name: "web".to_string(),
            host: PathBuf::from("/host/website/web"),
            container_path: None,
        });

        let contents = render_shared_dind_override(&[platform, website]);

        assert!(contents.contains("source: \"/host/platform/api\""));
        assert!(contents.contains("target: /home/devops/project/platform/api"));
        assert!(contents.contains("source: \"/host/website/web\""));
        assert!(contents.contains("target: /home/devops/project/website/web"));
        assert!(contents.contains("ai-sandbox.mount-config:"));
    }

    #[test]
    fn shared_dind_override_without_projects_keeps_base_volumes() {
        let contents = render_shared_dind_override(&[]);

        assert!(!contents.contains("    volumes:\n"));
        assert!(contents.contains("ai-sandbox.mount-config:"));
    }

    #[test]
    fn proxy_override_mounts_the_combined_allowlist() {
        let contents = render_proxy_override(
            Path::new("/cache/ai-sandbox/generated/allowed-domains.txt"),
            ".github.com\n.example.com\n",
        );

        assert!(contents.contains("ai-sandbox.allowlist-config:"));
        assert!(contents.contains("source: \"/cache/ai-sandbox/generated/allowed-domains.txt\""));
        assert!(contents.contains("target: /etc/squid/allowed-domains.txt"));
        assert!(contents.contains("read_only: true"));
    }

    #[test]
    fn user_allowlist_extends_the_built_in_domains() {
        let combined = combine_allowlists(".github.com\n", Some("\n.example.com\n"));

        assert_eq!(combined, ".github.com\n.example.com\n");
        assert_eq!(combine_allowlists(".github.com\n", None), ".github.com\n");
    }

    #[test]
    fn selected_context_is_scoped_by_workspace() {
        assert_eq!(
            container_context("Kubernetes API", "backend"),
            "/home/devops/project/kubernetes-api/backend"
        );
    }

    #[test]
    fn forwarder_binds_workspace_range_to_loopback() {
        let mut workspace = workspace("Platform");
        workspace.docker_ports = Some(PortRange {
            start: 18000,
            end: 18099,
        });

        let contents = render_forwarder_override(
            &[(&workspace, workspace.docker_ports.unwrap())],
            Path::new("/tmp/haproxy.cfg"),
            42,
        );

        assert!(contents.contains("host-dind-forwarder:"));
        assert!(contents.contains("127.0.0.1:18000-18099:18000-18099"));
        assert!(contents.contains("source: \"/tmp/haproxy.cfg\""));
        assert!(contents.contains("ai-sandbox.forwarder-config: \"000000000000002a\""));
    }

    #[test]
    fn haproxy_forwards_each_port_to_shared_dind() {
        let mut workspace = workspace("Platform API");
        let port_range = PortRange {
            start: 18000,
            end: 18001,
        };
        workspace.docker_ports = Some(port_range);

        let contents = render_haproxy_config(&[(&workspace, port_range)]);

        assert!(contents.contains("listen platform-api-18000"));
        assert!(contents.contains("server dind ai-sandbox-docker-daemon:18000"));
        assert!(contents.contains("listen platform-api-18001"));
        assert!(contents.contains("server dind ai-sandbox-docker-daemon:18001"));
    }

    #[test]
    fn runtime_instructions_preserve_user_instructions() {
        let instructions = combined_runtime_instructions(
            "# Existing instructions\n\n- Keep this rule.\n",
            &[
                "Use local source code before documentation.".to_string(),
                "Tell the user to run the agent-box launcher with `squid-reload`.".to_string(),
            ],
            Some((
                &["Use `$SANDBOX_DOCKER_PORT_RANGE={{docker_port_range}}`. Example: `docker run -p {{example_port}}:80 nginx`.".to_string()],
                PortRange {
                    start: 18000,
                    end: 18099,
                },
            )),
            None,
        );

        assert!(instructions.starts_with("# Existing instructions"));
        assert!(instructions.contains("Use local source code before documentation."));
        assert!(instructions.contains("agent-box launcher with `squid-reload`"));
        assert!(instructions.contains("$SANDBOX_DOCKER_PORT_RANGE"));
        assert!(instructions.contains("docker run -p 18000:80 nginx"));
    }

    #[test]
    fn runtime_instructions_always_include_proxy_guidance() {
        let instructions = combined_runtime_instructions(
            "",
            &[
                "Use local source code before documentation.".to_string(),
                "Run the agent-box launcher with `squid-reload`.".to_string(),
            ],
            None,
            None,
        );

        assert_eq!(
            instructions,
            "Use local source code before documentation.\n\nRun the agent-box launcher with `squid-reload`.\n"
        );
    }
}
