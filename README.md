# ClearView Linux

Experimental, local-first adaptive optical-assist desktop prototype for Linux (Wayland-first, X11 fallback).

Explores whether real-time viewing-distance adaptation, ambient glare/backlight control, low-glare dark-slate polarity, subtle directional edge pre-emphasis, and dynamic letter/word tracking can improve unaided screen text legibility — **without increasing `font-size`**.

> **Status: Parked Experiment.** All 5 planned phases, code-review fixes, and an experimental font/scale lab are implemented and tested. Live testing showed two clear takeaways:
> 1. **What helped:** Calibrated light-on-dark-slate polarity + glare/backlight clamping consistently reduced veiling glare and halation.
> 2. **What hit flat-panel physics:** Neither 1-px directional pre-emphasis nor modest font-size scaling eliminated monocular corneal astigmatic ghosting on a flat 2D LCD. A flat panel cannot emit negative light or separate angular rays inside a single pupil, so software filtering cannot replace refractive optics.

- Detailed specification: [ClearView-Linux-Agent-Handover.md](./ClearView-Linux-Agent-Handover.md)
- Engineering plan: [IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md)
- Standalone font/scale test harness: [legibility-lab.html](./legibility-lab.html)

---

## Architecture

```text
  Webcam (/dev/video0, RAM only)
        │
        ▼
┌───────────────────┐   ws://127.0.0.1:47821   ┌───────────────────────────┐
│ clearview-vision  │ ───────────────────────► │     clearview-daemon      │
│ (Python 3.12,     │   Telemetry JSON         │ (Rust/Tokio, control loop │
│  MediaPipe Tasks, │                          │  + WS hub + 0600 Unix     │
│  V4L2 ambient)    │ ◄── ~/.config/clearview/ │    socket + SIGHUP reload)│
└───────────────────┘        profile.json      └──────┬────────────┬───────┘
                                                      │            │
                        ┌─────────────────────────────┤            ├──► Backlight (sysfs →
                        │ OpticalState JSON           │            │      systemd-logind →
                        ▼                             ▼            │      brightnessctl) +
               ┌─────────────────┐          ┌─────────────────┐    │      ddcutil
               │  clearview-ui   │          │ clearview-webext│    │
               │ (eframe / wgpu  │          │ (MV3 Chrome &   │    │
               │  shader, wizard,│          │  Firefox ext:   │    │
               │  blind A/B,     │          │  polarity +     │    │
               │  Window Reader) │          │  tracking + SVG)│    │
               └─────────────────┘          └─────────────────┘    │
```

- **WebSocket:** `ws://127.0.0.1:47821` (localhost-only, rejects `http://` / `https://` `Origin` headers to block CSWSH).
- **Unix socket:** `$XDG_RUNTIME_DIR/clearview.sock` (`0600` permissions).
- **Shared profile:** `~/.config/clearview/profile.json` (atomic writes, hot-reloaded on `SIGHUP` in daemon and mtime change in vision).

---

## Modules

| Component | Path | Language / Stack | Responsibility |
| --- | --- | --- | --- |
| `clearview-common` | `common/` | Rust (`serde`) | Shared `Telemetry`, `OpticalState`, `Profile` v1 schemas, sanitization, atomic profile IO, `hex_to_srgb_luma` |
| `clearview-vision` | `vision/` | Python 3.12, MediaPipe Tasks, NumPy, `websockets` | Local-only iris distance + 50 cm `fx_px` calibration, IPD yaw fallback, peripheral Rec. 709 luma + V4L2 `fcntl.ioctl` exposure/privacy reader, EAR blink/squint fatigue signal, EMA + hysteresis filter |
| `clearview-daemon` | `daemon/` | Rust, Tokio, `tokio-tungstenite`, `zbus` | Piecewise-linear distance curve + dark-room glare clamp, slewed backlight actuator (`sysfs -> systemd-logind D-Bus -> brightnessctl`) with 15-min manual-override pause, graceful `ddcutil` actuator, IPC hub |
| `clearview-ui` | `ui/` | Rust, `eframe` / `wgpu`, `ab_glyph`, `ashpd`, GStreamer | 64-byte WGSL directional optical shader (bit-exact raw bypass when `strength == 0`), CSS `em` HiDPI text rasterizer, guided 4-step calibration wizard, 10-trial randomized blind A/B test, targeted Wayland Window Reader |
| `clearview-webext` | `webext/` | TypeScript, esbuild, MV3 | Chrome + Firefox extension: bright-page (`luma > 0.7`) dark-slate polarity preserving media/canvas/SVG, dynamic `letter-spacing`/`word-spacing` (zero `font-size` edits), per-domain disable, opt-in SVG `<feConvolveMatrix>` |
| Packaging | `packaging/` | systemd, udev | User service units (`clearview-daemon.service`, `clearview-vision.service`) and optional backlight udev rule (`90-clearview-backlight.rules`) |
| Legibility Lab | `legibility-lab.html` | HTML/CSS/JS | Standalone browser page for A/B testing font family, weight, tracking, and scale independently of the daemon |

