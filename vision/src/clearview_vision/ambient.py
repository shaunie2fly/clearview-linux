"""Ambient light estimation via peripheral Rec. 709 luma and V4L2 controls."""

from __future__ import annotations

import fcntl
import os
import struct
from dataclasses import dataclass

import numpy as np

VIDIOC_QUERYCTRL = 0xC0445624
VIDIOC_G_CTRL = 0xC008561B

V4L2_CID_GAIN = 0x00980913
V4L2_CID_EXPOSURE_ABSOLUTE = 0x009A0902
V4L2_CID_PRIVACY = 0x009A0910

V4L2_CTRL_FLAG_DISABLED = 0x0001
V4L2_CTRL_FLAG_INACTIVE = 0x0010

_QUERYCTRL_FMT = "II32siiiiI2I"
_CTRL_FMT = "Ii"


@dataclass(frozen=True)
class V4L2AmbientInfo:
    exposure_norm: float | None = None
    gain_norm: float | None = None
    privacy_closed: bool = False


def _query_and_get_ctrl(fd: int, ctrl_id: int, *, allow_inactive: bool = False) -> tuple[int, int, int] | None:
    buf = bytearray(struct.pack(_QUERYCTRL_FMT, ctrl_id, 0, b"", 0, 0, 0, 0, 0, 0, 0))
    try:
        fcntl.ioctl(fd, VIDIOC_QUERYCTRL, buf)
    except OSError:
        return None
    _, _, _, minimum, maximum, _, _, flags, _, _ = struct.unpack(_QUERYCTRL_FMT, buf)
    if flags & V4L2_CTRL_FLAG_DISABLED:
        return None
    if not allow_inactive and (flags & V4L2_CTRL_FLAG_INACTIVE):
        return None

    ctrl_buf = bytearray(struct.pack(_CTRL_FMT, ctrl_id, 0))
    try:
        fcntl.ioctl(fd, VIDIOC_G_CTRL, ctrl_buf)
    except OSError:
        return None
    _, value = struct.unpack(_CTRL_FMT, ctrl_buf)
    return value, minimum, maximum


def _normalize(val: int, minimum: int, maximum: int) -> float | None:
    if maximum <= minimum:
        return None
    return max(0.0, min(1.0, (val - minimum) / float(maximum - minimum)))


def read_v4l2_ambient(device: str) -> V4L2AmbientInfo:
    """Query V4L2 exposure, gain, and privacy controls without blocking capture."""
    try:
        fd = os.open(device, os.O_RDONLY | os.O_NONBLOCK)
    except OSError:
        return V4L2AmbientInfo()

    try:
        exp_norm: float | None = None
        gain_norm: float | None = None
        privacy_closed = False

        exp = _query_and_get_ctrl(fd, V4L2_CID_EXPOSURE_ABSOLUTE)
        if exp is not None:
            exp_norm = _normalize(*exp)

        gain = _query_and_get_ctrl(fd, V4L2_CID_GAIN)
        if gain is not None:
            gain_norm = _normalize(*gain)

        priv = _query_and_get_ctrl(fd, V4L2_CID_PRIVACY, allow_inactive=True)
        if priv is not None:
            privacy_closed = priv[0] == 1

        return V4L2AmbientInfo(
            exposure_norm=exp_norm,
            gain_norm=gain_norm,
            privacy_closed=privacy_closed,
        )
    finally:
        os.close(fd)


def compute_peripheral_luma(
    bgr_frame: np.ndarray,
    face_bbox: tuple[float, float, float, float] | None = None,
    margin_frac: float = 0.15,
) -> float:
    """Compute median Rec. 709 luma in [0, 1] outside an expanded face box."""
    if bgr_frame.size == 0:
        return 0.0
    sub = bgr_frame[::4, ::4].astype(np.float32)
    luma = (0.0722 * sub[:, :, 0] + 0.7152 * sub[:, :, 1] + 0.2126 * sub[:, :, 2]) / 255.0

    pixels = luma.reshape(-1)
    if face_bbox is not None:
        h, w = luma.shape
        x0, y0, x1, y1 = face_bbox
        bw = max(0.0, x1 - x0)
        bh = max(0.0, y1 - y0)
        mx = bw * margin_frac
        my = bh * margin_frac

        ix0 = max(0, int((x0 - mx) * w))
        iy0 = max(0, int((y0 - my) * h))
        ix1 = min(w, int(np.ceil((x1 + mx) * w)))
        iy1 = min(h, int(np.ceil((y1 + my) * h)))

        mask = np.ones((h, w), dtype=bool)
        if ix1 > ix0 and iy1 > iy0:
            mask[iy0:iy1, ix0:ix1] = False

        masked_pixels = luma[mask]
        if masked_pixels.size >= 0.05 * luma.size:
            pixels = masked_pixels

    return float(np.clip(np.median(pixels), 0.0, 1.0))


def compute_ambient_score(
    peripheral_luma: float,
    v4l2_info: V4L2AmbientInfo | None = None,
) -> float:
    """Combine peripheral luma with active V4L2 exposure/gain into [0, 1]."""
    score = max(0.0, min(1.0, float(peripheral_luma)))
    if v4l2_info is None:
        return score

    if v4l2_info.exposure_norm is not None:
        exp_brightness = 1.0 - max(0.0, min(1.0, v4l2_info.exposure_norm))
        if v4l2_info.gain_norm is not None:
            gain_brightness = 1.0 - max(0.0, min(1.0, v4l2_info.gain_norm))
            score = 0.55 * score + 0.30 * exp_brightness + 0.15 * gain_brightness
        else:
            score = 0.60 * score + 0.40 * exp_brightness
    elif v4l2_info.gain_norm is not None:
        gain_brightness = 1.0 - max(0.0, min(1.0, v4l2_info.gain_norm))
        score = 0.80 * score + 0.20 * gain_brightness

    return max(0.0, min(1.0, score))
