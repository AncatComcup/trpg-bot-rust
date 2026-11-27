//! 系统提示与对话历史（与 Node 行为对齐）
//!
//! - persona：优先读 saves.db 的 app_settings.persona.text；为空时用 docs/persona.md 编译进来的默认值播种；
//!   source=default 且 version 变化时重新播种（用户改过的 source=user 不覆盖）。
//! - styleHint：Node channels.mjs 里的补充约定，原样注入。
//! - chat_history：每回合保存最近 40 条消息，下一回合恢复。

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 构建时嵌入默认人格（Node 由 tools/build-persona.mjs 把 docs/persona.md 编成常量）
const RAW_PERSONA: &str = include_str!("../resources/persona.md");

pub const PERSONA_KEY: &str = "persona.text";
const SOURCE_KEY: &str = "persona.source";
const VERSION_KEY: &str = "persona.version";

pub const STYLE_HINT: &str = "补充约定（必须遵守）：
1. 工具返回的内容就是事实。工具列出了几个剧本，就是有几个；严禁编造「剧本库是空的」「没有可跑的剧本」。
2. 需要玩家选剧本时，把工具返回的剧本名逐一列出，然后停下等玩家回答；不要反复调用 trpg_begin op=list。
3. 玩家选定剧本后，直接调用 trpg_begin op=start（scenario 传剧本名），一次成功，不要反复试探。
4. 同一个工具调用失败两次就停下来，把错误原样告诉玩家。
5. 一次回复最多调用 3 个工具。
6. 本环境只有 trpg_* 这些工具，没有 ask_user_question / trpg_choice 等交互工具；需要玩家做选择时，直接用文字列选项。";

/// 确保 saves.db 的基础表存在（全新数据目录也能直接开局）。
pub fn ensure_saves_schema(data_dir: &Path) {
    let Ok(conn) = Connection::open(data_dir.join("saves.db")) else { return; };
    let _ = conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS app_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_at TEXT
        );
        CREATE TABLE IF NOT EXISTS chat_turns (
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            at TEXT,
            channel TEXT,
            user_text TEXT,
            reply_text TEXT,
            tool_calls TEXT,
            duration_ms INTEGER,
            PRIMARY KEY (session_id, seq)
        );
        CREATE TABLE IF NOT EXISTS campaigns (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            scenario_id TEXT,
            owner TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            round INTEGER,
            scene_index INTEGER,
            scene_count INTEGER,
            ending TEXT,
            created_at TEXT,
            updated_at TEXT,
            state TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_history (
            session_id TEXT PRIMARY KEY,
            messages TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        "#,
    );
}

/// 与 build-persona 一致：去掉开头 HTML 注释，trim 后补一个换行
pub fn default_persona() -> String {
    let text = RAW_PERSONA.trim_start();
    let stripped = if let Some(rest) = text.strip_prefix("<!--") {
        match rest.find("-->") {
            Some(position) => rest[position + 3..].trim().to_string(),
            None => text.to_string(),
        }
    } else {
        text.to_string()
    };
    format!("{stripped}\n")
}

pub fn default_version() -> String {
    let mut hasher = Sha256::new();
    hasher.update(default_persona().as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()[..12].to_string()
}

fn read_setting(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM app_settings WHERE key = ?", [key], |row| row.get(0)).ok()
}

fn write_setting(conn: &Connection, key: &str, value: &str) {
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
        params![key, value, now],
    )
    .ok();
}

fn seed_persona(conn: &Connection) -> String {
    let text = default_persona();
    let version = default_version();
    write_setting(conn, PERSONA_KEY, &text);
    write_setting(conn, SOURCE_KEY, "default");
    write_setting(conn, VERSION_KEY, &version);
    text
}

pub fn persona_text(data_dir: &Path) -> String {
    let Ok(conn) = Connection::open(data_dir.join("saves.db")) else {
        return default_persona();
    };
    let text = read_setting(&conn, PERSONA_KEY).unwrap_or_default();
    if text.trim().is_empty() {
        return seed_persona(&conn);
    }
    let source = read_setting(&conn, SOURCE_KEY).unwrap_or_else(|| "default".to_string());
    let version = read_setting(&conn, VERSION_KEY).unwrap_or_default();
    if source == "default" && version != default_version() {
        return seed_persona(&conn);
    }
    text
}

pub fn system_prompt(data_dir: &Path) -> String {
    format!("{}\n\n{}", persona_text(data_dir), STYLE_HINT)
}

fn ensure_history_table(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_history (
            session_id TEXT PRIMARY KEY,
            messages TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );",
    )
    .ok();
}

pub fn load_chat_history(data_dir: &Path, session_id: &str) -> Vec<Value> {
    let Ok(conn) = Connection::open(data_dir.join("saves.db")) else {
        return Vec::new();
    };
    ensure_history_table(&conn);
    let text: Option<String> = conn
        .query_row("SELECT messages FROM chat_history WHERE session_id = ?", [session_id], |row| row.get(0))
        .ok();
    match text {
        Some(text) => serde_json::from_str::<Vec<Value>>(&text).unwrap_or_default(),
        None => Vec::new(),
    }
}

pub fn save_chat_history(data_dir: &Path, session_id: &str, messages: &[Value]) {
    let Ok(conn) = Connection::open(data_dir.join("saves.db")) else {
        return;
    };
    ensure_history_table(&conn);
    let start = messages.len().saturating_sub(40);
    let mut kept: Vec<Value> = messages[start..].to_vec();
    if let Some(checkpoint) = messages.iter().find(|message| {
        message
            .get("content")
            .and_then(Value::as_str)
            .map(|text| text.contains("automatically generated checkpoint"))
            .unwrap_or(false)
    }) {
        if kept
            .iter()
            .all(|message| message.get("content").and_then(Value::as_str).map(|text| !text.contains("automatically generated checkpoint")).unwrap_or(true))
        {
            kept.insert(0, checkpoint.clone());
            kept.truncate(40);
        }
    }
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT INTO chat_history (session_id, messages, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(session_id) DO UPDATE SET messages = excluded.messages, updated_at = excluded.updated_at",
        params![session_id, serde_json::to_string(&kept).unwrap_or_else(|_| "[]".to_string()), now],
    )
    .ok();
}


pub fn clear_chat_history(data_dir: &Path, session_id: &str) {
    let Ok(conn) = Connection::open(data_dir.join("saves.db")) else {
        return;
    };
    ensure_history_table(&conn);
    conn.execute("DELETE FROM chat_history WHERE session_id = ?", [session_id]).ok();
}
