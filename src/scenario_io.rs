//! 面板写接口的数据层：剧本导入/删除、战役删除、通道配置。
//!
//! 剧本解析逻辑与 Node 版 `src/scenario.js` 的 `parseScenario` 对齐：
//!   - `#` 一级标题是剧本名，`##` 二级标题切小节
//!   - 标题含「（参考）」「（场景）」可强制归类
//!   - 以 背景/设定/人物/规则… 开头的小节默认归为参考
//!   - 全是参考节时整本作为一幕「正片」

use std::fs;
use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub struct ParsedScenario {
    pub title: String,
    pub summary: String,
    pub meta: Value,
    pub scenes: Vec<(String, String)>,
    pub references: Vec<(String, String)>,
}

const REFERENCE_PREFIXES: [&str; 23] = [
    "背景", "设定", "世界观", "世界设定", "简介", "摘要", "概况", "导言", "前言", "使用说明",
    "人物", "角色", "登场人物", "登场角色", "npc", "非玩家角色", "规则", "备团", "线索汇总",
    "线索总表", "真相", "时间线", "地图",
];

/// 形如「（参考）」「[场景]」的强制标记，允许括号内空格
fn has_marker(text: &str, keyword: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let key: Vec<char> = keyword.chars().collect();
    for i in 0..chars.len() {
        if chars[i] != '(' && chars[i] != '（' && chars[i] != '[' {
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && chars[j] == ' ' {
            j += 1;
        }
        if j + key.len() <= chars.len() && chars[j..j + key.len()] == key[..] {
            let mut k = j + key.len();
            while k < chars.len() && chars[k] == ' ' {
                k += 1;
            }
            if k < chars.len() && (chars[k] == ')' || chars[k] == '）' || chars[k] == ']') {
                return true;
            }
        }
    }
    false
}

/// 去掉「（参考）」「（场景）」「[参考]」「[场景]」等强制标记
fn clean_title(title: &str) -> String {
    let chars: Vec<char> = title.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let open = chars[i] == '(' || chars[i] == '（' || chars[i] == '[';
        if open {
            let mut j = i + 1;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let mut matched = None;
            for keyword in ["参考", "场景"] {
                let key: Vec<char> = keyword.chars().collect();
                if j + key.len() <= chars.len() && chars[j..j + key.len()] == key[..] {
                    let mut k = j + key.len();
                    while k < chars.len() && chars[k] == ' ' {
                        k += 1;
                    }
                    if k < chars.len() && (chars[k] == ')' || chars[k] == '）' || chars[k] == ']') {
                        matched = Some(k + 1);
                        break;
                    }
                }
            }
            if let Some(next) = matched {
                i = next;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

fn is_reference_title(raw_title: &str, clean: &str) -> bool {
    if has_marker(raw_title, "场景") {
        return false;
    }
    if has_marker(raw_title, "参考") {
        return true;
    }
    let lower = clean.to_lowercase();
    REFERENCE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

pub fn parse_scenario(markdown: &str, fallback_title: &str) -> Result<ParsedScenario, String> {
    let text = markdown
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_start_matches('\u{feff}')
        .trim()
        .to_string();
    if text.is_empty() {
        return Err("剧本内容为空".to_string());
    }
    let mut text = text;

    // front matter: ---\nkey: value\n---
    let mut meta = serde_json::Map::new();
    if text.starts_with("---\n") {
        if let Some(end) = text[4..].find("\n---") {
            let block = &text[4..4 + end];
            for line in block.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    let key = key.trim();
                    let value = value.trim();
                    if !key.is_empty() && !value.is_empty() {
                        meta.insert(key.to_string(), json!(value));
                    }
                }
            }
            text = text[4 + end + 4..].trim().to_string();
        }
    }

    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut title = meta
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        title = fallback_title.to_string();
    }
    if let Some(index) = lines
        .iter()
        .position(|line| line.starts_with("# ") && line.trim_start_matches("# ").trim() != "")
    {
        title = lines[index].trim_start_matches("# ").trim().to_string();
        lines.remove(index);
    }

    // 按 `## ` 切块，第一块是引子
    let mut blocks: Vec<(String, Vec<String>)> = vec![(String::new(), Vec::new())];
    for line in &lines {
        if line.starts_with("## ") {
            let heading = line.trim_start_matches("## ").trim().to_string();
            blocks.push((heading, Vec::new()));
            continue;
        }
        blocks.last_mut().unwrap().1.push(line.clone());
    }

    let summary = blocks[0].1.join("\n").trim().to_string();
    let mut sections: Vec<(String, String, String)> = Vec::new(); // (raw, clean, body)
    for (raw_title, body_lines) in blocks.iter().skip(1) {
        if raw_title.is_empty() {
            continue;
        }
        let body = body_lines.join("\n").trim().to_string();
        let clean = clean_title(raw_title);
        if body.is_empty() && clean.is_empty() {
            continue;
        }
        sections.push((raw_title.clone(), clean, body));
    }
    if sections.is_empty() {
        sections.push(("开场".to_string(), "开场".to_string(), if summary.is_empty() { text.clone() } else { summary.clone() }));
    }

    let mut references: Vec<(String, String)> = Vec::new();
    let mut scenes: Vec<(String, String)> = Vec::new();
    for (raw_title, clean, body) in &sections {
        if is_reference_title(raw_title, clean) {
            references.push((clean.clone(), body.clone()));
        } else {
            scenes.push((clean.clone(), body.clone()));
        }
    }

    if scenes.is_empty() {
        let merged = sections
            .iter()
            .map(|(_, clean, body)| format!("## {clean}\n{body}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        scenes.push(("正片".to_string(), merged));
        references.clear();
    }

    Ok(ParsedScenario {
        title,
        summary,
        meta: Value::Object(meta),
        scenes,
        references,
    })
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    for ch in input.trim().chars() {
        if ch.is_alphanumeric() || ch as u32 > 0x2e80 || ch == '-' || ch == '_' {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    let taken: String = trimmed.chars().take(60).collect();
    if taken.is_empty() { "trpg".to_string() } else { taken }
}

pub struct UpsertResult {
    pub slug: String,
    pub title: String,
    pub scenes: usize,
    pub references: usize,
}

pub fn upsert_scenario(data_dir: &Path, slug_hint: &str, markdown: &str) -> Result<UpsertResult, String> {
    let parsed = parse_scenario(markdown, "未命名剧本")?;
    let base = slugify(if slug_hint.trim().is_empty() { &parsed.title } else { slug_hint });
    let dir = data_dir.join("scenarios");
    fs::create_dir_all(&dir).map_err(|error| format!("创建剧本目录失败：{error}"))?;
    let mut slug = base.clone();
    let mut counter = 2;
    while dir.join(format!("{slug}.md")).exists() {
        slug = format!("{base}-{counter}");
        counter += 1;
    }
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    fs::write(dir.join(format!("{slug}.md")), &normalized).map_err(|error| format!("写剧本文件失败：{error}"))?;

    let conn = Connection::open(data_dir.join("scenarios.db"))
        .map_err(|error| format!("打开剧本库失败：{error}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scenarios (
            id INTEGER PRIMARY KEY,
            slug TEXT UNIQUE NOT NULL,
            title TEXT NOT NULL,
            summary TEXT,
            meta TEXT,
            raw TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            scene_count INTEGER NOT NULL DEFAULT 0,
            ref_count INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS scenes (
            scenario_id INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            page_start INTEGER,
            page_end INTEGER,
            summary TEXT,
            kind TEXT DEFAULT 'scene',
            tags TEXT,
            role TEXT DEFAULT 'main'
        );
        CREATE TABLE IF NOT EXISTS scenario_refs (
            scenario_id INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            kind TEXT
        );
        CREATE TABLE IF NOT EXISTS scene_links (
            scenario_id INTEGER NOT NULL,
            from_ordinal INTEGER NOT NULL,
            to_ordinal INTEGER NOT NULL,
            label TEXT,
            condition TEXT,
            source TEXT,
            to_title TEXT,
            to_hint TEXT
        );",
    )
    .map_err(|error| format!("初始化剧本库失败：{error}"))?;
    let now = chrono::Local::now().to_rfc3339();
    let chars = normalized.chars().count() as i64;
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM scenarios WHERE slug = ?", [&slug], |row| row.get(0))
        .ok();
    let id = match existing {
        Some(id) => {
            let summary = resolve_summary(&conn, id, &parsed.summary);
            conn.execute(
                "UPDATE scenarios SET title = ?, summary = ?, meta = ?, raw = ?, chars = ?, scene_count = ?, ref_count = ?, updated_at = ? WHERE id = ?",
                params![
                    parsed.title,
                    summary,
                    serde_json::to_string(&parsed.meta).unwrap_or_else(|_| "{}".to_string()),
                    normalized,
                    chars,
                    parsed.scenes.len() as i64,
                    parsed.references.len() as i64,
                    now,
                    id
                ],
            )
            .map_err(|error| error.to_string())?;
            conn.execute("DELETE FROM scenes WHERE scenario_id = ?", [id]).ok();
            conn.execute("DELETE FROM scenario_refs WHERE scenario_id = ?", [id]).ok();
            id
        }
        None => {
            conn.execute(
                "INSERT INTO scenarios (slug, title, summary, meta, raw, chars, scene_count, ref_count, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    slug,
                    parsed.title,
                    parsed.summary,
                    serde_json::to_string(&parsed.meta).unwrap_or_else(|_| "{}".to_string()),
                    normalized,
                    chars,
                    parsed.scenes.len() as i64,
                    parsed.references.len() as i64,
                    now
                ],
            )
            .map_err(|error| error.to_string())?;
            conn.last_insert_rowid()
        }
    };

    for (index, (title, body)) in parsed.scenes.iter().enumerate() {
        conn.execute(
            "INSERT INTO scenes (scenario_id, ordinal, title, body, chars) VALUES (?, ?, ?, ?, ?)",
            params![id, index as i64, title, body, body.chars().count() as i64],
        )
        .map_err(|error| error.to_string())?;
    }
    for (index, (title, body)) in parsed.references.iter().enumerate() {
        conn.execute(
            "INSERT INTO scenario_refs (scenario_id, ordinal, title, body, chars) VALUES (?, ?, ?, ?, ?)",
            params![id, index as i64, title, body, body.chars().count() as i64],
        )
        .map_err(|error| error.to_string())?;
    }

    Ok(UpsertResult {
        slug,
        title: parsed.title,
        scenes: parsed.scenes.len(),
        references: parsed.references.len(),
    })
}

pub fn delete_scenario(data_dir: &Path, slug: &str) -> Result<bool, String> {
    let name = slug.trim();
    if name.is_empty() {
        return Err("缺少 slug".to_string());
    }
    let file = data_dir.join("scenarios").join(format!("{name}.md"));
    let had_file = file.exists();
    if had_file {
        fs::remove_file(&file).map_err(|error| format!("删除剧本文件失败：{error}"))?;
    }
    let Ok(conn) = Connection::open(data_dir.join("scenarios.db")) else {
        return Ok(had_file);
    };
    let id: Option<i64> = conn
        .query_row("SELECT id FROM scenarios WHERE slug = ?", [name], |row| row.get(0))
        .ok();
    if let Some(id) = id {
        conn.execute("DELETE FROM scenes WHERE scenario_id = ?", [id]).ok();
        conn.execute("DELETE FROM scenario_refs WHERE scenario_id = ?", [id]).ok();
        conn.execute("DELETE FROM scene_links WHERE scenario_id = ?", [id]).ok();
        conn.execute("DELETE FROM scenario_blocks WHERE scenario_id = ?", [id]).ok();
        conn.execute("DELETE FROM scenarios WHERE id = ?", [id]).ok();
    }
    Ok(had_file || id.is_some())
}

pub fn delete_campaign(data_dir: &Path, id: &str) -> Result<bool, String> {
    let name = id.trim();
    if name.is_empty() {
        return Err("缺少 id".to_string());
    }
    let conn = Connection::open(data_dir.join("saves.db")).map_err(|error| format!("打开存档库失败：{error}"))?;
    let removed = conn
        .execute("DELETE FROM campaigns WHERE id = ?", [name])
        .map_err(|error| error.to_string())?;
    conn.execute("DELETE FROM session_pointers WHERE campaign_id = ?", [name]).ok();
    Ok(removed > 0)
}

fn read_channel_settings(data_dir: &Path) -> (Connection, std::collections::HashMap<String, String>) {
    let conn = Connection::open(data_dir.join("saves.db")).unwrap_or_else(|_| Connection::open(":memory:").unwrap());
    let mut settings = std::collections::HashMap::new();
    if let Ok(mut statement) = conn.prepare("SELECT key, value FROM app_settings") {
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default())));
        if let Ok(rows) = rows {
            for item in rows.flatten() {
                settings.insert(item.0, item.1);
            }
        }
    }
    (conn, settings)
}

fn mask(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 6 {
        return "***".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 2).collect();
    format!("{head}***{tail}")
}

fn channel_status(settings: &std::collections::HashMap<String, String>, name: &str) -> Value {
    let config: Value = settings
        .get(&format!("channel.{name}"))
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(json!({}));
    let enabled = settings.get(&format!("channel.enabled.{name}")).map(|value| value == "1").unwrap_or(false);
    let token = config.get("token").and_then(Value::as_str).unwrap_or("");
    let app_id = config.get("appId").and_then(Value::as_str).unwrap_or("");
    let app_secret = config.get("appSecret").and_then(Value::as_str).unwrap_or("");
    let configured = if name == "telegram" {
        !token.is_empty()
    } else {
        !app_id.is_empty() && !app_secret.is_empty()
    };
    let allow = config.get("allow").cloned().unwrap_or(json!([]));
    let settings_value = if name == "telegram" {
        json!({
            "token": mask(token),
            "allow": allow,
            "proxy": config.get("proxy").cloned().unwrap_or(json!("")),
            "proxyMode": config.get("proxyMode").cloned().unwrap_or(json!("system")),
        })
    } else {
        json!({
            "appId": app_id,
            "appSecret": mask(app_secret),
            "allow": allow,
        })
    };
    let effective_proxy = if name == "telegram" {
        resolve_channel_proxy(&config).unwrap_or_default()
    } else {
        String::new()
    };
    json!({
        "name": name,
        "effectiveProxy": effective_proxy,
        "enabled": enabled,
        "running": false,
        "configured": configured,
        "settings": settings_value,
    })
}

pub fn channels_list(data_dir: &Path) -> Value {
    let (_, settings) = read_channel_settings(data_dir);
    json!({
        "channels": [channel_status(&settings, "telegram"), channel_status(&settings, "qq")],
        "error": Value::Null,
    })
}

pub fn channel_set(data_dir: &Path, name: &str, patch: &Value) -> Result<(), String> {
    if name != "telegram" && name != "qq" {
        return Err(format!("未知通道：{name}"));
    }
    let (conn, settings) = read_channel_settings(data_dir);
    let key = format!("channel.{name}");
    let mut config: Value = settings
        .get(&key)
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(json!({}));
    if let (Some(target), Some(source)) = (config.as_object_mut(), patch.as_object()) {
        for (field, value) in source {
            target.insert(field.clone(), value.clone());
        }
    }
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
        params![key, serde_json::to_string(&config).unwrap_or_else(|_| "{}".to_string()), now],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn channel_config(data_dir: &Path, name: &str) -> Value {
    let (_, settings) = read_channel_settings(data_dir);
    settings
        .get(&format!("channel.{name}"))
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(json!({}))
}

pub fn channel_enabled(data_dir: &Path, name: &str) -> bool {
    let (_, settings) = read_channel_settings(data_dir);
    settings
        .get(&format!("channel.enabled.{name}"))
        .map(|value| value == "1")
        .unwrap_or(false)
}

pub fn set_channel_enabled(data_dir: &Path, name: &str, enabled: bool) -> Result<(), String> {
    let (conn, _) = read_channel_settings(data_dir);
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
        params![
            format!("channel.enabled.{name}"),
            if enabled { "1".to_string() } else { "0".to_string() },
            now
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// 按 `## ` 切出有序小节（清洗标题，保留正文）
pub fn scenario_raw(data_dir: &Path, slug: &str) -> Option<String> {
    if let Ok(conn) = Connection::open(data_dir.join("scenarios.db")) {
        if let Ok(text) = conn.query_row("SELECT raw FROM scenarios WHERE slug = ?", [slug], |row| row.get::<_, String>(0)) {
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    std::fs::read_to_string(data_dir.join("scenarios").join(format!("{slug}.md"))).ok()
}

pub fn read_scenario_file(data_dir: &Path, slug: &str) -> Option<String> {
    std::fs::read_to_string(data_dir.join("scenarios").join(format!("{slug}.md"))).ok()
}

pub fn upsert_pending(
    data_dir: &Path,
    slug_hint: &str,
    title: &str,
    markdown: &str,
) -> Result<UpsertResult, String> {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let chars = normalized.chars().count() as i64;
    let base = slugify(if slug_hint.trim().is_empty() { title } else { slug_hint });
    let dir = data_dir.join("scenarios");
    fs::create_dir_all(&dir).map_err(|error| format!("创建剧本目录失败：{error}"))?;
    let conn = Connection::open(data_dir.join("scenarios.db"))
        .map_err(|error| format!("打开剧本库失败：{error}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scenarios (
            id INTEGER PRIMARY KEY,
            slug TEXT UNIQUE NOT NULL,
            title TEXT NOT NULL,
            summary TEXT,
            meta TEXT,
            raw TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            scene_count INTEGER NOT NULL DEFAULT 0,
            ref_count INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL,
            source TEXT
        );
        CREATE TABLE IF NOT EXISTS scenes (
            scenario_id INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            page_start INTEGER,
            page_end INTEGER,
            summary TEXT,
            kind TEXT DEFAULT 'scene',
            tags TEXT,
            role TEXT DEFAULT 'main'
        );
        CREATE TABLE IF NOT EXISTS scenario_refs (
            scenario_id INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            chars INTEGER NOT NULL DEFAULT 0,
            kind TEXT
        );
        CREATE TABLE IF NOT EXISTS scene_links (
            scenario_id INTEGER NOT NULL,
            from_ordinal INTEGER NOT NULL,
            to_ordinal INTEGER NOT NULL,
            label TEXT,
            condition TEXT,
            source TEXT,
            to_title TEXT,
            to_hint TEXT,
            to_kind TEXT,
            to_ref TEXT,
            to_ref_ordinal INTEGER
        );",
    )
    .map_err(|error| format!("初始化剧本库失败：{error}"))?;
    let _ = conn.execute("ALTER TABLE scenarios ADD COLUMN source TEXT", []);

    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, slug FROM scenarios WHERE slug = ? OR title = ? ORDER BY id LIMIT 1",
            params![base, title],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let slug = match &existing {
        Some((_, slug)) => slug.clone(),
        None => {
            let mut slug = base.clone();
            let mut counter = 2;
            while dir.join(format!("{slug}.md")).exists() {
                slug = format!("{base}-{counter}");
                counter += 1;
            }
            slug
        }
    };
    fs::write(dir.join(format!("{slug}.md")), &normalized)
        .map_err(|error| format!("写剧本文件失败：{error}"))?;
    let now = chrono::Local::now().to_rfc3339();
    let id = match existing {
        Some((id, _)) => {
            conn.execute(
                "UPDATE scenarios SET title = ?, summary = '', raw = ?, chars = ?, scene_count = 0, ref_count = 0, source = 'pending', updated_at = ? WHERE id = ?",
                params![title, normalized, chars, now, id],
            )
            .map_err(|error| error.to_string())?;
            for table in ["scenes", "scenario_refs", "scenario_blocks", "scene_links"] {
                conn.execute(&format!("DELETE FROM {table} WHERE scenario_id = ?"), [id]).ok();
            }
            id
        }
        None => {
            conn.execute(
                "INSERT INTO scenarios (slug, title, summary, meta, raw, chars, scene_count, ref_count, updated_at, source)
                 VALUES (?, ?, '', '{}', ?, ?, 0, 0, ?, 'pending')",
                params![slug, title, normalized, chars, now],
            )
            .map_err(|error| error.to_string())?;
            conn.last_insert_rowid()
        }
    };
    let _ = id;
    Ok(UpsertResult { slug, title: title.to_string(), scenes: 0, references: 0 })
}

pub fn rename_title(data_dir: &Path, slug: &str, title: &str) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(());
    }
    let conn = Connection::open(data_dir.join("scenarios.db")).map_err(|error| format!("打开剧本库失败：{error}"))?;
    conn.execute("UPDATE scenarios SET title = ? WHERE slug = ?", params![title, slug])
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn resolve_summary(conn: &Connection, id: i64, incoming: &str) -> String {
    if !incoming.trim().is_empty() {
        return incoming.to_string();
    }
    conn.query_row("SELECT COALESCE(summary, '') FROM scenarios WHERE id = ?", [id], |row| row.get(0))
        .unwrap_or_default()
}

fn upsert_parsed(data_dir: &Path, slug: &str, markdown: &str, parsed: &ParsedScenario) -> Result<(), String> {
    let conn = Connection::open(data_dir.join("scenarios.db")).map_err(|error| format!("打开剧本库失败：{error}"))?;
    let now = chrono::Local::now().to_rfc3339();
    let chars = markdown.chars().count() as i64;
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM scenarios WHERE slug = ?", [slug], |row| row.get(0))
        .ok();
    let id = match existing {
        Some(id) => {
            let summary = resolve_summary(&conn, id, &parsed.summary);
            conn.execute(
                "UPDATE scenarios SET title = ?, summary = ?, meta = ?, raw = ?, chars = ?, scene_count = ?, ref_count = ?, updated_at = ? WHERE id = ?",
                params![
                    parsed.title,
                    summary,
                    serde_json::to_string(&parsed.meta).unwrap_or_else(|_| "{}".to_string()),
                    markdown,
                    chars,
                    parsed.scenes.len() as i64,
                    parsed.references.len() as i64,
                    now,
                    id
                ],
            )
            .map_err(|error| error.to_string())?;
            conn.execute("DELETE FROM scenes WHERE scenario_id = ?", [id]).ok();
            conn.execute("DELETE FROM scenario_refs WHERE scenario_id = ?", [id]).ok();
            id
        }
        None => {
            conn.execute(
                "INSERT INTO scenarios (slug, title, summary, meta, raw, chars, scene_count, ref_count, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    slug,
                    parsed.title,
                    parsed.summary,
                    serde_json::to_string(&parsed.meta).unwrap_or_else(|_| "{}".to_string()),
                    markdown,
                    chars,
                    parsed.scenes.len() as i64,
                    parsed.references.len() as i64,
                    now
                ],
            )
            .map_err(|error| error.to_string())?;
            conn.last_insert_rowid()
        }
    };
    for (index, (title, body)) in parsed.scenes.iter().enumerate() {
        conn.execute(
            "INSERT INTO scenes (scenario_id, ordinal, title, body, chars) VALUES (?, ?, ?, ?, ?)",
            params![id, index as i64, title, body, body.chars().count() as i64],
        )
        .map_err(|error| error.to_string())?;
    }
    for (index, (title, body)) in parsed.references.iter().enumerate() {
        conn.execute(
            "INSERT INTO scenario_refs (scenario_id, ordinal, title, body, chars) VALUES (?, ?, ?, ?, ?)",
            params![id, index as i64, title, body, body.chars().count() as i64],
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// 扫描 data_dir/scenarios/*.md 重建剧本库（Node 的 syncScenarioDb）
pub fn sync_index(data_dir: &Path) -> Result<(usize, usize, usize, String), String> {
    let dir = data_dir.join("scenarios");
    let db_file = data_dir.join("scenarios.db");
    let mut scenarios = 0usize;
    let mut scenes = 0usize;
    let mut references = 0usize;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok((0, 0, 0, db_file.display().to_string()));
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                path.file_stem().map(|stem| stem.to_string_lossy().to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    for slug in names {
        let Some(markdown) = read_scenario_file(data_dir, &slug) else { continue; };
        let Ok(parsed) = parse_scenario(&markdown, &slug) else { continue; };
        if upsert_parsed(data_dir, &slug, &markdown, &parsed).is_ok() {
            scenarios += 1;
            scenes += parsed.scenes.len();
            references += parsed.references.len();
        }
    }
    Ok((scenarios, scenes, references, db_file.display().to_string()))
}

pub fn claim_campaign(data_dir: &Path, session_id: &str, reference: &str) -> Result<Value, String> {
    let conn = Connection::open(data_dir.join("saves.db")).map_err(|error| format!("打开存档库失败：{error}"))?;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, state FROM campaigns WHERE id = ? OR title = ? LIMIT 1",
            [reference, reference],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let Some((id, text)) = row else {
        return Err(format!("找不到战役：{reference}"));
    };
    let mut state: Value = serde_json::from_str(&text).map_err(|error| format!("存档损坏：{error}"))?;
    let owner = state.get("owner").and_then(Value::as_str).unwrap_or("").to_string();
    if !owner.is_empty() && owner != session_id {
        return Err(format!("存档「{}」属于另一个会话，不能跨会话接管。", state.get("title").and_then(Value::as_str).unwrap_or("")));
    }
    if owner.is_empty() && !session_id.is_empty() {
        state["owner"] = json!(session_id);
        let now = chrono::Local::now().to_rfc3339();
        conn.execute(
            "UPDATE campaigns SET state = ?, owner = ?, updated_at = ? WHERE id = ?",
            params![serde_json::to_string(&state).unwrap_or_default(), session_id, now, id],
        )
        .map_err(|error| error.to_string())?;
    }
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO session_pointers (session_id, campaign_id, updated_at) VALUES (?, ?, ?)",
        params![session_id, id, now],
    )
    .ok();
    Ok(state)
}

pub fn clear_session_save(data_dir: &Path, session_id: &str) -> Result<(String, String), String> {
    let conn = Connection::open(data_dir.join("saves.db")).map_err(|error| format!("打开存档库失败：{error}"))?;
    let pointer: Option<String> = conn
        .query_row("SELECT campaign_id FROM session_pointers WHERE session_id = ?", [session_id], |row| row.get(0))
        .ok();
    let Some(campaign_id) = pointer else {
        return Err("本会话还没有存档，不需要清。".to_string());
    };
    let title: Option<String> = conn
        .query_row("SELECT title FROM campaigns WHERE id = ?", [&campaign_id], |row| row.get(0))
        .ok();
    conn.execute("DELETE FROM campaigns WHERE id = ?", [&campaign_id]).ok();
    conn.execute("DELETE FROM session_pointers WHERE session_id = ?", [session_id]).ok();
    Ok((title.unwrap_or_default(), campaign_id))
}

pub fn read_pointer(data_dir: &Path, session_id: &str) -> Option<String> {
    let conn = Connection::open(data_dir.join("saves.db")).ok()?;
    conn.query_row("SELECT campaign_id FROM session_pointers WHERE session_id = ?", [session_id], |row| row.get(0)).ok()
}

pub fn write_pointer(data_dir: &Path, session_id: &str, campaign_id: &str) -> Result<(), String> {
    let conn = Connection::open(data_dir.join("saves.db")).map_err(|error| error.to_string())?;
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO session_pointers (session_id, campaign_id, updated_at) VALUES (?, ?, ?)",
        params![session_id, campaign_id, now],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn normalize_proxy(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn detect_system_proxy() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(value) = std::env::var(key) {
            if let Some(proxy) = normalize_proxy(&value) {
                return Some(proxy);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        extern "system" {
            fn RegGetValueW(
                hkey: usize,
                subkey: *const u16,
                value: *const u16,
                flags: u32,
                kind: *mut u32,
                data: *mut core::ffi::c_void,
                size: *mut u32,
            ) -> i32;
        }
        const HKEY_CURRENT_USER: usize = 0x8000_0001;
        const RRF_RT_REG_SZ: u32 = 0x0000_0002;
        const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let read_dword = |name: &str| -> Option<u32> {
            let value: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut data = 0u32;
            let mut size = 4u32;
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    &mut data as *mut u32 as *mut core::ffi::c_void,
                    &mut size,
                )
            };
            (status == 0).then_some(data)
        };
        let read_string = |name: &str| -> Option<String> {
            let value: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut buffer = [0u16; 512];
            let mut size = (buffer.len() * 2) as u32;
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr() as *mut core::ffi::c_void,
                    &mut size,
                )
            };
            if status != 0 {
                return None;
            }
            let length = (size as usize / 2).saturating_sub(1);
            Some(OsString::from_wide(&buffer[..length]).to_string_lossy().to_string())
        };
        if read_dword("ProxyEnable").unwrap_or(0) != 0 {
            if let Some(server) = read_string("ProxyServer") {
                let candidate = server
                    .split(';')
                    .find_map(|part| part.strip_prefix("https="))
                    .or_else(|| server.split(';').find_map(|part| part.strip_prefix("http=")))
                    .unwrap_or(server.as_str())
                    .to_string();
                if let Some(proxy) = normalize_proxy(&candidate) {
                    return Some(proxy);
                }
            }
        }
    }
    None
}

pub fn resolve_channel_proxy(config: &Value) -> Option<String> {
    let mode = config.get("proxyMode").and_then(Value::as_str).unwrap_or("system");
    match mode {
        "none" => None,
        "manual" => config.get("proxy").and_then(Value::as_str).and_then(normalize_proxy),
        _ => detect_system_proxy().or_else(|| config.get("proxy").and_then(Value::as_str).and_then(normalize_proxy)),
    }
}

fn norm_title(text: &str) -> String {
    let mut value = text.trim().trim_start_matches('#').trim().to_string();
    if value.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = value.chars().collect();
    let mut stripped = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '第' {
            let mut probe = index + 1;
            while probe < chars.len() && chars[probe].is_ascii_digit() {
                probe += 1;
            }
            if probe > index + 1 && probe < chars.len() && "章节頁页幕".contains(chars[probe]) {
                index = probe + 1;
                continue;
            }
        }
        stripped.push(chars[index]);
        index += 1;
    }
    value = stripped;
    value
        .chars()
        .filter(|ch| {
            !matches!(
                ch,
                ' ' | '\t' | '·' | '・' | ':' | '：' | ',' | '，' | '.' | '。' | ';' | '；'
                    | '!' | '！' | '?' | '？' | '"' | '\'' | '“' | '”' | '‘' | '’'
                    | '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】'
            )
        })
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn find_ordinal(by_title: &std::collections::HashMap<String, usize>, needle: &str) -> Option<usize> {
    let key = norm_title(needle);
    if key.chars().count() < 2 {
        return None;
    }
    if let Some(index) = by_title.get(&key) {
        return Some(*index);
    }
    for (title, index) in by_title {
        if title.chars().count() < 2 {
            continue;
        }
        if title.contains(&key) || key.contains(title) {
            return Some(*index);
        }
    }
    None
}

fn ensure_link_columns(conn: &Connection) {
    for statement in [
        "ALTER TABLE scene_links ADD COLUMN to_kind TEXT",
        "ALTER TABLE scene_links ADD COLUMN to_ref TEXT",
        "ALTER TABLE scene_links ADD COLUMN to_ref_ordinal INTEGER",
    ] {
        let _ = conn.execute(statement, []);
    }
}

pub fn migrate_link_columns(data_dir: &Path) -> Result<(), String> {
    let conn = Connection::open(data_dir.join("scenarios.db")).map_err(|error| error.to_string())?;
    ensure_link_columns(&conn);
    Ok(())
}

pub fn upsert_from_agent(
    data_dir: &Path,
    slug: &str,
    title: &str,
    markdown: &str,
    scenes: &[Value],
    references: &[Value],
    links: &[Value],
) -> Result<(usize, usize, usize), String> {
    let conn = Connection::open(data_dir.join("scenarios.db")).map_err(|error| format!("打开剧本库失败：{error}"))?;
    let now = chrono::Local::now().to_rfc3339();
    let chars = markdown.chars().count() as i64;
    let summary = "";
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM scenarios WHERE slug = ?", [slug], |row| row.get(0))
        .ok();
    let id = match existing {
        Some(id) => {
            let summary = resolve_summary(&conn, id, summary);
            conn.execute(
                "UPDATE scenarios SET title = ?, summary = ?, raw = ?, chars = ?, scene_count = ?, ref_count = ?, updated_at = ?, source = 'ai' WHERE id = ?",
                params![title, summary, markdown, chars, scenes.len() as i64, references.len() as i64, now, id],
            )
            .map_err(|error| error.to_string())?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO scenarios (slug, title, summary, meta, raw, chars, scene_count, ref_count, updated_at, source)
                 VALUES (?, ?, ?, '{}', ?, ?, ?, ?, ?, 'ai')",
                params![slug, title, summary, markdown, chars, scenes.len() as i64, references.len() as i64, now],
            )
            .map_err(|error| error.to_string())?;
            conn.last_insert_rowid()
        }
    };
    for table in ["scenes", "scenario_refs", "scenario_blocks", "scene_links"] {
        conn.execute(&format!("DELETE FROM {table} WHERE scenario_id = ?"), [id]).ok();
    }

    for (index, scene) in scenes.iter().enumerate() {
        let body = scene.get("body").and_then(Value::as_str).unwrap_or("");
        let scene_title = scene.get("title").and_then(Value::as_str).unwrap_or("");
        let summary = scene.get("summary").and_then(Value::as_str).unwrap_or("");
        let kind = scene.get("kind").and_then(Value::as_str).unwrap_or("scene");
        let tags = scene.get("tags").filter(|value| value.as_array().map(|items| !items.is_empty()).unwrap_or(false));
        conn.execute(
            "INSERT INTO scenes (scenario_id, ordinal, title, body, chars, summary, kind, tags) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                id,
                index as i64,
                scene_title,
                body,
                body.chars().count() as i64,
                if summary.is_empty() { None } else { Some(summary) },
                kind,
                tags.map(|value| value.to_string())
            ],
        )
        .map_err(|error| error.to_string())?;
        let role = scene.get("role").and_then(Value::as_str).unwrap_or("main");
        conn.execute(
            "UPDATE scenes SET role = ? WHERE scenario_id = ? AND ordinal = ?",
            params![role, id, index as i64],
        )
        .ok();
    }

    let mut by_title: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (index, scene) in scenes.iter().enumerate() {
        let key = norm_title(scene.get("title").and_then(Value::as_str).unwrap_or(""));
        if !key.is_empty() {
            by_title.entry(key).or_insert(index);
        }
    }
    ensure_link_columns(&conn);
    let mut written_links = 0usize;
    for link in links {
        let from = link.get("from").and_then(Value::as_str).unwrap_or("");
        let from_ordinal = link
            .get("fromOrdinal")
            .and_then(Value::as_i64)
            .map(|value| value as usize)
            .filter(|value| *value < scenes.len())
            .or_else(|| find_ordinal(&by_title, from));
        let Some(from_ordinal) = from_ordinal else { continue; };
        let to_ref = link.get("toRef").and_then(Value::as_str).unwrap_or("").trim();
        if !to_ref.is_empty() {
            conn.execute(
                "INSERT OR IGNORE INTO scene_links (scenario_id, from_ordinal, to_ordinal, label, condition, source, to_title, to_hint, to_kind, to_ref, to_ref_ordinal)
                 VALUES (?, ?, 0, ?, ?, 'ai', NULL, NULL, 'reference', ?, ?)",
                params![
                    id,
                    from_ordinal as i64,
                    link.get("label").and_then(Value::as_str).unwrap_or(""),
                    link.get("condition").and_then(Value::as_str).unwrap_or(""),
                    to_ref,
                    link.get("toRefOrdinal").and_then(Value::as_i64),
                ],
            )
            .map_err(|error| error.to_string())?;
            written_links += 1;
            continue;
        }
        let to = link.get("to").and_then(Value::as_str).unwrap_or("");
        let hint = link.get("toHint").and_then(Value::as_str).unwrap_or("");
        let mut to_ordinal = link
            .get("toOrdinal")
            .and_then(Value::as_i64)
            .map(|value| value as usize)
            .filter(|value| *value < scenes.len());
        if to_ordinal.is_none() {
            to_ordinal = find_ordinal(&by_title, to);
        }
        if to_ordinal.is_none() {
            to_ordinal = find_ordinal(&by_title, hint);
        }
        let to_title = to_ordinal
            .map(|index| scenes[index].get("title").and_then(Value::as_str).unwrap_or("").to_string())
            .or_else(|| {
                let text = to.trim();
                if text.is_empty() { None } else { Some(text.to_string()) }
            });
        conn.execute(
            "INSERT OR IGNORE INTO scene_links (scenario_id, from_ordinal, to_ordinal, label, condition, source, to_title, to_hint, to_kind, to_ref)
             VALUES (?, ?, ?, ?, ?, 'ai', ?, ?, 'scene', NULL)",
            params![
                id,
                from_ordinal as i64,
                to_ordinal.map(|value| value as i64),
                link.get("label").and_then(Value::as_str).unwrap_or(""),
                link.get("condition").and_then(Value::as_str).unwrap_or(""),
                to_title,
                hint,
            ],
        )
        .map_err(|error| error.to_string())?;
        written_links += 1;
    }

    for (index, reference) in references.iter().enumerate() {
        let body = reference.get("body").and_then(Value::as_str).unwrap_or("");
        let kind = reference.get("kind").and_then(Value::as_str).unwrap_or("appendix");
        conn.execute(
            "INSERT INTO scenario_refs (scenario_id, ordinal, title, body, chars, kind) VALUES (?, ?, ?, ?, ?, ?)",
            params![
                id,
                index as i64,
                reference.get("title").and_then(Value::as_str).unwrap_or(""),
                body,
                body.chars().count() as i64,
                kind
            ],
        )
        .map_err(|error| error.to_string())?;
    }

    conn.execute(
        "UPDATE scenarios SET scene_count = ?, ref_count = ?, updated_at = ? WHERE id = ?",
        params![scenes.len() as i64, references.len() as i64, now, id],
    )
    .ok();
    Ok((scenes.len(), references.len(), written_links))
}
