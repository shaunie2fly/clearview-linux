"""CLI entrypoint, camera capture loop with EBUSY backoff, and WS publisher."""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import signal
import sys
import time
from pathlib import Path
from typing import Any, Callable

import cv2
import numpy as np

from .ambient import compute_ambient_score, compute_peripheral_luma, read_v4l2_ambient
from .filter import TelemetryFilter
from .model import ensure_model
from .tracker import FaceTracker, FatigueTracker, calibrate_fx_px

DEFAULT_PROFILE = {
    "version": 1,
    "camera": {
        "device": "/dev/video0",
        "fx_px": 920.0,
        "ipd_mm": 64.0,
        "poll_hz": 2.0,
    },
    "optics": {
        "ghost_axis_deg": 90.0,
        "prefer_dark_mode": True,
        "bg_hex": "#16181D",
        "fg_hex": "#D6DAE2",
        "max_letter_spacing_em": 0.045,
        "distance_curve": [
            {"cm": 40, "sharpen": 0.45, "tracking_em": 0.035},
            {"cm": 55, "sharpen": 0.25, "tracking_em": 0.020},
            {"cm": 75, "sharpen": 0.55, "tracking_em": 0.045},
        ],
    },
    "backlight": {
        "min_pct": 20,
        "max_pct": 85,
        "glare_clamp_dark_room_pct": 40,
    },
}


def default_profile_path() -> Path:
    xdg = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg).expanduser() if xdg else Path.home() / ".config"
    return base / "clearview" / "profile.json"


def load_profile(path: Path | None = None) -> dict[str, Any]:
    target = (path or default_profile_path()).expanduser()
    if not target.is_file():
        return json.loads(json.dumps(DEFAULT_PROFILE))
    try:
        data = json.loads(target.read_text(encoding="utf-8"))
        if not isinstance(data, dict):
            raise ValueError("profile root must be object")
        return data
    except Exception as exc:
        print(f"clearview-vision: ignoring invalid profile {target}: {exc}", file=sys.stderr)
        return json.loads(json.dumps(DEFAULT_PROFILE))


def save_profile_fx(fx_px: float, path: Path | None = None) -> Path:
    target = (path or default_profile_path()).expanduser()
    profile = load_profile(target)
    camera = profile.setdefault("camera", {})
    camera["fx_px"] = round(float(fx_px), 2)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(profile, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, target)
    return target


def open_camera(device: str, width: int, height: int, fps: int = 5) -> cv2.VideoCapture:
    cap = cv2.VideoCapture(device, cv2.CAP_V4L2)
    if cap.isOpened():
        cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, float(width))
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, float(height))
        cap.set(cv2.CAP_PROP_FPS, float(fps))
        cap.set(cv2.CAP_PROP_BUFFERSIZE, 1.0)
    return cap


def _sleep_interruptible(duration: float, stop_flag: Callable[[], bool]) -> None:
    end = time.monotonic() + max(0.0, duration)
    while not stop_flag():
        rem = end - time.monotonic()
        if rem <= 0.0:
            return
        time.sleep(min(0.1, rem))


