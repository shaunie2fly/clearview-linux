use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

pub const MAX_STEP_PCT: u8 = 2;
pub const STEP_INTERVAL: Duration = Duration::from_millis(300);
pub const MANUAL_OVERRIDE_TOLERANCE_PCT: u8 = 2;
pub const MANUAL_OVERRIDE_PAUSE: Duration = Duration::from_secs(15 * 60);

pub trait BacklightBackend: Send {
    fn device_name(&self) -> &str;
    fn read_raw(&self) -> io::Result<(u32, u32)>;
    fn write_raw(&mut self, value: u32) -> io::Result<()>;
}

pub struct LinuxBacklight {
    device: String,
    dir: PathBuf,
    dbus: Option<zbus::blocking::Connection>,
}

impl LinuxBacklight {
    pub fn discover(preferred: Option<&str>) -> Option<Self> {
        let base = PathBuf::from("/sys/class/backlight");
        if let Some(name) = preferred {
            let dir = base.join(name);
            if dir.join("brightness").is_file() && dir.join("max_brightness").is_file() {
                return Some(Self {
                    device: name.to_string(),
                    dir,
                    dbus: None,
                });
            }
            return None;
        }

        let mut names: Vec<String> = fs::read_dir(&base)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.join("brightness").is_file() && p.join("max_brightness").is_file() {
                    e.file_name().into_string().ok()
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        if names.is_empty() {
            return None;
        }

        let chosen = names
            .iter()
            .find(|n| n.starts_with("amdgpu_bl"))
            .or_else(|| names.iter().find(|n| n.as_str() == "intel_backlight"))
            .or_else(|| names.iter().find(|n| n.starts_with("acpi_video")))
            .unwrap_or(&names[0])
            .clone();

        Some(Self {
            dir: base.join(&chosen),
            device: chosen,
            dbus: None,
        })
    }

    fn write_via_logind(&mut self, value: u32) -> io::Result<()> {
        if self.dbus.is_none() {
            let conn = zbus::blocking::Connection::system()
                .map_err(|e| io::Error::other(format!("system bus: {e}")))?;
            self.dbus = Some(conn);
        }
        let conn = self.dbus.as_ref().unwrap();
        conn.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &("backlight", self.device.as_str(), value),
        )
        .map_err(|e| io::Error::other(format!("logind SetBrightness: {e}")))?;
        Ok(())
    }

    fn write_via_brightnessctl(&self, value: u32) -> io::Result<()> {
        let status = Command::new("brightnessctl")
            .args(["-q", "-d", &self.device, "set", &value.to_string()])
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("brightnessctl exited {status}")))
        }
    }
}

impl BacklightBackend for LinuxBacklight {
    fn device_name(&self) -> &str {
        &self.device
    }

