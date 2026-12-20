#!/usr/bin/env bash
# Only for an empty GitHub-hosted VM. One series per disposable runner.
set -euo pipefail
[[ ${RUNNER_ENVIRONMENT:-} == github-hosted && ${GITHUB_ACTIONS:-} == true ]]
[[ $(uname -m) == aarch64 && $TRIAL =~ ^[0-3]$ && $SERIES =~ ^(short|docker|kiri|phases)$ ]]
[[ $BUILD =~ ^(dev[.]21|dev[.]22|dev[.]25|dev[.]27|source)$ ]]
work=$(mktemp -d)
export RESULT_DIR="$PWD/measurements" BOLT_BIN="$work/bolt" PYTHONUNBUFFERED=1
export BOLT_FIXTURE="$work/alpine.tgz"
fetch() {
    curl -q -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-time 180 -o "$work/$1" "$3"
    printf '%s  %s\n' "$2" "$work/$1" | sha256sum -c -
}
fetch alpine.tgz 36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4 \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/alpine-minirootfs-3.22.8-aarch64.tar.gz
NOTES=$(sha256sum /sys/kernel/notes | cut -d' ' -f1)
export NOTES
if [[ $SERIES == phases && ( $BUILD == source || $BUILD == dev.27 ) ]]; then
    export PHASE_BASELINE=dev.25
    if [[ $BUILD == source ]]; then PHASE_BASELINE=${BASELINE:-dev.27}; fi
    case "$PHASE_BASELINE" in
        dev.27) digest=d6e00d6a44cbe1c17e9eb3e9848978c943bc090ef8dd7b9d205be316696eca6d ;;
        dev.25) digest=8ffd3473176de56df7ddee31a33fed33c74bd4addcffebc947638c8ff9839646 ;;
        *) echo "Unsupported phase baseline" >&2; exit 1 ;;
    esac
    package="bolt-0.3.0-$PHASE_BASELINE-linux-aarch64"
    fetch cli.tgz "$digest" "https://github.com/maqalaqil/bolt/releases/download/v0.3.0-$PHASE_BASELINE/$package.tar.gz"
    tar -xzf "$work/cli.tgz" -C "$work" --strip-components=1 "$package/bolt"
    [[ $("$work/bolt" --version) == "bolt 0.3.0-$PHASE_BASELINE" ]]
elif [[ $BUILD == dev.21 || $SERIES == phases ]]; then
    fetch cli.tgz 494a28d39b50ccc4c7357230ef3efe2b9118855a45b5e65a87016fecc1d8d793 \
        https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.21/bolt-0.3.0-dev.21-linux-aarch64.tar.gz
    tar -xzf "$work/cli.tgz" -C "$work" --strip-components=1 bolt-0.3.0-dev.21-linux-aarch64/bolt
