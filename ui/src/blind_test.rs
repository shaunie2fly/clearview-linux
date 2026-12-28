use crate::shader::ViewportSlot;
use crate::text_raster::BLIND_SAMPLES;
use crate::ClearViewApp;
use eframe::egui::{self, Vec2};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TOTAL_TRIALS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlindMode {
    FullAssistVsRaw,
    SharpenOnlyOnSlate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlindChoice {
    Left,
    Right,
    Tie,
}

#[derive(Debug, Clone, Copy)]
pub struct BlindTrial {
    pub filtered_on_left: bool,
    pub sample_idx: usize,
    pub choice: Option<BlindChoice>,
}

pub struct BlindTestState {
    pub mode: BlindMode,
    pub trials: Vec<BlindTrial>,
    pub current: usize,
}

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
}

impl BlindTestState {
    pub fn new(sample_count: usize) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0xC1EA_4B1E_2026);
        Self::new_with_seed(seed, sample_count, BlindMode::FullAssistVsRaw)
    }

    pub fn new_with_seed(seed: u64, sample_count: usize, mode: BlindMode) -> Self {
        let mut rng = Lcg(seed);
        let sc = sample_count.max(1);
        let trials = (0..TOTAL_TRIALS)
            .map(|i| BlindTrial {
                filtered_on_left: (rng.next_u64() & 1) == 1,
                sample_idx: i % sc,
                choice: None,
            })
            .collect();
        Self {
            mode,
            trials,
            current: 0,
        }
    }

    pub fn is_complete(&self) -> bool {
        self.current >= self.trials.len()
    }

    pub fn current_trial(&self) -> Option<&BlindTrial> {
        self.trials.get(self.current)
    }

    pub fn record(&mut self, choice: BlindChoice) {
        if let Some(t) = self.trials.get_mut(self.current) {
            t.choice = Some(choice);
            self.current += 1;
        }
    }

    pub fn reset(&mut self, sample_count: usize) {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5EED_CAFE);
        *self = Self::new_with_seed(seed, sample_count, self.mode);
    }

    pub fn summary(&self) -> BlindSummary {
        let mut filtered_wins = 0usize;
        let mut raw_wins = 0usize;
        let mut ties = 0usize;
        for t in &self.trials {
            match t.choice {
                Some(BlindChoice::Left) => {
                    if t.filtered_on_left {
                        filtered_wins += 1;
                    } else {
                        raw_wins += 1;
                    }
                }
                Some(BlindChoice::Right) => {
                    if t.filtered_on_left {
                        raw_wins += 1;
                    } else {
                        filtered_wins += 1;
                    }
                }
                Some(BlindChoice::Tie) => ties += 1,
                None => {}
            }
        }
        let decisive = filtered_wins + raw_wins;
        let p_value = binomial_upper_tail(filtered_wins, decisive);
        BlindSummary {
            filtered_wins,
            raw_wins,
            ties,
            decisive,
            p_value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlindSummary {
    pub filtered_wins: usize,
    pub raw_wins: usize,
    pub ties: usize,
    pub decisive: usize,
    pub p_value: f64,
}

/// Exact one-sided binomial p-value P(X >= k | n, p = 0.5).
pub fn binomial_upper_tail(k: usize, n: usize) -> f64 {
    if n == 0 || k == 0 {
        return 1.0;
    }
    if k > n {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    let denom = 2.0_f64.powi(n as i32);
    for i in k..=n {
        sum += binom(n, i);
    }
    (sum / denom).clamp(0.0, 1.0)
}

fn binom(n: usize, k: usize) -> f64 {
    let k = k.min(n - k);
    let mut res = 1.0_f64;
    for i in 0..k {
        res *= (n - i) as f64;
        res /= (i + 1) as f64;
    }
    res
}

impl ClearViewApp {
    pub(crate) fn ui_blind_test(&mut self, ui: &mut egui::Ui) {
        ui.heading("Blind A/B Legibility Verifier (10 trials)");
        ui.label("Labels are hidden and randomly swapped left/right. Pick whichever sample looks sharper and calmer — keys 1, 2, or 3.");
        ui.horizontal(|ui| {
            let prev = self.blind.mode;
            ui.radio_value(&mut self.blind.mode, BlindMode::FullAssistVsRaw, "Full Assist vs Raw");
            ui.radio_value(&mut self.blind.mode, BlindMode::SharpenOnlyOnSlate, "Sharpen-Only A/B (same dark slate)");
            if ui.button("Restart").clicked() || self.blind.mode != prev {
                self.blind.reset(BLIND_SAMPLES.len());
            }
        });
        ui.separator();

        if self.blind.is_complete() {
            let s = self.blind.summary();
            ui.heading("Results");
            ui.label(format!(
                "Filtered wins: {} | Raw wins: {} | Ties: {}",
                s.filtered_wins, s.raw_wins, s.ties
            ));
            if s.decisive > 0 {
                let pct = (s.filtered_wins as f64 / s.decisive as f64) * 100.0;
                ui.label(format!(
                    "Filtered win rate (decisive): {:.1}% ({}/{}) — exact one-sided p = {:.4}",
                    pct, s.filtered_wins, s.decisive, s.p_value
                ));
            }
            return;
        }

        let trial = *self.blind.current_trial().unwrap();
        ui.label(format!(
            "Trial {} of {} — pick the clearer paragraph (keys: 1 = Left, 2 = Right, 3 = Tie)",
            self.blind.current + 1,
            self.blind.trials.len()
        ));
        ui.add_space(6.0);

        let col_w = ((ui.available_width() - 16.0) * 0.5).max(200.0);
        let light_source = self.blind.mode == BlindMode::FullAssistVsRaw;
        let smart_dark = if light_source { self.wizard.preview_smart_dark } else { 0.0 };
        let strength = self.wizard.preview_strength;
        let halo = self.wizard.preview_halo_clamp;
        let tracking_filt = self.wizard.preview_tracking_em;
        let text = BLIND_SAMPLES[trial.sample_idx % BLIND_SAMPLES.len()];

        ui.horizontal(|ui| {
            let left_filt = trial.filtered_on_left;
            ui.vertical(|ui| {
                ui.strong("Sample A (Left)");
                self.render_shader_viewport(
                    ui,
                    ViewportSlot::BlindA,
                    Vec2::new(col_w, 220.0),
                    text,
                    trial.sample_idx,
                    light_source,
                    if left_filt { tracking_filt } else { 0.0 },
                    left_filt,
                    smart_dark,
                    strength,
                    halo,
                );
            });
            ui.add_space(12.0);
            let right_filt = !trial.filtered_on_left;
            ui.vertical(|ui| {
                ui.strong("Sample B (Right)");
                self.render_shader_viewport(
                    ui,
                    ViewportSlot::BlindB,
                    Vec2::new(col_w, 220.0),
                    text,
                    trial.sample_idx,
                    light_source,
                    if right_filt { tracking_filt } else { 0.0 },
                    right_filt,
                    smart_dark,
                    strength,
                    halo,
                );
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Left (A) is clearer [1]").clicked() {
                self.blind.record(BlindChoice::Left);
            }
            if ui.button("Right (B) is clearer [2]").clicked() {
                self.blind.record(BlindChoice::Right);
            }
            if ui.button("No difference [3]").clicked() {
                self.blind.record(BlindChoice::Tie);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_binomial_p_values() {
        assert!((binomial_upper_tail(8, 10) - 0.0546875).abs() < 1e-6);
        assert!((binomial_upper_tail(9, 10) - 0.0107421875).abs() < 1e-6);
        assert!((binomial_upper_tail(10, 10) - 0.0009765625).abs() < 1e-6);
        assert_eq!(binomial_upper_tail(0, 0), 1.0);
    }

    #[test]
    fn tracks_10_blind_trials_and_maps_hidden_side() {
        let mut st = BlindTestState::new_with_seed(42, 3, BlindMode::FullAssistVsRaw);
        assert_eq!(st.trials.len(), 10);
        for _ in 0..10 {
            let side = if st.current_trial().unwrap().filtered_on_left {
                BlindChoice::Left
            } else {
                BlindChoice::Right
            };
            st.record(side);
        }
        assert!(st.is_complete());
        let s = st.summary();
        assert_eq!(s.filtered_wins, 10);
        assert_eq!(s.raw_wins, 0);
        assert_eq!(s.ties, 0);
        assert!((s.p_value - 0.0009765625).abs() < 1e-6);
    }
}
