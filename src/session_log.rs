//! 会话轨迹（JSONL 事件日志），移植 Node `session-log.mjs`。
//!
//! 文件：`<data>/sessions/<safeName(sessionId)>.jsonl`
//! 首行 `{type:"session", version:2, id, createdAt, cwd?, agentPreset?, ...}`，
//! 之后每行 `{type, seq, time, data}`。
//! 写入使用缓冲，flush/Drop 时批量落盘；打开时抢占 `<name>.lock` 租约（60s 视为过期）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

pub const LOG_VERSION: i64 = 2;
const LEASE_STALE: Duration = Duration::from_secs(60);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

fn safe_name(id: &str) -> String {
    let id = if id.is_empty() { "unknown" } else { id };
    id.chars()
        .map(|ch| if ch.is_alphanumeric() || ch == '_' || ch == '.' || ch == '-' { ch } else { '_' })
        .collect()
}

fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

pub fn log_path(data_dir: &Path, session_id: &str) -> PathBuf {
    sessions_dir(data_dir).join(format!("{}.jsonl", safe_name(session_id)))
}

fn lease_path(data_dir: &Path, session_id: &str) -> PathBuf {
    sessions_dir(data_dir).join(format!("{}.lock", safe_name(session_id)))
}

fn iso_now_ms(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub struct LogContent {
    pub file: PathBuf,
    pub header: Option<Value>,
    pub events: Vec<Value>,
    pub truncated: bool,
}

pub fn read(data_dir: &Path, session_id: &str) -> LogContent {
    let file = log_path(data_dir, session_id);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(_) => {
            return LogContent { file, header: None, events: Vec::new(), truncated: false };
        }
    };
    let truncated = !text.is_empty() && !text.ends_with('\n');
    let mut header: Option<Value> = None;
    let mut events: Vec<Value> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if parsed.get("type").and_then(Value::as_str) == Some("session") {
            if header.is_none() {
                header = Some(parsed);
            }
            continue;
        }
        if parsed.get("data").is_none() {
            // V1 兼容：扁平事件包成 {type, seq, time, data}
            let at = parsed.get("at").and_then(Value::as_str).unwrap_or("");
            let time = chrono::DateTime::parse_from_rfc3339(at)
                .map(|value| value.timestamp_millis())
                .unwrap_or_else(|_| now_ms());
            let mut data = parsed.clone();
            if let Some(map) = data.as_object_mut() {
                map.remove("type");
                map.remove("at");
                map.remove("seq");
            }
            events.push(json!({
                "type": parsed.get("type").cloned().unwrap_or(json!("")),
                "seq": parsed.get("seq").and_then(Value::as_i64).unwrap_or(events.len() as i64),
                "time": time,
                "data": data,
            }));
            continue;
        }
        events.push(parsed);
    }
    events.sort_by_key(|event| event.get("seq").and_then(Value::as_i64).unwrap_or(0));
    LogContent { file, header, events, truncated }
}

pub fn list(data_dir: &Path) -> Vec<Value> {
    let dir = sessions_dir(data_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut rows: Vec<Value> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { continue };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let updated = metadata.modified().map(iso_now_ms).unwrap_or_default();
        rows.push(json!({
            "sessionId": stem,
            "file": path.display().to_string(),
            "size": metadata.len(),
            "updatedAt": updated,
        }));
    }
    rows.sort_by(|left, right| {
        let left = left.get("updatedAt").and_then(Value::as_str).unwrap_or("");
        let right = right.get("updatedAt").and_then(Value::as_str).unwrap_or("");
        right.cmp(left)
    });
    rows
}

pub struct SessionLog {
    file: PathBuf,
    lock: PathBuf,
    seq: i64,
    buffer: Vec<Value>,
}

