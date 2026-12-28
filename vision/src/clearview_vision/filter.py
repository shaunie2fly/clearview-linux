"""EMA smoothing and hysteresis deadband gating for telemetry messages."""

from __future__ import annotations


class TelemetryFilter:
    def __init__(
        self,
        alpha: float = 0.2,
        distance_deadband_cm: float = 3.0,
        ambient_deadband: float = 0.08,
        sustain_sec: float = 2.5,
    ) -> None:
        self._alpha = alpha
        self._distance_deadband_cm = distance_deadband_cm
        self._ambient_deadband = ambient_deadband
        self._sustain_sec = sustain_sec

        self._ema_dist: float | None = None
        self._ema_amb: float | None = None
        self._latched_dist: float = 55.0
        self._latched_amb: float = 0.5
        self._dist_pending_since: float | None = None
        self._amb_pending_since: float | None = None
        self._dist_seeded = False
        self._amb_seeded = False

    def update(
        self,
        now_sec: float,
        timestamp_ms: int,
        face_detected: bool,
        raw_distance_cm: float | None,
        raw_ambient_score: float | None,
        blink_rpm: float,
        dry_eye_risk: bool,
        squint_detected: bool,
        confidence: float,
        raw_iris_px: float | None = None,
    ) -> dict[str, object]:
        # Hold the last valid ambient score when no camera frame was captured (EBUSY / privacy shutter).
        if raw_ambient_score is not None:
            clamped_amb = max(0.0, min(1.0, float(raw_ambient_score)))
            if not self._amb_seeded:
                self._ema_amb = clamped_amb
                self._latched_amb = clamped_amb
                self._amb_seeded = True
            else:
                assert self._ema_amb is not None
                self._ema_amb = self._alpha * clamped_amb + (1.0 - self._alpha) * self._ema_amb
                if abs(self._ema_amb - self._latched_amb) > self._ambient_deadband:
                    if self._amb_pending_since is None:
                        self._amb_pending_since = now_sec
                    elif (now_sec - self._amb_pending_since) >= self._sustain_sec:
                        self._latched_amb = self._ema_amb
                        self._amb_pending_since = None
                else:
                    self._amb_pending_since = None
        else:
            self._amb_pending_since = None

        if face_detected and raw_distance_cm is not None:
            dist = float(raw_distance_cm)
            if not self._dist_seeded:
                self._ema_dist = dist
                self._latched_dist = dist
                self._dist_seeded = True
            else:
                assert self._ema_dist is not None
                self._ema_dist = self._alpha * dist + (1.0 - self._alpha) * self._ema_dist
                if abs(self._ema_dist - self._latched_dist) > self._distance_deadband_cm:
                    if self._dist_pending_since is None:
                        self._dist_pending_since = now_sec
                    elif (now_sec - self._dist_pending_since) >= self._sustain_sec:
                        self._latched_dist = self._ema_dist
                        self._dist_pending_since = None
                else:
                    self._dist_pending_since = None
        else:
            self._dist_pending_since = None

        msg: dict[str, object] = {
            "type": "telemetry",
            "timestamp_ms": int(timestamp_ms),
            "face_detected": bool(face_detected),
            "distance_cm": round(self._latched_dist, 1),
            "ambient_score": round(self._latched_amb, 3),
            "blink_rpm": round(float(blink_rpm), 1),
            "dry_eye_risk": bool(dry_eye_risk),
            "squint_detected": bool(squint_detected),
            "confidence": round(max(0.0, min(1.0, float(confidence))), 2),
        }
        if face_detected and raw_iris_px is not None:
            msg["iris_px"] = round(float(raw_iris_px), 2)
        return msg
