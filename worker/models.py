"""Install the pinned models at image build time, checking size and SHA-256."""

import hashlib
import json
import os
import sys
import tempfile
import urllib.request
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path
from typing import BinaryIO, TypedDict


class Artifact(TypedDict):
    url: str
    sha256: str
    bytes: int
    license: str


MODEL_DIR = Path("/models")
MANIFEST_PATH = Path(__file__).with_name("artifacts.json")


def path_for(root: Path, key: str) -> Path:
    return root / (key + (".litertlm" if key == "embeddinggemma" else ".onnx"))


def require_file(root: Path, key: str) -> Path:
    # Image contents have already been verified. Inference only checks files as it uses them.
    path = path_for(root, key)
    if not path.is_file():
        raise FileNotFoundError(f"missing model file: {path}")
    return path


@contextmanager
def atomic_output(path: Path) -> Generator[BinaryIO, None, None]:
    path.parent.mkdir(parents=True, exist_ok=True)
    handle, name = tempfile.mkstemp(dir=path.parent)
    tmp = Path(name)
    try:
        with os.fdopen(handle, "wb") as out:
            yield out
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)


def install(root: Path) -> None:
    manifest: dict[str, Artifact] = json.loads(MANIFEST_PATH.read_text())
    for key, artifact in manifest.items():
        path = path_for(root, key)
        print(f"Installing {key} ({artifact['bytes']:,} bytes, {artifact['license']})", flush=True)
        with (
            urllib.request.urlopen(artifact["url"], timeout=120) as response,
            atomic_output(path) as output,
        ):
            digest = hashlib.sha256()
            while block := response.read(1024 * 1024):
                if output.tell() + len(block) > artifact["bytes"]:
                    raise ValueError(f"oversized download for {key}")
                output.write(block)
                digest.update(block)
            if output.tell() != artifact["bytes"] or digest.hexdigest() != artifact["sha256"]:
                raise ValueError(f"size/hash mismatch downloading {key}")
            # Build as root; inference runs as an unprivileged user.
            os.fchmod(output.fileno(), 0o444)


if __name__ == "__main__":
    if len(sys.argv) != 1:
        sys.exit("Image build command (no arguments): python -m worker.models")
    try:
        install(MODEL_DIR)
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
    print("Model files verified.")
