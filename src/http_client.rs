//! Компактный синхронный HTTP/1.1 + HTTPS клиент на базе std::net::TcpStream + rustls.
//! Не требует tokio, держит минимальный размер бинарника и RAM на колонках (armv7/arm64).

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

pub struct HttpClient {
    tls: Arc<ClientConfig>,
}

pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl HttpClient {
    pub fn new() -> Self {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        #[allow(deprecated)]
        let tls = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("rustls TLS")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Self { tls: Arc::new(tls) }
    }

    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<HttpResponse, String> {
        let (is_https, host, port, path) = parse_url(url)?;
        let addr_str = format!("{host}:{port}");
        let addrs: Vec<_> = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("DNS {host}: {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!("DNS: нет адреса для {host}"));
        }

        let mut last_err = String::new();
        let mut tcp_opt = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(s) => {
                    tcp_opt = Some(s);
                    break;
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        let tcp = tcp_opt.ok_or_else(|| format!("Соединение с {host}:{port}: {last_err}"))?;
        let _ = tcp.set_read_timeout(Some(timeout));
        let _ = tcp.set_write_timeout(Some(timeout));

        let host_hdr = if (is_https && port == 443) || (!is_https && port == 80) {
            host.clone()
        } else {
            format!("{host}:{port}")
        };

        let mut req = Vec::with_capacity(512 + body.map_or(0, |b| b.len()));
        write!(
            req,
            "{method} {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\nAccept-Encoding: identity\r\n"
        )
        .unwrap();
        let mut has_ua = false;
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            write!(req, "{k}: {v}\r\n").unwrap();
        }
        if !has_ua {
            req.extend_from_slice(b"User-Agent: YaJarvis-SmartHomeHub/0.1\r\n");
        }
        if let Some(b) = body {
            write!(req, "Content-Length: {}\r\n", b.len()).unwrap();
        } else if method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("PUT") {
            req.extend_from_slice(b"Content-Length: 0\r\n");
        }
        req.extend_from_slice(b"\r\n");
        if let Some(b) = body {
            req.extend_from_slice(b);
        }

        let raw_resp = if is_https {
            let server_name = ServerName::try_from(host.clone())
                .map_err(|_| format!("Некорректный TLS хост: {host}"))?;
            let conn = ClientConnection::new(self.tls.clone(), server_name)
                .map_err(|e| format!("TLS init: {e}"))?;
            let mut stream = StreamOwned::new(conn, tcp);
            stream
                .write_all(&req)
                .map_err(|e| format!("TLS write: {e}"))?;
            stream.flush().map_err(|e| format!("TLS flush: {e}"))?;
            read_all(&mut stream)?
        } else {
            let mut stream = tcp;
            stream
                .write_all(&req)
                .map_err(|e| format!("HTTP write: {e}"))?;
            stream.flush().map_err(|e| format!("HTTP flush: {e}"))?;
            read_all(&mut stream)?
        };

        parse_response(&raw_resp)
    }
}

fn read_all(r: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > 8 * 1024 * 1024 {
                    return Err("Ответ сервера больше 8 МБ".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // Некоторые TLS-серверы закрывают TCP без close_notify после отправки всего ответа.
                if !out.is_empty() && find_header_end(&out).is_some() {
                    break;
                }
                return Err(format!("Чтение ответа: {e}"));
            }
        }
    }
    Ok(out)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let end = find_header_end(raw).ok_or("Неполный HTTP ответ")?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| "Некорректные заголовки HTTP")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("Пустой HTTP ответ")?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("Нет кода статуса HTTP")?;

    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let body_raw = &raw[end + 4..];
    let body = if chunked {
        decode_chunked(body_raw)?
    } else {
        body_raw.to_vec()
    };
    Ok(HttpResponse { status, body })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = std::str::from_utf8(&data[..pos])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("Некорректный размер chunk: {size_str}"))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

fn parse_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("Неподдерживаемая схема URL: {url}"));
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        if let Some((h, tail)) = stripped.split_once(']') {
            let p = tail
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(default_port);
            (h.to_string(), p)
        } else {
            return Err(format!("Некорректный IPv6 хост: {authority}"));
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str.parse::<u16>().unwrap_or(default_port);
        (h.to_string(), p)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(format!("Пустой хост в URL: {url}"));
    }
    Ok((is_https, host, port, path))
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                let hi = b >> 4;
                let lo = b & 0x0f;
                out.push(hex_char(hi));
                out.push(hex_char(lo));
            }
        }
    }
    out
}

fn hex_char(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'A' + (n - 10)) as char,
    }
}
