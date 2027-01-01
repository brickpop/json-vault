"""Exercise the published Git HTTP surface with an ordinary Git client."""

import base64
import gzip
import hashlib
import http.client
import json
import os
import pathlib
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request


BINARY = pathlib.Path(sys.argv[1]).resolve()
GIT = shutil.which("git")
assert GIT
ENV = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
       "GIT_TERMINAL_PROMPT": "0"}


def run(*args, ok=True, env=ENV):
    result = subprocess.run(args, env=env, capture_output=True, text=True, timeout=30)
    if ok and result.returncode:
        raise AssertionError(f"{args[0]} failed: {result.stderr}")
    return result


def git(folder, *args, ok=True):
    return run(GIT, "-C", str(folder), *args, ok=ok)


def commit(folder, text):
    (folder / "row").write_text(text)
    git(folder, "add", "row")
    git(folder, "-c", "commit.gpgsign=false", "commit", "-qm", text)


def request(url, key=None, origin=None, method="GET"):
    headers = {}
    if key:
        headers["Authorization"] = "Basic " + base64.b64encode(f"device:{key}".encode()).decode()
    if origin:
        headers["Origin"] = origin
    call = urllib.request.Request(url, headers=headers, method=method)
    try:
        with urllib.request.urlopen(call, timeout=10) as reply:
            return reply.status, dict(reply.headers), reply.read()
    except urllib.error.HTTPError as error:
        return error.code, dict(error.headers), error.read()


