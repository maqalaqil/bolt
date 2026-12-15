# shellcheck shell=bash
# Source from a script which has already created its private work directory.
prepare_alpine() {
    local destination=$1 arch digest
    arch=$(uname -m)
    case "$(uname -s) $arch" in
        'Linux x86_64') digest=2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5 ;;
        'Linux aarch64') digest=36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4 ;;
        *) echo 'The pinned fixture requires Linux x86-64 or arm64.' >&2; return 1 ;;
    esac
    local url="https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/$arch/alpine-minirootfs-3.22.8-$arch.tar.gz"
    if [[ -n ${BOLT_FIXTURE:-} ]]; then
        cp -- "$BOLT_FIXTURE" "$destination/alpine.tgz"
    else
        curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$destination/alpine.tgz" "$url"
    fi
    (cd "$destination" && printf '%s  alpine.tgz\n' "$digest" | sha256sum -c -)
    gzip -dc "$destination/alpine.tgz" > "$destination/layer.tar"
}
