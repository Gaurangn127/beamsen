//! Embedded HTTP/HTTPS + WebSocket streaming server with TCP_NODELAY and terminal QR code printer.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::encode::{PACKET_H264_KEY, PACKET_JPEG};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use axum_server::{
    Handle,
    accept::NoDelayAcceptor,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use qrcode::{Color, QrCode, render::unicode};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use tokio::sync::{Notify, broadcast};

use crate::capture::FrameHub;

const VIEWER_HTML: &str = include_str!("viewer.html");
const TRUST_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>beamsen — Trust Local HTTPS</title>
  <link rel="icon" href="/beamsen-small.svg" type="image/svg+xml" />
  <style>
    :root { color-scheme: dark; }
    body { margin: 0; padding: 24px 18px; background: #111214; color: #F4F2EC; font-family: system-ui, -apple-system, sans-serif; line-height: 1.5; }
    .card { max-width: 520px; margin: 0 auto; background: #1C1D20; border: 1px solid #414247; border-radius: 12px; padding: 20px; }
    h1 { font-size: 20px; margin: 0 0 8px; }
    h2 { font-size: 15px; margin: 18px 0 6px; color: #FF7833; }
    p, li { font-size: 14px; color: #CECBC2; }
    ol { padding-left: 20px; margin: 6px 0; }
    .btn { display: block; text-align: center; background: #FF4F00; color: #1C1D20; font-weight: 600; text-decoration: none; font-weight: 600; padding: 12px 16px; border-radius: 8px; margin: 14px 0; }
    .btn.sec { background: #2B2D32; color: #F4F2EC; border: 1px solid #414247; margin-top: 10px; }
    code { background: #111214; padding: 2px 6px; border-radius: 4px; font-size: 12.5px; }
  </style>
</head>
<body>
  <div class="card">
    <h1>Trust beamsen Local HTTPS</h1>
    <p>Install your PC's persistent <code>beamsen Local CA</code> once on this phone so H.264 streams open without security warnings.</p>
    <a class="btn" href="/ca.crt">1. Download beamsen-ca.crt</a>
    <h2>Android (Chrome / Edge)</h2>
    <ol>
      <li>Tap <b>Download beamsen-ca.crt</b> above.</li>
      <li>Open <b>Settings → Security → Encryption &amp; credentials → Install a certificate → CA certificate</b>.</li>
      <li>Select <code>beamsen-ca.crt</code> (or from Downloads), then reopen the stream URL.</li>
    </ol>
    <h2>iPhone / iPad (Safari)</h2>
    <ol>
      <li>Tap <b>Download beamsen-ca.crt</b> and tap <b>Allow</b> to download the profile.</li>
      <li>Open <b>Settings → Profile Downloaded → Install</b>.</li>
      <li>Open <b>Settings → General → About → Certificate Trust Settings</b> and enable full trust for <b>beamsen Local CA</b>.</li>
    </ol>
    <p>Scan the stream QR code again to watch.</p>
  </div>
</body>
</html>"#;

#[derive(Clone)]
struct AppState {
    tx: broadcast::Sender<Bytes>,
    hub: Arc<FrameHub>,
    keyframe: Arc<Notify>,
    access: Arc<str>,
    ca_cert_pem: Option<Arc<Vec<u8>>>,
}

pub struct StreamServer {
    listener: std::net::TcpListener,
    pub local_url: String,
    pub lan_url: String,
    access: Arc<str>,
    tls: Option<(RustlsConfig, Vec<u8>)>,
}

impl StreamServer {
    pub async fn bind(port: u16, tls: bool) -> Result<Self> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .with_context(|| format!("Cannot listen on port {port}"))?;
        let port = listener.local_addr()?.port();
        let lan_ip = local_ip_address::local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let scheme = if tls { "https" } else { "http" };
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|e| anyhow::anyhow!("Stream key generation failed: {e}"))?;
        let key = format!("{:032x}", u128::from_be_bytes(random));
        let tls = if tls {
            let bundle = generate_lan_tls_bundle(&crate::preset::tls_ca_dir()?, lan_ip)?;
            let config = RustlsConfig::from_pem(bundle.fullchain_pem, bundle.key_pem).await?;
            Some((config, bundle.ca_cert_pem))
        } else {
            None
        };
        let lan = SocketAddr::new(lan_ip, port);
        Ok(Self {
            listener,
            local_url: format!("{scheme}://127.0.0.1:{port}/#{key}"),
            lan_url: format!("{scheme}://{lan}/#{key}"),
            access: format!("key.{key}").into(),
            tls,
        })
    }

    pub async fn run(
        self,
        tx: broadcast::Sender<Bytes>,
        hub: Arc<FrameHub>,
        keyframe: Arc<Notify>,
        print_banner: bool,
    ) -> Result<()> {
        let server = axum_server::from_tcp(self.listener)?;
        let (tls, ca_cert_pem) = self.tls.unzip();
        let app = build_router(AppState {
            tx,
            hub: hub.clone(),
            keyframe,
            access: self.access,
            ca_cert_pem: ca_cert_pem.map(Arc::new),
        });
        if print_banner {
            println!("\nStream ready! Share this link only with your viewers.");
            println!("  Local: {}\n  LAN:   {}", self.local_url, self.lan_url);
            if tls.is_some() {
                println!(
                    "  CA:    {}/trust",
                    self.lan_url.split("/#").next().unwrap()
                );
            }
            print_qr(&self.lan_url);
            println!("\nPress Ctrl+C to stop.");
        }
        let handle: Handle<SocketAddr> = Handle::new();
        let server = server.handle(handle.clone());
        let serve = async move {
            if let Some(config) = tls {
                let acceptor = RustlsAcceptor::new(config).acceptor(NoDelayAcceptor::new());
                server
                    .acceptor(acceptor)
                    .serve(app.into_make_service())
                    .await
            } else {
                server
                    .acceptor(NoDelayAcceptor::new())
                    .serve(app.into_make_service())
                    .await
            }
        };
        tokio::pin!(serve);
        tokio::select! {
            result = &mut serve => result?,
            _ = hub.closed() => {
                handle.graceful_shutdown(Some(Duration::from_secs(2)));
                serve.await?;
            }
        }
        Ok(())
    }
}

/// Render a QR code into tightly packed RGBA pixels (with a 4-module white quiet zone) for GUI display.
pub fn build_qr_rgba(url: &str) -> Result<(usize, Vec<u8>)> {
    let code = QrCode::new(url.as_bytes())
        .map_err(|err| anyhow::anyhow!("Failed to encode QR code: {err:?}"))?;
    let modules = code.width();
    let colors = code.to_colors();
    let border = 4usize;
    let size = modules + border * 2;
    let mut rgba = vec![255u8; size * size * 4];

    for y in 0..modules {
        for x in 0..modules {
            if colors[y * modules + x] == Color::Dark {
                let px_idx = ((y + border) * size + (x + border)) * 4;
                rgba[px_idx] = 11;
                rgba[px_idx + 1] = 13;
                rgba[px_idx + 2] = 16;
                rgba[px_idx + 3] = 255;
            }
        }
    }

    Ok((size, rgba))
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route(
            "/beamsen.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../assets/beamsen.svg"),
                )
            }),
        )
        .route(
            "/beamsen-small.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../assets/beamsen-small.svg"),
                )
            }),
        )
        .route("/ws", get(ws_handler))
        .route("/ca.crt", get(ca_cert_handler))
        .route("/trust", get(trust_page_handler))
        .with_state(state)
}

