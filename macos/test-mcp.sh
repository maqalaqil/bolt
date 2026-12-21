#!/usr/bin/env bash
# Exercise the installed MCP protocol in an isolated store on Apple Silicon.
set -euo pipefail
app=${1:?"Pass an absolute path to a complete Bolt.app"}
[[ $app == /* && -x $app/Contents/MacOS/bolt-mcp ]]
cli="$app/Contents/Resources/bin/bolt"
work=$(mktemp -d /private/tmp/bolt-mcp.XXXXXXXX)
export HOME="$work" BOLT_ENGINE_DIR="$work/Library/Application Support/Bolt/Linux"
unset DOCKER_CONTEXT DOCKER_HOST
cleanup() {
    "$cli" engine stop || return 1
    rm -rf -- "$work"
}
trap cleanup EXIT
umask 077
mkdir -p "$BOLT_ENGINE_DIR"
"$cli" engine set --cpus 2 --memory 1 --disk 4
"$cli" engine start
test -S "$BOLT_ENGINE_DIR/control.sock"
python3 "$(dirname "$0")/../mcp/smoke.py" "$app/Contents/MacOS/bolt-mcp" --lifecycle
