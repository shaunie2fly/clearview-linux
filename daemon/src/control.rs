use clearview_common::{BacklightConfig, DistancePoint, OpticalState, Profile, Telemetry};

fn round3(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

pub fn interpolate_curve(curve: &[DistancePoint], distance_cm: f32) -> (f32, f32) {
    if curve.is_empty() {
        return (0.35, 0.028);
    }
    if curve.len() == 1 || distance_cm <= curve[0].cm {
        return (curve[0].sharpen, curve[0].tracking_em);
    }
    let last = &curve[curve.len() - 1];
    if distance_cm >= last.cm {
        return (last.sharpen, last.tracking_em);
    }
    for pair in curve.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if distance_cm >= a.cm && distance_cm <= b.cm {
            let span = (b.cm - a.cm).max(1e-4);
            let t = ((distance_cm - a.cm) / span).clamp(0.0, 1.0);
            let sharpen = a.sharpen + t * (b.sharpen - a.sharpen);
            let tracking = a.tracking_em + t * (b.tracking_em - a.tracking_em);
            return (sharpen, tracking);
        }
    }
    (last.sharpen, last.tracking_em)
}

pub fn compute_target_backlight_pct(
    cfg: &BacklightConfig,
    ambient_score: f32,
    dry_eye_risk: bool,
) -> u8 {
    let amb = ambient_score.clamp(0.0, 1.0);
    let min_p = cfg.min_pct as f32;
    let max_p = cfg.max_pct as f32;
    let dark_cap = cfg.glare_clamp_dark_room_pct.clamp(cfg.min_pct, cfg.max_pct) as f32;

    let mut target = if amb <= 0.25 {
        let t = amb / 0.25;
        min_p + t * (dark_cap - min_p)
    } else {
        let t = (amb - 0.25) / 0.75;
        dark_cap + t * (max_p - dark_cap)
    };

    if dry_eye_risk {
        target = (target - 5.0).max(min_p);
    }
    target.round().clamp(min_p, max_p) as u8
}

pub fn compute_optical_state(profile: &Profile, telemetry: &Telemetry, enabled: bool) -> OpticalState {
    let target_backlight_pct = compute_target_backlight_pct(
        &profile.backlight,
        telemetry.ambient_score,
        telemetry.face_detected && telemetry.dry_eye_risk,
    );

    if !enabled {
        return OpticalState {
            msg_type: "optical_state".to_string(),
            enabled: false,
            axis_deg: profile.optics.ghost_axis_deg,
            sharpen_strength: 0.0,
            halo_clamp: 0.12,
            smart_dark_amount: 0.0,
            bg_hex: profile.optics.bg_hex.clone(),
            fg_hex: profile.optics.fg_hex.clone(),
            letter_spacing_em: 0.0,
            target_backlight_pct,
        };
    }

    let (mut sharpen, mut tracking_em) =
        interpolate_curve(&profile.optics.distance_curve, telemetry.distance_cm);

    if telemetry.face_detected {
        if telemetry.squint_detected {
            sharpen += 0.08;
            tracking_em += 0.005;
        }
        if telemetry.dry_eye_risk {
            tracking_em += 0.004;
        }
    }

    sharpen = sharpen.clamp(0.0, 1.0);
    tracking_em = tracking_em.clamp(0.0, profile.optics.max_letter_spacing_em);
    let halo_clamp = (0.12 + 0.16 * sharpen).clamp(0.05, 0.35);
    let smart_dark_amount = if profile.optics.prefer_dark_mode {
        1.0
    } else {
        0.0
    };

    OpticalState {
        msg_type: "optical_state".to_string(),
        enabled: true,
        axis_deg: (profile.optics.ghost_axis_deg * 10.0).round() / 10.0,
        sharpen_strength: round3(sharpen),
        halo_clamp: round3(halo_clamp),
        smart_dark_amount,
        bg_hex: profile.optics.bg_hex.clone(),
        fg_hex: profile.optics.fg_hex.clone(),
        letter_spacing_em: round3(tracking_em),
        target_backlight_pct,
    }
}

pub fn should_broadcast(prev: &OpticalState, next: &OpticalState) -> bool {
    prev.enabled != next.enabled
        || prev.bg_hex != next.bg_hex
        || prev.fg_hex != next.fg_hex
        || (prev.axis_deg - next.axis_deg).abs() > 0.5
        || (prev.sharpen_strength - next.sharpen_strength).abs() >= 0.02
        || (prev.letter_spacing_em - next.letter_spacing_em).abs() >= 0.002
        || prev.target_backlight_pct.abs_diff(next.target_backlight_pct) >= 2
        || (prev.smart_dark_amount - next.smart_dark_amount).abs() >= 0.05
}