def run_vision_loop(
    device: str,
    tracker: Any,
    emit: Callable[[dict[str, object]], None],
    *,
    poll_hz: float = 3.0,
    width: int = 640,
    height: int = 480,
    backoff_sec: float = 15.0,
    max_frames: int | None = None,
    stop_flag: Callable[[], bool] = lambda: False,
    capture_factory: Callable[[str, int, int], Any] | None = None,
    v4l2_reader: Callable[[str], Any] = read_v4l2_ambient,
    sleep_fn: Callable[[float], None] | None = None,
    profile_path: Path | None = None,
    watch_profile: bool = False,
) -> int:
    """Main capture & inference loop with clean EBUSY contention backoff."""
    hz = max(1.0, min(10.0, float(poll_hz)))
    period = 1.0 / hz
    factory = capture_factory or (lambda d, w, h: open_camera(d, w, h, fps=max(5, int(hz))))
    sleeper = sleep_fn or (lambda s: _sleep_interruptible(s, stop_flag))

    filt = TelemetryFilter()
    fatigue = FatigueTracker(poll_hz=hz)
    cap: Any | None = None
    emitted = 0
    prof_target = (profile_path or default_profile_path()).expanduser() if watch_profile else None
    last_prof_check = 0.0
    try:
        last_prof_mtime: float | None = prof_target.stat().st_mtime if prof_target is not None else None
    except OSError:
        last_prof_mtime = None

    try:
        while not stop_flag() and (max_frames is None or emitted < max_frames):
            tick_start = time.monotonic()
            if prof_target is not None and (tick_start - last_prof_check) >= 2.0:
                last_prof_check = tick_start
                try:
                    mtime = prof_target.stat().st_mtime
                except OSError:
                    mtime = None
                if mtime is not None and mtime != last_prof_mtime:
                    last_prof_mtime = mtime
                    prof = load_profile(prof_target)
                    cam_cfg = prof.get("camera", {})
                    if isinstance(cam_cfg, dict) and hasattr(tracker, "update_calibration"):
                        tracker.update_calibration(
                            float(cam_cfg.get("fx_px", 920.0)),
                            float(cam_cfg.get("ipd_mm", 64.0)),
                        )
            v4l2_info = v4l2_reader(device)

            if getattr(v4l2_info, "privacy_closed", False):
                if cap is not None:
                    cap.release()
                    cap = None
                rpm, dry_eye, squint = fatigue.update(tick_start, None)
                msg = filt.update(
                    now_sec=tick_start,
                    timestamp_ms=int(time.time() * 1000),
                    face_detected=False,
                    raw_distance_cm=None,
                    raw_ambient_score=None,
                    blink_rpm=rpm,
                    dry_eye_risk=dry_eye,
                    squint_detected=squint,
                    confidence=0.0,
                )
                emit(msg)
                emitted += 1
                sleeper(max(0.0, period - (time.monotonic() - tick_start)))
                continue

            if cap is None:
                try:
                    candidate = factory(device, width, height)
                except Exception as exc:
                    print(f"clearview-vision: camera open error on {device}: {exc}", file=sys.stderr)
                    candidate = None

                if candidate is None or not candidate.isOpened():
                    if candidate is not None:
                        candidate.release()
                    print(
                        f"clearview-vision: {device} unavailable/EBUSY; backing off {backoff_sec:.1f}s",
                        file=sys.stderr,
                    )
                    rpm, dry_eye, squint = fatigue.update(tick_start, None)
                    msg = filt.update(
                        now_sec=tick_start,
                        timestamp_ms=int(time.time() * 1000),
                        face_detected=False,
                        raw_distance_cm=None,
                        raw_ambient_score=None,
                        blink_rpm=rpm,
                        dry_eye_risk=dry_eye,
                        squint_detected=squint,
                        confidence=0.0,
                    )
                    emit(msg)
                    emitted += 1
                    if max_frames is None or emitted < max_frames:
                        sleeper(backoff_sec)
                    continue
                cap = candidate

            ok, frame = cap.read()
            if not ok or frame is None:
                print(
                    f"clearview-vision: read failed/EBUSY on {device}; backing off {backoff_sec:.1f}s",
                    file=sys.stderr,
                )
                cap.release()
                cap = None
                rpm, dry_eye, squint = fatigue.update(tick_start, None)
                msg = filt.update(
                    now_sec=tick_start,
                    timestamp_ms=int(time.time() * 1000),
                    face_detected=False,
                    raw_distance_cm=None,
                    raw_ambient_score=None,
                    blink_rpm=rpm,
                    dry_eye_risk=dry_eye,
                    squint_detected=squint,
                    confidence=0.0,
                )
                emit(msg)
                emitted += 1
                if max_frames is None or emitted < max_frames:
                    sleeper(backoff_sec)
                continue

            metrics = tracker.detect(frame)
            if metrics is not None:
                periph = compute_peripheral_luma(frame, face_bbox=metrics.face_bbox)
                ambient = compute_ambient_score(periph, v4l2_info)
                rpm, dry_eye, squint = fatigue.update(tick_start, metrics.ear)
                raw_iris = metrics.iris_px if abs(metrics.yaw_deg) <= 15.0 else None
                msg = filt.update(
                    now_sec=tick_start,
                    timestamp_ms=int(time.time() * 1000),
                    face_detected=True,
                    raw_distance_cm=metrics.distance_cm,
                    raw_ambient_score=ambient,
                    blink_rpm=rpm,
                    dry_eye_risk=dry_eye,
                    squint_detected=squint,
                    confidence=metrics.confidence,
                    raw_iris_px=raw_iris,
                )
            else:
                periph = compute_peripheral_luma(frame, face_bbox=None)
                ambient = compute_ambient_score(periph, v4l2_info)
                rpm, dry_eye, squint = fatigue.update(tick_start, None)
                msg = filt.update(
                    now_sec=tick_start,
                    timestamp_ms=int(time.time() * 1000),
                    face_detected=False,
                    raw_distance_cm=None,
                    raw_ambient_score=ambient,
                    blink_rpm=rpm,
                    dry_eye_risk=dry_eye,
                    squint_detected=squint,
                    confidence=0.0,
                )

            emit(msg)
            emitted += 1
            sleeper(max(0.0, period - (time.monotonic() - tick_start)))
    finally:
        if cap is not None:
            cap.release()
    return emitted


