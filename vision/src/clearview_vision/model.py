"""Download and cache the MediaPipe Face Landmarker task model."""

from __future__ import annotations

import hashlib
import os
import tempfile
import urllib.request
from pathlib import Path

MODEL_URL = (
    "https://storage.googleapis.com/mediapipe-models/"
    "face_landmarker/face_landmarker/float16/1/face_landmarker.task"
)
MODEL_SHA256 = "64184e229b263107bc2b804c6625db1341ff2bb731874b0bcc2fe6544e0bc9ff"
MIN_MODEL_BYTES = 3_000_000
DOWNLOAD_TIMEOUT_SEC = 30


def default_model_path() -> Path:
    override = os.environ.get("CLEARVIEW_MODEL_PATH")
    if override:
        return Path(override).expanduser()
    xdg_data = os.environ.get("XDG_DATA_HOME")
    base = Path(xdg_data).expanduser() if xdg_data else Path.home() / ".local" / "share"
    return base / "clearview" / "models" / "face_landmarker.task"


def ensure_model(
    path: Path | None = None,
    url: str = MODEL_URL,
    *,
    expected_sha256: str | None = MODEL_SHA256,
    timeout_sec: float = DOWNLOAD_TIMEOUT_SEC,
) -> Path:
    target = (path or default_model_path()).expanduser()
    if target.is_file() and target.stat().st_size > MIN_MODEL_BYTES:
        return target

    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".face_landmarker_", suffix=".tmp", dir=target.parent)
    os.close(fd)
    tmp_path = Path(tmp_name)
    try:
        hasher = hashlib.sha256()
        total = 0
        with urllib.request.urlopen(url, timeout=timeout_sec) as resp, tmp_path.open("wb") as out:
            while True:
                chunk = resp.read(65536)
                if not chunk:
                    break
                hasher.update(chunk)
                out.write(chunk)
                total += len(chunk)
        if expected_sha256 is not None:
            digest = hasher.hexdigest()
            if digest.lower() != expected_sha256.lower():
                raise RuntimeError(
                    f"Model SHA-256 mismatch: got {digest}, expected {expected_sha256}"
                )
        if expected_sha256 is None and total <= MIN_MODEL_BYTES:
            raise RuntimeError(
                f"Downloaded model too small ({total} bytes, expected > {MIN_MODEL_BYTES})"
            )
        os.replace(tmp_path, target)
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise
    return target
