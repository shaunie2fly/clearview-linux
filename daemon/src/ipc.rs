use clearview_common::Telemetry;
use futures_util::{SinkExt, StreamExt};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{broadcast, mpsc, RwLock};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Clone)]
pub enum DaemonCommand {
    Telemetry(Telemetry),
    SetEnabled(bool),
    ReloadProfile,
}

const EMPTY_TELEMETRY_JSON: &str = r#"{"type":"telemetry","timestamp_ms":0,"face_detected":false,"distance_cm":55.0,"ambient_score":0.5,"blink_rpm":0.0,"dry_eye_risk":false,"squint_detected":false,"confidence":0.0}"#;

pub fn is_allowed_origin(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => o.starts_with("chrome-extension://") || o.starts_with("moz-extension://"),
    }
}

enum ClientAction {
    Command(DaemonCommand),
    GetTelemetry,
}

fn parse_client_action(raw: &str) -> Option<ClientAction> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    match val.get("type").and_then(|v| v.as_str()) {
        Some("telemetry") => serde_json::from_value::<Telemetry>(val)
            .ok()
            .map(|t| ClientAction::Command(DaemonCommand::Telemetry(t))),
        Some("set_enabled") => val
            .get("enabled")
            .and_then(|v| v.as_bool())
            .map(|e| ClientAction::Command(DaemonCommand::SetEnabled(e))),
        Some("reload_profile") => Some(ClientAction::Command(DaemonCommand::ReloadProfile)),
        Some("get_telemetry") => Some(ClientAction::GetTelemetry),
        _ => None,
    }
}

pub async fn spawn_ws_server(
    addr: SocketAddr,
    cmd_tx: mpsc::Sender<DaemonCommand>,
    state_tx: broadcast::Sender<String>,
    current_state: Arc<RwLock<String>>,
    latest_telemetry: Arc<RwLock<Option<String>>>,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;

    tokio::spawn(async move {
        loop {
            let Ok((stream, _peer)) = listener.accept().await else {
                continue;
            };
            let cmd_tx = cmd_tx.clone();
            let state_rx = state_tx.subscribe();
            let current_state = Arc::clone(&current_state);
            let latest_telemetry = Arc::clone(&latest_telemetry);
            tokio::spawn(async move {
                handle_ws_client(stream, cmd_tx, state_rx, current_state, latest_telemetry).await;
            });
        }
    });

    Ok(local_addr)
}

