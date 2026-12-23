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
    cargo build --locked --release --features client-codec
    cargo build --locked --release --features client-codec --target wasm32-unknown-unknown
    cargo build --locked --release
    cargo build --locked --release --target wasm32-unknown-unknown
    if [ "{{os()}}" = linux ]; then cargo build --locked --release --features local-git; fi

# Check formatting and lint all host and WebAssembly targets
[group('project')]
check:
    cargo fmt --all --check
    cargo clippy --locked --features client-codec --all-targets -- -D warnings
    cargo clippy --locked --features client-codec --target wasm32-unknown-unknown --all-targets -- -D warnings
    cargo clippy --locked --all-targets -- -D warnings
    cargo clippy --locked --all-targets --target wasm32-unknown-unknown -- -D warnings
    if [ "{{os()}}" = linux ]; then cargo clippy --locked --features local-git --all-targets -- -D warnings; fi

# Run unit and caller tests on the host
[group('test')]
test-native:
    just test-client-native
    cargo test --locked --tests
    cargo test --locked --doc
    if [ "{{os()}}" = linux ]; then cargo test --locked --features local-git --lib; fi
    if [ "{{os()}}" = linux ]; then just _git-tests all; fi

# Run the same tests in Node’s WebAssembly engine
[group('test')]
test-wasm:
    just test-client-wasm
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked --target wasm32-unknown-unknown --tests

# Run both test suites
[group('test')]
test: test-native test-wasm

# Create, save and reopen a synthetic Git repository in fresh Linux processes
[linux]
[group('test')]
smoke: (_git-tests "smoke")

[linux]
_git-tests scope:
    #!/bin/sh
    set -eu
    set -- cargo test --locked --features local-git --test local_git --
    if [ "{{scope}}" = smoke ]; then set -- "$@" --exact create_save_reopen; fi
    list=$("$@" --list)
    printf '%s\n' "$list" | grep -Fx 'create_save_reopen: test'
    result=$("$@" --format pretty --color never) || { printf '%s\n' "$result"; exit 1; }
    printf '%s\n' "$result"
    printf '%s\n' "$result" | grep -Fqx 'test create_save_reopen ... ok'
    if [ "{{scope}}" = smoke ]; then
        printf '%s\n' "$result" | grep -q '^test result: ok\. 1 passed; 0 failed; 0 ignored;'
    fi

# Run the synthetic client codec tests on the host
[group('test')]
test-client-native:
    #!/bin/sh
    set -eu
    result=$(cargo test --locked --release --features client-codec --lib -- client:: --format pretty --color never) || { printf '%s\n' "$result"; exit 1; }
    printf '%s\n' "$result"
    for name in round_trip golden; do
        printf '%s\n' "$result" | grep -Fqx "test client::tests::$name ... ok" || { echo "Missing or failed client::tests::$name" >&2; exit 1; }
    done

# Run the client codec with Web Crypto in Node
[group('test')]
test-client-wasm:
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-client.mjs" cargo test --locked --release --features client-codec --target wasm32-unknown-unknown --lib
