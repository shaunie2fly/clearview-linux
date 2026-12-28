use clearview_common::{OpticalState, Telemetry};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{connect, Message};

pub struct DaemonClient {
    connected: Arc<AtomicBool>,
    latest_state: Arc<Mutex<Option<OpticalState>>>,
    latest_telemetry: Arc<Mutex<Option<Telemetry>>>,
    out_tx: Sender<String>,
}

impl DaemonClient {
    pub fn spawn(ws_url: String) -> Self {
        let connected = Arc::new(AtomicBool::new(false));
        let latest_state = Arc::new(Mutex::new(None));
        let latest_telemetry = Arc::new(Mutex::new(None));
        let (out_tx, out_rx) = mpsc::channel::<String>();

        let conn_flag = Arc::clone(&connected);
        let state_slot = Arc::clone(&latest_state);
        let tel_slot = Arc::clone(&latest_telemetry);

        thread::spawn(move || loop {
            let Ok((mut socket, _)) = connect(&ws_url) else {
                conn_flag.store(false, Ordering::Relaxed);
                thread::sleep(Duration::from_secs(2));
                continue;
            };
            conn_flag.store(true, Ordering::Relaxed);

            if let MaybeTlsStream::Plain(ref tcp) = socket.get_ref() {
                let _ = tcp.set_read_timeout(Some(Duration::from_millis(200)));
            }

            loop {
                while let Ok(cmd) = out_rx.try_recv() {
                    if socket.send(Message::Text(cmd.into())).is_err() {
                        conn_flag.store(false, Ordering::Relaxed);
                        break;
                    }
                }
                if !conn_flag.load(Ordering::Relaxed) {
                    break;
                }

                match socket.read() {
                    Ok(Message::Text(txt)) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                            match val.get("type").and_then(|v| v.as_str()) {
                                Some("optical_state") => {
                                    if let Ok(state) = serde_json::from_value::<OpticalState>(val) {
                                        if let Ok(mut guard) = state_slot.lock() {
                                            *guard = Some(state);
                                        }
                                    }
                                }
                                Some("telemetry") => {
                                    if let Ok(tel) = serde_json::from_value::<Telemetry>(val) {
                                        if let Ok(mut guard) = tel_slot.lock() {
                                            *guard = Some(tel);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(Message::Close(_)) => {
                        conn_flag.store(false, Ordering::Relaxed);
                        break;
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => {
                        conn_flag.store(false, Ordering::Relaxed);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_secs(2));
        });

        Self {
            connected,
            latest_state,
            latest_telemetry,
            out_tx,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn latest_state(&self) -> Option<OpticalState> {
        self.latest_state.lock().ok().and_then(|g| g.clone())
    }

    pub fn latest_telemetry(&self) -> Option<Telemetry> {
        self.latest_telemetry.lock().ok().and_then(|g| g.clone())
    }

    pub fn request_telemetry(&self) {
        let _ = self.out_tx.send(r#"{"type":"get_telemetry"}"#.to_string());
    }

    pub fn send_reload_profile(&self) {
        let _ = self.out_tx.send(r#"{"type":"reload_profile"}"#.to_string());
    }
}
