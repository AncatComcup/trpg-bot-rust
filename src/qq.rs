//! QQ 官方机器人通道：自实现 Gateway WSS + 消息 API（不依赖 Node SDK）。
//!
//! 与 `transports/qq.mjs` 行为对齐：
//!   - 会话 id `qq:<scope>:<id>`（scope = c2c / group）
//!   - allow 白名单（空 = 全放行），同时接受 group_openid
//!   - /help /start /new 命令
//!   - 群消息带 `[昵称] ` 前缀
//!   - 回复去掉 Markdown（toPlainText），按 1500 字切块
//!   - 同一会话串行
//!
//! 测试时可用 TRPG_QQ_TOKEN_BASE / TRPG_QQ_API_BASE / TRPG_QQ_GATEWAY 指向本地假服务。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::sleep_until;

const MAX_MESSAGE: usize = 1500;
const HEARTBEAT_FALLBACK: Duration = Duration::from_secs(30);

const HELP: &str = "跑团主持人（独立版）\n\n/new  开新对话（不删存档）\n/help 看这条\n\n直接说话就能带团。";

#[derive(Clone)]
pub struct QqConfig {
    pub app_id: String,
    pub app_secret: String,
    pub allow: Vec<String>,
    pub token_base: String,
    pub api_base: String,
    pub gateway: Option<String>,
}

pub fn spawn(
    config: QqConfig,
    local_base: String,
    data_dir: PathBuf,
    http: reqwest::Client,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run(config, local_base, data_dir, http).await;
    })
}

// ---------------------------------------------------------------- 工具函数

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

/// SHA-1（WebSocket 握手用；不引额外依赖）
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (index, value) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    out
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut seed = now_ms() as u64
        ^ (std::process::id() as u64)
        ^ (&len as *const usize as u64);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.push((seed & 0xff) as u8);
    }
    out
}

// ---------------------------------------------------------------- WebSocket

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct WsClient {
    stream: Box<dyn Stream>,
    pending: Vec<u8>,
}

