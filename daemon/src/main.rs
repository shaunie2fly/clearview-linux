mod actuators;
mod control;
mod ipc;

use actuators::backlight::{
    BacklightBackend, BacklightController, LinuxBacklight, StepOutcome, STEP_INTERVAL,
};
use actuators::ddc::DdcController;
use clearview_common::{load_or_create_profile, reload_profile, Profile};
use control::ControlEngine;
use ipc::DaemonCommand;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{broadcast, mpsc, RwLock};

struct Args {
    config: PathBuf,
    bind: SocketAddr,
    backlight_device: Option<String>,
    no_backlight: bool,
    no_ddc: bool,
}

fn parse_args() -> Args {
    let mut config = Profile::default_path().unwrap_or_else(|| PathBuf::from("profile.json"));
    let mut bind: SocketAddr = "127.0.0.1:47821".parse().unwrap();
    let mut backlight_device = None;
    let mut no_backlight = false;
    let mut no_ddc = false;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => {
                if let Some(v) = it.next() {
                    config = PathBuf::from(v);
                }
            }
            "--bind" => {
                if let Some(v) = it.next() {
                    bind = v.parse().expect("invalid --bind SocketAddr");
                }
            }
            "--backlight-device" => {
                backlight_device = it.next();
            }
            "--no-backlight" => no_backlight = true,
            "--no-ddc" => no_ddc = true,
            other => {
                eprintln!("clearview-daemon: unknown arg '{other}'");
                std::process::exit(2);
            }
        }
    }

    Args {
        config,
        bind,
        backlight_device,
        no_backlight,
        no_ddc,
    }
}

#[tokio::main]
async fn main() {
    let args = parse_args();
    let profile = load_or_create_profile(&args.config);
    let mut engine = ControlEngine::new(profile);
    let initial_pct = engine.state().target_backlight_pct;

    let initial_json = serde_json::to_string(engine.state()).unwrap();
    let current_state = Arc::new(RwLock::new(initial_json));
    let latest_telemetry = Arc::new(RwLock::new(None::<String>));
    let (state_tx, _) = broadcast::channel::<String>(32);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<DaemonCommand>(64);

    let bound_addr = ipc::spawn_ws_server(
        args.bind,
        cmd_tx.clone(),
        state_tx.clone(),
        Arc::clone(&current_state),
        Arc::clone(&latest_telemetry),
    )
    .await
    .expect("failed to bind WebSocket hub");
    eprintln!("clearview-daemon: WS listening on ws://{bound_addr}");

    let sock_path = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("clearview.sock"));
    if let Some(ref sp) = sock_path {
        if let Err(err) = ipc::spawn_unix_server(
            sp.clone(),
            cmd_tx,
            state_tx.clone(),
            Arc::clone(&current_state),
        ) {
            eprintln!("clearview-daemon: unix socket {} skipped ({err})", sp.display());
        } else {
            eprintln!("clearview-daemon: unix socket listening on {}", sp.display());
        }
    }

    let backlight = if args.no_backlight {
        None
    } else {
        match LinuxBacklight::discover(args.backlight_device.as_deref()) {
            Some(bl) => {
                eprintln!("clearview-daemon: backlight actuator attached to {}", bl.device_name());
                Some(Arc::new(Mutex::new(BacklightController::new(bl, initial_pct))))
            }
            None => {
                eprintln!("clearview-daemon: no backlight device found; sysfs actuator disabled");
                None
            }
        }
    };

    let mut ddc = if args.no_ddc {
        DdcController::idle()
    } else {
        DdcController::probe().await
    };

    let mut sighup = signal(SignalKind::hangup()).expect("register SIGHUP");
    let mut sigterm = signal(SignalKind::terminate()).expect("register SIGTERM");
    let mut backlight_tick = tokio::time::interval(STEP_INTERVAL);
    backlight_tick.tick().await;
    let mut last_bl_err: Option<String> = None;

    async fn publish(
        state: &clearview_common::OpticalState,
        current_state: &Arc<RwLock<String>>,
        state_tx: &broadcast::Sender<String>,
        backlight: &Option<Arc<Mutex<BacklightController<LinuxBacklight>>>>,
    ) {
        if let Ok(json) = serde_json::to_string(state) {
            *current_state.write().await = json.clone();
            let _ = state_tx.send(json);
        }
        if let Some(bl) = backlight {
            if let Ok(mut guard) = bl.lock() {
                guard.set_target_pct(state.target_backlight_pct);
            }
        }
    }

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    DaemonCommand::Telemetry(t) => {
                        if let Ok(tel_json) = serde_json::to_string(&t) {
                            *latest_telemetry.write().await = Some(tel_json);
                        }
                        if let Some(next) = engine.on_telemetry(t) {
                            let pct = next.target_backlight_pct;
                            publish(&next, &current_state, &state_tx, &backlight).await;
                            if next.enabled {
                                ddc.apply_pct(pct).await;
                            }
                        }
                    }
                    DaemonCommand::SetEnabled(enabled) => {
                        let next = engine.set_enabled(enabled);
                        publish(&next, &current_state, &state_tx, &backlight).await;
                        if next.enabled {
                            ddc.apply_pct(next.target_backlight_pct).await;
                        }
                    }
                    DaemonCommand::ReloadProfile => {
                        match reload_profile(&args.config) {
                            Ok(p) => {
                                let next = engine.on_profile_reload(p);
                                eprintln!("clearview-daemon: reloaded {}", args.config.display());
                                publish(&next, &current_state, &state_tx, &backlight).await;
                                if next.enabled {
                                    ddc.apply_pct(next.target_backlight_pct).await;
                                }
                            }
                            Err(err) => eprintln!("clearview-daemon: reload failed ({err})"),
                        }
                    }
                }
            }
            _ = backlight_tick.tick() => {
                if engine.state().enabled {
                    if let Some(ref bl) = backlight {
                        let bl = Arc::clone(bl);
                        let outcome = tokio::task::spawn_blocking(move || {
                            bl.lock().map(|mut g| g.step(Instant::now())).ok()
                        }).await;
                        if let Ok(Some(StepOutcome::Error(err))) = outcome {
                            if last_bl_err.as_deref() != Some(err.as_str()) {
                                eprintln!("clearview-daemon: backlight error ({err})");
                                last_bl_err = Some(err);
                            }
                        } else {
                            last_bl_err = None;
                        }
                    }
                }
            }
            _ = sighup.recv() => {
                match reload_profile(&args.config) {
                    Ok(p) => {
                        let next = engine.on_profile_reload(p);
                        eprintln!("clearview-daemon: SIGHUP reloaded {}", args.config.display());
                        publish(&next, &current_state, &state_tx, &backlight).await;
                        if next.enabled {
                            ddc.apply_pct(next.target_backlight_pct).await;
                        }
                    }
                    Err(err) => eprintln!("clearview-daemon: SIGHUP reload failed ({err})"),
                }
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = sigterm.recv() => break,
        }
    }

    if let Some(sp) = sock_path {
        let _ = std::fs::remove_file(sp);
    }
}
