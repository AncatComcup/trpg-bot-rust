#![recursion_limit = "512"]
#![cfg_attr(windows, windows_subsystem = "windows")]

//! TRPG 内核 Rust 重写 —— 第三阶段
//!
//! 在第二阶段（只读数据层）基础上加“配置层”：
//!   GET  /api/overview      概览（model 字段来自配置）
//!   GET  /api/scenarios     剧本列表
//!   GET  /api/campaigns     存档列表
//!   GET  /api/config        配置（不含明文 key）
//!   POST /api/config        保存 baseUrl / model / apiKeyEnv（key 只走环境变量）
//!   POST /api/config/test   请求 {baseUrl}/models 验证连通性
//!   GET  /api/health        探活
//!
//! 运行：
//!   trpg-bot --data-dir C:\game\trpg\data --port 9070
//!
//! 目标：字段与 Node 版 `web/server.mjs` 一致。

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Local};
use futures_util::StreamExt;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;


use std::io::IsTerminal;
use std::sync::OnceLock;

static LOG_FILE: OnceLock<PathBuf> = OnceLock::new();
static AI_JOBS: OnceLock<tokio::sync::Mutex<std::collections::HashMap<String, Value>>> = OnceLock::new();

fn ai_jobs() -> &'static tokio::sync::Mutex<std::collections::HashMap<String, Value>> {
    AI_JOBS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

pub fn init_log(data_dir: &Path) {
    let _ = LOG_FILE.set(data_dir.join("server.log"));
}

pub fn log_write(message: String) {
    let mut stderr = std::io::stderr();
    if stderr.is_terminal() {
        use std::io::Write;
        let _ = writeln!(stderr, "{message}");
        return;
    }
    if let Some(path) = LOG_FILE.get() {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(file, "{message}");
        }
    }
}

#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { $crate::log_write(format!($($arg)*)) };
}

mod dice;
mod extract;
mod llm_errors;
mod markdown;
mod model_limits;
mod prompt;
mod qq;
mod scenario_ai;
#[cfg(windows)]
mod tray;
mod scenario_io;
mod session_log;
mod telegram;
mod tools;

#[derive(Clone)]
struct AppState {
    data_dir: Arc<PathBuf>,
    rulebook: Arc<PathBuf>,
    http: reqwest::Client,
    local_base: String,
    telegram: telegram::SharedHandle,
    qq: qq::SharedHandle,
}

#[derive(Clone)]
pub struct ResolvedLlm {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub provider: String,
    pub context_window: Option<usize>,
    pub max_output: Option<i64>,
}

fn open_readonly(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn open_readwrite(path: &Path) -> Option<Connection> {
    Connection::open(path).ok()
}

fn ensure_provider_table(conn: &Connection) {
    let _ = conn.execute_batch(
        r#"CREATE TABLE IF NOT EXISTS llm_providers (
            name         TEXT PRIMARY KEY,
            display_name TEXT,
            base_url     TEXT NOT NULL,
            api_key_env  TEXT,
            models       TEXT,
            imported_at  TEXT
        );"#,
    );
}

fn model_meta_for(
    conn: &Connection,
    provider_hint: &str,
    model: &str,
) -> (Option<String>, Option<usize>, Option<i64>) {
    let hint = provider_hint.trim();
    let Ok(mut statement) = conn.prepare("SELECT name, models FROM llm_providers") else {
        return (None, None, None);
    };
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default()))
    });
    let Ok(rows) = rows else { return (None, None, None); };
    let mut fallback: Option<(String, Option<usize>, Option<i64>)> = None;
    for (name, models) in rows.flatten() {
        let Ok(list) = serde_json::from_str::<Vec<Value>>(&models) else { continue };
        for item in list {
            let (id, window, output) = match &item {
                Value::String(id) => (id.clone(), None, None),
                Value::Object(map) => {
                    let id = map.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let window = ["contextWindow", "contextLength", "context_length", "maxInputTokens"]
                        .iter()
                        .find_map(|key| map.get(*key).and_then(Value::as_u64))
                        .map(|value| value as usize);
                    let output = ["maxOutput", "max_output_tokens", "maxOutputTokens"]
                        .iter()
                        .find_map(|key| map.get(*key).and_then(Value::as_i64));
                    (id, window, output)
                }
                _ => continue,
            };
            if id != model {
                continue;
            }
            if !hint.is_empty() && name == hint {
                return (Some(name.clone()), window, output);
            }
            if fallback.is_none() {
                fallback = Some((name.clone(), window, output));
            }
        }
    }
    match fallback {
        Some((name, window, output)) => (Some(name), window, output),
        None => (None, None, None),
    }
}


fn read_settings(conn: &Connection) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(mut statement) = conn.prepare("SELECT key, value FROM app_settings") else {
        return map;
    };
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default()))
    });
    if let Ok(rows) = rows {
        for item in rows.flatten() {
            map.insert(item.0, item.1);
        }
    }
    map
}

fn read_providers(conn: &Connection) -> Vec<Value> {
    let Ok(mut statement) = conn.prepare(
        "SELECT name, display_name, base_url, api_key_env, models, imported_at
         FROM llm_providers ORDER BY imported_at DESC",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new(); };
    rows.filter_map(Result::ok)
        .map(|(name, display_name, base_url, api_key_env, models, imported_at)| {
            let list: Vec<Value> = models
                .as_deref()
                .and_then(|text| serde_json::from_str::<Vec<Value>>(text).ok())
                .unwrap_or_default();
            json!({
                "name": name,
                "displayName": display_name.unwrap_or_else(|| name.clone()),
                "baseURL": base_url.unwrap_or_default(),
                "apiKeyEnv": api_key_env.unwrap_or_default(),
                "models": list,
                "importedAt": imported_at.unwrap_or_default(),
            })
        })
        .collect()
}

fn env_or(value: Option<String>, fallback: String) -> String {
    match value {
        Some(text) if !text.trim().is_empty() => text.trim().to_string(),
        _ => fallback,
    }
}

/// 与 Node 版 resolveLlmConfig 对齐：环境变量优先，其次数据库
fn resolve_llm(data_dir: &Path) -> Option<ResolvedLlm> {
    let conn = open_readonly(&data_dir.join("saves.db"));
    let settings = conn.as_ref().map(read_settings).unwrap_or_default();
    let env_base = std::env::var("TRPG_LLM_BASE_URL").ok();
    let env_model = std::env::var("TRPG_LLM_MODEL").ok();
    let base_url = env_base
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| settings.get("llm.baseUrl").cloned())
        .unwrap_or_default();
    let model = env_model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| settings.get("llm.model").cloned())
        .unwrap_or_default();
    let api_key_env = settings.get("llm.apiKeyEnv").cloned().unwrap_or_default();
    let by_name = if api_key_env.trim().is_empty() {
        None
    } else {
        std::env::var(api_key_env.trim()).ok()
    };
    let api_key = by_name
        .or_else(|| std::env::var("TRPG_LLM_API_KEY").ok())
        .unwrap_or_default();
    if base_url.trim().is_empty() || model.trim().is_empty() || api_key.trim().is_empty() {
        return None;
    }
    let provider_hint = settings.get("llm.provider").cloned().unwrap_or_default();
    let (provider_from_db, context_window, max_output) = conn
        .as_ref()
        .map(|conn| model_meta_for(conn, &provider_hint, model.trim()))
        .unwrap_or((None, None, None));
    Some(ResolvedLlm {
        base_url: base_url.trim().to_string(),
        api_key: api_key.trim().to_string(),
        model: model.trim().to_string(),
        provider: provider_from_db.unwrap_or_else(|| settings.get("llm.provider").cloned().unwrap_or_default()),
        context_window,
        max_output,
    })
}

fn key_hint(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 5 {
        return format!("{}***", key);
    }
    let head: String = chars.iter().take(3).collect();
    let tail: String = chars.iter().skip(chars.len() - 2).collect();
    format!("{head}***{tail}")
}

/// 与 Node 版 publicConfig 对齐（不含明文 key）
fn public_config(data_dir: &Path) -> Value {
    let Some(conn) = open_readonly(&data_dir.join("saves.db")) else {
        return json!({
            "llm": { "baseUrl": "", "model": "", "hasKey": false, "keyHint": "", "apiKeyEnv": "", "provider": "", "fromEnv": false },
            "providers": [],
            "storage": data_dir.join("saves.db").display().to_string(),
        });
    };
    let settings = read_settings(&conn);
    let providers = read_providers(&conn);
    let base_url = env_or(
        std::env::var("TRPG_LLM_BASE_URL").ok(),
        settings.get("llm.baseUrl").cloned().unwrap_or_default(),
    );
    let model = env_or(
        std::env::var("TRPG_LLM_MODEL").ok(),
        settings.get("llm.model").cloned().unwrap_or_default(),
    );
    let api_key_env = settings.get("llm.apiKeyEnv").cloned().unwrap_or_default();
    let by_name = if api_key_env.trim().is_empty() {
        String::new()
    } else {
        std::env::var(api_key_env.trim()).unwrap_or_default()
    };
    let direct = std::env::var("TRPG_LLM_API_KEY").unwrap_or_default();
    let key = if !by_name.is_empty() { by_name } else { direct.clone() };
    let provider_hint = settings.get("llm.provider").cloned().unwrap_or_default();
    let (_, context_window, max_output) = model_meta_for(&conn, &provider_hint, model.trim());
    json!({
        "llm": {
            "baseUrl": base_url,
            "model": model,
            "hasKey": !key.is_empty(),
            "keyHint": key_hint(&key),
            "apiKeyEnv": api_key_env,
            "provider": settings.get("llm.provider").cloned().unwrap_or_default(),
            "contextWindow": context_window,
            "maxOutput": max_output,
            "fromEnv": !key.is_empty() && (!api_key_env.trim().is_empty() || !direct.is_empty()),
        },
        "providers": providers,
        "storage": data_dir.join("saves.db").display().to_string(),
    })
}

