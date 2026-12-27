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
    cargo build --locked -p json-vault-protocol --release
    cargo build --locked -p json-vault-protocol --release --target wasm32-unknown-unknown
    if [ "{{os()}}" = linux ]; then cargo build --locked -p json-vault-receiver --release --features experimental; fi
    if [ "{{os()}}" = linux ]; then cargo test --locked --manifest-path tests/store-consumer/Cargo.toml --release --test store --no-run; fi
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
    cargo clippy --locked -p json-vault-storage --features framing --all-targets -- -D warnings
    cargo clippy --locked -p json-vault-protocol --all-targets -- -D warnings
    cargo clippy --locked -p json-vault-protocol --all-targets --target wasm32-unknown-unknown -- -D warnings
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault-receiver --features experimental --all-targets -- -D warnings; fi
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault-receiver --features private-controls --tests -- -D warnings; fi
    cargo fmt --manifest-path tests/session-consumer/Cargo.toml --check
    cargo clippy --locked --manifest-path tests/session-consumer/Cargo.toml --all-targets -- -D warnings
    cargo fmt --manifest-path tests/store-consumer/Cargo.toml --check
    if [ "{{os()}}" = linux ]; then cargo clippy --locked -p json-vault-local-git -p json-vault-snapshot --features store --all-targets -- -D warnings; fi
    if [ "{{os()}}" = linux ]; then cargo clippy --locked --manifest-path tests/store-consumer/Cargo.toml --all-targets -- -D warnings; fi
    cargo fmt --manifest-path tests/desktop/Cargo.toml --check
    cargo fmt --manifest-path tests/desktop/reader/Cargo.toml --check
    cargo clippy --locked --manifest-path tests/desktop/Cargo.toml --all-targets -- -D warnings
    cargo clippy --locked --manifest-path tests/desktop/reader/Cargo.toml --all-targets -- -D warnings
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
    just _receiver native
    just _session native
    just test-desktop
    just test-client-native
    just _suite tests::bounded_parts -p json-vault-storage --lib
    just _suite tests::rejects_bad_declarations -p json-vault --tests
    cargo test --locked -p json-vault --doc
    if [ "{{os()}}" = linux ]; then cargo test --locked -p json-vault --features client-codec --doc store::; fi
    if [ "{{os()}}" = linux ]; then just _suite "tests::lock_excludes_other_descriptions_and_processes tests::wrong_tree_membership tests::private_creation_and_acl_mask tests::reserved_names tests::preserves_occupied_leaves files::release_while_a_child_still_holds_the_description hooks::unwind_restores_probes" -p json-vault-git-engine --lib; fi
    if [ "{{os()}}" = linux ]; then just _suite "persistence::local_git::tests::publication::switch_excludes_writers_and_resolution_until_release persistence::local_git::tests::publication::worker_exit_on_each_side_of_each_switch persistence::local_git::tests::publication::every_publication_barrier_preserves_a_complete_snapshot persistence::local_git::tests::publication::linux_names_round_trip persistence::local_git::tests::publication::depth_does_not_change_open_or_save_work persistence::local_git::tests::publication::recovery_never_confirms_a_failed_barrier" -p json-vault --features local-git --lib; fi
    if [ "{{os()}}" = linux ]; then just _git-tests all; fi
    if [ "{{os()}}" = linux ]; then just test-store-consumer && just test-store && just _git-tests all encrypted; fi
    if [ "{{os()}}" = linux ]; then just test-locked; fi

# Run the independent encrypted Git and memory snapshot consumer on Linux
[linux]
[group('test')]
test-store-consumer:
    #!/bin/sh
    set -eu
    host=$(rustc -vV | sed -n 's/^host: //p' | tr '[:lower:]-' '[:upper:]_')
    test -n "$host"
    export "CARGO_TARGET_${host}_RUNNER=timeout --foreground --signal=KILL 180s"
    just _suite "store_git store_snapshot session_git session_snapshot" --manifest-path tests/store-consumer/Cargo.toml --release --test store

# Verify both private encrypted stores and supervised fault cases on Linux
[linux]
[group('test')]
test-store:
    #!/bin/sh
    set -eu
    host=$(rustc -vV | sed -n 's/^host: //p' | tr '[:lower:]-' '[:upper:]_')
    test -n "$host"
    export "CARGO_TARGET_${host}_RUNNER=timeout --foreground --signal=KILL 180s"
    flow=tests::store_flow
    faults=$flow::faults
    internal=proof::tests
    cases="$internal::settlement_needs_exclusion $internal::competing_publishers $internal::pending_blocks_retry $internal::unsafe_storage_stays_readable"
    cases="$cases $internal::package_admission $internal::mixed_packages_fail_before_delivery"
    cases="$cases $internal::retired_generation_blocks_delayed_work $internal::conditional_switch"
    cases="$cases store::controls::registration::git_registration store::controls::registration::snapshot_registration"
    cases="$cases store::controls::session::original_owner_and_guard_exit store::controls::session::observed_base_survives_winner store::controls::session::drop_readiness store::controls::session::retry_and_save_again store::tests::session_requires_final_verification"
    cases="$cases store::controls::retained_submission store::controls::physical_git_damage store::controls::exclusion_git store::controls::exclusion_snapshot"
    cases="$cases store::controls::git_candidate_binding store::controls::actual_current_git store::controls::actual_current_snapshot store::controls::snapshot_candidate_binding store::tests::same_scope_cannot_redirect_an_attempt store::tests::failed_replacement_keeps_the_pinned_submission store::tests::pin_precedes_approval store::tests::independent_scope_target_and_operation store::tests::exact_target_does_not_replace_final_verification"
    just _suite "$cases $flow::git $flow::snapshot $flow::extra_author_fails_membership $faults::git_interruptions $faults::snapshot_interruptions $faults::snapshot_substitution proof::tests::actual_write_must_match_submission proof::tests::retained_evidence_is_independent persistence::local_git::tests::encrypted::barriers::exact_evidence_survives_every_recovery_barrier_failure persistence::local_git::tests::encrypted::barriers::refusal_or_unknown_at_each_publication_barrier persistence::local_git::tests::encrypted::exits::exit_immediately_before_and_after_each_switch persistence::local_git::tests::encrypted::depth::only_current_and_candidate_objects_are_read_or_synced persistence::local_git::tests::encrypted::exposure::observe_before_rename_and_inspect_remnants" -p json-vault --release --features local-git,client-codec --lib

