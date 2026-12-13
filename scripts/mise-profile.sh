# shellcheck shell=sh
# Loaded by /etc/profile for login shells, which reset the image's PATH.
case ":${PATH}:" in
  *:/home/devops/.local/share/mise/shims:*) ;;
  *) export PATH="/home/devops/.local/share/mise/shims:${PATH}" ;;
esac
