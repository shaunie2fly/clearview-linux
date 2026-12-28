# ClearView Linux — Implementation Plan

- **Handover spec (local copy):** [ClearView-Linux-Agent-Handover.md](./ClearView-Linux-Agent-Handover.md)

## Hard Engineering Constraints (DO NOT VIOLATE)

1. **NO Font-Size Scaling:** Do not solve legibility by zooming the UI or increasing `font-size`. All typographic relief must be layout-safe (polarity, contrast, tracking, stroke weight/grade).
2. **NO Full 2D PSF Deconvolution:** Standard flat-panel displays cannot emit negative light. Aggressive inverse-blur deconvolution raises the black floor to medium gray, destroying contrast and worsening legibility.
3. **NO Wayland Recursive Screen Capture:** Never capture the full monitor via PipeWire and render a full-screen shader overlay back onto the same monitor (infinite feedback loop).
4. **Local-First & Private:** Webcam frames must never be written to disk or sent over any network; frames stay strictly in RAM.

---

## Host Environment Audit (Verified)

| Area | Verified Host State |
| --- | --- |
| **OS / Session** | Manjaro Linux (Arch rolling), KDE Plasma Wayland (`XDG_SESSION_TYPE=wayland`, `XDG_CURRENT_DESKTOP=KDE`, `WAYLAND_DISPLAY=wayland-1`) |
| **GPU** | AMD Radeon 680M (`libvulkan_radeon.so`, `radeon_icd.json`, `/dev/dri/renderD128`) |
| **Webcam** | `/dev/video0` (`Integrated RGB Camera`, MJPG/YUYV up to 1920×1080 @ 30 fps; `user:<user>:rw-` ACL already granted; `V4L2_CID_PRIVACY` hardware shutter control readable; `exposure_time_absolute` inactive under `auto_exposure=3`; `gain` unsupported). `/dev/video2` is 8-bit greyscale IR (640×360) — keep `/dev/video0` default. |
| **Backlight** | `/sys/class/backlight/amdgpu_bl1` (`max_brightness=65535`, `scale=non-linear`, `type=raw`, root-owned `644`; `actual_brightness` drifts slightly from `brightness` due to AMD ABM/rounding). `brightnessctl` **not installed**; `org.freedesktop.login1.Session.SetBrightness` (system D-Bus) and `org.kde.ScreenBrightness` (user D-Bus) active. `ddcutil 3.0.2` installed (0 external DDC monitors currently attached). |
| **Toolchains** | `python3` 3.14.10 + `uv 0.11.29` (with `cpython-3.12.13` and `cpython-3.11.15` already installed locally); `rustc 1.97.0` / `cargo 1.97.0`; `node v26.5.0` / `pnpm 10.14.0`; `google-chrome-stable` & `firefox` installed. |
| **Portals & Media** | `pipewire`, `wireplumber`, `xdg-desktop-portal`, `xdg-desktop-portal-kde` active; `libpipewire-0.3` (1.6.12), `gstreamer-1.0`, `gstreamer-video-1.0`, `gstreamer-app-1.0`, `gstreamer-allocators-1.0` (1.28.10), and `pipewiresrc` (`libgstpipewire.so`) installed. |
| **Missing Tools** | `clang`/`libclang` (blocks `pipewire-rs` `bindgen`), `brightnessctl`, `just`. |

---

## Key Engineering & Host-Driven Decisions

### D1 — Python 3.12 via `uv` + MediaPipe Model Cache
Pin `requires-python = ">=3.11,<3.13"` in `vision/pyproject.toml` so `uv` selects the already-installed `cpython-3.12.13` (avoiding missing `mediapipe` wheels on Python 3.14). Cache `face_landmarker.task` (~3.8 MB, SHA-256 verified) under `~/.local/share/clearview/models/face_landmarker.task` (fetched on setup/first-run or supplied via `--model`), never committed to git.

### D2 — Opportunistic V4L2 + Peripheral Rec. 709 Ambient Sensing
Read `V4L2_CID_EXPOSURE_ABSOLUTE`, `V4L2_CID_GAIN`, and `V4L2_CID_PRIVACY` via Python stdlib `fcntl.ioctl` (zero C deps). Because this webcam leaves exposure inactive under auto-exposure and lacks gain, derive `ambient_score` primarily from peripheral Rec. 709 median luma (masking out face bounding box + 15% margin to avoid screen-glow bias), blending exposure/gain only when active. Immediately emit `face_detected: false, confidence: 0.0` when `privacy == 1` (shutter closed).

