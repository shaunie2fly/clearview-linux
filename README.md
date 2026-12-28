# ClearView Linux

Adaptive optical-assist desktop application for Linux (Wayland-first, X11 fallback). Improves unaided screen text legibility (reducing veiling glare, halation, and ghosting) **without increasing `font-size`**.

- Handover spec: [ClearView-Linux-Agent-Handover.md](./ClearView-Linux-Agent-Handover.md)
- Implementation plan: [IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md)

## Modules

| Module | Path | Role |
| --- | --- | --- |
| `clearview-common` | `common/` | Shared Rust IPC & `profile.json` v1 schemas + atomic IO |
| `clearview-vision` | `vision/` | Python 3.12 local-only MediaPipe iris distance + peripheral luma + EAR |
| `clearview-daemon` | `daemon/` | Rust/Tokio control loop, WS hub (`127.0.0.1:47821`), `sysfs -> logind -> brightnessctl` + `ddcutil` |
| `clearview-ui` | `ui/` | `eframe`/`wgpu` 4-step calibration wizard, shader sandbox, blind A/B test, Wayland Window Reader (auto-dark on bright windows only) |
| `clearview-webext` | `webext/` | Manifest V3 extension (Chrome + Firefox): layout-safe dark slate polarity, dynamic tracking, per-domain toggle, opt-in SVG directional filter |

## Quick Start

### Run tests
```bash
cargo test --workspace
cd vision && uv run pytest -v
cd webext && pnpm install && pnpm typecheck && pnpm build && pnpm test
```

### Run locally
```bash
# Terminal 1
cargo run -p clearview-daemon
# Terminal 2
uv --directory vision run clearview-vision --send-ws
# Terminal 3
cargo run -p clearview-ui
```

### Load Browser Extension
- **Chrome / Chromium:** open `chrome://extensions` → enable **Developer mode** → **Load unpacked** → select `webext/dist/chrome`.
- **Firefox:** open `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on** → select `webext/dist/firefox/manifest.json`.

### Install `systemd --user` services (optional)
```bash
cargo build --workspace --release
mkdir -p ~/.local/bin ~/.config/systemd/user
install -m 755 target/release/clearview-daemon ~/.local/bin/
install -m 755 target/release/clearview-ui ~/.local/bin/
install -m 644 packaging/clearview-daemon.service packaging/clearview-vision.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now clearview-daemon clearview-vision
```
(Optional direct sysfs backlight rule: `sudo cp packaging/90-clearview-backlight.rules /etc/udev/rules.d/ && sudo udevadm control --reload-rules`.)

All webcam frames are processed strictly in RAM and never written to disk or transmitted over any network.