    fn read_raw(&self) -> io::Result<(u32, u32)> {
        // Read `brightness` (not `actual_brightness`) to avoid AMD ABM/rounding drift false triggers.
        let cur: u32 = fs::read_to_string(self.dir.join("brightness"))?
            .trim()
            .parse()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let max: u32 = fs::read_to_string(self.dir.join("max_brightness"))?
            .trim()
            .parse()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if max == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "max_brightness is 0"));
        }
        Ok((cur, max))
    }

    fn write_raw(&mut self, value: u32) -> io::Result<()> {
        // 1. Direct sysfs (when udev rule grants write access)
        if fs::write(self.dir.join("brightness"), value.to_string()).is_ok() {
            return Ok(());
        }
        // 2. systemd-logind D-Bus SetBrightness (works without root or brightnessctl)
        let logind_err = match self.write_via_logind(value) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        // 3. brightnessctl CLI fallback
        self.write_via_brightnessctl(value)
            .map_err(|cli_err| io::Error::other(format!("{logind_err}; {cli_err}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    AtTarget,
    Stepped(u8),
    PausedManualOverride,
    Error(String),
}

pub struct BacklightController<B: BacklightBackend> {
    backend: B,
    target_pct: u8,
    last_written_pct: Option<u8>,
    paused_until: Option<Instant>,
}

impl<B: BacklightBackend> BacklightController<B> {
    pub fn new(backend: B, initial_target_pct: u8) -> Self {
        Self {
            backend,
            target_pct: initial_target_pct.min(100),
            last_written_pct: None,
            paused_until: None,
        }
    }

    pub fn set_target_pct(&mut self, target_pct: u8) {
        self.target_pct = target_pct.min(100);
    }

    pub fn step(&mut self, now: Instant) -> StepOutcome {
        let (cur_raw, max_raw) = match self.backend.read_raw() {
            Ok(v) => v,
            Err(e) => return StepOutcome::Error(e.to_string()),
        };
        let cur_pct = ((cur_raw as f64 / max_raw as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;

        if let Some(expected) = self.last_written_pct {
            if cur_pct.abs_diff(expected) > MANUAL_OVERRIDE_TOLERANCE_PCT {
                self.paused_until = Some(now + MANUAL_OVERRIDE_PAUSE);
                self.last_written_pct = Some(cur_pct);
                eprintln!(
                    "clearview-daemon: manual brightness override ({expected}% -> {cur_pct}%); pausing auto-backlight 15m"
                );
                return StepOutcome::PausedManualOverride;
            }
        }

        if let Some(until) = self.paused_until {
            if now < until {
                self.last_written_pct = Some(cur_pct);
                return StepOutcome::PausedManualOverride;
            }
            self.paused_until = None;
        }

        if cur_pct == self.target_pct {
            self.last_written_pct = Some(cur_pct);
            return StepOutcome::AtTarget;
        }

        let next_pct = if self.target_pct > cur_pct {
            (cur_pct + MAX_STEP_PCT).min(self.target_pct)
        } else {
            cur_pct.saturating_sub(MAX_STEP_PCT).max(self.target_pct)
        };

        let next_raw = ((next_pct as f64 / 100.0) * max_raw as f64)
            .round()
            .clamp(1.0, max_raw as f64) as u32;

        match self.backend.write_raw(next_raw) {
            Ok(()) => {
                self.last_written_pct = Some(next_pct);
                StepOutcome::Stepped(next_pct)
            }
            Err(e) => StepOutcome::Error(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBacklight {
        cur: u32,
        max: u32,
        writes: Vec<u32>,
    }

    impl BacklightBackend for MockBacklight {
        fn device_name(&self) -> &str {
            "mock_bl0"
        }
        fn read_raw(&self) -> io::Result<(u32, u32)> {
            Ok((self.cur, self.max))
        }
        fn write_raw(&mut self, value: u32) -> io::Result<()> {
            self.cur = value;
            self.writes.push(value);
            Ok(())
        }
    }

    #[test]
    fn slew_rate_caps_at_2_pct_per_tick() {
        let mut ctrl = BacklightController::new(
            MockBacklight {
                cur: 50,
                max: 100,
                writes: vec![],
            },
            40,
        );
        let t0 = Instant::now();
        assert_eq!(ctrl.step(t0), StepOutcome::Stepped(48));
        assert_eq!(ctrl.step(t0 + STEP_INTERVAL), StepOutcome::Stepped(46));
        assert_eq!(ctrl.step(t0 + 2 * STEP_INTERVAL), StepOutcome::Stepped(44));
        assert_eq!(ctrl.step(t0 + 3 * STEP_INTERVAL), StepOutcome::Stepped(42));
        assert_eq!(ctrl.step(t0 + 4 * STEP_INTERVAL), StepOutcome::Stepped(40));
        assert_eq!(ctrl.step(t0 + 5 * STEP_INTERVAL), StepOutcome::AtTarget);
    }

    #[test]
    fn manual_override_pauses_15_min_then_resumes() {
        let mut ctrl = BacklightController::new(
            MockBacklight {
                cur: 50,
                max: 100,
                writes: vec![],
            },
            40,
        );
        let t0 = Instant::now();
        assert_eq!(ctrl.step(t0), StepOutcome::Stepped(48));

        // Simulate ±2% drift -> must NOT trigger pause
        ctrl.backend.cur = 50;
        assert_eq!(ctrl.step(t0 + STEP_INTERVAL), StepOutcome::Stepped(48));

        // Simulate manual key jump (+15%) -> pauses for 15m
        ctrl.backend.cur = 63;
        assert_eq!(
            ctrl.step(t0 + 2 * STEP_INTERVAL),
            StepOutcome::PausedManualOverride
        );
        assert_eq!(
            ctrl.step(t0 + Duration::from_secs(14 * 60)),
            StepOutcome::PausedManualOverride
        );

        // After 15 minutes, resumes stepping smoothly
        assert_eq!(
            ctrl.step(t0 + 2 * STEP_INTERVAL + MANUAL_OVERRIDE_PAUSE + Duration::from_secs(1)),
            StepOutcome::Stepped(61)
        );
    }
}
