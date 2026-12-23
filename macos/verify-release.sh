#!/usr/bin/env bash
# Inspect the exact downloaded archive without launching, signing or installing it.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
umask 077
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
require_quarantine=false
if [[ ${1:-} == --require-quarantine ]]; then
    require_quarantine=true
    shift
fi
if [[ $# != 2 || ! $2 =~ ^[0-9a-f]{64}$ ]]; then
    echo 'Usage: bash macos/verify-release.sh [--require-quarantine] DOWNLOAD.zip TRUSTED_SHA256' >&2
    exit 2
fi
[[ $(uname -sm) == 'Darwin arm64' ]] || fail 'Use an Apple Silicon Mac.'
[[ -f $1 && ! -L $1 ]] || fail 'Expected a regular ZIP file.'
archive=$1
[[ $archive == /* ]] || archive=$PWD/$archive
quarantine() {
    local value
    value=$(xattr -p com.apple.quarantine "$1" 2>/dev/null) && [[ -n $value ]]
}
if [[ $require_quarantine == true ]]; then
    quarantine "$archive" || fail 'Missing download quarantine. Download the ZIP in a browser on a clean Mac.'
fi
[[ $(spctl --status) == 'assessments enabled' ]] || fail 'Gatekeeper must be enabled.'
work=$(mktemp -d /private/tmp/bolt-verify.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT

# Hash the private copy that ditto will actually read.
cp "$archive" "$work/download.zip"
if [[ $require_quarantine == true ]]; then
    quarantine "$work/download.zip" || fail 'Private copy lost the download quarantine.'
fi
digest=$(shasum -a 256 < "$work/download.zip")
[[ ${digest%% *} == "$2" ]] || fail 'ZIP SHA-256 mismatch. Nothing extracted.'
printf 'macOS %s arm64, archive SHA-256 %s\n' "$(sw_vers -productVersion)" "$2"
ditto --qtn -x -k "$work/download.zip" "$work/unpacked"
app=$work/unpacked/Bolt.app
bin=$app/Contents/MacOS
shopt -s dotglob nullglob
entries=("$work"/unpacked/*)
[[ ${#entries[@]} == 1 && -d $app ]] || fail 'Expected only Bolt.app in the ZIP.'
links=$(find "$work/unpacked" -type l -print)
[[ -z $links ]] || fail 'Unexpected symlink in the application.'
helpers=(BoltGuest bolt-import bolt-mcp bolt-mesh)
executables=("$bin"/*)
(( ${#executables[@]} == ${#helpers[@]} + 1 )) || fail 'Unexpected executable layout.'
[[ $(plutil -extract CFBundleExecutable raw -o - "$app/Contents/Info.plist") == Bolt ]] || fail 'Wrong main executable.'

# Require the Developer ID intermediate and application leaf on every signature.
requirement='anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "V38G9675YR"'
verify() {
    local path=$1 identifier=$2 details
    codesign --verify --strict --all-architectures "-R=$requirement and identifier \"$identifier\"" "$path"
    details=$(codesign -dvv "$path" 2>&1)
    grep -q '^CodeDirectory .*flags=.*runtime' <<<"$details" || fail "$identifier lacks hardened runtime."
    grep -q '^Timestamp=' <<<"$details" || fail "$identifier lacks a signing timestamp."
    printf 'PASS Developer ID %s\n' "$identifier"
}
codesign --verify --deep --strict --all-architectures "$app"
lipo -verify_arch arm64 "$bin/Bolt"
verify "$app" com.maqalaqil.bolt
for helper in "${helpers[@]}"; do
    [[ -f $bin/$helper && -x $bin/$helper ]] || fail "Missing executable $helper."
    lipo -verify_arch arm64 "$bin/$helper"
    verify "$bin/$helper" "$helper"
done
xcrun stapler validate "$app"
spctl --assess --type execute --ignore-cache --no-cache --verbose=2 "$app" 2>&1 | tee "$work/assessment"
grep -qx 'source=Notarized Developer ID' "$work/assessment" || fail 'Unexpected Gatekeeper approval source.'
version=$(plutil -extract BoltEngineVersion raw -o - "$app/Contents/Info.plist")
printf 'PASS Bolt %s, stapled ticket and Gatekeeper assessment\n' "$version"
if [[ $require_quarantine == true ]]; then
    echo 'PASS Quarantine present on the original ZIP and verified copy.'
else
    echo 'PENDING Run --require-quarantine on a fresh browser download on a clean Mac.'
fi
