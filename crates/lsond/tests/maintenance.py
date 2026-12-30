"""Crash and retry maintenance on a disposable bare repository."""
import os
import shlex
import subprocess
import sys
import time


def exercise(root, repos, start, git, commit, env, executable, source, address, key):
    repo = repos / "pack-test.git"
    packs = repo / "objects/pack"
    git(repo, "repack", "-ad")
    before = git(repo, "rev-parse", "main").stdout.strip()
    commit(source, "rollback")
    git(source, "push", str(repo), "main")
    rolled_back = git(repo, "rev-parse", "main").stdout.strip()
    git(repo, "update-ref", "refs/heads/main", before, rolled_back)
    git(source, "reset", "--hard", before)
    git(repo, "repack", "-ad", "--cruft")
    assert list(packs.glob("*.mtimes"))
    remote_url = f"http://device:{key}@{address}/pack-test.git"

    retained = [rolled_back]

    def check():
        git(repo, "fsck", "--full")
        assert git(repo, "rev-parse", "main").stdout == git(source, "rev-parse", "HEAD").stdout
        for oid in retained:
            assert git(repo, "cat-file", "-t", oid).stdout.strip() == "commit"
        assert (repo / "refs/heads/main").is_file()

    def retry(step, clone=False):
        done = root / ("done-" + step)
        pause = root / "clone-started"
        release = pause.with_suffix(".continue")
        options = {"LSOND_TEST_REPACK": "run", "LSOND_TEST_REPACK_DONE": str(done)}
        if clone:
            options["LSOND_TEST_CLONE_PAUSE"] = str(pause)
        server = start(options)
        reader = None
        try:
            if clone:
                original = git(repo, "rev-parse", "main").stdout
                reader = subprocess.Popen([executable, "clone", "-q", remote_url, root / "overlap"],
                                          env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                for _ in range(500):
                    if pause.exists():
                        break
                    time.sleep(.01)
                count, backend = map(int, pause.read_text().split())
                assert 1024 * 1024 <= count < 2 * 1024 * 1024
                os.kill(backend, 0)
            commit(source, "retry " + step)
            git(source, "push", remote_url, "main")
            for _ in range(500):
                if done.exists():
                    break
                time.sleep(.02)
            assert done.exists(), step
            if clone:
                assert reader.poll() is None
                os.kill(backend, 0)
                release.touch()
                assert reader.wait(timeout=20) == 0
                assert git(root / "overlap", "rev-parse", "HEAD").stdout == original
                git(root / "overlap", "fsck", "--full")
            check()
            assert not (repo / "objects/lsond-stage").exists()
            assert not list(packs.glob("*.lsond-retire"))
            assert not any(packs.glob("*.bitmap")) and not any(packs.glob("*.mtimes"))
            assert not any(packs.glob("*.rev"))
            assert len(list(packs.glob("*.idx"))) == len(list(packs.glob("*.pack"))) == 1
        finally:
            if reader is not None and reader.poll() is None:
                reader.kill()
                reader.wait()
            server.terminate()
            server.wait(timeout=10)

    for fault in ("kill", "limit"):
        # The wrapper supervises the real Git writer only for pack-objects.
        wrapper = root / ("git-" + fault)
        stopped = root / ("stopped-" + fault)
        helper = wrapper.with_suffix(".py")
        wrapper.write_text(f"""#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = pack-objects ]; then
        exec {shlex.quote(sys.executable)} -I -S {shlex.quote(str(helper))} "$@"
    fi
done
exec {shlex.quote(executable)} "$@"
""")
        helper.write_text(f"""
import pathlib, resource, subprocess, sys
git = {executable!r}
if {fault!r} == "limit":
    resource.setrlimit(resource.RLIMIT_FSIZE, (1048576, 1048576))
proc = subprocess.Popen([git, *sys.argv[1:]])
folder = pathlib.Path("objects/pack")
while proc.poll() is None:
    if {fault!r} == "kill" and any(p.stat().st_size for p in folder.glob("tmp_pack_*")):
        proc.kill()
        break
status = proc.wait()
if status and any(p.stat().st_size for p in folder.glob("tmp_pack_*")):
    pathlib.Path({str(stopped)!r}).write_text(str(status))
sys.exit(1)
""")
        wrapper.chmod(0o700)
        server = start({"LSOND_TEST_REPACK": "run"}, wrapper)
        try:
            commit(source, fault)
            git(source, "push", remote_url, "main")
            for _ in range(500):
                if stopped.exists() and not list(packs.glob("tmp_*")) and not (repo / "objects/lsond-stage").exists():
                    break
                time.sleep(.02)
            else:
                raise AssertionError(f"failed repack cleanup: {fault}, stopped={stopped.exists()}")
            if fault == "kill":
                assert stopped.read_text() == "-9"
            check()
        finally:
            server.terminate()
            server.wait(timeout=10)

    for step in ("written", "files", "marker", "marker-sync", "pack", "index", "published",
                 "retire", "retire-sync", "rev", "bitmap", "mtimes", "pack-removed", "remove-sync", "unmarked", "finished", "pruned"):
        if step in ("rev", "bitmap", "mtimes"):
            # Give each deletion its own real side file.
            if step == "mtimes":
                original = git(repo, "rev-parse", "main").stdout.strip()
                commit(source, "extra cruft")
                retained.append(git(source, "rev-parse", "HEAD").stdout.strip())
                git(source, "push", str(repo), "main")
                git(repo, "update-ref", "refs/heads/main", original)
                git(source, "reset", "--hard", original)
                git(repo, "repack", "-ad", "--cruft")
            else:
                git(repo, "-c", "pack.writeReverseIndex=true", "repack", "-adbk")
            sides = list(packs.glob("*." + step))
            assert sides, step
        server = start({"LSOND_TEST_REPACK": step})
        try:
            commit(source, step)
            git(source, "push", remote_url, "main", ok=False)
            assert server.wait(timeout=10) == 73, step
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait(timeout=10)
        if step in ("rev", "bitmap", "mtimes"):
            assert any(not side.exists() and side.with_suffix(".lsond-retire").exists()
                       for side in sides)
        check()
        retry(step)

    retry("clone", clone=True)
