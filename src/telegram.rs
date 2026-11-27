//! Telegram 通道：长轮询 getUpdates → 本地 /api/chat（SSE）→ sendMessage。
//!
//! 对齐 Node `transports/telegram.mjs`（除了 skipBacklog）：
//!   - /help /start /new 命令
//!   - 群聊 requireMention：@、回复机器人、命令 三种情况才响应
//!   - Markdown → Telegram HTML，失败回退纯文本
//!   - 3800 字、优先换行切分
//!   - typing 状态
//!   - 错误按 describeLlmError 文案回复
//!
//! 测试时可设 TRPG_TELEGRAM_API 指向本地假 Telegram API。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

const MAX_MESSAGE: usize = 3800;

const HELP: &str = "跑团主持人（独立版）

/new  开新对话（清空上下文，不删存档）
/help 看这条

直接说话就能带团。";

pub struct TelegramConfig {
    pub token: String,
    pub allow: Vec<String>,
    pub require_mention: bool,
}

pub fn spawn(
    api_base: String,
    config: TelegramConfig,
    local_base: String,
    data_dir: PathBuf,
    api_client: reqwest::Client,
    local_client: reqwest::Client,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run(api_base, config, local_base, data_dir, api_client, local_client).await;
    })
}

async fn call(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    method: &str,
    payload: Value,
) -> Result<Value, String> {
    let url = format!("{base}/bot{token}/{method}");
    let response = client
        .post(&url)
        .json(&payload)
        .timeout(Duration::from_secs(70))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let body: Value = response.json().await.map_err(|error| error.to_string())?;
    if body.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(body.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("Telegram 调用失败")
            .to_string())
    }
}

/// 按 Telegram 长度限制切分：优先在换行处切
fn split(text: &str) -> Vec<String> {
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

async fn reply(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: i64,
    text: &str,
    reply_to: Option<i64>,
) {
    for piece in split(text) {
        let mut payload = json!({
            "chat_id": chat_id,
            "link_preview_options": { "is_disabled": true },
        });
        if let Some(message_id) = reply_to {
            payload["reply_to_message_id"] = json!(message_id);
        }
        let html = crate::markdown::to_telegram_html(&piece);
        if !html.is_empty() && crate::markdown::is_balanced_html(&html) {
            let mut html_payload = payload.clone();
            html_payload["text"] = json!(html);
            html_payload["parse_mode"] = json!("HTML");
            if call(client, base, token, "sendMessage", html_payload).await.is_ok() {
                continue;
            }
            crate::logln!("[telegram] HTML 发送失败，降级为纯文本");
        }
        let mut plain_payload = payload;
        plain_payload["text"] = json!(crate::markdown::to_plain_text(&piece));
        let _ = call(client, base, token, "sendMessage", plain_payload).await;
    }
}

fn sender_name(from: &Value) -> String {
    from.get("first_name")
        .and_then(Value::as_str)
        .or_else(|| from.get("username").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "user{}",
                from.get("id").map(|value| value.to_string()).unwrap_or_else(|| "?".to_string())
            )
        })
}

fn is_command(text: &str) -> bool {
    let mut chars = text.chars();
    if chars.next() != Some('/') {
        return false;
    }
    let rest: String = chars.collect();
    let token: String = rest
        .chars()
        .take_while(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '@')
        .collect();
    if token.is_empty() {
        return false;
    }
    let after = &rest[token.len()..];
    after.is_empty() || after.starts_with(' ')
}

/// 去掉命令里的 @botname 后缀（只处理第一个 token）
fn strip_bot_suffix(text: &str) -> String {
    let mut parts = text.splitn(2, ' ');
    let first = parts.next().unwrap_or("");
    let rest = parts.next();
    let first = match first.split_once('@') {
        Some((head, _)) => head.to_string(),
        None => first.to_string(),
    };
    match rest {
        Some(rest) => format!("{first} {rest}"),
        None => first,
    }
}

async fn ask_local(
    client: &reqwest::Client,
    local_base: &str,
    session_id: &str,
    message: &str,
) -> Result<String, String> {
    let url = format!("{local_base}/api/chat");
    let payload = json!({ "message": message, "sessionId": session_id, "channel": "telegram" });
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
    if out.trim().is_empty() {
        return Err("模型没有返回文本".to_string());
    }
    Ok(out)
}

