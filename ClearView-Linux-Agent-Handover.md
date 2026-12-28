# AGENT HANDOVER DOCUMENT: ClearView Linux

**Project:** ClearView Linux — Adaptive Optical Assist Desktop Application  
**Target Platform:** Linux Desktop (Wayland-first, X11 fallback)  
**Hardware Target:** Standard laptop hardware (built-in webcam, eDP backlight, integrated/discrete GPU)  
**Primary Goal:** Improve unaided screen text legibility (reducing ghosting, doubling, and veiling glare) **without increasing `font-size`**.

---

## 1. User Context & Optical Problem Statement

The end user experiences the following unaided vision characteristics when reading a laptop screen without glasses:
1. **Monocular Ghosting / Doubling:** Letters appear to have faint, offset halos/shadows overlapping them (classic uncorrected astigmatism / refractive defocus).
2. **Dark Mode Preference (Veiling Glare Sensitivity):** White text on a dark background is significantly clearer than black text on a white background. Bright white backgrounds flood the eye with stray light (veiling glare) that washes out thin dark letter strokes.
3. **Dynamic Clarity Fluctuations:** Legibility varies noticeably based on viewing distance, room lighting (pupil dilation / depth of field), and eye fatigue / tear-film dryness.

### Hard Engineering Constraints (DO NOT VIOLATE)
* **NO Font-Size Scaling:** Do not solve this by zooming the UI or increasing `font-size`. All typographic relief must be layout-safe (polarity, contrast, tracking, stroke weight/grade).
* **NO Full 2D PSF Deconvolution:** Standard flat-panel displays cannot emit negative light. Attempting aggressive inverse-blur deconvolution requires raising the black floor to medium gray, which destroys contrast and worsens legibility.
* **NO Wayland Recursive Screen Capture:** Never capture the full monitor via PipeWire and render a full-screen shader overlay back onto the same monitor (causes an infinite feedback loop).
* **Local-First & Private:** Webcam frames must **never** be written to disk or sent over any network.

---

## 2. System Architecture

The application is split into four decoupled modules communicating locally over WebSocket (`ws://127.0.0.1:47821`) and/or Unix domain socket (`/run/user/$UID/clearview.sock`).

```text
+-------------------+       JSON (2-5 Hz)       +--------------------+
| clearview-vision  | ------------------------> |  clearview-daemon  |
| (Python/MediaPipe)|   distance, lux, blinks   |   (Rust / Tokio)   |
+-------------------+                           +---------+----------+
                                                          |
                         +--------------------------------+--------------------------------+
                         |                                |                                |
                         v                                v                                v
             +-----------------------+        +-----------------------+        +-----------------------+
             |  Hardware Actuators   |        |     clearview-ui      |        |   clearview-webext    |
             | (brightnessctl/ddcutil|        | (Rust wgpu + egui +   |        | (Manifest V3 TS/CSS   |
             |  / wlr-gamma-control) |        |  PipeWire Window Cap) |        |  Browser Extension)   |
             +-----------------------+        +-----------------------+        +-----------------------+
```

