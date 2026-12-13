mod compose;
mod config;
mod relay;
mod runtime;

use compose::{
    runtime_project_name, workspace_container_context, write_compose_override,
    write_forwarder_override, write_host_forwarder_override, write_proxy_override,
    write_shared_dind_override,
};
use config::{
    load_config, user_allowlist_path, Defaults, McpServer, Mount, Workspace,
    CURRENT_DIRECTORY_DOCKER_PORTS,
};
use dialoguer::{theme::ColorfulTheme, FuzzySelect};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum Agent {
    Claude,
    Codex,
}

struct SessionContext {
    workdir: String,
    inner_project_name: String,
    host_project: PathBuf,
}

impl Agent {
    fn command(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }

    fn command_args(self) -> &'static [&'static str] {
        match self {
            Agent::Claude => &[],
            Agent::Codex => &["--dangerously-bypass-approvals-and-sandbox"],
        }
    }

    fn service(self) -> &'static str {
        match self {
            Agent::Claude => "claude-agent",
            Agent::Codex => "codex-agent",
        }
    }

    fn home_env(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE_HOME_PATH",
            Agent::Codex => "CODEX_HOME_PATH",
        }
    }

    fn container_name_env(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE_CONTAINER_NAME",
            Agent::Codex => "CODEX_CONTAINER_NAME",
        }
    }

    fn entrypoint(self) -> &'static str {
        match self {
            Agent::Claude => "/usr/local/bin/claude-entrypoint.sh",
            Agent::Codex => "/usr/local/bin/codex-entrypoint.sh",
        }
    }

    fn instruction_filename(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE.md",
            Agent::Codex => "AGENTS.md",
        }
    }

    fn instruction_container_path(self) -> &'static str {
        match self {
            Agent::Claude => "/home/devops/.claude/CLAUDE.md",
            Agent::Codex => "/home/devops/.codex/AGENTS.md",
        }
    }

    fn default_home(self) -> Option<PathBuf> {
        let home = env::var_os("HOME").map(PathBuf::from)?;
        Some(match self {
            Agent::Claude => home.join(".ai-sandbox").join("claude"),
            Agent::Codex => home.join(".ai-sandbox").join("codex"),
        })
    }

    fn compose_files(self, docker_enabled: bool) -> Vec<&'static str> {
        let mut files = vec!["docker-compose.yml"];
        if docker_enabled {
            files.push("docker-compose.docker.yml");
        }
        files
    }
}

