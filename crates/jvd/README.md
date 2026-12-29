# jvd

`jvd` serves JSON Vault repositories over Git smart HTTP. It is a separate AGPL-3.0 binary; the `json-vault` library remains MPL-2.0. Linux and macOS are supported.

## Install and start

Install Git and build from the repository root:

```sh
cargo build --locked --release -p jvd
install -m 0755 target/release/jvd /usr/local/bin/jvd
```

Run the server as a dedicated system user. Give that user an existing private parent directory; `init` creates the `STATE` child once:

```sh
jvd init /var/lib/jvd/state
jvd add-vault /var/lib/jvd/state family sha256
jvd issue-key /var/lib/jvd/state family laptop
jvd serve /var/lib/jvd/state 127.0.0.1:8080 /usr/bin/git
```

`issue-key` prints a key ID and the 256-bit key once. Give the key to that device through a private channel. The control vault stores only its SHA-256 hash, device label and vault name. Give each device, including each browser, its own key. Use `jvd revoke-key STATE KEY_ID` to stop it; the next request fails. `jvd list STATE` shows vaults, allowed origins and key IDs without keys. `add-vault` accepts `sha256` (default) or `sha1`. Choose the format before the first upload: Git cannot sync the two formats.

If `init` fails, move aside only the new `STATE` folder created by that attempt and rerun `init`. Preserve any existing state.

If `add-vault` fails or loses its reply, retry the same name and format. The server flushes the repository before listing it. A retry can adopt an unlisted, empty bare repository in the requested format with `HEAD` pointing to `main`. For a listed name it retries the control flush before reporting `vault already exists`. Check the format with `jvd list STATE`. Reserve `STATE/repos/.jvd-stage-*` for temporary directories. The next `add-vault` removes leftover staging directories.

If Git is elsewhere, pass its absolute path as the final argument to both `add-vault` and `serve`. Use a Git version that supports the chosen object format. Vault names start with a lowercase ASCII letter and contain only lowercase ASCII letters, digits and hyphens, at most 63 bytes. Device labels are 1 to 128 bytes.

Put a TLS reverse proxy in front of loopback port 8080. Forward the request path, query, method, `Authorization`, `Git-Protocol`, `Content-Type`, `Content-Encoding` and body without rewriting them. Do not log `Authorization` or request bodies. Only unencoded and gzip request bodies are accepted; inflated bodies have the same 4 GiB limit. Set the proxy request-body limit to allow the uploads you accept; use at least 4 GiB for the server's full range. A smaller proxy limit reduces the maximum upload. Make proxy-generated 413 replies include the allowed origin and `Vary: Origin`, using the same origin allowlist as `jvd`, so a browser can read the refusal. `jvd` also includes those headers on its own 413 for an allowed origin. Preserve the 60-second body idle limit and one-hour total body deadline. Limit connections per client address at the proxy. The server allows four active requests through reply completion and one waiting upload per vault. Downloads allow 60 seconds between output chunks; upload Git output has a 300-second limit. Place the state folder on a separate filesystem or enforce a quota so uploads cannot fill the control vault's disk. For systemd, set `MemoryMax=1G`, `TasksMax=128` and `LimitFSIZE=5G`; raise `LimitFSIZE` above the largest expected pack for vaults over 4 GiB. Keep the proxy and service limits aligned. Do not expose port 8080 directly. Git clients use `https://HOST/family.git` with any Basic user name and the device key as password. Keep the key out of command arguments and shell history; use a credential manager or private prompt.

For a browser origin, add its exact address before the first request:

```sh
jvd add-origin /var/lib/jvd/state family https://vault.example
jvd remove-origin /var/lib/jvd/state family https://vault.example
```

An origin is the exact canonical spelling of its scheme, host and optional port, with no path or trailing slash. HTTPS origins are accepted; HTTP is accepted only for `127.0.0.1` and `[::1]`. Other origins are refused. Requests without `Origin`, such as ordinary Git, still require a key. The server serves one branch, `main`, and accepts one linear fast-forward update per upload. The body limit is 4 GiB; new objects are limited to 2 million and 64 GiB unpacked. An upload with a lost reply may have moved `main`; read it before retrying. The operator can see all content of a plain user vault. An encrypted vault still exposes its Git metadata and encrypted file sizes.

The state folder contains the control vault, user repositories and hooks. Keep it private, back it up, and run only one `jvd serve` for that folder. The server also takes a file lock to refuse a second instance. After a successful upload, Git may run automatic maintenance under the vault lock.

A key holder can push a linear commit that a JSON Vault client cannot read. If that blocks all clients, stop `jvd`, exclude other writers, identify the last verified good commit and the current bad commit, then move only that vault's `main` back with `git -C STATE/repos/NAME.git update-ref refs/heads/main GOOD BAD`. Check both commit IDs and the restored client read before restarting `jvd`.

Run `rustup target add aarch64-apple-darwin` for the macOS compilation check in `just check`. Install Python 3 to run `just test-jvd` for the real Git client and HTTP checks. On Linux and macOS, `just check`, `just test` and `just build` include `jvd`.
