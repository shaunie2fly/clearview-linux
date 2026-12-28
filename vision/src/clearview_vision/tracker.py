"""MediaPipe Face Landmarker distance, yaw, EAR, and fatigue tracking."""

from __future__ import annotations

import math
import time
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol, Sequence

import cv2
import numpy as np

IRIS_DIAMETER_MM = 11.7
LEFT_IRIS_LEFT = 469
LEFT_IRIS_RIGHT = 471
RIGHT_IRIS_LEFT = 474
RIGHT_IRIS_RIGHT = 476
LEFT_IRIS_CENTER = 468
RIGHT_IRIS_CENTER = 473

LEFT_EYE_EAR = (33, 133, 160, 158, 144, 153)
RIGHT_EYE_EAR = (263, 362, 387, 385, 373, 380)

YAW_FALLBACK_DEG = 25.0


class LandmarkLike(Protocol):
    x: float
    y: float
    z: float


@dataclass(frozen=True)
class FaceMetrics:
    distance_cm: float
    iris_px: float
    ipd_px: float
    yaw_deg: float
    ear: float
    face_bbox: tuple[float, float, float, float]
    confidence: float


def _dist2d(a: tuple[float, float], b: tuple[float, float]) -> float:
    return math.hypot(a[0] - b[0], a[1] - b[1])


def calibrate_fx_px(iris_px_at_50cm: float) -> float:
    if iris_px_at_50cm <= 0.0:
        raise ValueError("iris_px_at_50cm must be > 0")
    return (500.0 * iris_px_at_50cm) / IRIS_DIAMETER_MM


def estimate_distance_cm(iris_px: float, fx_px: float) -> float:
    if iris_px <= 0.0 or fx_px <= 0.0:
        raise ValueError("iris_px and fx_px must be > 0")
    return (fx_px * IRIS_DIAMETER_MM) / (iris_px * 10.0)


def estimate_distance_ipd_cm(ipd_px: float, fx_px: float, ipd_mm: float) -> float:
    if ipd_px <= 0.0 or fx_px <= 0.0 or ipd_mm <= 0.0:
        raise ValueError("ipd_px, fx_px, and ipd_mm must be > 0")
    return (fx_px * ipd_mm) / (ipd_px * 10.0)


def compute_ear(
    p_outer: tuple[float, float],
    p_inner: tuple[float, float],
    p_up1: tuple[float, float],
    p_up2: tuple[float, float],
    p_dn1: tuple[float, float],
    p_dn2: tuple[float, float],
) -> float:
    horiz = _dist2d(p_outer, p_inner)
    if horiz <= 1e-6:
        return 0.0
    vert = _dist2d(p_up1, p_dn1) + _dist2d(p_up2, p_dn2)
    return vert / (2.0 * horiz)


def estimate_yaw_deg_from_matrix(matrix: np.ndarray | Sequence[Sequence[float]] | None) -> float:
    if matrix is None:
        return 0.0
    m = np.asarray(matrix, dtype=np.float64)
    if m.shape[0] < 3 or m.shape[1] < 3:
        return 0.0
    return math.degrees(math.atan2(float(m[0, 2]), float(m[2, 2])))