fn normalize_models(value: Option<&Value>) -> String {
    let mut output = Vec::new();
    if let Some(Value::Array(items)) = value {
        for item in items {
            match item {
                Value::String(id) => output.push(json!({ "id": id })),
                Value::Object(map) => {
                    let id = map.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    if id.is_empty() {
                        continue;
                    }
                    let context = ["contextWindow", "contextLength", "context_length", "maxInputTokens"]
                        .iter()
                        .find_map(|key| map.get(*key).and_then(Value::as_u64));
                    let output_tokens = ["maxOutput", "max_output_tokens", "maxOutputTokens"]
                        .iter()
                        .find_map(|key| map.get(*key).and_then(Value::as_i64));
                    let mut entry = serde_json::Map::new();
                    entry.insert("id".to_string(), json!(id));
                    if let Some(value) = context {
                        entry.insert("contextWindow".to_string(), json!(value));
                    }
                    if let Some(value) = output_tokens {
                        entry.insert("maxOutput".to_string(), json!(value));
                    }
                    output.push(Value::Object(entry));
                }
                _ => {}
            }
        }
    }
    serde_json::to_string(&output).unwrap_or_else(|_| "[]".to_string())
}

fn save_settings(data_dir: &Path, patch: &Value) -> Result<(), String> {
    let Some(conn) = open_readwrite(&data_dir.join("saves.db")) else {
        return Err("配置库不可用（saves.db 打不开）".to_string());
    };
    ensure_provider_table(&conn);
    let now = chrono_now();
    let fields = [
        ("llm.baseUrl", patch.get("baseUrl")),
        ("llm.model", patch.get("model")),
        ("llm.apiKeyEnv", patch.get("apiKeyEnv")),
    ];
    for (key, value) in fields {
        let Some(Value::String(text)) = value else { continue; };
        conn.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![key, text.trim(), now],
        )
        .map_err(|error| error.to_string())?;
    }

    if let Some(Value::Array(providers)) = patch.get("providers") {
        conn.execute("DELETE FROM llm_providers", [])
            .map_err(|error| error.to_string())?;
        for provider in providers {
            let Some(Value::Object(map)) = Some(provider) else { continue };
            let name = map.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let display = map.get("displayName").and_then(Value::as_str).unwrap_or(name);
            let base_url = map.get("baseURL").and_then(Value::as_str).unwrap_or("").trim();
            let api_key_env = map.get("apiKeyEnv").and_then(Value::as_str).unwrap_or("").trim();
            let models = normalize_models(map.get("models"));
            conn.execute(
                "INSERT INTO llm_providers (name, display_name, base_url, api_key_env, models, imported_at)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT(name) DO UPDATE SET
                   display_name = excluded.display_name,
                   base_url = excluded.base_url,
                   api_key_env = excluded.api_key_env,
                   models = excluded.models,
                   imported_at = excluded.imported_at",
                rusqlite::params![name, display, base_url, api_key_env, models, chrono::Local::now().to_rfc3339()],
            )
            .map_err(|error| error.to_string())?;
        }
    }

    if let Some(Value::Object(active)) = patch.get("active") {
        let provider = active.get("provider").and_then(Value::as_str).unwrap_or("").trim();
        let model = active.get("model").and_then(Value::as_str).unwrap_or("").trim();
        if !provider.is_empty() {
            conn.execute(
                "INSERT INTO app_settings (key, value, updated_at) VALUES ('llm.provider', ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                rusqlite::params![provider, now],
            )
            .ok();
        }
        if !model.is_empty() {
            conn.execute(
                "INSERT INTO app_settings (key, value, updated_at) VALUES ('llm.model', ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                rusqlite::params![model, now],
            )
            .ok();
        }
        let mut base_url = String::new();
        let mut api_key_env = String::new();
        if let Some(Value::Array(providers)) = patch.get("providers") {
            if let Some(Value::Object(found)) = providers
                .iter()
                .find(|item| item.get("name").and_then(Value::as_str) == Some(provider))
            {
                base_url = found.get("baseURL").and_then(Value::as_str).unwrap_or("").to_string();
                api_key_env = found.get("apiKeyEnv").and_then(Value::as_str).unwrap_or("").to_string();
            }
        }
        if base_url.trim().is_empty() || api_key_env.trim().is_empty() {
            if let Ok((db_base, db_env)) = conn.query_row(
                "SELECT base_url, COALESCE(api_key_env, '') FROM llm_providers WHERE name = ?",
                [provider],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            ) {
                if base_url.trim().is_empty() {
                    base_url = db_base;
                }
                if api_key_env.trim().is_empty() {
                    api_key_env = db_env;
                }
            }
        }
        for (key, value) in [("llm.baseUrl", base_url), ("llm.apiKeyEnv", api_key_env)] {
            if value.trim().is_empty() {
                continue;
            }
            conn.execute(
                "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                rusqlite::params![key, value, now],
            )
            .ok();
        }
    }
    Ok(())
}

/// 只用于 updated_at 的可读时间，不引入 chrono 依赖
fn chrono_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{secs}")
}

fn save_ai_state(data_dir: &Path, slug: &str, status: &str, text: &str) {
    let Some(conn) = open_readwrite(&data_dir.join("saves.db")) else { return; };
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_settings (key TEXT PRIMARY KEY, value TEXT, updated_at TEXT);",
    );
    let key = format!("scenario.ai.{slug}");
    let value = json!({
        "status": status,
        "text": text,
        "updatedAt": chrono::Local::now().to_rfc3339(),
    })
    .to_string();
    let _ = conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![key, value, chrono::Local::now().to_rfc3339()],
    );
}

fn read_ai_state(data_dir: &Path, slug: &str) -> Option<Value> {
    let conn = open_readonly(&data_dir.join("saves.db"))?;
    let text: String = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?",
            [format!("scenario.ai.{slug}")],
            |row| row.get(0),
        )
        .ok()?;
    serde_json::from_str(&text).ok()
}

fn read_scenarios(data_dir: &Path) -> Vec<Value> {
    let Some(conn) = open_readonly(&data_dir.join("scenarios.db")) else {
        return Vec::new();
    };
    let Ok(mut statement) = conn.prepare(
        "SELECT slug, title, scene_count, ref_count, chars, COALESCE(source, '') FROM scenarios ORDER BY title",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2).unwrap_or(0),
            row.get::<_, i64>(3).unwrap_or(0),
            row.get::<_, i64>(4).unwrap_or(0),
            row.get::<_, String>(5).unwrap_or_default(),
        ))
    });
    let Ok(rows) = rows else { return Vec::new(); };
    rows.filter_map(Result::ok)
        .map(|(slug, title, scenes, references, chars, source)| {
            let ai = read_ai_state(data_dir, &slug);
            json!({
                "slug": slug,
                "title": title,
                "file": data_dir.join("scenarios").join(format!("{slug}.md")).display().to_string(),
                "scenes": scenes,
                "references": references,
                "chars": chars,
                "source": source,
                "ai": ai,
            })
        })
        .collect()
}

fn read_campaigns(data_dir: &Path) -> Vec<Value> {
    let Some(conn) = open_readonly(&data_dir.join("saves.db")) else {
        return Vec::new();
    };
    let Ok(mut statement) = conn.prepare(
        "SELECT id, title, owner, scenario_id, scene_index, scene_count, updated_at, status, ending, state
         FROM campaigns ORDER BY updated_at DESC",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new(); };
    rows.filter_map(Result::ok)
        .map(|(id, title, owner, scenario_id, scene_index, scene_count, updated_at, status, ending, state)| {
            let character_count = state
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|value| value.get("characters").and_then(|item| item.as_object()).map(|map| map.len()))
                .unwrap_or(0);
            json!({
                "id": id,
                "title": title,
                "owner": owner.unwrap_or_default(),
                "scenarioId": scenario_id.unwrap_or_default(),
                "sceneIndex": scene_index.unwrap_or(0),
                "sceneCount": scene_count.unwrap_or(0),
                "updatedAt": updated_at.unwrap_or_default(),
                "characterCount": character_count,
                "status": if status.as_deref() == Some("finished") { "finished" } else { "active" },
                "ending": ending.unwrap_or_default(),
            })
        })
        .collect()
}

fn json_response(value: Value) -> Response {
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], Json(value)).into_response()
}