pub fn run(agent: Agent) -> i32 {
    match run_inner(agent) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

fn run_inner(agent: Agent) -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("__host-forward-daemon") {
        let config = load_config()?;
        return relay::serve(&config.host_forwards);
    }
    if args.first().map(String::as_str) == Some("host-forwards-reload") {
        if args.len() != 1 {
            return Err(format!(
                "usage: {} host-forwards-reload",
                agent_box_name(agent)
            ));
        }
        return reload_host_forwards();
    }
    if args.first().map(String::as_str) == Some("completion") {
        let script = match args.as_slice() {
            [_, shell] if shell == "bash" => include_str!("../completion.bash"),
            [_, shell] if shell == "fish" => include_str!("../completion.fish"),
            _ => {
                return Err(format!(
                    "usage: {} completion <bash|fish>",
                    agent_box_name(agent)
                ))
            }
        };
        print!("{script}");
        return Ok(());
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print_help(agent);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("squid-reload") {
        if args.len() != 1 {
            return Err(format!("usage: {} squid-reload", agent_box_name(agent)));
        }
        return reload_proxy();
    }
    let mise_install = args.first().map(String::as_str) == Some("mise-install");
    if mise_install && args.len() != 1 {
        return Err(format!("usage: {} mise-install", agent_box_name(agent)));
    }

    let cli_no_docker = args.iter().any(|arg| arg == "--no-docker");
    let rebuild = args.iter().any(|arg| arg == "--build" || arg == "build");
    let launch_dir = env::current_dir()
        .map_err(|error| format!("cannot determine current directory: {error}"))?
        .canonicalize()
        .map_err(|error| format!("cannot resolve current directory: {error}"))?;
    let runtime_paths = runtime::prepare()?;
    let mut config = load_config()?;
    ensure_host_relay(&runtime_paths.generated, &config.host_forwards)?;
    let configured_workspaces = config.workspaces.clone();
    let mut dynamic_mounts = load_dynamic_dind_mounts(&runtime_paths.generated)?;
    let dynamic_workspaces = dynamic_dind_workspaces(&dynamic_mounts);
    let current_target = configured_container_target(&configured_workspaces, &launch_dir)
        .or_else(|| configured_container_target(&dynamic_workspaces, &launch_dir));
    let docker_enabled = config.defaults.docker && !cli_no_docker;
    config.workspaces.push(current_directory_workspace(
        &launch_dir,
        current_target.clone(),
        docker_enabled,
    ));
    ensure_agent_home(agent, &config.defaults)?;
    let workspace = choose_workspace(&config.workspaces)?.clone();
    let workspace_tools: Vec<String> = workspace
        .tools
        .iter()
        .map(|(tool, version)| format!("{tool}@{version}"))
        .collect();
    if mise_install && workspace_tools.is_empty() {
        return Err(format!(
            "workspace '{}' has no [workspaces.tools] entries in box.toml",
            workspace.name,
        ));
    }
    let current_selected = workspace.runtime_name.is_some();
    if docker_enabled && current_selected && current_target.is_none() {
        if choose_current_directory_docker_mount()? {
            dynamic_mounts.insert(launch_dir.clone());
            save_dynamic_dind_mounts(&runtime_paths.generated, &dynamic_mounts)?;
            println!(
                "Shared Docker will restart to mount {}",
                launch_dir.display()
            );
        } else {
            println!("Shared Docker enabled without project bind mounts");
        }
    }

    let project_name = runtime_project_name(&workspace, docker_enabled);
    let session = if mise_install {
        None
    } else {
        let mount = choose_mount(&workspace)?;
        Some(SessionContext {
            workdir: workspace_container_context(&workspace, mount),
            inner_project_name: inner_compose_project_name(&workspace, mount),
            host_project: mount.host.clone(),
        })
    };
    if let Some(session) = session.as_ref() {
        apply_workspace_mcp_config(agent, &session.host_project, &workspace.mcp_servers)?;
    }
    if let Some(port_range) = workspace.docker_ports.filter(|_| docker_enabled) {
        println!(
            "Docker ports published to host for '{}': {}",
            workspace.name, port_range
        );
    }
    let override_path = write_compose_override(
        agent,
        &runtime_paths.assets,
        &runtime_paths.generated,
        &config.defaults,
        &workspace,
        docker_enabled,
        &config.host_forwards,
    )?;
    let forwarder_override =
        write_forwarder_override(&runtime_paths.generated, &config.workspaces)?;
    let host_forwarder_override =
        write_host_forwarder_override(&runtime_paths.generated, &config.host_forwards)?;
    let proxy_override = write_proxy_override(
        &runtime_paths.generated,
        &runtime_paths.assets.join("proxy/allowed-domains.txt"),
        &user_allowlist_path()?,
    )?;
    let dind_override = if docker_enabled {
        let mut dind_workspaces = configured_workspaces;
        let dynamic_workspaces = dynamic_dind_workspaces(&dynamic_mounts)
            .into_iter()
            .filter(|workspace| {
                configured_container_target(&dind_workspaces, &workspace.mounts[0].host).is_none()
            })
            .collect::<Vec<_>>();
        dind_workspaces.extend(dynamic_workspaces);
        Some(write_shared_dind_override(
            &runtime_paths.generated,
            &dind_workspaces,
        )?)
    } else {
        None
    };

    start_shared_services(
        &runtime_paths.assets,
        &proxy_override,
        forwarder_override.as_deref(),
        host_forwarder_override.as_deref(),
        dind_override.as_deref(),
        rebuild,
    )?;
    start_stack(
        agent,
        &runtime_paths.assets,
        &override_path,
        &config.defaults,
        &project_name,
        docker_enabled,
        rebuild,
    )?;
    if !workspace_tools.is_empty() {
        exec_mise_install(
            agent,
            &runtime_paths.assets,
            &override_path,
            &config.defaults,
            &project_name,
            docker_enabled,
            &workspace_tools,
        )?;
    }
    if mise_install {
        Ok(())
    } else {
        exec_agent(
            agent,
            &runtime_paths.assets,
            &override_path,
            &config.defaults,
            &project_name,
            session.as_ref().expect("interactive session has a mount"),
            docker_enabled,
        )
    }
}

fn print_help(agent: Agent) {
    println!("Usage: {} [--no-docker] [--build]", agent_box_name(agent));
    println!("       {} squid-reload", agent_box_name(agent));
    println!("       {} mise-install", agent_box_name(agent));
    println!("       {} host-forwards-reload", agent_box_name(agent));
    println!("       {} completion <bash|fish>", agent_box_name(agent));
    println!();
    println!("Reads workspace definitions from ~/.config/ai-sandbox/box.toml by default.");
    println!("The current directory is always available as the last workspace option.");
    println!("Runtime Compose and build assets are embedded in the executable.");
    println!("Docker-enabled sessions share one rootless Docker daemon.");
    println!("Unregistered current directories can use Docker with or without bind mounts.");
    println!("By default, starts existing images with docker compose up -d.");
    println!("Pass --build or build to rebuild images before opening the agent.");
    println!("Run squid-reload to apply the user proxy allowlist without opening an agent.");
    println!("Run mise-install to install [workspaces.tools] from box.toml.");
    println!("Set AI_SANDBOX_DIR only to use runtime assets from a development checkout.");
}

fn relay_pid_path(output_dir: &Path) -> PathBuf {
    output_dir.join("host-forward-relay.pid")
}

fn ensure_host_relay(output_dir: &Path, forwards: &[config::HostForward]) -> Result<(), String> {
    let pid_path = relay_pid_path(output_dir);
    if forwards.is_empty() {
        stop_host_relay(&pid_path)?;
        return Ok(());
    }
    if let Ok(value) = fs::read_to_string(&pid_path) {
        if let Ok(pid) = value.trim().parse::<u32>() {
            if pid_is_running(pid) {
                return Ok(());
            }
        }
    }
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let child = Command::new(executable)
        .arg("__host-forward-daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start host forward relay: {error}"))?;
    fs::write(&pid_path, format!("{}\n", child.id())).map_err(|error| error.to_string())?;
    thread::sleep(Duration::from_millis(100));
    if !pid_is_running(child.id()) {
        return Err(
            "host forward relay exited during startup; check whether its local ports are already in use"
                .to_string(),
        );
    }
    Ok(())
}

