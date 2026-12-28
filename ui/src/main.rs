mod blind_test;
mod reader;
mod shader;
mod text_raster;
mod wizard;
mod ws_client;

use ab_glyph::FontVec;
use blind_test::{BlindChoice, BlindTestState};
use clearview_common::{load_profile_or_default, Profile};
use eframe::egui::{self, Color32, RichText, Vec2};
use eframe::egui_wgpu;
use reader::{fit_aspect_rect, ReaderStatus, WindowReader};
use shader::{build_params, compute_uv_rect, OpticalPaintCallback, OpticalPipeline, ViewportSlot};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use text_raster::{
    load_system_font, parse_hex_rgb, rasterize_paragraph, RasterConfig, BASE_CSS_PX, BLIND_SAMPLES,
    SAMPLE_TEXT,
};
use wizard::{coaching_box, WizardState};
use ws_client::DaemonClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppTab {
    Wizard,
    Sandbox,
    Blind,
    Reader,
}

struct CliArgs {
    config: PathBuf,
    ws_url: String,
    smoke_frames: Option<u32>,
}

fn parse_args() -> CliArgs {
    let mut config = Profile::default_path().unwrap_or_else(|| PathBuf::from("profile.json"));
    let mut ws_url = "ws://127.0.0.1:47821".to_string();
    let mut smoke_frames = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => {
                if let Some(v) = it.next() {
                    config = PathBuf::from(v);
                }
            }
            "--ws-url" => {
                if let Some(v) = it.next() {
                    ws_url = v;
                }
            }
            "--smoke-frames" => {
                if let Some(v) = it.next() {
                    smoke_frames = Some(v.parse().expect("invalid --smoke-frames"));
                }
            }
            other => {
                eprintln!("clearview-ui: unknown arg '{other}'");
                std::process::exit(2);
            }
        }
    }

    CliArgs {
        config,
        ws_url,
        smoke_frames,
    }
}

struct CachedRaster {
    key: (u32, u32, u32, u32, i32, bool, String, usize),
}

pub(crate) struct ClearViewApp {
    pub(crate) config_path: PathBuf,
    pub(crate) profile: Profile,
    pub(crate) daemon: DaemonClient,
    font: Option<FontVec>,
    pub(crate) tab: AppTab,
    pub(crate) wizard: WizardState,
    pub(crate) blind: BlindTestState,
    reader: WindowReader,
    reader_follow_daemon: bool,
    reader_native_1to1: bool,
    reader_auto_polarity: bool,
    reader_last_luma: f32,
    reader_dims: (u32, u32),
    pub(crate) sample_css_px: f32,
    pub(crate) bypass_raw: bool,
    target_is_srgb: bool,
    playground_cache: Option<CachedRaster>,
    blind_a_cache: Option<CachedRaster>,
    blind_b_cache: Option<CachedRaster>,
    frame_times: Vec<Instant>,
    start_time: Instant,
    frame_count: u32,
    smoke_frames: Option<u32>,
    adapter_info: String,
    target_format: String,
}

