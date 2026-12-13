for command in claude-box codex-box
    complete -c $command -f
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload mise-install completion' -a build -d 'Rebuild images and open the agent'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -a squid-reload -d 'Reload the proxy allowlist'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -a host-forwards-reload -d 'Reload host TCP forwards'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload mise-install completion' -a mise-install -d 'Install workspace tools from box.toml'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -a completion -d 'Print shell completion'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -l build -d 'Rebuild images and open the agent'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -l no-docker -d 'Disable Docker support'
    complete -c $command -n 'not __fish_seen_subcommand_from squid-reload host-forwards-reload completion' -l help -d 'Show help'
    complete -c $command -n '__fish_seen_subcommand_from completion' -a 'bash fish' -d 'Shell'
end
