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
    if [ "{{os()}}" = linux ]; then cargo build --locked --release --features local-git,client-codec; fi
    cargo build --locked --release --features client-codec
    cargo build --locked --release --features client-codec --target wasm32-unknown-unknown
    cargo build --locked --release
    cargo build --locked --release --target wasm32-unknown-unknown
    if [ "{{os()}}" = linux ]; then cargo build --locked --release --features local-git; fi

# Check formatting and lint all host and WebAssembly targets
[group('project')]
check:
    cargo fmt --all --check
    if [ "{{os()}}" = linux ]; then cargo clippy --locked --features local-git,client-codec --all-targets -- -D warnings; fi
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
    if [ "{{os()}}" = linux ]; then cargo test --locked --release --features local-git,client-codec --lib && just _git-tests all encrypted; fi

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

# Create, save and recover an encrypted synthetic repository across workers
[linux]
[group('test')]
smoke-encrypted: (_git-tests "smoke" "encrypted")

[linux]
_git-tests scope profile="plain":
    #!/bin/sh
    set -eu
    if [ "{{profile}}" = encrypted ]; then
        name=create_save_reopen_encrypted
        set -- cargo test --locked --release --features local-git,client-codec --test encrypted_git --
    else
        name=create_save_reopen
        set -- cargo test --locked --features local-git --test local_git --
    fi
    if [ "{{scope}}" = smoke ]; then set -- "$@" --exact "$name"; fi
    required=$name
    if [ "{{profile}}" = encrypted ] && [ "{{scope}}" = all ]; then
        required="$required inspect_restore_encrypted"
    fi
    list=$("$@" --list)
    for case_name in $required; do printf '%s\n' "$list" | grep -Fx "$case_name: test"; done
    result=$("$@" --format pretty --color never) || { printf '%s\n' "$result"; exit 1; }
    printf '%s\n' "$result"
    for case_name in $required; do printf '%s\n' "$result" | grep -Fqx "test $case_name ... ok"; done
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