async fn overview(State(state): State<AppState>) -> Response {
    let scenarios = read_scenarios(&state.data_dir);
    let campaigns = read_campaigns(&state.data_dir);
    let scenes: i64 = scenarios
        .iter()
        .map(|item| item.get("scenes").and_then(Value::as_i64).unwrap_or(0))
        .sum();
    let resolved = resolve_llm(&state.data_dir);
    let ai_available = resolved.is_some();
    let config = public_config(&state.data_dir);
    let llm = &config["llm"];
    let model = resolved.map(|item| json!({ "provider": item.provider, "model": item.model }));
    let model_pending = model.is_none()
        && llm.get("baseUrl").and_then(Value::as_str).unwrap_or("") != ""
        && llm.get("model").and_then(Value::as_str).unwrap_or("") != "";
    json_response(json!({
        "dataDir": state.data_dir.display().to_string(),
        "model": model,
        "modelPending": model_pending,
        "modelKeyEnv": llm.get("apiKeyEnv").cloned().unwrap_or(json!("")),
        "aiAvailable": ai_available,
        "scenarios": scenarios,
        "campaigns": campaigns,
        "counts": {
            "scenarios": scenarios.len(),
            "scenes": scenes,
            "campaigns": campaigns.len(),
        },
    }))
}

async fn scenarios(State(state): State<AppState>) -> Response {
    json_response(json!({ "scenarios": read_scenarios(&state.data_dir) }))
}

async fn campaigns(State(state): State<AppState>) -> Response {
    json_response(json!({ "campaigns": read_campaigns(&state.data_dir) }))
}

async fn config_get(State(state): State<AppState>) -> Response {
    let mut config = public_config(&state.data_dir);
    config["envNames"] = json!({
        "baseUrl": "TRPG_LLM_BASE_URL",
        "apiKey": "TRPG_LLM_API_KEY",
        "model": "TRPG_LLM_MODEL",
    });
    json_response(config)
}

async fn config_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if let Err(error) = save_settings(&state.data_dir, &body) {
        return (StatusCode::INTERNAL_SERVER_ERROR, json_response(json!({ "error": error }))).into_response();
    }
    let config = public_config(&state.data_dir);
    let usable = resolve_llm(&state.data_dir).is_some();
    let mut response = config;
    response["ok"] = json!(true);
    response["usable"] = json!(usable);
    json_response(response)
}

async fn config_test(State(state): State<AppState>) -> Response {
    let Some(resolved) = resolve_llm(&state.data_dir) else {
        return (
            StatusCode::BAD_REQUEST,
            json_response(json!({ "error": "还没有可用的模型配置（baseURL / key / model 缺一）" })),
        )
            .into_response();
    };
    let target = format!("{}/models", resolved.base_url.trim_end_matches('/'));
    match state
        .http
        .get(&target)
        .header(header::AUTHORIZATION, format!("Bearer {}", resolved.api_key))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(reply) => {
            let status = reply.status().as_u16();
            let body: Value = reply.json().await.unwrap_or(json!({}));
            let models: Vec<String> = body
                .get("data")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
                        .take(50)
                        .collect()
                })
                .unwrap_or_default();
            json_response(json!({
                "ok": status >= 200 && status < 300,
                "status": status,
                "model": resolved.model,
                "models": models,
            }))
        }
        Err(error) => json_response(json!({ "ok": false, "error": error.to_string() })),
    }
}

fn normalize_message(mut message: Value) -> Value {
    let text = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    message["content"] = json!(text);
    message
}

const CHAT_SUMMARY_INSTRUCTION: &str = r#"你是跑团会话的压缩引擎。把上面的对话压缩成结构化检查点，供 KP 继续主持，不要遗漏玩家状态与剧情进度。只输出 Markdown：
## 当前剧本与进度
## 玩家角色与状态
## 重要线索与 NPC
## 玩家最近意图
## 未完成事项
## 下一步

空小节写「（无）」。"#;

fn channel_of(session_id: &str) -> String {
    let head = session_id.split(':').next().unwrap_or("");
    match head {
        "tg" => "telegram".to_string(),
        "qq" => "qq".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "web".to_string(),
    }
}

fn session_title(session_id: &str, when: DateTime<Local>) -> String {
    let channel = channel_of(session_id);
    let label = session_id.splitn(2, ':').nth(1).unwrap_or(session_id);
    format!("{channel}:{label} · {}", when.format("%Y-%m-%d %H:%M"))
}

fn append_turn(
    data_dir: &Path,
    session_id: &str,
    channel: &str,
    user_text: &str,
    reply_text: &str,
    tool_calls: &Value,
    duration_ms: i64,
) -> Result<(), String> {
    let Some(conn) = open_readwrite(&data_dir.join("saves.db")) else {
        return Err("配置库不可用（saves.db 打不开）".to_string());
    };
    let now = Local::now();
    let seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_turns WHERE session_id = ?",
            [session_id],
            |row| row.get(0),
        )
        .unwrap_or(1);
    conn.execute(
        "INSERT OR REPLACE INTO chat_turns (session_id, seq, at, channel, user_text, reply_text, tool_calls, duration_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            session_id,
            seq,
            now.to_rfc3339(),
            channel,
            user_text,
            reply_text,
            serde_json::to_string(tool_calls).unwrap_or_else(|_| "[]".to_string()),
            duration_ms
        ],
    )
    .map_err(|error| error.to_string())?;

    // 首轮写入会话标题（与 Node 版一致：通道:id · 本地时间）
    let title_key = format!("chat.{session_id}.title");
    let existing: Option<String> = conn
        .query_row("SELECT value FROM app_settings WHERE key = ?", [&title_key], |row| row.get(0))
        .ok();
    if existing.unwrap_or_default().is_empty() {
        conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
            rusqlite::params![title_key, session_title(session_id, now), now.to_rfc3339()],
        )
        .ok();
    }
    Ok(())
}

