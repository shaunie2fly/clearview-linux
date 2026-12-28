from __future__ import annotations

import math
from types import SimpleNamespace

import numpy as np
import pytest

from clearview_vision.ambient import (
    V4L2AmbientInfo,
    compute_ambient_score,
    compute_peripheral_luma,
)
from clearview_vision.filter import TelemetryFilter
from clearview_vision.main import run_vision_loop
from clearview_vision.model import ensure_model
from clearview_vision.tracker import (
    FaceMetrics,
    FatigueTracker,
    calibrate_fx_px,
    compute_ear,
    estimate_distance_cm,
    estimate_distance_ipd_cm,
    estimate_yaw_deg_from_matrix,
    extract_face_metrics,
)

EXPECTED_TELEMETRY_KEYS = {
    "type",
    "timestamp_ms",
    "face_detected",
    "distance_cm",
    "ambient_score",
    "blink_rpm",
    "dry_eye_risk",
    "squint_detected",
    "confidence",
}


def _make_landmarks(
    width: int = 640,
    height: int = 480,
    iris_px: float = 21.5,
    ipd_px: float = 118.0,
    ear_ratio: float = 0.30,
) -> list[SimpleNamespace]:
    lms = [SimpleNamespace(x=0.5, y=0.5, z=0.0) for _ in range(478)]
    cx = 0.5
    cy = 0.5
    dx_iris = (iris_px / width) * 0.5
    dx_ipd = (ipd_px / width) * 0.5

    # Iris centers + horizontal edges
    lms[468] = SimpleNamespace(x=cx - dx_ipd, y=cy, z=0.0)
    lms[469] = SimpleNamespace(x=cx - dx_ipd - dx_iris, y=cy, z=0.0)
    lms[471] = SimpleNamespace(x=cx - dx_ipd + dx_iris, y=cy, z=0.0)

    lms[473] = SimpleNamespace(x=cx + dx_ipd, y=cy, z=0.0)
    lms[474] = SimpleNamespace(x=cx + dx_ipd - dx_iris, y=cy, z=0.0)
    lms[476] = SimpleNamespace(x=cx + dx_ipd + dx_iris, y=cy, z=0.0)

    # Eyes for EAR: horizontal span = 32 px
    ew = 16.0 / width
    eh = (32.0 * ear_ratio * 0.5) / height
    for center_x, indices in [
        (cx - dx_ipd, (33, 133, 160, 158, 144, 153)),
        (cx + dx_ipd, (263, 362, 387, 385, 373, 380)),
    ]:
        o, i, u1, u2, d1, d2 = indices
        lms[o] = SimpleNamespace(x=center_x - ew, y=cy, z=0.0)
        lms[i] = SimpleNamespace(x=center_x + ew, y=cy, z=0.0)
        lms[u1] = SimpleNamespace(x=center_x - ew * 0.3, y=cy - eh, z=0.0)
        lms[u2] = SimpleNamespace(x=center_x + ew * 0.3, y=cy - eh, z=0.0)
        lms[d1] = SimpleNamespace(x=center_x - ew * 0.3, y=cy + eh, z=0.0)
        lms[d2] = SimpleNamespace(x=center_x + ew * 0.3, y=cy + eh, z=0.0)
    return lms


def test_distance_calibration_and_range_accuracy() -> None:
    iris_at_50cm = 21.528
    fx = calibrate_fx_px(iris_at_50cm)
    assert math.isclose(estimate_distance_cm(iris_at_50cm, fx), 50.0, abs_tol=0.01)

    for target_cm in (40.0, 55.0, 70.0):
        iris_px = (fx * 11.7) / (target_cm * 10.0)
        assert math.isclose(estimate_distance_cm(iris_px, fx), target_cm, abs_tol=0.05)


