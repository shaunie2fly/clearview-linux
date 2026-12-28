use crate::shader::ViewportSlot;
use crate::text_raster::{parse_hex_rgb, SAMPLE_TEXT};
use crate::ws_client::DaemonClient;
use crate::{AppTab, ClearViewApp};
use clearview_common::{sanitize_profile, save_profile_atomic, Profile};
use eframe::egui::{self, Color32, Pos2, RichText, Stroke, Vec2};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

pub const PALETTE_PRESETS: &[(&str, &str, &str, &str)] = &[
    (
        "Pure Black",
        "#000000",
        "#FFFFFF",
        "Baseline control — often causes white bloom",
    ),
    (
        "Deep Obsidian",
        "#0E1014",
        "#CED3DC",
        "Very dark, gentle off-white",
    ),
    (
        "Dark Carbon",
        "#12151B",
        "#D2D7E0",
        "Low glare, high stroke clarity",
    ),
    (
        "ClearView Slate",
        "#16181D",
        "#D6DAE2",
        "Recommended starting point",
    ),
    (
        "Soft Graphite",
        "#191C22",
        "#D8DCE4",
        "Balanced for dim rooms",
    ),
    (
        "Warm Charcoal",
        "#1C1F26",
        "#DCE0E8",
        "Softest contrast, minimal halation",
    ),
];

pub fn coaching_box(ui: &mut egui::Ui, title: &str, lines: &[&str]) {
    let frame = egui::Frame::new()
        .fill(Color32::from_rgb(30, 34, 43))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(66, 98, 128)))
        .inner_margin(12.0)
        .corner_radius(6.0);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new(title)
                .strong()
                .color(Color32::from_rgb(138, 206, 255)),
        );
        ui.add_space(4.0);
        for line in lines {
            ui.label(*line);
        }
    });
    ui.add_space(10.0);
}

pub struct CalibrationJob {
    rx: Receiver<Result<f32, String>>,
}

struct LiveCalibration {
    samples: Vec<f32>,
    last_ts: u64,
    last_poll: Instant,
    deadline: Instant,
}

pub struct WizardState {
    pub step: usize,
    pub active_curve_stop: usize,
    pub saved_once: bool,
    pub preview_strength: f32,
    pub preview_halo_clamp: f32,
    pub preview_tracking_em: f32,
    pub preview_smart_dark: f32,
    pub preview_light_source: bool,
    pub status_msg: String,
    calib_job: Option<CalibrationJob>,
    live_calib: Option<LiveCalibration>,
}

impl Default for WizardState {
    fn default() -> Self {
        Self {
            step: 0,
            active_curve_stop: 1,
            saved_once: false,
            preview_strength: 0.35,
            preview_halo_clamp: 0.18,
            preview_tracking_em: 0.028,
            preview_smart_dark: 1.0,
            preview_light_source: true,
            status_msg: String::new(),
            calib_job: None,
            live_calib: None,
        }
    }
}

impl WizardState {
    pub fn poll_calibration(&mut self, profile: &mut Profile, daemon: &DaemonClient) {
        if let Some(ref mut live) = self.live_calib {
            let now = Instant::now();
            if now.duration_since(live.last_poll) >= Duration::from_millis(250) {
                live.last_poll = now;
                daemon.request_telemetry();
            }
            if let Some(t) = daemon.latest_telemetry() {
                if t.timestamp_ms != live.last_ts && t.face_detected {
                    live.last_ts = t.timestamp_ms;
                    if let Some(iris_px) = t.iris_px {
                        if iris_px > 2.0 {
                            live.samples.push(iris_px);
                            self.status_msg = format!(
                                "Measuring live from running camera ({}/15 samples)...",
                                live.samples.len()
                            );
                        }
                    }
                }
            }
            if live.samples.len() >= 15 || now >= live.deadline {
                let mut samples = std::mem::take(&mut live.samples);
                self.live_calib = None;
                if samples.len() >= 5 {
                    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    let median = samples[samples.len() / 2];
                    let fx_px = (500.0 * median) / 11.7;
                    profile.camera.fx_px = (fx_px * 100.0).round() / 100.0;
                    self.status_msg = format!(
                        "Captured fx_px = {:.2} from {} live frames at ~50 cm.",
                        profile.camera.fx_px,
                        samples.len()
                    );
                } else {
                    self.status_msg = format!(
                        "Live calibration got only {} frontal frames. Look straight at the webcam and retry (or ensure clearview-vision is running).",
                        samples.len()
                    );
                }
            }
            return;
        }

        let Some(ref job) = self.calib_job else {
            return;
        };
        if let Ok(res) = job.rx.try_recv() {
            match res {
                Ok(fx_px) => {
                    profile.camera.fx_px = (fx_px * 100.0).round() / 100.0;
                    self.status_msg = format!("Captured fx_px = {:.2} at ~50 cm.", profile.camera.fx_px);
                }
                Err(err) => {
                    self.status_msg = format!("Calibration failed: {err}");
                }
            }
            self.calib_job = None;
        }
    }

