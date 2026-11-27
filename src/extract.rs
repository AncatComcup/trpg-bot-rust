//! 剧本 AI 抽取 agent：移植 Node `ai-extract-agent.mjs`。
//!
//! 模型自己通过 doc_outline / doc_read / doc_search / section_add / link_add /
//! finish_parse 六个工具完成「读 → 切 → 连边 → 收尾」，最后代码补覆盖率缺口并
//! 按 kind 分成 scenes / references / dropped。

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::scenario_ai::AiSettings;

pub const KINDS: [&str; 7] = ["scene", "pregen", "npc", "item", "handout", "appendix", "meta"];
pub const ROLES: [&str; 4] = ["main", "hub", "optional", "ending"];

const SYSTEM: &str = include_str!("../resources/extract_persona.md");

const KIND_HINT: &str =
    "kind: scene 剧情 / pregen 预设角色 / npc 敌人 / item 物品 / handout 展示材料 / appendix 背景 / meta 丢弃";
const ROLE_HINT: &str = "role: main 主线 / hub 枢纽 / optional 可选 / ending 结局";

pub struct ExtractResult {
    pub scenes: Vec<Value>,
    pub references: Vec<Value>,
    pub dropped: usize,
    pub links: Vec<Value>,
}

#[derive(Clone)]
struct Section {
    title: String,
    kind: String,
    role: String,
    start: usize,
    end: usize,
    body: String,
    summary: String,
}

#[derive(Clone)]
struct Link {
    from: String,
    from_ordinal: Option<usize>,
    to: String,
    to_ordinal: Option<usize>,
    to_hint: String,
    to_ref: String,
    to_ref_ordinal: Option<usize>,
    label: String,
    condition: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Sectioning,
    Linking,
}

struct Host {
    text: Vec<char>,
    sections: Vec<Section>,
    links: Vec<Link>,
    cursor: usize,
    read_max: usize,
    finished: bool,
    reads_without_append: usize,
    phase: Phase,
}

impl Host {
    fn new(raw: &str) -> Self {
        Host {
            text: raw.chars().collect(),
            sections: Vec::new(),
            links: Vec::new(),
            cursor: 0,
            read_max: 0,
            finished: false,
            reads_without_append: 0,
            phase: Phase::Sectioning,
        }
    }

    fn len(&self) -> usize {
        self.text.len()
    }

    fn slice(&self, start: usize, end: usize) -> String {
        let start = start.min(self.text.len());
        let end = end.min(self.text.len());
        self.text[start..end].iter().collect()
    }

    fn outline(&self) -> Vec<(usize, usize, String)> {
        let mut rows = Vec::new();
        let mut offset = 0usize;
        for line in self.slice(0, self.len()).split('\n') {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix('#') {
                let hashes = 1 + rest.chars().take_while(|ch| *ch == '#').count();
                if (1..=4).contains(&hashes) {
                    let after = rest.trim_start_matches('#');
                    if after.starts_with(' ') || after.starts_with('\t') {
                        let title = after.trim().to_string();
                        if !title.is_empty() {
                            rows.push((offset, hashes, title));
                        }
                    }
                }
            }
            offset += line.chars().count() + 1;
        }
        rows
    }

    fn scene_ref(&self, value: &Value, arg: &str) -> Result<(Option<usize>, String), String> {
        if value.is_null() {
            return Ok((None, String::new()));
        }
        if let Some(index) = value.as_i64() {
            let scenes: Vec<&Section> = self.sections.iter().filter(|item| item.kind == "scene").collect();
            if index < 1 || index as usize > scenes.len() {
                return Err(format!("{arg} 场景编号必须在 1–{} 之间", scenes.len()));
            }
            return Ok((Some(index as usize - 1), scenes[index as usize - 1].title.clone()));
        }
        if let Some(text) = value.as_str() {
            let text = text.trim().to_string();
            if text.is_empty() {
                return Ok((None, text));
            }
            if let Ok(index) = text.parse::<i64>() {
                let scenes: Vec<&Section> = self.sections.iter().filter(|item| item.kind == "scene").collect();
                if index < 1 || index as usize > scenes.len() {
                    return Err(format!("{arg} 场景编号必须在 1–{} 之间", scenes.len()));
                }
                return Ok((Some(index as usize - 1), scenes[index as usize - 1].title.clone()));
            }
            if let Some((ordinal, section)) = self
                .sections
                .iter()
                .filter(|item| item.kind == "scene")
                .enumerate()
                .find(|(_, item)| item.title == text)
            {
                return Ok((Some(ordinal), section.title.clone()));
            }
            if self.sections.iter().any(|item| item.kind != "scene" && item.title == text) {
                return Err(format!("{arg}「{text}」是参考材料，请改用 to_ref（参考编号或参考标题）"));
            }
            return Ok((None, text));
        }
        Err(format!("{arg} 必须是场景编号或场景标题"))
    }

    fn reference_ref(&self, value: &Value, arg: &str) -> Result<(Option<usize>, String), String> {
        if value.is_null() {
            return Ok((None, String::new()));
        }
        let refs: Vec<&Section> = self
            .sections
            .iter()
            .filter(|item| item.kind != "scene" && item.kind != "meta")
            .collect();
        if let Some(index) = value.as_i64() {
            if index < 1 || index as usize > refs.len() {
                return Err(format!("{arg} 参考编号必须在 1–{} 之间", refs.len()));
            }
            return Ok((Some(index as usize - 1), refs[index as usize - 1].title.clone()));
        }
        if let Some(text) = value.as_str() {
            let text = text.trim().to_string();
            if text.is_empty() {
                return Ok((None, text));
            }
            if let Ok(index) = text.parse::<i64>() {
                if index < 1 || index as usize > refs.len() {
                    return Err(format!("{arg} 参考编号必须在 1–{} 之间", refs.len()));
                }
                return Ok((Some(index as usize - 1), refs[index as usize - 1].title.clone()));
            }
            if let Some((ordinal, section)) = refs.iter().enumerate().find(|(_, item)| item.title == text) {
                return Ok((Some(ordinal), section.title.clone()));
            }
            return Ok((None, text));
        }
        Err(format!("{arg} 必须是参考编号或参考标题"))
    }