def extract_face_metrics(
    landmarks: Sequence[LandmarkLike],
    width: int,
    height: int,
    fx_px: float,
    ipd_mm: float,
    yaw_deg: float,
) -> FaceMetrics | None:
    if len(landmarks) < 477 or width <= 0 or height <= 0:
        return None

    def pt(idx: int) -> tuple[float, float]:
        lm = landmarks[idx]
        return (float(lm.x) * width, float(lm.y) * height)

    left_iris = _dist2d(pt(LEFT_IRIS_LEFT), pt(LEFT_IRIS_RIGHT))
    right_iris = _dist2d(pt(RIGHT_IRIS_LEFT), pt(RIGHT_IRIS_RIGHT))
    iris_px = 0.5 * (left_iris + right_iris)
    ipd_px = _dist2d(pt(LEFT_IRIS_CENTER), pt(RIGHT_IRIS_CENTER))

    if abs(yaw_deg) <= YAW_FALLBACK_DEG and iris_px > 1.0:
        distance_cm = estimate_distance_cm(iris_px, fx_px)
    elif ipd_px > 5.0:
        distance_cm = estimate_distance_ipd_cm(ipd_px, fx_px, ipd_mm)
    elif iris_px > 1.0:
        distance_cm = estimate_distance_cm(iris_px, fx_px)
    else:
        return None

    left_ear = compute_ear(*(pt(i) for i in LEFT_EYE_EAR))
    right_ear = compute_ear(*(pt(i) for i in RIGHT_EYE_EAR))
    ear = 0.5 * (left_ear + right_ear)

    xs = [float(lm.x) for lm in landmarks]
    ys = [float(lm.y) for lm in landmarks]
    bbox = (
        max(0.0, min(1.0, min(xs))),
        max(0.0, min(1.0, min(ys))),
        max(0.0, min(1.0, max(xs))),
        max(0.0, min(1.0, max(ys))),
    )

    yaw_factor = max(0.2, 1.0 - max(0.0, abs(yaw_deg) - 10.0) / 60.0)
    iris_max = max(left_iris, right_iris, 1e-6)
    sym_factor = min(left_iris, right_iris) / iris_max
    confidence = max(0.0, min(1.0, yaw_factor * (0.5 + 0.5 * sym_factor)))

    return FaceMetrics(
        distance_cm=distance_cm,
        iris_px=iris_px,
        ipd_px=ipd_px,
        yaw_deg=yaw_deg,
        ear=ear,
        face_bbox=bbox,
        confidence=confidence,
    )


class FatigueTracker:
    """Tracks EAR baseline, blink rate (rolling 60 s), dry-eye risk, and squinting."""

    def __init__(
        self,
        dry_eye_bpm_thresh: float = 8.0,
        dry_eye_sustain_sec: float = 180.0,
        squint_drop_frac: float = 0.20,
        squint_sustain_sec: float = 4.0,
        face_lost_reset_sec: float = 10.0,
        poll_hz: float = 2.0,
    ) -> None:
        self._dry_eye_bpm_thresh = dry_eye_bpm_thresh
        self._dry_eye_sustain_sec = dry_eye_sustain_sec
        self._squint_drop_frac = squint_drop_frac
        self._squint_sustain_sec = squint_sustain_sec
        self._face_lost_reset_sec = face_lost_reset_sec
        self._poll_hz = poll_hz

        self._blinks: deque[float] = deque()
        self._baseline_ear: float | None = None
        self._in_blink = False
        self._track_start: float | None = None
        self._last_face_time: float | None = None
        self._low_blink_since: float | None = None
        self._squint_since: float | None = None

    def update(self, now_sec: float, ear: float | None) -> tuple[float, bool, bool]:
        """Return (blink_rpm, dry_eye_risk, squint_detected)."""
        if ear is None:
            self._in_blink = False
            self._squint_since = None
            if (
                self._last_face_time is not None
                and (now_sec - self._last_face_time) > self._face_lost_reset_sec
            ):
                self._track_start = None
                self._low_blink_since = None
                self._blinks.clear()
            return self._current_rpm(now_sec), False, False

        if self._track_start is None:
            self._track_start = now_sec
        self._last_face_time = now_sec

        if self._baseline_ear is None:
            if ear > 0.15:
                self._baseline_ear = ear
        elif ear >= 0.85 * self._baseline_ear:
            # Slow EMA only when eye is clearly open so blinks/squints never drag baseline down.
            self._baseline_ear = 0.98 * self._baseline_ear + 0.02 * ear

        baseline = self._baseline_ear if self._baseline_ear is not None else 0.28
        blink_thresh = min(0.21, 0.70 * baseline)

        if ear < blink_thresh:
            if not self._in_blink:
                self._in_blink = True
                self._blinks.append(now_sec)
        else:
            self._in_blink = False

        cutoff = now_sec - 60.0
        while self._blinks and self._blinks[0] < cutoff:
            self._blinks.popleft()

        rpm = self._current_rpm(now_sec)
        elapsed = now_sec - self._track_start

        # Below 4 Hz, normal 150-300 ms blinks fall between frames and cause false dry-eye dimming.
        if self._poll_hz >= 4.0 and elapsed >= 15.0 and rpm < self._dry_eye_bpm_thresh:
            if self._low_blink_since is None:
                self._low_blink_since = now_sec
            dry_eye_risk = (now_sec - self._low_blink_since) > self._dry_eye_sustain_sec
        else:
            self._low_blink_since = None
            dry_eye_risk = False

        squint_thresh = (1.0 - self._squint_drop_frac) * baseline
        if ear < squint_thresh:
            if self._squint_since is None:
                self._squint_since = now_sec
            squint_detected = (now_sec - self._squint_since) > self._squint_sustain_sec
        else:
            self._squint_since = None
            squint_detected = False

        return rpm, dry_eye_risk, squint_detected

    def _current_rpm(self, now_sec: float) -> float:
        if self._track_start is None:
            return 0.0
        elapsed = now_sec - self._track_start
        if elapsed <= 0.0:
            return 0.0
        if elapsed >= 60.0:
            return float(len(self._blinks))
        if elapsed < 10.0:
            return 0.0
        return float(len(self._blinks)) * (60.0 / elapsed)


