use crate::network::HostState;
use crate::setup::is_active_network_private;
use crate::vdd::is_vdd_available;
use crate::webrtc_sink::{accept_web_offer, json_str_field, json_u32_field};
use desklink_common::hostname;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

pub const WEB_HTTP_PORT: u16 = 48723;
const MAX_HTTP_BODY: usize = 64 * 1024;
const MAX_HTTP_WORKERS: usize = 16;
const WEB_CLIENT_HTML: &str = include_str!("web_client.html");

static ACTIVE_HTTP_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct HttpWorkerGuard;
impl HttpWorkerGuard {
    fn try_acquire() -> Option<Self> {
        let mut cur = ACTIVE_HTTP_WORKERS.load(Ordering::Relaxed);
        loop {
            if cur >= MAX_HTTP_WORKERS {
                return None;
            }
            match ACTIVE_HTTP_WORKERS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Self),
                Err(next) => cur = next,
            }
        }
    }
}
impl Drop for HttpWorkerGuard {
    fn drop(&mut self) {
        ACTIVE_HTTP_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn spawn_web_server(state: Arc<HostState>) {
    let _ = thread::Builder::new()
        .name("host-web-http".into())
        .spawn(move || run_http_loop(state));
}

fn run_http_loop(state: Arc<HostState>) {
    let mut listener_opt = None;
    for attempt in 0..5 {
        if let Ok(l) = TcpListener::bind(("0.0.0.0", WEB_HTTP_PORT)) {
            listener_opt = Some(l);
            break;
        }
        if attempt < 4 {
            thread::sleep(Duration::from_millis(200));
        }
    }
    let Some(listener) = listener_opt else {
        return;
    };
    let _ = listener.set_nonblocking(true);

    while !state.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let Some(guard) = HttpWorkerGuard::try_acquire() else {
                    write_http(&mut stream, "503 Service Unavailable", "text/plain", b"busy");
                    continue;
                };
                let st = state.clone();
                let _ = thread::Builder::new()
                    .name("host-http-req".into())
                    .spawn(move || {
                        let _g = guard;
                        handle_http_conn(st, stream);
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn write_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn handle_http_conn(state: Arc<HostState>, mut stream: TcpStream) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    // Read HTTP headers up to \r\n\r\n
    let mut raw = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        if Instant::now() >= deadline {
            return;
        }
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                raw.extend_from_slice(&tmp[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
                if raw.len() > 16 * 1024 {
                    write_http(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "text/plain",
                        b"too large",
                    );
                    return;
                }
            }
        }
    }

    let (method, path, content_len, bad_len) = {
        let head_str = String::from_utf8_lossy(&raw[..header_end]);
        let mut lines = head_str.lines();
        let first_line = lines.next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let raw_path = parts.next().unwrap_or("/");
        let path = raw_path.split('?').next().unwrap_or("/").to_string();

        let mut content_len = 0usize;
        let mut bad_len = false;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    match v.trim().parse::<usize>() {
                        Ok(n) => content_len = n,
                        Err(_) => bad_len = true,
                    }
                }
            }
        }
        (method, path, content_len, bad_len)
    };
    if bad_len {
        write_http(&mut stream, "400 Bad Request", "text/plain", b"invalid content-length");
        return;
    }
    if content_len > MAX_HTTP_BODY {
        write_http(&mut stream, "413 Payload Too Large", "text/plain", b"body too large");
        return;
    }

    while raw.len() < header_end + content_len {
        if Instant::now() >= deadline {
            return;
        }
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => raw.extend_from_slice(&tmp[..n]),
        }
    }

    match (method.as_str(), path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_http(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                WEB_CLIENT_HTML.as_bytes(),
            );
        }
        ("GET", "/favicon.ico") => {
            write_http(&mut stream, "204 No Content", "image/x-icon", b"");
        }
        ("GET", "/api/info") => {
            let body = format!(
                "{{\"host\":\"{}\",\"vdd\":{},\"private\":{}}}",
                json_escape(&hostname()),
                is_vdd_available(),
                is_active_network_private()
            );
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        ("POST", "/api/offer") => {
            let body_str = String::from_utf8_lossy(&raw[header_end..header_end + content_len]);
            let Some(sdp) = json_str_field(&body_str, "sdp") else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    b"{\"error\":\"missing sdp\"}",
                );
                return;
            };
            let w = json_u32_field(&body_str, "w").unwrap_or(1920);
            let h = json_u32_field(&body_str, "h").unwrap_or(1080);
            let hz = json_u32_field(&body_str, "hz").unwrap_or(60);

            match accept_web_offer(state, &sdp, w, h, hz) {
                Ok(resp) => {
                    let json = format!(
                        "{{\"sdp\":\"{}\",\"nonce\":\"{}\",\"host\":\"{}\"}}",
                        json_escape(&resp.answer_sdp),
                        json_escape(&resp.host_nonce_hex),
                        json_escape(&hostname()),
                    );
                    write_http(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        json.as_bytes(),
                    );
                }
                Err(e) => {
                    let json = format!("{{\"error\":\"{}\"}}", json_escape(&e));
                    write_http(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        json.as_bytes(),
                    );
                }
            }
        }
        _ => {
            write_http(&mut stream, "404 Not Found", "text/plain", b"not found");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_server_handles_routes_and_rejects_bad_offer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = HostState::load();

        let srv_state = state.clone();
        let srv = thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((s, _)) = listener.accept() {
                    handle_http_conn(srv_state.clone(), s);
                }
            }
        });

        let send_req = |req: &str| -> String {
            let mut c = TcpStream::connect(addr).unwrap();
            c.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            let _ = c.read_to_string(&mut resp);
            resp
        };

        let r1 = send_req("GET /?ts=123 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r1.starts_with("HTTP/1.1 200 OK"), "{r1}");
        assert!(r1.contains("<title>DeskLink</title>"));

        let r2 = send_req("GET /api/info HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r2.starts_with("HTTP/1.1 200 OK"), "{r2}");
        assert!(r2.contains("\"host\":"));
        assert!(r2.contains("\"private\":"));

        let r3 = send_req("GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r3.starts_with("HTTP/1.1 204 No Content"), "{r3}");

        let body = "{\"w\":1920}";
        let r4 = send_req(&format!(
            "POST /api/offer HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        ));
        assert!(r4.starts_with("HTTP/1.1 400 Bad Request"), "{r4}");
        assert!(r4.contains("missing sdp"));

        srv.join().unwrap();
    }
}