### Target Repository Layout
```text
clearview-linux/
├── Justfile                     # Build, test, and run commands
├── README.md
├── packaging/
│   ├── clearview-daemon.service # systemd --user unit
│   ├── clearview-vision.service # systemd --user unit
│   └── 90-clearview-backlight.rules
├── vision/                      # Module 1: clearview-vision (Python 3.11+)
│   ├── pyproject.toml
│   └── src/clearview_vision/
│       ├── main.py              # CLI + WebSocket client/server
│       ├── tracker.py           # MediaPipe Face Landmarker (iris distance, EAR)
│       ├── ambient.py           # V4L2 exposure/gain + background luma
│       └── filter.py            # EMA smoothing + hysteresis deadband
├── daemon/                      # Module 2: clearview-daemon (Rust)
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs
│       ├── config.rs            # ~/.config/clearview/profile.json
│       ├── control.rs           # Distance/ambient -> optical params interpolation
│       ├── actuators/           # brightnessctl, ddcutil, manual-override detection
│       └── ipc.rs               # Local WebSocket hub (127.0.0.1:47821)
├── ui/                          # Module 3: clearview-ui (Rust)
│   ├── Cargo.toml
│   ├── shaders/
│   │   └── optical_assist.wgsl  # Anisotropic sharpening + smart dark-gray polarity
│   └── src/
│       ├── main.rs
│       ├── wizard.rs            # 4-step interactive calibration wizard
│       ├── reader.rs            # Targeted Window PipeWire DMA-BUF -> wgpu viewport
│       └── blind_test.rs        # Randomized A/B legibility verifier
└── webext/                      # Module 4: clearview-webext (TypeScript)
    ├── manifest.json            # Manifest V3 (Chromium + Firefox)
    ├── package.json
    └── src/
        ├── background.ts        # WebSocket listener to clearview-daemon
        ├── content.ts           # Layout-safe dark-gray polarity, tracking, SVG filter
        └── popup.html
```

---

## 3. IPC & Data Contracts

### 3.1 Telemetry Message (`clearview-vision` -> `clearview-daemon`)
Emitted at 2–5 Hz (after EMA smoothing and hysteresis gating):
```json
{
  "type": "telemetry",
  "timestamp_ms": 1735270000000,
  "face_detected": true,
  "distance_cm": 54.2,
  "ambient_score": 0.32,
  "blink_rpm": 14.0,
  "dry_eye_risk": false,
  "squint_detected": false,
  "confidence": 0.91
}
```

### 3.2 Optical State Broadcast (`clearview-daemon` -> `clearview-ui` & `clearview-webext`)
Emitted only when smoothed parameters cross the hysteresis deadband:
```json
{
  "type": "optical_state",
  "enabled": true,
  "axis_deg": 90.0,
  "sharpen_strength": 0.35,
  "halo_clamp": 0.18,
  "smart_dark_amount": 1.0,
  "bg_hex": "#16181D",
  "fg_hex": "#D6DAE2",
  "letter_spacing_em": 0.028,
  "target_backlight_pct": 42
}
```

### 3.3 User Profile (`~/.config/clearview/profile.json`)
```json
{
  "version": 1,
  "camera": {
    "device": "/dev/video0",
    "fx_px": 920.0,
    "ipd_mm": 64.0,
    "poll_hz": 3
  },
  "optics": {
    "ghost_axis_deg": 90.0,
    "prefer_dark_mode": true,
    "bg_hex": "#16181D",
    "fg_hex": "#D6DAE2",
    "max_letter_spacing_em": 0.045,
    "distance_curve": [
      { "cm": 40, "sharpen": 0.45, "tracking_em": 0.035 },
      { "cm": 55, "sharpen": 0.25, "tracking_em": 0.020 },
      { "cm": 75, "sharpen": 0.55, "tracking_em": 0.045 }
    ]
  },
  "backlight": {
    "min_pct": 20,
    "max_pct": 85,
    "glare_clamp_dark_room_pct": 40
  }
}
```

---

## 4. Module Specifications

### 4.1 `clearview-vision` (Python)
* **Distance Estimation:** Use MediaPipe Tasks Vision `FaceLandmarker` (478 landmarks). Extract horizontal iris pixel width $d_{\text{px}}$ from left iris (`469`, `471`) and right iris (`474`, `476`). Using the anatomical constant $d_{\text{iris}} = 11.7\text{ mm}$:
  $$D_{\text{cm}} = \frac{f_x \cdot 11.7}{d_{\text{px}} \cdot 10}$$
  Calibrate $f_x$ once at 50 cm: $f_x = \frac{500 \cdot d_{\text{px,cal}}}{11.7}$. Fall back to calibrated IPD if yaw exceeds 25 degrees.