impl SessionLog {
    pub fn open(data_dir: &Path, session_id: &str, agent_preset: &str, cwd: &str) -> Result<Self, String> {
        let dir = sessions_dir(data_dir);
        std::fs::create_dir_all(&dir).map_err(|error| format!("创建会话目录失败：{error}"))?;
        let file = log_path(data_dir, session_id);
        let lock = lease_path(data_dir, session_id);
        acquire_lease(&lock, session_id)?;

        let existed = file.exists();
        if existed {
            repair_tail(&file);
        }

        let content = if existed { Some(read(data_dir, session_id)) } else { None };
        let mut seq = content
            .as_ref()
            .map(|content| content.events.iter().map(|event| event.get("seq").and_then(Value::as_i64).unwrap_or(-1)).max().unwrap_or(-1) + 1)
            .unwrap_or(0);

        if !existed {
            let header = json!({
                "type": "session",
                "version": LOG_VERSION,
                "id": session_id,
                "createdAt": now_ms(),
                "cwd": cwd,
                "agentPreset": agent_preset,
                "isSeeded": false,
                "delegationDepth": 0,
            });
            append_lines(&file, &[header]).map_err(|error| format!("写会话头失败：{error}"))?;
            seq = 0;
        }

        Ok(SessionLog { file, lock, seq, buffer: Vec::new() })
    }

    pub fn append(&mut self, kind: &str, data: Value) {
        let row = json!({ "type": kind, "seq": self.seq, "time": now_ms(), "data": data });
        self.seq += 1;
        self.buffer.push(row);
    }

    pub fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut self.buffer);
        let _ = append_lines(&self.file, &rows);
    }
}

impl Drop for SessionLog {
    fn drop(&mut self) {
        self.flush();
        let _ = std::fs::remove_file(&self.lock);
    }
}

fn append_lines(file: &Path, rows: &[Value]) -> std::io::Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row).unwrap_or_else(|_| "{}".to_string()));
        text.push('\n');
    }
    let mut handle = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    handle.write_all(text.as_bytes())
}

fn repair_tail(file: &Path) {
    let Ok(raw) = std::fs::read_to_string(file) else { return };
    if raw.is_empty() || raw.ends_with('\n') {
        return;
    }
    let cut = raw.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let (head, tail) = raw.split_at(cut);
    let salvaged = serde_json::from_str::<Value>(tail.trim()).ok();
    let _ = std::fs::write(file, head.as_bytes());
    if let Some(row) = salvaged {
        let _ = append_lines(file, &[row]);
    }
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::ffi::OsStringExt;
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
            fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
            fn GetExitCodeProcess(handle: *mut core::ffi::c_void, code: *mut u32) -> i32;
            fn QueryFullProcessImageNameW(
                handle: *mut core::ffi::c_void,
                flags: u32,
                buffer: *mut u16,
                size: *mut u32,
            ) -> i32;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE;
        if !alive {
            CloseHandle(handle);
            return false;
        }
        let mut buffer = [0u16; 1024];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) != 0;
        CloseHandle(handle);
        if !ok {
            return false;
        }
        let image = std::ffi::OsString::from_wide(&buffer[..size as usize]);
        let image_name = std::path::Path::new(&image)
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let own_name = std::env::current_exe()
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        !own_name.is_empty() && image_name == own_name
    }
    #[cfg(unix)]
    {
        let result = unsafe { libc::kill(pid as i32, 0) };
        if result == 0 {
            true
        } else {
            std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        true
    }
}

fn lock_is_stale(lock: &Path) -> bool {
    if let Ok(raw) = std::fs::read_to_string(lock) {
        if let Ok(value) = serde_json::from_str::<Value>(&raw) {
            if let Some(pid) = value.get("pid").and_then(Value::as_u64) {
                return !process_alive(pid as u32);
            }
        }
    }
    std::fs::metadata(lock)
        .and_then(|metadata| metadata.modified())
        .map(|modified| modified.elapsed().unwrap_or_default() > LEASE_STALE)
        .unwrap_or(true)
}

fn acquire_lease(lock: &Path, session_id: &str) -> Result<(), String> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(lock) {
        Ok(mut handle) => {
            let payload = json!({ "pid": std::process::id(), "at": now_ms() });
            let _ = handle.write_all(payload.to_string().as_bytes());
            Ok(())
        }
        Err(_) => {
            if !lock_is_stale(lock) {
                return Err(format!(
                    "会话 {session_id} 正在被另一个进程写入（锁文件 {}）",
                    lock.display()
                ));
            }
            let _ = std::fs::remove_file(lock);
            let mut handle = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock)
                .map_err(|error| format!("抢占会话锁失败：{error}"))?;
            let payload = json!({ "pid": std::process::id(), "at": now_ms(), "recovered": true });
            let _ = handle.write_all(payload.to_string().as_bytes());
            Ok(())
        }
    }
}