fn read_turns(data_dir: &Path, session_id: &str, limit: i64) -> Vec<Value> {
    let Some(conn) = open_readonly(&data_dir.join("saves.db")) else {
        return Vec::new();
    };
    let Ok(mut statement) = conn.prepare(
        "SELECT seq, at, user_text, reply_text, tool_calls, duration_ms
         FROM chat_turns WHERE session_id = ? ORDER BY seq DESC LIMIT ?",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map(rusqlite::params![session_id, limit], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<i64>>(5)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new(); };
    let mut items: Vec<Value> = rows
        .filter_map(Result::ok)
        .map(|(seq, at, user_text, reply_text, tool_calls, duration_ms)| {
            json!({
                "seq": seq,
                "at": at.unwrap_or_default(),
                "userText": user_text.unwrap_or_default(),
                "replyText": reply_text.unwrap_or_default(),
                "toolCalls": tool_calls
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .unwrap_or(json!([])),
                "durationMs": duration_ms.unwrap_or(0),
            })
        })
        .collect();
    items.reverse();
    items
}

fn list_sessions(data_dir: &Path) -> Vec<Value> {
    let Some(conn) = open_readonly(&data_dir.join("saves.db")) else {
        return Vec::new();
    };
    let Ok(mut statement) = conn.prepare(
        "SELECT session_id, COUNT(*) AS count, MAX(at) AS last_at
         FROM chat_turns GROUP BY session_id ORDER BY last_at DESC",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new(); };
    rows.filter_map(Result::ok)
        .map(|(session_id, count, last_at)| {
            let title: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = ?",
                    [format!("chat.{session_id}.title")],
                    |row| row.get(0),
                )
                .ok();
            json!({
                "sessionId": session_id,
                "turns": count,
                "lastAt": last_at.unwrap_or_default(),
                "title": title.unwrap_or_default(),
            })
        })
        .collect()
}

fn scenario_detail(data_dir: &Path, slug: &str) -> Option<Value> {
    scenario_io::migrate_link_columns(data_dir).ok();
    let conn = open_readonly(&data_dir.join("scenarios.db"))?;
    let (id, title, summary, source): (i64, String, String, String) = conn
        .query_row(
            "SELECT id, title, COALESCE(summary, ''), COALESCE(source, '') FROM scenarios WHERE slug = ?",
            [slug],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .ok()?;
    let mut scenes_statement = conn
        .prepare("SELECT ordinal, title, COALESCE(summary, ''), COALESCE(kind, 'scene'), COALESCE(role, 'main'), COALESCE(body, ''), COALESCE(chars, length(COALESCE(body, ''))) FROM scenes WHERE scenario_id = ? ORDER BY ordinal")
        .ok()?;
    let scenes: Vec<Value> = scenes_statement
        .query_map([id], |row| {
            Ok(json!({
                "ordinal": row.get::<_, i64>(0)?,
                "title": row.get::<_, String>(1)?,
                "summary": row.get::<_, String>(2)?,
                "kind": row.get::<_, String>(3)?,
                "role": row.get::<_, String>(4)?,
                "body": row.get::<_, String>(5)?,
                "chars": row.get::<_, i64>(6)?,
            }))
        })
        .ok()?
        .filter_map(Result::ok)
        .collect();
    let mut refs_statement = conn
        .prepare("SELECT ordinal, title, COALESCE(kind, 'appendix'), COALESCE(body, ''), COALESCE(chars, length(COALESCE(body, ''))) FROM scenario_refs WHERE scenario_id = ? ORDER BY ordinal")
        .ok()?;
    let references: Vec<Value> = refs_statement
        .query_map([id], |row| {
            Ok(json!({
                "ordinal": row.get::<_, i64>(0)?,
                "title": row.get::<_, String>(1)?,
                "kind": row.get::<_, String>(2)?,
                "body": row.get::<_, String>(3)?,
                "chars": row.get::<_, i64>(4)?,
            }))
        })
        .ok()?
        .filter_map(Result::ok)
        .collect();
    let mut links_statement = conn
        .prepare("SELECT from_ordinal, to_ordinal, COALESCE(label, ''), COALESCE(condition, ''), COALESCE(to_title, ''), COALESCE(to_hint, ''), COALESCE(to_kind, 'scene'), COALESCE(to_ref, ''), COALESCE(to_ref_ordinal, -1) FROM scene_links WHERE scenario_id = ? ORDER BY from_ordinal")
        .ok()?;
    let links: Vec<Value> = links_statement
        .query_map([id], |row| {
            Ok(json!({
                "from_ordinal": row.get::<_, i64>(0)?,
                "to_ordinal": row.get::<_, Option<i64>>(1)?,
                "label": row.get::<_, String>(2)?,
                "condition": row.get::<_, String>(3)?,
                "to_title": row.get::<_, String>(4)?,
                "to_hint": row.get::<_, String>(5)?,
                "to_kind": row.get::<_, String>(6)?,
                "to_ref": row.get::<_, String>(7)?,
                "to_ref_ordinal": row.get::<_, i64>(8)?,
            }))
        })
        .ok()?
        .filter_map(Result::ok)
        .collect();
    Some(json!({
        "slug": slug,
        "title": title,
        "summary": summary,
        "source": source,
        "scenes": scenes,
        "references": references,
        "links": links,
        "ai": read_ai_state(data_dir, slug),
    }))
}

fn campaign_state(data_dir: &Path, id: &str) -> Option<Value> {
    let conn = open_readonly(&data_dir.join("saves.db"))?;
    let text: String = conn
        .query_row("SELECT state FROM campaigns WHERE id = ?", [id], |row| row.get(0))
        .ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

struct LlmFailure {
    code: &'static str,
    message: String,
}

impl LlmFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        LlmFailure { code, message: message.into() }
    }
}

fn limit_rejected(body: &str) -> bool {
    let lower = body.to_lowercase();
    [
        "max_tokens",
        "max_completion_tokens",
        "maximum context",
        "context length",
        "context window",
        "too many tokens",
        "too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

struct ChatRound {
    text: String,
    calls: Vec<(String, String, String)>,
    finish: Option<String>,
}

async fn request_stream(
    http: &reqwest::Client,
    target: &str,
    api_key: &str,
    payload: &Value,
    sender: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<ChatRound, LlmFailure> {
    let timeout_ms = std::env::var("TRPG_LLM_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(300_000);
    let reply = http
        .post(target)
        .header(header::AUTHORIZATION, format!("Bearer {api_key}"))
        .timeout(Duration::from_millis(timeout_ms))
        .json(payload)
        .send()
        .await
        .map_err(|error| LlmFailure::new("NETWORK", error.to_string()))?;
    if !reply.status().is_success() {
        let status = reply.status().as_u16();
        let text = reply.text().await.unwrap_or_default();
        let message = format!("上游 HTTP {status}：{text}");
        if limit_rejected(&text) {
            return Err(LlmFailure::new("LIMIT_REJECTED", message));
        }
        return Err(LlmFailure::new("HTTP", message));
    }

    let content_type = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();

    // 有的网关忽略 stream:true，直接返回普通 JSON
    if !content_type.contains("text/event-stream") {
        let body: Value = reply
            .json()
            .await
            .map_err(|error| LlmFailure::new("PARSE", format!("模型返回无法解析：{error}")))?;
        let message = body
            .get("choices")
            .and_then(|items| items.get(0))
            .and_then(|choice| choice.get("message"))
            .cloned()
            .unwrap_or(json!({}));
        let mut text_out = String::new();
        if let Some(content) = message.get("content") {
            if let Some(part) = content.as_str() {
                text_out.push_str(part);
            } else if let Some(items) = content.as_array() {
                for item in items {
                    if item.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(part) = item.get("text").and_then(Value::as_str) {
                            text_out.push_str(part);
                        }
                    }
                }
            }
        }
        let calls: Vec<(String, String, String)> = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .enumerate()
                    .map(|(index, call)| {
                        (
                            call.get("id")
                                .and_then(Value::as_str)
                                .filter(|value| !value.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("call_{index}")),
                            call.get("function").and_then(|item| item.get("name")).and_then(Value::as_str).unwrap_or("").to_string(),
                            call.get("function").and_then(|item| item.get("arguments")).and_then(Value::as_str).unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if text_out.is_empty() && calls.is_empty() {
            return Err(LlmFailure::new(
                "EMPTY_RESPONSE",
                "模型返回了空响应（没有内容）",
            ));
        }
        if !text_out.is_empty() {
            let _ = sender
                .send(Ok(Event::default().data(json!({ "type": "text", "text": text_out }).to_string())))
                .await;
        }
        return Ok(ChatRound { text: text_out, calls, finish: None });
    }

    let mut buffer: Vec<u8> = Vec::new();
    let mut text_out = String::new();
    let mut calls: Vec<(String, String, String)> = Vec::new();
    let mut finish: Option<String> = None;
    let mut stream_error: Option<String> = None;
    let mut stream = reply.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break; };
        buffer.extend_from_slice(&chunk);
        loop {
            let Some(position) = buffer.iter().position(|byte| *byte == b'\n') else { break; };
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let text = String::from_utf8_lossy(&line).trim().to_string();
            let Some(data) = text.strip_prefix("data:") else { continue; };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                break;
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else { continue; };
            if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("上游返回错误");
                stream_error = Some(message.to_string());
                continue;
            }
            let Some(choice) = value.get("choices").and_then(|items| items.get(0)) else { continue; };
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    finish = Some(reason.to_string());
                }
            }
            let delta = choice.get("delta").cloned().unwrap_or(json!({}));
            let mut content_text = String::new();
            if let Some(content) = delta.get("content") {
                if let Some(part) = content.as_str() {
                    content_text.push_str(part);
                } else if let Some(items) = content.as_array() {
                    for item in items {
                        if item.get("type").and_then(Value::as_str) == Some("text") {
                            if let Some(part) = item.get("text").and_then(Value::as_str) {
                                content_text.push_str(part);
                            }
                        }
                    }
                }
            }
            if !content_text.is_empty() {
                text_out.push_str(&content_text);
                let _ = sender
                    .send(Ok(Event::default().data(json!({ "type": "text", "text": content_text }).to_string())))
                    .await;
            }
            if let Some(items) = delta.get("tool_calls").and_then(Value::as_array) {
                for item in items {
                    let index = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    while calls.len() <= index {
                        calls.push((String::new(), String::new(), String::new()));
                    }
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        if !id.is_empty() {
                            calls[index].0 = id.to_string();
                        }
                    }
                    if let Some(function) = item.get("function") {
                        if let Some(name) = function.get("name").and_then(Value::as_str) {
                            if !name.is_empty() {
                                calls[index].1 = name.to_string();
                            }
                        }
                        if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                            calls[index].2.push_str(arguments);
                        }
                    }
                }
            }
        }
    }

    if text_out.is_empty() && calls.is_empty() {
        if let Some(message) = stream_error {
            return Err(LlmFailure::new("UPSTREAM_ERROR", format!("上游返回错误：{message}")));
        }
        if finish.as_deref() == Some("length") {
            return Err(LlmFailure::new(
                "OUTPUT_BUDGET",
                "模型输出预算耗尽（finish=length），思考过程占满了 max_tokens",
            ));
        }
        return Err(LlmFailure::new("EMPTY_RESPONSE", format!("模型返回了空响应（finish={} 但没有内容）", finish.as_deref().unwrap_or("unknown"))));
    }
    Ok(ChatRound { text: text_out, calls, finish })
}