impl WsClient {
    async fn connect(url: &str) -> Result<Self, String> {
        let (tls, rest) = if let Some(rest) = url.strip_prefix("wss://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("ws://") {
            (false, rest)
        } else {
            return Err(format!("不支持的 Gateway 地址：{url}"));
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let host = authority.split(':').next().unwrap_or(authority).to_string();
        let port: u16 = authority
            .split(':')
            .nth(1)
            .and_then(|text| text.parse().ok())
            .unwrap_or(if tls { 443 } else { 80 });
        let tcp = TcpStream::connect(format!("{host}:{port}"))
            .await
            .map_err(|error| format!("连接 Gateway 失败：{error}"))?;

        let stream: Box<dyn Stream> = if tls {
            let connector = native_tls::TlsConnector::builder()
                .build()
                .map_err(|error| format!("TLS 初始化失败：{error}"))?;
            let connector = tokio_native_tls::TlsConnector::from(connector);
            let stream = connector
                .connect(&host, tcp)
                .await
                .map_err(|error| format!("TLS 握手失败：{error}"))?;
            Box::new(stream)
        } else {
            Box::new(tcp)
        };

        let key = B64.encode(random_bytes(16));
        let mut client = WsClient { stream, pending: Vec::new() };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        client
            .stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| format!("发送握手失败：{error}"))?;

        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16384 {
                return Err("握手响应过长".to_string());
            }
            match client.stream.read_exact(&mut byte).await {
                Ok(_) => head.push(byte[0]),
                Err(error) => return Err(format!("读取握手响应失败：{error}")),
            }
        }
        let head = String::from_utf8_lossy(&head).to_string();
        if !head.starts_with("HTTP/1.1 101") && !head.contains(" 101 ") {
            return Err(format!("WebSocket 握手被拒绝：{}", head.lines().next().unwrap_or("")));
        }
        let expected = B64.encode(sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
        let accepted = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                    Some(value.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        if !accepted.is_empty() && accepted != expected {
            return Err("WebSocket 握手校验失败（Sec-WebSocket-Accept 不匹配）".to_string());
        }
        Ok(client)
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = random_bytes(4);
        frame.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % 4]);
        }
        self.stream
            .write_all(&frame)
            .await
            .map_err(|error| format!("发送帧失败：{error}"))
    }

    async fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), String> {
        let mut head = [0u8; 2];
        self.stream
            .read_exact(&mut head)
            .await
            .map_err(|error| format!("连接已断开：{error}"))?;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7f) as u64;
        if len == 126 {
            let mut ext = [0u8; 2];
            self.stream.read_exact(&mut ext).await.map_err(|error| error.to_string())?;
            len = u16::from_be_bytes(ext) as u64;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            self.stream.read_exact(&mut ext).await.map_err(|error| error.to_string())?;
            len = u64::from_be_bytes(ext);
        }
        let mut mask = [0u8; 4];
        if masked {
            self.stream.read_exact(&mut mask).await.map_err(|error| error.to_string())?;
        }
        let mut payload = vec![0u8; len as usize];
        if len > 0 {
            self.stream
                .read_exact(&mut payload)
                .await
                .map_err(|error| format!("读取帧失败：{error}"))?;
        }
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        Ok((fin, opcode, payload))
    }

    async fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.write_frame(0x1, text.as_bytes()).await
    }

    async fn next_json(&mut self) -> Result<Value, String> {
        loop {
            let (fin, opcode, payload) = self.read_frame().await?;
            match opcode {
                0x1 | 0x2 => {
                    if fin {
                        return serde_json::from_slice(&payload)
                            .map_err(|error| format!("Gateway 消息不是 JSON：{error}"));
                    }
                    self.pending = payload;
                }
                0x0 => {
                    self.pending.extend_from_slice(&payload);
                    if fin {
                        let value = serde_json::from_slice(&self.pending)
                            .map_err(|error| format!("Gateway 消息不是 JSON：{error}"));
                        self.pending.clear();
                        return value;
                    }
                }
                0x8 => return Err("Gateway 关闭连接".to_string()),
                0x9 => {
                    self.write_frame(0xA, &payload).await?;
                }
                0xA => {}
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------- Token / Gateway

async fn fetch_token(http: &reqwest::Client, config: &QqConfig) -> Result<(String, Instant), String> {
    let url = format!("{}/app/getAppAccessToken", config.token_base.trim_end_matches('/'));
    let response = http
        .post(&url)
        .json(&json!({ "appId": config.app_id, "clientSecret": config.app_secret }))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|error| format!("获取 access_token 失败：{error}"))?;
    let status = response.status();
    let text = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("获取 access_token 返回 {status}：{text}"));
    }
    let body: Value = serde_json::from_str(&text).map_err(|error| format!("token 响应无法解析：{error}"))?;
    let token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("token 响应缺少 access_token：{text}"))?
        .to_string();
    let expires = body
        .get("expires_in")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(3600)
        .max(60);
    Ok((token, Instant::now() + Duration::from_secs(expires as u64)))
}

async fn ensure_token(
    http: &reqwest::Client,
    config: &QqConfig,
    state: &Arc<Mutex<Option<(String, Instant)>>>,
) -> Result<String, String> {
    let mut guard = state.lock().await;
    if let Some((token, expires_at)) = guard.as_ref() {
        if Instant::now() + Duration::from_secs(300) < *expires_at {
            return Ok(token.clone());
        }
    }
    let (token, expires_at) = fetch_token(http, config).await?;
    *guard = Some((token.clone(), expires_at));
    Ok(token)
}