def test_extract_face_metrics_yaw_ipd_fallback() -> None:
    fx = 920.0
    ipd_mm = 64.0
    # Iris width implies ~50 cm, IPD implies ~65 cm -> verify branch switch at 25 deg
    lms = _make_landmarks(iris_px=21.528, ipd_px=90.58)
    frontal = extract_face_metrics(lms, 640, 480, fx_px=fx, ipd_mm=ipd_mm, yaw_deg=10.0)
    assert frontal is not None
    assert math.isclose(frontal.distance_cm, estimate_distance_cm(21.528, fx), abs_tol=0.2)

    turned = extract_face_metrics(lms, 640, 480, fx_px=fx, ipd_mm=ipd_mm, yaw_deg=30.0)
    assert turned is not None
    assert math.isclose(turned.distance_cm, estimate_distance_ipd_cm(90.58, fx, ipd_mm), abs_tol=0.2)


def test_yaw_from_rotation_matrix() -> None:
    assert math.isclose(estimate_yaw_deg_from_matrix(np.eye(4)), 0.0, abs_tol=1e-6)
    for deg in (-30.0, 30.0):
        rad = math.radians(deg)
        rot = np.eye(4)
        rot[0, 0] = math.cos(rad)
        rot[0, 2] = math.sin(rad)
        rot[2, 0] = -math.sin(rad)
        rot[2, 2] = math.cos(rad)
        assert math.isclose(estimate_yaw_deg_from_matrix(rot), deg, abs_tol=1e-4)


def test_ear_open_vs_closed() -> None:
    open_ear = compute_ear((0, 0), (10, 0), (3, -2), (7, -2), (3, 2), (7, 2))
    closed_ear = compute_ear((0, 0), (10, 0), (3, -0.3), (7, -0.3), (3, 0.3), (7, 0.3))
    assert open_ear > 0.35
    assert closed_ear < 0.10


def test_peripheral_luma_masks_bright_face_glow() -> None:
    frame = np.full((240, 320, 3), 20, dtype=np.uint8)  # dark room background
    frame[60:180, 110:210] = 255  # bright screen glow on face
    unmasked = compute_peripheral_luma(frame, face_bbox=None)
    masked = compute_peripheral_luma(
        frame, face_bbox=(110 / 320, 60 / 240, 210 / 320, 180 / 240)
    )
    assert math.isclose(masked, 20 / 255.0, abs_tol=0.01)
    assert unmasked >= masked


def test_ambient_score_active_vs_inactive_v4l2() -> None:
    assert math.isclose(compute_ambient_score(0.35, V4L2AmbientInfo()), 0.35, abs_tol=1e-6)
    blended = compute_ambient_score(0.4, V4L2AmbientInfo(exposure_norm=0.2, gain_norm=None))
    # 0.6 * 0.4 + 0.4 * (1 - 0.2) = 0.24 + 0.32 = 0.56
    assert math.isclose(blended, 0.56, abs_tol=1e-6)


def test_fatigue_tracker_dry_eye_and_squint() -> None:
    ft = FatigueTracker(poll_hz=5.0)
    # Seed baseline with open eyes
    for i in range(10):
        rpm, dry, squint = ft.update(float(i), 0.30)
        assert not dry
        assert not squint

    # Brief 1 s squint should not trigger
    _, _, squint = ft.update(10.0, 0.20)
    assert not squint
    _, _, squint = ft.update(11.0, 0.20)
    assert not squint
    _, _, squint = ft.update(12.0, 0.30)
    assert not squint

    # Sustained >4 s squint triggers
    for t in (13.0, 14.0, 16.0, 17.5):
        _, _, squint = ft.update(t, 0.20)
    assert squint

    # Return to normal open eyes, zero blinks for >180 s -> dry_eye_risk at >= 4 Hz
    dry = False
    for t in range(20, 220, 5):
        rpm, dry, squint = ft.update(float(t), 0.30)
        assert not squint
        if t < 195:
            assert not dry
    assert dry
    assert rpm == 0.0

    # At 2 Hz, dry_eye_risk stays suppressed so missed blinks never falsely dim backlight
    ft_slow = FatigueTracker(poll_hz=2.0)
    for t in range(0, 240, 5):
        _, dry_slow, _ = ft_slow.update(float(t), 0.30)
        assert not dry_slow