* **Ambient Lighting:** Compute median Rec. 709 luma of peripheral frame pixels (masking out the face bounding box to avoid screen-glow bias). Combine with V4L2 `V4L2_CID_EXPOSURE_ABSOLUTE` and `V4L2_CID_GAIN` (when supported) into `ambient_score` $\in [0.0, 1.0]$.
* **Fatigue Proxies:** Track Eye Aspect Ratio (EAR). Emit `dry_eye_risk: true` if blink rate drops below 8/min for >3 minutes; emit `squint_detected: true` if vertical eye opening drops >20% below baseline for >4 seconds.
* **Smoothing & Contention:** Apply EMA ($\alpha = 0.2$) + hysteresis deadband (>3 cm distance shift or >0.08 ambient shift sustained for 2.5s). On camera `EBUSY` (e.g., Zoom/Meet active), back off cleanly and retry every 15 seconds without crashing.

### 4.2 `clearview-daemon` (Rust)
* Interpolates `distance_curve` from `profile.json` and modulates `sharpen_strength`, `letter_spacing_em`, and `target_backlight_pct` based on `distance_cm` and `ambient_score`.
* **Smooth Backlight Control:** Drive `/sys/class/backlight` (via `brightnessctl` or sysfs) and external monitors (via `ddcutil`) at a maximum rate of 2% per 300 ms so the display never flickers.
* **Manual Override Respect:** If the user manually adjusts brightness via hardware keys, pause automatic backlight adjustments for 15 minutes.

### 4.3 `clearview-ui` (Rust + `wgpu` + `egui` + `ashpd`/PipeWire)
* **4-Step Calibration Wizard:**
  1. *Distance Lock:* Capture $f_x$ at ~50 cm.
  2. *Ghosting Axis Finder:* Render a 12-line radial starburst (15° increments) + live 14 px text paragraph with sliders for `axis_deg`, `sharpen_strength`, and `halo_clamp`.
  3. *Polarity & Glare Sweet Spot:* Side-by-side dark slate/off-white cards (`#000000` to `#1C1F26`) to eliminate washout and halation.
  4. *Distance Curve:* Capture preferred settings at ~40 cm, ~55 cm, and ~75 cm.
* **Targeted Window Optical Reader:** Use `xdg-desktop-portal` ScreenCast (`ashpd`) restricted to **Window Capture** -> PipeWire DMA-BUF -> `wgpu` texture. Render at 60 fps through `shaders/optical_assist.wgsl`.
* **Blind A/B Comparison Mode:** Randomized unfiltered vs. filtered text samples so the user can objectively validate presets.

### 4.4 Reference WGSL Shader (`ui/shaders/optical_assist.wgsl`)
```wgsl
struct OpticalParams {
    texel_size: vec2<f32>,
    axis_dir: vec2<f32>,        // (cos(theta), sin(theta)) along ghosting axis
    strength: f32,              // 0.0 .. 1.0
    halo_clamp: f32,            // 0.05 .. 0.35
    smart_dark_amount: f32,     // 0.0 .. 1.0
    bg_luma_floor: f32,         // e.g. 0.085 (#16181D)
    fg_luma_ceil: f32,          // e.g. 0.84 (#D6DAE2)
    _pad: f32,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_samp: sampler;
@group(0) @binding(2) var<uniform> params: OpticalParams;

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn smart_polarity(rgb: vec3<f32>, amount: f32) -> vec3<f32> {
    if (amount <= 0.001) { return rgb; }
    let y = luma(rgb);
    let inv_y = mix(params.bg_luma_floor, params.fg_luma_ceil, 1.0 - y);
    let chroma = rgb - vec3<f32>(y);
    let remapped = clamp(vec3<f32>(inv_y) + chroma * 0.85, vec3<f32>(0.0), vec3<f32>(1.0));
    return mix(rgb, remapped, amount);
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c0 = smart_polarity(textureSample(src_tex, src_samp, uv).rgb, params.smart_dark_amount);
    let step_uv = params.axis_dir * params.texel_size;
    let ortho = vec2<f32>(-params.axis_dir.y, params.axis_dir.x) * params.texel_size;

    let c_pos = smart_polarity(textureSample(src_tex, src_samp, uv + step_uv).rgb, params.smart_dark_amount);
    let c_neg = smart_polarity(textureSample(src_tex, src_samp, uv - step_uv).rgb, params.smart_dark_amount);
    let c_o1  = smart_polarity(textureSample(src_tex, src_samp, uv + ortho).rgb, params.smart_dark_amount);
    let c_o2  = smart_polarity(textureSample(src_tex, src_samp, uv - ortho).rgb, params.smart_dark_amount);

    let local_blur = 0.375 * (c_pos + c_neg) + 0.125 * (c_o1 + c_o2);
    let detail = c0 - local_blur;

    // Luminance-based halation guard: cap positive overshoot on already-bright pixels
    let pos_limit = params.halo_clamp * (1.0 - 0.55 * luma(c0));
    let clamped_detail = clamp(detail * (1.0 + params.strength * 1.4), vec3<f32>(-params.halo_clamp), vec3<f32>(pos_limit));

    return vec4<f32>(clamp(c0 + clamped_detail, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
```

