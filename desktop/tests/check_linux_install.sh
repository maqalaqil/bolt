#!/usr/bin/env bash
# Destructive package lifecycle test for a disposable GitHub-hosted image only.
set -euo pipefail
if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ||
      ${RUNNER_OS:-} != Linux || $EUID -eq 0 || ! -d /opt/hostedtoolcache ]]; then
    echo "Refusing to change packages outside a disposable hosted Linux runner." >&2
    exit 1
fi
cd "$(dirname "$0")/../.."
base=/usr/lib/bolt-desktop
desktop=/usr/share/applications/io.github.maqalaqil.Bolt.desktop
policy=/etc/apparmor.d/bolt-desktop-engine
restriction=/proc/sys/kernel/apparmor_restrict_unprivileged_userns
sysctl_value() { if [[ -r $restriction ]]; then cat "$restriction"; else echo absent; fi; }
before=$(sysctl_value)
name="Bolt-linux-$(uname -m).deb"
deb="$PWD/target/desktop/$name"
(cd target/desktop && sha256sum --check "$name.sha256")
[[ $(dpkg-deb -f "$deb" Package) == bolt-desktop ]]
[[ $(dpkg-deb -f "$deb" Architecture) == "$(dpkg --print-architecture)" ]]
if dpkg-query -W bolt-desktop >/dev/null 2>&1; then
    echo "A pre-existing Bolt package would invalidate a fresh installation." >&2
    exit 1
fi
for path in "$base" /usr/bin/bolt-mcp /usr/bin/bolt-desktop "$desktop" "$policy"; do
    if [[ -e $path || -L $path ]]; then echo "Already present: $path" >&2; exit 1; fi
done
work=$(mktemp -d)
cleanup() {
    if dpkg-query -W bolt-desktop >/dev/null 2>&1; then sudo dpkg --purge bolt-desktop; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
sudo apt-get install -y --no-install-recommends "$deb" desktop-file-utils xvfb xauth xdotool
desktop-file-validate "$desktop"
test -r /usr/share/icons/hicolor/scalable/apps/io.github.maqalaqil.Bolt.svg
[[ $(realpath /usr/bin/bolt-desktop) == "$base/Bolt" ]]
[[ $(stat -c '%u:%g:%a' "$base/engine/bolt") == 0:0:755 ]]
[[ $(stat -c '%u:%g:%a' "$base/engine/bolt-mesh") == 0:0:755 ]]
test -s "$base/mesh/GO-LICENSE"
test -s "$base/mesh/internal/builtin/LICENSE"
[[ -z $(find "$base" ! -type l \( ! -user root -o -perm /6022 \) -print -quit) ]]
(cd "$base/engine" && sha256sum --check SHA256SUMS)
[[ $(sysctl_value) == "$before" ]]
if [[ $before == 1 ]]; then
    [[ $(readlink "$policy") == "$base/bolt-desktop-engine" ]]
    [[ $(stat -c '%u:%g:%a' "$base/bolt-desktop-engine") == 0:0:644 ]]
    sudo grep -q '^bolt-desktop-engine ' /sys/kernel/security/apparmor/profiles
fi
# Leave the runner's settings, images, CLI and any credentials out of the test.
mkdir -m 700 "$work/home" "$work/runtime"
under_xvfb() {
    env -i HOME="$work/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="$work/runtime" QT_QPA_PLATFORM=xcb https_proxy=http://127.0.0.1:1 \
        timeout 90s xvfb-run -a "$@"
}
under_xvfb /usr/bin/python3 desktop/tests/live_linux_install.py
under_xvfb /usr/bin/python3 mcp/smoke.py /usr/bin/bolt-mcp --lifecycle
# A package upgrade must not reset the user's store or duplicate AppArmor rules.
identity=$(sha256sum "$work/home/mesh-test/trust-v1/device.json")
images=$(HOME="$work/home" env -u BOLT_HOME "$base/engine/bolt" images)
sudo dpkg --install "$deb"
under_xvfb /usr/bin/bolt-desktop --check-install "$work/status"
{ "$base/engine/bolt" --version; echo 'alpine:demo OK'; } | cmp - "$work/status"
[[ ! -e $work/home/shadow-called ]]
[[ $(HOME="$work/home" env -u BOLT_HOME "$base/engine/bolt" images) == "$images" ]]
sudo dpkg --purge bolt-desktop
[[ ! -e $base && ! -e $desktop && ! -e $policy && ! -L $policy && ! -L /usr/bin/bolt-desktop ]]
[[ $(sysctl_value) == "$before" ]]
if [[ $before == 1 ]]; then
    if sudo grep -q '^bolt-desktop-engine ' /sys/kernel/security/apparmor/profiles; then
        echo "AppArmor permission remained after purge." >&2
        exit 1
    fi
fi
test -d "$work/home/.local/share/bolt"
[[ $(sha256sum "$work/home/mesh-test/trust-v1/device.json") == "$identity" ]]
echo "Verified the installed Qt desktop, rootless engine, reinstall and purge on $(uname -m)."