fn stop_host_relay(pid_path: &Path) -> Result<(), String> {
    let Ok(value) = fs::read_to_string(pid_path) else {
        return Ok(());
    };
    let Ok(pid) = value.trim().parse::<u32>() else {
        return Ok(());
    };
    if pid_is_running(pid) {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("cannot stop host forward relay process {pid}"));
        }
        for _ in 0..20 {
            if !pid_is_running(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if pid_is_running(pid) {
            return Err(format!("host forward relay process {pid} did not stop"));
        }
    }
    let _ = fs::remove_file(pid_path);
    Ok(())
}

fn pid_is_running(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn reload_host_forwards() -> Result<(), String> {
    let runtime_paths = runtime::prepare()?;
    let config = load_config()?;
    let pid_path = relay_pid_path(&runtime_paths.generated);
    stop_host_relay(&pid_path)?;
    ensure_host_relay(&runtime_paths.generated, &config.host_forwards)?;
    let proxy_override = write_proxy_override(
        &runtime_paths.generated,
        &runtime_paths.assets.join("proxy/allowed-domains.txt"),
        &user_allowlist_path()?,
    )?;
    let override_path =
        write_host_forwarder_override(&runtime_paths.generated, &config.host_forwards)?;
    run_command(host_forwarder_reload_command(
        &runtime_paths.assets,
        &proxy_override,
        override_path.as_deref(),
    ))
}

fn reload_proxy() -> Result<(), String> {
    let runtime_paths = runtime::prepare()?;
    let proxy_override = write_proxy_override(
        &runtime_paths.generated,
        &runtime_paths.assets.join("proxy/allowed-domains.txt"),
        &user_allowlist_path()?,
    )?;
    run_command(proxy_reload_command(&runtime_paths.assets, &proxy_override))
}

fn agent_box_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude-box",
        Agent::Codex => "codex-box",
    }
}

fn current_directory_workspace(
    path: &Path,
    container_path: Option<String>,
    docker_enabled: bool,
) -> Workspace {
    let mount_name = path
        .file_name()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_string());
    Workspace {
        name: "current".to_string(),
        mounts: vec![Mount {
            name: mount_name,
            host: path.to_path_buf(),
            container_path,
        }],
        docker_ports: docker_enabled.then_some(CURRENT_DIRECTORY_DOCKER_PORTS),
        tools: Default::default(),
        mcp_servers: Default::default(),
        display_name: Some("Current directory".to_string()),
        runtime_name: Some(format!("current-{:016x}", stable_path_hash(path))),
    }
}

fn stable_path_hash(path: &Path) -> u64 {
    path.to_string_lossy()
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
}

fn configured_container_target(workspaces: &[Workspace], path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    for workspace in workspaces {
        for mount in &workspace.mounts {
            let Ok(host) = mount.host.canonicalize() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(&host) else {
                continue;
            };
            let target =
                PathBuf::from(workspace_container_context(workspace, mount)).join(relative);
            return Some(target.to_string_lossy().into_owned());
        }
    }
    None
}

fn dynamic_dind_mounts_path(output_dir: &Path) -> PathBuf {
    output_dir.join("shared-dind-mounts.txt")
}

fn dynamic_dind_workspaces(mounts: &BTreeSet<PathBuf>) -> Vec<Workspace> {
    mounts
        .iter()
        .map(|path| current_directory_workspace(path, None, false))
        .collect()
}

