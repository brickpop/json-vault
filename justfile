# List the available tasks
[group('project')]
default:
    @just --list --unsorted

# List the available tasks
[group('project')]
help: default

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
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked --target wasm32-unknown-unknown --tests

# Build release libraries for the host and WebAssembly
[group('project')]
build:
    cargo build --locked --release
    cargo build --locked --release --target wasm32-unknown-unknown