# Run the standalone writer and reader on synthetic desktop storage
[group('test')]
test-desktop:
    {{if os() == "windows" { "python" } else { "python3" } }} -B scripts/test-desktop.py

# Type-check both desktop imports and the plaintext feature for an installed target
[group('project')]
check-desktop target:
    cargo check --locked -p json-vault --features local-git --target {{quote(target)}}
    cargo check --locked --manifest-path tests/desktop/Cargo.toml --target {{quote(target)}}
    cargo check --locked --manifest-path tests/desktop/reader/Cargo.toml --target {{quote(target)}}

# Verify opaque snapshot reads for both profiles on Linux
[linux]
[group('test')]
test-locked:
    just _suite "tests::poll tests::no_writer_operations tests::ref_change_before_and_after_second_pin tests::identical_replacement_before_and_after_second_pin" -p json-vault-local-git --lib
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
    just _receiver wasm
    just _session wasm
    just test-client-wasm
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node scripts/run-tests.mjs" cargo test --locked -p json-vault --target wasm32-unknown-unknown --tests

# Verify memory saves and the standalone caller on native and Node WASM
[group('test')]
test-session: (_session "native") (_session "wasm")

# Verify portable protocol vectors and both embedded Linux backends
[group('test')]
test-receiver: (_receiver "native") (_receiver "wasm")

_receiver platform:
    just _portable {{platform}} vectors::protocol_vectors -p json-vault-protocol --test vectors
    if [ "{{platform}}" = native ]; then just _suite "tests::bounded_request tests::unique_keys" -p json-vault-protocol --lib; fi
    if [ "{{platform}}" = native ] && [ "{{os()}}" = linux ]; then just _receiver-linux; fi

[linux]
_receiver-linux:
    just _suite "package::reconstructed_limits tests::interrupt_last_slot tests::unchanged_bytes_count_toward_limit tests::unchanged_rows_count_toward_limit tests::busy_keeps_edits_local tests::canonical_before_publish tests::wrong_candidate_never_switches tests::fences_delayed_save tests::fences_survive_quota" -p json-vault-receiver --release --features private-controls --lib
    just _suite "git_round_trip opaque_round_trip" -p json-vault-receiver --release --features experimental --test caller

[positional-arguments]
_portable platform names +args:
    #!/bin/sh
    set -eu
    platform=$1
    shift
    names=$1
    shift
    if [ "$platform" = wasm ]; then
        runner=scripts/run-tests.mjs
        if [ "$1" = --manifest-path ] || [ "$2" = json-vault-protocol ]; then runner=../../scripts/run-tests.mjs; fi
        markers=$(printf '%s' "$names" | tr ' ' ',')
        CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="node $runner --session $markers" cargo test --locked --release --target wasm32-unknown-unknown "$@"
    else
        output=$(cargo test --locked --release "$@" -- --show-output --color never) || { printf '%s\n' "$output"; exit 1; }
        for path in $names; do
            name=${path#*::}
            test "$(printf '%s\n' "$output" | grep -Fxc "completed $path")" = 1
            test "$(printf '%s\n' "$output" | grep -Fxc "test $name ... ok")" = 1
            echo "test $path ... ok"
        done
    fi

_session platform:
    #!/bin/sh
    set -eu
    just _portable {{platform}} session::memory_session -p json-vault --test session
    just _portable {{platform}} session::memory_session --manifest-path tests/session-consumer/Cargo.toml --test session
    p=json_vault::session::tests
    just _portable {{platform}} "$p::recover_terminal $p::lost_handles $p::suffix_limits $p::filtered_batch" -p json-vault --lib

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
    export JV_TEST_GIT="$(command -v git)"
    case "$JV_TEST_GIT" in /*) ;; *) exit 1 ;; esac
    if [ "{{profile}}" = encrypted ]; then
        name=create_save_reopen_encrypted
        set -- cargo test --locked -p json-vault --release --features local-git,client-codec --test encrypted_git --
    else
        name=create_save_reopen
        set -- cargo test --locked -p json-vault --features local-git --test local_git --
    fi
    if [ "{{scope}}" = smoke ]; then set -- "$@" --exact "$name"; fi
    required=$name
    if [ "{{scope}}" = all ]; then
        if [ "{{profile}}" = encrypted ]; then
            required="$required inspect_restore_encrypted encrypted_publishers_from_one_head"
            required="$required supervisor::only_authorize_allows_dispatch verify_competing_head_before_reporting_conflict"
        else
            required="$required competing_editor_keeps_its_draft only_a_reaped_publisher_can_be_declared_stopped"
        fi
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