### D3 — Zero-Dependency Backlight Actuator (`sysfs -> logind D-Bus -> brightnessctl`)
Read brightness from `/sys/class/backlight/<dev>/brightness` and `max_brightness`. Write via fallback chain:
1. Direct sysfs write if writable via udev rule.
2. `systemd-logind` D-Bus `org.freedesktop.login1.Session.SetBrightness` via `zbus` (works out of the box on KDE/GNOME/wlroots with no root and no `brightnessctl`).
3. `brightnessctl` CLI if installed.

Detect manual brightness-key overrides against `brightness` (**not** `actual_brightness`, avoiding AMD ABM/rounding false triggers) with `±2%` tolerance; pause automatic backlight adjustments for 15 minutes on manual override.

### D4 — Phase 4 Window Capture via `ashpd` + GStreamer `pipewiresrc`
Because `clang`/`libclang` is absent, `pipewire-rs` cannot compile without installing `clang`. Use `ashpd` ScreenCast restricted strictly to `SourceType::Window` → PipeWire FD + node ID → `gstreamer` (`pipewiresrc` → `videoconvert` → `appsink` RGBA, `max-buffers=1 drop=true sync=false`) → `wgpu::Queue::write_texture`. Builds with zero extra OS packages using already-installed GStreamer 1.28 + `libgstpipewire.so`, targeting 60 fps and <20 ms latency on Radeon 680M. Upgrade path: zero-copy DMA-BUF (`gstreamer-allocators` or `pipewire-rs`) later if profiling shows copy overhead.

### D5 — WGSL Shader Colorspace Guard (`optical_assist.wgsl`)
Handover constants `bg_luma_floor = 0.085` (`#16181D`) and `fg_luma_ceil = 0.84` (`#D6DAE2`) are **sRGB-encoded** luma values, not linear light. Sample `src_tex` as `Rgba8Unorm` (non-sRGB) so shader math stays in perceptual sRGB, and replace `_pad` in `OpticalParams` with `output_is_srgb: u32` (preserving exact 40-byte `#[repr(C)]` layout) to convert sRGB → linear at output only if the `eframe`/`wgpu` surface format is sRGB. Prevents washed-out gray backgrounds.

### D6 — Local WebSocket Security (CSWSH Guard) & MV3 Keepalive
Bind strictly to `127.0.0.1:47821` (plus optional `/run/user/$UID/clearview.sock`). Reject WebSocket upgrades whose `Origin` header is `http://` or `https://`; allow only empty `Origin` (native Python/Rust clients) and `chrome-extension://` / `moz-extension://`. Emit 15 s WebSocket `Ping` heartbeats so Chromium MV3 service workers stay alive, backed by exponential backoff + `chrome.alarms` watchdog.

### D7 — Rust Workspace Layout
Root `Cargo.toml` workspace containing `daemon/`, `ui/`, and recommended minimal `common/` crate (~100 lines, `serde` only) for shared `Profile`, `Telemetry`, `OpticalState`, and hex-to-luma helpers so config and IPC schemas cannot drift.

### D8 — WebExt CSS Filter & Media Preservation
Never apply CSS `filter: url(#clearview-dir)` to `<html>` or `<body>` (breaks `position: fixed` containing blocks); scope optional SVG `<feConvolveMatrix>` directional filter to text containers (`main, article, p, li, pre, code`) as an opt-in toggle. Preserve `img, video, canvas, svg, picture, iframe` untouched; never touch `font-size`.

---

## Phased Implementation Roadmap

Execute sequentially. Do not advance until the current phase passes its acceptance gate.

### Phase 0 — Repository Scaffold & Shared Contracts
- **Deliverables & files:** `Cargo.toml`, `Justfile`, `README.md`, `.gitignore`, directory layout matching handover Section 2 (`vision/`, `daemon/`, `ui/`, `webext/`, `packaging/`, plus `common/` if approved), default `profile.json` v1 schema.
- **Core mechanics:** Workspace compiles cleanly; shared IPC/config schema types match handover Section 3 (`telemetry`, `optical_state`, `profile.json` v1).
- **Pitfalls:** Keep `clearview-linux/` from becoming a redundant nested directory unless requested (see Open Decision 4).
- **Acceptance gate:** `cargo check --workspace` and `cd vision && uv sync` pass.

