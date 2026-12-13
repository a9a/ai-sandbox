_agent_box_complete() {
    local current="${COMP_WORDS[COMP_CWORD]}"
    local word
    for word in "${COMP_WORDS[@]:1:COMP_CWORD-1}"; do
        case "$word" in
            squid-reload|host-forwards-reload|mise-install|completion) COMPREPLY=(); return ;;
        esac
    done
    if [[ "$current" == b* ]]; then
        COMPREPLY=( $(compgen -W 'build' -- "$current") )
    else
        COMPREPLY=( $(compgen -W '--build --no-docker --help squid-reload host-forwards-reload mise-install completion' -- "$current") )
    fi
}
complete -F _agent_box_complete claude-box codex-box
