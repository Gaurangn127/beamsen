//! Embedded HTTP + WebSocket streaming server and terminal QR code printer.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use qrcode::{QrCode, render::unicode};
use tokio::sync::{Notify, RwLock, broadcast};

const VIEWER_HTML: &str = include_str!("viewer.html");

#[derive(Clone)]
struct AppState {
    tx: broadcast::Sender<Arc<Vec<u8>>>,
    last_key_packet: Arc<RwLock<Option<Arc<Vec<u8>>>>>,
    force_keyframe: Arc<AtomicBool>,
    wake_pipeline: Arc<Notify>,
}

/// Start the HTTP + WebSocket server and print the LAN URL + QR code.
pub async fn run_server(
    port: u16,
    tx: broadcast::Sender<Arc<Vec<u8>>>,
    last_key_packet: Arc<RwLock<Option<Arc<Vec<u8>>>>>,
    force_keyframe: Arc<AtomicBool>,
    wake_pipeline: Arc<Notify>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let state = AppState {
        tx,
        last_key_packet,
        force_keyframe,
        wake_pipeline,
    };
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .with_state(state);

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("Failed to bind HTTP server on {bind_addr}"))?;

    let lan_ip = local_ip_address::local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let url = format!("http://{lan_ip}:{port}");

    println!("\nStream ready!");
    println!("  Local: http://127.0.0.1:{port}");
    println!("  LAN:   {url}");
    println!("\nScan on your phone (same Wi-Fi):\n");
    print_qr(&url);
    println!("\nPress Ctrl+C to stop.\n");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .context("HTTP server error")?;

    Ok(())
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
    let mut rx = state.tx.subscribe();

    // Send the most recent cached frame/keyframe immediately so static windows show up right away.
    let cached = { state.last_key_packet.read().await.clone() };
    if let Some(packet) = cached {
        if socket
            .send(Message::Binary((*packet).clone().into()))
            .await
            .is_err()
        {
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

                if socket
                    .send(Message::Binary((*packet).clone().into()))
                    .await
                    .is_err()
                {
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
