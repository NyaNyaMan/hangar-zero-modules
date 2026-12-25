use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hz_sdk::{emit_log, new_hidden_command, TempDirGuard};
use serde_json::{json, Value};

const MAX_SNIFF_WAIT: Duration = Duration::from_secs(12);
const PLAYBACK_KICK_FALLBACK: Duration = Duration::from_secs(4);
const MANIFEST_SETTLE_TIME: Duration = Duration::from_millis(1200);
const DIRECT_SETTLE_TIME: Duration = Duration::from_millis(2500);
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const TARGET_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBrowser {
    pub name: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SniffResult {
    pub media_url: String,
    pub kind_label: String,
    pub page_title: String,
    pub referer: String,
    pub user_agent: String,
    pub cookie_header: Option<String>,
    pub netscape_cookies: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Hls,
    Dash,
    DirectVideo,
}

impl MediaKind {
    pub fn is_manifest(self) -> bool {
        matches!(self, Self::Hls | Self::Dash)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hls => "HLS (.m3u8)",
            Self::Dash => "DASH (.mpd)",
            Self::DirectVideo => "直链视频",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateScore {
    pub kind: MediaKind,
    pub score: i32,
}

pub fn detect_local_browser() -> Option<DetectedBrowser> {
    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::new();
    let env_vars = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];

    for var in env_vars {
        if let Ok(base) = std::env::var(var) {
            let trimmed = base.trim();
            if !trimmed.is_empty() {
                candidates.push((
                    "Microsoft Edge",
                    PathBuf::from(trimmed)
                        .join("Microsoft")
                        .join("Edge")
                        .join("Application")
                        .join("msedge.exe"),
                ));
            }
        }
    }
    for var in env_vars {
        if let Ok(base) = std::env::var(var) {
            let trimmed = base.trim();
            if !trimmed.is_empty() {
                candidates.push((
                    "Google Chrome",
                    PathBuf::from(trimmed)
                        .join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                ));
            }
        }
    }

    detect_local_browser_from(&candidates)
}

pub fn detect_local_browser_from(candidates: &[(&'static str, PathBuf)]) -> Option<DetectedBrowser> {
    for (name, path) in candidates {
        if path.is_file() {
            return Some(DetectedBrowser {
                name,
                path: path.clone(),
            });
        }
    }
    None
}

struct BrowserProcessGuard {
    child: Option<Child>,
    pid: u32,
    profile_dir: TempDirGuard,
}

impl BrowserProcessGuard {
    fn launch(
        browser: &DetectedBrowser,
        bypass_proxy: bool,
        proxy_url: Option<&str>,
    ) -> Result<Self, String> {
        let profile_dir = TempDirGuard::new("hz-cdp-profile")?;
        let mut cmd = new_hidden_command(&browser.path);
        cmd.args([
            "--headless=new",
            "--disable-gpu",
            "--mute-audio",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-sync",
            "--disable-extensions",
            "--autoplay-policy=no-user-gesture-required",
            "--remote-debugging-port=0",
        ]);
        cmd.arg(format!("--user-data-dir={}", profile_dir.path().display()));

        if bypass_proxy {
            for key in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                cmd.env_remove(key);
            }
            cmd.arg("--no-proxy-server");
        } else if let Some(proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg(format!("--proxy-server={proxy}"));
        }

        cmd.arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let child = cmd
            .spawn()
            .map_err(|e| format!("启动 {} 失败 ({}): {e}", browser.name, browser.path.display()))?;
        let pid = child.id();

        Ok(Self {
            child: Some(child),
            pid,
            profile_dir,
        })
    }

    fn take_stderr_port_rx(&mut self) -> Option<mpsc::Receiver<u16>> {
        let stderr = self.child.as_mut()?.stderr.take()?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::new();
            let mut sent = false;
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        if !sent {
                            let line = String::from_utf8_lossy(&buf);
                            if let Some(port) = parse_devtools_ws_port(&line) {
                                let _ = tx.send(port);
                                sent = true;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Some(rx)
    }

    fn wait_for_cdp_port(&mut self, port_rx: Option<&mpsc::Receiver<u16>>) -> Result<u16, String> {
        let active_port_file = self.profile_dir.path().join("DevToolsActivePort");
        let deadline = Instant::now() + PORT_DISCOVERY_TIMEOUT;

        while Instant::now() < deadline {
            if let Ok(content) = fs::read_to_string(&active_port_file) {
                if let Some(first_line) = content.lines().next() {
                    if let Ok(port) = first_line.trim().parse::<u16>() {
                        if port > 0 {
                            return Ok(port);
                        }
                    }
                }
            }
            if let Some(rx) = port_rx {
                if let Ok(port) = rx.try_recv() {
                    if port > 0 {
                        return Ok(port);
                    }
                }
            }
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(format!("无头浏览器提前退出（status: {status}）"));
                }
            }
            thread::sleep(Duration::from_millis(50));
        }

        Err("等待浏览器 CDP 调试端口超时".to_string())
    }
}

impl Drop for BrowserProcessGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = new_hidden_command("taskkill")
                .args(["/F", "/T", "/PID", &self.pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let dir = self.profile_dir.path().to_path_buf();
        for _ in 0..5 {
            if !dir.exists() {
                break;
            }
            if fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
    }
}

pub fn parse_devtools_ws_port(line: &str) -> Option<u16> {
    let idx = line.find("ws://")?;
    let ws_url = &line[idx..];
    let rest = ws_url.strip_prefix("ws://")?;
    let authority = rest.split('/').next()?;
    let port_str = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split("]:").nth(1)?
    } else {
        authority.rsplit_once(':')?.1
    };
    let port: u16 = port_str.trim().parse().ok()?;
    (port > 0).then_some(port)
}

fn parse_ws_endpoint(ws_url: &str) -> Result<(String, u16, String), String> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or_else(|| format!("不支持的 CDP WebSocket 地址: {ws_url}"))?;
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port_str) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (h, p) = after_bracket
            .split_once("]:")
            .ok_or_else(|| format!("无效的 IPv6 CDP 地址: {ws_url}"))?;
        (h.to_string(), p)
    } else {
        let (h, p) = authority
            .rsplit_once(':')
            .ok_or_else(|| format!("CDP 地址缺少端口: {ws_url}"))?;
        (h.to_string(), p)
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("无效的 CDP 端口: {port_str}"))?;
    Ok((host, port, path_part.to_string()))
}