### 4.5 `clearview-webext` (TypeScript, Manifest V3)
* Connects to `ws://127.0.0.1:47821`.
* Detects high-luminance page backgrounds (`luma > 0.7`) and injects the user's calibrated dark-gray/off-white palette while preserving `img`, `video`, and `canvas`.
* Dynamically modulates `letter-spacing` (`0.015em`–`0.045em`) and `word-spacing` without touching `font-size`.
* Provides per-domain disable toggle and optional inline SVG `<feConvolveMatrix>` directional filter.

---

## 5. Phased Execution Plan & Acceptance Criteria

Execute sequentially. Do not advance to the next phase until the current phase passes its acceptance test.

1. **Phase 1 — `clearview-vision`:**
   * *Deliverable:* Python worker with `--debug-stdout` mode + WebSocket client.
   * *DoD:* Distance tracks 40 cm to 70 cm within ±5 cm; room light toggle updates `ambient_score` smoothly; `EBUSY` camera contention backs off without crashing; CPU < 3%.
2. **Phase 2 — `clearview-daemon`:**
   * *Deliverable:* Rust daemon, `profile.json` loader, WebSocket hub, `brightnessctl` actuator.
   * *DoD:* Smooth backlight transitions (no flicker), respects manual brightness key overrides, reloads config on `SIGHUP`.
3. **Phase 3 — `clearview-ui` (Wizard & Shader Sandbox):**
   * *Deliverable:* `egui` + `wgpu` app with 4-step calibration wizard, live A/B text playground (`Space` to toggle raw/filtered), and blind A/B test.
   * *DoD:* 60 fps shader rendering, valid `profile.json` saved to disk.
4. **Phase 4 — `clearview-ui` (Targeted Window GPU Reader):**
   * *Deliverable:* `ashpd` Window ScreenCast -> PipeWire -> `wgpu` viewport.
   * *DoD:* Captures any chosen Wayland window with <20 ms latency, zero recursive feedback loop, live uniform updates from daemon telemetry.
5. **Phase 5 — `clearview-webext` & Packaging:**
   * *Deliverable:* Browser extension, `Justfile`, `systemd --user` units, udev rule.
   * *DoD:* Bright documentation pages shift smoothly to dark-gray/off-white and adjust tracking on lean-back without changing `font-size` or breaking layout.

---

## 6. Agent Kickoff Instructions

1. Inspect the host environment first: check Linux distro, Wayland/X11 session (`$XDG_SESSION_TYPE`), webcam device (`/dev/video*`), Python 3.11+, Rust/Cargo toolchain, and `brightnessctl` availability.
2. Scaffold the repository layout defined in Section 2.
3. Begin **Phase 1 (`clearview-vision`)** and verify live telemetry output with `--debug-stdout` before starting Phase 2.