async fn chat(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let message = body.get("message").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if message.is_empty() {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "message 不能为空" }))).into_response();
    }
    let Some(resolved) = resolve_llm(&state.data_dir) else {
        return (
            StatusCode::BAD_REQUEST,
            json_response(json!({ "error": "还没有可用的模型配置（baseURL / key / model 缺一）" })),
        )
            .into_response();
    };

    let session_id = body
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "web:default".to_string());
    let channel = body
        .get("channel")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| channel_of(&session_id));
    prompt::ensure_saves_schema(&state.data_dir);
    let system_text = prompt::system_prompt(&state.data_dir);
    let target = format!("{}/chat/completions", resolved.base_url.trim_end_matches('/'));
    let (sender, receiver) = mpsc::channel::<Result<Event, Infallible>>(64);
    let http = state.http.clone();
    let model = resolved.model.clone();
    let api_key = resolved.api_key.clone();
    let llm = resolved.clone();
    let rulebook = state.rulebook.clone();
    let data_dir = state.data_dir.clone();
    let tool_defs = tools::definitions();
    let history = prompt::load_chat_history(&state.data_dir, &session_id)
        .into_iter()
        .map(normalize_message)
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir().map(|path| path.display().to_string()).unwrap_or_default();

    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let mut slog = match session_log::SessionLog::open(&data_dir, &session_id, "trpg", &cwd) {
            Ok(log) => log,
            Err(error) => {
                let _ = sender
                    .send(Ok(Event::default().data(json!({ "type": "error", "message": error }).to_string())))
                    .await;
                return;
            }
        };
        slog.append("user/message", json!({ "text": message.clone() }));
        let mut messages: Vec<Value> = history.clone();
        messages.retain(|item| item.get("role").and_then(Value::as_str) != Some("system"));
        messages.push(json!({ "role": "user", "content": message }));

        let mut reply_text = String::new();
        let mut tool_log: Vec<Value> = Vec::new();

        let limits = model_limits::ModelLimits::new(&data_dir);
        let window = resolved.context_window.unwrap_or_else(extract::default_context_window);
        let mut budget = resolved
            .max_output
            .filter(|value| *value > 0)
            .unwrap_or_else(|| limits.output(&model));
        let mut empty_retries = 0usize;
        let mut limit_retries = 0usize;
        let mut transient_retries = 0usize;
        let mut overflow_retries = 0usize;
        let max_rounds: usize = std::env::var("TRPG_MAX_ROUNDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(12);
        let mut call_cache: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for _round in 0..max_rounds {
            let (threshold, retain) = extract::compact_limits(budget, window);
            let overhead = extract::estimate_tokens(&system_text)
                + extract::estimate_tokens(&serde_json::to_string(&tool_defs).unwrap_or_default());
            let pressure = overhead + extract::messages_tokens(&messages);
            if pressure > threshold {
                match extract::compact_with_summary(
                    &http,
                    &target,
                    &api_key,
                    &model,
                    &system_text,
                    CHAT_SUMMARY_INSTRUCTION,
                    &mut messages,
                    retain,
                )
                .await
                {
                    Ok(saved) => crate::logln!("[chat] 摘要压缩完成：释放约 {saved} tokens（压力 {pressure} / 阈值 {threshold}）"),
                    Err(error) => {
                        crate::logln!("[chat] 摘要压缩失败：{error}；回退到裁剪最早消息");
                        if messages.len() > 6 {
                            let drop = messages.len() / 3;
                            messages.drain(0..drop);
                            while messages.first().and_then(|item| item.get("role")).and_then(Value::as_str) == Some("tool") {
                                messages.remove(0);
                            }
                        }
                    }
                }
            }
            let mut payload_messages: Vec<Value> = Vec::with_capacity(messages.len() + 1);
            payload_messages.push(json!({ "role": "system", "content": system_text }));
            payload_messages.extend(messages.iter().cloned());
            let payload = json!({
                "model": model,
                "messages": payload_messages,
                "stream": true,
                "tools": tool_defs,
                "tool_choice": "auto",
                "max_tokens": budget,
            });
            let round = match request_stream(&http, &target, &api_key, &payload, &sender).await {
                Ok(round) => {
                    empty_retries = 0;
                    round
                }
                Err(failure) => {
                    if failure.code == "LIMIT_REJECTED" && limit_retries < 3 {
                        limit_retries += 1;
                        budget = (budget / 2).max(1024);
                        limits.learn(&model, budget);
                        crate::logln!("[llm] 模型拒绝输出上限，下调到 {budget} 重试");
                        continue;
                    }
                    if failure.code == "OUTPUT_BUDGET" && empty_retries < 2 {
                        empty_retries += 1;
                        budget = (budget * 2).min(262144);
                        crate::logln!("[llm] 输出预算不足，提高到 {budget} 后重试");
                        continue;
                    }
                    if failure.code == "EMPTY_RESPONSE" && empty_retries < 2 {
                        empty_retries += 1;
                        messages.push(json!({ "role": "user", "content": "（系统提示）上一次请求没有返回任何内容。请直接继续主持：按当前剧情回复玩家，需要判定时调用 trpg_roll，不要输出空内容或代码。" }));
                        crate::logln!("[llm] 空响应（第 {empty_retries} 次），提示后重试");
                        continue;
                    }
                    if extract::is_context_overflow(&failure.message) && overflow_retries < 1 {
                        overflow_retries += 1;
                        crate::logln!("[chat] 检测到上下文溢出，强制压缩后重试");
                        match extract::compact_with_summary(
                            &http,
                            &target,
                            &api_key,
                            &model,
                            &system_text,
                            CHAT_SUMMARY_INSTRUCTION,
                            &mut messages,
                            0,
                        )
                        .await
                        {
                            Ok(saved) => {
                                crate::logln!("[chat] 溢出压缩完成：释放约 {saved} tokens");
                                continue;
                            }
                            Err(error) => {
                                crate::logln!("[chat] 溢出压缩失败：{error}");
                                crate::logln!("[chat] 上下文溢出且无法压缩，转入错误处理：{error}");
                            }
                        }
                    }
                    if extract::is_transient_upstream(&failure.message) && transient_retries < 3 {
                        transient_retries += 1;
                        let wait = extract::retry_backoff(transient_retries as u32);
                        crate::logln!("[chat] 上游错误，第 {transient_retries}/3 次重试（{}s 后）：{}", wait / 1000, failure.message);
                        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                        continue;
                    }
                    slog.append("session/error", json!({ "code": failure.code, "message": failure.message.clone() }));
                    slog.append(
                        "turn/end",
                        json!({
                            "channel": channel.clone(),
                            "durationMs": started.elapsed().as_millis() as i64,
                            "toolCount": tool_log.len(),
                        }),
                    );
                    slog.flush();
                    let _ = sender
                        .send(Ok(Event::default().data(json!({ "type": "error", "message": failure.message }).to_string())))
                        .await;
                    return;
                }
            };
            reply_text.push_str(&round.text);

            if round.calls.is_empty() {
                messages.push(json!({ "role": "assistant", "content": round.text }));
                prompt::save_chat_history(&data_dir, &session_id, &messages);
                slog.append(
                    "assistant/message",
                    json!({ "text": reply_text.chars().take(8000).collect::<String>() }),
                );
                slog.append(
                    "turn/end",
                    json!({
                        "channel": channel.clone(),
                        "durationMs": started.elapsed().as_millis() as i64,
                        "toolCount": tool_log.len(),
                    }),
                );
                slog.flush();
                let _ = append_turn(
                    &data_dir,
                    &session_id,
                    &channel,
                    &message,
                    &reply_text,
                    &json!(tool_log),
                    started.elapsed().as_millis() as i64,
                );
                let _ = sender
                    .send(Ok(Event::default().data(
                        json!({ "type": "done", "reason": round.finish, "sessionId": session_id }).to_string(),
                    )))
                    .await;
                return;
            }

            let mut call_values = Vec::new();
            let mut tool_messages = Vec::new();
            for (id, name, arguments) in &round.calls {
                let call_id = if id.is_empty() { format!("call_{}", name) } else { id.clone() };
                call_values.push(json!({
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments },
                }));
                let tool_ctx: tools::ToolContext<'_> = tools::ToolContext {
                    data_dir: &data_dir,
                    rulebook: &rulebook,
                    session_id: &session_id,
                    http: &http,
                    llm: Some(&llm),
                };
                let cacheable = tool_result_cacheable(name, arguments);
        let cache_key = format!("{name}\u{1f}{arguments}");
        let cached = if cacheable { call_cache.get(&cache_key).cloned() } else { None };
        let outcome = match cached.clone() {
            Some(previous) => Ok(format!(
                "（本次对话已用相同参数调用过 {name}，结果同上，未重复执行）\n{previous}"
            )),
            None => tools::execute(name, arguments, &tool_ctx).await,
        };
        let (content, is_error) = match outcome {
            Ok(text) => (text, false),
            Err(error) => (format!("工具执行失败：{error}"), true),
        };
        if cacheable && cached.is_none() && !is_error {
            call_cache.insert(cache_key, content.clone());
        }
                let result = clip_tool_result(&content);
                slog.append(
                    "tool/call",
                    json!({ "tool": name, "id": call_id, "arguments": arguments }),
                );
                slog.append(
                    "tool/result",
                    json!({
                        "tool": name,
                        "id": call_id,
                        "text": result.chars().take(40000).collect::<String>(),
                        "chars": result.chars().count(),
                    }),
                );
                tool_log.push(json!({ "name": name, "arguments": arguments, "result": result }));
                let _ = sender
                    .send(Ok(Event::default().data(json!({
                        "type": "tool",
                        "name": name,
                        "arguments": arguments,
                        "result": result,
                        "error": is_error,
                    }).to_string())))
                    .await;
                tool_messages.push(json!({ "role": "tool", "tool_call_id": call_id, "content": result }));
            }

            messages.push(json!({
                "role": "assistant",
                "content": round.text,
                "tool_calls": call_values,
            }));
            messages.extend(tool_messages);
        }

        prompt::save_chat_history(&data_dir, &session_id, &messages);
        slog.append(
            "assistant/message",
            json!({ "text": reply_text.chars().take(8000).collect::<String>() }),
        );
        slog.append(
            "turn/end",
            json!({
                "channel": channel.clone(),
                "durationMs": started.elapsed().as_millis() as i64,
                "toolCount": tool_log.len(),
            }),
        );
        slog.flush();
        let _ = append_turn(
            &data_dir,
            &session_id,
            &channel,
            &message,
            &reply_text,
            &json!(tool_log),
            started.elapsed().as_millis() as i64,
        );
        let _ = sender
            .send(Ok(Event::default().data(
                json!({ "type": "done", "reason": "max_rounds", "sessionId": session_id }).to_string(),
            )))
            .await;
    });

    Sse::new(ReceiverStream::new(receiver))
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn sessions_get(State(state): State<AppState>) -> Response {
    json_response(json!({ "sessions": list_sessions(&state.data_dir) }))
}

