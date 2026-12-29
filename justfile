features := ""

# List the available tasks
[group('project')]
help:
    @just --list --unsorted

# Check formatting and lint native and WebAssembly targets
[group('project')]
check:
    cargo fmt --check
    cargo clippy --locked --features {{quote(features)}} --all-targets -- -D warnings
    cargo clippy --locked --features {{quote(features)}} --all-targets --target wasm32-unknown-unknown -- -D warnings

# Run native tests and the in-memory database tests in Node
[group('project')]
test:
    cargo test --locked --features {{quote(features)}}
    JV_EXPECT_INTEGER_NEGATIVE_ZERO=1 cargo test --locked --features {{quote(features)}} --features serde_json/arbitrary_precision --test loader integer_negative_zero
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
    cargo build --locked --features {{quote(features)}} --release --target wasm32-unknown-unknown

# Measure an encrypted 100,000-row vault on Linux or macOS. Use just features=remote scale to include a push
[group('project')]
[linux]
[macos]
scale:
    cargo test --locked --features {{quote(features)}} --release --test vault -- --ignored --exact scale::encrypted_vault --nocapture

# Push and restore a synthetic vault with JV_GITHUB_URL and JV_GITHUB_TOKEN
[group('project')]
github-check:
    cargo run --locked --features remote --example github_check