impl ClearViewApp {
    fn new(cc: &eframe::CreationContext<'_>, args: CliArgs) -> Self {
        let profile = load_profile_or_default(&args.config);
        let mut wizard = WizardState::default();
        if let Some(mid) = profile.optics.distance_curve.get(1).or_else(|| profile.optics.distance_curve.first()) {
            wizard.preview_strength = mid.sharpen;
            wizard.preview_tracking_em = mid.tracking_em;
            wizard.preview_halo_clamp = (0.12 + 0.16 * mid.sharpen).clamp(0.05, 0.35);
        }

        let mut target_is_srgb = true;
        let mut adapter_info = "unknown".to_string();
        let mut target_format = "unknown".to_string();

        if let Some(rs) = &cc.wgpu_render_state {
            target_is_srgb = rs.target_format.is_srgb();
            adapter_info = format!(
                "{} ({:?})",
                rs.adapter.get_info().name,
                rs.adapter.get_info().backend
            );
            target_format = format!("{:?}", rs.target_format);
            let pipe = OpticalPipeline::new(&rs.device, rs.target_format);
            rs.renderer
                .write()
                .callback_resources
                .insert(pipe);
        }

        // Native desktop-scale typography + calm dark-slate chrome (no veiling glare).
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(16.0));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(15.5));
        style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(15.5));
        style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(13.5));
        style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
        style.visuals.panel_fill = Color32::from_rgb(22, 24, 29);
        style.visuals.window_fill = Color32::from_rgb(22, 24, 29);
        style.visuals.override_text_color = Some(Color32::from_rgb(214, 218, 226));
        cc.egui_ctx.set_global_style(style);

        let font = load_system_font();
        Self {
            config_path: args.config,
            profile,
            daemon: DaemonClient::spawn(args.ws_url),
            font,
            tab: AppTab::Wizard,
            wizard,
            blind: BlindTestState::new(BLIND_SAMPLES.len()),
            reader: WindowReader::default(),
            reader_follow_daemon: true,
            reader_native_1to1: true,
            reader_auto_polarity: true,
            reader_last_luma: 1.0,
            reader_dims: (1280, 720),
            sample_css_px: BASE_CSS_PX,
            bypass_raw: false,
            target_is_srgb,
            playground_cache: None,
            blind_a_cache: None,
            blind_b_cache: None,
            frame_times: Vec::with_capacity(120),
            start_time: Instant::now(),
            frame_count: 0,
            smoke_frames: args.smoke_frames,
            adapter_info,
            target_format,
        }
    }

    fn avg_fps(&self) -> f32 {
        if self.frame_times.len() < 2 {
            return 0.0;
        }
        let span = self
            .frame_times
            .last()
            .unwrap()
            .duration_since(self.frame_times[0])
            .as_secs_f32();
        if span <= 1e-4 {
            return 0.0;
        }
        (self.frame_times.len() - 1) as f32 / span
    }

    pub(crate) fn render_shader_viewport(
        &mut self,
        ui: &mut egui::Ui,
        slot: ViewportSlot,
        size: Vec2,
        text: &str,
        sample_idx: usize,
        light_source: bool,
        tracking_em: f32,
        filtered: bool,
        smart_dark_amount: f32,
        strength: f32,
        halo_clamp: f32,
    ) {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        // Rasterize at 1:1 physical LCD pixels so HiDPI scaling never blurs glyphs or 1-texel sharpening.
        let w = (rect.width() * ppp).max(64.0).round() as u32;
        let h = (rect.height() * ppp).max(64.0).round() as u32;
        let ppp_key = (ppp * 100.0).round() as u32;
        let size_key = (self.sample_css_px * 10.0).round() as u32;
        let tracking_key = (tracking_em * 1000.0).round() as i32;
        let bg_hex = if light_source { "#F6F7F9" } else { &self.profile.optics.bg_hex };
        let fg_hex = if light_source { "#181B20" } else { &self.profile.optics.fg_hex };
        let cache_key = (
            w,
            h,
            ppp_key,
            size_key,
            tracking_key,
            light_source,
            format!("{bg_hex}:{fg_hex}"),
            sample_idx,
        );

        let cache = match slot {
            ViewportSlot::Playground => &mut self.playground_cache,
            ViewportSlot::BlindA => &mut self.blind_a_cache,
            ViewportSlot::BlindB => &mut self.blind_b_cache,
            ViewportSlot::Reader => &mut self.playground_cache,
        };

        let mut upload = None;
        let needs_raster = cache.as_ref().is_none_or(|c| c.key != cache_key);
        if needs_raster {
            let rgba = if let Some(ref font) = self.font {
                rasterize_paragraph(
                    font,
                    text,
                    &RasterConfig {
                        width: w,
                        height: h,
                        css_px: self.sample_css_px,
                        scale_factor: ppp,
                        letter_spacing_em: tracking_em,
                        bg_rgb: parse_hex_rgb(bg_hex),
                        fg_rgb: parse_hex_rgb(fg_hex),
                    },
                )
            } else {
                vec![28u8; (w * h * 4) as usize]
            };
            upload = Some((w, h, rgba));
            *cache = Some(CachedRaster { key: cache_key });
        }

        let visible = rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let uv_rect = compute_uv_rect(rect, visible);
        let eff_strength = if filtered { strength } else { 0.0 };
        let eff_dark = if filtered { smart_dark_amount } else { 0.0 };
        let params = build_params(
            w,
            h,
            self.profile.optics.ghost_axis_deg,
            eff_strength,
            halo_clamp,
            eff_dark,
            &self.profile.optics.bg_hex,
            &self.profile.optics.fg_hex,
            self.target_is_srgb,
            uv_rect,
        );

        let cb = egui_wgpu::Callback::new_paint_callback(
            visible,
            OpticalPaintCallback {
                slot,
                params,
                upload,
            },
        );
        ui.painter().add(cb);
    }

    fn ui_sandbox(&mut self, ui: &mut egui::Ui) {
        ui.heading("Live A/B Shader Sandbox (Space = toggle Raw / Filtered)");
        self.draw_shader_controls(ui);
        ui.add_space(8.0);
        let w = ui.available_width().max(320.0);
        let h = ui.available_height().max(220.0) - 8.0;
        let filtered = !self.bypass_raw;
        let tracking = if filtered { self.wizard.preview_tracking_em } else { 0.0 };
        let light = self.wizard.preview_light_source;
        let dark = self.wizard.preview_smart_dark;
        let strength = self.wizard.preview_strength;
        let halo = self.wizard.preview_halo_clamp;
        self.render_shader_viewport(
            ui,
            ViewportSlot::Playground,
            Vec2::new(w, h),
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

    fn ui_reader(&mut self, ui: &mut egui::Ui) {
        let status = self.reader.status();
        let live = if self.reader_follow_daemon {
            self.daemon.latest_state()
        } else {
            None
        };

        let (axis_deg, strength, halo_clamp, smart_dark, bg_hex, fg_hex) = if let Some(ref st) = live {
            (
                st.axis_deg,
                st.sharpen_strength,
                st.halo_clamp,
                st.smart_dark_amount,
                st.bg_hex.clone(),
                st.fg_hex.clone(),
            )
        } else {
            (
                self.profile.optics.ghost_axis_deg,
                self.wizard.preview_strength,
                self.wizard.preview_halo_clamp,
                self.wizard.preview_smart_dark,
                self.profile.optics.bg_hex.clone(),
                self.profile.optics.fg_hex.clone(),
            )
        };

        ui.horizontal(|ui| {
            let picking = matches!(status, ReaderStatus::Picking);
            let streaming = matches!(status, ReaderStatus::Streaming { .. });
            if ui
                .add_enabled(!picking, egui::Button::new("Pick Window to Capture"))
                .clicked()
            {
                self.reader.start_pick(ui.ctx().clone());
            }
            if ui
                .add_enabled(streaming || picking, egui::Button::new("Stop Capture"))
                .clicked()
            {
                self.reader.stop();
            }
            ui.checkbox(&mut self.reader_follow_daemon, "Follow live daemon telemetry");
            ui.checkbox(&mut self.reader_native_1to1, "1:1 Native Pixels");
            ui.checkbox(&mut self.reader_auto_polarity, "Auto-dark bright windows only");
            ui.separator();
            let src_tag = if self.reader_last_luma > 0.55 { "LIGHT" } else { "DARK" };
            ui.label(format!(
                "src={src_tag} ({:.2}) axis={axis_deg:.0}° sharpen={strength:.2} lat={:.1}ms",
                self.reader_last_luma, self.reader.smoothed_latency_ms
            ));
        });
        ui.separator();

        match status {
            ReaderStatus::Streaming { width, height } => {
                let mut upload = None;
                if let Some(frame) = self.reader.take_new_frame() {
                    self.reader_dims = (frame.width, frame.height);
                    self.reader_last_luma = frame.median_luma;
                    upload = Some((frame.width, frame.height, frame.rgba));
                } else {
                    self.reader_dims = (width, height);
                }
                let ppp = ui.ctx().pixels_per_point().max(1.0);
                let filtered = !self.bypass_raw;
                let eff_strength = if filtered { strength } else { 0.0 };
                let eff_dark = if !filtered {
                    0.0
                } else if self.reader_auto_polarity && self.reader_last_luma <= 0.55 {
                    0.0
                } else {
                    smart_dark
                };
                if self.reader_native_1to1 {
                    let native_size = Vec2::new(
                        self.reader_dims.0 as f32 / ppp,
                        self.reader_dims.1 as f32 / ppp,
                    );
                    egui::ScrollArea::both().show(ui, |ui| {
                        let (rect, _) = ui.allocate_exact_size(native_size, egui::Sense::hover());
                        let visible = rect.intersect(ui.clip_rect());
                        if visible.is_positive() {
                            let uv_rect = compute_uv_rect(rect, visible);
                            let params = build_params(
                                self.reader_dims.0,
                                self.reader_dims.1,
                                axis_deg,
                                eff_strength,
                                halo_clamp,
                                eff_dark,
                                &bg_hex,
                                &fg_hex,
                                self.target_is_srgb,
                                uv_rect,
                            );
                            let cb = egui_wgpu::Callback::new_paint_callback(
                                visible,
                                OpticalPaintCallback {
                                    slot: ViewportSlot::Reader,
                                    params,
                                    upload,
                                },
                            );
                            ui.painter().add(cb);
                        }
                    });
                } else {
                    let avail = ui.available_rect_before_wrap();
                    let _ = ui.allocate_rect(avail, egui::Sense::hover());
                    let fit = fit_aspect_rect(avail, self.reader_dims.0, self.reader_dims.1);
                    let visible = fit.intersect(ui.clip_rect());
                    if visible.is_positive() {
                        let uv_rect = compute_uv_rect(fit, visible);
                        let params = build_params(
                            self.reader_dims.0,
                            self.reader_dims.1,
                            axis_deg,
                            eff_strength,
                            halo_clamp,
                            eff_dark,
                            &bg_hex,
                            &fg_hex,
                            self.target_is_srgb,
                            uv_rect,
                        );
                        let cb = egui_wgpu::Callback::new_paint_callback(
                            visible,
                            OpticalPaintCallback {
                                slot: ViewportSlot::Reader,
                                params,
                                upload,
                            },
                        );
                        ui.painter().add(cb);
                    }
                }
            }
            ReaderStatus::Picking => {
                ui.centered_and_justified(|ui| {
                    ui.label("Select a Wayland window in the desktop portal picker (window-only, no recursive monitor capture).");
                });
            }
            ReaderStatus::Error(err) => {
                ui.colored_label(Color32::from_rgb(240, 120, 120), format!("Capture error: {err}"));
                ui.label("Click 'Pick Window to Capture' to try again.");
            }
            ReaderStatus::Idle => {
                ui.add_space(24.0);
                ui.heading("Targeted Window GPU Reader");
                coaching_box(
                    ui,
                    "How to test a real app window",
                    &[
                        "1. Click 'Pick Window to Capture' above and pick a bright browser, docs, or PDF window.",
                        "2. Leave '1:1 Native Pixels' checked so captured text stays crisp and full-sized.",
                        "3. Press Space anytime to compare Raw vs ClearView, or lean back to watch live telemetry adjust sharpness.",
                    ],
                );
            }
        }
    }
}

impl eframe::App for ClearViewApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        self.frame_times.push(now);
        if self.frame_times.len() > 120 {
            self.frame_times.remove(0);
        }
        self.frame_count += 1;

        let ctx = ui.ctx().clone();
        if !ctx.egui_wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
                self.bypass_raw = !self.bypass_raw;
            }
            if self.tab == AppTab::Blind && !self.blind.is_complete() {
                if ctx.input(|i| i.key_pressed(egui::Key::Num1)) {
                    self.blind.record(BlindChoice::Left);
                } else if ctx.input(|i| i.key_pressed(egui::Key::Num2)) {
                    self.blind.record(BlindChoice::Right);
                } else if ctx.input(|i| i.key_pressed(egui::Key::Num3)) {
                    self.blind.record(BlindChoice::Tie);
                }
            }
        }

        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, AppTab::Wizard, "Calibration Wizard");
                ui.selectable_value(&mut self.tab, AppTab::Sandbox, "A/B Shader Sandbox");
                ui.selectable_value(&mut self.tab, AppTab::Blind, "Blind A/B Test");
                ui.selectable_value(&mut self.tab, AppTab::Reader, "Window Reader");
                ui.separator();

                let mode_text = if self.bypass_raw {
                    RichText::new("RAW BYPASS (Space)").color(Color32::from_rgb(245, 175, 70))
                } else {
                    RichText::new("FILTERED (Space)").color(Color32::from_rgb(120, 220, 150))
                };
                if ui.button(mode_text).clicked() {
                    self.bypass_raw = !self.bypass_raw;
                }

                ui.separator();
                let daemon_color = if self.daemon.is_connected() {
                    Color32::from_rgb(110, 215, 145)
                } else {
                    Color32::from_rgb(175, 115, 115)
                };
                ui.label(
                    RichText::new(if self.daemon.is_connected() {
                        "● daemon"
                    } else {
                        "○ daemon offline"
                    })
                    .color(daemon_color),
                );
                ui.label(format!("{:.0} fps", self.avg_fps()));
            });
        });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            AppTab::Wizard => self.ui_wizard(ui),
            AppTab::Sandbox => self.ui_sandbox(ui),
            AppTab::Blind => self.ui_blind_test(ui),
            AppTab::Reader => self.ui_reader(ui),
        });

        if let Some(target) = self.smoke_frames {
            if self.tab != AppTab::Sandbox {
                self.tab = AppTab::Sandbox;
            }
            if self.frame_count >= target {
                let elapsed = self.start_time.elapsed().as_secs_f32().max(1e-4);
                let fps = self.frame_count as f32 / elapsed;
                eprintln!(
                    "clearview-ui smoke: frames={} elapsed={:.3}s avg_fps={:.1} ppp={:.2} adapter={} format={}",
                    self.frame_count,
                    elapsed,
                    fps,
                    ctx.pixels_per_point(),
                    self.adapter_info,
                    self.target_format
                );
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        if self.smoke_frames.is_some() || self.wizard.is_calibrating() {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

fn main() -> eframe::Result<()> {
    let args = parse_args();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ClearView Linux")
            .with_inner_size([1280.0, 820.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ClearView Linux",
        options,
        Box::new(move |cc| Ok(Box::new(ClearViewApp::new(cc, args)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn profile_atomic_save_round_trip() {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("clearview_ui_prof_{nanos}.json"));
        let mut p = Profile::default();
        p.camera.fx_px = 535.77;
        p.optics.ghost_axis_deg = 75.0;
        clearview_common::save_profile_atomic(&path, &p).unwrap();
        let loaded = load_profile_or_default(&path);
        assert_eq!(loaded, p);
        let _ = std::fs::remove_file(&path);
    }
}