async fn session_get(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let session_id = params.get("session").cloned().unwrap_or_default();
    let limit: i64 = params.get("limit").and_then(|value| value.parse().ok()).unwrap_or(200);
    json_response(json!({ "sessionId": session_id, "turns": read_turns(&state.data_dir, &session_id, limit) }))
}

async fn scenario_get(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let slug = params.get("slug").cloned().unwrap_or_default();
    match scenario_detail(&state.data_dir, &slug) {
        Some(detail) => json_response(detail),
        None => (StatusCode::NOT_FOUND, json_response(json!({ "error": format!("剧本不存在：{slug}") }))).into_response(),
    }
}

async fn campaign_get(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let id = params.get("id").cloned().unwrap_or_default();
    match campaign_state(&state.data_dir, &id) {
        Some(state_value) => json_response(state_value),
        None => (StatusCode::NOT_FOUND, json_response(json!({ "error": format!("战役不存在：{id}") }))).into_response(),
    }
}

async fn logs_get(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let id = params.get("id").cloned().unwrap_or_default();
    match campaign_state(&state.data_dir, &id) {
        Some(state_value) => {
            let log = state_value
                .get("log")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let start = log.len().saturating_sub(200);
            json_response(json!({ "id": id, "log": &log[start..] }))
        }
        None => (StatusCode::NOT_FOUND, json_response(json!({ "error": format!("战役不存在：{id}") }))).into_response(),
    }
}

async fn sessions_logs(State(state): State<AppState>) -> Response {
    json_response(json!({ "logs": session_log::list(&state.data_dir) }))
}

async fn session_log_get(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let session = params.get("session").cloned().unwrap_or_default();
    let limit: usize = params
        .get("limit")
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let content = session_log::read(&state.data_dir, &session);
    let start = content.events.len().saturating_sub(limit);
    json_response(json!({
        "sessionId": session,
        "file": content.file.display().to_string(),
        "header": content.header,
        "truncated": content.truncated,
        "events": &content.events[start..],
    }))
}

async fn panel(State(state): State<AppState>) -> Response {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(path) = std::env::var("TRPG_WEB") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|path| path.parent().map(|parent| parent.to_path_buf())) {
        candidates.push(dir.join("web").join("index.html"));
        candidates.push(dir.join("resources").join("web").join("index.html"));
    }
    candidates.push(state.data_dir.join("web").join("index.html"));
    for path in candidates {
        if let Ok(html) = std::fs::read_to_string(&path) {
            return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
        }
    }
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../resources/web/index.html"),
    )
        .into_response()
}

async fn health() -> Response {
    json_response(json!({ "ok": true, "runtime": "rust" }))
}

fn tool_result_cacheable(name: &str, arguments: &str) -> bool {
    let args: Value = serde_json::from_str(arguments).unwrap_or(json!({}));
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    match name {
        "trpg_scene" => matches!(op, "outline" | "read" | "peek" | "refs" | "ref" | "search"),
        "trpg_state" => op == "read",
        "trpg_begin" => op == "list",
        "trpg_rule" | "trpg_lookup" | "trpg_weapon" | "trpg_spell" | "trpg_handout" => true,
        "trpg_table" => op != "roll",
        _ => false,
    }
}

fn clip_tool_result(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 12000 {
        return text.to_string();
    }
    format!(
        "{}\n…（本条结果共 {} 字，已截断；需要细节请用 trpg_rule/trpg_scene 精确定位）",
        chars[..12000].iter().collect::<String>(),
        chars.len()
    )
}

async fn scenario_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let title = body.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let markdown = body.get("markdown").and_then(Value::as_str).unwrap_or("");
    if title.is_empty() || markdown.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "需要 title 与 markdown" }))).into_response();
    }
    let slug_hint = body.get("slug").and_then(Value::as_str).unwrap_or(&title).to_string();
    let pending = body.get("pending").and_then(Value::as_bool).unwrap_or(false);
    if pending {
        return match scenario_io::upsert_pending(&state.data_dir, &slug_hint, &title, markdown) {
            Ok(result) => json_response(json!({
                "ok": true,
                "slug": result.slug,
                "title": title,
                "scenes": 0,
                "references": 0,
                "pending": true,
            })),
            Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, json_response(json!({ "error": error }))).into_response(),
        };
    }
    match scenario_io::upsert_scenario(&state.data_dir, &slug_hint, markdown) {
        Ok(result) => {
            scenario_io::rename_title(&state.data_dir, &result.slug, &title).ok();
            json_response(json!({
            "ok": true,
            "slug": result.slug,
            "title": title,
            "storedTitle": result.title,
            "scenes": result.scenes,
            "references": result.references,
            }))
        }
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, json_response(json!({ "error": error }))).into_response(),
    }
}

async fn scenario_delete(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let slug = params.get("slug").cloned().unwrap_or_default();
    match scenario_io::delete_scenario(&state.data_dir, &slug) {
        Ok(true) => json_response(json!({ "ok": true, "slug": slug })),
        Ok(false) => (StatusCode::NOT_FOUND, json_response(json!({ "error": format!("剧本不存在：{slug}") }))).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, json_response(json!({ "error": error }))).into_response(),
    }
}

async fn campaign_delete(State(state): State<AppState>, Query(params): Query<HashMap<String, String>>) -> Response {
    let id = params.get("id").cloned().unwrap_or_default();
    match scenario_io::delete_campaign(&state.data_dir, &id) {
        Ok(true) => json_response(json!({ "ok": true, "id": id })),
        Ok(false) => (StatusCode::NOT_FOUND, json_response(json!({ "error": format!("战役不存在：{id}") }))).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, json_response(json!({ "error": error }))).into_response(),
    }
}

fn build_telegram_client(config: &Value) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(40));
    let effective = scenario_io::resolve_channel_proxy(config);
    if let Some(proxy) = effective {
        if let Ok(proxy) = reqwest::Proxy::all(&proxy) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build().unwrap_or_default()
}

async fn channels_response(state: &AppState) -> Value {
    let mut list = scenario_io::channels_list(&state.data_dir);
    let telegram_running = state.telegram.lock().await.is_some();
    let qq_running = state.qq.lock().await.is_some();
    if let Some(channels) = list.get_mut("channels").and_then(Value::as_array_mut) {
        for channel in channels {
            match channel.get("name").and_then(Value::as_str) {
                Some("telegram") => channel["running"] = json!(telegram_running),
                Some("qq") => channel["running"] = json!(qq_running),
                _ => {}
            }
        }
    }
    list
}

async fn auto_start_telegram(state: AppState) {
    if !scenario_io::channel_enabled(&state.data_dir, "telegram") {
        return;
    }
    let config = scenario_io::channel_config(&state.data_dir, "telegram");
    let token = config.get("token").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if token.is_empty() {
        scenario_io::set_channel_enabled(&state.data_dir, "telegram", false).ok();
        crate::logln!("[telegram] 标记为已启用但没有 token，已自动关闭启用状态");
        return;
    }
    let allow: Vec<String> = config
        .get("allow")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let require_mention = config.get("requireMention").and_then(Value::as_bool).unwrap_or(true);
    let base = std::env::var("TRPG_TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".to_string());
    let api_client = build_telegram_client(&config);
    let handle = telegram::spawn(
        base,
        telegram::TelegramConfig { token, allow, require_mention },
        state.local_base.clone(),
        (*state.data_dir).clone(),
        api_client,
        state.http.clone(),
    );
    let mut guard = state.telegram.lock().await;
    if let Some(old) = guard.take() {
        old.abort();
    }
    *guard = Some(handle);
    crate::logln!("[telegram] 已按启用状态自动恢复");
}