async fn handle(
    update: &Value,
    config: &TelegramConfig,
    base: &str,
    local_base: &str,
    _data_dir: &PathBuf,
    client: &reqwest::Client,
    local_client: &reqwest::Client,
) {
    let message = match update.get("message").or_else(|| update.get("edited_message")) {
        Some(message) => message,
        None => return,
    };
    let Some(chat_id) = message.get("chat").and_then(|chat| chat.get("id")).and_then(Value::as_i64) else {
        return;
    };
    if !config.allow.is_empty() && !config.allow.iter().any(|item| item == &chat_id.to_string()) {
        return;
    }
    let text = message.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if text.is_empty() {
        return;
    }
    let chat_type = message
        .get("chat")
        .and_then(|chat| chat.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("private");

    if config.require_mention && chat_type != "private" {
        let mut mentioned = false;
        for key in ["entities", "caption_entities"] {
            if let Some(items) = message.get(key).and_then(Value::as_array) {
                if items.iter().any(|item| {
                    matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("mention") | Some("text_mention")
                    )
                }) {
                    mentioned = true;
                }
            }
        }
        let command = is_command(&text);
        let reply_to_bot = message
            .get("reply_to_message")
            .and_then(|item| item.get("from"))
            .and_then(|from| from.get("is_bot"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !mentioned && !command && !reply_to_bot {
            return;
        }
    }

    let normalized = text.split_whitespace().next().unwrap_or("").to_string();
    let normalized = match normalized.split_once('@') {
        Some((head, _)) => head.to_string(),
        None => normalized,
    };
    if normalized == "/start" || normalized == "/help" {
        reply(client, base, &config.token, chat_id, HELP, None).await;
        return;
    }
    if normalized == "/new" {
        crate::prompt::clear_chat_history(_data_dir, &format!("tg:{chat_id}"));
        reply(client, base, &config.token, chat_id, "已开新对话 ✓（存档不受影响）", None).await;
        return;
    }

    let label = if chat_type == "private" {
        String::new()
    } else {
        format!("[{}] ", sender_name(message.get("from").unwrap_or(&json!({}))))
    };
    let forward_text = strip_bot_suffix(&text);
    let session_id = format!("tg:{chat_id}");

    let _ = call(
        client,
        base,
        &config.token,
        "sendChatAction",
        json!({ "chat_id": chat_id, "action": "typing" }),
    )
    .await;

    let mut lock_attempt = 0u32;
    let ask_result = loop {
        match ask_local(local_client, local_base, &session_id, &format!("{label}{forward_text}")).await {
            Ok(body) => break Ok(body),
            Err(error) => {
                let locked = error.contains("正在被另一个进程写入") || error.contains("会话锁");
                if locked && lock_attempt < 3 {
                    lock_attempt += 1;
                    crate::logln!("[telegram] 会话被占用，第 {lock_attempt}/3 次重试");
                    tokio::time::sleep(Duration::from_millis(1500 * lock_attempt as u64)).await;
                    continue;
                }
                break Err(error);
            }
        }
    };
    match ask_result {
        Ok(body) => {
            let trimmed = body.trim();
            let text = if trimmed.is_empty() { "（已处理）" } else { trimmed };
            let reply_to = message.get("message_id").and_then(Value::as_i64);
            reply(client, base, &config.token, chat_id, text, reply_to).await;
        }
        Err(error) => {
            crate::logln!("[telegram] 处理消息失败：{error}");
            reply(
                client,
                base,
                &config.token,
                chat_id,
                &format!("⚠️ {}", crate::llm_errors::describe(&error)),
                None,
            )
            .await;
        }
    }
}

async fn run(
    api_base: String,
    config: TelegramConfig,
    local_base: String,
    data_dir: PathBuf,
    client: reqwest::Client,
    local_client: reqwest::Client,
) {
    let base = api_base.trim_end_matches('/').to_string();
    let mut offset: i64 = 0;
    // 跳过启动前的积压：offset=-1 取最后一条并确认它之前的所有更新
    loop {
        let skip_payload = json!({
            "offset": -1,
            "limit": 1,
            "timeout": 0,
            "allowed_updates": ["message", "edited_message"],
        });
        match call(&client, &base, &config.token, "getUpdates", skip_payload).await {
            Ok(result) => {
                if let Some(update) = result.as_array().and_then(|items| items.last()) {
                    if let Some(id) = update.get("update_id").and_then(Value::as_i64) {
                        offset = id + 1;
                    }
                }
                break;
            }
            Err(error) => {
                crate::logln!("[telegram] 跳过积压失败，稍后重试：{error}");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
    crate::logln!("[telegram] 已启动，跳过启动前消息（offset={offset}）");

    loop {
        let mut payload = json!({
            "timeout": 1,
            "allowed_updates": ["message", "edited_message"],
        });
        if offset > 0 {
            payload["offset"] = json!(offset);
        }
        let result = match call(&client, &base, &config.token, "getUpdates", payload).await {
            Ok(result) => result,
            Err(error) => {
                crate::logln!("[telegram] getUpdates 失败：{error}");
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };
        let Some(updates) = result.as_array() else {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        if !updates.is_empty() {
            crate::logln!("[telegram] 收到 {} 条更新", updates.len());
        }
        for update in updates {
            let update_id = update.get("update_id").and_then(Value::as_i64);
            handle(&update, &config, &base, &local_base, &data_dir, &client, &local_client).await;
            if let Some(id) = update_id {
                offset = offset.max(id + 1);
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

pub type SharedHandle = Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>;