async fn gateway_url(
    http: &reqwest::Client,
    config: &QqConfig,
    token: &str,
) -> Result<String, String> {
    if let Some(url) = config.gateway.as_ref().filter(|value| !value.is_empty()) {
        return Ok(url.clone());
    }
    let url = format!("{}/gateway", config.api_base.trim_end_matches('/'));
    let response = http
        .get(&url)
        .header("Authorization", format!("QQBot {token}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|error| format!("获取 Gateway 失败：{error}"))?;
    let status = response.status();
    let text = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("获取 Gateway 返回 {status}：{text}"));
    }
    let body: Value = serde_json::from_str(&text).map_err(|error| format!("Gateway 响应无法解析：{error}"))?;
    body.get("url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("Gateway 响应缺少 url：{text}"))
}

// ---------------------------------------------------------------- 文本处理

fn split_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest: Vec<char> = text.trim().chars().collect();
    while rest.len() > MAX_MESSAGE {
        let mut cut = MAX_MESSAGE;
        for index in (0..MAX_MESSAGE).rev() {
            if rest[index] == '\n' {
                cut = index;
                break;
            }
        }
        if cut < MAX_MESSAGE / 2 {
            cut = MAX_MESSAGE;
        }
        out.push(rest[..cut].iter().collect::<String>());
        let mut next: Vec<char> = rest[cut..].to_vec();
        while next.first().map(|ch| ch.is_whitespace()).unwrap_or(false) {
            next.remove(0);
        }
        rest = next;
    }
    if !rest.is_empty() {
        out.push(rest.into_iter().collect());
    }
    out
}

// ---------------------------------------------------------------- 本地 /api/chat

