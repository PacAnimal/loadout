#!/usr/bin/env bash
# Runs cargo inside the Linux test image, on this working tree, with a persistent registry and target cache.
#   testing/linux/cargo.sh clippy --workspace --all-targets -- -D warnings
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
docker build -q -t insider-linux "$root/testing/linux" >/dev/null
exec docker run --rm -v "$root":/src -v insider-cargo-registry:/root/.cargo/registry -v insider-linux-target:/target \
	insider-linux cargo "$@"