fn connect_cdp_tcp(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addr_str = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let addr: SocketAddr = addr_str
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));
    let stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("连接 CDP 端口 {addr} 失败: {e}"))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        let end = pos.saturating_add(chunk_len).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    out
}

fn cdp_http_request(port: u16, method: &str, path: &str) -> Result<String, String> {
    let mut stream = connect_cdp_tcp("127.0.0.1", port, Duration::from_secs(2))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("发送 CDP HTTP 请求失败: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut headers_raw = String::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("读取 CDP HTTP 响应头失败: {e}"))?;
        if n == 0 {
            break;
        }
        headers_raw.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    if headers_raw.is_empty() {
        return Err("CDP HTTP 响应为空".to_string());
    }

    let headers_lower = headers_raw.to_ascii_lowercase();
    let content_length = headers_raw.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("content-length") {
            v.trim().parse::<usize>().ok()
        } else {
            None
        }
    });

    let body = if headers_lower.contains("transfer-encoding: chunked") {
        let mut raw = Vec::new();
        let _ = reader.read_to_end(&mut raw);
        decode_chunked_body(&raw)
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("读取 CDP HTTP 响应体失败: {e}"))?;
        buf
    } else {
        let mut raw = Vec::new();
        let _ = reader.read_to_end(&mut raw);
        raw
    };

    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn find_page_ws_url(port: u16) -> Result<String, String> {
    let deadline = Instant::now() + TARGET_DISCOVERY_TIMEOUT;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match cdp_http_request(port, "GET", "/json/list") {
            Ok(body) => {
                if let Ok(Value::Array(targets)) = serde_json::from_str::<Value>(&body) {
                    if let Some(ws) = targets.iter().find_map(|t| {
                        let is_page = t.get("type").and_then(Value::as_str) == Some("page");
                        let ws_url = t.get("webSocketDebuggerUrl").and_then(Value::as_str)?;
                        if is_page && !ws_url.is_empty() {
                            Some(ws_url.to_string())
                        } else {
                            None
                        }
                    }) {
                        return Ok(ws);
                    }
                    last_err = format!("页面列表无 type=page 目标（共 {} 项）", targets.len());
                } else {
                    last_err = "解析 /json/list JSON 失败".to_string();
                }
            }
            Err(e) => {
                last_err = e;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    if let Ok(body) = cdp_http_request(port, "PUT", "/json/new?about:blank") {
        if let Ok(target) = serde_json::from_str::<Value>(&body) {
            if let Some(ws) = target.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                if !ws.is_empty() {
                    return Ok(ws.to_string());
                }
            }
        }
    }

    Err(format!("未找到可用的浏览器调试页面目标（/json/list: {last_err}）"))
}

fn pseudo_random_bytes<const N: usize>() -> [u8; N] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let mut state = nanos ^ seq.rotate_left(17) ^ pid.rotate_left(33);
    let mut out = [0u8; N];
    for b in &mut out {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (state >> 32) as u8;
    }
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

enum WsRead {
    Text(String),
    Timeout,
    Closed,
}

struct CdpWebSocket {
    reader: BufReader<TcpStream>,
}

impl CdpWebSocket {
    fn connect(ws_url: &str) -> Result<Self, String> {
        let (host, port, path) = parse_ws_endpoint(ws_url)?;
        let mut stream = connect_cdp_tcp(&host, port, Duration::from_secs(3))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

        let key_bytes: [u8; 16] = pseudo_random_bytes();
        let ws_key = base64_encode(&key_bytes);
        let host_header = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("发送 WebSocket 握手请求失败: {e}"))?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| format!("读取 WebSocket 握手状态失败: {e}"))?;
        if !status_line.contains(" 101 ") {
            return Err(format!("WebSocket 握手被拒绝: {}", status_line.trim()));
        }
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("读取 WebSocket 握手头失败: {e}"))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }

        Ok(Self { reader })
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mask: [u8; 4] = pseudo_random_bytes();
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | (opcode & 0x0F));
        let len = payload.len();
        if len <= 125 {
            frame.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.reader
            .get_mut()
            .write_all(&frame)
            .map_err(|e| format!("发送 WebSocket 帧失败: {e}"))
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(0x01, text.as_bytes())
    }

    fn read_message(&mut self, timeout: Duration) -> Result<WsRead, String> {
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
        let mut text_buf: Vec<u8> = Vec::new();
        let mut assembling_text = false;

        loop {
            let mut hdr = [0u8; 2];
            match self.reader.read_exact(&mut hdr) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if !assembling_text {
                        return Ok(WsRead::Timeout);
                    }
                    return Err("读取 WebSocket 分片超时".to_string());
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(WsRead::Closed);
                }
                Err(e) => return Err(format!("读取 WebSocket 帧头失败: {e}")),
            }

            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0F;
            let masked = (hdr[1] & 0x80) != 0;
            let mut payload_len = (hdr[1] & 0x7F) as u64;

            if payload_len == 126 {
                let mut ext = [0u8; 2];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| format!("读取 WebSocket 16 位长度失败: {e}"))?;
                payload_len = u16::from_be_bytes(ext) as u64;
            } else if payload_len == 127 {
                let mut ext = [0u8; 8];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| format!("读取 WebSocket 64 位长度失败: {e}"))?;
                payload_len = u64::from_be_bytes(ext);
            }

            if payload_len > 32 * 1024 * 1024 {
                return Err(format!("WebSocket 帧过大: {payload_len} bytes"));
            }

            let mask_key = if masked {
                let mut m = [0u8; 4];
                self.reader
                    .read_exact(&mut m)
                    .map_err(|e| format!("读取 WebSocket 掩码失败: {e}"))?;
                Some(m)
            } else {
                None
            };

            let mut payload = vec![0u8; payload_len as usize];
            if !payload.is_empty() {
                self.reader
                    .read_exact(&mut payload)
                    .map_err(|e| format!("读取 WebSocket 载荷失败: {e}"))?;
                if let Some(m) = mask_key {
                    for (i, b) in payload.iter_mut().enumerate() {
                        *b ^= m[i & 3];
                    }
                }
            }

            match opcode {
                0x08 => return Ok(WsRead::Closed),
                0x09 => {
                    let _ = self.send_frame(0x0A, &payload);
                }
                0x0A => {}
                0x01 => {
                    text_buf.clear();
                    text_buf.extend_from_slice(&payload);
                    if fin {
                        return Ok(WsRead::Text(String::from_utf8_lossy(&text_buf).into_owned()));
                    }
                    assembling_text = true;
                }
                0x00 if assembling_text => {
                    text_buf.extend_from_slice(&payload);
                    if fin {
                        return Ok(WsRead::Text(String::from_utf8_lossy(&text_buf).into_owned()));
                    }
                }
                _ => {}
            }
        }
    }
}