async fn channels_action(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    if name == "qq" {
        return match action {
            "start" => {
                let config = scenario_io::channel_config(&state.data_dir, "qq");
                let app_id = config.get("appId").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let app_secret = config.get("appSecret").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if app_id.is_empty() || app_secret.is_empty() {
                    return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "QQ 还没有配置 appId / appSecret" }))).into_response();
                }
                let allow: Vec<String> = config
                    .get("allow")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let token_base = std::env::var("TRPG_QQ_TOKEN_BASE").unwrap_or_else(|_| "https://bots.qq.com".to_string());
                let api_base = std::env::var("TRPG_QQ_API_BASE").unwrap_or_else(|_| "https://api.sgroup.qq.com".to_string());
                let gateway = std::env::var("TRPG_QQ_GATEWAY").ok();
                let handle = qq::spawn(
                    qq::QqConfig { app_id, app_secret, allow, token_base, api_base, gateway },
                    state.local_base.clone(),
                    (*state.data_dir).clone(),
                    state.http.clone(),
                );
                let mut guard = state.qq.lock().await;
                if let Some(old) = guard.take() {
                    old.abort();
                }
                *guard = Some(handle);
                json_response(json!({ "ok": true, "running": true }))
            }
            "stop" => {
                let mut guard = state.qq.lock().await;
                if let Some(old) = guard.take() {
                    old.abort();
                }
                json_response(json!({ "ok": true, "running": false }))
            }
            other => (StatusCode::BAD_REQUEST, json_response(json!({ "error": format!("未知的 action：{other}") }))).into_response(),
        };
    }
    if name != "telegram" {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": format!("未知通道：{name}") }))).into_response();
    }
    match action {
        "start" => {
            let config = scenario_io::channel_config(&state.data_dir, "telegram");
            let token = config.get("token").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if token.is_empty() {
                return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "Telegram 还没有配置 token" }))).into_response();
            }
            let allow: Vec<String> = config
                .get("allow")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let require_mention = config.get("requireMention").and_then(Value::as_bool).unwrap_or(true);
            let base = std::env::var("TRPG_TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".to_string());
            let api_client = build_telegram_client(&config);
            let handle = telegram::spawn(
                base,
                telegram::TelegramConfig { token, allow, require_mention },
                state.local_base.clone(),
                (*state.data_dir).clone(),
                api_client,
                state.http.clone(),
            );
            let mut guard = state.telegram.lock().await;
            if let Some(old) = guard.take() {
                old.abort();
            }
            *guard = Some(handle);
            scenario_io::set_channel_enabled(&state.data_dir, "telegram", true).ok();
        }
        "stop" => {
            let mut guard = state.telegram.lock().await;
            if let Some(handle) = guard.take() {
                handle.abort();
            }
            scenario_io::set_channel_enabled(&state.data_dir, "telegram", false).ok();
        }
        _ => {
            return (StatusCode::BAD_REQUEST, json_response(json!({ "error": format!("未知 action：{action}") }))).into_response();
        }
    }
    let mut response = channels_response(&state).await;
    response["ok"] = json!(true);
    json_response(response)
}

async fn channels_get(State(state): State<AppState>) -> Response {
    json_response(channels_response(&state).await)
}

async fn channels_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    if name.is_empty() {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "缺少通道名" }))).into_response();
    }
    let mut patch = serde_json::Map::new();
    for key in ["token", "appId", "appSecret", "proxy", "proxyMode"] {
        if let Some(value) = body.get(key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                patch.insert(key.to_string(), json!(trimmed));
            }
        }
    }
    if let Some(value) = body.get("requireMention").and_then(Value::as_bool) {
        patch.insert("requireMention".to_string(), json!(value));
    }
    if let Some(items) = body.get("allow").and_then(Value::as_array) {
        let list: Vec<String> = items
            .iter()
            .filter_map(|item| item.as_str())
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect();
        patch.insert("allow".to_string(), json!(list));
    } else if let Some(text) = body.get("allowText").and_then(Value::as_str) {
        let list: Vec<String> = text
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect();
        patch.insert("allow".to_string(), json!(list));
    }
    match scenario_io::channel_set(&state.data_dir, name, &Value::Object(patch)) {
        Ok(()) => json_response(json!({ "ok": true, "channels": scenario_io::channels_list(&state.data_dir)["channels"].clone() })),
        Err(error) => (StatusCode::BAD_REQUEST, json_response(json!({ "error": error }))).into_response(),
    }
}

async fn scenario_ai_handler(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some(resolved) = resolve_llm(&state.data_dir) else {
        return (
            StatusCode::BAD_REQUEST,
            json_response(json!({ "error": "还没有可用的模型配置（baseURL / key / model 缺一）" })),
        )
            .into_response();
    };
    let all = body.get("all").and_then(Value::as_bool).unwrap_or(false);
    let slug = body.get("slug").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let slugs: Vec<String> = if all {
        read_scenarios(&state.data_dir)
            .iter()
            .filter_map(|item| item.get("slug").and_then(Value::as_str).map(str::to_string))
            .collect()
    } else if slug.is_empty() {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "需要 slug，或 all=true" }))).into_response();
    } else {
        vec![slug]
    };
    if slugs.is_empty() {
        return (StatusCode::BAD_REQUEST, json_response(json!({ "error": "没有可解析的剧本" }))).into_response();
    }

    let whole_book = body
        .get("mode")
        .and_then(Value::as_str)
        .map(|mode| mode == "whole")
        .unwrap_or_else(|| std::env::var("TRPG_EXTRACT_MODE").map(|mode| mode == "whole").unwrap_or(false));
    let job_id = format!("ai-{}", chrono::Local::now().timestamp_millis());
    let job = json!({
        "id": job_id,
        "status": "running",
        "text": "已提交，后台分幕中",
        "startedAt": chrono::Local::now().to_rfc3339(),
        "slugs": slugs,
        "mode": if whole_book { "whole" } else { "chunk" },
    });
    for item in &slugs {
        save_ai_state(&state.data_dir, item, "running", "已提交，后台分幕中");
    }
    ai_jobs().lock().await.insert(job_id.clone(), job);
    let data_dir = (*state.data_dir).clone();
    let http = state.http.clone();
    let resolved_for_job = resolved.clone();
    let slugs_for_job = slugs.clone();
    let job_id_for_task = job_id.clone();
    tokio::spawn(async move {
        let (ok, text) = run_ai_parse(data_dir, http, resolved_for_job, slugs_for_job, whole_book).await;
        let mut jobs = ai_jobs().lock().await;
        if let Some(entry) = jobs.get_mut(&job_id_for_task) {
            entry["status"] = if ok { json!("done") } else { json!("error") };
            entry["text"] = json!(text);
            entry["finishedAt"] = json!(chrono::Local::now().to_rfc3339());
        }
    });
    json_response(json!({ "ok": true, "jobId": job_id, "text": "已提交，后台分幕中" }))
}

async fn run_ai_parse(
    data_dir: PathBuf,
    http: reqwest::Client,
    resolved: ResolvedLlm,
    slugs: Vec<String>,
    whole_book: bool,
) -> (bool, String) {
    let mut messages: Vec<String> = Vec::new();
    let mut failed = false;
    for current in &slugs {
        let Some(raw) = scenario_io::scenario_raw(&data_dir, current) else {
            failed = true;
            messages.push(format!("{current}：读不到剧本原文"));
            save_ai_state(&data_dir, current, "error", "读不到剧本原文");
            continue;
        };
        let title = read_scenarios(&data_dir)
            .iter()
            .find(|item| item.get("slug").and_then(Value::as_str) == Some(current.as_str()))
            .and_then(|item| item.get("title").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| current.clone());
        let settings = scenario_ai::AiSettings {
            base_url: &resolved.base_url,
            api_key: &resolved.api_key,
            model: &resolved.model,
        };
        let window = resolved.context_window.unwrap_or_else(extract::default_context_window);
        crate::logln!("[ai] 开始分幕：{}（{} 字）", title, raw.chars().count());
        match extract::extract_scenario_with_agent(&http, settings, &raw, &title, window, resolved.max_output, whole_book).await {
            Ok(result) => match scenario_io::upsert_from_agent(
                &data_dir,
                current,
                &title,
                &raw,
                &result.scenes,
                &result.references,
                &result.links,
            ) {
                Ok((scene_count, ref_count, link_count)) => {
                    crate::logln!("[ai] 完成：{} → {} 幕 / {} 参考 / {} 边", current, scene_count, ref_count, link_count);
                    let done_text = format!("{scene_count} 幕 / {ref_count} 段参考 / {link_count} 跳转");
                    save_ai_state(&data_dir, current, "done", &done_text);
                    messages.push(format!("{current}：{done_text}"))
                }
                Err(error) => {
                    crate::logln!("[ai] 写入失败：{}：{error}", current);
                    messages.push(format!("{current}：写入失败 {error}"))
                }
            },
            Err(error) => {
                failed = true;
                save_ai_state(&data_dir, current, "error", &error);
                crate::logln!("[ai] 分幕失败：{}：{error}", current);
                messages.push(format!("{current}：{error}"))
            }
        }
    }
    (!failed, messages.join("\n"))
}

async fn scenario_ai_status(Query(params): Query<HashMap<String, String>>) -> Response {
    let id = params.get("id").cloned().unwrap_or_default();
    let jobs = ai_jobs().lock().await;
    match jobs.get(&id) {
        Some(job) => json_response(job.clone()),
        None => (StatusCode::NOT_FOUND, json_response(json!({ "error": "任务不存在" }))).into_response(),
    }
}

async fn proxy_get() -> Response {
    json_response(json!({ "system": "" }))
}

async fn fallback() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "未实现的路由（第三阶段覆盖只读接口与配置接口）" })))
}

#[cfg(feature = "embedded")]
const RULEBOOK_DB: &[u8] = include_bytes!("../resources/rulebooks/coc7e/rulebook.db");
#[cfg(feature = "embedded")]
const SCENARIOS_DB: &[u8] = include_bytes!("../resources/scenarios/scenarios.db");