pub struct ControlEngine {
    profile: Profile,
    enabled: bool,
    last_telemetry: Telemetry,
    current_state: OpticalState,
}

impl ControlEngine {
    pub fn new(profile: Profile) -> Self {
        let last_telemetry = Telemetry::default();
        let current_state = compute_optical_state(&profile, &last_telemetry, true);
        Self {
            profile,
            enabled: true,
            last_telemetry,
            current_state,
        }
    }

    pub fn on_telemetry(&mut self, telemetry: Telemetry) -> Option<OpticalState> {
        self.last_telemetry = telemetry;
        let next = compute_optical_state(&self.profile, &self.last_telemetry, self.enabled);
        if should_broadcast(&self.current_state, &next) {
            self.current_state = next.clone();
            Some(next)
        } else {
            None
        }
    }

    pub fn on_profile_reload(&mut self, profile: Profile) -> OpticalState {
        self.profile = profile;
        self.current_state =
            compute_optical_state(&self.profile, &self.last_telemetry, self.enabled);
        self.current_state.clone()
    }

    pub fn set_enabled(&mut self, enabled: bool) -> OpticalState {
        self.enabled = enabled;
        self.current_state =
            compute_optical_state(&self.profile, &self.last_telemetry, self.enabled);
        self.current_state.clone()
    }

    pub fn state(&self) -> &OpticalState {
        &self.current_state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_and_clamps_distance_curve() {
        let curve = Profile::default().optics.distance_curve;
        let (s30, t30) = interpolate_curve(&curve, 30.0);
        assert!((s30 - 0.45).abs() < 1e-4 && (t30 - 0.035).abs() < 1e-4);

        let (s47, t47) = interpolate_curve(&curve, 47.5);
        assert!((s47 - 0.35).abs() < 1e-4 && (t47 - 0.0275).abs() < 1e-4);

        let (s65, t65) = interpolate_curve(&curve, 65.0);
        assert!((s65 - 0.40).abs() < 1e-4 && (t65 - 0.0325).abs() < 1e-4);

        let (s90, t90) = interpolate_curve(&curve, 90.0);
        assert!((s90 - 0.55).abs() < 1e-4 && (t90 - 0.045).abs() < 1e-4);
    }

    #[test]
    fn dark_room_glare_clamp_holds() {
        let cfg = Profile::default().backlight;
        assert_eq!(compute_target_backlight_pct(&cfg, 0.0, false), 20);
        assert!(compute_target_backlight_pct(&cfg, 0.15, false) <= 40);
        assert_eq!(compute_target_backlight_pct(&cfg, 0.25, false), 40);
        assert_eq!(compute_target_backlight_pct(&cfg, 1.0, false), 85);
        assert_eq!(compute_target_backlight_pct(&cfg, 0.25, true), 35);
    }

    #[test]
    fn squint_and_dry_eye_stay_within_caps() {
        let p = Profile::default();
        let t = Telemetry {
            face_detected: true,
            distance_cm: 75.0,
            ambient_score: 0.5,
            squint_detected: true,
            dry_eye_risk: true,
            ..Telemetry::default()
        };
        let state = compute_optical_state(&p, &t, true);
        assert!(state.sharpen_strength > 0.55 && state.sharpen_strength <= 1.0);
        assert!((state.letter_spacing_em - p.optics.max_letter_spacing_em).abs() < 1e-4);
    }

    #[test]
    fn disabled_zeroes_optical_effects() {
        let p = Profile::default();
        let t = Telemetry::default();
        let s = compute_optical_state(&p, &t, false);
        assert!(!s.enabled);
        assert_eq!(s.sharpen_strength, 0.0);
        assert_eq!(s.smart_dark_amount, 0.0);
        assert_eq!(s.letter_spacing_em, 0.0);
    }

    #[test]
    fn hysteresis_suppresses_tiny_jitter() {
        let mut engine = ControlEngine::new(Profile::default());
        let base = Telemetry {
            face_detected: true,
            distance_cm: 55.0,
            ambient_score: 0.5,
            ..Telemetry::default()
        };
        let _ = engine.on_telemetry(base.clone());

        let tiny = Telemetry {
            distance_cm: 55.5,
            ambient_score: 0.505,
            ..base.clone()
        };
        assert!(engine.on_telemetry(tiny).is_none());

        let big = Telemetry {
            distance_cm: 75.0,
            ambient_score: 0.1,
            ..base
        };
        assert!(engine.on_telemetry(big).is_some());
    }
}
