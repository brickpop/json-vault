"""Write two independent plain format-1 fixtures for optional-field checks."""

import hashlib
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1] / "src/codec/tests/vectors"


def encoded(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()


def digest(value):
    return hashlib.sha256(value).hexdigest()


def write(name, shape):
    row = {"id": "n1", "text": None}
    fingerprint = digest(encoded([1, [["notes", "id", shape, {}, []]], [[], [], []], None]))
    part = f"{hashlib.sha256(b'n1').digest()[0]:02x}.jsonl"
    contents = encoded(row) + b"\n"
    folder = ROOT / name / "notes"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / part).write_bytes(contents)
    listing = f"{digest(contents)}  {part}\n".encode()
    manifest = {"collections": {"notes": digest(listing)}, "fingerprint": fingerprint,
                "format": 1, "schema": 1}
    (folder.parent / "manifest.json").write_bytes(encoded(manifest) + b"\n")


write("optional-plain", {"id": "text", "text": ["optional", "text"]})
write("required-null", {"id": "text", "text": "text"})
