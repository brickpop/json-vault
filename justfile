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
    cargo build --locked -p json-vault-local-git --release
    cargo build --locked -p json-vault-local-git --release --target wasm32-unknown-unknown
    if [ "{{os()}}" = linux ]; then cargo build --locked -p json-vault --release --features local-git,client-codec; fi
    cargo build --locked -p json-vault --release --features client-codec
    cargo build --locked -p json-vault --release --features client-codec --target wasm32-unknown-unknown
    cargo build --locked -p json-vault --release
    cargo build --locked -p json-vault --release --target wasm32-unknown-unknown
    if [ "{{os()}}" = linux ]; then cargo build --locked -p json-vault --release --features local-git; fi

# Check formatting and lint all host and WebAssembly targets
[group('project')]
check:
    cargo fmt --all --check
    cargo clippy --locked -p json-vault-storage -p json-vault-local-git --all-targets -- -D warnings
    cargo clippy --locked -p json-vault-local-git --target wasm32-unknown-unknown --all-targets -- -D warnings
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault-git-engine --all-targets -- -D warnings; fi
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault --features local-git,client-codec --all-targets -- -D warnings; fi
    cargo clippy --locked -p json-vault --features client-codec --all-targets -- -D warnings
    cargo clippy --locked -p json-vault --features client-codec --target wasm32-unknown-unknown --all-targets -- -D warnings
    cargo clippy --locked -p json-vault --all-targets -- -D warnings
    cargo clippy --locked -p json-vault --all-targets --target wasm32-unknown-unknown -- -D warnings
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault --features local-git --all-targets -- -D warnings; fi

# Run unit and caller tests on the host
[group('test')]
test-native:
    just test-client-native
    just _suite tests::bounded_parts -p json-vault-storage --lib
    just _suite tests::rejects_bad_declarations -p json-vault --tests
    cargo test --locked -p json-vault --doc
    if [ "{{os()}}" = linux ]; then just _suite "tests::lock_excludes_other_descriptions_and_processes tests::wrong_tree_membership hooks::unwind_restores_probes" -p json-vault-git-engine --lib; fi
    if [ "{{os()}}" = linux ]; then just _suite "persistence::local_git::tests::publication::depth_does_not_change_open_or_save_work persistence::local_git::tests::publication::recovery_never_confirms_a_failed_barrier" -p json-vault --features local-git --lib; fi
    if [ "{{os()}}" = linux ]; then just _git-tests all; fi
    if [ "{{os()}}" = linux ]; then just _suite "persistence::local_git::tests::encrypted::depth::only_current_and_candidate_objects_are_read_or_synced persistence::local_git::tests::encrypted::exposure::observe_before_rename_and_inspect_remnants" -p json-vault --release --features local-git,client-codec --lib && just _git-tests all encrypted; fi
    if [ "{{os()}}" = linux ]; then just test-locked; fi

# Verify opaque snapshot reads for both profiles on qualified Linux
[linux]
[group('test')]
test-locked:
    just _suite "tests::poll tests::identical_replacement_before_and_after_second_pin" -p json-vault-local-git --lib
    just _suite "read_locked_plain read_locked_encrypted" -p json-vault-local-git --test locked

[positional-arguments]
_suite names +args:
    #!/bin/sh
    set -eu
    names=$1
    shift
    set -- cargo test --locked "$@" --
    list=$("$@" --list)
    for name in $names; do printf '%s\n' "$list" | grep -Fx "$name: test"; done
    result=$("$@" --format pretty --color never) || { printf '%s\n' "$result"; exit 1; }
    printf '%s\n' "$result"
    for name in $names; do printf '%s\n' "$result" | grep -Fxq "test $name ... ok"; done

# Run the same tests in Node’s WebAssembly engine
[group('test')]
test-wasm:
    just test-client-wasm
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked -p json-vault --target wasm32-unknown-unknown --tests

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
        set -- cargo test --locked -p json-vault --release --features local-git,client-codec --test encrypted_git --
    else
        name=create_save_reopen
        set -- cargo test --locked -p json-vault --features local-git --test local_git --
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
    result=$(cargo test --locked -p json-vault --release --features client-codec --lib -- client:: --format pretty --color never) || { printf '%s\n' "$result"; exit 1; }
    printf '%s\n' "$result"
    for name in round_trip golden; do
        printf '%s\n' "$result" | grep -Fqx "test client::tests::$name ... ok" || { echo "Missing or failed client::tests::$name" >&2; exit 1; }
    done

# Run the client codec with Web Crypto in Node
[group('test')]
test-client-wasm:
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-client.mjs" cargo test --locked -p json-vault --release --features client-codec --target wasm32-unknown-unknown --lib