---

## Prerequisites

- **OS:** Linux (tested on Arch/Manjaro with KDE Plasma Wayland; X11 fallback supported).
- **Rust:** `rustc` / `cargo` (edition 2021).
- **Python:** `uv` with Python `3.11` or `3.12` (MediaPipe wheels do not support 3.14 yet).
- **Node:** `pnpm` (or `npm`) for building `webext/`.
- **System libraries (for `clearview-ui` Window Reader):** PipeWire + `xdg-desktop-portal` + GStreamer 1.x (`pipewiresrc`, `gstreamer-video-1.0`, `gstreamer-app-1.0`). No `clang`/`libclang` required.
- **Optional:** `ddcutil` for external monitor brightness; `brightnessctl` if neither direct sysfs nor `systemd-logind` D-Bus is available.

---

## Quick Start

### 1. Run tests
```bash
cargo test --workspace
uv --directory vision run pytest -v
cd webext && pnpm install && pnpm typecheck && pnpm build && pnpm test
```
(Optional GPU smoke test: `cargo run -p clearview-ui -- --smoke-frames 15`.)

### 2. Run the live stack locally
```bash
# Terminal 1 — daemon (IPC + backlight/DDC control)
cargo run -p clearview-daemon

# Terminal 2 — vision worker (RAM-only webcam telemetry)
uv --directory vision run clearview-vision --send-ws

# Terminal 3 — desktop UI (wizard, shader sandbox, blind A/B, Window Reader)
cargo run -p clearview-ui
```
On first run, `clearview-vision` downloads MediaPipe's `face_landmarker.task` (~3.8 MB) with a 30 s timeout and SHA-256 verification into `~/.local/share/clearview/models/face_landmarker.task`.

### 3. Load the browser extension
- **Chrome / Chromium:** open `chrome://extensions` → enable **Developer mode** → **Load unpacked** → select `webext/dist/chrome`.
- **Firefox:** open `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on** → select `webext/dist/firefox/manifest.json`.

### 4. Try the standalone Legibility Lab
Open [legibility-lab.html](./legibility-lab.html) directly in a browser (no daemon required). If *Atkinson Hyperlegible Next* / *Mono* are installed locally, the `@font-face` rules pick them up automatically via `local(...)`.

### 5. Install `systemd --user` services (optional)
```bash
cargo build --workspace --release
mkdir -p ~/.local/bin ~/.config/systemd/user
install -m 755 target/release/clearview-daemon ~/.local/bin/
install -m 755 target/release/clearview-ui ~/.local/bin/
install -m 644 packaging/clearview-daemon.service packaging/clearview-vision.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now clearview-daemon clearview-vision
```
For direct sysfs backlight writes without D-Bus/logind:
```bash
sudo cp packaging/90-clearview-backlight.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
```
Shortcut recipes for common tasks are in [Justfile](./Justfile).

---

## Core Workflows (`clearview-ui`)

1. **Guided 4-Step Calibration Wizard (`ui/src/wizard.rs`):**
   - Step 1: 50 cm focal-length calibration (`fx_px`) using live `get_telemetry` from the daemon (avoids `EBUSY` camera contention with `clearview-vision`).
   - Step 2: Starburst chart to estimate ghosting axis angle (`ghost_axis_deg`).
   - Step 3: Six anti-glare dark-slate polarity presets (`PALETTE_PRESETS`).
   - Step 4: Live preview sliders for strength/tracking saved atomically to `profile.json`.
2. **Blind A/B Verifier (`ui/src/blind_test.rs`):**
   - 10 randomized trials comparing optical assist vs raw unfiltered output (`strength = 0.0`), reporting an exact upper-tail binomial p-value (`binomial_upper_tail`).
3. **Wayland Window Reader (`ui/src/reader.rs`):**
   - Uses `ashpd` with `SourceType::WINDOW` only (never full-monitor capture) → GStreamer `pipewiresrc ! videoconvert ! appsink` → `wgpu` texture.
   - Supports scrollable `1:1` native-pixel viewing and auto-darkening only bright windows (`estimate_frame_median_luma > 0.55`).

---

## Privacy & Security

- **Camera frames stay in RAM:** never written to disk, logged, or transmitted over any network.
- **No recursive capture:** Window Reader requests `SourceType::WINDOW` strictly.
- **Localhost IPC hardening:** WebSocket binds to `127.0.0.1:47821` and rejects `http://` / `https://` `Origin` headers; Unix socket is created `0600`.
- **Verified model download:** `ensure_model` checks timeout + expected SHA-256 digest before saving `face_landmarker.task`.