class FaceTracker:
    """Thin wrapper around MediaPipe Tasks Vision FaceLandmarker (in-RAM only)."""

    def __init__(self, model_path: Path, fx_px: float = 920.0, ipd_mm: float = 64.0) -> None:
        import mediapipe as mp
        from mediapipe.tasks.python import BaseOptions
        from mediapipe.tasks.python.vision import (
            FaceLandmarker,
            FaceLandmarkerOptions,
            RunningMode,
        )

        self._mp = mp
        self._fx_px = fx_px
        self._ipd_mm = ipd_mm
        self._last_ts_ms = 0

        options = FaceLandmarkerOptions(
            base_options=BaseOptions(model_asset_path=str(model_path)),
            running_mode=RunningMode.VIDEO,
            num_faces=1,
            output_facial_transformation_matrixes=True,
        )
        self._landmarker = FaceLandmarker.create_from_options(options)

    def detect(self, bgr_frame: np.ndarray) -> FaceMetrics | None:
        height, width = bgr_frame.shape[:2]
        rgb = cv2.cvtColor(bgr_frame, cv2.COLOR_BGR2RGB)
        mp_image = self._mp.Image(image_format=self._mp.ImageFormat.SRGB, data=rgb)
        ts_ms = max(self._last_ts_ms + 1, int(time.monotonic() * 1000))
        self._last_ts_ms = ts_ms
        result = self._landmarker.detect_for_video(mp_image, ts_ms)
        if not result.face_landmarks:
            return None

        yaw_deg = 0.0
        if result.facial_transformation_matrixes:
            yaw_deg = estimate_yaw_deg_from_matrix(result.facial_transformation_matrixes[0])

        return extract_face_metrics(
            result.face_landmarks[0],
            width=width,
            height=height,
            fx_px=self._fx_px,
            ipd_mm=self._ipd_mm,
            yaw_deg=yaw_deg,
        )

    def update_calibration(self, fx_px: float, ipd_mm: float) -> None:
        if fx_px > 0.0:
            self._fx_px = float(fx_px)
        if ipd_mm > 0.0:
            self._ipd_mm = float(ipd_mm)

    def close(self) -> None:
        self._landmarker.close()