async fn handle_ws_client(
    stream: TcpStream,
    cmd_tx: mpsc::Sender<DaemonCommand>,
    mut state_rx: broadcast::Receiver<String>,
    current_state: Arc<RwLock<String>>,
    latest_telemetry: Arc<RwLock<Option<String>>>,
) {
    let ws = accept_hdr_async(stream, |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let origin = req
            .headers()
            .get("origin")
            .and_then(|v| v.to_str().ok());
        if is_allowed_origin(origin) {
            Ok(resp)
        } else {
            let err = tokio_tungstenite::tungstenite::http::Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("forbidden origin".to_string()))
                .unwrap();
            Err(err)
        }
    })
    .await;

    let Ok(mut ws) = ws else {
        return;
    };

    let snapshot = current_state.read().await.clone();
    if ws.send(Message::Text(snapshot.into())).await.is_err() {
        return;
    }

    let mut ping_interval = tokio::time::interval(Duration::from_secs(15));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            msg = state_rx.recv() => {
                match msg {
                    Ok(json) => {
                        if ws.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match parse_client_action(&text) {
                            Some(ClientAction::Command(cmd)) => {
                                if cmd_tx.send(cmd).await.is_err() {
                                    break;
                                }
                            }
                            Some(ClientAction::GetTelemetry) => {
                                let reply = latest_telemetry
                                    .read()
                                    .await
                                    .clone()
                                    .unwrap_or_else(|| EMPTY_TELEMETRY_JSON.to_string());
                                if ws.send(Message::Text(reply.into())).await.is_err() {
                                    break;
                                }
                            }
                            None => {}
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

pub fn spawn_unix_server(
    sock_path: PathBuf,
    cmd_tx: mpsc::Sender<DaemonCommand>,
    state_tx: broadcast::Sender<String>,
    current_state: Arc<RwLock<String>>,
) -> io::Result<()> {
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }
    if let Some(parent) = sock_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let listener = UnixListener::bind(&sock_path)?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let cmd_tx = cmd_tx.clone();
            let mut state_rx = state_tx.subscribe();
            let current_state = Arc::clone(&current_state);
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();

                let snapshot = current_state.read().await.clone();
                if writer
                    .write_all(format!("{snapshot}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }

                loop {
                    tokio::select! {
                        msg = state_rx.recv() => {
                            match msg {
                                Ok(json) => {
                                    if writer.write_all(format!("{json}\n").as_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                        line = lines.next_line() => {
                            match line {
                                Ok(Some(raw)) => {
                                    if let Some(ClientAction::Command(cmd)) = parse_client_action(&raw) {
                                        if cmd_tx.send(cmd).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                _ => break,
                            }
                        }
                    }
                }
            });
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clearview_common::OpticalState;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    #[test]
    fn origin_guard_blocks_web_origins() {
        assert!(is_allowed_origin(None));
        assert!(is_allowed_origin(Some("chrome-extension://abcdef")));
        assert!(is_allowed_origin(Some("moz-extension://123456")));
        assert!(!is_allowed_origin(Some("https://evil.example")));
        assert!(!is_allowed_origin(Some("http://127.0.0.1:8080")));
        assert!(!is_allowed_origin(Some("null")));
    }

    #[tokio::test]
    async fn ws_server_enforces_origin_and_routes_telemetry() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
        let (state_tx, _) = broadcast::channel(16);
        let init_json = serde_json::to_string(&OpticalState::default()).unwrap();
        let current = Arc::new(RwLock::new(init_json.clone()));
        let latest_tel = Arc::new(RwLock::new(Some(
            r#"{"type":"telemetry","timestamp_ms":123,"face_detected":true,"distance_cm":50.0,"ambient_score":0.4,"blink_rpm":12.0,"dry_eye_risk":false,"squint_detected":false,"confidence":0.95,"iris_px":12.6}"#.to_string(),
        )));

        let addr = spawn_ws_server(
            "127.0.0.1:0".parse().unwrap(),
            cmd_tx,
            state_tx.clone(),
            current,
            latest_tel,
        )
        .await
        .unwrap();
        let url = format!("ws://{addr}");

        // Reject evil web origin with 403
        let mut bad_req = url.as_str().into_client_request().unwrap();
        bad_req
            .headers_mut()
            .insert("Origin", "https://evil.example".parse().unwrap());
        assert!(connect_async(bad_req).await.is_err());

        // Accept chrome-extension origin and receive initial snapshot
        let mut ext_req = url.as_str().into_client_request().unwrap();
        ext_req
            .headers_mut()
            .insert("Origin", "chrome-extension://test".parse().unwrap());
        let (mut ext_ws, _) = connect_async(ext_req).await.unwrap();
        let first = ext_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(first.as_str(), init_json);

        // Accept native client (no Origin) and send telemetry
        let (mut native_ws, _) = connect_async(url.as_str()).await.unwrap();
        let _ = native_ws.next().await.unwrap().unwrap();
        let telemetry = serde_json::to_string(&Telemetry {
            face_detected: true,
            distance_cm: 42.0,
            ambient_score: 0.2,
            ..Telemetry::default()
        })
        .unwrap();
        native_ws.send(Message::Text(telemetry.into())).await.unwrap();

        match cmd_rx.recv().await.unwrap() {
            DaemonCommand::Telemetry(t) => assert!((t.distance_cm - 42.0).abs() < 1e-4),
            other => panic!("unexpected command: {other:?}"),
        }

        // Broadcast reaches connected extension client
        let updated = r##"{"type":"optical_state","enabled":true,"axis_deg":45.0,"sharpen_strength":0.4,"halo_clamp":0.18,"smart_dark_amount":1.0,"bg_hex":"#16181D","fg_hex":"#D6DAE2","letter_spacing_em":0.03,"target_backlight_pct":38}"##;
        state_tx.send(updated.to_string()).unwrap();
        let got = ext_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(got.as_str(), updated);

        // Drain the broadcast optical_state queued on native_ws first, then request unicast telemetry
        let got_native = native_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(got_native.as_str(), updated);

        native_ws
            .send(Message::Text(r#"{"type":"get_telemetry"}"#.into()))
            .await
            .unwrap();
        let tel_reply = native_ws.next().await.unwrap().unwrap().into_text().unwrap();
        let parsed: Telemetry = serde_json::from_str(&tel_reply).unwrap();
        assert_eq!(parsed.iris_px, Some(12.6));
    }
}
