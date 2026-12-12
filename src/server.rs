//! Embedded HTTP/HTTPS + WebSocket streaming server with TCP_NODELAY and terminal QR code printer.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{Html, IntoResponse},
    routing::get,
    serve::ListenerExt,
};
use axum_server::{
    Handle,
    accept::NoDelayAcceptor,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use qrcode::{Color, QrCode, render::unicode};
use tokio::sync::{Notify, RwLock, broadcast};

use crate::capture::FrameHub;

const VIEWER_HTML: &str = include_str!("viewer.html");

#[derive(Clone)]
struct AppState {
    tx: broadcast::Sender<Bytes>,
    hub: Arc<FrameHub>,
    last_key_packet: Arc<RwLock<Option<Bytes>>>,
    force_keyframe: Arc<AtomicBool>,
    wake_pipeline: Arc<Notify>,
}

/// Resolve the local LAN IP and the local / LAN stream URLs.
pub fn stream_urls(port: u16, tls: bool) -> (IpAddr, String, String) {
    let lan_ip = local_ip_address::local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let scheme = if tls { "https" } else { "http" };
    (
        lan_ip,
        format!("{scheme}://127.0.0.1:{port}"),
        format!("{scheme}://{lan_ip}:{port}"),
    )
}

/// Render a QR code into tightly packed RGBA pixels (with a 2-module white quiet zone) for GUI display.
pub fn build_qr_rgba(url: &str) -> Result<(usize, Vec<u8>)> {
    let code = QrCode::new(url.as_bytes())
        .map_err(|err| anyhow::anyhow!("Failed to encode QR code: {err:?}"))?;
    let modules = code.width();
    let colors = code.to_colors();
    let border = 2usize;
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

/// Start the HTTP or auto-HTTPS + WebSocket server.
#[allow(clippy::too_many_arguments)]
pub async fn run_server(
    port: u16,
    tls: bool,
    print_banner_stdout: bool,
    tx: broadcast::Sender<Bytes>,
    hub: Arc<FrameHub>,
    last_key_packet: Arc<RwLock<Option<Bytes>>>,
    force_keyframe: Arc<AtomicBool>,
    wake_pipeline: Arc<Notify>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let state = AppState {
        tx,
        hub,
        last_key_packet,
        force_keyframe,
        wake_pipeline,
    };
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .with_state(state);

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], port));
    let (lan_ip, _local_url, url) = stream_urls(port, tls);
    let scheme = if tls { "https" } else { "http" };

    if tls {
        let std_listener = std::net::TcpListener::bind(bind_addr)
            .with_context(|| format!("Failed to bind HTTPS server on {bind_addr}"))?;
        let (cert_pem, key_pem) = generate_self_signed_pem(lan_ip)?;
        let tls_config = RustlsConfig::from_pem(cert_pem, key_pem)
            .await
            .context("Failed to initialize Rustls server config")?;

        if print_banner_stdout {
            print_banner(scheme, lan_ip, port, &url, true);
        }

        let handle: Handle<SocketAddr> = Handle::new();
        let shutdown_handle = handle.clone();
        tokio::spawn(async move {
            shutdown.await;
            shutdown_handle.graceful_shutdown(Some(Duration::from_secs(2)));
        });

        let acceptor = RustlsAcceptor::new(tls_config).acceptor(NoDelayAcceptor::new());
        axum_server::from_tcp(std_listener)
            .context("Failed to wrap TCP listener for HTTPS")?
            .acceptor(acceptor)
            .handle(handle)
            .serve(app.into_make_service())
            .await
            .context("HTTPS server error")?;
    } else {
        let listener = tokio::net::TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("Failed to bind HTTP server on {bind_addr}"))?
            .tap_io(|tcp_stream| {
                let _ = tcp_stream.set_nodelay(true);
            });

        if print_banner_stdout {
            print_banner(scheme, lan_ip, port, &url, false);
        }

        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
            .context("HTTP server error")?;
    }

    Ok(())
}

fn generate_self_signed_pem(lan_ip: IpAddr) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut sans = vec![
        lan_ip.to_string(),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
    ];
    sans.sort();
    sans.dedup();
    let certified = rcgen::generate_simple_self_signed(sans)
        .context("Failed to generate self-signed TLS certificate")?;
    Ok((
        certified.cert.pem().into_bytes(),
        certified.signing_key.serialize_pem().into_bytes(),
    ))
}

fn print_banner(scheme: &str, lan_ip: IpAddr, port: u16, url: &str, tls: bool) {
    println!("\nStream ready!");
    println!("  Local: {scheme}://127.0.0.1:{port}");
    println!("  LAN:   {scheme}://{lan_ip}:{port}");
    if tls {
        println!(
            "  TLS:   Self-signed HTTPS enabled (first visit on phone: tap Advanced -> Proceed)"
        );
    }
    println!("\nScan on your phone (same Wi-Fi):\n");
    print_qr(url);
    println!("\nPress Ctrl+C to stop.\n");
}

async fn index_handler() -> impl IntoResponse {
    Html(VIEWER_HTML)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let _viewer_guard = state.hub.viewer_guard();
    let mut rx = state.tx.subscribe();

    // Send the most recent cached frame/keyframe immediately so static windows show up right away.
    let cached = { state.last_key_packet.read().await.clone() };
    if let Some(packet) = cached {
        if socket.send(Message::Binary(packet)).await.is_err() {
            return;
        }
    } else {
        state.force_keyframe.store(true, Ordering::SeqCst);
        state.wake_pipeline.notify_one();
    }

    let mut await_keyframe = false;

    loop {
        match rx.recv().await {
            Ok(mut packet) => {
                let is_jpeg = packet.first().copied() == Some(0x10);
                if is_jpeg {
                    while let Ok(newer) = rx.try_recv() {
                        packet = newer;
                    }
                    await_keyframe = false;
                } else {
                    let is_key = packet.first().copied() == Some(0x01);
                    if await_keyframe && !is_key {
                        continue;
                    }
                    await_keyframe = false;
                }

                if socket.send(Message::Binary(packet)).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                await_keyframe = true;
                state.force_keyframe.store(true, Ordering::SeqCst);
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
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
    async fn self_signed_tls_config_initializes() {
        let (cert, key) = generate_self_signed_pem(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .expect("generate self-signed cert");
        assert!(cert.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(key.starts_with(b"-----BEGIN PRIVATE KEY-----"));
        let _cfg = RustlsConfig::from_pem(cert, key)
            .await
            .expect("RustlsConfig::from_pem should accept rcgen output");
    }
}
