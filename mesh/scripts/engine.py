"""Build the static Linux engine from this checkout and preserve upstream notices."""
from pathlib import Path
import os
import shutil
import subprocess


def bundle(repo, stage, arch):
    triple = {"arm64": "aarch64", "amd64": "x86_64"}[arch] + "-unknown-linux-musl"
    env = dict(os.environ, RUSTUP_TOOLCHAIN="1.97.1", CARGO_TARGET_DIR=str(repo / "target/mesh-engine"))
    env["CARGO_TARGET_" + triple.upper().replace("-", "_") + "_LINKER"] = "rust-lld"
    env["CARGO_ENCODED_RUSTFLAGS"] = f"--remap-path-prefix={Path.home()}=/build/home\x1f--remap-path-prefix={repo}=/bolt"

    def run(*args):
        return subprocess.check_output(args, cwd=repo, env=env)

    sysroot = Path(run("rustc", "--print", "sysroot").decode().strip())
    libc = sysroot / "lib/rustlib" / triple / "lib/self-contained/libc.a"
    if b"1.2.5" not in run("strings", libc).splitlines():
        raise RuntimeError("review musl license version")
    run("cargo", "build", "--locked", "--release", "--target", triple, "--bin", "bolt")
    shutil.copy2(Path(env["CARGO_TARGET_DIR"]) / triple / "release/bolt", stage / "bolt")
    (stage / "bolt").chmod(0o755)
    licenses = stage / "licenses"
    licenses.mkdir()
    rustdocs = sysroot / "share/doc/rust"
    for path in [repo / "licenses/musl-1.2.5.txt", rustdocs / "COPYRIGHT-library.html",
                 rustdocs / "licenses/MIT.txt", rustdocs / "licenses/Apache-2.0.txt"]:
        shutil.copy2(path, licenses / path.name)
    (licenses / "Cargo.txt").write_bytes(run("python3", "scripts/licenses.py", triple))