fn load_dynamic_dind_mounts(output_dir: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let path = dynamic_dind_mounts_path(output_dir);
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    Ok(contents
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| PathBuf::from(line).canonicalize().ok())
        .collect())
}

fn save_dynamic_dind_mounts(output_dir: &Path, mounts: &BTreeSet<PathBuf>) -> Result<(), String> {
    if mounts
        .iter()
        .any(|path| path.to_string_lossy().contains('\n'))
    {
        return Err("Docker mount paths cannot contain newlines".to_string());
    }
    let mut contents = mounts
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    if !contents.is_empty() {
        contents.push('\n');
    }
    let path = dynamic_dind_mounts_path(output_dir);
    fs::write(&path, contents).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn choose_current_directory_docker_mount() -> Result<bool, String> {
    let options = vec![
        "Use shared Docker without project bind mounts".to_string(),
        "Mount current directory and restart shared Docker".to_string(),
    ];
    Ok(choose_from_menu("Docker access for current directory", &options)? == 1)
}

fn inner_compose_project_name(workspace: &Workspace, mount: &Mount) -> String {
    let runtime = sanitize_name(workspace.runtime_name.as_deref().unwrap_or(&workspace.name))
        .to_ascii_lowercase();
    let mount_name = sanitize_name(&mount.name).to_ascii_lowercase();
    format!(
        "sandbox-{runtime}-{mount_name}-{:08x}",
        stable_path_hash(&mount.host) as u32
    )
}

fn agent_home(agent: Agent, defaults: &Defaults) -> Option<PathBuf> {
    if let Some(path) = env::var_os(agent.home_env()) {
        return Some(PathBuf::from(path));
    }
    configured_agent_home(agent, defaults).or_else(|| agent.default_home())
}

fn ensure_agent_home(agent: Agent, defaults: &Defaults) -> Result<(), String> {
    let path = agent_home(agent, defaults)
        .ok_or_else(|| format!("cannot determine {}; HOME is not set", agent.home_env()))?;
    let existed = path.exists();
    fs::create_dir_all(&path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;

    #[cfg(unix)]
    {
        let uses_isolated_default = configured_agent_home(agent, defaults).is_none();
        if uses_isolated_default {
            if let Some(root) = path.parent() {
                fs::set_permissions(root, fs::Permissions::from_mode(0o700))
                    .map_err(|error| format!("cannot secure {}: {error}", root.display()))?;
            }
        }
        if uses_isolated_default || !existed {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("cannot secure {}: {error}", path.display()))?;
        }
    }

    Ok(())
}

fn configured_agent_home(agent: Agent, defaults: &Defaults) -> Option<PathBuf> {
    if let Some(path) = env::var_os(agent.home_env()) {
        return Some(PathBuf::from(path));
    }
    match agent {
        Agent::Claude => defaults.claude_home.clone(),
        Agent::Codex => defaults.codex_home.clone(),
    }
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn start_shared_services(
    sandbox_dir: &Path,
    proxy_override: &Path,
    forwarder_override: Option<&Path>,
    host_forwarder_override: Option<&Path>,
    dind_override: Option<&Path>,
    rebuild: bool,
) -> Result<(), String> {
    if forwarder_override.is_none() {
        run_command(remove_shared_forwarder_command(sandbox_dir))?;
    }
    if host_forwarder_override.is_none() {
        run_command(remove_host_forwarder_command(sandbox_dir))?;
    }
    if dind_override.is_some() {
        ensure_shared_dind_volume("ai-sandbox-dind-data")?;
        ensure_shared_dind_volume("ai-sandbox-dind-sock")?;
    }
    run_command(shared_services_command(
        sandbox_dir,
        proxy_override,
        forwarder_override,
        host_forwarder_override,
        dind_override,
        rebuild,
    ))
}

fn ensure_shared_dind_volume(name: &str) -> Result<(), String> {
    let status = Command::new("docker")
        .arg("volume")
        .arg("create")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cannot create Docker volume '{name}': {status}"))
    }
}

fn shared_services_command(
    sandbox_dir: &Path,
    proxy_override: &Path,
    forwarder_override: Option<&Path>,
    host_forwarder_override: Option<&Path>,
    dind_override: Option<&Path>,
    rebuild: bool,
) -> Command {
    let mut command = Command::new("docker");
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command
        .current_dir(sandbox_dir)
        .arg("compose")
        .arg("--project-name")
        .arg("ai-sandbox")
        .arg("-f")
        .arg("docker-compose.yml")
        .arg("-f")
        .arg(proxy_override);
    if let Some(override_path) = dind_override {
        command
            .arg("-f")
            .arg("docker-compose.docker.yml")
            .arg("-f")
            .arg(override_path)
            .arg("--profile")
            .arg("docker");
    }
    if let Some(override_path) = forwarder_override {
        command
            .arg("-f")
            .arg(override_path)
            .arg("--profile")
            .arg("ports");
    }
    if let Some(override_path) = host_forwarder_override {
        command.arg("-f").arg(override_path);
    }
    command.arg("up").arg("-d").arg("--wait");
    if rebuild {
        command.arg("--build");
    }
    command.arg("proxy");
    if dind_override.is_some() {
        command.arg("docker-daemon");
    }
    if forwarder_override.is_some() {
        command.arg("host-dind-forwarder");
    }
    if host_forwarder_override.is_some() {
        command.arg("host-ssh-forwarder");
    }
    command
}

fn remove_host_forwarder_command(sandbox_dir: &Path) -> Command {
    let mut command = Command::new("docker");
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command
        .current_dir(sandbox_dir)
        .arg("compose")
        .arg("--project-name")
        .arg("ai-sandbox")
        .arg("-f")
        .arg("docker-compose.yml")
        .arg("rm")
        .arg("-sf")
        .arg("host-ssh-forwarder");
    command
}

fn host_forwarder_reload_command(
    sandbox_dir: &Path,
    proxy_override: &Path,
    host_forwarder_override: Option<&Path>,
) -> Command {
    let mut command = Command::new("docker");
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command
        .current_dir(sandbox_dir)
        .arg("compose")
        .arg("--project-name")
        .arg("ai-sandbox")
        .arg("-f")
        .arg("docker-compose.yml")
        .arg("-f")
        .arg(proxy_override);
    if let Some(override_path) = host_forwarder_override {
        command
            .arg("-f")
            .arg(override_path)
            .arg("up")
            .arg("-d")
            .arg("--wait")
            .arg("--force-recreate")
            .arg("host-ssh-forwarder");
    } else {
        command.arg("rm").arg("-sf").arg("host-ssh-forwarder");
    }
    command
}

fn proxy_reload_command(sandbox_dir: &Path, proxy_override: &Path) -> Command {
    let mut command = Command::new("docker");
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command
        .current_dir(sandbox_dir)
        .arg("compose")
        .arg("--project-name")
        .arg("ai-sandbox")
        .arg("-f")
        .arg("docker-compose.yml")
        .arg("-f")
        .arg(proxy_override)
        .arg("up")
        .arg("-d")
        .arg("--wait")
        .arg("--force-recreate")
        .arg("--no-deps")
        .arg("proxy");
    command
}

fn remove_shared_forwarder_command(sandbox_dir: &Path) -> Command {
    let mut command = Command::new("docker");
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command
        .current_dir(sandbox_dir)
        .arg("compose")
        .arg("--project-name")
        .arg("ai-sandbox")
        .arg("-f")
        .arg("docker-compose.yml")
        .arg("--profile")
        .arg("ports")
        .arg("rm")
        .arg("-sf")
        .arg("host-dind-forwarder");
    command
}

fn choose_workspace(workspaces: &[Workspace]) -> Result<&Workspace, String> {
    if workspaces.len() == 1 {
        return Ok(&workspaces[0]);
    }

    let options = workspaces
        .iter()
        .map(|workspace| {
            if let Some(display_name) = workspace.display_name.as_deref() {
                return format!(
                    "{:<18} {}",
                    display_name,
                    workspace.mounts[0].host.display()
                );
            }
            let mounts = workspace
                .mounts
                .iter()
                .map(|mount| mount.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{:<18} {}", workspace.name, mounts)
        })
        .collect::<Vec<_>>();
    let selected = choose_from_menu("Workspace", &options)?;
    Ok(&workspaces[selected])
}

fn choose_mount(workspace: &Workspace) -> Result<&Mount, String> {
    if workspace.mounts.len() == 1 {
        return Ok(&workspace.mounts[0]);
    }

    let options = format_mount_options(&workspace.mounts);
    let workspace_name = workspace.display_name.as_deref().unwrap_or(&workspace.name);
    let selected = choose_from_menu(&format!("{workspace_name} context"), &options)?;
    Ok(&workspace.mounts[selected])
}

fn apply_workspace_mcp_config(
    agent: Agent,
    project: &Path,
    servers: &[McpServer],
) -> Result<(), String> {
    if servers.is_empty() {
        return Ok(());
    }
    let (path, contents) = match agent {
        Agent::Codex => (project.join(".codex/config.toml"), render_codex_mcp_config(servers)),
        Agent::Claude => (project.join(".mcp.json"), render_claude_mcp_config(servers)),
    };
    match fs::read_to_string(&path) {
        Ok(existing) if existing == contents => {
            println!("Workspace MCP config already matches {}", path.display());
            return Ok(());
        }
        Ok(_) => {
            let choices = [
                "Use the existing project config (skip workspace MCPs)",
                "Replace it with workspace MCP config (make a backup)",
                "Cancel launch",
            ];
            let selected = FuzzySelect::with_theme(&ColorfulTheme::default())
                .with_prompt(format!("{} exists and differs", path.display()))
                .items(&choices)
                .default(0)
                .interact_opt()
                .map_err(|error| format!("cannot choose MCP config action: {error}"))?;
            match selected {
                Some(0) => {
                    println!("Keeping existing MCP config; workspace MCPs were not applied");
                    return Ok(());
                }
                Some(1) => {
                    backup_file(&path)?;
                }
                _ => return Err("launch cancelled while resolving project MCP config".to_string()),
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    fs::write(&path, contents)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    println!("Wrote workspace MCP config to {}", path.display());
    Ok(())
}

fn backup_file(path: &Path) -> Result<PathBuf, String> {
    let content = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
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

fn render_codex_mcp_config(servers: &[McpServer]) -> String {
    let mut output = String::new();
    for server in servers {
        output.push_str(&format!("[mcp_servers.{}]\n", toml_string(&server.name)));
        if let Some(command) = &server.command {
            output.push_str(&format!("command = {}\n", toml_string(command)));
            output.push_str(&format!("args = [{}]\n", server.args.iter().map(|arg| toml_string(arg)).collect::<Vec<_>>().join(", ")));
        } else if let Some(url) = &server.url {
            output.push_str(&format!("url = {}\n", toml_string(url)));
        }
        output.push('\n');
    }
    output
}

fn render_claude_mcp_config(servers: &[McpServer]) -> String {
    let entries = servers.iter().map(|server| {
        let fields = if let Some(command) = &server.command {
            format!("\"command\": {}, \"args\": [{}]", json_string(command), server.args.iter().map(|arg| json_string(arg)).collect::<Vec<_>>().join(", "))
        } else {
            format!("\"type\": \"http\", \"url\": {}", json_string(server.url.as_deref().unwrap_or_default()))
        };
        format!("    {}: {{{}}}", json_string(&server.name), fields)
    }).collect::<Vec<_>>().join(",\n");
    format!("{{\n  \"mcpServers\": {{\n{entries}\n  }}\n}}\n")
}

fn toml_string(value: &str) -> String {
    quote_config_string(value)
}

fn json_string(value: &str) -> String {
    quote_config_string(value)
}

fn quote_config_string(value: &str) -> String {
    let mut quoted = String::from("\"");
    for character in value.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '\u{08}' => quoted.push_str("\\b"),
            '\u{0c}' => quoted.push_str("\\f"),
            character if character.is_control() && (character as u32) <= 0xffff => {
                quoted.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

fn format_mount_options(mounts: &[Mount]) -> Vec<String> {
    let width = mounts
        .iter()
        .map(|mount| mount.name.len())
        .max()
        .unwrap_or(0)
        .max(8);

    mounts
        .iter()
        .map(|mount| {
            format!(
                "{:<width$} {}",
                mount.name,
                mount.host.display(),
                width = width
            )
        })
        .collect()
}

fn choose_from_menu(title: &str, options: &[String]) -> Result<usize, String> {
    if options.is_empty() {
        return Err("menu has no options".to_string());
    }

    FuzzySelect::with_theme(&ColorfulTheme::default())
        .with_prompt(title)
        .items(options)
        .default(0)
        .interact_opt()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "selection cancelled".to_string())
}

fn start_stack(
    agent: Agent,
    sandbox_dir: &Path,
    override_path: &Path,
    defaults: &Defaults,
    project_name: &str,
    docker_enabled: bool,
    rebuild: bool,
) -> Result<(), String> {
    let mut command = Command::new("docker");
    command.current_dir(sandbox_dir);
    command
        .arg("compose")
        .arg("--project-name")
        .arg(project_name);
    for file in agent.compose_files(docker_enabled) {
        command.arg("-f").arg(file);
    }
    command.arg("-f").arg(override_path).arg("up").arg("-d");
    if rebuild {
        command.arg("--build");
    }
    command.arg(agent.service());
    set_agent_home_env(agent, defaults, &mut command);
    set_runtime_env(agent, project_name, &mut command);
    run_command(command)
}

fn exec_agent(
    agent: Agent,
    sandbox_dir: &Path,
    override_path: &Path,
    defaults: &Defaults,
    project_name: &str,
    session: &SessionContext,
    docker_enabled: bool,
) -> Result<(), String> {
    let mut command = Command::new("docker");
    command.current_dir(sandbox_dir);
    command
        .arg("compose")
        .arg("--project-name")
        .arg(project_name);
    for file in agent.compose_files(docker_enabled) {
        command.arg("-f").arg(file);
    }
    command.arg("-f").arg(override_path);
    command
        .arg("exec")
        .arg("-e")
        .arg("HOME=/home/devops")
        .arg("-w")
        .arg(&session.workdir);
    if docker_enabled {
        command.arg("-e").arg(format!(
            "COMPOSE_PROJECT_NAME={}",
            session.inner_project_name
        ));
    }
    command
        .arg(agent.service())
        .arg(agent.entrypoint())
        .arg(agent.command())
        .args(agent.command_args());
    set_agent_home_env(agent, defaults, &mut command);
    set_runtime_env(agent, project_name, &mut command);
    run_command(command)
}

fn exec_mise_install(
    agent: Agent,
    sandbox_dir: &Path,
    override_path: &Path,
    defaults: &Defaults,
    project_name: &str,
    docker_enabled: bool,
    tools: &[String],
) -> Result<(), String> {
    let mut command = Command::new("docker");
    command.current_dir(sandbox_dir);
    command
        .arg("compose")
        .arg("--project-name")
        .arg(project_name);
    for file in agent.compose_files(docker_enabled) {
        command.arg("-f").arg(file);
    }
    command
        .arg("-f")
        .arg(override_path)
        .arg("exec")
        .arg("--user")
        .arg("devops")
        .arg("-e")
        .arg("HOME=/home/devops")
        .arg("-w")
        .arg("/home/devops");
    command
        .arg(agent.service())
        .arg("mise")
        .arg("use")
        .arg("--global")
        .args(tools);
    set_agent_home_env(agent, defaults, &mut command);
    set_runtime_env(agent, project_name, &mut command);
    run_command(command)
}

fn set_agent_home_env(agent: Agent, defaults: &Defaults, command: &mut Command) {
    if let Some(path) = agent_home(agent, defaults) {
        command.env(agent.home_env(), path);
    }
}

fn set_runtime_env(agent: Agent, project_name: &str, command: &mut Command) {
    command.env("COMPOSE_IGNORE_ORPHANS", "true");
    command.env("COMPOSE_PROFILES", agent.command());
    command.env(
        agent.container_name_env(),
        format!("{project_name}-{}", agent.service()),
    );
}

fn run_command(mut command: Command) -> Result<(), String> {
    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| error.to_string())?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("command exited with {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_workspace_mcp_config_for_both_agents() {
        let servers = vec![McpServer {
            name: "docs".to_string(),
            command: None,
            args: Vec::new(),
            url: Some("https://example.com/mcp".to_string()),
        }];
        assert!(render_codex_mcp_config(&servers).contains("url = \"https://example.com/mcp\""));
        assert!(render_claude_mcp_config(&servers).contains("\"type\": \"http\""));
        assert!(render_claude_mcp_config(&servers).contains("\"mcpServers\""));
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_directory(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            env::temp_dir().join(format!("agent-box-{name}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn compose_files_are_consolidated() {
        assert_eq!(
            Agent::Claude.compose_files(false),
            vec!["docker-compose.yml"]
        );
        assert_eq!(
            Agent::Codex.compose_files(true),
            vec!["docker-compose.yml", "docker-compose.docker.yml"]
        );
    }

    #[test]
    fn codex_uses_the_outer_container_sandbox() {
        assert!(Agent::Claude.command_args().is_empty());
        assert_eq!(
            Agent::Codex.command_args(),
            &["--dangerously-bypass-approvals-and-sandbox"]
        );
    }

    #[test]
    fn rebuild_flag_is_forwarded_to_shared_services() {
        let proxy_override = Path::new("/tmp/proxy.yml");
        let rebuild_args = shared_services_command(
            Path::new("/sandbox"),
            proxy_override,
            None,
            None,
            None,
            true,
        )
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
        let reuse_args = shared_services_command(
            Path::new("/sandbox"),
            proxy_override,
            None,
            None,
            None,
            false,
        )
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

        assert!(rebuild_args.iter().any(|argument| argument == "--build"));
        assert!(!reuse_args.iter().any(|argument| argument == "--build"));
        assert!(rebuild_args
            .windows(2)
            .any(|args| args == ["-f", "/tmp/proxy.yml"]));
    }

    #[test]
    fn squid_reload_recreates_only_the_proxy() {
        let args = proxy_reload_command(Path::new("/sandbox"), Path::new("/tmp/proxy.yml"))
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert!(args.windows(2).any(|args| args == ["-f", "/tmp/proxy.yml"]));
        assert!(args.iter().any(|argument| argument == "--force-recreate"));
        assert!(args.iter().any(|argument| argument == "--no-deps"));
        assert_eq!(args.last().map(String::as_str), Some("proxy"));
    }

    #[test]
    fn shared_forwarder_uses_generated_override_and_ports_profile() {
        let args = shared_services_command(
            Path::new("/sandbox"),
            Path::new("/tmp/proxy.yml"),
            Some(Path::new("/tmp/forwarder.yml")),
            None,
            None,
            false,
        )
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

        assert!(args
            .windows(2)
            .any(|args| args == ["-f", "/tmp/forwarder.yml"]));
        assert!(args.windows(2).any(|args| args == ["--profile", "ports"]));
        assert!(args
            .iter()
            .any(|argument| argument == "host-dind-forwarder"));
    }

    #[test]
    fn shared_dind_uses_generated_mounts_and_docker_profile() {
        let args = shared_services_command(
            Path::new("/sandbox"),
            Path::new("/tmp/proxy.yml"),
            None,
            None,
            Some(Path::new("/tmp/shared-dind.yml")),
            false,
        )
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

        assert!(args
            .windows(2)
            .any(|args| args == ["-f", "docker-compose.docker.yml"]));
        assert!(args
            .windows(2)
            .any(|args| args == ["-f", "/tmp/shared-dind.yml"]));
        assert!(args.windows(2).any(|args| args == ["--profile", "docker"]));
        assert!(args.iter().any(|argument| argument == "docker-daemon"));
    }

    #[test]
    fn current_directories_get_distinct_stable_runtimes() {
        let first = current_directory_workspace(Path::new("/work/team/api"), None, true);
        let repeated = current_directory_workspace(Path::new("/work/team/api"), None, true);
        let second = current_directory_workspace(Path::new("/other/team/api"), None, true);

        assert_eq!(first.runtime_name, repeated.runtime_name);
        assert_ne!(first.runtime_name, second.runtime_name);
        assert_eq!(first.mounts[0].name, "api");
        assert_eq!(first.mounts[0].host, Path::new("/work/team/api"));
        assert_eq!(first.display_name.as_deref(), Some("Current directory"));
        assert_eq!(first.docker_ports, Some(CURRENT_DIRECTORY_DOCKER_PORTS));
    }

    #[test]
    fn current_directory_does_not_publish_ports_without_docker() {
        let workspace = current_directory_workspace(Path::new("/work/team/api"), None, false);

        assert_eq!(workspace.docker_ports, None);
    }

    #[test]
    fn current_directory_reuses_configured_parent_mount() {
        let root = temporary_directory("configured-mount");
        let project = root.join("team/api");
        fs::create_dir_all(&project).unwrap();
        let workspace = Workspace {
            name: "platform".to_string(),
            mounts: vec![Mount {
                name: "source".to_string(),
                host: root.clone(),
                container_path: None,
            }],
            docker_ports: None,
            tools: Default::default(),
            mcp_servers: Default::default(),
            display_name: None,
            runtime_name: None,
        };

        let target = configured_container_target(&[workspace], &project).unwrap();

        assert_eq!(target, "/home/devops/project/platform/source/team/api");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dynamic_dind_mounts_are_persisted() {
        let output_dir = temporary_directory("dynamic-mounts");
        let project = output_dir.join("project");
        fs::create_dir_all(&project).unwrap();
        let mut mounts = BTreeSet::new();
        mounts.insert(project.canonicalize().unwrap());

        save_dynamic_dind_mounts(&output_dir, &mounts).unwrap();
        let loaded = load_dynamic_dind_mounts(&output_dir).unwrap();

        assert_eq!(loaded, mounts);
        fs::remove_dir_all(output_dir).unwrap();
    }

    #[test]
    fn current_directory_reuses_dynamic_parent_mount() {
        let root = temporary_directory("dynamic-parent");
        let project = root.join("team/api");
        fs::create_dir_all(&project).unwrap();
        let mut mounts = BTreeSet::new();
        mounts.insert(root.canonicalize().unwrap());
        let workspaces = dynamic_dind_workspaces(&mounts);

        let target = configured_container_target(&workspaces, &project).unwrap();
        let expected = PathBuf::from(workspace_container_context(
            &workspaces[0],
            &workspaces[0].mounts[0],
        ))
        .join("team/api")
        .to_string_lossy()
        .into_owned();

        assert_eq!(target, expected);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inner_compose_projects_are_scoped_by_mount_path() {
        let first = current_directory_workspace(Path::new("/work/team/api"), None, true);
        let second = current_directory_workspace(Path::new("/other/team/api"), None, true);

        assert_ne!(
            inner_compose_project_name(&first, &first.mounts[0]),
            inner_compose_project_name(&second, &second.mounts[0])
        );
    }
}