### Phase 1 — `clearview-vision` (Python 3.12)
- **Deliverables & files:** `vision/pyproject.toml`, `vision/src/clearview_vision/{main.py, tracker.py, ambient.py, filter.py, model.py}`.
- **Core mechanics:**
  - MediaPipe Tasks Vision `FaceLandmarker` (478 landmarks), horizontal iris width from left `(469, 471)` and right `(474, 476)`: $D_{\text{cm}} = \frac{f_x \cdot 11.7}{d_{\text{px}} \cdot 10}$, with $f_x = \frac{500 \cdot d_{\text{px,cal}}}{11.7}$ calibration at 50 cm and IPD fallback (`468`/`473`) when yaw exceeds 25°.
  - Peripheral Rec. 709 median luma (face box + 15% margin masked out) blended with V4L2 `V4L2_CID_EXPOSURE_ABSOLUTE` / `V4L2_CID_GAIN` when active; `V4L2_CID_PRIVACY == 1` immediately emits `face_detected: false, confidence: 0.0`.
  - EAR rolling 60 s blink rate (`<8/min` for >3 min → `dry_eye_risk: true`) and squint detection (`>20%` vertical eye-opening drop for >4 s → `squint_detected: true`).
  - EMA ($\alpha = 0.2$) + hysteresis deadband (`>3 cm` distance or `>0.08` ambient sustained `>= 2.5 s`).
  - `EBUSY` camera contention backoff (15 s retry, no crash).
  - CLI modes: `--debug-stdout`, `--calibrate-50cm`, `--model`, and WebSocket publisher to `ws://127.0.0.1:47821`.
- **Pitfalls:** Avoid Python 3.14 wheel gap (pin `<3.13`); never write frames to disk; do not default to `/dev/video2` (IR camera).
- **Acceptance gate:** `pytest` unit suite passes; live `--debug-stdout` tracks 40–70 cm within ±5 cm, room light toggle updates `ambient_score` smoothly, `EBUSY` backs off without crashing, CPU < 3%.

### Phase 2 — `clearview-daemon` (Rust + Tokio)
- **Deliverables & files:** `daemon/Cargo.toml`, `daemon/src/{main.rs, config.rs, control.rs, ipc.rs}`, `daemon/src/actuators/{mod.rs, backlight.rs, ddc.rs}`.
- **Core mechanics:**
  - Load/validate `~/.config/clearview/profile.json` v1; reload atomically on `SIGHUP`.
  - Piecewise-linear interpolation over `distance_curve` + dark-room glare clamp (`glare_clamp_dark_room_pct`) to derive `sharpen_strength`, `letter_spacing_em`, and `target_backlight_pct`.
  - Slew-limited backlight actuator (`<= 2%` per `300 ms`) using `sysfs -> logind D-Bus -> brightnessctl` fallback chain (D3); 15-minute pause on manual brightness-key override.
  - Graceful `ddcutil` no-op when 0 external DDC monitors are attached.
  - WebSocket hub on `127.0.0.1:47821` with `Origin` CSWSH guard and 15 s `Ping` heartbeats (D6); emit `optical_state` only when crossing hysteresis deadband.
- **Pitfalls:** Compare manual override against `brightness`, never `actual_brightness`; reject `http://`/`https://` WebSocket origins.
- **Acceptance gate:** `cargo test -p clearview-daemon` passes; live `vision -> daemon` produces smooth flicker-free backlight transitions; manual brightness key pauses auto-adjust for 15 min; `kill -HUP` reloads config cleanly.

### Phase 3 — `clearview-ui` Calibration Wizard & Shader Sandbox (Rust + `eframe`/`egui` + `wgpu`)
- **Deliverables & files:** `ui/Cargo.toml`, `ui/shaders/optical_assist.wgsl`, `ui/src/{main.rs, shader.rs, text_raster.rs, wizard.rs, blind_test.rs, ws_client.rs}`.
- **Core mechanics:**
  - Offscreen crisp 14 px text rasterizer (`cosmic-text` or `ab_glyph`) feeding `optical_assist.wgsl` via `egui_wgpu::CallbackTrait` with sRGB colorspace guard (D5).
  - 4-step calibration wizard:
    1. *Distance Lock:* capture $f_x$ at ~50 cm.
    2. *Ghosting Axis Finder:* 12-line radial starburst (15° increments) + live 14 px shader playground with `axis_deg`, `sharpen_strength`, `halo_clamp` sliders and `Space` raw/filtered toggle.
    3. *Polarity & Glare Sweet Spot:* side-by-side dark slate/off-white cards (`#000000`–`#1C1F26`).
    4. *Distance Curve:* capture preferred settings at ~40 cm, ~55 cm, ~75 cm; save `~/.config/clearview/profile.json` atomically and notify daemon.
  - 10-trial randomized blind A/B legibility verifier.
