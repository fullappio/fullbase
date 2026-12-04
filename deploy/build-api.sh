#!/usr/bin/env bash
# Workers Builds build command for the `fullbase` API Worker.
# Installs the pinned Rust toolchain and worker-build when the image lacks them,
# installs the pinned Wrangler, and builds crates/fullboard/worker/build/.
# Connection settings: root directory `/`, build command `bash deploy/build-api.sh`,
# deploy command `bash deploy/deploy-api.sh`, build variables FULLBASE_ENV and
# SKIP_DEPENDENCY_INSTALL=1. See deploy/README.md.
. "$(dirname "$0")/lib.sh"

RUST_TOOLCHAIN=1.99.1
WORKER_BUILD_VERSION=0.8.7

# worker-build lives in its own root: another project on the same machine may
# keep a different version in ~/.cargo/bin, and a reinstall over it would flip
# both projects' builds on every run.
WORKER_BUILD_ROOT=${WORKER_BUILD_ROOT:-$HOME/.local/share/fullbase-deploy/tools}

export PATH="$WORKER_BUILD_ROOT/bin:$HOME/.cargo/bin:$PATH"
if ! rustup --version >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain "$RUST_TOOLCHAIN" --target wasm32-unknown-unknown
fi
rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal --target wasm32-unknown-unknown
if [[ "$(worker-build --version 2>/dev/null || true)" != *"$WORKER_BUILD_VERSION"* ]]; then
  cargo +"$RUST_TOOLCHAIN" install worker-build --version "$WORKER_BUILD_VERSION" --locked --root "$WORKER_BUILD_ROOT"
fi

npm --prefix "$WORKER" ci --no-audit --no-fund

cd "$WORKER"
RUSTUP_TOOLCHAIN=$RUST_TOOLCHAIN worker-build --profile worker --out-dir build -- --locked
test -f build/index_bg.wasm
echo "built fullbase API for $FULLBASE_ENV at $COMMIT"
