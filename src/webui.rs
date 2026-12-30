//! Встроенный лёгкий LAN-only HTTP/1.1 сервер панели «Мой дом» на std::net::TcpListener.
//! Не требует внешних HTTP-фреймворков, работает только в локальной сети.

use crate::hub::Hub;
use crate::model::{ControlRequest, DisplayPrefs};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("ui.html");
const MAX_REQ_BYTES: usize = 128 * 1024;

pub fn start_server(hub: Arc<Hub>, port: u16, stop: Arc<AtomicBool>) {
    if port == 0 {
        eprintln!("[smarthome-hub] веб-панель отключена (ui_port=0)");
        return;
    }
    let addr = format!("0.0.0.0:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[smarthome-hub] не удалось открыть порт {addr}: {e}");
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    eprintln!("[smarthome-hub] веб-панель «Мой дом» запущена на http://0.0.0.0:{port}");

    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, peer)) => {
                    if !is_lan_ip(peer.ip()) {
                        let _ = write_http(
                            stream,
                            403,
                            "text/plain; charset=utf-8",
                            b"Access allowed only from LAN",
                        );
                        continue;
                    }
                    let hub_c = hub.clone();
                    std::thread::spawn(move || handle_conn(stream, hub_c));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    });
}

fn handle_conn(mut stream: TcpStream, hub: Arc<Hub>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let Some((method, path, body)) = read_request(&mut stream) else {
        return;
    };

    let clean_path = path.split('?').next().unwrap_or(&path);

    match (method.as_str(), clean_path) {
        ("GET", "/") | ("GET", "/index.html") => {
            let _ = write_http(
                stream,
                200,
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes(),
            );
        }
        ("GET", "/healthz") => {
            let _ = write_json(stream, 200, &json!({ "ok": true }));
        }
        ("GET", "/api/state") => {
            let mut snap = hub.snapshot();
            if snap.updated_at == 0 {
                snap = hub.refresh_all();
            }
            let _ = write_json(stream, 200, &json!(snap));
        }
        ("POST", "/api/refresh") => {
            let snap = hub.refresh_all();
            let _ = write_json(stream, 200, &json!(snap));
        }
        ("POST", "/api/control") => {
            let req: ControlRequest = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    let _ = write_json(
                        stream,
                        400,
                        &json!({ "ok": false, "error": format!("Неверный запрос: {e}") }),
                    );
                    return;
                }
            };
            match hub.control(&req) {
                Ok((msg, device)) => {
                    let _ = write_json(
                        stream,
                        200,
                        &json!({ "ok": true, "message": msg, "device": device }),
                    );
                }
                Err(e) => {
                    let _ = write_json(stream, 400, &json!({ "ok": false, "error": e }));
                }
            }
        }
        ("POST", "/api/scenario") => {
            let val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let Some(id) = val.get("id").and_then(Value::as_str) else {
                let _ = write_json(
                    stream,
                    400,
                    &json!({ "ok": false, "error": "Не указан id сценария" }),
                );
                return;
            };
            match hub.run_scenario(id) {
                Ok(msg) => {
                    let _ = write_json(stream, 200, &json!({ "ok": true, "message": msg }));
                }
                Err(e) => {
                    let _ = write_json(stream, 400, &json!({ "ok": false, "error": e }));
                }
            }
        }
        ("POST", "/api/prefs") => {
            let prefs: DisplayPrefs = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    let _ = write_json(
                        stream,
                        400,
                        &json!({ "ok": false, "error": format!("Неверные настройки: {e}") }),
                    );
                    return;
                }
            };
            hub.update_prefs(prefs);
            let snap = hub.snapshot();
            let _ = write_json(stream, 200, &json!(snap));
        }
        ("OPTIONS", _) => {
            let _ = write_http(stream, 204, "text/plain", b"");
        }
        _ => {
            let _ = write_json(stream, 404, &json!({ "ok": false, "error": "Not found" }));
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
        if buf.len() > MAX_REQ_BYTES {
            return None;
        }
    }

    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut content_len: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0).min(MAX_REQ_BYTES);
            }
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > MAX_REQ_BYTES {
            body.truncate(MAX_REQ_BYTES);
            break;
        }
    }
    body.truncate(content_len);
    Some((method, path, body))
}

fn write_json(stream: TcpStream, status: u16, val: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    write_http(stream, status, "application/json; charset=utf-8", &bytes)
}

fn write_http(
    mut stream: TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_ip(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}