def test_telemetry_filter_ema_and_hysteresis() -> None:
    f = TelemetryFilter(alpha=0.2, distance_deadband_cm=3.0, ambient_deadband=0.08, sustain_sec=2.5)
    m0 = f.update(0.0, 1000, True, 50.0, 0.30, 12.0, False, False, 0.9)
    assert set(m0.keys()) == EXPECTED_TELEMETRY_KEYS
    assert m0["type"] == "telemetry"
    assert m0["distance_cm"] == 50.0
    assert m0["ambient_score"] == 0.3

    # Small jitter stays latched
    for i in range(1, 10):
        m = f.update(float(i), 1000 + i * 1000, True, 51.5, 0.32, 12.0, False, False, 0.9)
        assert m["distance_cm"] == 50.0
        assert m["ambient_score"] == 0.3

    # Large step sustained >= 2.5 s latches once EMA crosses deadband
    latched_dist = 50.0
    latched_amb = 0.3
    for i in range(10, 25):
        m = f.update(float(i), 1000 + i * 1000, True, 65.0, 0.70, 12.0, False, False, 0.9)
        latched_dist = m["distance_cm"]
        latched_amb = m["ambient_score"]
    assert latched_dist > 55.0
    assert latched_amb > 0.45

    # None ambient (EBUSY/privacy) holds last valid ambient score instead of dropping to 0.0
    held = f.update(30.0, 30000, False, None, None, 12.0, False, False, 0.0)
    assert held["ambient_score"] == latched_amb
    assert "iris_px" not in held

    with_iris = f.update(31.0, 31000, True, 65.0, 0.70, 12.0, False, False, 0.9, raw_iris_px=12.567)
    assert with_iris["iris_px"] == 12.57


def test_ensure_model_rejects_bad_sha256(tmp_path) -> None:
    src = tmp_path / "fake.task"
    src.write_bytes(b"corrupt model payload")
    dst = tmp_path / "cached.task"
    with pytest.raises(RuntimeError, match="SHA-256 mismatch"):
        ensure_model(dst, url=src.as_uri(), expected_sha256="0" * 64)
    assert not dst.exists()


def test_ebusy_contention_backs_off_and_recovers() -> None:
    class FakeCap:
        def __init__(self, opened: bool, frame: np.ndarray | None = None) -> None:
            self._opened = opened
            self._frame = frame
            self.released = False

        def isOpened(self) -> bool:
            return self._opened

        def read(self) -> tuple[bool, np.ndarray | None]:
            if self._frame is None:
                return False, None
            return True, self._frame

        def release(self) -> None:
            self.released = True

    class FakeTracker:
        def detect(self, _frame: np.ndarray) -> FaceMetrics:
            return FaceMetrics(
                distance_cm=54.2,
                iris_px=20.0,
                ipd_px=110.0,
                yaw_deg=0.0,
                ear=0.30,
                face_bbox=(0.3, 0.2, 0.7, 0.8),
                confidence=0.91,
            )

    calls = 0
    frame = np.full((120, 160, 3), 80, dtype=np.uint8)
    caps: list[FakeCap] = []

    def factory(_dev: str, _w: int, _h: int) -> FakeCap:
        nonlocal calls
        calls += 1
        c = FakeCap(opened=(calls >= 2), frame=frame)
        caps.append(c)
        return c

    sleeps: list[float] = []
    emitted: list[dict[str, object]] = []
    count = run_vision_loop(
        "/dev/video0",
        FakeTracker(),
        emitted.append,
        poll_hz=5.0,
        backoff_sec=15.0,
        max_frames=3,
        capture_factory=factory,
        v4l2_reader=lambda _d: V4L2AmbientInfo(),
        sleep_fn=sleeps.append,
    )
    assert count == 3
    assert emitted[0]["face_detected"] is False
    assert emitted[0]["confidence"] == 0.0
    assert emitted[0]["ambient_score"] == 0.5  # held, never forced to 0.0 on EBUSY
    assert 15.0 in sleeps  # backed off on EBUSY
    assert emitted[1]["face_detected"] is True
    assert emitted[1]["iris_px"] == 20.0
    assert set(emitted[1].keys()) == EXPECTED_TELEMETRY_KEYS | {"iris_px"}
    assert all(c.released for c in caps)