def _run_calibrate_50cm(
    device: str,
    model_path: Path,
    width: int,
    height: int,
    ipd_mm: float,
    save_to_profile: bool,
    samples_needed: int = 15,
) -> int:
    tracker = FaceTracker(model_path=model_path, fx_px=920.0, ipd_mm=ipd_mm)
    cap = open_camera(device, width, height, fps=10)
    if not cap.isOpened():
        cap.release()
        tracker.close()
        print(f"clearview-vision: cannot open {device} for calibration", file=sys.stderr)
        return 1

    print(
        f"Hold face ~50 cm from camera. Collecting {samples_needed} valid frames...",
        file=sys.stderr,
    )
    iris_samples: list[float] = []
    try:
        deadline = time.monotonic() + 30.0
        while len(iris_samples) < samples_needed and time.monotonic() < deadline:
            ok, frame = cap.read()
            if not ok or frame is None:
                time.sleep(0.1)
                continue
            metrics = tracker.detect(frame)
            if metrics is not None and abs(metrics.yaw_deg) <= 15.0 and metrics.iris_px > 2.0:
                iris_samples.append(metrics.iris_px)
            time.sleep(0.1)
    finally:
        cap.release()
        tracker.close()

    if len(iris_samples) < 5:
        print(
            f"clearview-vision: calibration failed (only {len(iris_samples)} valid frames)",
            file=sys.stderr,
        )
        return 1

    median_iris_px = float(np.median(iris_samples))
    fx_px = calibrate_fx_px(median_iris_px)
    result: dict[str, object] = {
        "samples": len(iris_samples),
        "median_iris_px": round(median_iris_px, 2),
        "fx_px": round(fx_px, 2),
    }
    if save_to_profile:
        saved = save_profile_fx(fx_px)
        result["profile_saved"] = str(saved)
    print(json.dumps(result), flush=True)
    return 0


class _WsPublisher:
    def __init__(self, ws_url: str) -> None:
        self._ws_url = ws_url
        self._queue: asyncio.Queue[str] = asyncio.Queue(maxsize=4)
        self._stopped = False

    def publish_threadsafe(self, loop: asyncio.AbstractEventLoop, payload: str) -> None:
        def _enqueue() -> None:
            if self._queue.full():
                try:
                    self._queue.get_nowait()
                except asyncio.QueueEmpty:
                    pass
            try:
                self._queue.put_nowait(payload)
            except asyncio.QueueFull:
                pass

        loop.call_soon_threadsafe(_enqueue)

    def stop(self) -> None:
        self._stopped = True

    async def run(self) -> None:
        import websockets

        delay = 1.0
        while not self._stopped:
            try:
                async with websockets.connect(self._ws_url, ping_interval=15.0) as ws:
                    delay = 1.0
                    while not self._stopped:
                        try:
                            msg = await asyncio.wait_for(self._queue.get(), timeout=0.5)
                        except asyncio.TimeoutError:
                            continue
                        await ws.send(msg)
            except Exception as exc:
                if self._stopped:
                    return
                print(
                    f"clearview-vision: WS disconnected ({exc}); retry in {delay:.1f}s",
                    file=sys.stderr,
                )
                await asyncio.sleep(delay)
                delay = min(5.0, delay * 2.0)


