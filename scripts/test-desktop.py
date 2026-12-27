"""Run the two standalone desktop packages built for this host."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile


def output(*args):
    return subprocess.check_output(args, timeout=600)


host = next(line[6:] for line in output("rustc", "-vV").decode().splitlines()
            if line.startswith("host: "))
desktop = Path("tests/desktop")
reader = desktop / "reader/Cargo.toml"
deps = output("cargo", "tree", "--locked", "--manifest-path", reader,
              "--target", host, "--edges", "normal,features", "--prefix", "none")
if any(line.startswith(b"json-vault v") or b'test-hooks' in line or b'client-codec' in line
       for line in deps.splitlines()):
    raise SystemExit("Reader includes client or test instrumentation")

target = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve()
for manifest, binary in ((reader, "desktop-reader"), (desktop / "Cargo.toml", "desktop-caller")):
    output("cargo", "build", "--release", "--locked", "--manifest-path", manifest,
           "--bin", binary, "--target", host, "--target-dir", target)


def require_test(name, *args):
    log = output("cargo", "test", "--locked", "--target", host, *args,
                 "--", "--exact", name, "--format", "pretty", "--color", "never")
    passed = f"test {name} ... ok".encode()
    if log.splitlines().count(passed) != 1:
        raise SystemExit(f"Missing test result for {name}")
    print(passed.decode())


require_test("tests::bounded_inventory", "--manifest-path", reader)
engine = ["-p", "json-vault-git-engine", "--lib"]
require_test("platform::simultaneous_first_use", *engine)
if os.name == "nt":
    require_test("platform::windows::private_from_creation", *engine)

release = target / host / "release"
suffix = ".exe" if os.name == "nt" else ""
scratch = Path(tempfile.mkdtemp(prefix="desktop-")).resolve()
pin = scratch.stat()
# On a failed launch or timeout a descendant may still own this directory.
# The private scratch root must stay stable until cleanup. The stat check
# catches accidental replacement but cannot rule out inode reuse.
result = output(release / ("desktop-caller" + suffix), scratch,
                release / ("desktop-reader" + suffix))
if result != b"desktop_round_trip\n":
    raise SystemExit("Missing desktop journey result")
if not os.path.samestat(pin, scratch.lstat()):
    raise SystemExit("Desktop scratch replaced")
shutil.rmtree(scratch)
print("desktop_round_trip")