struct TlsBundle {
    fullchain_pem: Vec<u8>,
    key_pem: Vec<u8>,
    ca_cert_pem: Vec<u8>,
}

fn ca_params(not_before_days: i64, not_after_days: i64) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "beamsen Local CA");
    params
        .distinguished_name
        .push(DnType::OrganizationName, "beamsen");
    let (y0, m0, d0) = unix_days_to_ymd(not_before_days);
    let (y1, m1, d1) = unix_days_to_ymd(not_after_days);
    params.not_before = date_time_ymd(y0, m0, d0);
    params.not_after = date_time_ymd(y1, m1, d1);
    params
}

fn ensure_local_ca(ca_dir: &Path) -> Result<(Vec<u8>, KeyPair)> {
    let cert_path = ca_dir.join("ca-cert.pem");
    let key_path = ca_dir.join("ca-key.pem");

    if cert_path.exists()
        && key_path.exists()
        && let (Ok(cert_pem), Ok(key_pem)) = (
            fs::read_to_string(&cert_path),
            fs::read_to_string(&key_path),
        )
        && cert_pem.contains("BEGIN CERTIFICATE")
        && let Ok(key_pair) = KeyPair::from_pem(&key_pem)
    {
        return Ok((cert_pem.into_bytes(), key_pair));
    }

    fs::create_dir_all(ca_dir)
        .with_context(|| format!("Failed to create CA directory {}", ca_dir.display()))?;

    let now_days = current_unix_days();
    let ca_key = KeyPair::generate().context("Failed to generate local CA key pair")?;
    let ca_cert = ca_params(now_days - 1, now_days + 3650)
        .self_signed(&ca_key)
        .context("Failed to self-sign beamsen Local CA")?;
    let cert_pem = ca_cert.pem();
    let key_pem = ca_key.serialize_pem();

    fs::write(&cert_path, &cert_pem)
        .with_context(|| format!("Failed to write {}", cert_path.display()))?;
    fs::write(&key_path, &key_pem)
        .with_context(|| format!("Failed to write {}", key_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
    }

    Ok((cert_pem.into_bytes(), ca_key))
}

fn generate_lan_tls_bundle(ca_dir: &Path, lan_ip: IpAddr) -> Result<TlsBundle> {
    let (ca_cert_pem, ca_key) = ensure_local_ca(ca_dir)?;
    let now_days = current_unix_days();
    let issuer = Issuer::new(ca_params(now_days - 1, now_days + 3650), ca_key);

    let mut sans = vec![
        lan_ip.to_string(),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
    ];
    sans.sort();
    sans.dedup();

    let leaf_key = KeyPair::generate().context("Failed to generate server key pair")?;
    let mut leaf_params =
        CertificateParams::new(sans).context("Failed to configure server SANs")?;
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.use_authority_key_identifier_extension = true;
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, lan_ip.to_string());
    // Keep server leaf cert lifetime <= 398 days to satisfy mobile browser limits.
    let (y0, m0, d0) = unix_days_to_ymd(now_days - 1);
    let (y1, m1, d1) = unix_days_to_ymd(now_days + 365);
    leaf_params.not_before = date_time_ymd(y0, m0, d0);
    leaf_params.not_after = date_time_ymd(y1, m1, d1);

    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &issuer)
        .context("Failed to sign LAN certificate with beamsen Local CA")?;

    let mut fullchain_pem = leaf_cert.pem().into_bytes();
    if !fullchain_pem.ends_with(b"\n") {
        fullchain_pem.push(b'\n');
    }
    fullchain_pem.extend_from_slice(&ca_cert_pem);

    Ok(TlsBundle {
        fullchain_pem,
        key_pem: leaf_key.serialize_pem().into_bytes(),
        ca_cert_pem,
    })
}

