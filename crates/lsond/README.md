# lsond

`lsond` serves repositories over Git smart HTTP for [LSON DB](https://crates.io/crates/lsondb), a JSON ledger database. Git commits record each vault’s history.

The `lsond` program and library use AGPL-3.0-only. The `lsondb` library uses MPL-2.0. Linux and macOS are supported.

## Install and start

Install Git 2.39 or newer for file flushing and branch checks. Ubuntu 22.04 needs a newer Git than its default package. Install with `cargo install lsond --locked` or build from the repository root as follows.

```sh
cargo build --locked --release -p lsond
install -m 0755 target/release/lsond /usr/local/bin/lsond
```

Run `rustup target add aarch64-apple-darwin` for the macOS compilation check in `just check`. Install Python 3 to run `just test-lsond` for the real Git client and HTTP checks. On Linux and macOS, `just check`, `just test` and `just build` include `lsond`.

Run the server as a dedicated system user. Give that user a private parent directory. `init` accepts a new or empty `STATE` folder and sets mode 0700. `serve` requires the same owner and mode.

```sh
lsond init /var/lib/lsond/state
lsond add-vault /var/lib/lsond/state family sha256
lsond issue-key /var/lib/lsond/state family laptop
lsond serve /var/lib/lsond/state 127.0.0.1:8080 /usr/bin/git
```

`issue-key` prints a key ID and the 256-bit key once. Give the key to that device through a private channel. The control vault stores only its SHA-256 hash, device label and vault name. Give each device, including each browser, its own key. Git clients use `https://HOST/family.git` with a Basic user name such as `device` (1–64 bytes, without a colon) and the device key as password. Keep the key out of command arguments and shell history; use a credential manager or private prompt. Use `lsond revoke-key STATE KEY_ID` to stop that device; the next request fails. `lsond list STATE` shows vaults, allowed origins and key IDs without keys. It prints each device label on one line, escaping backslashes as `\\`, carriage returns as `\r` and line feeds as `\n`. `add-vault` accepts `sha256` (default) or `sha1`. Choose the format before the first upload: Git cannot sync the two formats.

If `init` fails, move aside only the new `STATE` folder created by that attempt and rerun `init`. Preserve any existing state.

If `add-vault` fails or loses its reply, retry the same name and format. The server flushes the repository before listing it. A retry can adopt an unlisted, empty bare repository in the requested format with `HEAD` pointing to `main` and the empty layout created by `git init --template=`. Only `HEAD`, `config`, `objects`, `refs` and optional empty `info` and `branches` directories are allowed. Under `objects`, only empty `info` and `pack` directories are allowed. Under `refs`, only empty `heads` and `tags` directories are allowed. For a listed name it retries the control flush before reporting `vault already exists`. Check the format with `lsond list STATE`. Reserve `STATE/repos/.lsond-stage-*` for temporary directories. The next `add-vault` removes leftover staging directories.

If Git is elsewhere, pass its absolute path as the final argument to both `add-vault` and `serve`. Use a Git version that supports the chosen object format. Vault names start with a lowercase ASCII letter and contain only lowercase ASCII letters, digits and hyphens, at most 63 bytes. Device labels are 1 to 128 bytes.

## Embed the server

Add `lsond = "0.1"` to your dependencies. The [library example](https://docs.rs/lsond) uses Tokio, Hyper 1 and Bytes 1. Call `hook` before parsing your own commands. Git starts the same executable for uploads.

Check Git with `check_git` before calling `init` and `add_vault`. To serve existing data, call `Server::bind`. The last argument is the public origin behind a proxy, or `None` for the bound HTTP origin. The server also honors registered origins for each vault. Only one server can hold the folder at a time.

`Server::run` reserves paths whose first segment ends in `.git`. Your callback handles the rest. The callback receives only the request head. It has 30 seconds to produce a response before the server returns 503. This deadline excludes transmission time.

Use `DeviceKeys::valid` for private routes. It checks the device key without checking `Origin`, so cookie login would need its own origin check. Repeated `Authorization` fields invalidate the credential for both Git requests and `DeviceKeys::valid`.

Common headers apply last to all application responses, including Git and errors. `run` rejects common `Vary` and `Access-Control-*` headers before accepting connections so they cannot overwrite per-request origin rules. Hyper can reject malformed HTTP before application headers apply.

## Proxy setup

`serve` accepts only loopback addresses. A proxy in a separate container has its own loopback and cannot reach this listener. Run both in the same network namespace, for example in one pod.

Put a TLS reverse proxy in front of loopback port 8080; do not expose that port directly. Forward the request path, query, method, `Authorization`, `Git-Protocol`, `Content-Type`, `Content-Encoding` and body without rewriting them. Do not log `Authorization` or request bodies. Set the proxy request-body limit to allow the uploads you accept; use at least 4 GiB for the server's full range. A smaller proxy limit reduces the maximum upload. Make proxy-generated 413 replies include the allowed origin and `Vary: Origin`, using the same origin allowlist as `lsond`, so a browser can read the refusal. `lsond` also includes those headers on its own 413 for an allowed origin. Preserve the 60-second body idle limit and one-hour total body deadline. Limit connections per client address at the proxy.

## Resource limits

Only unencoded and gzip request bodies are accepted; inflated bodies have the same 4 GiB limit. The server allows four active requests through reply completion and one waiting upload per vault. Downloads allow 60 seconds between output chunks; upload Git output has a 300-second limit.

Keep at least 1 GiB free on the `STATE` filesystem for request spooling and gzip expansion. `lsond` returns HTTP 507 Insufficient Storage if space falls below that floor or a disk/quota write fails; HTTP 413 means a body exceeded a size limit. During gzip decoding both compressed and inflated requests occupy disk. The state folder also holds the control vault, Git quarantine and maintenance files. A separate state filesystem or quota protects the rest of the host, but cannot reserve space for the control vault. For systemd, set `MemoryMax=1G`, `TasksMax=128` and `LimitFSIZE=5G`; raise `LimitFSIZE` above the largest expected pack for vaults over 4 GiB. Keep the proxy and service limits aligned. A skipped maintenance repack is a separate low-space event; it does not mean an upload was refused.

## Browser access

The server always allows its own origin. For the CLI this is the bound HTTP listener. An embedded server can supply a public origin instead. Neither uses the request’s `Host` header. For another browser origin, add its exact address before the first request.

```sh
lsond add-origin /var/lib/lsond/state family https://vault.example
```

An origin is the exact canonical spelling of its scheme, host and optional port, with no path or trailing slash. HTTPS origins are accepted; HTTP is accepted only for `127.0.0.1` and `[::1]`. Other origins are refused. Requests without `Origin`, such as ordinary Git, still require a key. The server serves one branch, `main`, and accepts one linear fast-forward update per upload. The body limit is 4 GiB; new objects are limited to 2 million and 64 GiB unpacked. An upload with a lost reply may have moved `main`; read it before retrying. The operator can see all content of a plain user vault. An encrypted vault still exposes its Git metadata and encrypted file sizes.

### Revoke browser access

Remove an allowed origin when the site must no longer connect:

```sh
lsond remove-origin /var/lib/lsond/state family https://vault.example
```

This removes the registration. It cannot revoke the server’s own origin. Device keys remain valid. Use `lsond revoke-key STATE KEY_ID` to revoke the key independently.

## State and maintenance

The state folder contains the control vault, user repositories and hooks. Keep it private, back it up, and run only one `lsond serve` for that folder. The server also takes a file lock to refuse a second instance. After handing the upload result to the HTTP task, `lsond` checks whether to repack under the vault lock; maintenance can start while the reply is being sent. It leaves `main` loose. A failed upload or maintenance job keeps the vault locked until its Git process group has exited. Other vaults remain available.

Maintenance starts at 50 eligible packs or when a sample suggests about 6,700 loose objects. Uploads to that vault wait during repacking, including full checksum checks of old packs. Git uses one packing thread with a 256 MiB delta window. Maintenance checks for space for a second copy plus 1 GiB, verifies and flushes the replacement, then removes covered packs and duplicate loose objects. Reserve `objects/lsond-stage`, `objects/pack/tmp_*` and `objects/pack/*.lsond-retire` for recovery. The next maintenance check cleans interrupted work. Keep enough free space for concurrent vaults. A maintenance failure goes to the log and delays another attempt for that vault by an hour while the server runs. Multi-pack indexes prevent maintenance. Packs marked `.keep` or `.promisor` are left in place.

Do not run `git gc` or `git pack-refs` on `control.git`. If Git packs the main ref, each request reopens the control vault until the next key, origin or vault change.

## Monitor and restart

Capture stderr. Expect `lsond listening on` after startup. Configure a service manager to restart on failure with backoff and a retry limit. If startup keeps failing, check the state path, permissions, Git version and whether another process still holds the lock. Never start a second writer or remove a live lock.

- Alert on `lsond control`, `lsond cleanup`, `lsond maintenance` and `lsond request body NAME: Full`. Check disk space, quota, permissions and repository integrity. Track repeated 5xx responses at the proxy.
- Alert on repeated `download failed` lines. A stream can fail after HTTP 200, so the proxy may report success.
- A five-second wait for a Git process group is logged once. After a minute, alert on `still blocked by Git process group`. Check the reported PID group and storage for stuck I/O. The server checks every five seconds until the group exits, then cleans up and releases the vault. Other vaults remain available.

## Back up and restore

After each change to vaults, keys or origins, save `lsond list STATE` in a private location outside `STATE`. Keep dated copies. Stop proxy traffic, administration and the service before copying. Wait for all Git workers to exit. As the service user, use a private backup volume and a new destination each time. Run these commands from the source checkout. The [inventory script](inventory.sh) checks each listed repository and records its Git format and main commit or empty state.

```sh
umask 077
state=/var/lib/lsond/state
backup=/mnt/backup/lsond-001
mkdir "$backup" &&
  lsond version > "$backup/version" &&
  sh crates/lsond/inventory.sh "$state" > "$backup/inventory" &&
  cp -Rp "$state" "$backup/state"
```

Keep the matching binary and protect the backup like live data. Restore as the service user in a new private directory with the matching version. Root-owned folders prevent the service from opening the vaults. Stop on any error.

```sh
restored=$(mktemp -d /var/lib/lsond/restore.XXXXXXXX) || exit 1
cp -Rp "$backup/state" "$restored/state" || exit 1
sh crates/lsond/inventory.sh "$restored/state" > "$restored/inventory" || exit 1
diff "$backup/inventory" "$restored/inventory" || exit 1
```

Do not switch if any repository is missing or its format or main commit differs.

**A restore can reactivate revoked keys and removed origins.** Compare with the latest independent inventory before reopening the proxy. Revoke those keys again, remove withdrawn origins and issue replacements for missing keys. Verify vault names and formats. Run `lsond serve "$restored/state" 127.0.0.1:8081` in isolation and check a known client read and a revoked device refusal. Stop the test server. Use the complete restored state only for data loss or damage. Preserve the current state separately and account for uploads since the backup before switching.

## Upgrade and downgrade

You can upgrade apps and `lsond` separately. They use standard Git over HTTP. The server handles Git objects without interpreting the app’s vault data. An app that does not recognize the vault format refuses to open it and leaves the data unchanged.

Check the package and control schema versions with `lsond version` and read the release notes. Releases with the same control schema can use the same state. Schema changes must be called out in release notes. Stop the service before replacing the binary because hooks use its path. Back up first and keep the previous binary. Avoid adding vaults until you accept the upgrade. A populated repository cannot be registered again with `add-vault`.

To roll back, stop traffic and the service, preserve the current inventory and state, and run the previous binary on the **current state**. If it cannot read the new control schema, restore only `control.git` from the matching backup while stopped. Leave `repos/` intact so uploads survive. Follow the access checks above before reopening the proxy. If the inventory cannot be reconciled, keep traffic off and return to the newer binary and preserved state.

## Roll back an unreadable vault

A key holder can push a linear commit that a LSON DB client cannot read. If that blocks all clients, stop `lsond`, exclude other writers, identify the last verified good commit and the current bad commit, then move only that vault's `main` back with `git -C STATE/repos/NAME.git update-ref refs/heads/main GOOD BAD`. Check both commit IDs and the restored client read before restarting `lsond`. Maintenance retains unreachable objects, so rollback leaves the old commit on disk.
