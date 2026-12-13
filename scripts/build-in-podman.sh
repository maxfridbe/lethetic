#!/bin/bash
# Build lethetic in a toolchain container (host needs only podman). Retries when rustc dies with SIGSEGV.
# usage: scripts/build-in-podman.sh [cargo args]   (default: build --release --bin lethetic)
# env: IMAGE (default localhost/lethetic-build: rust + python3 + npm tsc 7.0.2), JOBS (default 4)
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
args=("$@"); [ ${#args[@]} -eq 0 ] && args=(build --release --bin lethetic)
mkdir -p ~/.cache/lethetic-cargo
for attempt in 1 2 3; do
  log=$(mktemp)
  podman run --rm -e RUST_MIN_STACK=268435456 -e CARGO_BUILD_JOBS="${JOBS:-4}" \
    -v "$root":/src:Z -v ~/.cache/lethetic-cargo:/opt/cargo/registry:Z -w /src \
    "${IMAGE:-localhost/lethetic-build}" cargo "${args[@]}" 2>&1 | tee "$log" | tail -40
  if grep -q "signal: 11\|SIGSEGV" "$log"; then echo "rustc SIGSEGV, retry $attempt" >&2; rm -f "$log"; continue; fi
  rm -f "$log"; exit 0
done
exit 1
