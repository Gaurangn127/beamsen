//! Temporary UFW access for a live Linux GUI stream. No persistent policies.
use std::{
    io::{BufRead, BufReader},
    net::SocketAddrV4,
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
};

const HELPER: &str = include_str!("ufw.py");

#[derive(Default)]
enum Status {
    #[default]
    Idle,
    Authorizing,
    Open(String),
    Closing,
    Error(&'static str),
}

#[derive(Default)]
pub struct Firewall {
    status: Status,
    lease: Option<ChildStdin>,
    events: Option<Receiver<Status>>,
}

fn endpoint(base: &str) -> Option<SocketAddrV4> {
    let addr: SocketAddrV4 = base.split_once("://")?.1.parse().ok()?;
    (addr.ip().is_private() && addr.port() >= 1024).then_some(addr)
}

fn result(code: Option<i32>) -> Status {
    Status::Error(match code {
        Some(0 | 10) => return Status::Idle,
        Some(11) => "UFW is inactive. Check Wi-Fi isolation or another firewall.",
        Some(12) => "No matching private network. Check Wi-Fi and restart the stream.",
        Some(13) => "UFW could not add a temporary rule. Check your firewall settings.",
        Some(14) => "Network or firewall changed. Check the QR address before retrying.",
        Some(15) => "Could not confirm removal. Reload UFW to clear temporary rules.",
        Some(126) => "Permission request cancelled.",
        Some(127) => "Permission denied. Check your desktop’s polkit authentication agent.",
        _ => "Firewall helper stopped unexpectedly. Check UFW and reload it if needed.",
    })
}

impl Firewall {
    fn authorize(&mut self, addr: SocketAddrV4) -> std::io::Result<()> {
        // No shell, user-writable script paths, environment-based imports or stream key.
        let mut child = Command::new("/usr/bin/pkexec")
            .args([
                "--disable-internal-agent",
                "/usr/bin/python3",
                "-I",
                "-S",
                "-c",
                HELPER,
            ])
            .arg(addr.ip().to_string())
            .arg(addr.port().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let lease = child.stdin.take();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("beamsen-ufw".into())
            .spawn(move || {
                let mut line = String::new();
                if let Some(output) = child.stdout.take()
                    && BufReader::new(output).read_line(&mut line).is_ok()
                    && !line.trim().is_empty()
                {
                    let _ = tx.send(Status::Open(line.trim().into()));
                }
                let _ = tx.send(result(child.wait().ok().and_then(|s| s.code())));
            })?;
        self.lease = lease;
        self.events = Some(rx);
        self.status = Status::Authorizing;
        Ok(())
    }

    pub fn close(&mut self) {
        self.status = if self.lease.take().is_some() || self.events.is_some() {
            Status::Closing
        } else {
            Status::Idle
        };
    }

    pub fn poll(&mut self, ctx: &eframe::egui::Context, error: &mut Option<String>) {
        let Some(events) = &self.events else { return };
        if self.lease.is_none() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        for event in events.try_iter() {
            if matches!(event, Status::Open(_)) {
                if self.lease.is_some() {
                    self.status = event;
                }
            } else {
                if self.lease.is_none()
                    && let Status::Error(message) = event
                {
                    *error = Some(message.to_owned());
                }
                self.lease = None;
                self.events = None;
                self.status = event;
                break;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut eframe::egui::Ui, base: &str) {
        if !["/usr/bin/ufw", "/usr/sbin/ufw"]
            .iter()
            .any(|s| Path::new(s).is_file())
        {
            return;
        }
        ui.separator();
        match &self.status {
            Status::Authorizing => {
                ui.label("Waiting for Linux authorization…");
            }
            Status::Closing => {
                ui.label("Closing temporary access…");
            }
            Status::Open(network) => {
                ui.label(format!("UFW allows {network} until streaming stops."));
                if ui.button("Remove temporary rule").clicked() {
                    self.close();
                }
            }
            Status::Idle | Status::Error(_) => {
                if let Status::Error(message) = self.status {
                    ui.label(message);
                }
                let Some(addr) = endpoint(base) else {
                    ui.label(
                        "Automatic UFW setup needs a private LAN address and port 1024 or higher.",
                    );
                    return;
                };
                ui.label(format!("Phone can’t connect? Allow devices on this network to reach TCP port {} until you stop streaming.", addr.port()));
                ui.weak("Use on trusted networks only. Viewers still need the QR link.");
                if ui.button("Allow on local network").clicked() && self.authorize(addr).is_err() {
                    self.status = Status::Error(
                        "Install polkit with a desktop authentication agent to manage UFW.",
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_stream_addresses_and_unprivileged_ports() {
        assert_eq!(endpoint("https://192.168.1.20:9172").unwrap().port(), 9172);
        for url in [
            "http://127.0.0.1:8080",
            "http://10.0.0.2:80",
            "http://1.1.1.1:8080",
            "http://192.168.1.20:8080/#secret",
            "http://10.0.0.1:8080;id",
        ] {
            assert!(endpoint(url).is_none());
        }
    }

    #[test]
    fn closing_ignores_late_approval_and_reports_failed_cleanup() {
        let (tx, rx) = mpsc::channel();
        let mut firewall = Firewall {
            events: Some(rx),
            ..Default::default()
        };
        let ctx = eframe::egui::Context::default();
        let mut error = None;
        firewall.close();
        tx.send(Status::Open("192.168.0.0/24".to_owned())).unwrap();
        firewall.poll(&ctx, &mut error);
        assert!(matches!(firewall.status, Status::Closing));
        tx.send(result(Some(15))).unwrap();
        firewall.poll(&ctx, &mut error);
        assert!(error.unwrap().contains("removal"));
        assert!(firewall.events.is_none());
        assert!(matches!(
            result(Some(126)),
            Status::Error("Permission request cancelled.")
        ));
    }
}
