#!/bin/bash
# Who answers a container: token test of this branch and of the published-ports branch (throwaway).
set -u; W=$1; uname -r; nproc; bad=0
cargo build --release --locked 2>&1 | tail -1; cp target/release/bolt $W/top
git fetch -q --depth 1 https://github.com/maqalaqil/bolt feat/published-ports && mkdir $W/p && git archive FETCH_HEAD | tar x -C $W/p && (cd $W/p && CARGO_TARGET_DIR=$OLDPWD/target cargo build --release --locked 2>&1 | tail -1); cp target/release/bolt $W/ports; sha256sum $W/top $W/ports
for b in ports top; do echo "######## $b"; python3 scripts/isolation.py $W/$b "$BOLT_TEST_ROOTFS" 30; echo "exit $?"; done
echo "TOKENS done"