fn current_unix_days() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(20_000)
}

/// Convert Unix epoch days (1970-01-01 = 0) into Gregorian `(year, month, day)`.
fn unix_days_to_ymd(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m, d)
}

async fn index_handler() -> impl IntoResponse {
    Html(VIEWER_HTML)
}

async fn trust_page_handler() -> impl IntoResponse {
    Html(TRUST_HTML)
}

async fn ca_cert_handler(State(state): State<AppState>) -> Response {
    match state.ca_cert_pem {
        Some(pem) => (
            [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"beamsen-ca.crt\"",
                ),
            ],
            (*pem).clone(),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "Local CA unavailable").into_response(),
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    let authorized = ws
        .requested_protocols()
        .any(|p| p.as_bytes() == state.access.as_bytes());
    let ws = ws.protocols(["beamsen"]);
    if !authorized || ws.selected_protocol().is_none() || state.hub.is_closed() {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(1024)
        .on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let mut rx = state.tx.subscribe();
    let _viewer_guard = state.hub.viewer_guard();
    let mut waiting = true;
    state.keyframe.notify_one();

    let pump = async {
        // A phone can vanish from Wi-Fi without sending a WebSocket close.
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let mut awaiting_pong = false;
        loop {
            let next = tokio::select! {
                message = socket.recv() => match message {
                    Some(Ok(Message::Pong(_))) => {
                        awaiting_pong = false;
                        continue;
                    }
                    Some(Ok(Message::Ping(_))) => continue,
                    _ => break,
                },
                _ = heartbeat.tick() => {
                    if awaiting_pong || socket.send(Message::Ping(Bytes::new())).await.is_err() {
                        break;
                    }
                    awaiting_pong = true;
                    continue;
                }
                next = rx.recv() => next,
            };
            match next {
                Ok(mut packet) => {
                    if packet[0] == PACKET_JPEG {
                        while let Ok(newer) = rx.try_recv() {
                            packet = newer;
                        }
                    } else if waiting && packet[0] != PACKET_H264_KEY {
                        continue;
                    }
                    waiting = false;
                    let send = socket.send(Message::Binary(packet));
                    if !matches!(
                        tokio::time::timeout(Duration::from_secs(10), send).await,
                        Ok(Ok(()))
                    ) {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    rx = rx.resubscribe();
                    waiting = true;
                    state.keyframe.notify_one();
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    tokio::select! {
        _ = state.hub.closed() => {}
        _ = pump => {}
    }
}

fn print_qr(url: &str) {
    match QrCode::new(url.as_bytes()) {
        Ok(code) => {
            let rendered = code
                .render::<unicode::Dense1x2>()
                .dark_color(unicode::Dense1x2::Light)
                .light_color(unicode::Dense1x2::Dark)
                .quiet_zone(true)
                .build();
            println!("{rendered}");
        }
        Err(err) => {
            eprintln!("Could not generate QR code ({err}); open {url} manually.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_stream_joins_and_closes_while_idle() {
        use futures_util::{SinkExt, StreamExt};
        use tokio::time::timeout;
        use tokio_tungstenite::{
            connect_async,
            tungstenite::{Error, Message as ClientMessage, client::IntoClientRequest},
        };

        timeout(Duration::from_secs(8), async {
            let mut server = StreamServer::bind(0, false).await.unwrap();
            server.listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let url = format!("ws://{}/ws", server.listener.local_addr().unwrap());
            let key = server.lan_url.split_once('#').unwrap().1.to_owned();
            assert_ne!(key, StreamServer::bind(0, false).await.unwrap().lan_url.split_once('#').unwrap().1);
            let hub = FrameHub::new(1);
            let (tx, _) = broadcast::channel(2);
            let request = Arc::new(Notify::new());
            let task = tokio::spawn(server.run(tx.clone(), hub.clone(), request.clone(), false));

            let connect = |key: &str| {
                let mut req = url.as_str().into_client_request().unwrap();
                req.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, format!("beamsen, key.{key}").parse().unwrap());
                connect_async(req)
            };
            for result in [connect_async(&url).await, connect("wrong").await] {
                assert!(matches!(result, Err(Error::Http(response)) if response.status() == StatusCode::FORBIDDEN));
            }
            assert_eq!(hub.viewer_count(), 0);
            let (mut viewer, _) = connect(&key).await.unwrap();
            request.notified().await;
            tx.send(Bytes::from_static(&[1, 10])).unwrap();
            assert_eq!(viewer.next().await.unwrap().unwrap().into_data()[1], 10);

            let (mut late, _) = connect(&key).await.unwrap();
            request.notified().await;
            tx.send(Bytes::from_static(&[2, 11])).unwrap();
            tx.send(Bytes::from_static(&[1, 12])).unwrap();
            assert_eq!(late.next().await.unwrap().unwrap().into_data()[1], 12);
            assert_eq!(hub.viewer_count(), 2);
            viewer.send(ClientMessage::Close(None)).await.unwrap();
            while hub.viewer_count() != 1 { tokio::task::yield_now().await; }
            hub.close_all();
            task.await.unwrap().unwrap();
            while hub.viewer_count() != 0 { tokio::task::yield_now().await; }
        }).await.expect("viewer or server failed to shut down");
    }

    #[tokio::test]
    async fn persistent_local_ca_and_leaf_cert_initialize() {
        let dir = std::env::temp_dir().join(format!("beamsen_ca_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
        let first = generate_lan_tls_bundle(&dir, ip).expect("first bundle");
        let second = generate_lan_tls_bundle(&dir, ip).expect("reused CA bundle");

        assert!(
            first
                .ca_cert_pem
                .starts_with(b"-----BEGIN CERTIFICATE-----")
        );
        assert_eq!(
            first.ca_cert_pem, second.ca_cert_pem,
            "CA should persist across calls"
        );
        assert!(
            first
                .fullchain_pem
                .starts_with(b"-----BEGIN CERTIFICATE-----")
        );
        assert!(first.key_pem.starts_with(b"-----BEGIN PRIVATE KEY-----"));

        let _cfg = RustlsConfig::from_pem(second.fullchain_pem, second.key_pem)
            .await
            .expect("RustlsConfig::from_pem should accept CA-signed fullchain");
        let _ = fs::remove_dir_all(&dir);
    }
}