    pub fn is_calibrating(&self) -> bool {
        self.calib_job.is_some() || self.live_calib.is_some()
    }

    pub fn start_calibration_50cm(&mut self, daemon: &DaemonClient) {
        if self.is_calibrating() {
            return;
        }
        // Prefer live samples from the running daemon/vision worker so /dev/video0 never hits EBUSY.
        if daemon.is_connected() {
            let now = Instant::now();
            let last_ts = daemon.latest_telemetry().map(|t| t.timestamp_ms).unwrap_or(0);
            daemon.request_telemetry();
            self.live_calib = Some(LiveCalibration {
                samples: Vec::with_capacity(15),
                last_ts,
                last_poll: now,
                deadline: now + Duration::from_secs(12),
            });
            self.status_msg = "Measuring live from running camera (0/15 samples)...".to_string();
            return;
        }

        let (tx, rx) = mpsc::channel();
        self.status_msg = "Hold face ~50 cm from camera (collecting 15 frames)...".to_string();
        self.calib_job = Some(CalibrationJob { rx });

        thread::spawn(move || {
            let direct = Command::new("clearview-vision")
                .args(["--calibrate-50cm"])
                .output();
            let output_res = match direct {
                Ok(out) => Ok(out),
                Err(_) => {
                    let vision_dir = std::path::PathBuf::from("vision");
                    let mut cmd = Command::new("uv");
                    if vision_dir.is_dir() {
                        cmd.args(["--directory", "vision"]);
                    }
                    cmd.args(["run", "clearview-vision", "--calibrate-50cm"]);
                    cmd.output().map_err(|e| format!("failed to launch uv: {e}"))
                }
            };
            let res = output_res.and_then(|out| {
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr);
                    return Err(err.lines().last().unwrap_or("non-zero exit").to_string());
                }
                let stdout = String::from_utf8_lossy(&out.stdout);
                let line = stdout.lines().last().unwrap_or("");
                let v: serde_json::Value =
                    serde_json::from_str(line).map_err(|e| format!("bad JSON: {e}"))?;
                v.get("fx_px")
                    .and_then(|x| x.as_f64())
                    .map(|x| x as f32)
                    .ok_or_else(|| "missing fx_px".to_string())
            });
            let _ = tx.send(res);
        });
    }
}

pub fn draw_starburst(ui: &mut egui::Ui, axis_deg: &mut f32) {
    ui.vertical(|ui| {
        let size = Vec2::splat(240.0);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let center = rect.center();
        let radius = rect.width() * 0.42;
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, 8.0, Color32::from_rgb(22, 24, 29));
        painter.rect_stroke(
            rect,
            8.0,
            Stroke::new(1.0, Color32::from_rgb(56, 62, 74)),
            egui::StrokeKind::Inside,
        );

        if resp.clicked() || resp.dragged() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let dx = pos.x - center.x;
                let dy = pos.y - center.y;
                if dx.hypot(dy) > 8.0 {
                    let raw_deg = dy.atan2(dx).to_degrees().rem_euclid(180.0);
                    *axis_deg = (raw_deg / 5.0).round() * 5.0;
                }
            }
        }

        for i in 0..12 {
            let deg = (i * 15) as f32;
            let rad = deg.to_radians();
            let dir = Vec2::new(rad.cos(), rad.sin()) * radius;
            let diff = ((*axis_deg - deg).abs()).min(180.0 - (*axis_deg - deg).abs());
            let selected = diff < 7.5;
            let color = if selected {
                Color32::from_rgb(122, 200, 255)
            } else {
                Color32::from_rgb(198, 204, 214)
            };
            let width = if selected { 3.0 } else { 1.4 };
            painter.line_segment([center - dir, center + dir], Stroke::new(width, color));

            if i % 2 == 0 {
                let label_pos = Pos2::new(
                    center.x + rad.cos() * (radius + 16.0),
                    center.y + rad.sin() * (radius + 16.0),
                );
                painter.text(
                    label_pos,
                    egui::Align2::CENTER_CENTER,
                    format!("{}°", i * 15),
                    egui::FontId::proportional(12.5),
                    color,
                );
            }
        }

        painter.circle_filled(center, 10.0, Color32::from_rgb(22, 24, 29));
        painter.circle_stroke(center, 10.0, Stroke::new(1.0, Color32::from_rgb(90, 96, 108)));
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Click any line or drag")
                .size(13.5)
                .color(Color32::from_rgb(155, 165, 180)),
        );
    });
}

