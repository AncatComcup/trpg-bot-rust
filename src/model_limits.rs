//! 模型能力表：输出上限/上下文窗口（移植 Node `model-limits.mjs`）。
//!
//! 原则：上限来自模型自身能力，不写死在业务代码里。
//!   1. 按已知模型族给保守初值；
//!   2. 服务端拒绝（max_tokens/context 超限）时自动减半并记住；
//!   3. 允许配置覆盖（未来）。
//! 学到/配置的值存 saves.db 的 app_settings（key: model.limits）。

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

pub const DEFAULT_OUTPUT: i64 = 131072;
const KEY: &str = "model.limits";

pub fn guess_output_limit(model_id: &str) -> i64 {
    let id = model_id.to_lowercase();
    let has = |needle: &str| id.contains(needle);

    if has("deepseek-v4") || has("deepseek-v3.2") || has("reasoner") {
        return 65536;
    }
    if (has("deepseek-chat") || has("deepseek-v3")) && !id.contains("v3.") {
        return 8192;
    }
    if has("gpt-5") || has("gpt-4.1") || has("o3") || has("o4") {
        return 65536;
    }
    if has("gpt-4o") || has("gpt-4-turbo") {
        return 16384;
    }
    if has("gpt-4") && !has("gpt-4o") {
        return 8192;
    }
    if has("gpt-3.5") {
        return 4096;
    }
    if has("claude-opus-4") || has("claude-sonnet-4") {
        return 64000;
    }
    if has("claude-3") {
        return 8192;
    }
    if has("gemini-2.5") {
        return 65536;
    }
    if has("gemini-1.5-pro") {
        return 8192;
    }
    if has("qwen3-max") || has("qwen3-plus") || has("qwen-max") || has("qwen-plus") {
        return 32768;
    }
    if has("glm-4") {
        return 8192;
    }
    if has("moonshot") || has("kimi") {
        return 32768;
    }
    DEFAULT_OUTPUT
}

pub struct ModelLimits {
    data_dir: PathBuf,
}

impl ModelLimits {
    pub fn new(data_dir: &Path) -> Self {
        ModelLimits { data_dir: data_dir.to_path_buf() }
    }

    fn read_all(&self) -> Value {
        let Ok(conn) = Connection::open(self.data_dir.join("saves.db")) else {
            return json!({});
        };
        let raw: Option<String> = conn
            .query_row("SELECT value FROM app_settings WHERE key = ?", [KEY], |row| row.get(0))
            .ok();
        match raw {
            Some(text) => serde_json::from_str(&text).unwrap_or(json!({})),
            None => json!({}),
        }
    }

    fn write_all(&self, value: &Value) {
        let Ok(conn) = Connection::open(self.data_dir.join("saves.db")) else {
            return;
        };
        let now = chrono::Local::now().to_rfc3339();
        conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
            rusqlite::params![KEY, serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string()), now],
        )
        .ok();
    }

    pub fn output(&self, model_id: &str) -> i64 {
        let all = self.read_all();
        all.get(model_id)
            .and_then(|item| item.get("output"))
            .and_then(Value::as_i64)
            .unwrap_or_else(|| guess_output_limit(model_id))
    }

    pub fn learn(&self, model_id: &str, output: i64) {
        let mut all = self.read_all();
        let previous = all.get(model_id).cloned().unwrap_or(json!({}));
        let mut entry = previous.as_object().cloned().unwrap_or_default();
        entry.insert("output".to_string(), json!(output.max(1024)));
        entry.insert("updatedAt".to_string(), json!(chrono::Local::now().to_rfc3339()));
        all[model_id] = Value::Object(entry);
        self.write_all(&all);
    }
}