---

## Guide for AI Agents

This section gives coding agents an accurate map of invariants, entrypoints, contracts, and gotchas so changes stay surgical and verified.

### Codebase Map

| File | Key Symbols | Notes |
| --- | --- | --- |
| `common/src/lib.rs` | `Telemetry`, `OpticalState`, `Profile`, `CameraConfig`, `DistancePoint`, `OpticsConfig`, `BacklightConfig`, `sanitize_profile`, `save_profile_atomic`, `load_or_create_profile`, `load_profile_or_default`, `reload_profile`, `hex_to_srgb_luma` | Single source of truth for Rust config/IPC types and atomic IO |
| `vision/src/clearview_vision/main.py` | `cli`, `parse_args`, `run_vision_loop`, `_run_calibrate_50cm`, `_WsPublisher`, `open_camera` | Entrypoint; handles 15 s `EBUSY` backoff and 2 s `profile.json` mtime reload |
| `vision/src/clearview_vision/tracker.py` | `FaceTracker`, `FatigueTracker`, `FaceMetrics`, `calibrate_fx_px`, `estimate_distance_cm`, `estimate_distance_ipd_cm`, `compute_ear`, `extract_face_metrics` | MediaPipe `RunningMode.VIDEO` tracker + yaw IPD fallback |
| `vision/src/clearview_vision/ambient.py` | `read_v4l2_ambient`, `compute_peripheral_luma`, `compute_ambient_score`, `V4L2AmbientInfo` | Stdlib `fcntl.ioctl` V4L2 reader + face-masked Rec. 709 luma |
| `vision/src/clearview_vision/filter.py` | `TelemetryFilter` | EMA smoothing + hysteresis deadband; holds last valid ambient score on `None` |
| `vision/src/clearview_vision/model.py` | `default_model_path`, `ensure_model` | Timeout + SHA-256 verified MediaPipe model fetcher |
| `daemon/src/main.rs` | binary entrypoint | Signal handling (`SIGHUP` hot-reload), Tokio loop wiring |
| `daemon/src/control.rs` | `ControlEngine`, `interpolate_curve`, `compute_target_backlight_pct`, `compute_optical_state`, `should_broadcast` | Pure control math + state diff gating |
| `daemon/src/ipc.rs` | `DaemonCommand`, `is_allowed_origin`, `spawn_unix_server` | WS hub + CSWSH guard + `get_telemetry` unicast + Unix socket |
| `daemon/src/actuators/backlight.rs` | `LinuxBacklight`, `BacklightController`, `StepOutcome`, `MAX_STEP_PCT`, `STEP_INTERVAL`, `MANUAL_OVERRIDE_PAUSE` | `sysfs -> logind D-Bus (direct call_method) -> brightnessctl` |
| `daemon/src/actuators/ddc.rs` | `DdcController` | Graceful `ddcutil` wrapper for external displays |
| `ui/shaders/optical_assist.wgsl` | WGSL vertex + fragment shader | 64-byte `OpticalParams` incl. `uv_rect` and `output_is_srgb` |
| `ui/src/shader.rs` | `OpticalParams`, `compute_uv_rect`, `build_params`, `OpticalPipeline`, `OpticalPaintCallback` | Raw bypass when `strength == 0.0`; scrolled 1:1 UV cropping |
| `ui/src/text_raster.rs` | `BASE_CSS_PX`, `RasterConfig`, `load_system_font`, `rasterize_paragraph` | True CSS `em` HiDPI text rasterization |
| `ui/src/wizard.rs` | `PALETTE_PRESETS`, `CalibrationJob`, `WizardState`, `draw_starburst` | 4-step guided calibration UI |
| `ui/src/blind_test.rs` | `TOTAL_TRIALS`, `BlindMode`, `BlindChoice`, `BlindTrial`, `BlindTestState`, `binomial_upper_tail` | Randomized 10-trial A/B verifier |
| `ui/src/reader.rs` | `CapturedFrame`, `ReaderStatus`, `estimate_frame_median_luma`, `pack_rgba_tight`, `fit_aspect_rect`, `attach_appsink_callback`, `WindowReader` | `ashpd` window portal + GStreamer PipeWire appsink |
| `ui/src/ws_client.rs` | `DaemonClient` | Non-blocking WS client for `clearview-ui` |
| `webext/src/optics.ts` | `OpticalState`, `ExtensionSettings`, `isBrightPage`, `isDomainDisabled`, `buildDirectionalKernel`, `buildOpticalCss`, `relativeLuma` | Pure logic covered by `node --test` |
| `webext/src/background.ts` | MV3 service worker | WS reconnect + backoff + `chrome.alarms` keepalive |
| `webext/src/content.ts` | content script | Layout-safe dark-slate CSS + tracking + scoped SVG filter |
| `webext/src/popup.ts` / `popup.html` | popup UI | Per-domain toggle, force-dark, opt-in directional filter |
| `webext/build.mjs` | esbuild script | Emits `dist/chrome/` and `dist/firefox/` |

