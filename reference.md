# LSON DB reference

Detailed storage, sync and recovery rules. Start with the [README](README.md) and [scenarios](examples.md). See the [lsond operator guide](crates/lsond/README.md) for hosting.

## How it fits into an app

A desktop app embeds the library and chooses a local path. Back up with `(umask 077; git clone --bare --no-hardlinks books.git backup.git)` so a plain copy stays private, or use the optional [remote feature](#back-up-to-a-git-host). The host repository must use the vault's object format, SHA-256 or SHA-1. Choose SHA-256 when integrity matters; plain vaults rely on Git object hashes and manifest digests, not authentication. Choose the host repository's format when creating it; the format cannot change later.

If another process saved first, `save` returns `Conflict`. Keep the original vault open and read its `changes()`, which reports net whole-row puts and deletions even after partial updates. Open the latest vault separately, compare each changed whole row with the latest row, and resolve differences before applying only the edits you choose. Replaying all puts can overwrite the other writer's fields. A clean `save` still checks for a competing head; saving a pending schema upgrade can make a commit with no net row edits. Close all apps using the vault before running `git gc`, `git fetch`, `git pull` or another Git write on its repository. Do not use `git merge` for vault sync; use the [library's fetch and merge flow](#merge-after-a-push-conflict).

## Recover a save with an unknown result

After `save` returns `Io`, pause further edits and keep the original handle open. The app must retain a usable handle at every step. Note the original `head()` before the call and compare it with that same handle's `head()` after the error.

1. If the original head advanced, the version landed but its last flush failed. Retry `save` on that original handle. Keep it if the retry succeeds. On `Conflict`, keep the original open, reopen separately and compare both live views as in step 4. For other retry errors, keep the original and try recovery again later.
2. If its head did not advance, open the same path a second time without dropping the original. If reopening fails, keep the original and retry later.
3. Compare the original handle's head with the reopened handle's head. If they match, the attempted save did not land. Drop the reopened handle and retry `save` on the original. Keep that handle on success. A `Conflict` means the disk moved during this retry: reopen again and do the full comparison in step 4, or retain the original and retry recovery later.
4. If the heads differ, compare **all rows of both live views** across every collection, including rows present on only one side. In a single-writer app, apply the original view's differing rows and deletions as one batch on the reopened vault. If another program may have saved, ask the user which version of each difference to keep. Do not rely on `changes()`: an edit back to its original value or an added then deleted row can make it empty while disk contains the intermediate version.
5. Save the reopened vault. Keep the original open if comparison, apply or save fails; after `Conflict`, start again from a new open and a full comparison. Only after the reopened save succeeds should the app drop the original and continue editing through the reopened handle.

The [executable recovery cases](examples/save_unknown.rs) test both winning-handle paths and a further edit through the retained handle.

## Compact a local vault

Close all handles to the vault in every process. At startup, call `Vault::compact(path)?` on a worker thread before opening the vault, only if no other process has it open. In a test with 100,000 encrypted rows, 1,000 saves added about 0.1 GB before compaction. The call runs locally without a password, a schema or the Git command. It takes the save lock, but cannot detect open readers.

Compaction packs Git objects together and stores differences between versions. It keeps branches, tags, commit IDs and history, including deleted rows and data under old passwords. It cannot securely erase data. Both copies coexist until the new pack is verified and flushed. You may need more free space than the current vault occupies, and a vault already packed by Git can grow.

- `Ok` also covers a vault that needs no work. In that case no object is checked. Protected packs, unindexed packs and damaged objects outside the main history can remain.
- After an interruption, `Busy` or `Io`, close other users of the vault, resolve the storage problem and retry. On Windows, another program can prevent file deletion and the filesystem must preserve the order of directory changes across a power loss.
- If another handle reports `Damaged` during `open`, `push` or `fetch` while compaction runs, let compaction finish, wait one second and retry once before diagnosing corruption.
- If `compact` itself returns `Damaged`, verification failed. Check the vault and restore missing or corrupt objects from a trusted backup before retrying.
- `Limits` covers an oversized object in the main history or more than 2 million distinct objects or 64 GiB unpacked across the vault. `NotFound` and `Unsupported` have the same meaning as on open. The vault must have its own object store.

## Back up to a Git host

Enable the optional `remote` feature on desktop. Use an empty, private Git repository with the same object format as the vault. The host must support Git smart HTTPS and HTTP Basic authentication with the access key as the password. `Remote::new(url, key)` uses `x-access-token` as the user name. For hosts that require a specific name, use `Remote::with_user(url, Some("ana"), key)`. The name must contain 1–255 UTF-8 bytes without colons or control characters. Keep credentials out of the URL. Use the final HTTPS URL. Redirects are never followed. HTTP is allowed only for literal `127.0.0.1` and `[::1]` during development. Only those two loopback addresses bypass proxy settings. A proxy that intercepts TLS using a certificate your system trusts can see the access key.

The compiled [GitHub backup](examples/github_check.rs) and [two-device sync](examples/sync.rs) examples show the calls in context.

Plain vault content and access keys rely on TLS in transit; have your proxy offer the hybrid post-quantum group X25519MLKEM768 (negotiation is best effort), and prefer encrypted vaults for long-lived data.

- Run both calls on a worker thread. Connections and idle download reads time out after 30 seconds. A push can block for up to an hour waiting for the upload and reply. It sends this handle's saved history, excluding unsaved edits. Compare the returned commit with `head()` to detect a newer local save. If the reply is lost, retry the same push. An identical remote head succeeds without another upload. A diverging or newer remote head returns `Conflict`. Fetch and review the changes before merging. For unrelated histories, download to a separate path to compare both copies.
- Download checks the single-parent history, indexes the pack in place and verifies the latest vault before installing it. A host can still serve an old copy. Use an unused path under an existing private folder. After an I/O error, check whether the vault was installed.
- Allow space for the pack and its index. One download permits 4 GiB received, 64 GiB of reconstructed objects in total and two million objects. The advertised ref list and other non-pack replies are limited to 1 MiB each. Indexing a hostile pack can use about 670 MiB of memory. Killing the process can leave a `.vault-*` staging directory containing up to 4 GiB of pack data plus the index. For larger trusted backups, use `(umask 077; git clone --bare --no-hardlinks --branch main URL DEST)` and then `Vault::open`.
- Keep access keys in the system keychain. The vault never stores the access key, user name or URL. It wipes its own key buffers when dropped. The caller, transport and TLS library may hold other copies. Plain vaults rely on TLS in transit and are readable by the host. Encrypted vaults still expose metadata and history.

### Interrupted transfers

On native platforms, share an `Arc<Remote>` with the worker and call `remote.cancel()` from another thread to stop all transfers using it. Use a fresh `Remote` for retries. Cancellation interrupts network waits. An active file operation, password check or verification of a large vault may need to finish. A completed transfer still succeeds.

A cancelled call returns `VaultError::Io(ErrorKind::Interrupted)`. Fetch leaves local edits and any pending merge intact. Download discards its staging folder unless installation has already started, in which case installation runs to completion. The host may have accepted a push before cancellation. You can keep saving locally. Retry the push to send any newer saves. If the histories diverge, fetch and merge first.

Keep the parent directory private. Download and fetch reserve sibling folders named `.vault-<SHA-256 of the destination name>-<random>` for temporary data. Before a download or during `Vault::compact`, the library tries to remove abandoned transfers for that exact name. It skips active transfers, including pending merges. Opening a vault does no cleanup. Compaction also removes interrupted fetch copies from the vault under its save lock.

A leftover can remain if you rename the vault or never retry a download to the same name. Older temporary folders have no destination identifier. Only remove a folder manually if you know it is temporary and all apps using that parent directory are closed.

### Merge after a push conflict

Call `vault.fetch(&remote, &[])?` on a worker thread. Check the destination first. When requesting a pack, fetch sends a sample of saved commit IDs, including unpushed ones, so the host can skip shared history. Even a wrong host can learn which commits you hold and roughly how long your history is. Each incoming version can keep up to 4 GiB plus its index in a private `.vault-*` folder beside the vault. Drop unused comparisons. A merged version stays staged until save or discard. Allow space for another copy during save. A killed process may leave staging folders behind. Fetch verifies the new history and opens the common base and host tip with your schema. It does not check older objects for damage. With more than 4,096 unpushed saves, the host may need to send its full history, subject to the same download limits. Intermediate commits need no password. Fetch changes no rows. Use deterministic `change_rows` callbacks that produce the same result on every device.

- `None` means the host has nothing new. `Unrelated` means no shared history, or that the host diverged from a version already merged in memory. Check the destination. Before discarding a merge to fetch again, preserve any local edits.
- On `Password`, the host tip or common base may need another password, or a manifest may have been altered. Ask for the other password and retry with `&[&entered]`. If both devices changed passwords, the host and the common base can need different passwords. Supply both together. The vault tries keys it already holds first.
- With `Some(incoming)`, show `incoming.changes()` and `incoming.conflicts()`. Each conflict contains the base, local and remote row. A missing base means both devices added the same ID. A missing local or remote row means that side deleted it. If `retired_password()` is true, the local key changed since the base. Review **all** incoming changes, including those made using the old password.
- `incoming.view()` borrows the complete host snapshot at fetch time. For example, if you deleted an account and a new transaction on the host still needs it, read the unchanged account here and include it in the merge as a put.
- Pass `vault.merge(&incoming, edits)?` one whole-row put or delete for every conflict, even to keep your version. Other incoming changes apply automatically unless overridden with a put or delete. You can include extra edits to repair references. A missing choice or partial update to an incoming row returns `Unresolved`. You can retry after correcting choices or invalid rows. On `Stale`, fetch again. A failed merge applies nothing.

Two devices can give different rows the same unique name even when there are no row conflicts. Preview the batch on the view from the fetch revision. Call `broken` only if a reference or uniqueness check fails.

```rust
let edits = incoming.edits(choices.clone())?;
match view.with(edits.clone()) {
    Ok(preview) => {
        // Show the preview before accepting the changes.
        vault.merge(&incoming, choices)?;
    }
    Err(Error::Reference | Error::Unique) => {
        let problems = view.broken(edits)?;
        // Ask the user how to repair the listed rows.
    }
    Err(error) => return Err(error.into()),
}
```

Look up the rows by ID and add repairs to your choices. If a row already has a choice, replace it so its ID appears only once. Keep row values out of logs. After each repair, check again until the list is empty, however short the last list was. Fetch again after `Stale`.

Merge updates memory only. Until you save, `head()` stays unchanged and `push()` sends only the last local save. `vault.changes()` shows the net difference between live rows and that save, including merged rows. A merge can need saving even with no row differences. Discard drops the merge and restores the saved key. A second fetch compares against the merged host version.

Call `save()`, then `push()`. The save advances to the host commit if rows, key and schema match. Otherwise it writes one child of that commit. Unpushed local saves leave the branch and Git may eventually remove them. Their surviving edits are in the merged result. If the host moved again, repeat the process.

A published password change wins. If only this device changed the password, saving keeps it and encrypts every incoming row again. `changes_password()` compares the next key envelope with the last local save, even when two devices chose identical password text. After merging, use `vault.has_password(candidate)` to identify the password the next save will use. Discarding the merge restores the saved password. Update the keychain only after the save succeeds. To change passwords, fetch and merge first, then change and push promptly. With a pending merge, `change_password` rejects both the saved and proposed passwords and writes the chosen new key on top of the host commit.

### Check the remote feature

Install a C compiler for rustls's AWS-LC provider. Use the standard build tools on Linux, Xcode Command Line Tools on macOS, or MSVC with the Windows SDK on Windows. Windows ARM64 also needs `clang-cl`. The Linux TLS test also uses Python 3 and the OpenSSL command. Run `just features=remote check test build`. The tests use local servers.

For the optional live GitHub check, follow the [backup setup and run instructions](examples.md#back-up-to-github).

## Change a password

When no merge is pending, ask for the current password and check it with `vault.has_password(candidate)`. It checks the exact password bytes against the key on this handle. It returns false for a plain vault or an invalid password. It runs Argon2id in memory (64 MiB), so call it on a worker. It uses no disk or network and cannot confirm a browser upload after a lost reply.

An unlocked handle alone can call `vault.change_password(new_password)?`, so the app must authorize the change. It accepts 1 to 1,024 bytes and rejects the current password. It cannot detect reuse of an earlier password. A plain vault returns `AccessMismatch`. To encrypt plain data, copy its rows to a new encrypted vault.

The call saves all pending edits and schema upgrades in one commit, even for an empty vault. It generates a new data key and encrypts every row again. Allow time and space for a full save. Edits made after the snapshot stay unsaved. On success, the same handle uses the new key.

**Warn the user before confirming.** The old password still opens earlier versions, including history on this device, the host and backups. To remove that history, [start a fresh vault](examples.md#start-a-fresh-vault), verify its new repository and then delete the old copies. An old password can also open a backup from before the change. A successful open cannot prove freshness.

After device theft, revoke its access to the Git host first. With the old password and host access, someone could publish forged edits or change the password first. If that happens, ask the host operator to restore a trusted version or back up your trusted local vault to a new empty repository.

### Recover from an interrupted password change

Record `head()` before calling. On `Conflict`, keep both versions and compare them. The other writer may have changed the password. After a crash, try the new password and then the old one. A failed change can leave unreferenced encrypted objects for Git garbage collection.

After `Io`, keep the original handle open and pause further edits.

1. If its head advanced, the change landed but the last flush failed. Retry `save()` on that handle. If that retry returns `Conflict`, open the vault separately and compare both live views as in step 4, even if the original head later changes again.
2. Otherwise open the vault separately with the new password, then try the old password if needed. If neither works, keep the original handle and retry opening later.
3. If both heads match, close the second handle and retry `change_password` on the original. A plain save would keep the old password.
4. If they differ, compare **both live views** across all collections. An edit that returned a row to its original value during the call can leave `changes()` empty. If yours is the only writer, apply the original view's differing rows and deletions as a batch on the reopened vault. Otherwise let the user choose.
5. Save the reopened vault before closing the original. If only the old password worked, change the password on the reopened vault too.

## Use a vault in a browser

Enable `remote`, build for `wasm32-unknown-unknown` and use `wasm-bindgen --target web`. Run the app in a Web Worker so password hashing and decoding leave the page responsive. Serve the generated snippets alongside the module. For debug builds, set `opt-level = 3` under `[profile.dev.package.zlib-rs]` in the workspace manifest to remove unused C allocator references.

Use a trusted page and an HTTPS Git host that allows the page's origin, such as `lsond` with `add-origin`. Give each device its own access key. Keep the password, key and unlocked data in the worker. The page must still be trusted. JavaScript copies of secrets cannot be reliably wiped. Browser requests omit cookies and referrers. Redirects, blocked origins and network failures can all appear as `Io`.

```rust
let remote = Remote::new(&url, &access_key)?;
let vault = RemoteVault::open(remote, schema, Options::password(password)).await?;
vault.db().apply(vault.db().view().revision(), edits)?;
let confirmed = vault.save().await?;
```

- Use `RemoteVault::create` with the same arguments for an empty repository. Another creator can win (`Exists`). After a lost reply, try opening first. If the branch is still empty (`NotFound`), retry creation.
- Open downloads the latest snapshot. Save uploads the edits present when it starts. You can keep editing. Before closing the page, warn if `has_changes()` is true or a save is still unconfirmed, including when no reply arrived. Track save confirmation separately. `has_changes()` checks only row edits and can return false while an upload is pending. It gives the same answer as `!changes().is_empty()` without copying rows. Closing the page loses all in-memory state.
- If a save reply is lost, retry `save()` on the same handle. It checks the remote head, resends the exact commit if needed and saves later edits separately. Until confirmed, `changes()` includes differences from both the last save and the submitted rows. On `Conflict`, keep the handle and call `vault.fetch(&[]).await?`. A verified history can settle the upload even if a newer commit needs another password.
- Fetch returns `None` if the host has no newer version. Otherwise review the returned `Incoming` and call `vault.merge(&incoming, edits)?` with one resolution per conflict. Save to confirm the merged version. If `retired_password()` is true, show every incoming change for review, including all of `incoming.changes()`. If you get `Stale`, fetch again. During fetch, save or password change, you can edit rows, but another operation on the handle returns `Busy`.
- Use `vault.change_password(new_password).await?` to save and rotate together. After `Io`, retry **that call with the same password on the same handle**. Repeat on `Io`. Only replace the stored password after `Ok` or `Password` on this direct retry. A first-call `Password` can mean invalid input. If the retry returns `Password` and `changes()` has edits, call `save()`. Save alone cannot tell you whether the password changed. After a reload, try opening with the new password first, then the old one.
- On a rotation conflict, fetch and inspect `changes_password()` before merging. If another device rotated, pass its password to `fetch(&[password])`. A host can report a save it dropped. Only a later open shows what it kept.
- `discard()` restores the last confirmed rows and forgets the upload. A delayed request can still land. Neither save nor discard overwrites a newer remote commit.
- Fetch downloads the history since the last shared version. If that exceeds `Limits`, opening the latest snapshot may still work. Keep the original handle, open a second one and review your `changes()` against its rows before applying them there. If a proxy repeatedly blocks an upload, raise its body limit or use the second handle to save smaller groups of edits. Check for late arrivals before saving. Keep the original until the result is confirmed.
- Browser limits are 256 MiB per pack in either direction, 64 MiB per object, 500,000 objects, 4 GiB total unpacked and 768 MB estimated row and index memory per version. Smaller caller limits still apply. A large desktop vault can return `Limits` in the browser. A full pack can take over 700 MB including JavaScript and WASM copies and decoding buffers. Delta chains stop at 256 levels. Downloads time out after 30 seconds without data or 10 minutes total. Uploads time out after one hour. Set any reverse proxy body limit high enough for the pack and allow the origin on error responses so the browser can recognize HTTP 413. Running out of browser memory can terminate the worker.

### Test in Chromium

On Linux or macOS, follow [Build this repository](README.md#build-this-repository) for Rust, rustfmt, Clippy and the WASM target. Install the C compiler listed in [Check the remote feature](#check-the-remote-feature). Make sure Git 2.39 or newer is on `PATH`. Install Node.js, npm and the wasm-bindgen CLI matching [the lockfile](Cargo.lock).

Run `npm ci --ignore-scripts --prefix tests/browser`, then `tests/browser/node_modules/.bin/playwright install chromium` and `just test-browser`.

If Playwright cannot find Chrome, point `CHROME` to an installed browser, for example `CHROME=/usr/bin/chromium just test-browser` on Linux or `CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" just test-browser` on macOS.

The recipe builds its own `lsond` and runs it on loopback with synthetic data. Keep the browser sandbox enabled and at least 1 GiB free on the temporary volume. `lsond` returns HTTP 507 for low space or disk or quota exhaustion while receiving or expanding a request body. The browser reports this as `Io`. HTTP 413 means the body exceeded a size limit.

## Unique fields

Use `.unique("name")` on a top-level text, date, decimal or reference field. It supplies the index for `where_eq` and counts toward the 16-index limit. Values compare byte for byte, so `Cash` and `cash` differ, as do `1.5` and `1.50`. Multiple rows may have `null`. The final batch must satisfy the rule, so two rows can swap names in one edit.

`view.broken(edits)` reports missing references first, then duplicate groups by collection, field and row IDs. It can scan all rows with references and every unique index. It lists a missing target once per referring row. Each reference counts as one ID toward the limit, even though it also names the missing target. Each call reports up to 1,000 row IDs and stops before a group that would exceed the limit. Only a first group larger than 1,000 is cut short. Other validation errors match `view.with(edits)`.

In a schema change, `.unique("name")` upgrades a plain index. Use `.drop_unique("name").index("name")` to keep a plain index when removing the rule. Every upgrade step checks the data, even if a later step drops the rule. If duplicates prevent opening, open with the latest working schema. It lacks the new rule, so `broken` cannot find those duplicates. Read the rows and group them by the field in your app. Likewise, check targets yourself if a text field becomes a reference. Repair the rows, save and retry the upgrade. For a remote copy, download it into a separate folder and push the repair, or open and save it directly with `RemoteVault` in the browser.

## References inside records

Use `Type::reference("accounts")` for the ID of an existing account. A reference can appear inside an object or a list. For example, each movement here needs an account.

```rust
use lsondb::Type;
let movements = Type::array(
    Type::closed_object().required("account", Type::reference("accounts")),
);
```

The database checks the final state of a batch. You can add a movement and its account together in either order. To delete an account, remove or redirect every reference to it in the same batch or earlier. An optional reference can hold `null`. Each non-null reference adds 80 bytes to the memory estimate.

When upgrading a schema, `rename_model` redirects references at any depth. Changing a target otherwise requires `change_rows`. Each version must satisfy its own rules. During a merge, the common ancestor is only used for comparison. Its rows must pass type checks, but missing targets there do not prevent merging two valid versions.

## Keep your data safe

- Avoid rewriting vault history with Git or running `git merge` on its repository. The selected commit is checked and a merge at its tip is refused; open does not inspect every ancestor. Changing a recorded parent breaks encrypted parent authentication. An amendment that changes only the tip message can preserve that parent, but is still a history rewrite. For device sync, use the [library's fetch and merge flow](#merge-after-a-push-conflict).
- Keep every released schema version in your app's code. Add a new version rather than changing an old one. The fingerprint covers model names, fields, types, indexes, references, migration names, and which collections have row callbacks. It does not cover callback code or behavior; keep released callbacks stable too.
- Rename a collection or field with `rename_model` or `rename_field`. Dropping it and adding a new one loses its values at the next save.

## Open file format

Each commit on `main` contains a readable `manifest.json` and up to 256 JSON Lines parts per collection. A row is stored in `<collection>/xx.jsonl`, where `xx` is two lowercase hex digits: the first byte of the SHA-256 of its UTF-8 ID. Empty collections have no folder. The manifest lists every collection with one digest each, even empty ones. It also holds the vault's visible schema version and fingerprint. Password mode authenticates the manifest; it does not hide it.

Plain parts contain one complete JSON document per line. Encrypted parts expose each row's ID and seal the complete document, including its ID, inside `body`. Use random IDs. Encryption does not prove that a backup is the newest copy.

In a working copy of a plain vault with a nonempty `books` collection, rebuild it in ID order with jq 1.7 or later. Change the `--arg key` value to the collection's primary key name. Sorting inspects parsed IDs but emits the original lines, preserving their JSON number and string bytes:

```sh
cat books/*.jsonl | jq -Rrs --arg key 'id' 'split("\n") | map(select(length > 0)) | sort_by(fromjson[$key])[]'
```

## Where a vault can live

The default database policy permits one million rows and 64 MiB per collected result, with a 256 MiB encoded database cap, 1 MiB per document and a 1.5 GB estimated-memory cap. The estimate accounts for text, object fields, list capacity, rows and indexes; `Limits::max_memory_bytes` can set it lower. One million sample flat transaction rows with one index and 1,000 shared account values fit, while sufficiently large nested-object vaults are refused. At the default limits, an open vault needs up to about 1.5 GB. Changing or upgrading all rows at once can need about twice that. A fresh Linux ARM64 open of the largest admitted nested-object test vault used 1,395,532 KiB peak RSS. Smaller devices should choose lower limits and test representative data. Passwords are raw UTF-8 bytes with no normalization, so the app must decide which characters and spellings users may enter.

On macOS and Linux, `create` makes a new vault folder under an existing private parent; `open` requires a folder owned by the current user. Both set the vault folder mode to `0700`. If that change cannot be made, opening fails. A vault on read-only media opens only if its folder is already owned by you and set to `0700`; a folder owned by another user is refused. Symbolic links and special files inside a vault are refused. On Windows, the library does not change permissions; keep the vault in your private profile folder.

On Windows, a save assumes that any read-only object file it reuses is already on disk. That covers files written by Git and files copied or unzipped from another system. Windows only flushes files open for writing. New objects, and writable ones left by an interrupted save, are flushed. If power fails right after such a copy, the vault may need to be restored from a backup.