impl ClearViewApp {
    pub(crate) fn draw_shader_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Quick angles:");
            for (deg, label) in [
                (0.0, "0° Horiz"),
                (45.0, "45° Diag"),
                (90.0, "90° Vert"),
                (135.0, "135° Diag"),
            ] {
                let active = (self.profile.optics.ghost_axis_deg - deg).abs() < 2.5;
                if ui.selectable_label(active, label).clicked() {
                    self.profile.optics.ghost_axis_deg = deg;
                }
            }
        });
        ui.add_space(4.0);
        ui.add(
            egui::Slider::new(&mut self.profile.optics.ghost_axis_deg, 0.0..=180.0)
                .text("Ghosting Angle (°)")
                .suffix("°"),
        )
        .on_hover_text("Direction of faint offset shadow/ghosting on letters");
        ui.add(
            egui::Slider::new(&mut self.wizard.preview_strength, 0.0..=1.0)
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                .text("Edge Crispness"),
        )
        .on_hover_text("Directional sharpening strength — raise until strokes separate, stop before glowing");
        ui.add(
            egui::Slider::new(&mut self.wizard.preview_halo_clamp, 0.05..=0.35)
                .text("Halo Guard"),
        )
        .on_hover_text("Caps bright overshoot so white edges do not bloom");
        ui.add(
            egui::Slider::new(&mut self.wizard.preview_tracking_em, 0.0..=0.045)
                .suffix(" em")
                .text("Letter Breathing Room"),
        )
        .on_hover_text("Adds subtle spacing between letters without changing font-size");
        ui.add(
            egui::Slider::new(&mut self.wizard.preview_smart_dark, 0.0..=1.0)
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                .text("Smart Dark Flip"),
        )
        .on_hover_text("Remaps bright white pages into calm dark slate");
        ui.checkbox(
            &mut self.wizard.preview_light_source,
            "Simulate a bright white webpage (#F6F7F9)",
        );
        ui.horizontal(|ui| {
            ui.label("Reference size (same in Raw & Filtered):");
            for (px, label) in [(14.0, "14px"), (16.0, "16px"), (18.0, "18px")] {
                ui.selectable_value(&mut self.sample_css_px, px, label);
            }
        });
    }

    pub(crate) fn draw_preview_banner(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.bypass_raw {
                ui.colored_label(
                    Color32::from_rgb(245, 175, 70),
                    "RAW BYPASS — showing unfiltered text (press Space to turn ClearView ON)",
                );
            } else {
                ui.colored_label(
                    Color32::from_rgb(120, 220, 150),
                    "FILTERED — ClearView active (press Space to compare raw text)",
                );
            }
        });
    }

    pub(crate) fn ui_wizard(&mut self, ui: &mut egui::Ui) {
        self.wizard.poll_calibration(&mut self.profile, &self.daemon);

        let steps = [
            "1. Distance Lock",
            "2. Ghosting Direction",
            "3. Anti-Glare Colors",
            "4. Posture & Save",
        ];
        ui.horizontal(|ui| {
            ui.strong(format!("Step {} of 4", self.wizard.step + 1));
            ui.separator();
            for (idx, label) in steps.iter().enumerate() {
                if ui.selectable_label(self.wizard.step == idx, *label).clicked() {
                    self.wizard.step = idx;
                }
            }
        });
        ui.separator();

        egui::ScrollArea::vertical().id_salt("wizard_scroll").show(ui, |ui| {
            match self.wizard.step {
                0 => {
                    ui.heading("Step 1 — Lock Your Reading Distance (~50 cm)");
                    coaching_box(
                        ui,
                        "What to do",
                        &[
                            "ClearView adapts sharpness automatically as you lean in or back.",
                            "1. Sit comfortably at arm's length (~50 cm / ~20 in) from your laptop.",
                            "2. Look straight at the webcam and click Measure — or click Next if already calibrated.",
                        ],
                    );

                    let calibrated = (self.profile.camera.fx_px - 920.0).abs() > 1.0;
                    if calibrated && !self.wizard.is_calibrating() {
                        egui::Frame::new()
                            .fill(Color32::from_rgb(24, 42, 33))
                            .stroke(egui::Stroke::new(1.0, Color32::from_rgb(76, 158, 108)))
                            .inner_margin(10.0)
                            .corner_radius(6.0)
                            .show(ui, |ui| {
                                ui.colored_label(
                                    Color32::from_rgb(125, 224, 160),
                                    format!(
                                        "✓ Camera already calibrated (fx_px = {:.2}). You can click Next right away or re-measure below.",
                                        self.profile.camera.fx_px
                                    ),
                                );
                            });
                        ui.add_space(10.0);
                    }

                    let btn_label = if self.wizard.is_calibrating() {
                        "Measuring... hold still (~3s)"
                    } else {
                        "Measure My Distance Now (~3s)"
                    };
                    if ui
                        .add_enabled(
                            !self.wizard.is_calibrating(),
                            egui::Button::new(RichText::new(btn_label).size(16.0).strong())
                                .min_size(Vec2::new(280.0, 38.0)),
                        )
                        .clicked()
                    {
                        self.wizard.start_calibration_50cm(&self.daemon);
                    }

                    if !self.wizard.status_msg.is_empty() {
                        ui.add_space(8.0);
                        ui.label(&self.wizard.status_msg);
                    }

                    ui.add_space(12.0);
                    egui::CollapsingHeader::new("Advanced camera settings")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Camera device:");
                                ui.text_edit_singleline(&mut self.profile.camera.device);
                            });
                            ui.add(
                                egui::DragValue::new(&mut self.profile.camera.fx_px)
                                    .speed(1.0)
                                    .range(200.0..=2000.0)
                                    .prefix("fx_px: "),
                            );
                            ui.add(
                                egui::DragValue::new(&mut self.profile.camera.ipd_mm)
                                    .speed(0.2)
                                    .range(45.0..=80.0)
                                    .prefix("ipd_mm: "),
                            );
                        });
                }
                1 => {
                    ui.heading("Step 2 — Find Your Ghosting Direction & Sharpness");
                    coaching_box(
                        ui,
                        "What to do",
                        &[
                            "1. Stare at the spoke wheel below — one line direction usually looks sharpest/darkest, and its opposite looks doubled or fuzzy.",
                            "2. Click that direction on the wheel (or try the Quick angles buttons).",
                            "3. Raise Edge Crispness slowly until letters separate — back off slightly if you see glowing halos.",
                            "4. Press Space anytime to flash between Raw and Filtered text.",
                        ],
                    );
                    ui.horizontal(|ui| {
                        draw_starburst(ui, &mut self.profile.optics.ghost_axis_deg);
                        ui.add_space(18.0);
                        ui.vertical(|ui| {
                            self.draw_shader_controls(ui);
                        });
                    });
                    ui.add_space(10.0);
                    self.draw_preview_banner(ui);
                    let w = ui.available_width().max(320.0);
                    let filtered = !self.bypass_raw;
                    let tracking = if filtered { self.wizard.preview_tracking_em } else { 0.0 };
                    let light = self.wizard.preview_light_source;
                    let dark = self.wizard.preview_smart_dark;
                    let strength = self.wizard.preview_strength;
                    let halo = self.wizard.preview_halo_clamp;
                    self.render_shader_viewport(
                        ui,
                        ViewportSlot::Playground,
                        Vec2::new(w, 240.0),
                        SAMPLE_TEXT,
                        0,
                        light,
                        tracking,
                        filtered,
                        dark,
                        strength,
                        halo,
                    );
                }
                2 => {
                    ui.heading("Step 3 — Pick Your Anti-Glare Color Pair");
                    coaching_box(
                        ui,
                        "What to do",
                        &[
                            "Pure black (#000000) with pure white (#FFFFFF) often makes letters bloom or glow (halation).",
                            "Compare the pairs below on Il1, 0O, rn, and m — click the card that feels calmest and easiest to read.",
                        ],
                    );
                    ui.checkbox(
                        &mut self.profile.optics.prefer_dark_mode,
                        "Use Smart Dark mode on bright websites & documents",
                    );
                    ui.add_space(10.0);
                    egui::Grid::new("polarity_cards")
                        .spacing([14.0, 14.0])
                        .show(ui, |ui| {
                            for (i, (name, bg_hex, fg_hex, note)) in
                                PALETTE_PRESETS.iter().enumerate()
                            {
                                let selected =
                                    self.profile.optics.bg_hex.eq_ignore_ascii_case(bg_hex);
                                let bg_rgb = parse_hex_rgb(bg_hex);
                                let fg_rgb = parse_hex_rgb(fg_hex);
                                let frame = egui::Frame::new()
                                    .fill(Color32::from_rgb(bg_rgb[0], bg_rgb[1], bg_rgb[2]))
                                    .stroke(egui::Stroke::new(
                                        if selected { 3.0 } else { 1.0 },
                                        if selected {
                                            Color32::from_rgb(122, 200, 255)
                                        } else {
                                            Color32::from_rgb(65, 70, 82)
                                        },
                                    ))
                                    .inner_margin(14.0)
                                    .corner_radius(6.0);
                                let resp = frame
                                    .show(ui, |ui| {
                                        ui.set_width(320.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(*name)
                                                    .size(15.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(
                                                        fg_rgb[0], fg_rgb[1], fg_rgb[2],
                                                    )),
                                            );
                                            if selected {
                                                ui.colored_label(
                                                    Color32::from_rgb(122, 200, 255),
                                                    "✓ Selected",
                                                );
                                            }
                                        });
                                        ui.label(
                                            RichText::new(format!("{bg_hex} / {fg_hex} — {note}"))
                                                .size(13.0)
                                                .color(Color32::from_rgb(
                                                    fg_rgb[0].saturating_sub(35),
                                                    fg_rgb[1].saturating_sub(35),
                                                    fg_rgb[2].saturating_sub(35),
                                                )),
                                        );
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(
                                                "Il1 0O rn vs m — Clear, calm 16 px text without glare.",
                                            )
                                            .size(16.0)
                                            .color(Color32::from_rgb(
                                                fg_rgb[0], fg_rgb[1], fg_rgb[2],
                                            )),
                                        );
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    self.profile.optics.bg_hex = (*bg_hex).to_string();
                                    self.profile.optics.fg_hex = (*fg_hex).to_string();
                                }
                                if i % 2 == 1 {
                                    ui.end_row();
                                }
                            }
                        });
                }
                _ => {
                    ui.heading("Step 4 — Tune Near / Normal / Far & Save");
                    coaching_box(
                        ui,
                        "What to do",
                        &[
                            "1. Click Preview on a posture row below, lean to that distance, and adjust Crispness & Spacing until reading feels effortless.",
                            "2. When satisfied, click Save My Calibration & Apply Live — then verify objectively with the Blind A/B Test.",
                        ],
                    );

                    if ui.button("Copy Step 2 settings into Normal (~55 cm)").clicked() {
                        if let Some(mid) = self.profile.optics.distance_curve.get_mut(1) {
                            mid.sharpen = self.wizard.preview_strength;
                            mid.tracking_em = self.wizard.preview_tracking_em;
                            self.wizard.active_curve_stop = 1;
                            self.wizard.status_msg =
                                "Copied Step 2 values into Normal Posture (~55 cm).".to_string();
                        }
                    }
                    ui.add_space(6.0);

                    let labels = ["Leaning In", "Normal Posture", "Leaning Back"];
                    let mut preview_target = None;
                    for (i, pt) in self.profile.optics.distance_curve.iter_mut().enumerate() {
                        let friendly = labels.get(i).copied().unwrap_or("Posture");
                        let is_active = self.wizard.active_curve_stop == i;
                        let row_frame = egui::Frame::new()
                            .fill(if is_active {
                                Color32::from_rgb(32, 39, 52)
                            } else {
                                Color32::from_rgb(22, 24, 29)
                            })
                            .inner_margin(6.0)
                            .corner_radius(4.0);
                        row_frame.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.set_min_width(190.0);
                                ui.strong(format!("{friendly} (~{:.0} cm)", pt.cm));
                                let r_s = ui.add(
                                    egui::Slider::new(&mut pt.sharpen, 0.0..=1.0)
                                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                                        .text("Crispness"),
                                );
                                let r_t = ui.add(
                                    egui::Slider::new(&mut pt.tracking_em, 0.0..=0.045)
                                        .suffix(" em")
                                        .text("Spacing"),
                                );
                                if ui.button(if is_active { "Previewing" } else { "Preview" }).clicked()
                                    || r_s.changed()
                                    || r_t.changed()
                                {
                                    preview_target = Some((pt.sharpen, pt.tracking_em, i));
                                }
                            });
                        });
                    }
                    if let Some((s, t, idx)) = preview_target {
                        self.wizard.active_curve_stop = idx;
                        self.wizard.preview_strength = s;
                        self.wizard.preview_tracking_em = t;
                        self.wizard.preview_halo_clamp = (0.12 + 0.16 * s).clamp(0.05, 0.35);
                    }

                    ui.add_space(8.0);
                    egui::CollapsingHeader::new("Backlight comfort limits (optional)")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut self.profile.backlight.min_pct, 5..=80)
                                    .text("Minimum brightness %"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.profile.backlight.max_pct, 20..=100)
                                    .text("Maximum brightness %"),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.profile.backlight.glare_clamp_dark_room_pct,
                                    10..=90,
                                )
                                .text("Dark-room glare cap %"),
                            );
                        });

                    ui.add_space(8.0);
                    self.draw_preview_banner(ui);
                    let w = ui.available_width().max(320.0);
                    let filtered = !self.bypass_raw;
                    let tracking = if filtered { self.wizard.preview_tracking_em } else { 0.0 };
                    let light = self.wizard.preview_light_source;
                    let dark = self.wizard.preview_smart_dark;
                    let strength = self.wizard.preview_strength;
                    let halo = self.wizard.preview_halo_clamp;
                    self.render_shader_viewport(
                        ui,
                        ViewportSlot::Playground,
                        Vec2::new(w, 190.0),
                        SAMPLE_TEXT,
                        0,
                        light,
                        tracking,
                        filtered,
                        dark,
                        strength,
                        halo,
                    );

                    if !self.wizard.status_msg.is_empty() {
                        ui.add_space(6.0);
                        ui.colored_label(Color32::from_rgb(130, 224, 165), &self.wizard.status_msg);
                    }
                }
            }

            ui.add_space(14.0);
            ui.separator();
            ui.horizontal(|ui| {
                if self.wizard.step > 0 && ui.button("← Back").clicked() {
                    self.wizard.step -= 1;
                }
                ui.add_space(8.0);
                if self.wizard.step < 3 {
                    let next_label = format!("Next: {} →", steps[self.wizard.step + 1]);
                    if ui
                        .add(
                            egui::Button::new(RichText::new(next_label).strong())
                                .min_size(Vec2::new(220.0, 34.0)),
                        )
                        .clicked()
                    {
                        self.wizard.step += 1;
                    }
                } else {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Save My Calibration & Apply Live").strong(),
                            )
                            .min_size(Vec2::new(280.0, 36.0)),
                        )
                        .clicked()
                    {
                        self.profile = sanitize_profile(self.profile.clone());
                        match save_profile_atomic(&self.config_path, &self.profile) {
                            Ok(()) => {
                                self.daemon.send_reload_profile();
                                self.wizard.saved_once = true;
                                self.wizard.status_msg = format!(
                                    "✓ Saved {} and applied live to daemon.",
                                    self.config_path.display()
                                );
                            }
                            Err(err) => {
                                self.wizard.status_msg = format!("Save failed: {err}");
                            }
                        }
                    }
                    ui.add_space(8.0);
                    if ui.button("Verify in Blind A/B Test →").clicked() {
                        self.tab = AppTab::Blind;
                    }
                }
            });
        });
    }
}
