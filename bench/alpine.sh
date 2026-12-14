# shellcheck shell=bash
# Source from a script which has already created its private work directory.
prepare_alpine() {
    local destination=$1
    local digest=2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5
    local url=https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/x86_64/alpine-minirootfs-3.22.8-x86_64.tar.gz
    [[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'The pinned fixture and prebuilt binary require Linux x86-64.' >&2; return 1; }
    if [[ -n ${BOLT_FIXTURE:-} ]]; then
        cp -- "$BOLT_FIXTURE" "$destination/alpine.tgz"
    else
        curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$destination/alpine.tgz" "$url"
    fi
    (cd "$destination" && printf '%s  alpine.tgz\n' "$digest" | sha256sum -c -)
    gzip -dc "$destination/alpine.tgz" > "$destination/layer.tar"
}