fn url_path_lower(url: &str) -> String {
    let after_scheme = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let no_frag = after_scheme.split('#').next().unwrap_or(after_scheme);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    no_query.to_ascii_lowercase()
}

pub fn classify_media_candidate(url: &str, mime_type: Option<&str>) -> Option<CandidateScore> {
    let trimmed = url.trim();
    let lower_url = trimmed.to_ascii_lowercase();
    if !(lower_url.starts_with("http://") || lower_url.starts_with("https://")) {
        return None;
    }

    const AD_MARKERS: &[&str] = &[
        "doubleclick.net",
        "googlesyndication",
        "googleadservices",
        "adservice.",
        "pagead",
        "/ads/",
        "beacon",
        "telemetry",
        "analytics.",
        "umeng",
        "cnzz",
        "hm.baidu.com",
        "sensorsdata",
        "sentry",
    ];
    if AD_MARKERS.iter().any(|m| lower_url.contains(m)) {
        return None;
    }

    let path = url_path_lower(trimmed);
    let mime = mime_type
        .map(|m| m.split(';').next().unwrap_or(m).trim().to_ascii_lowercase())
        .unwrap_or_default();

    if mime == "video/mp2t" {
        return None;
    }

    // Tier 1: manifests (checked before generic extension rejection so `.xml` DASH works)
    let is_hls_ext = path.ends_with(".m3u8");
    let is_dash_ext = path.ends_with(".mpd");
    let is_hls_mime = mime.contains("mpegurl");
    let is_dash_mime = mime.contains("dash+xml");

    let (kind, mut score) = if is_hls_ext || is_hls_mime {
        (MediaKind::Hls, 100 + if is_hls_mime { 10 } else { 0 })
    } else if is_dash_ext || is_dash_mime {
        (MediaKind::Dash, 100 + if is_dash_mime { 10 } else { 0 })
    } else {
        const REJECT_EXTS: &[&str] = &[
            ".ts", ".m4s", ".cmfv", ".cmfa", ".vtt", ".srt", ".ass", ".jpg", ".jpeg", ".png",
            ".webp", ".gif", ".svg", ".ico", ".js", ".mjs", ".css", ".woff", ".woff2", ".ttf",
            ".otf", ".json", ".xml", ".html", ".htm",
        ];
        if REJECT_EXTS.iter().any(|ext| path.ends_with(ext)) {
            return None;
        }
        let is_video_ext = [".mp4", ".flv", ".webm", ".mov", ".m4v"]
            .iter()
            .any(|ext| path.ends_with(ext));
        let is_video_mime = mime.starts_with("video/");
        if is_video_ext || is_video_mime {
            (MediaKind::DirectVideo, 60 + if is_video_mime { 10 } else { 0 })
        } else {
            return None;
        }
    };

    const DECORATIVE_MARKERS: &[&str] = &[
        "avatar",
        "icon",
        "logo",
        "banner",
        "bg_video",
        "background",
    ];
    if DECORATIVE_MARKERS.iter().any(|m| path.contains(m)) {
        score -= 20;
    }

    Some(CandidateScore { kind, score })
}