/// 首次启动把编译期嵌入的规则库/剧本库播种到数据目录
#[cfg(feature = "embedded")]
fn seed_resources(data_dir: &Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let rulebook = data_dir.join("rulebooks").join("coc7e").join("rulebook.db");
    if !rulebook.is_file() {
        if let Some(parent) = rulebook.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(&rulebook, RULEBOOK_DB) {
            Ok(()) => crate::logln!("[init] 已从 exe 内置资源播种规则库"),
            Err(error) => crate::logln!("[init] 播种规则库失败：{error}"),
        }
    }
    let scenarios = data_dir.join("scenarios.db");
    if !scenarios.is_file() {
        match std::fs::write(&scenarios, SCENARIOS_DB) {
            Ok(()) => crate::logln!("[init] 已从 exe 内置资源播种剧本库"),
            Err(error) => crate::logln!("[init] 播种剧本库失败：{error}"),
        }
    }
    let scenario_rows = open_readonly(&scenarios)
        .and_then(|conn| conn.query_row("SELECT COUNT(*) FROM scenarios", [], |row| row.get::<_, i64>(0)).ok())
        .unwrap_or(0);
    let page_rows = open_readonly(&rulebook)
        .and_then(|conn| conn.query_row("SELECT COUNT(*) FROM pages", [], |row| row.get::<_, i64>(0)).ok())
        .unwrap_or(0);
    if scenario_rows == 0 && page_rows == 0 {
        crate::logln!("[init] 内置资源为空白结构（不含规则书与剧本正文），请自行导入");
    }
}

#[cfg(not(feature = "embedded"))]
fn seed_resources(data_dir: &Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let rulebook = data_dir.join("rulebooks").join("coc7e").join("rulebook.db");
    if !data_dir.join("scenarios.db").is_file() || !rulebook.is_file() {
        crate::logln!("[init] 外置模式不播种：请随包提供 data/scenarios.db 与 data/rulebooks/");
    }
}

fn locate_rulebook(data_dir: &Path) -> PathBuf {
    let mut candidates = vec![data_dir.join("rulebooks").join("coc7e").join("rulebook.db")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("resources").join("rulebooks").join("coc7e").join("rulebook.db"));
            candidates.push(dir.join("rulebooks").join("coc7e").join("rulebook.db"));
        }
    }
    // 开发期（cargo run）从仓库根目录启动时用当前目录找 resources。
    // 不用 option_env!("CARGO_MANIFEST_DIR")：它会把构建机的绝对路径写进发布产物。
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("resources").join("rulebooks").join("coc7e").join("rulebook.db"));
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| data_dir.join("rulebooks").join("coc7e").join("rulebook.db"))
}

fn parse_args() -> (PathBuf, u16, PathBuf) {
    let mut data_dir: Option<PathBuf> = None;
    let mut rulebook: Option<PathBuf> = None;
    let mut port: u16 = 8788;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                if let Some(value) = args.next() {
                    data_dir = Some(PathBuf::from(value));
                }
            }
            "--rulebook" => {
                if let Some(value) = args.next() {
                    rulebook = Some(PathBuf::from(value));
                }
            }
            "--port" => {
                if let Some(value) = args.next() {
                    if let Ok(parsed) = value.parse::<u16>() {
                        port = parsed;
                    }
                }
            }
            other => {
                if let Ok(parsed) = other.parse::<u16>() {
                    port = parsed;
                }
            }
        }
    }
    let default_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("data")))
        .unwrap_or_else(|| PathBuf::from("data"));
    let data_dir = data_dir.unwrap_or(default_dir);
    let rulebook = rulebook.unwrap_or_else(|| {
        let in_data = data_dir.join("rulebooks").join("coc7e").join("rulebook.db");
        if in_data.is_file() {
            return in_data;
        }
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join("rulebooks").join("coc7e").join("rulebook.db")))
            .unwrap_or(in_data)
    });
    (data_dir, port, rulebook)
}


fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tray_mode = args.is_empty()
        || args
            .iter()
            .any(|arg| arg == "--tray" || arg == "--autostart-on" || arg == "--autostart-off");
    #[cfg(windows)]
    if tray_mode {
        tray::run(args);
        return;
    }
    #[cfg(not(windows))]
    let _ = (tray_mode, args);
    run_server();
}

#[tokio::main]
async fn run_server() {
    let (data_dir, port, rulebook_arg) = parse_args();
    init_log(&data_dir);
    seed_resources(&data_dir);
    prompt::ensure_saves_schema(&data_dir);
    let rulebook = if rulebook_arg.is_file() {
        rulebook_arg
    } else {
        locate_rulebook(&data_dir)
    };
    serve(data_dir, port, rulebook).await;
}

/// 托盘模式下在后台线程里跑服务（单进程）
pub(crate) fn spawn_server_thread(port: u16) {
    std::thread::spawn(move || {
        let data_dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join("data")))
            .unwrap_or_else(|| PathBuf::from("data"));
        init_log(&data_dir);
        seed_resources(&data_dir);
        let rulebook = locate_rulebook(&data_dir);
        let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(error) => {
                crate::logln!("无法创建运行时：{error}");
                return;
            }
        };
        runtime.block_on(serve(data_dir, port, rulebook));
    });
}

static INSTANCE_OK: OnceLock<bool> = OnceLock::new();

pub(crate) fn ensure_single_instance(data_dir: &Path) -> bool {
    *INSTANCE_OK.get_or_init(|| {
        #[cfg(windows)]
        unsafe {
            use std::hash::{Hash, Hasher};
            extern "system" {
                fn CreateMutexW(attributes: *const core::ffi::c_void, owner: i32, name: *const u16) -> *mut core::ffi::c_void;
                fn GetLastError() -> u32;
            }
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::fs::canonicalize(data_dir)
                .unwrap_or_else(|_| data_dir.to_path_buf())
                .hash(&mut hasher);
            let name = format!("Global\\TrpgRust-{:x}", hasher.finish());
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            if handle.is_null() {
                return true;
            }
            if GetLastError() == 183 {
                crate::logln!("[init] 已有 trpg-bot 实例在使用该数据目录，本次启动退出");
                return false;
            }
            true
        }
        #[cfg(not(windows))]
        {
            true
        }
    })
}

fn reconcile_pending_ai(data_dir: &Path) {
    for item in read_scenarios(data_dir) {
        if item.get("source").and_then(Value::as_str) != Some("pending") {
            continue;
        }
        let Some(slug) = item.get("slug").and_then(Value::as_str) else { continue };
        let ai = read_ai_state(data_dir, slug);
        let status = ai
            .as_ref()
            .and_then(|value| value.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if status.is_empty() || status == "running" {
            save_ai_state(data_dir, slug, "error", "上次分幕未完成（服务重启或任务中断）");
            crate::logln!("[ai] 已将未完成任务标记为失败：{slug}");
        }
    }
}

async fn serve(data_dir: PathBuf, port: u16, rulebook: PathBuf) {
    if !ensure_single_instance(&data_dir) {
        return;
    }
    reconcile_pending_ai(&data_dir);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    let local_base = format!("http://127.0.0.1:{port}");
    let state = AppState {
        data_dir: Arc::new(data_dir.clone()),
        rulebook: Arc::new(rulebook.clone()),
        http,
        local_base,
        telegram: Arc::new(tokio::sync::Mutex::new(None)),
        qq: Arc::new(tokio::sync::Mutex::new(None)),
    };

    let auto_state = state.clone();
    let app = Router::new()
        .route("/api/overview", get(overview))
        .route("/api/scenarios", get(scenarios))
        .route("/api/campaigns", get(campaigns))
        .route("/api/config", get(config_get).post(config_post))
        .route("/api/config/test", post(config_test))
        .route("/api/chat", post(chat))
        .route("/api/sessions", get(sessions_get))
        .route("/api/session", get(session_get))
    .route("/api/sessions/logs", get(sessions_logs))
    .route("/api/session/log", get(session_log_get))
        .route("/api/scenario", get(scenario_get).post(scenario_post).delete(scenario_delete))
        .route("/api/campaign", get(campaign_get).delete(campaign_delete))
        .route("/api/logs", get(logs_get))
        .route("/", get(panel))
        .route("/index.html", get(panel))
        .route("/api/channels", get(channels_get).post(channels_post))
        .route("/api/channels/action", post(channels_action))
        .route("/api/scenario/ai", post(scenario_ai_handler))
        .route("/api/scenario/ai/status", get(scenario_ai_status))
        .route("/api/proxy", get(proxy_get))
        .route("/api/health", get(health))
        .fallback(fallback)
        .with_state(state)
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024));

    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            crate::logln!("无法监听 {address}：{error}");
            std::process::exit(1);
        }
    };
    crate::logln!("trpg-bot 已启动：http://127.0.0.1:{port}");
    crate::logln!("数据目录：{}", data_dir.display());
    tokio::spawn(async move {
        auto_start_telegram(auto_state).await;
    });
    if let Err(error) = axum::serve(listener, app).await {
        crate::logln!("服务异常：{error}");
    }
}