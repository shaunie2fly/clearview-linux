use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn default_telemetry_type() -> String {
    "telemetry".to_string()
}

fn default_optical_state_type() -> String {
    "optical_state".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    #[serde(rename = "type", default = "default_telemetry_type")]
    pub msg_type: String,
    pub timestamp_ms: u64,
    pub face_detected: bool,
    pub distance_cm: f32,
    pub ambient_score: f32,
    pub blink_rpm: f32,
    pub dry_eye_risk: bool,
    pub squint_detected: bool,
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iris_px: Option<f32>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            msg_type: default_telemetry_type(),
            timestamp_ms: 0,
            face_detected: false,
            distance_cm: 55.0,
            ambient_score: 0.5,
            blink_rpm: 14.0,
            dry_eye_risk: false,
            squint_detected: false,
            confidence: 0.0,
            iris_px: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpticalState {
    #[serde(rename = "type", default = "default_optical_state_type")]
    pub msg_type: String,
    pub enabled: bool,
    pub axis_deg: f32,
    pub sharpen_strength: f32,
    pub halo_clamp: f32,
    pub smart_dark_amount: f32,
    pub bg_hex: String,
    pub fg_hex: String,
    pub letter_spacing_em: f32,
    pub target_backlight_pct: u8,
}

impl Default for OpticalState {
    fn default() -> Self {
        Self {
            msg_type: default_optical_state_type(),
            enabled: true,
            axis_deg: 90.0,
            sharpen_strength: 0.35,
            halo_clamp: 0.18,
            smart_dark_amount: 1.0,
            bg_hex: "#16181D".to_string(),
            fg_hex: "#D6DAE2".to_string(),
            letter_spacing_em: 0.028,
            target_backlight_pct: 42,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub version: u32,
    pub camera: CameraConfig,
    pub optics: OpticsConfig,
    pub backlight: BacklightConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraConfig {
    pub device: String,
    pub fx_px: f32,
    pub ipd_mm: f32,
    pub poll_hz: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistancePoint {
    pub cm: f32,
    pub sharpen: f32,
    pub tracking_em: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpticsConfig {
    pub ghost_axis_deg: f32,
    pub prefer_dark_mode: bool,
    pub bg_hex: String,
    pub fg_hex: String,
    pub max_letter_spacing_em: f32,
    pub distance_curve: Vec<DistancePoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacklightConfig {
    pub min_pct: u8,
    pub max_pct: u8,
    pub glare_clamp_dark_room_pct: u8,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: 1,
            camera: CameraConfig {
                device: "/dev/video0".to_string(),
                fx_px: 920.0,
                ipd_mm: 64.0,
                poll_hz: 3.0,
            },
            optics: OpticsConfig {
                ghost_axis_deg: 90.0,
                prefer_dark_mode: true,
                bg_hex: "#16181D".to_string(),
                fg_hex: "#D6DAE2".to_string(),
                max_letter_spacing_em: 0.045,
                distance_curve: vec![
                    DistancePoint {
                        cm: 40.0,
                        sharpen: 0.45,
                        tracking_em: 0.035,
                    },
                    DistancePoint {
                        cm: 55.0,
                        sharpen: 0.25,
                        tracking_em: 0.020,
                    },
                    DistancePoint {
                        cm: 75.0,
                        sharpen: 0.55,
                        tracking_em: 0.045,
                    },
                ],
            },
            backlight: BacklightConfig {
                min_pct: 20,
                max_pct: 85,
                glare_clamp_dark_room_pct: 40,
            },
        }
    }
}

impl Profile {
    pub fn default_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("clearview").join("profile.json"));
            }
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config").join("clearview").join("profile.json"))
    }
}

/// Sanitize profile bounds and guarantee a sorted, non-empty distance curve.
pub fn sanitize_profile(mut p: Profile) -> Profile {
    if p.optics.distance_curve.is_empty() {
        p.optics.distance_curve = Profile::default().optics.distance_curve;
    }
    p.optics
        .distance_curve
        .retain(|pt| pt.cm.is_finite() && pt.sharpen.is_finite() && pt.tracking_em.is_finite());
    if p.optics.distance_curve.is_empty() {
        p.optics.distance_curve = Profile::default().optics.distance_curve;
    }
    p.optics
        .distance_curve
        .sort_by(|a, b| a.cm.partial_cmp(&b.cm).unwrap_or(std::cmp::Ordering::Equal));

    p.optics.ghost_axis_deg = p.optics.ghost_axis_deg.rem_euclid(180.0);
    p.optics.max_letter_spacing_em = p.optics.max_letter_spacing_em.clamp(0.0, 0.1);
    for pt in &mut p.optics.distance_curve {
        pt.sharpen = pt.sharpen.clamp(0.0, 1.0);
        pt.tracking_em = pt.tracking_em.clamp(0.0, p.optics.max_letter_spacing_em);
    }

    p.backlight.max_pct = p.backlight.max_pct.min(100);
    p.backlight.min_pct = p.backlight.min_pct.min(p.backlight.max_pct);
    p.backlight.glare_clamp_dark_room_pct = p
        .backlight
        .glare_clamp_dark_room_pct
        .clamp(p.backlight.min_pct, p.backlight.max_pct);

    p.camera.poll_hz = p.camera.poll_hz.clamp(1.0, 10.0);
    p
}

/// Sanitize and atomically save `profile` to `path` via PID-scoped temp file + rename.
pub fn save_profile_atomic(path: &Path, profile: &Profile) -> io::Result<()> {
    let clean = sanitize_profile(profile.clone());
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut data = serde_json::to_string_pretty(&clean)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    data.push('\n');
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Load & sanitize `path`, or write and return defaults if missing.
pub fn load_or_create_profile(path: &Path) -> Profile {
    if path.is_file() {
        match reload_profile(path) {
            Ok(p) => return p,
            Err(err) => {
                eprintln!(
                    "clearview: invalid profile {} ({err}); using defaults",
                    path.display()
                );
                return Profile::default();
            }
        }
    }

    let default = Profile::default();
    if let Err(err) = save_profile_atomic(path, &default) {
        eprintln!(
            "clearview: could not write default profile {} ({err})",
            path.display()
        );
    }
    default
}

/// Load & sanitize `path` if present, otherwise return defaults without writing to disk.
pub fn load_profile_or_default(path: &Path) -> Profile {
    if path.is_file() {
        if let Ok(p) = reload_profile(path) {
            return p;
        }
    }
    Profile::default()
}

/// Strict read + parse + sanitize for live reload (caller keeps previous profile on error).
pub fn reload_profile(path: &Path) -> Result<Profile, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let parsed: Profile =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
    Ok(sanitize_profile(parsed))
}

/// Compute sRGB-encoded Rec. 709 relative luma in [0.0, 1.0] from a `#RRGGBB` or `RRGGBB` string.
pub fn hex_to_srgb_luma(hex: &str) -> Option<f32> {
    let trimmed = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if trimmed.len() != 6 || !trimmed.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&trimmed[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&trimmed[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&trimmed[4..6], 16).ok()? as f32 / 255.0;
    Some(0.2126 * r + 0.7152 * g + 0.0722 * b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_round_trip_matches_handover_spec() {
        let raw = r#"{
          "type": "telemetry",
          "timestamp_ms": 1735270000000,
          "face_detected": true,
          "distance_cm": 54.2,
          "ambient_score": 0.32,
          "blink_rpm": 14.0,
          "dry_eye_risk": false,
          "squint_detected": false,
          "confidence": 0.91
        }"#;
        let parsed: Telemetry = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.msg_type, "telemetry");
        assert_eq!(parsed.timestamp_ms, 1735270000000);
        assert!(parsed.face_detected);
        assert!((parsed.distance_cm - 54.2).abs() < 1e-4);
        assert!((parsed.ambient_score - 0.32).abs() < 1e-4);
        assert!((parsed.blink_rpm - 14.0).abs() < 1e-4);
        assert!(!parsed.dry_eye_risk);
        assert!(!parsed.squint_detected);
        assert!((parsed.confidence - 0.91).abs() < 1e-4);

        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(reserialized["type"], "telemetry");
        let reparsed: Telemetry = serde_json::from_value(reserialized).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn optical_state_round_trip_matches_handover_spec() {
        let raw = r##"{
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
        }"##;
        let parsed: OpticalState = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed, OpticalState::default());

        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(reserialized["type"], "optical_state");
        assert_eq!(serde_json::from_value::<OpticalState>(reserialized).unwrap(), parsed);
    }

    #[test]
    fn profile_round_trip_matches_handover_spec() {
        let raw = r##"{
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
        }"##;
        let parsed: Profile = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed, Profile::default());

        let encoded = serde_json::to_string(&parsed).unwrap();
        assert_eq!(serde_json::from_str::<Profile>(&encoded).unwrap(), parsed);
    }

    #[test]
    fn hex_to_srgb_luma_checks_palette_constants() {
        let bg = hex_to_srgb_luma("#16181D").unwrap();
        let fg = hex_to_srgb_luma("#D6DAE2").unwrap();
        assert!((bg - 0.0938).abs() < 0.005, "bg={bg}");
        assert!((fg - 0.854).abs() < 0.01, "fg={fg}");
        assert_eq!(hex_to_srgb_luma("#000000"), Some(0.0));
        assert_eq!(hex_to_srgb_luma("#FFFFFF"), Some(1.0));
        assert_eq!(hex_to_srgb_luma("bad"), None);
    }

    fn tmp_profile_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("clearview_cfg_{tag}_{nanos}.json"))
    }

    #[test]
    fn creates_default_and_round_trips_atomically() {
        let path = tmp_profile_path("roundtrip");
        let loaded = load_or_create_profile(&path);
        assert_eq!(loaded, Profile::default());
        assert!(path.is_file());

        let mut updated = loaded.clone();
        updated.optics.ghost_axis_deg = 45.0;
        save_profile_atomic(&path, &updated).unwrap();

        let reloaded = reload_profile(&path).unwrap();
        assert!((reloaded.optics.ghost_axis_deg - 45.0).abs() < 1e-4);
        assert_eq!(load_profile_or_default(&path), reloaded);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reload_rejects_malformed_json() {
        let path = tmp_profile_path("malformed");
        fs::write(&path, "{not json").unwrap();
        assert!(reload_profile(&path).is_err());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn sanitize_sorts_curve_and_clamps_backlight() {
        let mut p = Profile::default();
        p.optics.ghost_axis_deg = -15.0;
        p.optics.max_letter_spacing_em = 0.2;
        p.optics.distance_curve = vec![
            DistancePoint {
                cm: 75.0,
                sharpen: 1.5,
                tracking_em: 0.5,
            },
            DistancePoint {
                cm: 40.0,
                sharpen: -0.2,
                tracking_em: -0.1,
            },
        ];
        p.backlight.min_pct = 50;
        p.backlight.max_pct = 30;
        p.backlight.glare_clamp_dark_room_pct = 90;

        let s = sanitize_profile(p);
        assert_eq!(s.optics.distance_curve[0].cm, 40.0);
        assert_eq!(s.optics.distance_curve[0].sharpen, 0.0);
        assert_eq!(s.optics.distance_curve[0].tracking_em, 0.0);
        assert_eq!(s.optics.distance_curve[1].cm, 75.0);
        assert_eq!(s.optics.distance_curve[1].sharpen, 1.0);
        assert!((s.optics.max_letter_spacing_em - 0.1).abs() < 1e-5);
        assert!((s.optics.distance_curve[1].tracking_em - 0.1).abs() < 1e-5);
        assert!((s.optics.ghost_axis_deg - 165.0).abs() < 1e-4);
        assert_eq!(s.backlight.min_pct, 30);
        assert_eq!(s.backlight.max_pct, 30);
        assert_eq!(s.backlight.glare_clamp_dark_room_pct, 30);
    }
}
