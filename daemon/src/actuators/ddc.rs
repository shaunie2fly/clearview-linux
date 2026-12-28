use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

pub struct DdcController {
    displays: Vec<u32>,
    last_sent_pct: Option<u8>,
    last_sent_at: Option<Instant>,
}

impl DdcController {
    pub async fn probe() -> Self {
        let output = tokio::time::timeout(
            Duration::from_secs(3),
            Command::new("ddcutil")
                .args(["detect", "--brief"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await;

        let displays = match output {
            Ok(Ok(out)) => parse_display_numbers(&String::from_utf8_lossy(&out.stdout)),
            _ => Vec::new(),
        };

        if displays.is_empty() {
            eprintln!("clearview-daemon: 0 external DDC displays; ddcutil actuator idle");
        } else {
            eprintln!("clearview-daemon: detected external DDC displays: {displays:?}");
        }

        Self {
            displays,
            last_sent_pct: None,
            last_sent_at: None,
        }
    }

    pub fn idle() -> Self {
        Self {
            displays: Vec::new(),
            last_sent_pct: None,
            last_sent_at: None,
        }
    }

    pub async fn apply_pct(&mut self, target_pct: u8) {
        if self.displays.is_empty() {
            return;
        }
        let now = Instant::now();
        if let Some(prev_at) = self.last_sent_at {
            if now.duration_since(prev_at) < Duration::from_secs(2) {
                return;
            }
        }
        if let Some(prev_pct) = self.last_sent_pct {
            if prev_pct.abs_diff(target_pct) < 3 {
                return;
            }
        }

        self.last_sent_pct = Some(target_pct);
        self.last_sent_at = Some(now);
        for &display in &self.displays {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                Command::new("ddcutil")
                    .args([
                        "--display",
                        &display.to_string(),
                        "setvcp",
                        "10",
                        &target_pct.to_string(),
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status(),
            )
            .await;
        }
    }
}

fn parse_display_numbers(stdout: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Display ") {
            if let Ok(num) = rest.trim().parse::<u32>() {
                out.push(num);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_ddc_displays_only() {
        let sample = "\
Invalid display
   I2C bus: /dev/i2c-3
Display 1
   I2C bus: /dev/i2c-5
Display 2
   I2C bus: /dev/i2c-6
";
        assert_eq!(parse_display_numbers(sample), vec![1, 2]);
    }
}
