#!/usr/bin/env bash
# Check release preflight without a certificate or a real download.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
zip="$work/not a download.zip"
printf 'fixture\n' > "$zip"
ln -s "$zip" "$work/link.zip"
sha=$(shasum -a 256 < "$zip")
sha=${sha%% *}
reject() {
    local expected=$1
    shift
    if bash "$here/verify-release.sh" "$@" >"$work/output" 2>&1; then
        echo 'Unexpected acceptance of a release fixture.' >&2
        exit 1
    fi
    grep -Fq "$expected" "$work/output" || { cat "$work/output" >&2; exit 1; }
}
reject 'Usage:' --require-quarantine "$zip"
reject 'Usage:' "$zip" abc
reject 'Expected a regular ZIP file' --require-quarantine "$work/link.zip" "$sha"
reject 'Missing download quarantine' --require-quarantine "$zip" "$sha"
echo 'Mac release preflight rejected invalid inputs and an unquarantined file.'