    fn call(&mut self, name: &str, args: &Value) -> String {
        let section_tool = matches!(
            name,
            "section_add" | "section_undo" | "section_update" | "section_split" | "section_merge"
        );
        if self.phase == Phase::Sectioning && name == "link_add" {
            return "现在还在切节阶段，先不要连边。切完所有节后调用 section_done，再进入连边阶段。".to_string();
        }
        if self.phase == Phase::Sectioning && name == "finish_parse" {
            return "先调用 section_done 结束切节阶段，再连边，最后 finish_parse。".to_string();
        }
        if self.phase == Phase::Linking && section_tool {
            return "切节阶段已结束，现在只连边；不能再增删或修改节。".to_string();
        }
        if self.phase == Phase::Linking && name == "section_done" {
            return "切节阶段已经结束，直接连边，最后 finish_parse。".to_string();
        }
        match name {
            "doc_outline" => {
                let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
                let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(200).clamp(1, 300) as usize;
                let outline = self.outline();
                let total = outline.len();
                let base = format!("全文 {} 字，共 {} 个标题。", self.len(), total);
                if total == 0 {
                    return format!("{base}没有标题，请用 doc_read 从头顺序读。");
                }
                if offset >= total {
                    return format!("{base}offset={offset} 超出范围（标题从 0 开始）。");
                }
                let end = (offset + limit).min(total);
                let rows: Vec<String> = outline[offset..end]
                    .iter()
                    .map(|(offset, level, title)| format!("[{offset}] {} {title}", "#".repeat(*level)))
                    .collect();
                let shown = format!("显示第 {}–{} 条", offset + 1, end);
                let tail = if end < total {
                    format!("还有 {} 条，用 offset={end} 继续。", total - end)
                } else {
                    "已显示全部。".to_string()
                };
                format!("{base}{shown}，{tail}\n{}", rows.join("\n"))
            }
            "doc_read" => {
                let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_i64)
                    .unwrap_or(6000)
                    .clamp(500, 14000) as usize;
                if self.reads_without_append >= 3 {
                    return "你已经连续读了 3 次却没有写下任何一节。请先用 section_add 把读到的内容切成节，再继续读。".to_string();
                }
                self.reads_without_append += 1;
                let end = (offset + limit).min(self.len());
                self.read_max = self.read_max.max(end);
                let body = self.slice(offset, end);
                format!("已读 {offset}–{end}（全文 {}）：\n{body}", self.len())
            }
            "doc_search" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if query.is_empty() {
                    return "需要 query".to_string();
                }
                let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(5).clamp(1, 10) as usize;
                let hay: Vec<char> = self.text.clone();
                let needle: Vec<char> = query.chars().collect();
                let mut hits = Vec::new();
                let mut at = 0usize;
                while at + needle.len() <= hay.len() && hits.len() < limit {
                    if hay[at..at + needle.len()] == needle[..] {
                        let from = at.saturating_sub(30);
                        let to = (at + needle.len() + 30).min(hay.len());
                        let context: String = hay[from..to].iter().collect();
                        hits.push(format!("[{at}] …{}…", context.replace('\n', " ")));
                        at += needle.len();
                    } else {
                        at += 1;
                    }
                }
                if hits.is_empty() {
                    format!("没有找到「{query}」")
                } else {
                    hits.join("\n")
                }
            }
            "section_add" => {
                if self.finished {
                    return "解析已结束。".to_string();
                }
                let mut start = args
                    .get("start")
                    .and_then(Value::as_i64)
                    .map(|value| value.max(0) as usize)
                    .unwrap_or(self.cursor);
                let end = args
                    .get("end")
                    .and_then(Value::as_i64)
                    .map(|value| value.max(0) as usize)
                    .unwrap_or(0)
                    .min(self.len());
                if end <= start {
                    return "end 必须大于 start。".to_string();
                }
                if end > self.read_max {
                    return format!("还没读到这里（已读 {}），请先 doc_read {start}–{end}。", self.read_max);
                }
                if start < self.cursor {
                    if end <= self.cursor {
                        return format!("这段已经写过了（上一节结束于 {}）。", self.cursor);
                    }
                    start = self.cursor;
                }
                let body = self.slice(start, end).trim().to_string();
                if body.is_empty() {
                    return "区间为空，换一个范围。".to_string();
                }
                let kind = args.get("kind").and_then(Value::as_str).unwrap_or("scene");
                let kind = if KINDS.contains(&kind) { kind } else { "scene" };
                let role = args.get("role").and_then(Value::as_str).unwrap_or("main");
                let role = if ROLES.contains(&role) { role } else { "main" };
                let raw_title = args.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let title = if raw_title.is_empty() {
                    format!("第 {} 节", self.sections.len() + 1)
                } else {
                    raw_title.clone()
                };
                self.sections.push(Section {
                    title,
                    kind: kind.to_string(),
                    role: role.to_string(),
                    start,
                    end,
                    body: body.clone(),
                    summary: args.get("summary").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                });
                self.cursor = end;
                self.reads_without_append = 0;
                format!(
                    "✓ 第 {} 节《{raw_title}》[{kind}/{role}] {} 字。下一节从 {} 开始，剩余 {} 字。",
                    self.sections.len(),
                    body.chars().count(),
                    self.cursor,
                    self.len().saturating_sub(self.cursor)
                )
            }
            "section_done" => {
                if self.sections.is_empty() {
                    return "还没有切出任何节，不能结束切节阶段。".to_string();
                }
                self.phase = Phase::Linking;
                let covered: usize = self.sections.iter().map(|item| item.end.saturating_sub(item.start)).sum();
                let percent = covered as f64 / (self.len().max(1) as f64) * 100.0;
                format!(
                    "✅ 切节结束：{} 节，覆盖 {covered}/{} 字（{percent:.1}%）。已进入连边阶段：全文原文将移出上下文；用 section_list / section_read 回看已切节，用 link_add 连剧情边或 to_ref 参考边，最后 finish_parse。",
                    self.sections.len(),
                    self.len()
                )
            }
            "section_list" => {
                let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
                let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(200).clamp(1, 300) as usize;
                let total = self.sections.len();
                if total == 0 {
                    return "还没有写入任何节。".to_string();
                }
                if offset >= total {
                    return format!("offset={offset} 超出范围（共 {total} 节，从 0 开始）。");
                }
                let end = (offset + limit).min(total);
                let mut scene_no = self.sections[..offset].iter().filter(|item| item.kind == "scene").count();
                let mut ref_no = self.sections[..offset]
                    .iter()
                    .filter(|item| item.kind != "scene" && item.kind != "meta")
                    .count();
                let mut rows = Vec::new();
                for (index, section) in self.sections[offset..end].iter().enumerate() {
                    let label = if section.kind == "scene" {
                        scene_no += 1;
                        format!("场景 #{scene_no}")
                    } else if section.kind == "meta" {
                        "丢弃".to_string()
                    } else {
                        ref_no += 1;
                        format!("参考 #{ref_no}")
                    };
                    let summary = if section.summary.is_empty() {
                        String::new()
                    } else {
                        format!("｜{}", section.summary)
                    };
                    rows.push(format!(
                        "[{}] {}（{}，{}/{}，{}–{}）{summary}",
                        offset + index + 1,
                        section.title,
                        label,
                        section.kind,
                        section.role,
                        section.start,
                        section.end
                    ));
                }
                let tail = if end < total {
                    format!("还有 {} 节，用 offset={end} 继续。", total - end)
                } else {
                    "已显示全部。".to_string()
                };
                format!("共 {} 节，显示第 {}–{} 节，{tail}\n{}", total, offset + 1, end, rows.join("\n"))
            }
            "section_read" => {
                let index = args.get("index").and_then(Value::as_i64).unwrap_or(0);
                let total = self.sections.len();
                if index < 1 || index as usize > total {
                    return format!("index 必须在 1–{total} 之间。");
                }
                let section = &self.sections[index as usize - 1];
                let chars: Vec<char> = section.body.chars().collect();
                let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
                if offset >= chars.len() && !chars.is_empty() {
                    return format!("offset={offset} 超出本节长度 {}。", chars.len());
                }
                let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(4000).clamp(1, 8000) as usize;
                let end = (offset + limit).min(chars.len());
                let body: String = chars[offset..end].iter().collect();
                let tail = if end < chars.len() {
                    format!("\n（还有 {} 字，用 offset={end} 继续）", chars.len() - end)
                } else {
                    String::new()
                };
                format!(
                    "[{}] {}（{}/{}，{}–{}，共 {} 字）\n{body}{tail}",
                    index,
                    section.title,
                    section.kind,
                    section.role,
                    section.start,
                    section.end,
                    chars.len()
                )
            }
            "section_undo" => {
                let Some(removed) = self.sections.pop() else {
                    return "还没有写入任何节，无法撤销。".to_string();
                };
                self.cursor = removed.start;
                self.reads_without_append = 0;
                self.links
                    .retain(|link| link.from != removed.title && link.to != removed.title);
                format!(
                    "↩️ 已撤销最后一节「{}」（{}–{}），下一节从 {} 开始。",
                    removed.title, removed.start, removed.end, self.cursor
                )
            }
            "section_update" => {
                let index = args.get("index").and_then(Value::as_i64).unwrap_or(0);
                let total = self.sections.len();
                if index < 1 || index as usize > total {
                    return format!("index 必须在 1–{total} 之间。");
                }
                let i = index as usize - 1;
                if let Some(kind) = args.get("kind").and_then(Value::as_str) {
                    if !KINDS.contains(&kind) {
                        return format!("kind 必须是：{}", KINDS.join(" / "));
                    }
                }
                if let Some(role) = args.get("role").and_then(Value::as_str) {
                    if !ROLES.contains(&role) {
                        return format!("role 必须是：{}", ROLES.join(" / "));
                    }
                }
                let mut changed = Vec::new();
                if let Some(title) = args.get("title").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()) {
                    self.sections[i].title = title.to_string();
                    changed.push("标题");
                }
                if let Some(kind) = args.get("kind").and_then(Value::as_str) {
                    self.sections[i].kind = kind.to_string();
                    changed.push("类型");
                }
                if let Some(role) = args.get("role").and_then(Value::as_str) {
                    self.sections[i].role = role.to_string();
                    changed.push("角色");
                }
                if let Some(summary) = args.get("summary").and_then(Value::as_str) {
                    self.sections[i].summary = summary.trim().to_string();
                    changed.push("摘要");
                }
                if changed.is_empty() {
                    return "没有需要更新的字段（title/kind/role/summary 至少给一个）。".to_string();
                }
                format!(
                    "✅ 已更新第 {} 节「{}」：{}。",
                    index,
                    self.sections[i].title,
                    changed.join("、")
                )
            }
            "section_split" => {
                let index = args.get("index").and_then(Value::as_i64).unwrap_or(0);
                let total = self.sections.len();
                if index < 1 || index as usize > total {
                    return format!("index 必须在 1–{total} 之间。");
                }
                let at = args.get("at").and_then(Value::as_i64).unwrap_or(-1);
                if at < 0 {
                    return "需要 at（拆分的字符偏移）。".to_string();
                }
                let at = at as usize;
                let i = index as usize - 1;
                let first = self.sections[i].clone();
                if at <= first.start || at >= first.end {
                    return format!(
                        "at 必须落在第 {} 节区间 {}–{} 内。",
                        index, first.start, first.end
                    );
                }
                let second_title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}（续）", first.title));
                let second_kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or(&first.kind)
                    .to_string();
                if !KINDS.contains(&second_kind.as_str()) {
                    return format!("kind 必须是：{}", KINDS.join(" / "));
                }
                let second_role = args
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or(&first.role)
                    .to_string();
                if !ROLES.contains(&second_role.as_str()) {
                    return format!("role 必须是：{}", ROLES.join(" / "));
                }
                let left_body = self.slice(first.start, at).trim().to_string();
                let right_body = self.slice(at, first.end).trim().to_string();
                if left_body.is_empty() || right_body.is_empty() {
                    return "拆分后有一段为空，换一个 at 偏移。".to_string();
                }
                let mut left = first.clone();
                left.end = at;
                left.body = left_body;
                let right = Section {
                    title: second_title,
                    kind: second_kind,
                    role: second_role,
                    start: at,
                    end: first.end,
                    body: right_body,
                    summary: args
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                };
                self.sections.splice(i..=i, vec![left, right]);
                format!(
                    "✂️ 已将第 {} 节拆成两节（{}–{} / {}–{}）。",
                    index, first.start, at, at, first.end
                )
            }
            "section_merge" => {
                let index = args.get("index").and_then(Value::as_i64).unwrap_or(0);
                let total = self.sections.len();
                if index < 1 || index as usize >= total {
                    return format!("index 必须是 1–{}，且后面还有一节。", total.saturating_sub(1));
                }
                let i = index as usize - 1;
                let first = self.sections[i].clone();
                let second = self.sections[i + 1].clone();
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| first.title.clone());
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or(&first.kind)
                    .to_string();
                if !KINDS.contains(&kind.as_str()) {
                    return format!("kind 必须是：{}", KINDS.join(" / "));
                }
                let role = args
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or(&first.role)
                    .to_string();
                if !ROLES.contains(&role.as_str()) {
                    return format!("role 必须是：{}", ROLES.join(" / "));
                }
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| match (first.summary.is_empty(), second.summary.is_empty()) {
                        (false, false) => format!("{}；{}", first.summary, second.summary),
                        (false, true) => first.summary.clone(),
                        (true, false) => second.summary.clone(),
                        (true, true) => String::new(),
                    });
                let body = self.slice(first.start, second.end).trim().to_string();
                if body.is_empty() {
                    return "合并后的区间为空。".to_string();
                }
                let merged = Section {
                    title,
                    kind,
                    role,
                    start: first.start,
                    end: second.end,
                    body,
                    summary,
                };
                self.sections.splice(i..=i + 1, vec![merged]);
                format!(
                    "🔗 已合并第 {}、{} 节为「{}」（{}–{}）。",
                    index,
                    index + 1,
                    self.sections[i].title,
                    first.start,
                    second.end
                )
            }
            "link_add" => {
                let from_value = args.get("from").cloned().unwrap_or(Value::Null);
                let (from_ordinal, from) = match self.scene_ref(&from_value, "from") {
                    Ok(value) => value,
                    Err(error) => return error,
                };
                let Some(from_ordinal) = from_ordinal else {
                    return format!("from「{from}」没有匹配到场景；请用 section_list 里的场景编号或场景标题");
                };
                let mut to_ordinal: Option<usize> = None;
                let mut to = String::new();
                let mut to_ref = String::new();
                let mut to_ref_ordinal: Option<usize> = None;
                let to_ref_value = args.get("to_ref").cloned().unwrap_or(Value::Null);
                let to_ref_text = to_ref_value.as_str().unwrap_or("").trim().to_string();
                if !to_ref_value.is_null() && (!to_ref_text.is_empty() || to_ref_value.is_number()) {
                    let (ordinal, title) = match self.reference_ref(&to_ref_value, "to_ref") {
                        Ok(value) => value,
                        Err(error) => return error,
                    };
                    to_ref_ordinal = ordinal;
                    to_ref = title;
                } else {
                    let to_value = args.get("to").cloned().unwrap_or(Value::Null);
                    let (ordinal, title) = match self.scene_ref(&to_value, "to") {
                        Ok(value) => value,
                        Err(error) => return error,
                    };
                    to_ordinal = ordinal;
                    to = title;
                }
                let to_hint = args.get("to_hint").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if to.is_empty() && to_hint.is_empty() && to_ref.is_empty() {
                    return "需要 to（场景编号/标题）、to_hint 或 to_ref（参考编号/标题）".to_string();
                }
                let label = args.get("label").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let condition = args.get("condition").and_then(Value::as_str).unwrap_or("").trim().to_string();
                self.links.push(Link {
                    from: from.clone(),
                    from_ordinal: Some(from_ordinal),
                    to: to.clone(),
                    to_ordinal,
                    to_hint: to_hint.clone(),
                    to_ref: to_ref.clone(),
                    to_ref_ordinal,
                    label: label.clone(),
                    condition,
                });
                if !to_ref.is_empty() {
                    let target = match to_ref_ordinal {
                        Some(index) => format!("参考 #{}「{to_ref}」", index + 1),
                        None => format!("参考「{to_ref}」"),
                    };
                    format!("✓ 已记录参考关联：{from} → {target}")
                } else {
                    format!(
                        "✓ 已记录跳转：{from} → {}{}",
                        if to.is_empty() { to_hint } else { to },
                        if label.is_empty() { String::new() } else { format!("（{label}）") }
                    )
                }
            }
            "finish_parse" => {
                self.finished = true;
                let covered: usize = self.sections.iter().map(|item| item.end.saturating_sub(item.start)).sum();
                let percent = covered as f64 / (self.len().max(1) as f64) * 100.0;
                format!(
                    "解析结束：{} 节，覆盖 {covered}/{} 字（{percent:.1}%），跳转 {} 条。请用一句话说明完成情况。",
                    self.sections.len(),
                    self.len(),
                    self.links.len()
                )
            }
            other => format!("未知工具：{other}（可用：doc_outline, doc_read, doc_search, section_add, section_undo, section_update, section_split, section_merge, section_done, section_list, section_read, link_add, finish_parse）"),
        }
    }
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "doc_outline",
                "description": "列出全书标题与字符偏移，支持分页。默认返回 200 条，最多 300 条；结果会说明总数、当前范围和剩余条数，用 offset 继续。",
                "parameters": { "type": "object", "properties": { "offset": { "type": "number", "description": "从第几条开始，默认 0" }, "limit": { "type": "number", "description": "返回多少条，默认 200，最大 300" } }, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "doc_read",
                "description": "读取一段原文（按字符偏移）。分块模式需要读取；整本模式全文已在首条消息中，不建议频繁调用，确需核对局部原文时再少量使用。",
                "parameters": { "type": "object", "properties": {
                    "offset": { "type": "number", "description": "起点偏移，通常等于上一节结束位置" },
                    "limit": { "type": "number", "description": "读取长度，默认 6000，最大 14000" }
                }, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "doc_search",
                "description": "按关键词定位原文位置，用于确认跳转目标在哪一节。",
                "parameters": { "type": "object", "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "number" }
                }, "required": ["query"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_add",
                "description": "把一段区间写成一节，并标注用途与角色。区间必须已经读过，且与上一节相接。",
                "parameters": { "type": "object", "properties": {
                    "title": { "type": "string", "description": "节标题，清晰简短" },
                    "kind": { "type": "string", "enum": KINDS, "description": KIND_HINT },
                    "role": { "type": "string", "enum": ROLES, "description": ROLE_HINT },
                    "start": { "type": "number", "description": "起点偏移，等于上一节结束位置" },
                    "end": { "type": "number", "description": "终点偏移（不含），不超过已读位置" },
                    "summary": { "type": "string", "description": "可选摘要，按需要写" }
                }, "required": ["title", "kind", "start", "end"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_done",
                "description": "切节完成后调用，进入连边阶段；之后不能再增删或修改节。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_list",
                "description": "分页列出已经切好的节：方括号是列表序号（section_read 用），场景 #N 用于 link_add 的 from/to，参考 #N 用于 link_add 的 to_ref。",
                "parameters": { "type": "object", "properties": {
                    "offset": { "type": "number", "description": "从第几节开始，默认 0" },
                    "limit": { "type": "number", "description": "返回多少节，默认 200，最大 300" }
                }, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_read",
                "description": "读取已切节的内容（按节内字符偏移分页），用于连边前回看。",
                "parameters": { "type": "object", "properties": {
                    "index": { "type": "number", "description": "第几节，从 1 开始" },
                    "offset": { "type": "number", "description": "节内起点偏移，默认 0" },
                    "limit": { "type": "number", "description": "读取长度，默认 4000，最大 8000" }
                }, "required": ["index"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_undo",
                "description": "撤销最后写入的一节，光标回到该节起点；只能撤最后一节。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_update",
                "description": "修改已写入节的标题/类型/角色/摘要，不改边界。index 从 1 开始。",
                "parameters": { "type": "object", "properties": {
                    "index": { "type": "number", "description": "第几节，从 1 开始" },
                    "title": { "type": "string", "description": "新标题" },
                    "kind": { "type": "string", "enum": KINDS, "description": KIND_HINT },
                    "role": { "type": "string", "enum": ROLES, "description": ROLE_HINT },
                    "summary": { "type": "string", "description": "新摘要" }
                }, "required": ["index"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_split",
                "description": "把第 index 节按字符偏移 at 拆成两节。at 必须落在该节区间内；第二节标题可用 title 指定。",
                "parameters": { "type": "object", "properties": {
                    "index": { "type": "number", "description": "第几节，从 1 开始" },
                    "at": { "type": "number", "description": "拆分处的字符偏移" },
                    "title": { "type": "string", "description": "第二节标题，省略则用原标题加（续）" },
                    "kind": { "type": "string", "enum": KINDS, "description": KIND_HINT },
                    "role": { "type": "string", "enum": ROLES, "description": ROLE_HINT },
                    "summary": { "type": "string", "description": "第二节摘要" }
                }, "required": ["index", "at"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "section_merge",
                "description": "合并第 index 与第 index+1 节，边界取两节并集；可传 title/kind/role/summary 覆盖。",
                "parameters": { "type": "object", "properties": {
                    "index": { "type": "number", "description": "第几节，从 1 开始，后面必须还有一节" },
                    "title": { "type": "string", "description": "合并后的标题，默认用前一节标题" },
                    "kind": { "type": "string", "enum": KINDS, "description": KIND_HINT },
                    "role": { "type": "string", "enum": ROLES, "description": ROLE_HINT },
                    "summary": { "type": "string", "description": "合并后的摘要，默认拼接两节摘要" }
                }, "required": ["index"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "link_add",
                "description": "记录一节可以通向另一节（可带条件标签），或用 to_ref 关联参考材料。from/to 优先传 1-based 编号（section_list 里的序号），也可传节标题；to_hint 用于未知目标描述；to_ref 用于关联背景资料/预设角色/展示材料，表示“这一幕可参考该资料”，不是剧情跳转。",
                "parameters": { "type": "object", "properties": {
                    "from": { "type": ["string", "number"], "description": "起点：场景编号（section_list 的场景 #N）或场景标题，编号优先" },
                    "to": { "type": ["string", "number"], "description": "目标场景：场景编号或场景标题，编号优先" },
                    "to_hint": { "type": "string", "description": "目标描述（未知确切标题时，如\"第14页 如果调查员试图攻击人影\"）" },
                    "label": { "type": "string", "description": "玩家会做的选择，如\"攻击人影\"\"回到镇上\"" },
                    "condition": { "type": "string", "description": "触发条件（可选）" },
                    "to_ref": { "type": ["string", "number"], "description": "关联的参考材料：参考编号（section_list 的参考 #N）或参考标题；这是查阅提示，不是剧情跳转" }
                }, "required": ["from"], "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "finish_parse",
                "description": "全书处理完毕后调用。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
    ]
}

pub(crate) fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_lowercase();
    let keywords = [
        "context length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "exceeds the context",
        "context_length_exceeded",
        "上下文长度",
        "上下文窗口",
        "上下文超长",
        "超出上下文",
        "上下文过长",
        "reduce the length",
    ];
    keywords.iter().any(|keyword| lower.contains(keyword))
}

pub(crate) fn retry_backoff(attempt: u32) -> u64 {
    let base = std::env::var("TRPG_RETRY_BASE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value >= 1_000)
        .unwrap_or(15_000);
    let factor = 1u64 << attempt.saturating_sub(1).min(5);
    base.saturating_mul(factor).min(300_000)
}

pub(crate) fn is_transient_upstream(message: &str) -> bool {
    let lower = message.to_lowercase();
    let keywords = [
        "上游模型服务响应超时",
        "超时",
        "timeout",
        "timed out",
        "502",
        "503",
        "504",
        "429",
        "rate limit",
        "overloaded",
        "upstream",
        "服务响应",
        "网关",
    ];
    keywords.iter().any(|keyword| lower.contains(keyword))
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

const SUMMARY_INSTRUCTION: &str = r#"你是剧本分幕任务的压缩引擎。请把上面的对话压缩成一份结构化检查点，供另一个模型不丢失关键信息地继续分幕。

只输出下面的 Markdown 结构，不要调用工具，不要解释：
## 已完成分节
- [序号. 标题 | kind/role | 原文起止偏移 | 摘要一句话]
## 已建立连边
- [来源节 → 目标节 | label | condition]
## 已读进度
- [已读到的字符偏移 / 全文长度]
## 待读内容
- [尚未处理的原文区间或章节]
## 约束与约定
- [kind/role 规则、边界规则、用户要求]
## 下一步
- [紧接着应该读哪个偏移、写哪一节]

保留所有偏移数字、标题、kind/role 与边关系。空小节写「（无）」。"#;

pub(crate) fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0.0f64;
    for character in text.chars() {
        let code = character as u32;
        let wide = (0x3000..=0x30FF).contains(&code)
            || (0x4E00..=0x9FFF).contains(&code)
            || (0xAC00..=0xD7AF).contains(&code)
            || (0xFF00..=0xFFEF).contains(&code);
        tokens += if wide { 0.5 } else { 0.25 };
    }
    tokens.ceil() as usize
}

fn message_tokens(message: &Value) -> usize {
    let mut total = 0usize;
    if let Some(content) = message.get("content") {
        total += match content {
            Value::String(text) => estimate_tokens(text),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .map(estimate_tokens)
                .sum(),
            _ => 0,
        };
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            if let Some(function) = call.get("function") {
                total += estimate_tokens(function.get("name").and_then(Value::as_str).unwrap_or(""));
                total += estimate_tokens(function.get("arguments").and_then(Value::as_str).unwrap_or(""));
            }
        }
    }
    total
}

pub(crate) fn messages_tokens(messages: &[Value]) -> usize {
    messages.iter().map(message_tokens).sum()
}

pub(crate) fn default_context_window() -> usize {
    std::env::var("TRPG_CONTEXT_WINDOW")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value > 0)
        .unwrap_or(1_000_000)
}

pub(crate) fn extract_context_budget() -> usize {
    std::env::var("TRPG_EXTRACT_CONTEXT_BUDGET")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value >= 8_192)
        .unwrap_or(180_000)
}

pub(crate) fn compact_limits(budget: i64, window: usize) -> (usize, usize) {
    let window = if window > 0 { window } else { default_context_window() };
    let output = budget.max(0) as usize;
    let headroom: usize = std::env::var("TRPG_COMPACT_HEADROOM")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(65_536);
    let ratio_threshold = window * 8 / 10;
    let headroom_threshold = window.saturating_sub(output.saturating_add(headroom));
    let threshold = std::env::var("TRPG_COMPACT_THRESHOLD")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| ratio_threshold.min(headroom_threshold))
        .max(4_096);
    let retain = ((window.saturating_sub(output)) as f64 * 0.16) as usize;
    (threshold, retain.max(1_024))
}

pub(crate) fn compact_cut_from(messages: &[Value], start: usize, retain_tokens: usize) -> Option<usize> {
    if messages.len() <= start + 1 {
        return None;
    }
    let mut accumulated = 0usize;
    let mut cut = messages.len();
    for index in (start + 1..messages.len()).rev() {
        accumulated += message_tokens(&messages[index]);
        if accumulated > retain_tokens {
            cut = index + 1;
            break;
        }
    }
    while cut > start + 1
        && messages.get(cut).and_then(|m| m.get("role")).and_then(Value::as_str) == Some("tool")
    {
        cut -= 1;
    }
    if cut <= start + 1 {
        None
    } else {
        Some(cut)
    }
}

pub(crate) async fn collect_stream_text(response: reqwest::Response) -> Result<String, String> {
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("读取摘要流失败：{error}"))?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(position) = buffer.find('\n') {
            let line = buffer[..position].trim_end_matches('\r').to_string();
            buffer.drain(..=position);
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
            if let Some(error) = event.get("error") {
                let message = error.get("message").and_then(Value::as_str).unwrap_or("摘要请求失败");
                return Err(message.to_string());
            }
            if let Some(delta) = event
                .get("choices")
                .and_then(|items| items.get(0))
                .and_then(|choice| choice.get("delta"))
            {
                if let Some(part) = delta.get("content").and_then(Value::as_str) {
                    text.push_str(part);
                }
            }
        }
    }
    Ok(text)
}

pub(crate) async fn summarize_span(
    client: &reqwest::Client,
    target: &str,
    api_key: &str,
    model: &str,
    system: &str,
    instruction: &str,
    span: &[Value],
) -> Result<String, String> {
    let mut messages = vec![json!({ "role": "system", "content": system })];
    messages.extend(span.iter().cloned());
    messages.push(json!({ "role": "user", "content": instruction }));
    let payload = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "max_tokens": 8192,
        "thinking": { "type": "disabled" },
    });
    let response = client
        .post(target)
        .bearer_auth(api_key)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("摘要请求失败：{error:?}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let snippet: String = text.chars().take(200).collect();
        return Err(format!("摘要请求返回 {status}：{snippet}"));
    }
    let summary = collect_stream_text(response).await?;
    if summary.trim().is_empty() {
        return Err("摘要为空".to_string());
    }
    Ok(summary)
}

pub(crate) async fn compact_for_mode(
    client: &reqwest::Client,
    target: &str,
    api_key: &str,
    model: &str,
    system: &str,
    instruction: &str,
    messages: &mut Vec<Value>,
    whole_book: bool,
    retain_tokens: usize,
) -> Result<usize, String> {
    if whole_book {
        compact_with_summary_from(
            client, target, api_key, model, system, instruction, messages, 1, retain_tokens,
        )
        .await
    } else {
        compact_with_summary(
            client, target, api_key, model, system, instruction, messages, retain_tokens,
        )
        .await
    }
}

pub(crate) async fn compact_with_summary(
    client: &reqwest::Client,
    target: &str,
    api_key: &str,
    model: &str,
    system: &str,
    instruction: &str,
    messages: &mut Vec<Value>,
    retain_tokens: usize,
) -> Result<usize, String> {
    compact_with_summary_from(
        client, target, api_key, model, system, instruction, messages, 0, retain_tokens,
    )
    .await
}

pub(crate) async fn compact_with_summary_from(
    client: &reqwest::Client,
    target: &str,
    api_key: &str,
    model: &str,
    system: &str,
    instruction: &str,
    messages: &mut Vec<Value>,
    start: usize,
    retain_tokens: usize,
) -> Result<usize, String> {
    let cut = compact_cut_from(messages, start, retain_tokens)
        .ok_or_else(|| "没有可压缩的安全区间".to_string())?;
    let span_tokens = messages_tokens(&messages[start..cut]);
    let span: Vec<Value> = messages[start..cut].to_vec();
    let summary = summarize_span(client, target, api_key, model, system, instruction, &span).await?;
    let summary_tokens = estimate_tokens(&summary);
    if summary_tokens + 64 >= span_tokens {
        return Err(format!("摘要未变小（{summary_tokens} ≥ {span_tokens}）"));
    }
    let checkpoint = format!(
        "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. Treat the captured context as established background and build on it without restating it. Continue the task directly from the messages that follow, without acknowledging this checkpoint.\n\n<<<\n{summary}\n>>>"
    );
    let mut replaced: Vec<Value> = messages[..start].to_vec();
    replaced.push(json!({ "role": "user", "content": checkpoint }));
    replaced.extend(messages[cut..].iter().cloned());
    *messages = replaced;
    Ok(span_tokens.saturating_sub(summary_tokens))
}

fn compact(messages: &mut [Value]) {
    let tool_indexes: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.get("role").and_then(Value::as_str) == Some("tool"))
        .map(|(index, _)| index)
        .collect();
    let keep_from = tool_indexes.len().saturating_sub(5);
    for index in tool_indexes.into_iter().take(keep_from) {
        let text = messages[index].get("content").and_then(Value::as_str).unwrap_or("").to_string();
        if text.starts_with("已读") {
            messages[index]["content"] = json!("（该段原文已读完并写入，不再重复；需要回看用 doc_search）");
        }
    }
}

pub async fn extract_scenario_with_agent(
    client: &reqwest::Client,
    settings: AiSettings<'_>,
    raw: &str,
    title: &str,
    window: usize,
    configured_max_tokens: Option<i64>,
    whole_book: bool,
) -> Result<ExtractResult, String> {
    if raw.trim().is_empty() {
        return Err("正文为空".to_string());
    }
    let max_rounds: usize = std::env::var("TRPG_EXTRACT_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1000);
    let target = format!("{}/chat/completions", settings.base_url.trim_end_matches('/'));
    let tools = tool_definitions();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .unwrap_or_else(|_| client.clone());
    let mut host = Host::new(raw);
    if whole_book {
        host.read_max = host.len();
    }
    let initial = if whole_book {
        format!(
            "开始解析《{title}》，全文 {} 字。\n\n本次采用**整本阅读模式**：全文已经一次性提供在下面，不建议频繁调用 doc_read；确需核对局部原文时再少量使用。\n先用 doc_outline 获取标题与偏移，然后按全文语义用 section_add 切节（可一次写多节），start/end 使用原文偏移并保证首尾相接；需要连边用 link_add，需要关联背景/预设/展示材料用 link_add 的 to_ref；完成后调用 finish_parse。\n\n===== 全文开始 =====\n{raw}\n===== 全文结束 =====",
            host.len()
        )
    } else {
        format!("开始解析《{title}》，全文 {} 字。", host.len())
    };
    let mut messages = vec![json!({ "role": "user", "content": initial })];

    let mut reply_text = String::new();
    let mut budget: i64 = std::env::var("TRPG_EXTRACT_MAX_TOKENS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .or(configured_max_tokens.filter(|value| *value > 0))
        .unwrap_or_else(|| crate::model_limits::guess_output_limit(settings.model));
    let mut empty_retries = 0usize;
    let mut limit_retries = 0usize;
    let thinking_enabled = std::env::var("TRPG_EXTRACT_THINKING")
        .map(|value| value != "off")
        .unwrap_or(true);
    for round_no in 0..max_rounds {
        if whole_book && host.phase == Phase::Linking {
            if let Some(first) = messages.first_mut() {
                let is_full_text = first
                    .get("content")
                    .and_then(Value::as_str)
                    .map(|text| text.contains("===== 全文开始"))
                    .unwrap_or(false);
                if is_full_text {
                    *first = json!({
                        "role": "user",
                        "content": "切节阶段已完成，全文原文已移出上下文。用 section_list / section_read 回看已切节，用 link_add 连剧情边或 to_ref 参考边，最后 finish_parse。"
                    });
                }
            }
        }
        let (mut threshold, mut retain) = compact_limits(budget, window);
        if !whole_book {
            let cap = extract_context_budget();
            threshold = threshold.min(cap);
            retain = retain.min(cap * 3 / 10);
        }
        let overhead = estimate_tokens(SYSTEM) + estimate_tokens(&serde_json::to_string(&tools).unwrap_or_default());
        let pressure = overhead + messages_tokens(&messages);
        crate::logln!("[extract] 第 {round_no} 轮：上下文约 {pressure} tokens（压缩阈值 {threshold}）");
        if pressure > threshold {
            let compacted = if whole_book && host.phase == Phase::Sectioning {
                if messages.len() > 2 {
                    compact_with_summary_from(
                        &client,
                        &target,
                        settings.api_key,
                        settings.model,
                        SYSTEM,
                        SUMMARY_INSTRUCTION,
                        &mut messages,
                        1,
                        retain,
                    )
                    .await
                } else {
                    Err("全文本身已超过压缩阈值，没有可压缩的其它部分".to_string())
                }
            } else {
                compact_with_summary(
                    &client,
                    &target,
                    settings.api_key,
                    settings.model,
                    SYSTEM,
                    SUMMARY_INSTRUCTION,
                    &mut messages,
                    retain,
                )
                .await
            };
            match compacted {
                Ok(saved) => crate::logln!(
                    "[extract] 摘要压缩完成：释放约 {saved} tokens（压力 {pressure} / 阈值 {threshold}）"
                ),
                Err(error) => {
                    crate::logln!("[extract] 摘要压缩失败：{error}；回退到工具结果修剪");
                    if whole_book && host.phase == Phase::Sectioning {
                        crate::logln!("[extract] 整本模式只修剪工具结果，保留全文原文");
                    }
                    compact(&mut messages);
                }
            }
        }
        let mut payload_messages = vec![json!({ "role": "system", "content": SYSTEM })];
        payload_messages.extend(messages.iter().cloned());
        #[allow(unused_assignments)]
        let mut content = String::new();
        #[allow(unused_assignments)]
        let mut calls: Vec<Value> = Vec::new();
        let mut transient_retries = 0u32;
            let mut overflow_retries = 0u32;
            let mut emergency_done = false;
        loop {
            let mut payload_messages = vec![json!({ "role": "system", "content": SYSTEM })];
            payload_messages.extend(messages.iter().cloned());
            let mut payload = json!({
                "model": settings.model,
                "messages": payload_messages,
                "tools": tools,
                "stream": true,
                "max_tokens": budget,
            });
            if thinking_enabled {
                payload["thinking"] = json!({ "type": "enabled" });
            }
            let mut response = None;
            for attempt in 1..=3u32 {
                match client
                    .post(&target)
                    .bearer_auth(settings.api_key)
                    .json(&payload)
                    .send()
                    .await
                {
                    Ok(value) => {
                        response = Some(value);
                        break;
                    }
                    Err(error) if attempt < 3 => {
                        crate::logln!("[extract] 请求失败（{attempt}/3）：{error}");
                        let wait = retry_backoff(attempt as u32 + 1);
                crate::logln!("[extract] 请求失败，{}s 后重试", wait / 1000);
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    }
                    Err(error) => return Err(format!("模型请求失败：{error:?}")),
                }
            }
            let response = response.expect("重试后仍无响应");
            let status = response.status();
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                if is_context_overflow(&text) && overflow_retries < 1 {
                    overflow_retries += 1;
                    crate::logln!("[extract] 检测到上下文溢出，强制压缩后重试");
                    match compact_for_mode(&client, &target, settings.api_key, settings.model, SYSTEM, SUMMARY_INSTRUCTION, &mut messages, whole_book, 0).await {
                        Ok(saved) => {
                            crate::logln!("[extract] 溢出压缩完成：释放约 {saved} tokens");
                            continue;
                        }
                        Err(error) => {
                            crate::logln!("[extract] 溢出压缩失败：{error}");
                            return Err(format!("上下文溢出且无法压缩：{error}"));
                        }
                    }
                }
                if (status.is_server_error() || status.as_u16() == 429) && transient_retries < 3 {
                    transient_retries += 1;
                    let wait = retry_backoff(transient_retries);
                    crate::logln!("[extract] 上游返回 {status}，第 {transient_retries}/3 次重试（{}s 后）", wait / 1000);
                    tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    continue;
                }
                if limit_rejected(&text) && limit_retries < 3 {
                    limit_retries += 1;
                    budget = (budget / 2).max(1024);
                    crate::logln!("[extract] 模型拒绝输出上限，下调到 {budget} 重试");
                    continue;
                }
                let snippet: String = text.chars().take(300).collect();
                return Err(format!("模型返回 {status}：{snippet}"));
            }

            let mut stream = response.bytes_stream();
            let mut stream_error: Option<String> = None;
            let mut buffer = String::new();
            let mut streamed_text = String::new();
            let mut call_map: std::collections::BTreeMap<usize, (String, String, String)> =
                std::collections::BTreeMap::new();
            let mut finish = String::new();
            'stream: while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|error| format!("读取流失败：{error}"))?;
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(position) = buffer.find('\n') {
                    let line = buffer[..position].trim_end_matches('\r').to_string();
                    buffer.drain(..=position);
                    let Some(data) = line.strip_prefix("data:") else { continue };
                    let data = data.trim();
                    if data.is_empty() {
                        continue;
                    }
                    if data == "[DONE]" {
                        break;
                    }
                    let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
                    if let Some(error) = event.get("error") {
                        let message = error.get("message").and_then(Value::as_str).unwrap_or("模型返回错误").to_string();
                        stream_error = Some(message);
                        break 'stream;
                    }
                    let Some(choice) = event.get("choices").and_then(|items| items.get(0)) else { continue };
                    if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                        finish = reason.to_string();
                    }
                    let Some(delta) = choice.get("delta") else { continue };
                    if let Some(text) = delta.get("content").and_then(Value::as_str) {
                        streamed_text.push_str(text);
                    }
                    if let Some(items) = delta.get("tool_calls").and_then(Value::as_array) {
                        for item in items {
                            let index = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let entry = call_map.entry(index).or_default();
                            if let Some(id) = item.get("id").and_then(Value::as_str) {
                                if !id.is_empty() {
                                    entry.0 = id.to_string();
                                }
                            }
                            if let Some(function) = item.get("function") {
                                if let Some(name) = function.get("name").and_then(Value::as_str) {
                                    if !name.is_empty() {
                                        entry.1 = name.to_string();
                                    }
                                }
                                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                                    entry.2.push_str(arguments);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(message) = stream_error {
                if is_context_overflow(&message) && overflow_retries < 1 {
                    overflow_retries += 1;
                    crate::logln!("[extract] 检测到上下文溢出，强制压缩后重试");
                    match compact_for_mode(&client, &target, settings.api_key, settings.model, SYSTEM, SUMMARY_INSTRUCTION, &mut messages, whole_book, 0).await {
                        Ok(saved) => {
                            crate::logln!("[extract] 溢出压缩完成：释放约 {saved} tokens");
                            continue;
                        }
                        Err(error) => {
                            crate::logln!("[extract] 溢出压缩失败：{error}");
                            return Err(format!("上下文溢出且无法压缩：{error}"));
                        }
                    }
                }
                if is_transient_upstream(&message) && transient_retries < 3 {
                    transient_retries += 1;
                    let wait = retry_backoff(transient_retries);
                            crate::logln!("[extract] 上游错误，第 {transient_retries}/3 次重试（{}s 后）：{message}", wait / 1000);
                            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    continue;
                }
                if is_transient_upstream(&message) && !emergency_done {

                    emergency_done = true;

                    crate::logln!("[extract] 重试耗尽，强制压缩后最后重试");

                    match compact_for_mode(&client, &target, settings.api_key, settings.model, SYSTEM, SUMMARY_INSTRUCTION, &mut messages, whole_book, 0).await {

                        Ok(saved) => {

                            crate::logln!("[extract] 紧急压缩完成：释放约 {saved} tokens");

                            continue;

                        }

                        Err(error) => crate::logln!("[extract] 紧急压缩失败：{error}"),

                    }

                }

                return Err(format!("模型返回错误：{message}"));
            }
            content = streamed_text;
            calls = call_map
                .into_values()
                .map(|(id, name, arguments)| {
                    json!({
                        "id": if id.is_empty() { format!("call_{name}") } else { id },
                        "type": "function",
                        "function": { "name": name, "arguments": if arguments.is_empty() { "{}".to_string() } else { arguments } },
                    })
                })
                .collect();
            if !calls.is_empty() {
                let names: Vec<String> = calls
                    .iter()
                    .filter_map(|call| call.get("function").and_then(|f| f.get("name")).and_then(Value::as_str).map(str::to_string))
                    .collect();
                crate::logln!("[extract] 第 {round_no} 轮调用：{}", names.join(", "));
            }
            if content.trim().is_empty() && calls.is_empty() {
                if finish == "length" && empty_retries < 2 {
                    empty_retries += 1;
                    budget = (budget * 2).min(262144);
                    crate::logln!("[extract] 输出预算不足，提高到 {budget} 后重试");
                    continue;
                }
                if empty_retries < 2 {
                    empty_retries += 1;
                    messages.push(json!({ "role": "user", "content": "（系统提示）上一次请求没有返回任何内容。请继续：调用 doc_read 读取下一段，或调用 section_append 写入，或调用 finish_parse 结束。" }));
                    crate::logln!("[extract] 空响应（第 {empty_retries} 次），提示后重试");
                    continue;
                }
                return Err("模型返回空响应".to_string());
            }
            reply_text.push_str(&content);
            break;
        }
        if calls.is_empty() {
            messages.push(json!({ "role": "assistant", "content": content }));
            break;
        }
        let mut call_values = Vec::new();
        let mut results = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            let call_id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{index}"));
            let function = call.get("function").cloned().unwrap_or(json!({}));
            let name = function.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let arguments_text = function.get("arguments").and_then(Value::as_str).unwrap_or("{}");
            let arguments: Value = serde_json::from_str(arguments_text).unwrap_or(json!({}));
            let result = host.call(&name, &arguments);
            call_values.push(json!({
                "id": call_id,
                "type": "function",
                "function": { "name": name, "arguments": arguments_text },
            }));
            results.push((call_id, result));
        }
        messages.push(json!({
            "role": "assistant",
            "content": if content.is_empty() { Value::Null } else { json!(content) },
            "tool_calls": call_values,
        }));
        for (call_id, result) in results {
            messages.push(json!({ "role": "tool", "tool_call_id": call_id, "content": result }));
        }
        if host.finished {
            break;
        }
    }

    // 未覆盖部分补成参考段
    let mut sections = host.sections.clone();
    sections.sort_by_key(|item| item.start);
    let mut gaps = Vec::new();
    let mut at = 0usize;
    for item in &sections {
        if item.start > at {
            gaps.push((at, item.start));
        }
        at = at.max(item.end);
    }
    if at < host.len() {
        gaps.push((at, host.len()));
    }

    let mut scenes = Vec::new();
    let mut references = Vec::new();
    let mut dropped = 0usize;
    for item in &sections {
        let entry = json!({
            "title": item.title,
            "kind": item.kind,
            "role": item.role,
            "body": item.body,
            "summary": item.summary,
            "tags": [],
        });
        if item.kind == "scene" {
            scenes.push(entry);
        } else if item.kind == "meta" {
            dropped += 1;
        } else {
            references.push(entry);
        }
    }
    for (start, end) in gaps {
        let slice = host.slice(start, end).trim().to_string();
        if slice.is_empty() {
            continue;
        }
        let body: String = slice.clone();
        references.push(json!({
            "title": format!("补充资料 {}", references.len() + 1),
            "kind": "appendix",
            "role": "main",
            "body": body,
            "summary": "",
            "tags": [],
        }));
    }

    let links: Vec<Value> = host
        .links
        .iter()
        .map(|link| {
            json!({
                "from": link.from,
                "fromOrdinal": link.from_ordinal,
                "to": link.to,
                "toOrdinal": link.to_ordinal,
                "toHint": link.to_hint,
                "toRef": link.to_ref,
                "toRefOrdinal": link.to_ref_ordinal,
                "label": link.label,
                "condition": link.condition,
            })
        })
        .collect();

    Ok(ExtractResult {
        scenes,
        references,
        dropped,
        links,
    })
}