with tempfile.TemporaryDirectory(prefix="lsond-http-") as temporary:
    root = pathlib.Path(temporary)
    version = run(BINARY, "version").stdout
    crate = pathlib.Path(__file__).resolve().parents[1]
    package = next(line for line in (crate / "Cargo.toml").read_text().splitlines()
                   if line.startswith("version = ")).split('"')[1]
    assert version == f"lsond {package} (control schema 1)\n"
    state = root / "state"
    assert run(BINARY, "init", root / "failed-init", ok=False,
               env={**ENV, "LSOND_TEST_FAIL_INIT_SYNC": "1"}).returncode
    run(BINARY, "init", state)
    # Synchronous administration and hooks don't initialize a Tokio worker pool.
    sync_env = {**ENV, "TOKIO_WORKER_THREADS": "invalid"}
    run(BINARY, "list", state, env=sync_env)
    repos = state / "repos"
    control_ref = state / "control.git/refs/heads/main"
    before = control_ref.read_bytes()
    for format in ("sha256", "sha1"):
        refused = run(BINARY, "add-vault", state, "control", format, GIT, ok=False)
        assert refused.returncode and "reserved" in refused.stderr
        assert not (repos / "control.git").exists()
        assert control_ref.read_bytes() == before

    def bare(name):
        path = repos / (name + ".git")
        run(GIT, "init", "--bare", "--template=", "--initial-branch=main", "--object-format=sha1", path)
        return path

    old = root / "old-git"
    old.write_text("#!/bin/sh\necho 'git version 2.34.1'\n")
    old.chmod(0o700)
    for args in [("add-vault", state, "old", "sha1", old), ("serve", state, "127.0.0.1:0", old)]:
        refusal = run(BINARY, *args, ok=False)
        assert refusal.returncode and "Git 2.39 or newer required" in refusal.stderr
    apple = root / "apple-git"
    apple.write_text('#!/bin/sh\nif test "$1" = version; then echo "git version 2.39.5 (Apple Git-154)"; exit; fi\n'
                     + 'exec ' + shlex.quote(GIT) + ' "$@"\n')
    apple.chmod(0o700)
    run(BINARY, "add-vault", state, "apple", "sha1", apple)
    extras = bare("extras")
    (extras / "hooks").mkdir()
    assert run(BINARY, "add-vault", state, "extras", "sha1", GIT, ok=False).returncode
    assert (extras / "hooks").is_dir()
    (extras / "hooks").rmdir()
    (extras / "info").mkdir(exist_ok=True)
    (extras / "info/data").touch()
    assert run(BINARY, "add-vault", state, "extras", "sha1", GIT, ok=False).returncode
    (extras / "info/data").unlink()
    for folder in ("refs", "objects"):
        unexpected = extras / folder / "unexpected"
        unexpected.mkdir()
        assert run(BINARY, "add-vault", state, "extras", "sha1", GIT, ok=False).returncode
        unexpected.rmdir()
    run(BINARY, "add-vault", state, "extras", "sha1", GIT)
    wrong = bare("wrong")
    git(wrong, "symbolic-ref", "HEAD", "refs/heads/master")
    assert run(BINARY, "add-vault", state, "wrong", "sha1", GIT, ok=False).returncode
    assert git(wrong, "symbolic-ref", "HEAD").stdout.strip() == "refs/heads/master"
    assert "vault wrong sha1\n" not in run(BINARY, "list", state).stdout
    empty = bare("empty")
    pin = empty.stat().st_ino
    assert run(BINARY, "add-vault", state, "empty", "sha256", GIT, ok=False).returncode
    (repos / "alias.git").symlink_to(empty)
    assert run(BINARY, "add-vault", state, "alias", "sha1", GIT, ok=False).returncode
    (repos / "alias.git").unlink()
    run(BINARY, "add-vault", state, "empty", "sha1", GIT)
    assert empty.stat().st_ino == pin
    assert "barrier failed" in run(BINARY, "add-vault", state, "empty", "sha1", GIT,
        env={**ENV, "LSOND_TEST_FAIL_BARRIER": "1"}, ok=False).stderr
    assert "vault already exists" in run(BINARY, "add-vault", state, "empty", "sha1", GIT,
                                          ok=False).stderr
    orphan = bare("orphan")
    blob = git(orphan, "hash-object", "-w", "HEAD").stdout.strip()
    assert run(BINARY, "add-vault", state, "orphan", "sha1", GIT, ok=False).returncode
    assert git(orphan, "cat-file", "-t", blob).stdout.strip() == "blob"
    tagged = bare("tagged")
    (tagged / "refs/tags/first").write_text(blob + "\n")
    assert run(BINARY, "add-vault", state, "tagged", "sha1", GIT, ok=False).returncode
    assert (tagged / "refs/tags/first").read_text().strip() == blob
    (tagged / "refs/tags/first").unlink()
    assert run(BINARY, "add-vault", state, "staged", "sha256", GIT, ok=False,
               env={**ENV, "LSOND_TEST_FAIL_STAGE_SYNC": "1"}).returncode
    assert not (repos / "staged.git").exists()
    assert "vault staged sha256\n" not in run(BINARY, "list", state).stdout
    run(BINARY, "add-vault", state, "staged", "sha256", GIT)
    assert run(BINARY, "add-vault", state, "barrier", "sha1", GIT, ok=False,
               env={**ENV, "LSOND_TEST_FAIL_REPO_SYNC": "1"}).returncode
    assert "vault barrier sha1\n" not in run(BINARY, "list", state).stdout
    barrier = repos / "barrier.git"
    assert barrier.is_dir()
    pin = barrier.stat().st_ino
    run(BINARY, "add-vault", state, "barrier", "sha1", GIT)
    assert barrier.stat().st_ino == pin
    assert "vault barrier sha1\n" in run(BINARY, "list", state).stdout
    interrupted = root / "interrupted"
    interrupted.write_text('#!/bin/sh\nif test "$1" = version; then echo "git version 2.39.0"; exit; fi\nfor path in "$@"; do :; done\n/bin/mkdir -p "$path"\nexit 1\n')
    interrupted.chmod(0o700)
    assert run(BINARY, "add-vault", state, "retry", "sha256", interrupted, ok=False).returncode
    assert not (state / "repos" / "retry.git").exists()
    run(BINARY, "add-vault", state, "retry", "sha256", GIT)
    assert "vault retry sha256\n" in run(BINARY, "list", state).stdout
    assert run(BINARY, "add-vault", state, "failed", "sha256", GIT,
               env={**ENV, "LSOND_TEST_FAIL_CONTROL": "1"}, ok=False).returncode
    assert (state / "repos" / "failed.git").is_dir()
    assert "vault failed sha256\n" not in run(BINARY, "list", state).stdout
    run(BINARY, "add-vault", state, "failed", "sha256", GIT)
    assert "vault failed sha256\n" in run(BINARY, "list", state).stdout
    failure = run(BINARY, "add-vault", state, "visible", "sha256", GIT, ok=False,
                  env={**ENV, "LSOND_TEST_FAIL_CONTROL_FINAL": "1", "LSOND_TEST_FAIL_BARRIER": "1"})
    assert failure.returncode and "barrier failed" in failure.stderr
    assert "vault visible sha256\n" in run(BINARY, "list", state).stdout
    retry = run(BINARY, "add-vault", state, "visible", "sha256", GIT, ok=False)
    assert retry.returncode and "vault already exists" in retry.stderr
    run(BINARY, "add-vault", state, "uncertain", "sha256", GIT,
        env={**ENV, "LSOND_TEST_FAIL_CONTROL_FINAL": "1"})
    assert "vault uncertain sha256\n" in run(BINARY, "list", state).stdout
    run(BINARY, "add-vault", state, "alpha", "sha256", GIT)
    run(BINARY, "add-vault", state, "beta", "sha1", GIT)
    run(BINARY, "add-vault", state, "pack-test", "sha256", GIT)
    run(BINARY, "add-vault", state, "pack-gzip", "sha256", GIT)
    first = run(BINARY, "issue-key", state, "alpha", "first-device").stdout.split()
    second = run(BINARY, "issue-key", state, "beta", "other-device").stdout.split()
    pack_key = run(BINARY, "issue-key", state, "pack-test", "pack-device").stdout.split()[1]
    gzip_key = run(BINARY, "issue-key", state, "pack-gzip", "gzip-device").stdout.split()[1]
    assert len(first) == len(second) == 2
    keys = [first[1], second[1], pack_key, gzip_key]
    access_paths = git(state / "control.git", "ls-tree", "-r", "--name-only", "main").stdout.splitlines()
    access_rows = [json.loads(line)
                   for path in access_paths if path.startswith("access/")
                   for line in git(state / "control.git", "show", f"main:{path}").stdout.splitlines()]
    saved = next(row for row in access_rows if row["id"] == first[0])
    expected_hash = hashlib.sha256(base64.urlsafe_b64decode(first[1] + "=")).hexdigest()
    assert saved["hash"] == expected_hash and first[1] not in json.dumps(saved)
    run(BINARY, "add-origin", state, "alpha", "https://app.example")
    run(BINARY, "add-origin", state, "alpha", "http://127.0.0.1:8123")
    run(BINARY, "remove-origin", state, "alpha", "http://127.0.0.1:8123")
    run(BINARY, "add-origin", state, "alpha", "http://[::1]:8123")
    run(BINARY, "remove-origin", state, "alpha", "http://[::1]:8123")
    listed = run(BINARY, "list", state).stdout
    assert f"key {first[0]} alpha first-device\n" in listed and first[1] not in listed

    port = socket.socket()
    port.bind(("127.0.0.1", 0))
    address = f"127.0.0.1:{port.getsockname()[1]}"
    port.close()
    log = (root / "server.log").open("w+")

    def start(extra=None, executable=GIT, folder=state):
        offset = os.fstat(log.fileno()).st_size
        process = subprocess.Popen([BINARY, "serve", folder, address, executable],
                                   env={**ENV, **(extra or {})}, stdout=log, stderr=log,
                                   start_new_session=True)
        deadline = time.monotonic() + 10
        while process.poll() is None and time.monotonic() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", int(address.split(":")[1])), .1):
                    return process
            except OSError:
                time.sleep(.02)
        if process.poll() is None:
            reason = "did not listen within 10 seconds"
            # The version probe may still be running in the server's group.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=10)
        else:
            reason = f"exited before listening (status {process.returncode})"
        end = os.fstat(log.fileno()).st_size
        output = os.pread(log.fileno(), 2000, max(offset, end - 2000)).decode(errors="replace")
        raise AssertionError(f"lsond {reason} using {executable}: {output or 'no server output'}")

    def wait_marker(path, process):
        for _ in range(500):
            if path.exists():
                return
            if process.poll() is not None:
                raise AssertionError("upload ended before server pause")
            time.sleep(.02)
        raise AssertionError("server pause not reached")

    def push_async(folder, remote):
        return subprocess.Popen([GIT, "-C", str(folder), "push", remote, "main"],
                                env=ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                start_new_session=True)

    leftover = repos / (".lsond-stage-" + "a" * 16)
    leftover.mkdir()
    unrelated = repos / ".lsond-stage-other"
    unrelated.mkdir()
    # A cold version probe can take longer than two seconds on macOS.
    slow = root / "slow git"
    slow.write_text("#!/bin/sh\n/bin/sleep 3\nexec " + shlex.quote(GIT) + ' "$@"\n')
    slow.chmod(0o700)
    probe = start(executable=slow)
    probe.terminate()
    probe.wait(timeout=10)
    try:
        start(executable=old)
    except AssertionError as error:
        assert "Git 2.39 or newer required" in str(error) and "lsond listening" not in str(error)
    else:
        raise AssertionError("old Git accepted")

    server = start()
    url = f"http://{address}/alpha.git"
    info = url + "/info/refs?service=git-upload-pack"
    try:
        run(BINARY, "add-vault", state, "online", "sha256", GIT)
        assert not leftover.exists() and unrelated.is_dir()
        assert not list(repos.glob("*.pending"))
        assert request(info)[0] == 401
        assert request(info, second[1])[0] == 401
        assert request(info, first[1], "https://bad.example")[0] == 403
        allowed = request(info, first[1], "https://app.example")
        assert allowed[0] == 200 and allowed[1]["access-control-allow-origin"] == "https://app.example"
        preflight = request(info, origin="https://app.example", method="OPTIONS")
        assert preflight[0] == 204 and "git-protocol" in preflight[1]["access-control-allow-headers"]
        assert request(info, origin="https://bad.example", method="OPTIONS")[0] == 401
        control = state / "control.git"
        main = control / "refs/heads/main"
        original = main.read_bytes()
        for damaged in (b"bad\n", b"1" * 64 + b"\n"):
            main.write_bytes(damaged)
            assert request(info, first[1])[0] == 503
        main.write_bytes(original)
        git(control, "pack-refs", "--all")
        assert not main.exists() and request(info, first[1])[0] == 200
        run(BINARY, "remove-origin", state, "alpha", "https://app.example")
        assert request(info, origin="https://app.example", method="OPTIONS")[0] == 401
        run(BINARY, "add-origin", state, "alpha", "https://app.example")
        assert request(info, origin="https://app.example", method="OPTIONS")[0] == 204
        unknown = f"http://{address}/missing.git/info/refs?service=git-upload-pack"
        assert request(unknown, origin="https://bad.example", method="OPTIONS")[0] == 401
        assert request(info, method="OPTIONS")[0] == request(unknown, method="OPTIONS")[0] == 401

        source = root / "source"
        run(GIT, "init", "-q", "-b", "main", "--object-format=sha256", source)
        git(source, "config", "user.name", "Test")
        git(source, "config", "user.email", "test@example.com")
        commit(source, "A")
        commit_id = git(source, "rev-parse", "HEAD").stdout.strip()
        packed = subprocess.run([GIT, "-C", str(source), "pack-objects", "--stdout", "--revs"],
                                input=(commit_id + "\n").encode(), capture_output=True, timeout=30)
        assert packed.returncode == 0 and packed.stdout.startswith(b"PACK")
        line = f"{'0' * 64} {commit_id} refs/heads/main\0 report-status side-band-64k object-format=sha256\n".encode()
        command = f"{len(line) + 4:04x}".encode() + line + b"0000"
        pack_url = f"http://{address}/pack-test.git/git-receive-pack"
        def send_pack(pack, url=pack_url, key=pack_key, encoding=None):
            auth = "Basic " + base64.b64encode(f"device:{key}".encode()).decode()
            headers = {"Authorization": auth,
                       "Content-Type": "application/x-git-receive-pack-request"}
            if encoding:
                headers["Content-Encoding"] = encoding
            data = command + pack
            if encoding == "gzip":
                data = gzip.compress(data)
            call = urllib.request.Request(url, data, method="POST", headers=headers)
            try:
                with urllib.request.urlopen(call, timeout=10) as reply:
                    return reply.status, reply.read()
            except urllib.error.HTTPError as error:
                return error.code, error.read()

        bad = bytearray(packed.stdout)
        bad[-1] ^= 1
        bad_status, bad_reply = send_pack(bad)
        assert bad_status == 200 and b"ng refs/heads/main" in bad_reply, (bad_status, bad_reply)
        assert not git(state / "repos" / "pack-test.git", "show-ref", "--verify",
                       "refs/heads/main", ok=False).stdout
        cut_status, cut_reply = send_pack(packed.stdout[:-8])
        assert cut_status == 200 and b"ng refs/heads/main" in cut_reply, (cut_status, cut_reply)
        assert not git(state / "repos" / "pack-test.git", "show-ref", "--verify",
                       "refs/heads/main", ok=False).stdout
        good_status, good_reply = send_pack(packed.stdout)
        assert good_status == 200 and b"unpack ok" in good_reply, (good_status, good_reply)
        assert git(state / "repos" / "pack-test.git", "rev-parse", "main").stdout.strip() == commit_id
        gzip_url = f"http://{address}/pack-gzip.git/git-receive-pack"
        compressed_status, compressed_reply = send_pack(packed.stdout, gzip_url, gzip_key, "gzip")
        assert compressed_status == 200 and b"unpack ok" in compressed_reply
        assert git(state / "repos" / "pack-gzip.git", "rev-parse", "main").stdout.strip() == commit_id
        assert send_pack(b"bad", gzip_url, gzip_key, "br")[0] == 415
        malformed = urllib.request.Request(
            gzip_url, b"not gzip", method="POST",
            headers={"Authorization": "Basic " + base64.b64encode(f"device:{gzip_key}".encode()).decode(),
                     "Content-Type": "application/x-git-receive-pack-request",
                     "Content-Encoding": "gzip"})
        try:
            urllib.request.urlopen(malformed, timeout=3)
            raise AssertionError("broken gzip was accepted")
        except urllib.error.HTTPError as error:
            assert error.code == 400

        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_INFLATE_FULL": "1"})
        assert send_pack(packed.stdout, gzip_url, gzip_key, "gzip")[0] == 507
        # A pack download sends its first bytes before its simulated slow tail completes.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_STREAM_PAUSE_MS": "500"})
        want = f"want {commit_id} side-band-64k ofs-delta object-format=sha256\n".encode()
        done = b"done\n"
        upload_request = (f"{len(want) + 4:04x}".encode() + want + b"0000" +
                          f"{len(done) + 4:04x}".encode() + done)
        read_auth = "Basic " + base64.b64encode(f"device:{pack_key}".encode()).decode()
        # lsond's own size refusal preserves CORS only for an allowed origin.
        run(BINARY, "add-origin", state, "pack-test", "https://app.example")
        def oversize(origin):
            call = urllib.request.Request(
                f"http://{address}/pack-test.git/git-upload-pack", b"", method="POST",
                headers={"Authorization": read_auth,
                         "Content-Type": "application/x-git-upload-pack-request",
                         "Content-Length": str(4 * 1024 * 1024 * 1024 + 1),
                         "Origin": origin})
            try:
                urllib.request.urlopen(call, timeout=3)
                raise AssertionError("oversized request was accepted")
            except urllib.error.HTTPError as error:
                return error.code, dict(error.headers), error.read()
        allowed_size = oversize("https://app.example")
        assert allowed_size[0] == 413 and allowed_size[1]["access-control-allow-origin"] == "https://app.example"
        assert allowed_size[2] == b"Request body too large\n"
        denied_size = oversize("https://bad.example")
        assert denied_size[0] == 403 and "access-control-allow-origin" not in denied_size[1]
        download = urllib.request.Request(
            f"http://{address}/pack-test.git/git-upload-pack", upload_request,
            headers={"Authorization": read_auth,
                     "Content-Type": "application/x-git-upload-pack-request"}, method="POST")
        with urllib.request.urlopen(download, timeout=3) as reply:
            begun = time.monotonic()
            assert reply.read(1)
            first_byte = time.monotonic() - begun
            assert b"PACK" in reply.read()
            finished = time.monotonic() - begun
        assert first_byte < .4 and finished >= .45, (first_byte, finished)

        # A streamed reply keeps its vault permit until the last byte is sent.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_STREAM_PAUSE_MS": "4000"})
        held = []
        try:
            for _ in range(4):
                reply = urllib.request.urlopen(download, timeout=8)
                assert reply.status == 200 and reply.read(1)
                held.append(reply)
            try:
                urllib.request.urlopen(download, timeout=3)
                raise AssertionError("fifth download was admitted")
            except urllib.error.HTTPError as error:
                assert error.code == 503 and error.read() == b"Vault busy\n"
            beta_info = urllib.request.Request(
                f"http://{address}/beta.git/info/refs?service=git-upload-pack",
                headers={"Authorization": "Basic " +
                         base64.b64encode(f"device:{second[1]}".encode()).decode()})
            with urllib.request.urlopen(beta_info, timeout=3) as reply:
                assert reply.status == 200
            for reply in held:
                assert b"PACK" in reply.read()
        finally:
            for reply in held:
                reply.close()
        with urllib.request.urlopen(download, timeout=3) as reply:
            assert reply.status == 200

        # A reader that stops draining a large pack loses its whole connection.
        large_source = root / "large-source"
        run(GIT, "clone", "-q", str(source), str(large_source))
        git(large_source, "config", "user.name", "Test")
        git(large_source, "config", "user.email", "test@example.com")
        (large_source / "payload").write_bytes(os.urandom(8 * 1024 * 1024))
        git(large_source, "add", "payload")
        git(large_source, "-c", "commit.gpgsign=false", "commit", "-qm", "large")
        large_id = git(large_source, "rev-parse", "HEAD").stdout.strip()
        git(large_source, "push", f"http://device:{pack_key}@{address}/pack-test.git", "main")
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_CONNECTION_CAP": "1", "LSOND_TEST_BODY_IDLE_MS": "1000",
                        "LSOND_TEST_WRITE_IDLE_MS": "500"})
        time.sleep(.2)
        large_want = f"want {large_id} side-band-64k ofs-delta object-format=sha256\n".encode()
        body = (f"{len(large_want) + 4:04x}".encode() + large_want + b"0000" +
                f"{len(done) + 4:04x}".encode() + done)
        failures_before = (root / "server.log").read_text().count("download failed")
        stalled = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
        stalled.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024)
        stalled.settimeout(5)
        stalled.sendall(("POST /pack-test.git/git-upload-pack HTTP/1.1\r\n"
                         f"Host: {address}\r\nAuthorization: {read_auth}\r\n"
                         "Content-Type: application/x-git-upload-pack-request\r\n"
                         f"Content-Length: {len(body)}\r\n\r\n").encode() + body)
        try:
            drained = bytearray(stalled.recv(1))
        except ConnectionResetError as error:
            raise AssertionError((root / "server.log").read_text()) from error
        assert drained
        for _ in range(100):
            if (root / "server.log").read_text().count("download failed") > failures_before:
                break
            time.sleep(.05)
        else:
            raise AssertionError("stalled download did not time out")
        failures = [line for line in (root / "server.log").read_text().splitlines()
                    if "download failed" in line]
        assert "deadline has elapsed" in failures[-1] or "channel closed" in failures[-1], failures[-1]
        time.sleep(.5)
        assert request(info.replace("alpha.git", "pack-test.git"), pack_key)[0] == 200
        stalled.close()
        server.terminate()
        server.wait(timeout=10)
        server = start()
        tail_source = root / "tail-source"
        run(GIT, "clone", "-q", str(source), str(tail_source))
        git(tail_source, "config", "user.name", "Test")
        git(tail_source, "config", "user.email", "test@example.com")
        (tail_source / "tail").write_bytes(os.urandom(128 * 1024))
        git(tail_source, "add", "tail")
        git(tail_source, "-c", "commit.gpgsign=false", "commit", "-qm", "tail")
        tail_id = git(tail_source, "rev-parse", "HEAD").stdout.strip()
        git(tail_source, "push", f"http://device:{gzip_key}@{address}/pack-gzip.git", "main")
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_CONNECTION_CAP": "1", "LSOND_TEST_SEND_BUFFER_BYTES": "4096",
                        "LSOND_TEST_WRITE_IDLE_MS": "500"})
        time.sleep(.2)
        tail_want = f"want {tail_id} side-band-64k ofs-delta object-format=sha256\n".encode()
        tail_body = (f"{len(tail_want) + 4:04x}".encode() + tail_want + b"0000" +
                     f"{len(done) + 4:04x}".encode() + done)
        completed_before = (root / "server.log").read_text().count("download complete")
        tail = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
        tail.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024)
        tail.settimeout(3)
        tail.sendall(("POST /pack-gzip.git/git-upload-pack HTTP/1.1\r\n"
                      f"Host: {address}\r\nAuthorization: Basic " +
                      base64.b64encode(f"device:{gzip_key}".encode()).decode() + "\r\n"
                      "Content-Type: application/x-git-upload-pack-request\r\n"
                      f"Content-Length: {len(tail_body)}\r\n\r\n").encode() + tail_body)
        assert tail.recv(1), "download never began"
        for _ in range(100):
            if (root / "server.log").read_text().count("download complete") > completed_before:
                break
            time.sleep(.02)
        else:
            raise AssertionError("Git did not finish before the reader stalled")
        time.sleep(1)
        assert request(info.replace("alpha.git", "pack-gzip.git"), gzip_key)[0] == 200
        tail.close()
        server.terminate()
        server.wait(timeout=10)
        server = start()
        remote = f"http://device:{first[1]}@{address}/alpha.git"
        git(source, "push", remote, "main")
        clone = root / "clone"
        run(GIT, "clone", "-q", remote, clone)
        assert (clone / "row").read_text() == "A"
        commit(source, "B")
        git(source, "push", remote, "main")
        assert git(clone, "pull", "--ff-only", remote, "main").returncode == 0
        assert (clone / "row").read_text() == "B"

        git(source, "branch", "extra")
        commit(source, "C")
        rejected = git(source, "push", remote, "main", "extra", ok=False)
        assert rejected.returncode, rejected.stderr
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(clone, "rev-parse", "HEAD").stdout.strip()
        assert not git(state / "repos" / "alpha.git", "show-ref", "--verify", "refs/heads/extra", ok=False).stdout

        # A failed pre-switch flush cannot move main.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_FAIL_UPDATE": "1"})
        rejected = git(source, "push", remote, "main", ok=False)
        assert rejected.returncode
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(clone, "rev-parse", "HEAD").stdout.strip()
        server.terminate()
        server.wait(timeout=10)
        server = start()
        git(source, "push", remote, "main")

        # A stale device cannot overwrite a later main.
        git(clone, "config", "user.name", "Test")
        git(clone, "config", "user.email", "test@example.com")
        commit(clone, "stale")
        stale = git(clone, "push", "--force", remote, "main", ok=False)
        assert stale.returncode and "remote rejected" in stale.stderr, stale.stderr
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()

        # A merge commit is not a valid single-parent vault history.
        git(source, "switch", "-q", "-c", "side", "extra")
        (source / "other").write_text("side")
        git(source, "add", "other")
        git(source, "-c", "commit.gpgsign=false", "commit", "-qm", "side")
        git(source, "switch", "-q", "main")
        git(source, "-c", "commit.gpgsign=false", "merge", "--no-ff", "-qm", "merge", "side")
        assert git(source, "push", remote, "main", ok=False).returncode
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD^1").stdout.strip()
        git(source, "reset", "--hard", "HEAD^1")

        # A failed final flush reports uncertainty: main may have moved.
        commit(source, "D")
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_FAIL_LAST_FLUSH": "1"})
        assert git(source, "push", remote, "main", ok=False).returncode
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()
        server.terminate()
        server.wait(timeout=10)
        server = start()
        git(source, "push", remote, "main")

        # Another vault remains usable after alpha's refused uploads.
        other = root / "other-source"
        run(GIT, "init", "-q", "-b", "main", "--object-format=sha1", other)
        git(other, "config", "user.name", "Test")
        git(other, "config", "user.email", "test@example.com")
        commit(other, "other")
        git(other, "push", f"http://device:{second[1]}@{address}/beta.git", "main")

        assert request(info, first[1])[0] == 200
        commit(source, "E")
        run(BINARY, "revoke-key", state, first[0])
        assert request(info, first[1])[0] == 401
        assert request(info, second[1])[0] == 401
        assert git(source, "push", remote, "main", ok=False).returncode
        new_id, new_key = run(BINARY, "issue-key", state, "alpha", "replacement-device").stdout.split()
        keys.append(new_key)
        new_remote = f"http://device:{new_key}@{address}/alpha.git"

        # A partial body does not hold alpha's vault lock, then times out without restart.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_BODY_IDLE_MS": "2000"})
        incomplete = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
        incomplete.settimeout(3)
        auth = base64.b64encode(f"device:{new_key}".encode()).decode()
        incomplete.sendall(("POST /alpha.git/git-receive-pack HTTP/1.1\r\n"
                            f"Host: {address}\r\nAuthorization: Basic {auth}\r\n"
                            "Content-Type: application/x-git-receive-pack-request\r\n"
                            "Content-Length: 1000000\r\n\r\npartial").encode())
        git(source, "push", new_remote, "main")
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()
        assert b"408" in incomplete.recv(4096)
        incomplete.close()
        assert request(info, new_key)[0] == 200

        # One vault cannot occupy every request-body slot.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_BODY_IDLE_MS": "4000"})
        held = []
        for _ in range(4):
            conn = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
            conn.sendall(("POST /alpha.git/git-receive-pack HTTP/1.1\r\n"
                          f"Host: {address}\r\nAuthorization: Basic {auth}\r\n"
                          "Content-Type: application/x-git-receive-pack-request\r\n"
                          "Content-Length: 1000000\r\n\r\nx").encode())
            held.append(conn)
        time.sleep(.2)
        assert request(info.replace("alpha.git", "beta.git"), second[1])[0] == 200
        refused = urllib.request.Request(
            f"http://{address}/alpha.git/git-receive-pack", b"x", method="POST",
            headers={"Authorization": "Basic " + auth,
                     "Content-Type": "application/x-git-receive-pack-request"})
        try:
            urllib.request.urlopen(refused, timeout=3)
            raise AssertionError("fifth body was admitted")
        except urllib.error.HTTPError as error:
            assert error.code == 503
        for conn in held:
            conn.close()

        # Declared oversize bodies are refused before their first byte.
        oversized = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
        oversized.settimeout(3)
        oversized.sendall(("POST /alpha.git/git-receive-pack HTTP/1.1\r\n"
                           f"Host: {address}\r\nAuthorization: Basic {auth}\r\n"
                           "Content-Type: application/x-git-receive-pack-request\r\n"
                           f"Content-Length: {4 * 1024 ** 3 + 1}\r\n\r\n").encode())
        assert b"413" in oversized.recv(4096)
        oversized.close()

        # A trickling body reaches the total deadline before its idle deadline.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_BODY_IDLE_MS": "1000", "LSOND_TEST_BODY_TOTAL_MS": "300"})
        trickle = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
        trickle.settimeout(3)
        trickle.sendall(("POST /alpha.git/git-receive-pack HTTP/1.1\r\n"
                         f"Host: {address}\r\nAuthorization: Basic {auth}\r\n"
                         "Content-Type: application/x-git-receive-pack-request\r\n"
                         "Content-Length: 1000000\r\n\r\nx").encode())
        time.sleep(.1)
        trickle.sendall(b"x")
        assert b"408" in trickle.recv(4096)
        trickle.close()

        # Low free space rejects the body before any Git process or ref change.
        server.terminate()
        server.wait(timeout=10)
        started = root / "git-started"
        before_low_disk = git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip()
        server = start({"LSOND_TEST_MIN_FREE_BYTES": str(2 ** 64 - 1),
                        "LSOND_TEST_GIT_STARTED": str(started)})
        low_disk = urllib.request.Request(
            f"http://{address}/alpha.git/git-receive-pack", b"x", method="POST",
            headers={"Authorization": "Basic " + auth,
                     "Content-Type": "application/x-git-receive-pack-request"})
        try:
            urllib.request.urlopen(low_disk, timeout=3)
            raise AssertionError("low space was accepted")
        except urllib.error.HTTPError as error:
            assert error.code == 507
        assert not started.exists()
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == before_low_disk
        assert request(info, new_key)[0] == 200

        server.terminate()
        server.wait(timeout=10)
        server = start()
        commit(source, "restart-update")

        # A real accepted upload survives server restart. Beta can advance while alpha waits.
        prior = git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip()
        server.terminate()
        server.wait(timeout=10)
        restart_pause = root / "restart-pre"
        server = start({"LSOND_TEST_PRE_READY": str(restart_pause), "LSOND_TEST_PRE_VAULT": "alpha"})
        interrupted = push_async(source, new_remote)
        wait_marker(restart_pause, interrupted)
        commit(other, "beta-while-alpha-held")
        git(other, "push", f"http://device:{second[1]}@{address}/beta.git", "main")
        server.kill()
        server.wait(timeout=10)
        interrupted_folders = list((state / "repos" / "alpha.git" / "objects").glob("tmp_objdir-incoming-*"))
        assert interrupted_folders, "real receive-pack left no incoming folder"
        blocked = subprocess.Popen([BINARY, "serve", state, address, GIT], env=ENV,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        _, blocked_error = blocked.communicate(timeout=10)
        assert blocked.returncode and b"lock acquisition failed" in blocked_error.lower(), blocked_error
        restart_pause.with_suffix(".continue").write_text("release")
        interrupted.communicate(timeout=20)
        for _ in range(50):
            try:
                server = start()
                break
            except AssertionError:
                time.sleep(.1)
        else:
            raise AssertionError("server lock was not released after Git exited")
        observed = git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip()
        assert not any(path.exists() for path in interrupted_folders)
        assert observed in (prior, git(source, "rev-parse", "HEAD").stdout.strip())
        if observed == prior:
            git(source, "push", new_remote, "main")
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()

        # Kill Git inside pre-receive, with the daemon still running.
        server.terminate()
        server.wait(timeout=10)
        paused = root / "kill-pre"
        drain = root / "delay-exit"
        drain.touch()
        server = start({"LSOND_TEST_PRE_READY": str(paused), "LSOND_TEST_PRE_VAULT": "alpha",
                        "LSOND_TEST_DRAIN": str(drain), "LSOND_TEST_SHORT_ALERT": "1"})
        alpha = repos / "alpha.git"
        git(alpha, "pack-refs", "--all")
        assert not (alpha / "refs/heads/main").exists()
        commit(source, "retry after killed hook")
        killed = push_async(source, new_remote)
        wait_marker(paused, killed)
        incoming = list((alpha / "objects").glob("tmp_objdir-incoming-*"))
        assert incoming
        group = int(paused.read_text())
        assert group > 1 and group != os.getpgrp()
        os.killpg(group, signal.SIGKILL)
        killed.communicate(timeout=10)
        assert killed.returncode
        paused.with_suffix(".continue").touch()
        retry = push_async(source, new_remote)
        commit(other, "beta during group drain")
        git(other, "push", f"http://device:{second[1]}@{address}/beta.git", "main")
        for _ in range(100):
            if "waiting for Git process group" in (root / "server.log").read_text():
                break
            time.sleep(.1)
        assert (root / "server.log").read_text().count("waiting for Git process group") == 1
        assert retry.poll() is None and all(path.exists() for path in incoming)
        for _ in range(50):
            if "still blocked by Git process group" in (root / "server.log").read_text():
                break
            time.sleep(.1)
        alert = f"lsond alpha: still blocked by Git process group {group}, check the host"
        assert (root / "server.log").read_text().splitlines().count(alert) == 1
        time.sleep(5.2)
        assert (root / "server.log").read_text().count("still blocked by Git process group") == 1
        assert retry.poll() is None
        drain.unlink()
        retry.communicate(timeout=20)
        assert retry.returncode == 0 and not any(path.exists() for path in incoming)
        assert (alpha / "refs/heads/main").read_text().strip() == git(source, "rev-parse", "HEAD").stdout.strip()

        # A disconnected sender leaves Git and the vault lock running until completion.
        commit(source, "F")
        server.terminate()
        server.wait(timeout=10)
        disconnect_pause = root / "disconnect-pre"
        server = start({"LSOND_TEST_PRE_READY": str(disconnect_pause), "LSOND_TEST_PRE_VAULT": "alpha"})
        disconnected = push_async(source, new_remote)
        wait_marker(disconnect_pause, disconnected)
        os.killpg(disconnected.pid, signal.SIGKILL)
        disconnected.communicate(timeout=10)
        competing = push_async(source, new_remote)
        time.sleep(.3)
        assert competing.poll() is None, "second alpha upload bypassed the held lock"
        disconnect_pause.with_suffix(".continue").write_text("release")
        competing.communicate(timeout=20)
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()

        # A confirmed ref switch still holds the lock through maintenance.
        server.terminate()
        server.wait(timeout=10)
        maintenance = root / "maintenance"
        server = start({"LSOND_TEST_GC_READY": str(maintenance)})
        commit(source, "G")
        maintaining = push_async(source, new_remote)
        wait_marker(maintenance, maintaining)
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == git(source, "rev-parse", "HEAD").stdout.strip()
        commit(source, "H")
        departed = push_async(source, new_remote)
        time.sleep(.3)
        assert departed.poll() is None
        os.killpg(departed.pid, signal.SIGKILL)
        departed.communicate(timeout=10)
        time.sleep(.2)
        following = push_async(source, new_remote)
        time.sleep(.3)
        assert following.poll() is None, "second alpha upload bypassed maintenance"
        overflow = push_async(source, new_remote)
        _, overflow_error = overflow.communicate(timeout=10)
        assert overflow.returncode and b"503" in overflow_error, overflow_error
        maintenance.with_suffix(".continue").write_text("release")
        maintaining.communicate(timeout=20)
        following.communicate(timeout=20)
        assert following.returncode == 0

        # Revoke after HTTP sign-in and pack receipt, before the ref check.
        commit(source, "I")
        prior = git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip()
        server.terminate()
        server.wait(timeout=10)
        pause = root / "pre"
        server = start({"LSOND_TEST_PRE_READY": str(pause)})
        pending = subprocess.Popen([GIT, "-C", str(source), "push", new_remote, "main"],
                                   env=ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        for _ in range(500):
            if pause.exists():
                break
            if pending.poll() is not None:
                raise AssertionError("upload ended before pre-receive pause")
            time.sleep(.02)
        assert pause.exists()
        run(BINARY, "revoke-key", state, new_id)
        pause.with_suffix(".continue").write_text("release")
        _, error = pending.communicate(timeout=20)
        assert pending.returncode, error.decode()
        assert git(state / "repos" / "alpha.git", "rev-parse", "main").stdout.strip() == prior
        server.terminate()
        server.wait(timeout=10)
        server = start()
        last_key = run(BINARY, "issue-key", state, "alpha", "last-device").stdout.split()[1]
        keys.append(last_key)
        git(source, "push", f"http://device:{last_key}@{address}/alpha.git", "main")

        # A completed reply keeps the vault slot until its connection ends.
        server.terminate()
        server.wait(timeout=10)
        completion_marker = root / "completion-marker"
        server = start({"LSOND_TEST_COMPLETION_PAUSE_MS": "3000",
                        "LSOND_TEST_COMPLETION_MARKER": str(completion_marker)})
        def open_advertisement(name, key):
            reader = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
            auth = base64.b64encode(f"device:{key}".encode()).decode()
            reader.sendall((f"GET /{name}.git/info/refs?service=git-upload-pack HTTP/1.1\r\n"
                            f"Host: {address}\r\nAuthorization: Basic {auth}\r\n\r\n").encode())
            reader.settimeout(12)
            return reader
        def open_full_reply():
            reader = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
            reader.sendall(("POST /pack-test.git/git-upload-pack HTTP/1.1\r\n"
                            f"Host: {address}\r\nAuthorization: {read_auth}\r\n"
                            "Content-Type: application/x-git-upload-pack-request\r\n"
                            "Content-Encoding: gzip\r\nContent-Length: 3\r\n\r\nbad").encode())
            reader.settimeout(12)
            return reader
        flushing = [open_full_reply() for _ in range(4)]
        try:
            for reader in flushing:
                reply = http.client.HTTPResponse(reader)
                reply.begin()
                assert reply.status == 400
                assert int(reply.getheader("Content-Length")) == len(b"Invalid gzip body\n")
                assert reply.read() == b"Invalid gzip body\n"
            for _ in range(100):
                if completion_marker.exists() and len(completion_marker.read_bytes()) >= 4:
                    break
                time.sleep(.02)
            else:
                raise AssertionError("four complete responses never reached connection cleanup")
            fifth = open_advertisement("pack-test", pack_key)
            other_vault = open_advertisement("beta", second[1])
            try:
                def status(reader):
                    return reader.makefile("rb").readline()
                assert status(fifth).startswith(b"HTTP/1.1 503 ")
                assert status(other_vault).startswith(b"HTTP/1.1 200 ")
            finally:
                fifth.close()
                other_vault.close()
        finally:
            for reader in flushing:
                reader.close()
        time.sleep(3.1)
        assert request(info.replace("alpha.git", "pack-test.git"), pack_key)[0] == 200

        # Four slow readers on one vault cannot fill another vault's slots.
        server.terminate()
        server.wait(timeout=10)
        server = start({"LSOND_TEST_SEND_BUFFER_BYTES": "4096",
                        "LSOND_TEST_WRITE_IDLE_MS": "5000"})
        slow_want = f"want {large_id} side-band-64k ofs-delta object-format=sha256\n".encode()
        slow_body = (f"{len(slow_want) + 4:04x}".encode() + slow_want + b"0000" +
                     f"{len(done) + 4:04x}".encode() + done)
        slow_download = urllib.request.Request(
            f"http://{address}/pack-test.git/git-upload-pack", slow_body,
            headers={"Authorization": read_auth,
                     "Content-Type": "application/x-git-upload-pack-request"}, method="POST")
        slow_readers = []
        try:
            for _ in range(4):
                reader = socket.create_connection(("127.0.0.1", int(address.split(":")[1])))
                reader.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024)
                reader.settimeout(3)
                reader.sendall(("POST /pack-test.git/git-upload-pack HTTP/1.1\r\n"
                                f"Host: {address}\r\nAuthorization: {read_auth}\r\n"
                                "Content-Type: application/x-git-upload-pack-request\r\n"
                                f"Content-Length: {len(slow_body)}\r\n\r\n").encode() + slow_body)
                head = bytearray()
                while not head.endswith(b"\r\n\r\n") and len(head) < 16 * 1024:
                    byte = reader.recv(1)
                    assert byte, "slow download never began"
                    head.extend(byte)
                assert head.startswith(b"HTTP/1.1 200 "), head[:100]
                slow_readers.append(reader)
            try:
                urllib.request.urlopen(slow_download, timeout=3)
                raise AssertionError("fifth slow-reader download was admitted")
            except urllib.error.HTTPError as error:
                assert error.code == 503 and error.read() == b"Vault busy\n"
            with urllib.request.urlopen(beta_info, timeout=3) as reply:
                assert reply.status == 200
        finally:
            for reader in slow_readers:
                reader.close()
        server.terminate()
        server.wait(timeout=10)
        import maintenance
        maintenance.exercise(root, repos, start, git, commit, ENV, GIT,
                             large_source, address, pack_key)

        # Restore the entire stopped state into a new location.
        backup = root / "backup"
        restored = root / "restored"
        def inventory(folder, ok=True):
            return run("sh", crate / "inventory.sh", folder, BINARY, ok=ok)

        label = "phone\\nwest\r\nvault spare sha1"
        device, secret = run(BINARY, "issue-key", state, "alpha", label).stdout.split()
        keys.append(secret)
        line = f"key {device} alpha " + r"phone\\nwest\r\nvault spare sha1"
        assert line in run(BINARY, "list", state).stdout.splitlines()
        expected = inventory(state).stdout
        assert line in expected.splitlines()
        assert "vault empty sha1 empty\n" in expected
        run("cp", "-Rp", state, backup)
        run("cp", "-Rp", backup, restored)
        beta = restored / "repos/beta.git"
        beta.rename(root / "omitted")
        assert run(BINARY, "list", restored).stdout == run(BINARY, "list", state).stdout
        assert git(restored / "repos/alpha.git", "rev-parse", "main").stdout == git(alpha, "rev-parse", "main").stdout
        missing = inventory(restored, ok=False)
        assert missing.returncode and "beta.git" in missing.stderr
        (root / "omitted").rename(beta)
        assert inventory(restored).stdout == expected
        server = start(folder=restored)
        assert request(info, first[1])[0] == 401
        assert request(info, last_key)[0] == 200
        restored_url = f"http://device:{last_key}@{address}/alpha.git"
        git(root, "clone", "-q", restored_url, "restore-check")
        assert git(root / "restore-check", "rev-parse", "HEAD").stdout == git(alpha, "rev-parse", "main").stdout
    finally:
        server.terminate()
        server.wait(timeout=10)
        log.close()
        output = (root / "server.log").read_text()
        assert all(key not in output for key in keys)

print("lsond_git_http")