async fn ask_local(
    client: &reqwest::Client,
    local_base: &str,
    session_id: &str,
    message: &str,
) -> Result<String, String> {
    let url = format!("{local_base}/api/chat");
    let payload = json!({ "message": message, "sessionId": session_id, "channel": "qq" });
    let reply = client
        .post(&url)
        .json(&payload)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !reply.status().is_success() {
        let status = reply.status().as_u16();
        let text = reply.text().await.unwrap_or_default();
        return Err(format!("本地 /api/chat 返回 {status}：{text}"));
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut out = String::new();
    let mut stream = reply.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break };
        buffer.extend_from_slice(&chunk);
        loop {
            let Some(position) = buffer.iter().position(|byte| *byte == b'\n') else { break };
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let text = String::from_utf8_lossy(&line).trim().to_string();
            let Some(data) = text.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
            match value.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(part) = value.get("text").and_then(Value::as_str) {
                        out.push_str(part);
                    }
                }
                Some("error") => {
                    if let Some(message) = value.get("message").and_then(Value::as_str) {
                        return Err(message.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- 消息发送

async fn send_message(
    http: &reqwest::Client,
    config: &QqConfig,
    token: &str,
    scope: &str,
    target_id: &str,
    event_id: &str,
    text: &str,
) -> Result<(), String> {
    let path = if scope == "group" {
        format!("/v2/groups/{target_id}/messages")
    } else {
        format!("/v2/users/{target_id}/messages")
    };
    let url = format!("{}{path}", config.api_base.trim_end_matches('/'));
    let mut seq: i64 = 1;
    for piece in split_text(text) {
        let body = json!({
            "content": piece,
            "msg_type": 0,
            "msg_id": event_id,
            "msg_seq": seq,
        });
        let response = http
            .post(&url)
            .header("Authorization", format!("QQBot {token}"))
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| format!("发送消息失败：{error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!("发送消息返回 {status}：{text}"));
        }
        seq += 1;
    }
    Ok(())
}

// ---------------------------------------------------------------- 事件处理

#[derive(Clone)]
struct Incoming {
    scope: String,
    target_id: String,
    sender_name: String,
    group_openid: String,
    event_id: String,
    text: String,
}

fn parse_incoming(event_type: &str, data: &Value) -> Option<Incoming> {
    let is_group = event_type == "GROUP_AT_MESSAGE_CREATE" || event_type == "GROUP_MESSAGE_CREATE";
    let is_c2c = event_type == "C2C_MESSAGE_CREATE";
    if !is_group && !is_c2c {
        return None;
    }
    let author = data.get("author").cloned().unwrap_or(json!({}));
    let sender_openid = if is_group {
        author.get("member_openid").and_then(Value::as_str).unwrap_or("")
    } else {
        author.get("user_openid").and_then(Value::as_str).unwrap_or("")
    };
    let group_openid = data.get("group_openid").and_then(Value::as_str).unwrap_or("").to_string();
    let target_id = if is_group { group_openid.clone() } else { sender_openid.to_string() };
    if target_id.is_empty() {
        return None;
    }
    let content = data.get("content").and_then(Value::as_str).unwrap_or("").to_string();
    Some(Incoming {
        scope: if is_group { "group".to_string() } else { "c2c".to_string() },
        target_id,
        sender_name: author.get("username").and_then(Value::as_str).unwrap_or("").to_string(),
        group_openid,
        event_id: data.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        text: content,
    })
}

async fn handle_message(
    config: QqConfig,
    local_base: String,
    _data_dir: PathBuf,
    http: reqwest::Client,
    token: String,
    incoming: Incoming,
) {
    let session_id = format!("qq:{}:{}", incoming.scope, incoming.target_id);
    if !config.allow.is_empty()
        && !config.allow.iter().any(|item| item == &session_id)
        && !config.allow.iter().any(|item| item == &incoming.group_openid)
    {
        return;
    }
    let text = incoming.text.trim().to_string();
    if text.is_empty() {
        return;
    }
    if text == "/help" || text == "/start" {
        let _ = send_message(&http, &config, &token, &incoming.scope, &incoming.target_id, &incoming.event_id, HELP).await;
        return;
    }
    if text == "/new" {
        crate::prompt::clear_chat_history(&_data_dir, &session_id);
        let _ = send_message(
            &http,
            &config,
            &token,
            &incoming.scope,
            &incoming.target_id,
            &incoming.event_id,
            "已开新对话 ✓（存档不受影响）",
        )
        .await;
        return;
    }

    let label = if incoming.scope == "group" && !incoming.sender_name.is_empty() {
        format!("[{}] ", incoming.sender_name)
    } else {
        String::new()
    };
    let prompt_text = format!("{label}{text}");
    let result = ask_local(&http, &local_base, &session_id, &prompt_text).await;
    let (body, is_error) = match result {
        Ok(reply) => {
            let plain = crate::markdown::to_plain_text(&reply);
            if plain.trim().is_empty() {
                ("（已处理）".to_string(), false)
            } else {
                (plain, false)
            }
        }
        Err(error) => {
            crate::logln!("[qq] 处理消息失败：{error}");
            (format!("⚠️ {}", crate::llm_errors::describe(&error)), true)
        }
    };
    let _ = is_error;
    if let Err(error) = send_message(&http, &config, &token, &incoming.scope, &incoming.target_id, &incoming.event_id, &body).await {
        crate::logln!("[qq] 回复失败：{error}");
    }
}

// ---------------------------------------------------------------- 主循环

fn backoff(attempt: usize) -> Duration {
    let table = [1u64, 2, 5, 10, 30, 60];
    Duration::from_secs(table[attempt.min(table.len() - 1)])
}

async fn run(config: QqConfig, local_base: String, data_dir: PathBuf, http: reqwest::Client) {
    crate::logln!("[qq] 已启动（appId：{}）", config.app_id);
    let token_state: Arc<Mutex<Option<(String, Instant)>>> = Arc::new(Mutex::new(None));
    let session_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut attempt = 0usize;

    loop {
        let token = match ensure_token(&http, &config, &token_state).await {
            Ok(token) => token,
            Err(error) => {
                crate::logln!("[qq] {error}");
                tokio::time::sleep(backoff(attempt)).await;
                attempt += 1;
                continue;
            }
        };
        let gateway = match gateway_url(&http, &config, &token).await {
            Ok(url) => url,
            Err(error) => {
                crate::logln!("[qq] {error}");
                tokio::time::sleep(backoff(attempt)).await;
                attempt += 1;
                continue;
            }
        };

        match pump(
            &config,
            &gateway,
            &token,
            &local_base,
            &data_dir,
            &http,
            &session_locks,
        )
        .await
        {
            Ok(()) => {
                attempt = 0;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                crate::logln!("[qq] Gateway 断开：{error}");
                tokio::time::sleep(backoff(attempt)).await;
                attempt += 1;
            }
        }
    }
}

async fn pump(
    config: &QqConfig,
    gateway: &str,
    token: &str,
    local_base: &str,
    data_dir: &std::path::Path,
    http: &reqwest::Client,
    session_locks: &Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
) -> Result<(), String> {
    let mut ws = WsClient::connect(gateway).await?;
    let mut heartbeat: Option<Duration> = None;
    let mut next_beat: Option<Instant> = None;
    let mut last_seq: Option<i64> = None;
    let mut session_id: Option<String> = None;

    loop {
        let beat_at = next_beat.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        tokio::select! {
            frame = ws.next_json() => {
                let value = frame?;
                let op = value.get("op").and_then(Value::as_i64).unwrap_or(-1);
                match op {
                    10 => {
                        let ms = value
                            .get("d")
                            .and_then(|data| data.get("heartbeat_interval"))
                            .and_then(Value::as_i64)
                            .unwrap_or(30000)
                            .max(1000);
                        heartbeat = Some(Duration::from_millis(ms as u64));
                        next_beat = Some(Instant::now() + Duration::from_millis(ms as u64));
                        let payload = if let (Some(session), Some(seq)) = (session_id.as_ref(), last_seq) {
                            json!({ "op": 6, "d": { "token": format!("QQBot {token}"), "session_id": session, "seq": seq } })
                        } else {
                            json!({ "op": 2, "d": { "token": format!("QQBot {token}"), "intents": 33554432, "shard": [0, 1] } })
                        };
                        ws.send_text(&payload.to_string()).await?;
                    }
                    0 => {
                        if let Some(seq) = value.get("s").and_then(Value::as_i64) {
                            last_seq = Some(seq);
                        }
                        let event_type = value.get("t").and_then(Value::as_str).unwrap_or("");
                        let data = value.get("d").cloned().unwrap_or(json!({}));
                        match event_type {
                            "READY" => {
                                session_id = data.get("session_id").and_then(Value::as_str).map(str::to_string);
                            }
                            "RESUMED" => {}
                            _ => {
                                if let Some(incoming) = parse_incoming(event_type, &data) {
                                    let key = format!("qq:{}:{}", incoming.scope, incoming.target_id);
                                    let lock = {
                                        let mut map = session_locks.lock().await;
                                        map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
                                    };
                                    let config = config.clone();
                                    let local_base = local_base.to_string();
                                    let data_dir = data_dir.to_path_buf();
                                    let http = http.clone();
                                    let token = token.to_string();
                                    tokio::spawn(async move {
                                        let _guard = lock.lock().await;
                                        handle_message(config, local_base, data_dir, http, token, incoming).await;
                                    });
                                }
                            }
                        }
                    }
                    7 => return Ok(()),
                    9 => return Ok(()),
                    1 | 11 => {}
                    _ => {}
                }
            }
            _ = sleep_until(tokio::time::Instant::from_std(beat_at)) => {
                if let Some(_interval) = heartbeat {
                    let payload = json!({ "op": 1, "d": last_seq });
                    ws.send_text(&payload.to_string()).await?;
                    let interval = heartbeat.unwrap_or(HEARTBEAT_FALLBACK);
                    next_beat = Some(Instant::now() + interval);
                }
            }
        }
    }
}

pub type SharedHandle = Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>;