fi
if [[ $BUILD == dev.22 || $BUILD == dev.25 || $BUILD == dev.27 ]]; then
    [[ ${ARCHIVE_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || { echo "Missing or invalid $BUILD archive SHA-256" >&2; exit 1; }
    package="bolt-0.3.0-$BUILD-linux-aarch64"
    fetch release.tgz "$ARCHIVE_SHA256" "https://github.com/maqalaqil/bolt/releases/download/v0.3.0-$BUILD/$package.tar.gz"
    tar -xzf "$work/release.tgz" -C "$work" "$package/bolt"
    released="$work/$package/bolt"
    [[ $("$released" --version) == "bolt 0.3.0-$BUILD" ]]
    if [[ $SERIES != phases ]]; then BOLT_BIN=$released; fi
fi
if [[ $SERIES == phases ]]; then
    # shellcheck source=bench/alpine.sh
    source bench/alpine.sh
    mkdir "$RESULT_DIR" "$work/fixture"
    prepare_alpine "$work/fixture"
    export BOLT_HOME="$work/store"
    bins=("$BOLT_BIN")
    if [[ $BUILD == source ]]; then bins+=(target/aarch64-unknown-linux-musl/release/bolt); fi
    if [[ $BUILD == dev.22 || $BUILD == dev.25 || $BUILD == dev.27 ]]; then bins+=("$released"); fi
    sha256sum "${bins[@]}" >"$RESULT_DIR/bolt.sha256"
    python3 bench/idle/quiet.py
    mv preflight.json "$RESULT_DIR/"
    PYTHONPATH=bench python3 bench/idle/phases.py "$RESULT_DIR/phases.json" "$work/fixture/layer.tar" "${bins[@]}"
    exit 0
fi
if [[ $BUILD == source ]]; then cp target/aarch64-unknown-linux-musl/release/bolt "$BOLT_BIN"; fi
fetch docker.tgz 99b00c61e432feedd1c723fb95c9d8b639e7d46948d527346764f467611d205f \
    https://download.docker.com/linux/static/stable/aarch64/docker-29.10.2.tgz
fetch kiri.deb 8b14f15d7e42545b664f8ee094ab3c3272d9b33fed3c82c367922ba8c47bb0e0 \
    https://github.com/libracoder/kiri/releases/download/v0.3.3/kiri-lite_0.3.3_arm64.deb
tar -xzf "$work/docker.tgz" -C "$work"
dpkg-deb -x "$work/kiri.deb" "$work/kiri"
export PATH="$work/docker:$work/kiri/usr/bin:$PATH"
"$BOLT_BIN" --version
kiri --version
docker --version
sha256sum "$BOLT_BIN" "$work/kiri/usr/bin/kiri"
export DOCKER_SOCKET=/run/bench-docker.sock KIRI_SOCKET=/run/kiri/docker.sock
sudo mkdir -p /run/kiri /var/lib/kiri-daemon /var/lib/kiri
echo '{"features":{"containerd-snapshotter":false}}' >"$work/daemon.json"
# Logs belong to the runner, not the root daemon.
# shellcheck disable=SC2024
sudo env PATH="$PATH" "$work/docker/dockerd" -H "unix://$DOCKER_SOCKET" \
    --config-file "$work/daemon.json" --data-root /var/lib/bench-docker --exec-root /run/bench-docker \
    --pidfile /run/bench-docker.pid --storage-driver=overlay2 --iptables=false --ip6tables=false \
    --ip-forward=false --ip-masq=false --bridge=none --userland-proxy=false \
    </dev/null >"$work/docker.log" 2>&1 &
docker_pid=$!
# Logs belong to the runner, not the root daemon.
# shellcheck disable=SC2024
sudo env PATH="$PATH" HOME=/var/lib/kiri-daemon KIRI_SOCKET="$KIRI_SOCKET" \
    "$work/kiri/usr/bin/kiri" daemon </dev/null >"$work/kiri.log" 2>&1 &
kiri_pid=$!
trap 'sudo kill "$docker_pid" "$kiri_pid" 2>/dev/null || true' EXIT
for socket in "$DOCKER_SOCKET" "$KIRI_SOCKET"; do
    for _ in {1..60}; do
        if sudo "$work/docker/docker" -H "unix://$socket" version --format '{{.Server.Version}}' 2>/dev/null; then break; fi
        sleep 1
    done
    if ! sudo "$work/docker/docker" -H "unix://$socket" version --format '{{.Server.Version}}'; then
        tail -15 "$work/docker.log" "$work/kiri.log"
        exit 1
    fi
    sudo chown "$(id -u)" "$socket"
done
sudo chmod 755 /run/kiri
export RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8
cp -R bench "$work/bench"
script="$work/bench/native.sh"
if [[ $SERIES != short ]]; then
    if [[ $SERIES == kiri ]]; then DOCKER_SOCKET=none; else KIRI_SOCKET=none; fi
    export RUNS=1200 REPEATS=1
    cp results/0.3-dev.21/stress/guest_measure.py "$work/bench/endurance_driver.py"
    sed -i '/^python3 .*api_control.py/,$d' "$script"
    cat >>"$script" <<'END'
export BOLT_SERVER_PID=$server
python3 "$here/endurance_driver.py" "${common[@]}" "${endpoints[@]}" "${matrix[@]}" --output "$out/throughput.json"
END
fi
if [[ $TRIAL == 0 ]]; then export RUNS=8 WARMUPS=1 REPEATS=1 LEVELS=1,4; fi
# Gate immediately before the first timed driver, after all imports.
# Expand here in the guest script.
# shellcheck disable=SC2016
sed -i '/^echo "Selected engines:/a python3 "$here/idle/quiet.py"' "$script"
# shellcheck disable=SC2016
grep -Fq 'python3 "$here/idle/quiet.py"' "$script"
bash "$script"
mv preflight.json "$RESULT_DIR/"