def _run_with_ws(args: argparse.Namespace, model_path: Path, stop_state: list[bool]) -> None:
    async def _main() -> None:
        loop = asyncio.get_running_loop()
        publisher = _WsPublisher(args.ws_url)
        pub_task = asyncio.create_task(publisher.run())
        tracker = FaceTracker(model_path=model_path, fx_px=args.fx_px, ipd_mm=args.ipd_mm)

        def _emit(msg: dict[str, object]) -> None:
            line = json.dumps(msg)
            if args.debug_stdout:
                print(line, flush=True)
            publisher.publish_threadsafe(loop, line)

        try:
            await asyncio.to_thread(
                run_vision_loop,
                args.device,
                tracker,
                _emit,
                poll_hz=args.hz,
                width=args.width,
                height=args.height,
                backoff_sec=args.backoff_sec,
                max_frames=args.max_frames,
                stop_flag=lambda: stop_state[0],
                watch_profile=True,
            )
        finally:
            publisher.stop()
            tracker.close()
            try:
                await asyncio.wait_for(pub_task, timeout=2.0)
            except asyncio.TimeoutError:
                pub_task.cancel()

    asyncio.run(_main())


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    profile = load_profile()
    cam = profile.get("camera", {}) if isinstance(profile.get("camera"), dict) else {}

    parser = argparse.ArgumentParser(prog="clearview-vision")
    parser.add_argument("--device", default=cam.get("device", "/dev/video0"))
    parser.add_argument("--fx-px", type=float, default=float(cam.get("fx_px", 920.0)))
    parser.add_argument("--ipd-mm", type=float, default=float(cam.get("ipd_mm", 64.0)))
    parser.add_argument("--hz", type=float, default=float(cam.get("poll_hz", 2.0)))
    parser.add_argument("--width", type=int, default=640)
    parser.add_argument("--height", type=int, default=480)
    parser.add_argument("--ws-url", default="ws://127.0.0.1:47821")
    parser.add_argument("--model", type=Path, default=None)
    parser.add_argument("--debug-stdout", action="store_true")
    parser.add_argument("--send-ws", action="store_true")
    parser.add_argument("--calibrate-50cm", action="store_true")
    parser.add_argument("--save-profile", action="store_true")
    parser.add_argument("--backoff-sec", type=float, default=15.0)
    parser.add_argument("--max-frames", type=int, default=None)
    return parser.parse_args(argv)


def cli(argv: list[str] | None = None) -> None:
    args = parse_args(argv)
    model_path = ensure_model(args.model)

    if args.calibrate_50cm:
        raise SystemExit(
            _run_calibrate_50cm(
                device=args.device,
                model_path=model_path,
                width=args.width,
                height=args.height,
                ipd_mm=args.ipd_mm,
                save_to_profile=args.save_profile,
            )
        )

    stop_state = [False]

    def _handle_stop(_signum: int, _frame: object) -> None:
        stop_state[0] = True

    signal.signal(signal.SIGINT, _handle_stop)
    signal.signal(signal.SIGTERM, _handle_stop)

    if args.debug_stdout and not args.send_ws:
        tracker = FaceTracker(model_path=model_path, fx_px=args.fx_px, ipd_mm=args.ipd_mm)
        try:
            run_vision_loop(
                args.device,
                tracker,
                lambda msg: print(json.dumps(msg), flush=True),
                poll_hz=args.hz,
                width=args.width,
                height=args.height,
                backoff_sec=args.backoff_sec,
                max_frames=args.max_frames,
                stop_flag=lambda: stop_state[0],
                watch_profile=True,
            )
        finally:
            tracker.close()
        return

    _run_with_ws(args, model_path, stop_state)


if __name__ == "__main__":
    cli()
