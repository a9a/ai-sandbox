#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/agent-entrypoint-lib.sh
source "$SCRIPT_DIR/agent-entrypoint-lib.sh"

KEY_FILE="${ANTHROPIC_API_KEY_FILE:-/run/secrets/anthropic_api_key}"
GITHUB_TOKEN_FILE="${GITHUB_TOKEN_FILE:-/run/secrets/github_token}"

load_secret_from_file ANTHROPIC_API_KEY "$KEY_FILE"
load_secret_from_file GITHUB_TOKEN "$GITHUB_TOKEN_FILE"

# Keep Claude session file inside persisted .claude dir and expose legacy path.
if [[ "$(id -u)" -eq 0 ]]; then
  # Create files as devops instead of chowning the host-mounted tree: a
  # recursive chown rewrites host ownership and fails on read-only files
  # (e.g. git packs) on Docker Desktop's fakeowner mounts.
  gosu devops mkdir -p /home/devops/.claude
  gosu devops touch /home/devops/.claude/.claude.json
  ln -sfn /home/devops/.claude/.claude.json /home/devops/.claude.json
  chown -h devops:devops /home/devops/.claude.json
  # Docker creates parent dirs of nested mounts (e.g. skills/) as root; hand
  # just those dirs to devops, non-recursively and best-effort.
  while IFS= read -r mount_point; do
    parent="$(dirname "$mount_point")"
    while [[ "$parent" == /home/devops/.claude/* ]]; do
      chown devops:devops "$parent" 2>/dev/null || true
      parent="$(dirname "$parent")"
    done
  done < <(awk '$5 ~ "^/home/devops/\\.claude/" { print $5 }' /proc/self/mountinfo)
fi

if [[ "$#" -eq 0 ]]; then
  set -- claude
elif [[ "${1:0:1}" == "-" ]]; then
  set -- claude "$@"
fi

exec_as_devops_or_current "$@"
