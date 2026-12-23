# List the available tasks
[group('project')]
default:
    @just --list --unsorted

# List the available tasks
[group('project')]
help: default

# Build the release library for the host and WebAssembly
[group('project')]
build:
    cargo build --locked --release
    cargo build --locked --release --target wasm32-unknown-unknown

# Check formatting and lint all host and WebAssembly targets
[group('project')]
check:
    cargo fmt --all --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo clippy --locked --all-targets --target wasm32-unknown-unknown -- -D warnings

# Run unit and caller tests on the host
[group('test')]
test-native:
    cargo test --locked --tests
    cargo test --locked --doc

# Run the same tests in Node’s WebAssembly engine
[group('test')]
test-wasm:
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked --target wasm32-unknown-unknown --tests

# Run both test suites
[group('test')]
test: test-native test-wasm
