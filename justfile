features := ""

# List the available tasks
[group('project')]
help:
    @just --list --unsorted

# Check formatting and lint native and WebAssembly targets
[group('project')]
check:
    cargo fmt --check --all
    cargo clippy --locked --features {{quote(features)}} --all-targets -- -D warnings
    {{ if os() == "windows" { "exit 0" } else { "just _check-lsond" } }}
    cargo clippy --locked --features {{quote(features)}} --all-targets --target wasm32-unknown-unknown -- -D warnings
    # Locked builds accept a different package order. Let Cargo write its preferred order.
    cargo tree --offline --depth 0 > /dev/null
    git diff --exit-code -- Cargo.lock || { echo "Cargo.lock changed. Review and commit the diff before publishing." >&2; exit 1; }

# Run native tests and the in-memory database tests in Node
[group('project')]
test:
    cargo test --locked --features {{quote(features)}}
    {{ if os() == "windows" { "exit 0" } else { "just test-lsond" } }}
    LSONDB_EXPECT_INTEGER_NEGATIVE_ZERO=1 cargo test --locked --features {{quote(features)}} --features serde_json/arbitrary_precision --test loader integer_negative_zero
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked --features {{quote(features)}} --target wasm32-unknown-unknown --tests

# Damage vault files with many seeds and check they are refused: just corrupt 20
[group('project')]
[unix]
corrupt rounds="10":
    FUZZ_ROUNDS={{rounds}} cargo test --locked corrupt

# Build release libraries for the host and WebAssembly
[group('project')]
build:
    cargo build --locked --features {{quote(features)}} --release
    {{ if os() == "windows" { "exit 0" } else { "just _build-lsond" } }}
    cargo build --locked --features {{quote(features)}} --release --target wasm32-unknown-unknown

# Exercise lsond with real Git clients and HTTP requests
[group('project')]
[linux]
[macos]
test-lsond:
    cargo test --locked -p lsond
    cargo build --locked -p lsond
    python3 -B crates/lsond/tests/git_http.py "${CARGO_TARGET_DIR:-target}/debug/lsond"

# Measure an encrypted 100,000-row vault on Linux or macOS. Use just features=remote scale to include a push
[group('project')]
[linux]
[macos]
scale:
    cargo test --locked --features {{quote(features)}} --release --test vault -- --ignored scale:: --test-threads=1 --nocapture

# Push and restore a synthetic vault with LSONDB_GITHUB_URL and LSONDB_GITHUB_TOKEN
[group('project')]
github-check:
    cargo run --locked --features remote --example github_check

# Run local and remote Rust scenarios against disposable hosts
[group('project')]
test-docs:
    cargo test --locked --examples
    cargo test --locked --features remote --examples

[private]
[linux]
[macos]
_check-lsond:
    cargo clippy --locked -p lsond --all-targets -- -D warnings
    cargo check --locked -p lsond --target aarch64-apple-darwin

[private]
[linux]
[macos]
_build-lsond:
    cargo build --locked --release -p lsond

# Exercise the browser and desktop against a local lsond in sandboxed Chromium
[group('remote')]
test-browser:
    #!/usr/bin/env bash
    set -euo pipefail
    export CARGO_TARGET_DIR="$(node -p 'require("node:path").resolve(process.env.CARGO_TARGET_DIR || "target")')"
    server=$(cargo build --locked --release -p lsond --bin lsond --message-format=json-render-diagnostics)
    cd tests/browser
    cargo fmt --check
    cargo clippy --locked --release --bin browser-check -- -D warnings
    cargo clippy --locked --release --lib --target wasm32-unknown-unknown -- -D warnings
    cargo build --locked --release --target wasm32-unknown-unknown --lib
    wasm-bindgen --target web --out-dir "$CARGO_TARGET_DIR/web" "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/browser_check.wasm"
    desktop=$(cargo build --locked --release --bin browser-check --message-format=json-render-diagnostics)
    printf '%s\n' "$server" "$desktop" | node run.mjs "$CARGO_TARGET_DIR/web" "$(command -v git)"

# Publish lsondb to crates.io from clean main, or preview with just publish --dry-run
[group('project')]
publish mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    mode={{quote(mode)}}
    [[ -z "$mode" || "$mode" == --dry-run ]] || { echo "Usage: just publish [--dry-run]" >&2; exit 1; }
    changes=$(git status --porcelain)
    [[ -z "$changes" ]] || { echo "Commit changes before publishing." >&2; exit 1; }
    [[ "$(git branch --show-current)" == main ]] || { echo "Publish from main." >&2; exit 1; }
    dir=$(mktemp -d)
    dir=$(cd "$dir" && pwd -P)
    trap 'rm -rf "$dir"' EXIT
    git archive HEAD | tar -xf - -C "$dir"
    cd "$dir"
    cargo package --locked -p lsondb --list
    cargo publish --locked -p lsondb --registry crates-io --dry-run
    if [[ -z "$mode" ]]; then
        cargo publish --locked -p lsondb --registry crates-io
    fi
