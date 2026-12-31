#!/usr/bin/env bash
# Run a command in the build container. Usage: build/run.sh cargo test
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
podman image exists steamless-r6-build || podman build -t steamless-r6-build build
mkdir -p target
exec podman run --rm --security-opt label=disable --userns=keep-id -v "$PWD:/src" -v steamless-r6-cargo:/cargo:U \
    -e CARGO_HOME=/cargo -e HOME=/tmp -w /src steamless-r6-build "$@"