### Hard Invariants (Do Not Violate)

1. **No `font-size` scaling as a legibility filter** in `clearview-ui` or `clearview-webext` (keep scaling experiments isolated to `legibility-lab.html`).
2. **No full 2D PSF deconvolution** (raises black floor and destroys contrast on emissive flat panels).
3. **No full-monitor recursive PipeWire capture** (`SourceType::WINDOW` only).
4. **No webcam frame persistence or network egress** (strictly in RAM).
5. **Bit-exact raw bypass** in `optical_assist.wgsl` when `strength == 0.0` (required for valid blind A/B testing).

### Known Pitfalls & Platform Quirks

- **Python version & OpenCV:** `vision/pyproject.toml` pins `requires-python = ">=3.11,<3.13"`. Do **not** add `opencv-python-headless` alongside MediaPipe's `opencv-contrib-python` — removing one wipes shared `cv2/` files.
- **Backlight manual override:** Compare against sysfs `brightness`, never `actual_brightness` (AMD ABM causes drift that triggers false override pauses).
- **`ab_glyph` sizing:** `PxScale::from(px)` sets `(ascent - descent)`, not CSS `em`. Multiply by `font.height_unscaled() / units_per_em`.
- **Camera contention / privacy shutter:** On `EBUSY` or `V4L2_CID_PRIVACY == 1`, emit `raw_ambient_score = None` so `TelemetryFilter` holds the last valid score instead of dimming the screen.
- **Low-Hz blink metrics:** `dry_eye_risk` is gated to `poll_hz >= 4.0` to avoid false positives at the default 2.0 Hz VIDEO cadence.
- **Daemon `set_enabled(false)`:** Must gate both `backlight.step()` and `ddc.apply_pct()`.

### Verification Gates

```bash
cargo test --workspace
cargo run -p clearview-ui -q -- --smoke-frames 15
uv --directory vision run pytest -v
cd webext && pnpm typecheck && pnpm build && pnpm test
```

---

## License

Licensed under the [MIT License](./LICENSE).
