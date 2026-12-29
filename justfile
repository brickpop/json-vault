# List the available tasks
[group('project')]
help:
    @just --list --unsorted

# Check formatting and lint native and WebAssembly targets
[group('project')]
check:
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo clippy --locked --all-targets --target wasm32-unknown-unknown -- -D warnings

# Run native tests and the in-memory database tests in Node
[group('project')]
test:
    cargo test --locked
    JV_EXPECT_INTEGER_NEGATIVE_ZERO=1 cargo test --locked --features serde_json/arbitrary_precision --test loader integer_negative_zero
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked --target wasm32-unknown-unknown --tests

# Damage vault files with many seeds and check they are refused: just corrupt 20
[group('project')]
[unix]
corrupt rounds="10":
    FUZZ_ROUNDS={{rounds}} cargo test --locked corrupt

# Build release libraries for the host and WebAssembly
[group('project')]
build:
    cargo build --locked --release
    cargo build --locked --release --target wasm32-unknown-unknown

# Measure an encrypted 100,000-row vault on Linux or macOS
[group('project')]
[linux]
[macos]
scale:
    cargo test --locked --release --test vault -- --ignored --exact scale::encrypted_vault --nocapture