- **Pitfalls:** Keep `src_tex` as `Rgba8Unorm` and guard `output_is_srgb` so dark slate does not wash out to mid-gray; verify 40-byte `#[repr(C)]` uniform alignment matches WGSL.
- **Acceptance gate:** Shader/config unit tests pass; 60 fps shader rendering on Radeon 680M; valid `profile.json` saved atomically and reloaded by daemon.

### Phase 4 — `clearview-ui` Targeted Window GPU Reader (`ashpd` + GStreamer `pipewiresrc` + `wgpu`)
- **Deliverables & files:** `ui/src/reader.rs` (wired into `ui/src/main.rs`).
- **Core mechanics:**
  - `xdg-desktop-portal` ScreenCast via `ashpd` restricted strictly to `SourceType::Window` (never full monitor).
  - PipeWire FD + node ID fed into GStreamer (`pipewiresrc` → `videoconvert` → `appsink` RGBA, `max-buffers=1 drop=true sync=false`) → `wgpu::Queue::write_texture` → `optical_assist.wgsl`.
  - Live uniform updates from daemon `optical_state` via `ws_client.rs`; `Space` bypass toggle; live FPS + latency readout.
- **Pitfalls:** Never allow monitor-capture source selection; drop stale frames at `appsink` to prevent latency creep.
- **Acceptance gate:** Captures chosen KDE Wayland window at 60 fps with <20 ms latency, zero recursive feedback loop, and live uniform updates on lean-back.

### Phase 5 — `clearview-webext` & Packaging
- **Deliverables & files:** `webext/{manifest.json, package.json}`, `webext/src/{background.ts, content.ts, popup.ts, popup.html}` (Chromium + Firefox MV3), `packaging/{clearview-daemon.service, clearview-vision.service, 90-clearview-backlight.rules}`, `Justfile`.
- **Core mechanics:**
  - `background.ts`: connects to `ws://127.0.0.1:47821` with exponential backoff + `chrome.alarms` keepalive watchdog.
  - `content.ts`: detects high-luminance backgrounds (`luma > 0.7`) and injects calibrated dark-gray/off-white palette while preserving `img, video, canvas, svg, picture, iframe`; dynamically modulates `letter-spacing` (`0.015em`–`0.045em`) and `word-spacing` without touching `font-size`.
  - Per-domain disable toggle in popup; opt-in SVG `<feConvolveMatrix>` directional filter scoped only to text containers (`main, article, p, li, pre, code`), never `<html>` or `<body>`.
- **Pitfalls:** Avoid breaking `position: fixed` elements or dark-mode sites; never modify `font-size`.
- **Acceptance gate:** `pnpm build` and unit tests pass; bright documentation pages shift smoothly to dark-gray/off-white and adjust tracking on lean-back with zero `font-size` or layout breakage.

---

## Open Decisions for Confirmation Before Phase 0

1. **Phase 4 Window Capture:** Use `ashpd` + GStreamer `pipewiresrc` → `wgpu` (zero OS package installs, uses already-installed GStreamer 1.28 + `libgstpipewire.so`), or install `clang` (`sudo pacman -S clang`) for direct `pipewire-rs`?
2. **Backlight Actuator:** Use `sysfs -> systemd-logind D-Bus -> brightnessctl` fallback chain (works immediately without root or installing `brightnessctl`), or install `brightnessctl`?
3. **Shared Rust Crate:** Add a minimal `common/` crate (~100 lines, `serde` only) in the Cargo workspace for shared `Profile`/`Telemetry`/`OpticalState` schemas, or keep strict 4-directory layout with small duplicated structs?
4. **Repo Root:** Treat the workspace root directly as the project root (`git init` here) rather than creating a nested `clearview-linux/` subdirectory?