pub fn format_netscape_cookies(cookies: &[Value]) -> Option<String> {
    let mut lines = Vec::new();
    for c in cookies {
        let name = c.get("name").and_then(Value::as_str).unwrap_or("").trim();
        let value = c.get("value").and_then(Value::as_str).unwrap_or("");
        let domain = c.get("domain").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() || domain.is_empty() {
            continue;
        }
        let include_subdomains = if domain.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        };
        let path = c
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("/");
        let secure = if c.get("secure").and_then(Value::as_bool).unwrap_or(false) {
            "TRUE"
        } else {
            "FALSE"
        };
        let expires = c
            .get("expires")
            .and_then(Value::as_f64)
            .map(|f| if f > 0.0 { f as i64 } else { 0 })
            .unwrap_or(0);
        lines.push(format!(
            "{domain}\t{include_subdomains}\t{path}\t{secure}\t{expires}\t{name}\t{value}"
        ));
    }
    if lines.is_empty() {
        return None;
    }
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    Some(out)
}

#[derive(Default)]
struct RequestRecord {
    url: String,
    headers: HashMap<String, String>,
    mime_type: Option<String>,
    status: Option<i64>,
}

impl RequestRecord {
    fn merge_headers(&mut self, value: Option<&Value>) {
        let Some(Value::Object(map)) = value else {
            return;
        };
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                self.headers.insert(k.to_ascii_lowercase(), s.to_string());
            }
        }
    }

    fn header(&self, lower_name: &str) -> Option<String> {
        self.headers
            .get(lower_name)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

#[derive(Clone)]
struct BestCandidate {
    request_id: String,
    url: String,
    kind: MediaKind,
    score: i32,
    discovered_at: Instant,
}

fn consider_candidate(
    best: &mut Option<BestCandidate>,
    request_id: &str,
    record: &RequestRecord,
    now: Instant,
) {
    if matches!(record.status, Some(s) if s >= 400) {
        if best.as_ref().map(|b| b.request_id.as_str()) == Some(request_id) {
            *best = None;
        }
        return;
    }
    let Some(mut classified) = classify_media_candidate(&record.url, record.mime_type.as_deref())
    else {
        return;
    };
    if matches!(record.status, Some(200..=299)) {
        classified.score += 15;
    }

    let replace = match best {
        None => true,
        Some(curr) => {
            if curr.request_id == request_id {
                true
            } else if classified.score != curr.score {
                classified.score > curr.score
            } else {
                classified.kind.is_manifest() && !curr.kind.is_manifest()
            }
        }
    };

    if replace {
        let discovered_at = best
            .as_ref()
            .filter(|c| c.request_id == request_id)
            .map(|c| c.discovered_at)
            .unwrap_or(now);
        *best = Some(BestCandidate {
            request_id: request_id.to_string(),
            url: record.url.clone(),
            kind: classified.kind,
            score: classified.score,
            discovered_at,
        });
    }
}

fn send_cdp_command(
    ws: &mut CdpWebSocket,
    next_id: &mut u64,
    method: &str,
    params: Value,
) -> Result<u64, String> {
    let id = *next_id;
    *next_id += 1;
    let payload = json!({
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    ws.send_text(&payload)?;
    Ok(id)
}

fn wait_cdp_response(ws: &mut CdpWebSocket, target_id: u64, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let rem = (deadline - now).min(Duration::from_millis(400));
        match ws.read_message(rem) {
            Ok(WsRead::Text(txt)) => {
                if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                    if val.get("id").and_then(Value::as_u64) == Some(target_id) {
                        return Some(val);
                    }
                }
            }
            Ok(WsRead::Timeout) => {}
            Ok(WsRead::Closed) | Err(_) => return None,
        }
    }
}

const PLAYBACK_KICK_JS: &str = r#"(() => {
  try {
    document.querySelectorAll('video').forEach((v) => {
      try { v.muted = true; const p = v.play(); if (p && p.catch) p.catch(() => {}); } catch (e) {}
    });
  } catch (e) {}
  try {
    const selectors = [
      '.vjs-big-play-button',
      '.xgplayer-start',
      '.dplayer-play-icon',
      'button[aria-label*="play" i]',
      '[class*="play-btn"]',
      '[class*="playbtn"]',
      '[class*="player"] [class*="play"]'
    ];
    for (const sel of selectors) {
      const el = document.querySelector(sel);
      if (el && typeof el.click === 'function') {
        try { el.click(); break; } catch (e) {}
      }
    }
  } catch (e) {}
})()"#;

pub fn sniff_media_stream(
    target_url: &str,
    bypass_proxy: bool,
    proxy_url: Option<&str>,
) -> Result<SniffResult, String> {
    let browser = detect_local_browser().ok_or_else(|| {
        "未在本机常见路径检测到 Microsoft Edge 或 Google Chrome，无法启用无头嗅探兜底".to_string()
    })?;

    emit_log(
        "info",
        &format!("启动本机 {} 无头嗅探: {}", browser.name, browser.path.display()),
    );

    let mut guard = BrowserProcessGuard::launch(&browser, bypass_proxy, proxy_url)?;
    let port_rx = guard.take_stderr_port_rx();
    let port = guard.wait_for_cdp_port(port_rx.as_ref())?;
    let ws_url = find_page_ws_url(port)?;

    let mut ws = CdpWebSocket::connect(&ws_url)?;
    let mut next_id = 1u64;

    let _ = send_cdp_command(&mut ws, &mut next_id, "Network.enable", json!({}))?;
    let _ = send_cdp_command(&mut ws, &mut next_id, "Page.enable", json!({}))?;
    let _ = send_cdp_command(
        &mut ws,
        &mut next_id,
        "Page.navigate",
        json!({ "url": target_url }),
    )?;

    let mut requests: HashMap<String, RequestRecord> = HashMap::new();
    let mut best: Option<BestCandidate> = None;
    let mut page_loaded = false;
    let mut playback_kicked = false;
    let start = Instant::now();
    let deadline = start + MAX_SNIFF_WAIT;

    while Instant::now() < deadline {
        if !playback_kicked && (page_loaded || start.elapsed() >= PLAYBACK_KICK_FALLBACK) {
            let _ = send_cdp_command(
                &mut ws,
                &mut next_id,
                "Runtime.evaluate",
                json!({
                    "expression": PLAYBACK_KICK_JS,
                    "userGesture": true,
                    "awaitPromise": false
                }),
            );
            playback_kicked = true;
        }

        if let Some(ref b) = best {
            let ready_to_settle = page_loaded || start.elapsed() >= Duration::from_secs(5);
            let settle_dur = if b.kind.is_manifest() {
                MANIFEST_SETTLE_TIME
            } else {
                DIRECT_SETTLE_TIME
            };
            if ready_to_settle && b.discovered_at.elapsed() >= settle_dur {
                break;
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let read_wait = remaining.min(Duration::from_millis(250));
        match ws.read_message(read_wait) {
            Ok(WsRead::Text(raw)) => {
                let Ok(msg) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let Some(method) = msg.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let params = msg.get("params").unwrap_or(&Value::Null);
                let now = Instant::now();

                match method {
                    "Page.loadEventFired" => {
                        page_loaded = true;
                    }
                    "Network.requestWillBeSent" => {
                        if let Some(req_id) = params.get("requestId").and_then(Value::as_str) {
                            let req = params.get("request").unwrap_or(&Value::Null);
                            let url = req.get("url").and_then(Value::as_str).unwrap_or("");
                            let record = requests.entry(req_id.to_string()).or_default();
                            if !url.is_empty() {
                                record.url = url.to_string();
                            }
                            record.merge_headers(req.get("headers"));
                            consider_candidate(&mut best, req_id, record, now);
                        }
                    }
                    "Network.requestWillBeSentExtraInfo" => {
                        if let Some(req_id) = params.get("requestId").and_then(Value::as_str) {
                            let record = requests.entry(req_id.to_string()).or_default();
                            record.merge_headers(params.get("headers"));
                        }
                    }
                    "Network.responseReceived" => {
                        if let Some(req_id) = params.get("requestId").and_then(Value::as_str) {
                            let resp = params.get("response").unwrap_or(&Value::Null);
                            let record = requests.entry(req_id.to_string()).or_default();
                            if let Some(u) = resp.get("url").and_then(Value::as_str) {
                                if !u.is_empty() {
                                    record.url = u.to_string();
                                }
                            }
                            if let Some(m) = resp.get("mimeType").and_then(Value::as_str) {
                                record.mime_type = Some(m.to_string());
                            }
                            if let Some(s) = resp.get("status").and_then(Value::as_i64) {
                                record.status = Some(s);
                            }
                            consider_candidate(&mut best, req_id, record, now);
                        }
                    }
                    _ => {}
                }
            }
            Ok(WsRead::Timeout) => {}
            Ok(WsRead::Closed) | Err(_) => break,
        }
    }

    let Some(best_cand) = best else {
        let _ = send_cdp_command(&mut ws, &mut next_id, "Browser.close", json!({}));
        return Err(format!(
            "在 {} 秒内未嗅探到有效的 m3u8/mpd/mp4 媒体流",
            MAX_SNIFF_WAIT.as_secs()
        ));
    };

    // Best-effort title & cookie extraction
    let page_title = if let Ok(cmd_id) = send_cdp_command(
        &mut ws,
        &mut next_id,
        "Runtime.evaluate",
        json!({
            "expression": "document.title || ''",
            "returnByValue": true
        }),
    ) {
        wait_cdp_response(&mut ws, cmd_id, Duration::from_millis(1500))
            .and_then(|v| {
                v.get("result")
                    .and_then(|r| r.get("result"))
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let netscape_cookies = if let Ok(cmd_id) = send_cdp_command(
        &mut ws,
        &mut next_id,
        "Network.getCookies",
        json!({ "urls": [target_url, best_cand.url] }),
    ) {
        wait_cdp_response(&mut ws, cmd_id, Duration::from_millis(1500)).and_then(|v| {
            v.get("result")
                .and_then(|r| r.get("cookies"))
                .and_then(Value::as_array)
                .and_then(|arr| format_netscape_cookies(arr))
        })
    } else {
        None
    };

    let _ = send_cdp_command(&mut ws, &mut next_id, "Browser.close", json!({}));

    let req_rec = requests.get(&best_cand.request_id);
    let referer = req_rec
        .and_then(|r| r.header("referer"))
        .unwrap_or_else(|| target_url.to_string());
    let user_agent = req_rec
        .and_then(|r| r.header("user-agent"))
        .unwrap_or_default();
    let cookie_header = req_rec.and_then(|r| r.header("cookie"));

    Ok(SniffResult {
        media_url: best_cand.url,
        kind_label: best_cand.kind.label().to_string(),
        page_title,
        referer,
        user_agent,
        cookie_header,
        netscape_cookies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_first_existing_browser_by_priority() {
        let tmp = TempDirGuard::new("cdp-detect").expect("tempdir");
        let missing = tmp.path().join("missing.exe");
        let chrome = tmp.path().join("chrome.exe");
        let edge = tmp.path().join("msedge.exe");
        fs::write(&chrome, b"x").unwrap();
        fs::write(&edge, b"y").unwrap();

        let candidates = [
            ("Microsoft Edge", missing.clone()),
            ("Microsoft Edge", edge.clone()),
            ("Google Chrome", chrome.clone()),
        ];
        let found = detect_local_browser_from(&candidates).expect("found");
        assert_eq!(found.name, "Microsoft Edge");
        assert_eq!(found.path, edge);

        let only_missing = [("Microsoft Edge", missing)];
        assert!(detect_local_browser_from(&only_missing).is_none());
    }

    #[test]
    fn parses_devtools_listening_ws_port() {
        assert_eq!(
            parse_devtools_ws_port(
                "DevTools listening on ws://127.0.0.1:54321/devtools/browser/abc-123"
            ),
            Some(54321)
        );
        assert_eq!(
            parse_devtools_ws_port("DevTools listening on ws://[::1]:60001/devtools/browser/x"),
            Some(60001)
        );
        assert_eq!(parse_devtools_ws_port("random stderr line"), None);
    }

    #[test]
    fn classifies_and_filters_media_candidates() {
        let hls = classify_media_candidate(
            "https://cdn.example.com/live/master.m3u8?token=abc",
            Some("application/vnd.apple.mpegurl"),
        )
        .expect("hls");
        assert_eq!(hls.kind, MediaKind::Hls);
        assert!(hls.score > 100);

        let dash = classify_media_candidate(
            "https://cdn.example.com/video/manifest.mpd",
            Some("application/dash+xml"),
        )
        .expect("dash");
        assert_eq!(dash.kind, MediaKind::Dash);
        assert!(dash.score > 100);

        let dash_xml = classify_media_candidate(
            "https://cdn.example.com/video/stream.xml",
            Some("application/dash+xml"),
        )
        .expect("dash xml");
        assert_eq!(dash_xml.kind, MediaKind::Dash);

        let mp4 = classify_media_candidate(
            "https://cdn.example.com/v/clip.mp4",
            Some("video/mp4"),
        )
        .expect("mp4");
        assert_eq!(mp4.kind, MediaKind::DirectVideo);
        assert!(hls.score > mp4.score);

        // Decorative video gets penalized
        let bg = classify_media_candidate(
            "https://cdn.example.com/assets/bg_video.mp4",
            Some("video/mp4"),
        )
        .expect("bg");
        assert!(bg.score < mp4.score);

        // Reject blob, data, ts segments, ads, images
        assert!(classify_media_candidate("blob:https://example.com/123", Some("video/mp4")).is_none());
        assert!(classify_media_candidate("data:video/mp4;base64,AAA", Some("video/mp4")).is_none());
        assert!(classify_media_candidate("https://cdn.example.com/seg_001.ts", Some("video/mp2t")).is_none());
        assert!(classify_media_candidate("https://cdn.example.com/seg_001.m4s", Some("video/iso.segment")).is_none());
        assert!(classify_media_candidate("https://doubleclick.net/ads/promo.mp4", Some("video/mp4")).is_none());
        assert!(classify_media_candidate("https://cdn.example.com/cover.jpg", Some("image/jpeg")).is_none());
    }

    #[test]
    fn formats_netscape_cookies_file() {
        let cookies = vec![
            json!({
                "name": "sid",
                "value": "xyz123",
                "domain": ".example.com",
                "path": "/",
                "secure": true,
                "expires": 1893456000.0
            }),
            json!({
                "name": "sess",
                "value": "abc",
                "domain": "example.com",
                "path": "/video",
                "secure": false,
                "expires": -1
            }),
            json!({
                "name": "",
                "value": "skip",
                "domain": "example.com"
            }),
        ];
        let out = format_netscape_cookies(&cookies).expect("cookies");
        assert!(out.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(out.contains(".example.com\tTRUE\t/\tTRUE\t1893456000\tsid\txyz123\n"));
        assert!(out.contains("example.com\tFALSE\t/video\tFALSE\t0\tsess\tabc\n"));
        assert!(!out.contains("skip"));
        assert!(format_netscape_cookies(&[]).is_none());
    }

    #[test]
    fn base64_and_chunked_decoder_work() {
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b"f"), "Zg==");
        let chunked = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked_body(chunked), b"hello world");
    }
}
