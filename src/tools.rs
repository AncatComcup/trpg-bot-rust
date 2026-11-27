//! 工具定义与执行（第四阶段：先实现掷骰、查表两个）
//!
//! 与 Node 版 `index.js` 的 `trpg_roll` / `trpg_lookup` 对齐语义：
//!   - 骰子：`1d100`、`2d6+3`、`1d10-1`，支持空格与大小写
//!   - 查表：按表名模糊匹配 `rule_tables`，按关键字过滤 `rule_rows`

use std::path::{Path, PathBuf};

use crate::dice;
use crate::scenario_io;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

pub fn definitions() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "trpg_begin",
                "description": "跑团开局与续团：list 列出剧本与存档；start 开新战役；resume 继续已有战役；attach 接管未认领存档；clear 清空本会话存档（需 confirm）；index 把 scenarios/ 里的剧本同步进剧本库；ai 用模型重新解析剧本结构。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "op": { "type": "string", "enum": ["list", "start", "resume", "attach", "clear", "index", "ai"] },
                        "scenario": { "type": "string", "description": "start/ai 时用：剧本 slug 或标题（可模糊匹配）" },
                        "campaign": { "type": "string", "description": "resume/attach 时用：战役 id 或标题" },
                        "text": { "type": "string", "description": "start 时直接传剧本 Markdown 正文（会保存到剧本目录）" },
                        "title": { "type": "string", "description": "配合 text：剧本标题" },
                        "confirm": { "type": "boolean", "description": "clear 时必须显式传 true 才真的删除" },
                        "all": { "type": "boolean", "description": "ai 时处理全部剧本" }
                    },
                    "required": ["op"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_rule",
                "description": "查规则书：list 书目；topics 主题目录；search 检索；read 读页范围。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "op": { "type": "string", "enum": ["list", "topics", "search", "read"] },
                        "query": { "type": "string" },
                        "from": { "type": "number" },
                        "to": { "type": "number" }
                    },
                    "required": ["op"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_table",
                "description": "随机表：list 列出规则书里的数值表；roll 按表名掷一行。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["list", "roll"] },
                    "name": { "type": "string" }
                }, "required": ["op"] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_initiative",
                "description": "先攻检定（规则书 p105）：每人掷敏捷检定，按 成功等级 → 敏捷 → 战斗技能 排序，标出大成功/大失败。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["roll"], "description": "roll=掷先攻并排序" },
                    "entries": { "type": "array", "items": { "type": "object", "properties": {
                        "name": { "type": "string" }, "dex": { "type": "integer" },
                        "fight": { "type": "integer" }, "armed": { "type": "boolean" }
                    }, "required": ["name", "dex"] } }
                }, "required": ["op", "entries"] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_weapon",
                "description": "查武器：list 按类别列；lookup 按名称查（伤害/射程/故障/价格）。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["list", "lookup"] },
                    "name": { "type": "string" },
                    "kind": { "type": "string" }
                }, "required": ["op"] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_lookup",
                "description": "查规则表，如伤害加值、技能、武器表。返回表名/页码与匹配行。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "table": { "type": "string", "description": "表名关键字，如 伤害加值" },
                        "query": { "type": "string", "description": "行过滤关键字，如 125-164 或 力量" }
                    },
                    "required": ["table"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_spell",
                "description": "查法术：list 全部；lookup 按名称查（消耗/施法用时/页码）。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["list", "lookup"] },
                    "name": { "type": "string" }
                }, "required": ["op"] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_chase",
                "description": "追逐：start 开始；move 前进；setmov 改 MOV；round 下一轮；status 查看；end 结束。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["start", "move", "setmov", "round", "status", "end"] },
                    "members": { "type": "array", "items": { "type": "object", "properties": {
                        "name": { "type": "string" }, "mov": { "type": "integer" },
                        "role": { "type": "string", "enum": ["runner", "chaser"] }
                    }, "required": ["name", "mov"] } },
                    "locations": { "type": "array", "items": { "type": "string" } },
                    "character": { "type": "string" },
                    "steps": { "type": "integer" },
                    "campaign": { "type": "string" }
                }, "required": ["op"] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_scene",
                "description": "剧本阅读与推进。只读：outline 目录、read 当前幕、peek 任意幕、refs 参考目录、ref 参考全文、search 搜索。会推进剧情：next 沿连边推进一幕、goto 跳到指定幕（会写日志、标记已访问、保存战役）。查资料请用 peek/ref，不要用 goto。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "op": { "type": "string", "enum": ["outline", "read", "peek", "refs", "ref", "next", "goto", "search"] },
                        "campaign": { "type": "string", "description": "战役 id 或标题；省略时用当前会话的战役" },
                        "scene": { "type": "string", "description": "peek/goto 的幕序号（从 1 开始）或标题" },
                        "ref": { "type": "string", "description": "ref 的参考条目序号（refs 返回，从 1 开始）或标题" },
                        "query": { "type": "string", "description": "search 的关键词" },
                        "limit": { "type": "integer", "description": "search 每页条数，默认 5，最大 10" },
                        "offset": { "type": "integer", "description": "search 分页偏移，默认 0" }
                    },
                    "required": ["op"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_roll",
                "description": "掷骰与 CoC 7 版检定。支持 1d100、3d6、2d6+1d4+2；d100 奖励/惩罚骰；d20 优/劣势；给 target 时判定成功等级。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "expression": { "type": "string", "description": "骰子表达式，例如 1d100、3d6、1d20-1" },
                        "reason": { "type": "string", "description": "掷骰理由（如 侦查）" },
                        "target": { "type": "number", "description": "技能/属性值；给出后判定成功等级" },
                        "difficulty": { "type": "string", "enum": ["regular", "hard", "extreme"], "description": "要求的难度" },
                        "bonusDice": { "type": "integer", "description": "奖励骰个数（0-2，仅 1d100）" },
                        "penaltyDice": { "type": "integer", "description": "惩罚骰个数（0-2，仅 1d100）" },
                        "advantage": { "type": "boolean", "description": "d20 优势" },
                        "disadvantage": { "type": "boolean", "description": "d20 劣势" }
                    },
                    "required": ["expression"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_state",
                "description": "读取/更新战役状态（角色卡、HP/SAN/MP、物品、武器、线索、旗标、日志）。read 查看；patch 深合并；delta 增减；note 记录；weapon 记武器；ending 完结；bind 绑定；push 孤注一掷；damage 伤害判定；san 理智检定；derive 派生属性；round/defend 战斗轮；ammo 弹药；growth 幕间成长；npc 登记 NPC；spell 施法。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "op": { "type": "string", "enum": ["read", "patch", "delta", "note", "weapon", "ending", "bind", "push", "damage", "san", "derive", "round", "defend", "ammo", "growth", "npc", "spell"] },
                        "campaign": { "type": "string" },
                        "patch": { "type": "object" },
                        "character": { "type": "string" },
                        "playerId": { "type": "string" },
                        "player": { "type": "string" },
                        "hp": { "type": "integer" },
                        "san": { "type": "integer" },
                        "mp": { "type": "integer" },
                        "luck": { "type": "integer" },
                        "cash": { "type": "integer", "description": "现金增减：正数存入，负数支出（支出超过现有现金时扣到 0）" },
                        "cashUnit": { "type": "string", "description": "现金单位符号，如 $、£、¥" },
                        "items": { "type": "array", "items": { "type": "string" } },
                        "removeItems": { "type": "array", "items": { "type": "string" } },
                        "status": { "type": "array", "items": { "type": "string" } },
                        "amount": { "type": "integer" },
                        "successLoss": { "type": "string" },
                        "failureLoss": { "type": "string" },
                        "con": { "type": "integer" },
                        "int": { "type": "integer" },
                        "reason": { "type": "string" },
                        "str": { "type": "integer" },
                        "siz": { "type": "integer" },
                        "dex": { "type": "integer" },
                        "pow": { "type": "integer" },
                        "edu": { "type": "integer" },
                        "app": { "type": "integer" },
                        "age": { "type": "integer" },
                        "ending": { "type": "string" },
                        "times": { "type": "integer" },
                        "attacksPerRound": { "type": "integer" },
                        "shots": { "type": "integer" },
                        "reload": { "type": "boolean" },
                        "skills": { "type": "array", "items": { "type": "string" } },
                        "skillValues": { "type": "object" },
                        "luckCheck": { "type": "boolean" },
                        "reset": { "type": "boolean" },
                        "note": { "type": "string" },
                        "spell": { "type": "string" },
                        "mpCost": { "type": "integer" },
                        "sanCost": { "type": "string" },
                        "pushContext": { "type": "string" },
                        "skill": { "type": "string" },
                        "outcome": { "type": "string", "enum": ["success", "failure"] },
                        "penalty": { "type": "string" },
                        "clue": { "type": "string" },
                        "weapon": { "type": "object" }
                    },
                    "required": ["op"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "trpg_handout",
                "description": "手牌/素材：list 列出本剧本素材；path 返回文件路径。",
                "parameters": { "type": "object", "properties": {
                    "op": { "type": "string", "enum": ["list", "path"] },
                    "name": { "type": "string" },
                    "campaign": { "type": "string" }
                }, "required": ["op"] }
            }
        }
    ])
}

fn next_random(state: &mut u64) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    (x >> 32) as u32
}

pub fn open_rulebook(path: &Path) -> Result<Connection, String> {
    if !path.is_file() {
        return Err(format!("规则库不存在：{}", path.display()));
    }
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("打开规则库失败：{error}"))
}

pub fn lookup(rulebook: &Path, table: &str, query: &str) -> Result<String, String> {
    let conn = open_rulebook(rulebook)?;
    let table_query = table.trim();
    if table_query.is_empty() {
        return Err("需要 table 参数（表名关键字）".to_string());
    }
    let mut statement = conn
        .prepare("SELECT id, name, page, columns FROM rule_tables WHERE name LIKE ? ORDER BY page LIMIT 3")
        .map_err(|error| error.to_string())?;
    let candidates: Vec<(String, String, Option<i64>, String)> = statement
        .query_map([format!("%{table_query}%")], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            ))
        })
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .collect();
    if candidates.is_empty() {
        return Ok(format!("规则书里没有找到表「{table_query}」。"));
    }

    let (id, name, page, columns) = &candidates[0];
    let headers: Vec<String> = serde_json::from_str(columns).unwrap_or_default();
    let filter = query.trim();
    let mut rows_statement = conn
        .prepare("SELECT cells, search_text FROM rule_rows WHERE table_id = ? ORDER BY ordinal")
        .map_err(|error| error.to_string())?;
    let rows: Vec<(String, String)> = rows_statement
        .query_map([id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .collect();

    let page = page.unwrap_or(0);
    let title = if page > 0 && !name.contains(&format!("p{page}")) {
        format!("{name}（p{page}）")
    } else {
        name.clone()
    };
    let mut lines = vec![format!("📋 {title}")];
    if !headers.is_empty() {
        lines.push(format!("列：{}", headers.join(" ｜ ")));
    }
    if !filter.is_empty() {
        lines.push(format!("筛选：{filter}"));
    }
    let mut shown = 0;
    for (cells_text, search_text) in rows {
        if !filter.is_empty() && !search_text.contains(filter) {
            continue;
        }
        let cells: Vec<String> = serde_json::from_str(&cells_text).unwrap_or_default();
        lines.push(format!("- {}", cells.join(" ｜ ")));
        shown += 1;
        if shown >= 12 {
            break;
        }
    }
    if shown == 0 {
        lines.push("（没有匹配的行，换个关键字试试）".to_string());
    }
    Ok(lines.join("\n"))
}

pub struct ToolContext<'a> {
    pub data_dir: &'a Path,
    pub rulebook: &'a Path,
    pub session_id: &'a str,
    pub http: &'a reqwest::Client,
    pub llm: Option<&'a crate::ResolvedLlm>,
}

fn load_campaign(data_dir: &Path, session_id: &str, reference: &str) -> Result<(String, Value), String> {
    let conn = open_rulebook(&data_dir.join("saves.db"))?;
    let row: Option<(String, String)> = if reference.trim().is_empty() {
        let pointer: Option<String> = conn
            .query_row(
                "SELECT campaign_id FROM session_pointers WHERE session_id = ?",
                [session_id],
                |row| row.get(0),
            )
            .ok();
        match pointer {
            Some(id) => conn
                .query_row("SELECT id, state FROM campaigns WHERE id = ?", [&id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .ok(),
            None => {
                let all: Vec<(String, String)> = conn
                    .prepare("SELECT id, state FROM campaigns ORDER BY updated_at DESC")
                    .ok()
                    .map(|mut statement| {
                        statement
                            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                            .ok()
                            .map(|rows| rows.filter_map(Result::ok).collect())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                if all.len() == 1 {
                    Some(all[0].clone())
                } else if all.is_empty() {
                    return Err("还没有战役。先用 trpg_begin 的 op=start 开局。".to_string());
                } else {
                    return Err(format!(
                        "本会话还没有绑定存档。现有：{}",
                        all.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join("、")
                    ));
                }
            }
        }
    } else {
        conn.query_row(
            "SELECT id, state FROM campaigns WHERE id = ? OR title = ? LIMIT 1",
            [reference.trim(), reference.trim()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
    };
    let Some((id, text)) = row else {
        return Err(format!("找不到战役：{reference}"));
    };
    let mut state: Value = serde_json::from_str(&text).map_err(|error| format!("存档损坏：{error}"))?;
    normalize_state_characters(&mut state);
    Ok((id, state))
}

fn save_campaign(data_dir: &Path, id: &str, state: &Value) -> Result<(), String> {
    let conn = Connection::open(data_dir.join("saves.db")).map_err(|error| format!("打开存档库失败：{error}"))?;
    let scene_index = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0);
    let text = serde_json::to_string(state).map_err(|error| error.to_string())?;
    let now = chrono::Local::now().to_rfc3339();
    conn.execute(
        "UPDATE campaigns SET state = ?, scene_index = ?, updated_at = ? WHERE id = ?",
        rusqlite::params![text, scene_index, now, id],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn scene_list(state: &Value) -> Vec<Value> {
    state
        .get("scenario")
        .and_then(|scenario| scenario.get("scenes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn role_label(role: &str) -> &'static str {
    match role {
        "main" => "主线",
        "hub" => "枢纽",
        "optional" => "可选",
        "ending" => "结局",
        _ => "主线",
    }
}

fn render_scene(state: &Value, index: usize) -> String {
    let scenes = scene_list(state);
    let Some(scene) = scenes.get(index) else {
        return "当前没有可读的场景。".to_string();
    };
    let title = scene.get("title").and_then(Value::as_str).unwrap_or("（未命名）");
    let role = scene.get("role").and_then(Value::as_str).unwrap_or("main");
    let body = scene
        .get("body")
        .and_then(Value::as_str)
        .or_else(|| scene.get("summary").and_then(Value::as_str))
        .unwrap_or("");
    let visited: Vec<i64> = state
        .get("visited")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let mut out = format!(
        "**第 {}/{} 节 · {title}**（{}｜已访问 {}/{}）\n\n{}",
        index + 1,
        scenes.len(),
        role_label(role),
        visited.len(),
        scenes.len(),
        clip_section(body.trim())
    );
    let links: Vec<Value> = state
        .get("scenario")
        .and_then(|scenario| scenario.get("links"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|link| link.get("from_ordinal").and_then(Value::as_i64) == Some(index as i64))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !links.is_empty() {
        let refs: Vec<&Value> = links
            .iter()
            .filter(|link| link.get("to_kind").and_then(Value::as_str) == Some("reference"))
            .collect();
        let jumps: Vec<&Value> = links
            .iter()
            .filter(|link| link.get("to_kind").and_then(Value::as_str) != Some("reference"))
            .collect();
        if !jumps.is_empty() {
            out.push_str("\n\n**这一节可前往**（回到已去过的地方不算剧情倒退，玩家想做别的也可以不选）");
            for link in jumps {
                let to = link.get("to_ordinal").and_then(Value::as_i64).unwrap_or(-1);
                let known = to >= 0 && (to as usize) < scenes.len();
                let target_title = if known {
                    scenes[to as usize].get("title").and_then(Value::as_str).unwrap_or("").to_string()
                } else {
                    link.get("to_title")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .or_else(|| link.get("to_hint").and_then(Value::as_str))
                        .unwrap_or("（未标注去向）")
                        .to_string()
                };
                let mark = if known {
                    if visited.contains(&to) { "（已去过，可再去）" } else { "（未去过）" }
                } else {
                    ""
                };
                let label = link.get("label").and_then(Value::as_str).unwrap_or("");
                let condition = link.get("condition").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "\n- {target_title}{mark}{}{}",
                    if label.is_empty() { String::new() } else { format!(" 走法：{label}") },
                    if condition.is_empty() { String::new() } else { format!(" 条件：{condition}") }
                ));
            }
        }
        if !refs.is_empty() {
            out.push_str("\n\n**可参考的资料**（查阅提示，不推进剧情）");
            for link in refs {
                let title = link.get("to_ref").and_then(Value::as_str).unwrap_or("");
                let label = link.get("label").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "\n- 参考：{title}{}",
                    if label.is_empty() { String::new() } else { format!("（{label}）") }
                ));
            }
        }
    }
    out
}

fn reference_kind_label(kind: &str) -> &'static str {
    match kind {
        "pregen" => "预设角色",
        "npc" => "NPC/敌人",
        "item" => "物品/法术",
        "handout" => "展示材料",
        _ => "背景资料",
    }
}

fn arg_text(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_string)
                .or_else(|| value.as_i64().map(|number| number.to_string()))
        })
        .unwrap_or_default()
}

fn scene_index_from_arg(scenes: &[Value], text: &str) -> Option<usize> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(number) = text.parse::<usize>() {
        if number >= 1 && number <= scenes.len() {
            return Some(number - 1);
        }
    }
    scenes.iter().position(|scene| {
        scene
            .get("title")
            .and_then(Value::as_str)
            .map(|title| title.contains(text))
            .unwrap_or(false)
    })
}

fn scene_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let reference = args.get("campaign").and_then(Value::as_str).unwrap_or("");
    let (id, mut state) = match load_campaign(ctx.data_dir, ctx.session_id, reference) {
        Ok(item) => item,
        Err(error) => return format!("场景工具失败：{error}"),
    };
    let scenes = scene_list(&state);
    if scenes.is_empty() {
        return "这个战役没有场景数据，可能存档损坏。".to_string();
    }
    let current = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
    let finished = state.get("status").and_then(Value::as_str) == Some("finished");
    let references: Vec<Value> = state
        .get("scenario")
        .and_then(|scenario| scenario.get("references"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    match op {
        "outline" => {
            let mut lines = vec![format!("**{}** 剧本结构", state.get("title").and_then(Value::as_str).unwrap_or(&id))];
            for (index, scene) in scenes.iter().enumerate() {
                let title = scene.get("title").and_then(Value::as_str).unwrap_or("");
                let marker = if index == current { "👉" } else { "  " };
                lines.push(format!("{marker} {}. {title}", index + 1));
            }
            if !references.is_empty() {
                lines.push(String::new());
                lines.push(format!("另有 {} 条参考条目，用 op=refs 查看目录。", references.len()));
            }
            lines.join("\n")
        }
        "read" => render_scene(&state, current),
        "peek" => {
            let text = arg_text(args, "scene").trim().to_string();
            if text.is_empty() {
                return "peek 需要 scene：幕序号（从 1 开始）或标题".to_string();
            }
            let Some(index) = scene_index_from_arg(&scenes, &text) else {
                return format!("找不到幕：{text}（共 {} 幕）。先用 op=outline 看目录，或 op=search 搜关键词。", scenes.len());
            };
            format!(
                "👁 **只读查看**（不会推进剧情，当前仍在第 {} 幕）\n\n{}",
                current + 1,
                render_scene(&state, index)
            )
        }
        "refs" => {
            if references.is_empty() {
                return "这个剧本没有参考条目。".to_string();
            }
            let mut lines = vec!["**参考条目（只读）**".to_string()];
            for (index, item) in references.iter().enumerate() {
                let kind = item.get("kind").and_then(Value::as_str).unwrap_or("appendix");
                let title = item.get("title").and_then(Value::as_str).unwrap_or("");
                let chars = item
                    .get("chars")
                    .and_then(Value::as_i64)
                    .filter(|value| *value > 0)
                    .unwrap_or_else(|| item.get("body").and_then(Value::as_str).map(|body| body.chars().count() as i64).unwrap_or(0));
                lines.push(format!("{}. [{}] {}（{} 字）", index + 1, reference_kind_label(kind), title, chars));
            }
            lines.push(String::new());
            lines.push("读全文用 op=ref ref=序号或标题（只读，不会推进剧情）。".to_string());
            lines.join("\n")
        }
        "ref" => {
            let key = args
                .get("ref")
                .or_else(|| args.get("id"))
                .and_then(|value| value.as_str().map(str::to_string).or_else(|| value.as_i64().map(|number| number.to_string())))
                .unwrap_or_default();
            let key = key.trim();
            if key.is_empty() {
                return "ref 需要 ref：参考条目序号（refs 返回）或标题".to_string();
            }
            let index = if let Ok(number) = key.parse::<usize>() {
                if number >= 1 && number <= references.len() { Some(number - 1) } else { None }
            } else {
                references.iter().position(|item| {
                    item.get("title").and_then(Value::as_str).map(|title| title.contains(key)).unwrap_or(false)
                })
            };
            let Some(index) = index else {
                return format!("找不到参考条目：{key}。用 op=refs 查看目录。");
            };
            let item = &references[index];
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("appendix");
            let title = item.get("title").and_then(Value::as_str).unwrap_or("");
            let body = item.get("body").and_then(Value::as_str).unwrap_or("");
            let chars = item.get("chars").and_then(Value::as_i64).unwrap_or(body.chars().count() as i64);
            format!(
                "**参考（{}）：{}**（{} 字，只读）\n\n{}",
                reference_kind_label(kind),
                title,
                chars,
                clip_section(body.trim())
            )
        }
        "next" | "goto" => {
            if finished {
                let ending = state.get("ending").and_then(Value::as_str).unwrap_or("");
                return format!(
                    "这个战役已经完结{}，不要再推进剧情或续写。玩家想再跑一本时，用 trpg_begin 的 op=list 重新开局。",
                    if ending.is_empty() { String::new() } else { format!("（结局：{ending}）") }
                );
            }
            let visited: Vec<i64> = state
                .get("visited")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let target: Option<(usize, String)> = if op == "next" {
                let links: Vec<Value> = state
                    .get("scenario")
                    .and_then(|scenario| scenario.get("links"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut picked = None;
                for link in &links {
                    if link.get("from_ordinal").and_then(Value::as_i64) != Some(current as i64) {
                        continue;
                    }
                    let to = link.get("to_ordinal").and_then(Value::as_i64).unwrap_or(-1);
                    if to >= 0 && (to as usize) < scenes.len() && !visited.contains(&to) {
                        let via = link.get("label").and_then(Value::as_str).unwrap_or("").to_string();
                        picked = Some((to as usize, via));
                        break;
                    }
                }
                picked
            } else {
                let text = arg_text(args, "scene").trim().to_string();
                if text.is_empty() {
                    return "goto 需要 scene：幕序号（从 1 开始）或标题。查看用 op=peek。".to_string();
                }
                let Some(index) = scene_index_from_arg(&scenes, &text) else {
                    return format!("找不到幕：{text}（共 {} 幕）。先用 op=outline 看目录。", scenes.len());
                };
                Some((index, String::new()))
            };

            let Some((next_index, via)) = target else {
                return "当前幕没有可推进的连边（连边目标可能都已访问过）。用 op=peek 查看其它幕，或让玩家选择后用 op=goto 明确推进。".to_string();
            };
            state["sceneIndex"] = json!(next_index);
            let mut new_visited = visited.clone();
            if !new_visited.contains(&(next_index as i64)) {
                new_visited.push(next_index as i64);
            }
            state["visited"] = json!(new_visited);
            let title = scenes[next_index].get("title").and_then(Value::as_str).unwrap_or("");
            let now = chrono::Local::now().to_rfc3339();
            let log_text = if via.is_empty() || via == title {
                format!("推进到：{title}")
            } else {
                format!("推进到：{title}（{via}）")
            };
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": log_text }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!("👉 已推进。\n\n{}", render_scene(&state, next_index))
        }
        "search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if query.is_empty() {
                return "search 需要 query：要查的关键词".to_string();
            }
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(5).clamp(1, 10) as usize;
            let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
            let mut entries: Vec<(String, String, String, usize, String)> = Vec::new();
            for (index, item) in references.iter().enumerate() {
                let kind = item.get("kind").and_then(Value::as_str).unwrap_or("appendix");
                let title = item.get("title").and_then(Value::as_str).unwrap_or("");
                let body = item.get("body").and_then(Value::as_str).unwrap_or("").to_string();
                let chars = body.chars().count();
                entries.push((
                    "参考".to_string(),
                    format!("参考({})：{title}", reference_kind_label(kind)),
                    body,
                    chars,
                    format!("ref id={}", index + 1),
                ));
            }
            for (index, scene) in scenes.iter().enumerate() {
                let title = scene.get("title").and_then(Value::as_str).unwrap_or("");
                let body = scene.get("body").and_then(Value::as_str).unwrap_or("").to_string();
                let chars = body.chars().count();
                entries.push((
                    "场景".to_string(),
                    format!("第 {} 幕《{title}》", index + 1),
                    body,
                    chars,
                    format!("peek scene={}", index + 1),
                ));
            }

            let query_tokens = {
                let mut seen = std::collections::HashSet::new();
                tokenize(&query).into_iter().filter(|token| seen.insert(token.clone())).collect::<Vec<String>>()
            };
            let mut scored: Vec<(String, String, i64, i64, String, usize, String)> = Vec::new();
            for (order, (kind, label, body, chars, target)) in entries.iter().enumerate() {
                let hay = format!("{label} {body}");
                let hay_tokens: std::collections::HashSet<String> = tokenize(&hay).into_iter().collect();
                let mut score = 0i64;
                for token in &query_tokens {
                    if hay_tokens.contains(token) {
                        score += if token.chars().count() >= 2 { 2 } else { 1 };
                    }
                }
                if hay.contains(&query) {
                    score += 6;
                }
                if score <= 0 {
                    continue;
                }
                let body_chars: Vec<char> = body.chars().collect();
                let mut position = body.find(&query).map(|byte| body[..byte].chars().count());
                if position.is_none() {
                    if let Some(longest) = query_tokens
                        .iter()
                        .filter(|token| token.chars().count() >= 2)
                        .max_by_key(|token| token.chars().count())
                    {
                        position = body.find(longest.as_str()).map(|byte| body[..byte].chars().count());
                    }
                }
                let position = position.unwrap_or(0);
                let from = position.saturating_sub(40);
                let snippet = flatten(&body_chars.iter().skip(from).take(160).collect::<String>());
                let in_title_only = !body.contains(&query) && label.contains(&query);
                let mut decorated = format!(
                    "{}{}{}",
                    if from > 0 || in_title_only { "…" } else { "" },
                    snippet,
                    if from + 160 < body_chars.len() { "…" } else { "" }
                );
                if in_title_only {
                    decorated.push_str("（命中标题）");
                }
                scored.push((kind.clone(), label.clone(), score, order as i64, decorated, *chars, target.clone()));
            }
            if scored.is_empty() {
                return format!("🔍 剧本里没有找到「{query}」。换个词试试，或用 op=outline 看结构、op=refs 看参考目录。");
            }
            let total = scored.len();
            scored.sort_by(|a, b| b.2.cmp(&a.2).then(a.3.cmp(&b.3)));
            if offset >= total {
                return format!("「{query}」共命中 {total} 处，offset={offset} 超出范围。用 op=search query={query} offset=0 从头看。");
            }
            let page: Vec<(String, String, i64, i64, String, usize, String)> =
                scored.into_iter().skip(offset).take(limit).collect();
            let scene_hint = page.iter().find(|item| item.0 == "场景").map(|item| {
                format!("；读这一幕用 op={}（只读，不推进）", item.6)
            }).unwrap_or_default();
            let ref_hint = page.iter().find(|item| item.0 == "参考").map(|item| {
                format!("；读参考全文用 op={}", item.6)
            }).unwrap_or_default();
            let range = if total > page.len() {
                format!("，显示 {}–{}", offset + 1, offset + page.len())
            } else {
                String::new()
            };
            let mut out = vec![format!("🔍 「{query}」命中 {total} 处{range}{scene_hint}{ref_hint}")];
            for (kind, label, _score, _order, snippet, chars, _target) in &page {
                out.push(String::new());
                out.push(format!("[{kind}] {label}（{chars} 字）"));
                out.push(format!("…{snippet}"));
            }
            if offset + page.len() < total {
                out.push(String::new());
                out.push(format!(
                    "…还有 {} 处，用 op=search query={query} offset={} 继续。",
                    total - (offset + page.len()),
                    offset + page.len()
                ));
            }
            out.join("\n")
        }
        _ => format!("未知的 scene op：{op}"),
    }
}

fn deep_merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                deep_merge(base_map.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (slot, value) => {
            *slot = value.clone();
        }
    }
}

fn pool_of(card: &Value, key: &str) -> (i64, i64) {
    let pool = card.get(key);
    let cur = pool.and_then(|item| item.get("cur")).and_then(Value::as_i64).unwrap_or(0);
    let max = pool.and_then(|item| item.get("max")).and_then(Value::as_i64).unwrap_or(0);
    (cur, max)
}

fn apply_pool_delta(card: &mut Value, key: &str, delta: i64) -> i64 {
    let (cur, max) = pool_of(card, key);
    let next = cur + delta;
    let cap = if max > 0 { max } else { next.max(0) };
    let bounded = next.max(0).min(cap);
    if let Some(object) = card.as_object_mut() {
        object.insert(key.to_string(), json!({ "cur": bounded, "max": max }));
    }
    bounded
}

fn normalize_character(card: &mut Value) {
    let san_max_valid = card
        .get("san")
        .and_then(|pool| pool.get("max"))
        .and_then(Value::as_i64)
        .filter(|value| *value > 0);
    let max_san = san_max_valid
        .or_else(|| card.get("maxSan").and_then(Value::as_i64).filter(|value| *value > 0))
        .or_else(|| card.get("maxSanity").and_then(Value::as_i64).filter(|value| *value > 0))
        .or_else(|| card.get("sanity").and_then(Value::as_i64).filter(|value| *value > 0))
        .or_else(|| {
            card.get("attributes")
                .and_then(|attrs| attrs.get("pow").or_else(|| attrs.get("POW")))
                .and_then(Value::as_i64)
                .filter(|value| *value > 0)
        })
        .unwrap_or(50)
        .clamp(1, 99);
    let current = if san_max_valid.is_some() {
        card.get("san")
            .and_then(|pool| pool.get("cur"))
            .and_then(Value::as_i64)
            .unwrap_or(max_san)
            .clamp(0, max_san)
    } else {
        max_san
    };
    card["san"] = json!({ "cur": current, "max": max_san });

    for key in ["hp", "mp"] {
        if let Some(pool) = card.get(key).cloned() {
            if let (Some(max), Some(cur)) = (
                pool.get("max").and_then(Value::as_i64),
                pool.get("cur").and_then(Value::as_i64),
            ) {
                let max = max.max(1);
                card[key] = json!({ "cur": cur.clamp(0, max), "max": max });
            }
        }
    }
    if let Some(luck) = card.get("luck").and_then(Value::as_i64) {
        card["luck"] = json!(luck.max(0));
    }
    if let Some(object) = card.as_object_mut() {
        for legacy in ["sanity", "maxSan", "maxSanity", "maxSAN", "SAN", "Sanity"] {
            object.remove(legacy);
        }
    }
}

fn normalize_state_characters(state: &mut Value) {
    if let Some(characters) = state.get_mut("characters").and_then(Value::as_object_mut) {
        for card in characters.values_mut() {
            normalize_character(card);
        }
    }
}

fn default_character() -> Value {
    json!({
        "player": "",
        "playerId": "",
        "hp": { "cur": 10, "max": 10 },
        "san": { "cur": 50, "max": 50 },
        "mp": { "cur": 10, "max": 10 },
        "luck": 50,
        "cash": 0,
        "cashUnit": "$",
        "db": "",
        "attrs": {},
        "skills": {},
        "items": [],
        "weapons": [],
        "status": [],
    })
}

fn db_table_row(sum: i64) -> (String, i64) {
    const TABLE: [(i64, i64, &str, i64); 9] = [
        (2, 64, "-2", -2),
        (65, 84, "-1", -1),
        (85, 124, "0", 0),
        (125, 164, "+1D4", 1),
        (165, 204, "+1D6", 2),
        (205, 284, "+2D6", 3),
        (285, 364, "+3D6", 4),
        (365, 444, "+4D6", 5),
        (445, 524, "+5D6", 6),
    ];
    let sum = sum.max(2);
    for (min, max, db, build) in TABLE {
        if sum >= min && sum <= max {
            return (db.to_string(), build);
        }
    }
    let extra = (sum - 445) / 80;
    (format!("+{}D6", 5 + extra), 6 + extra)
}

fn movement_of(str_value: i64, dex: i64, siz: i64, age: i64) -> (i64, i64, i64) {
    let base = if str_value < siz && dex < siz {
        7
    } else if str_value > siz && dex > siz {
        9
    } else {
        8
    };
    let penalty = if age >= 80 {
        5
    } else if age >= 70 {
        4
    } else if age >= 60 {
        3
    } else if age >= 50 {
        2
    } else if age >= 40 {
        1
    } else {
        0
    };
    ((base - penalty).max(1), base, penalty)
}

struct Derived {
    hp: i64,
    mp: i64,
    san: i64,
    mov: i64,
    mov_base: i64,
    age_penalty: i64,
    db: String,
    build: i64,
    str_plus_siz: i64,
    attributes: Value,
    halves: Vec<(String, i64, i64)>,
}

fn derive(values: &Value) -> Derived {
    let get = |key: &str| -> i64 { values.get(key).and_then(Value::as_i64).unwrap_or(0) };
    let s = get("str");
    let c = get("con");
    let z = get("siz");
    let d = get("dex");
    let p = get("pow");
    let intel = get("int");
    let edu = get("edu");
    let app = get("app");
    let age = get("age");
    let (db, build) = db_table_row(s + z);
    let (mov, mov_base, age_penalty) = movement_of(s, d, z, age);
    let halves = vec![
        ("STR".to_string(), (s / 2).max(1), (s / 5).max(1)),
        ("CON".to_string(), (c / 2).max(1), (c / 5).max(1)),
        ("SIZ".to_string(), (z / 2).max(1), (z / 5).max(1)),
        ("DEX".to_string(), (d / 2).max(1), (d / 5).max(1)),
        ("POW".to_string(), (p / 2).max(1), (p / 5).max(1)),
        ("INT".to_string(), (intel / 2).max(1), (intel / 5).max(1)),
        ("EDU".to_string(), (edu / 2).max(1), (edu / 5).max(1)),
        ("APP".to_string(), (app / 2).max(1), (app / 5).max(1)),
    ];
    Derived {
        hp: (c + z) / 10,
        mp: p / 5,
        san: p,
        mov,
        mov_base,
        age_penalty,
        db,
        build,
        str_plus_siz: s + z,
        attributes: json!({
            "str": s, "con": c, "siz": z, "dex": d, "int": intel, "pow": p, "edu": edu, "app": app,
        }),
        halves,
    }
}

fn stamp(iso: &str) -> String {
    if iso.is_empty() {
        return "未知".to_string();
    }
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(iso) {
        return parsed.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string();
    }
    iso.to_string()
}

fn character_line(name: &str, character: &Value) -> String {
    if character.get("npc").and_then(Value::as_bool) == Some(true) {
        let (current, max) = pool_of(character, "hp");
        let ratio = if max > 0 { current as f64 / max as f64 } else { 0.0 };
        let state_label = if current <= 0 {
            "倒下"
        } else if ratio >= 1.0 {
            "未受伤"
        } else if ratio > 0.66 {
            "轻伤"
        } else if ratio > 0.33 {
            "重伤"
        } else {
            "摇摇欲坠"
        };
        let mut bits = vec!["NPC".to_string(), state_label.to_string()];
        if let Some(note) = character.get("note").and_then(Value::as_str) {
            if !note.is_empty() {
                bits.push(note.to_string());
            }
        }
        if let Some(status) = character.get("status").and_then(Value::as_array) {
            if !status.is_empty() {
                bits.push(format!("状态 {}", status.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、")));
            }
        }
        return format!("- {name}（{}）", bits.join(" · "));
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(player) = character.get("player").and_then(Value::as_str) {
        if !player.is_empty() {
            parts.push(format!("玩家 {player}"));
        }
    }
    if parts.is_empty() {
        if let Some(player_id) = character.get("playerId").and_then(Value::as_str) {
            if !player_id.is_empty() {
                let head: String = player_id.chars().take(8).collect();
                parts.push(format!("玩家 {head}…"));
            }
        }
    }
    for (label, key) in [("HP", "hp"), ("SAN", "san"), ("MP", "mp")] {
        if let Some(pool) = character.get(key).and_then(Value::as_object) {
            let current = pool.get("cur").and_then(Value::as_i64).unwrap_or(0);
            match pool.get("max").and_then(Value::as_i64) {
                Some(max) => parts.push(format!("{label} {current}/{max}")),
                None => parts.push(format!("{label} {current}")),
            }
        }
    }
    if let Some(luck) = character.get("luck").and_then(Value::as_i64) {
        parts.push(format!("幸运 {luck}"));
    }
    let credit = character
        .get("skillValues")
        .and_then(|skills| skills.get("信用评级"))
        .or_else(|| character.get("skills").and_then(|skills| skills.get("信用评级")))
        .and_then(Value::as_i64);
    if let Some(credit) = credit {
        parts.push(format!("信用评级 {credit}"));
    }
    if let Some(cash) = character.get("cash").and_then(Value::as_i64) {
        let unit = character.get("cashUnit").and_then(Value::as_str).unwrap_or("$");
        parts.push(format!("现金 {unit}{cash}"));
    }
    if let Some(db) = character.get("db").and_then(Value::as_str) {
        if !db.is_empty() {
            parts.push(format!("DB {db}"));
        }
    }
    if let Some(weapons) = character.get("weapons").and_then(Value::as_array) {
        if !weapons.is_empty() {
            let shown: Vec<String> = weapons
                .iter()
                .take(4)
                .map(|weapon| {
                    let name = weapon.get("name").and_then(Value::as_str).unwrap_or("?");
                    let damage = weapon.get("damage").and_then(Value::as_str).unwrap_or("");
                    format!("{name} {damage}").trim().to_string()
                })
                .collect();
            parts.push(format!("武器 {}{}", shown.join("、"), if weapons.len() > 4 { " 等" } else { "" }));
        }
    }
    if let Some(items) = character.get("items").and_then(Value::as_array) {
        if !items.is_empty() {
            parts.push(format!("物品 {}", items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、")));
        }
    }
    if let Some(status) = character.get("status").and_then(Value::as_array) {
        if !status.is_empty() {
            parts.push(format!("状态 {}", status.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、")));
        }
    }
    if parts.is_empty() {
        format!("- {name}")
    } else {
        format!("- {name}（{}）", parts.join(" · "))
    }
}

fn render_digest(state: &Value, with_log: bool) -> String {
    let mut lines = Vec::new();
    let scene_index = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0);
    let scene_count = state.get("sceneCount").and_then(Value::as_i64).unwrap_or(0);
    let scene = if scene_count > 0 {
        format!("{}/{}", (scene_index + 1).min(scene_count), scene_count)
    } else {
        "—".to_string()
    };
    let title = state.get("title").and_then(Value::as_str).unwrap_or("（未命名）");
    lines.push(format!("**战役**：{title}（场景 {scene}）"));
    if state.get("status").and_then(Value::as_str) == Some("finished") {
        let ending = state.get("ending").and_then(Value::as_str).unwrap_or("");
        lines.push(format!(
            "**状态**：已完结{}。不要再推进剧情、不要续写新内容。",
            if ending.is_empty() { String::new() } else { format!("——{ending}") }
        ));
    }
    match state.get("characters").and_then(Value::as_object) {
        Some(characters) if !characters.is_empty() => {
            lines.push("**角色**".to_string());
            for (name, character) in characters {
                lines.push(character_line(name, character));
            }
        }
        _ => lines.push("**角色**：还没有角色卡".to_string()),
    }
    let clues: Vec<String> = state
        .get("clues")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    lines.push(format!("**线索**：{}", if clues.is_empty() { "暂无".to_string() } else { clues.join("、") }));
    if let Some(pushes) = state.get("pushes").and_then(Value::as_object) {
        if !pushes.is_empty() {
            let parts: Vec<String> = pushes
                .iter()
                .map(|(where_text, info)| {
                    let skill = info.get("skill").and_then(Value::as_str).unwrap_or("");
                    let outcome = info.get("outcome").and_then(Value::as_str).unwrap_or("failure");
                    let tail = if outcome == "success" {
                        "成功".to_string()
                    } else {
                        match info.get("penalty").and_then(Value::as_str) {
                            Some(penalty) if !penalty.is_empty() => format!("失败，后果：{penalty}"),
                            _ => "失败".to_string(),
                        }
                    };
                    format!("{where_text}（{skill}·{tail}）")
                })
                .collect();
            lines.push(format!("**已孤注一掷**：{}", parts.join("，")));
        }
    }
    let flags: Vec<String> = state
        .get("flags")
        .and_then(Value::as_object)
        .map(|flags| flags.iter().map(|(key, value)| format!("{key}={value}")).collect())
        .unwrap_or_default();
    lines.push(format!("**旗标**：{}", if flags.is_empty() { "无".to_string() } else { flags.join("，") }));
    if with_log {
        if let Some(log) = state.get("log").and_then(Value::as_array) {
            let recent: Vec<&Value> = log.iter().rev().take(8).collect();
            if !recent.is_empty() {
                lines.push("**最近进展**".to_string());
                for entry in recent.into_iter().rev() {
                    let at = entry.get("at").and_then(Value::as_str).unwrap_or("");
                    let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("- {} {text}", stamp(at)));
                }
            }
        }
    }
    lines.join("\n")
}

fn weapon_capacity(rulebook: &Path, name: &str) -> Option<String> {
    let conn = open_rulebook(rulebook).ok()?;
    conn.query_row(
        "SELECT COALESCE(capacity, '') FROM weapons WHERE name LIKE ? ORDER BY (name = ?) DESC LIMIT 1",
        [format!("%{name}%"), name.to_string()],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

fn spell_info(rulebook: &Path, name: &str) -> Option<(String, String, String, String)> {
    let conn = open_rulebook(rulebook).ok()?;
    let mut statement = conn
        .prepare("SELECT name, COALESCE(cost_mp, ''), COALESCE(cost_san, ''), COALESCE(cost_raw, '') FROM spells WHERE name LIKE ? LIMIT 20")
        .ok()?;
    let rows: Vec<(String, String, String, String)> = statement
        .query_map([format!("%{name}%")], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .ok()?
        .filter_map(Result::ok)
        .collect();
    rows.iter()
        .find(|row| row.0 == name)
        .or_else(|| rows.iter().find(|row| row.0.contains(name) || name.contains(&row.0)))
        .cloned()
}

fn characters_of(state: &Value) -> serde_json::Map<String, Value> {
    state.get("characters").and_then(Value::as_object).cloned().unwrap_or_default()
}

fn missing_character(name: &str, characters: &serde_json::Map<String, Value>) -> String {
    format!(
        "角色「{name}」还不存在，先用 op=patch 建卡。现有角色：{}",
        if characters.is_empty() { "无".to_string() } else { characters.keys().cloned().collect::<Vec<_>>().join("、") }
    )
}

fn state_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let reference = args.get("campaign").and_then(Value::as_str).unwrap_or("");
    let (id, mut state) = match load_campaign(ctx.data_dir, ctx.session_id, reference) {
        Ok(item) => item,
        Err(error) => return format!("状态工具失败：{error}"),
    };
    normalize_state_characters(&mut state);
    let now = chrono::Local::now().to_rfc3339();

    match op {
        "read" => render_digest(&state, true),
        "patch" => {
            let Some(patch) = args.get("patch").filter(|value| value.is_object()) else {
                return "patch 需要一个对象，例如 {\"characters\":{...}}".to_string();
            };
            const PROTECTED: [&str; 5] = ["id", "createdAt", "scenario", "scenarioId", "scenarioCount"];
            let forbidden: Vec<&str> = patch
                .as_object()
                .map(|map| map.keys().map(String::as_str).filter(|key| PROTECTED.contains(key)).collect())
                .unwrap_or_default();
            if !forbidden.is_empty() {
                return format!("这些字段不允许通过 patch 修改：{}", forbidden.join("、"));
            }
            deep_merge(&mut state, patch);
            let keys = patch.as_object().map(|map| map.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("状态更新：{}", keys.join("、")) }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!("✅ 已更新 {}\n\n{}", keys.join("、"), render_digest(&state, false))
        }
        "delta" => {
            let name = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if name.is_empty() {
                return "delta 需要 character 参数".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&name).cloned() else {
                return missing_character(&name, &characters);
            };
            let mut card = card_value;
            let mut changes: Vec<String> = Vec::new();
            for key in ["hp", "san", "mp"] {
                if let Some(value) = args.get(key).and_then(Value::as_i64) {
                    if value == 0 {
                        continue;
                    }
                    let before = pool_of(&card, key).0;
                    let after = apply_pool_delta(&mut card, key, value);
                    changes.push(format!("{} {before} → {after}", key.to_uppercase()));
                }
            }
            if let Some(luck) = args.get("luck").and_then(Value::as_i64) {
                if luck != 0 {
                    let current = card.get("luck").and_then(Value::as_i64).unwrap_or(0);
                    let next = (current + luck).max(0);
                    card["luck"] = json!(next);
                    changes.push(format!("幸运 → {next}"));
                }
            }
            if let Some(items) = args.get("items").and_then(Value::as_array) {
                if !items.is_empty() {
                    let mut current: Vec<Value> = card.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                    current.extend(items.clone());
                    card["items"] = json!(current);
                    changes.push(format!("获得 {}", items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、")));
                }
            }
            if let Some(remove) = args.get("removeItems").and_then(Value::as_array) {
                if !remove.is_empty() {
                    let removed: Vec<&str> = remove.iter().filter_map(Value::as_str).collect();
                    let current: Vec<Value> = card
                        .get("items")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|item| item.as_str().map(|text| !removed.contains(&text)).unwrap_or(true))
                        .collect();
                    card["items"] = json!(current);
                    changes.push(format!("失去 {}", removed.join("、")));
                }
            }
            if let Some(status) = args.get("status").and_then(Value::as_array) {
                card["status"] = json!(status);
                let text = status.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、");
                changes.push(format!("状态 {}", if text.is_empty() { "无".to_string() } else { text }));
            }
            if let Some(unit) = args.get("cashUnit").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()) {
            card["cashUnit"] = json!(unit);
        }
        if let Some(cash) = args.get("cash").and_then(Value::as_i64) {
            if cash != 0 {
                let before = card.get("cash").and_then(Value::as_i64).unwrap_or(0);
                let raw = before + cash;
                let after = raw.max(0);
                card["cash"] = json!(after);
                let unit = card.get("cashUnit").and_then(Value::as_str).unwrap_or("$").to_string();
                if cash > 0 {
                    changes.push(format!("存入 {unit}{cash}，现金 {unit}{before} → {unit}{after}"));
                } else {
                    changes.push(format!("支出 {unit}{}，现金 {unit}{before} → {unit}{after}", -cash));
                }
                if raw < 0 {
                    changes.push("现金不足，已扣至 0".to_string());
                }
            }
        }
        if changes.is_empty() {
                return "delta 没有任何变化：至少给 hp/san/mp/luck/items/removeItems/status 之一".to_string();
            }
            if let Some(clue) = args.get("clue").and_then(Value::as_str).map(str::trim) {
                if !clue.is_empty() {
                    let mut clues: Vec<Value> = state.get("clues").and_then(Value::as_array).cloned().unwrap_or_default();
                    clues.push(json!(clue));
                    state["clues"] = json!(clues);
                }
            }
            characters.insert(name.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("{name}：{}", changes.join("；")) }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!("✅ {name}：{}\n\n{}", changes.join("；"), render_digest(&state, false))
        }
        "derive" => {
            let mut values = serde_json::Map::new();
            for key in ["str", "con", "siz", "dex", "int", "pow", "edu", "app", "age"] {
                if let Some(value) = args.get(key).and_then(Value::as_i64) {
                    values.insert(key.to_string(), json!(value));
                }
            }
            if values.is_empty() {
                return "derive 至少需要一组属性（str/con/siz/dex/int/pow/edu/app）".to_string();
            }
            let d = derive(&Value::Object(values));
            let halves = d
                .halves
                .iter()
                .filter(|(_, half, _)| *half > 0)
                .map(|(key, half, fifth)| format!("{key} {half}/{fifth}"))
                .collect::<Vec<_>>()
                .join("、");
            let mut lines = vec![
                format!("📋 派生属性（STR+SIZ = {}，伤害加值表 p37）", d.str_plus_siz),
                format!(
                    "生命值 {}｜魔法值 {}｜理智值 {}｜移动 {}{}",
                    d.hp,
                    d.mp,
                    d.san,
                    d.mov,
                    if d.age_penalty > 0 {
                        format!("（基础 {}，年龄 -{}）", d.mov_base, d.age_penalty)
                    } else {
                        String::new()
                    }
                ),
                format!("伤害加值 {}｜体格 {}", d.db, d.build),
                format!("半值/五分之一值：{}", if halves.is_empty() { "无".to_string() } else { halves }),
            ];
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !who.is_empty() {
                let mut characters = characters_of(&state);
                let Some(card_value) = characters.get(&who).cloned() else {
                    return missing_character(&who, &characters);
                };
                let mut card = card_value;
                let mut attributes = card.get("attributes").cloned().unwrap_or(json!({}));
                deep_merge(&mut attributes, &d.attributes);
                card["attributes"] = attributes;
                card["hp"] = json!({ "cur": d.hp, "max": d.hp });
                card["mp"] = json!({ "cur": d.mp, "max": d.mp });
                let (san_cur, _) = pool_of(&card, "san");
                let san_cur = if card.get("san").and_then(|pool| pool.get("cur")).and_then(Value::as_i64).is_none() {
                    d.san
                } else {
                    san_cur
                };
                card["san"] = json!({ "cur": san_cur, "max": d.san.min(99) });
                card["db"] = json!(d.db);
                card["build"] = json!(d.build);
                card["mov"] = json!(d.mov);
                characters.insert(who.clone(), card);
                state["characters"] = json!(characters);
                if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                    return format!("保存失败：{error}");
                }
                lines.push(format!(
                    "已写入角色卡「{who}」：HP {}、MP {}、MOV {}、DB {}、体格 {}",
                    d.hp, d.mp, d.mov, d.db, d.build
                ));
            }
            lines.join("\n")
        }
        "damage" => {
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if who.is_empty() {
                return "damage 需要 character 参数".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&who).cloned() else {
                return missing_character(&who, &characters);
            };
            let mut card = card_value;
            let amount = args.get("amount").and_then(Value::as_f64).unwrap_or(0.0);
            if !amount.is_finite() || amount <= 0.0 {
                return "damage 需要正数 amount".to_string();
            }
            let amount = amount as i64;
            let (before, max_hp) = pool_of(&card, "hp");
            let after = apply_pool_delta(&mut card, "hp", -amount);
            let mut lines = Vec::new();
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or("").trim().to_string();
            lines.push(format!(
                "🎲 伤害{}：{amount} 点｜{who} HP {before} → {after}{}",
                if reason.is_empty() { String::new() } else { format!("（{reason}）") },
                if max_hp > 0 { format!("/{max_hp}") } else { String::new() }
            ));
            let mut status: std::collections::BTreeSet<String> = card
                .get("status")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let major = max_hp > 0 && amount * 2 >= max_hp;
            if major {
                status.insert("重伤".to_string());
            }
            let mut dying = false;
            if after == 0 {
                status.insert("昏迷".to_string());
                if status.contains("重伤") {
                    status.insert("濒死".to_string());
                    dying = true;
                }
            }
            let con = args
                .get("con")
                .and_then(Value::as_i64)
                .or_else(|| card.get("attributes").and_then(|value| value.get("con")).and_then(Value::as_i64))
                .or_else(|| card.get("attributes").and_then(|value| value.get("CON")).and_then(Value::as_i64))
                .or_else(|| card.get("con").and_then(Value::as_i64))
                .unwrap_or(0);
            if dying {
                let con_roll = dice::roll_dice("1d100", dice::RollOptions::default())
                    .map(|roll| roll.total)
                    .unwrap_or(0);
                let survived = con > 0 && con_roll <= con;
                if !survived {
                    status.insert("死亡".to_string());
                }
                lines.push(format!(
                    "🩸 体质检定：1d100 = {con_roll}｜CON {} → {}",
                    if con > 0 { con.to_string() } else { "未记录".to_string() },
                    if survived { "成功，暂时撑住" } else { "失败，当场死亡" }
                ));
                lines.push(if survived {
                    "（濒死：每轮结束时还要再做一次体质检定，失败即死；只有急救能稳定）".to_string()
                } else {
                    "（角色已死亡）".to_string()
                });
            } else if major {
                lines.push("（重伤：单次伤害已达最大生命值的一半，打上重伤标记）".to_string());
            }
            card["status"] = json!(status.iter().cloned().collect::<Vec<_>>());
            lines.push(format!(
                "状态：{}",
                if status.is_empty() { "正常".to_string() } else { status.iter().cloned().collect::<Vec<_>>().join("、") }
            ));
            characters.insert(who.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("{who}：受到 {amount} 点伤害（{reason}）HP {before} → {after}") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            lines.join("\n")
        }
        "san" => {
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if who.is_empty() {
                return "san 需要 character 参数".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&who).cloned() else {
                return missing_character(&who, &characters);
            };
            let mut card = card_value;
            let (current, _) = pool_of(&card, "san");
            let check_roll = dice::roll_dice("1d100", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
            let success = check_roll <= current;
            let expr = args
                .get(if success { "successLoss" } else { "failureLoss" })
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let expr = if expr.is_empty() { "0".to_string() } else { expr };
            let loss = if expr == "0" {
                0
            } else {
                dice::roll_dice(&expr, dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(0)
            };
            let before = current;
            let after = apply_pool_delta(&mut card, "san", -loss);
            let mut lines = vec![format!(
                "🎲 SAN 检定：1d100 = {check_roll}｜当前 SAN {before} → {}｜损失 {expr} = {loss}｜SAN {before} → {after}",
                if success { "成功" } else { "失败" }
            )];
            if loss >= 5 {
                let intel = args
                    .get("int")
                    .and_then(Value::as_i64)
                    .or_else(|| card.get("attributes").and_then(|value| value.get("int")).and_then(Value::as_i64))
                    .or_else(|| card.get("attributes").and_then(|value| value.get("INT")).and_then(Value::as_i64))
                    .unwrap_or(0);
                let int_roll = dice::roll_dice("1d100", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                let understood = intel > 0 && int_roll <= intel;
                if understood {
                    let hours = dice::roll_dice("1d10", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                    lines.push(format!(
                        "🧠 智力检定：1d100 = {int_roll}｜INT {intel} → 通过：理解了遭遇，陷入临时性疯狂 {hours} 小时"
                    ));
                    lines.push("（临时疯狂：用 trpg_table 的 name=madness 掷疯狂发作，或用 name=madness_summary 走总结症状）".to_string());
                } else {
                    lines.push(format!(
                        "🧠 智力检定：1d100 = {int_roll}｜INT {} → 失败：心智自我保护，抑制了这段记忆，不进入疯狂",
                        if intel > 0 { intel.to_string() } else { "未记录".to_string() }
                    ));
                }
            }
            if loss > 0 && before > 0 && loss * 5 >= before {
                lines.push("⚠️ 单次损失已达当前理智的 1/5 或更多：触发不定期疯狂（持续到条件解除，具体见规则书 p357）".to_string());
            }
            if before > 0 && after == 0 {
                lines.push("⚠️ SAN 已归零：永久疯狂，角色退出调查员行列".to_string());
            }
            characters.insert(who.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("{who}：SAN 检定 {}，损失 {loss}，SAN {before} → {after}", if success { "成功" } else { "失败" }) }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            lines.join("\n")
        }
        "note" => {
            let clue = args.get("clue").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let note = args.get("note").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if clue.is_empty() && note.is_empty() {
                return "note 需要 note 或 clue 参数".to_string();
            }
            if !clue.is_empty() {
                let mut clues: Vec<Value> = state.get("clues").and_then(Value::as_array).cloned().unwrap_or_default();
                clues.push(json!(clue));
                state["clues"] = json!(clues);
            }
            let entry = [note.clone(), if clue.is_empty() { String::new() } else { format!("发现线索：{clue}") }]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("；");
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": entry }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let clues_len = state.get("clues").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0);
            format!("✅ 已记录{}", if clue.is_empty() { String::new() } else { format!("，线索现在有 {clues_len} 条") })
        }
        "weapon" => {
            let character_name = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if character_name.is_empty() {
                return "weapon 需要 character 参数（角色名）".to_string();
            }
            let Some(weapon) = args.get("weapon") else {
                return "weapon 需要一个带 name 的对象，例如 {\"name\":\"霰弹枪\",\"damage\":\"2D6\"}".to_string();
            };
            let weapon_name = weapon.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if weapon_name.is_empty() {
                return "weapon 需要一个带 name 的对象，例如 {\"name\":\"霰弹枪\",\"damage\":\"2D6\"}".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&character_name).cloned() else {
                return missing_character(&character_name, &characters);
            };
            let mut card = card_value;
            let mut entry = serde_json::Map::new();
            entry.insert("name".to_string(), json!(weapon_name));
            entry.insert("damage".to_string(), json!(weapon.get("damage").and_then(Value::as_str).unwrap_or("").trim()));
            if let Some(attacks) = weapon.get("attacks") {
                if !attacks.is_null() {
                    entry.insert("attacks".to_string(), json!(attacks.to_string()));
                }
            }
            if let Some(malfunction) = weapon.get("malfunction") {
                if !malfunction.is_null() {
                    entry.insert("malfunction".to_string(), json!(malfunction.as_i64().unwrap_or(0)));
                }
            }
            if let Some(note) = weapon.get("note").and_then(Value::as_str) {
                if !note.is_empty() {
                    entry.insert("note".to_string(), json!(note));
                }
            }
            let entry = Value::Object(entry);
            let mut weapons: Vec<Value> = card.get("weapons").and_then(Value::as_array).cloned().unwrap_or_default();
            match weapons.iter().position(|item| item.get("name").and_then(Value::as_str) == Some(weapon_name.as_str())) {
                Some(index) => weapons[index] = entry.clone(),
                None => weapons.push(entry.clone()),
            }
            card["weapons"] = json!(weapons);
            let damage = entry.get("damage").and_then(Value::as_str).unwrap_or("");
            let db = card.get("db").and_then(Value::as_str).unwrap_or("");
            let damage_text = if damage.is_empty() {
                "未写伤害骰".to_string()
            } else {
                format!("伤害 {damage}{}", if db.is_empty() { String::new() } else { format!(" + DB {db}") })
            };
            characters.insert(character_name.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("{character_name} 武器：{weapon_name}（{damage_text}）") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!(
                "✅ {character_name} 已有武器 {weapon_name}（{damage_text}）\n\n{}",
                render_digest(&state, false)
            )
        }
        "round" => {
            let mut combat = state.get("combat").filter(|value| value.is_object()).cloned().unwrap_or(json!({}));
            let round = combat.get("round").and_then(Value::as_i64).unwrap_or(0) + 1;
            combat["round"] = json!(round);
            combat["defenses"] = json!({});
            state["combat"] = combat;
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!(
                "⚔️ 第 {round} 轮开始：本轮防御计数已清零。\n（寡不敌众 p91：用完防御的人，之后受到的近战攻击获得一个奖励骰；远程不适用）"
            )
        }
        "defend" => {
            let defender = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if defender.is_empty() {
                return "defend 需要 character：谁用了闪避或反击".to_string();
            }
            let times = args.get("times").and_then(Value::as_i64).unwrap_or(1).max(1);
            let per_round = args.get("attacksPerRound").and_then(Value::as_i64).unwrap_or(1).max(1);
            let mut combat = state.get("combat").filter(|value| value.is_object()).cloned().unwrap_or(json!({ "round": 1 }));
            let mut defenses = combat
                .get("defenses")
                .filter(|value| value.is_object())
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let used = defenses.get(&defender).and_then(Value::as_i64).unwrap_or(0) + times;
            defenses.insert(defender.clone(), json!(used));
            combat["defenses"] = json!(defenses);
            if combat.get("round").is_none() {
                combat["round"] = json!(1);
            }
            state["combat"] = combat;
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let left = (per_round - used).max(0);
            let mut lines = vec![format!("🛡 {defender} 本轮已用防御 {used}/{per_round}")];
            if left == 0 {
                lines.push("→ 本轮对该角色的**后续近战攻击**获得一个奖励骰（远程攻击不适用，p91）。".to_string());
            } else {
                lines.push(format!("→ 还能防御 {left} 次；现在还不算寡不敌众。"));
            }
            lines.join("\n")
        }
        "ammo" => {
            let shooter = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if shooter.is_empty() {
                return "ammo 需要 character".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&shooter).cloned() else {
                return format!(
                    "角色「{shooter}」还不存在。现有角色：{}",
                    if characters.is_empty() { "无".to_string() } else { characters.keys().cloned().collect::<Vec<_>>().join("、") }
                );
            };
            let weapon_name = args.get("weapon").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if weapon_name.is_empty() {
                return "ammo 需要 weapon：用 trpg_weapon 查到的那把枪的名字".to_string();
            }
            let capacity_text = weapon_capacity(ctx.rulebook, &weapon_name).unwrap_or_default();
            let capacity: Option<i64> = capacity_text
                .chars()
                .collect::<String>()
                .split(|ch: char| !ch.is_ascii_digit())
                .find(|part| !part.is_empty())
                .and_then(|part| part.parse().ok());
            let Some(capacity) = capacity else {
                return format!(
                    "「{weapon_name}」的装弹量不是数字（原文：{}），这类武器请手动记弹药。",
                    if capacity_text.is_empty() { "未收录".to_string() } else { capacity_text }
                );
            };
            let mut card = card_value;
            let mut ammo = card.get("ammo").filter(|value| value.is_object()).and_then(Value::as_object).cloned().unwrap_or_default();
            let reload = args.get("reload").and_then(Value::as_bool).unwrap_or(false);
            let shots = args.get("shots").and_then(Value::as_i64).unwrap_or(1).max(1);
            let current = if reload { capacity } else { ammo.get(&weapon_name).and_then(Value::as_i64).unwrap_or(capacity) };
            let next = if reload { capacity } else { (current - shots).max(0) };
            ammo.insert(weapon_name.clone(), json!(next));
            card["ammo"] = json!(ammo);
            characters.insert(shooter.clone(), card);
            state["characters"] = json!(characters);
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let mut lines = if reload {
                vec![format!("🔁 {shooter} · {weapon_name}：换弹完成，{next}/{capacity}")]
            } else {
                vec![format!("🔫 {shooter} · {weapon_name}：{current}/{capacity} → 射击 {shots} 发 → 剩 {next}/{capacity}")]
            };
            if next == 0 {
                lines.push("⚠️ 打空了，下一轮要用 op=ammo reload=true 换弹（换弹占一个行动）。".to_string());
            }
            if capacity_text.contains('/') {
                lines.push(format!("（原文装弹量是 {capacity_text}，这里按第一种弹匣 {capacity} 发计。）"));
            }
            lines.join("\n")
        }
        "growth" => {
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if who.is_empty() {
                return "growth 需要 character".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&who).cloned() else {
                return format!(
                    "角色「{who}」还不存在。现有角色：{}",
                    if characters.is_empty() { "无".to_string() } else { characters.keys().cloned().collect::<Vec<_>>().join("、") }
                );
            };
            let mut card = card_value;
            let marked: Vec<String> = args
                .get("skills")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::trim).filter(|item| !item.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            let supplied = args.get("skillValues").filter(|value| value.is_object()).cloned().unwrap_or(json!({}));
            let mut skills = card.get("skills").filter(|value| value.is_object()).and_then(Value::as_object).cloned().unwrap_or_default();
            const EXCLUDED: [&str; 2] = ["克苏鲁神话", "信用评级"];
            let mut lines = vec![format!("📈 幕间成长：{who}")];
            let skipped: Vec<&String> = marked.iter().filter(|name| EXCLUDED.contains(&name.as_str())).collect();
            if !skipped.is_empty() {
                lines.push(format!("（{} 永远不获得成长标记，已跳过）", skipped.iter().map(|name| name.as_str()).collect::<Vec<_>>().join("、")));
            }
            let list: Vec<String> = marked.into_iter().filter(|name| !EXCLUDED.contains(&name.as_str())).collect();
            let luck_check = args.get("luckCheck").and_then(Value::as_bool).unwrap_or(false);
            if list.is_empty() && !luck_check {
                return "growth 需要 skills（这次有成长标记的技能名），或者把 luckCheck 设为 true 只做幸运增强。".to_string();
            }
            let mut expert = false;
            for name in &list {
                let raw = supplied
                    .get(name)
                    .and_then(Value::as_i64)
                    .or_else(|| skills.get(name).and_then(Value::as_i64))
                    .unwrap_or(0);
                let value = raw.max(0);
                let rolled = dice::roll_dice("1d100", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                if rolled > value || rolled > 95 {
                    let inc = dice::roll_dice("1d10", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                    let grown = value + inc;
                    skills.insert(name.clone(), json!(grown));
                    if grown >= 90 {
                        expert = true;
                    }
                    lines.push(format!("- {name} {value}% → 1D100 = {rolled:02} → 成长 +{inc} → {grown}%"));
                } else {
                    skills.insert(name.clone(), json!(value));
                    if value >= 90 {
                        expert = true;
                    }
                    lines.push(format!("- {name} {value}% → 1D100 = {rolled:02} → 未成长"));
                }
            }
            if luck_check {
                let luck = card.get("luck").and_then(Value::as_i64).unwrap_or(0).max(0);
                let rolled = dice::roll_dice("1d100", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                if rolled > luck {
                    let inc = dice::roll_dice("1d10", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(1);
                    card["luck"] = json!(luck + inc);
                    lines.push(format!("- 幸运 {luck} → 1D100 = {rolled:02} → +{inc} → {}", luck + inc));
                } else {
                    lines.push(format!("- 幸运 {luck} → 1D100 = {rolled:02} → 未增长"));
                }
            }
            if expert {
                let gain = dice::roll_dice("2d6", dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(2);
                let (san_cur, san_max) = pool_of(&card, "san");
                let max = if san_max > 0 { san_max } else { 99 };
                let current = (san_cur + gain).min(max);
                card["san"] = json!({ "cur": current, "max": max });
                lines.push(format!("- 技能已达 90%+：当前理智 +{gain} → {current}/{max}（p80）"));
            } else {
                lines.push("- 没有 90%+ 的技能，理智不变".to_string());
            }
            card["skills"] = json!(skills);
            characters.insert(who, card);
            state["characters"] = json!(characters);
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            lines.join("\n")
        }
        "npc" => {
            let npc_name = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if npc_name.is_empty() {
                return "npc 需要 character：NPC 的名字".to_string();
            }
            let mut characters = characters_of(&state);
            let existing = characters.get(&npc_name).cloned();
            let is_new = !existing.as_ref().map(|value| value.is_object()).unwrap_or(false);
            let mut card = if is_new { default_character() } else { existing.unwrap() };
            card["npc"] = json!(true);
            let mut set_pool = |key: &str, max_value: i64| {
                let max = max_value.max(1);
                let keep = if is_new {
                    max
                } else {
                    card.get(key).and_then(|pool| pool.get("cur")).and_then(Value::as_i64).unwrap_or(max)
                };
                card[key] = json!({ "cur": keep.min(max), "max": max });
            };
            if let Some(value) = args.get("hp").and_then(Value::as_i64) {
                set_pool("hp", value);
            }
            if let Some(value) = args.get("san").and_then(Value::as_i64) {
                set_pool("san", value);
            }
            if let Some(value) = args.get("mp").and_then(Value::as_i64) {
                set_pool("mp", value);
            }
            if let Some(luck) = args.get("luck").and_then(Value::as_i64) {
                card["luck"] = json!(luck.max(0));
            }
            if let Some(note) = args.get("note").and_then(Value::as_str) {
                if !note.trim().is_empty() {
                    card["note"] = json!(note.trim());
                }
            }
            characters.insert(npc_name.clone(), card.clone());
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("登记 NPC：{npc_name}") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let (_, hp_max) = pool_of(&card, "hp");
            let (_, san_max) = pool_of(&card, "san");
            format!(
                "👤 已登记 NPC「{npc_name}」：HP {hp_max}｜SAN {}\n（摘要与玩家面前只显示状态——未受伤/轻伤/重伤/摇摇欲坠/倒下，不报数字）",
                if san_max > 0 { san_max.to_string() } else { "—".to_string() }
            )
        }
        "spell" => {
            let caster = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let spell_name = args.get("spell").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if caster.is_empty() || spell_name.is_empty() {
                return "spell 需要 character 与 spell".to_string();
            }
            let mut characters = characters_of(&state);
            let Some(card_value) = characters.get(&caster).cloned() else {
                return format!(
                    "角色「{caster}」还不存在。现有角色：{}",
                    if characters.is_empty() { "无".to_string() } else { characters.keys().cloned().collect::<Vec<_>>().join("、") }
                );
            };
            let mut card = card_value;
            let known = spell_info(ctx.rulebook, &spell_name);
            let known_mp: Option<i64> = known
                .as_ref()
                .and_then(|item| item.1.chars().collect::<String>().split(|ch: char| !ch.is_ascii_digit()).find(|part| !part.is_empty()).and_then(|part| part.parse().ok()));
            let mp_cost = args.get("mpCost").and_then(Value::as_i64).unwrap_or_else(|| known_mp.unwrap_or(0)).max(0);
            let san_expression = args
                .get("sanCost")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .or_else(|| known.as_ref().and_then(|item| if item.2.is_empty() { None } else { Some(item.2.clone()) }))
                .unwrap_or_default();
            let (mp_cur, mp_max) = pool_of(&card, "mp");
            if mp_cost > mp_cur {
                return format!("{caster} 的魔法值不够：当前 MP {mp_cur}，这个法术要 {mp_cost}。");
            }
            let mp_next = mp_cur - mp_cost;
            card["mp"] = json!({ "cur": mp_next, "max": mp_max });
            let mut lines = vec![format!("🔮 {caster} 施放《{spell_name}》")];
            lines.push(format!("- MP {mp_cur} → {mp_next}{}", if mp_max > 0 { format!("/{mp_max}") } else { String::new() }));
            if !san_expression.is_empty() {
                let has_dice = san_expression.to_lowercase().contains('d');
                let loss = if has_dice {
                    dice::roll_dice(&san_expression, dice::RollOptions::default()).map(|roll| roll.total).unwrap_or(0)
                } else {
                    san_expression.parse::<i64>().unwrap_or(0).max(0)
                };
                if loss > 0 {
                    let (san_cur, san_max) = pool_of(&card, "san");
                    let san_next = (san_cur - loss).max(0);
                    card["san"] = json!({ "cur": san_next, "max": if san_max > 0 { san_max } else { 99 } });
                    lines.push(format!("- SAN {san_cur} → {san_next}（-{loss}，{san_expression}）"));
                } else {
                    lines.push(format!("- SAN 消耗按原文：{san_expression}（不是骰子写法，请按规则书手动结算）"));
                }
            }
            if let Some(note) = args.get("note").and_then(Value::as_str) {
                if !note.trim().is_empty() {
                    lines.push(format!("- 备注：{}", note.trim()));
                }
            }
            characters.insert(caster.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("{caster} 施放《{spell_name}》（MP -{mp_cost}）") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            lines.join("\n")
        }
        "push" => {
            let where_text = args.get("pushContext").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if where_text.is_empty() {
                return "push 需要 pushContext，例如「杰弗逊·询问墓地」".to_string();
            }
            let skill = args.get("skill").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let skill = if skill.is_empty() { "未指明技能".to_string() } else { skill };
            let outcome = if args.get("outcome").and_then(Value::as_str) == Some("success") { "success" } else { "failure" };
            let mut pushes = state.get("pushes").filter(|value| value.is_object()).and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(existing) = pushes.get(&where_text).cloned() {
                let was = if existing.get("outcome").and_then(Value::as_str) == Some("success") { "成功" } else { "失败" };
                let existing_skill = existing.get("skill").and_then(Value::as_str).unwrap_or("");
                return format!(
                    "❌「{where_text}」已经孤注一掷过了（{existing_skill}·{was}）。同一情形只能孤注一掷一次，不能再试。如果玩家还想继续，只能换别的思路，或者接受这条路已经走不通。"
                );
            }
            let penalty = args.get("penalty").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let mut entry = serde_json::Map::new();
            entry.insert("skill".to_string(), json!(skill));
            entry.insert("outcome".to_string(), json!(outcome));
            entry.insert("at".to_string(), json!(now));
            if !penalty.is_empty() {
                entry.insert("penalty".to_string(), json!(penalty));
            }
            pushes.insert(where_text.clone(), Value::Object(entry));
            state["pushes"] = json!(pushes);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("孤注一掷：{where_text}（{skill}·{}）{}", if outcome == "success" { "成功" } else { "失败" }, if penalty.is_empty() { String::new() } else { format!("；后果：{penalty}") }) }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let tail = if outcome == "success" {
                "成功，可以给到信息。".to_string()
            } else if penalty.is_empty() {
                "失败，记得按剧本加重后果。".to_string()
            } else {
                format!("失败，后果已记：{penalty}。")
            };
            format!("✅ 已登记孤注一掷：{where_text}（{skill}）{tail}\n\n{}", render_digest(&state, false))
        }
        "ending" => {
            let summary = args.get("ending").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if summary.is_empty() {
                return "ending 需要一句话概括结局，例如 ending: \"你烧掉账本，代价是被所有人遗忘\"".to_string();
            }
            if state.get("status").and_then(Value::as_str) == Some("finished") {
                return format!(
                    "这个战役已经完结过了（结局：{}），不用重复收尾。",
                    state.get("ending").and_then(Value::as_str).unwrap_or("")
                );
            }
            state["status"] = json!("finished");
            state["ending"] = json!(summary);
            state["finishedAt"] = json!(now);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("完结：{summary}") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!(
                "🎬 战役已完结：{summary}\n\n从现在起不要再推进剧情、不要续写新一幕。玩家再说话只做回顾与后日谈；想重开就用 trpg_begin 的 op=list。\n\n{}",
                render_digest(&state, true)
            )
        }
        "bind" => {
            let character_name = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if character_name.is_empty() {
                return "bind 需要 character 参数（角色名）".to_string();
            }
            let player_id = args.get("playerId").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if player_id.is_empty() {
                return "bind 需要 playerId：群消息 \u{60}[昵称 (openid)]\u{60} 括号里那串 openid".to_string();
            }
            if player_id.chars().any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch)) {
                return format!("playerId 看起来是昵称（{player_id}），要填 openid，即群消息括号里的那串字母数字");
            }
            if player_id.chars().count() < 8 {
                return "playerId 太短，不像 openid".to_string();
            }
            let mut characters = characters_of(&state);
            if !characters.contains_key(&character_name) {
                return missing_character(&character_name, &characters);
            }
            let mut released: Vec<String> = Vec::new();
            for (name, other) in characters.iter_mut() {
                if name != &character_name && other.get("playerId").and_then(Value::as_str) == Some(player_id.as_str()) {
                    other["playerId"] = json!("");
                    released.push(name.clone());
                }
            }
            let mut card = characters.get(&character_name).cloned().unwrap();
            card["playerId"] = json!(player_id);
            if let Some(player) = args.get("player").and_then(Value::as_str) {
                if !player.trim().is_empty() {
                    card["player"] = json!(player.trim());
                }
            }
            let who = card
                .get("player")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}…", player_id.chars().take(8).collect::<String>()));
            characters.insert(character_name.clone(), card);
            state["characters"] = json!(characters);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("绑定：{who} → {character_name}") }));
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let released_text = if released.is_empty() {
                String::new()
            } else {
                format!("\n已从 {} 解绑（同一玩家只玩一个角色）。", released.join("、"))
            };
            format!("✅ {who} 现在扮演 {character_name}{released_text}\n\n{}", render_digest(&state, false))
        }
        _ => format!(
            "未知的 op：{op}（可用 read / patch / delta / note / weapon / ending / bind / push / damage / san / derive / round / defend / ammo / growth / npc / spell）"
        ),
    }
}

fn rule_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let Ok(conn) = open_rulebook(ctx.rulebook) else {
        return "规则库不可用（rulebook.db 缺失）".to_string();
    };
    if op == "list" {
        let title: String = conn
            .query_row("SELECT COALESCE((SELECT value FROM meta WHERE key = 'book_title'), (SELECT value FROM meta WHERE key = 'title'), '规则书')", [], |row| row.get(0))
            .unwrap_or_else(|_| "规则书".to_string());
        let pages: i64 = conn.query_row("SELECT COUNT(*) FROM pages", [], |row| row.get(0)).unwrap_or(0);
        return format!("📚 《{title}》（{pages} 页）");
    }
    if op == "topics" {
        let Ok(mut statement) = conn.prepare("SELECT name, page FROM rule_tables ORDER BY page LIMIT 80") else {
            return "读取主题目录失败".to_string();
        };
        let rows: Vec<(String, Option<i64>)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        let mut lines = vec!["📑 主题目录：".to_string()];
        for (name, page) in rows {
            lines.push(format!("- {name}（p{}）", page.unwrap_or(0)));
        }
        return lines.join("\n");
    }

    let title: String = conn
        .query_row("SELECT COALESCE((SELECT value FROM meta WHERE key = 'book_title'), (SELECT value FROM meta WHERE key = 'title'), '规则书')", [], |row| row.get(0))
        .unwrap_or_else(|_| "规则书".to_string());

    if op == "read" {
        let from = args.get("from").and_then(Value::as_i64).unwrap_or(0);
        let to = args.get("to").and_then(Value::as_i64).filter(|to| *to >= from).unwrap_or(from);
        if from < 1 {
            return "read 需要 from（起始页）".to_string();
        }
        let Ok(mut statement) = conn.prepare("SELECT page, text FROM pages WHERE page BETWEEN ? AND ? ORDER BY page") else {
            return "读取失败".to_string();
        };
        let rows: Vec<(i64, String)> = statement
            .query_map([from, to], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        if rows.is_empty() {
            return format!("《{title}》没有第 {from}-{to} 页。");
        }
        let body = rows
            .iter()
            .map(|(page, text)| format!("【第 {page} 页】\n{text}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let chars: Vec<char> = body.chars().collect();
        let clipped = if chars.len() > 12000 {
            format!("{}\n…（超出部分已截断，请缩小页范围）", chars[..12000].iter().collect::<String>())
        } else {
            body
        };
        return clipped;
    }

    if op != "search" {
        return format!("未知的 rule op：{op}");
    }
    let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if query.is_empty() {
        return "search 需要 query 参数".to_string();
    }
    let Ok(mut statement) = conn.prepare("SELECT page, text FROM pages ORDER BY page") else {
        return "读取规则书失败".to_string();
    };
    let pages: Vec<(i64, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    if pages.is_empty() {
        return format!("《{title}》里没有检索到「{query}」。换个说法，或用 op=topics 看目录。");
    }

    let query_tokens: Vec<String> = {
        let mut seen = std::collections::HashSet::new();
        tokenize(&query).into_iter().filter(|token| seen.insert(token.clone())).collect()
    };
    let index: Vec<std::collections::HashSet<String>> = pages
        .iter()
        .map(|(_, text)| tokenize(text).into_iter().collect())
        .collect();
    let total = pages.len() as f64;
    let mut scores: std::collections::HashMap<usize, f64> = std::collections::HashMap::new();
    for token in &query_tokens {
        let df = index.iter().filter(|set| set.contains(token)).count();
        if df == 0 {
            continue;
        }
        let idf = (1.0 + total / df as f64).ln();
        let weight = if token.chars().count() >= 2 { idf } else { idf * 0.35 };
        for (position, set) in index.iter().enumerate() {
            if set.contains(token) {
                *scores.entry(position).or_insert(0.0) += weight;
            }
        }
    }
    if scores.is_empty() {
        return format!("《{title}》里没有检索到「{query}」。换个说法，或用 op=topics 看目录。");
    }
    let mut ranked: Vec<(usize, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    let mut lines = vec![format!("《{title}》检索「{query}」：")];
    for (position, score) in ranked.into_iter().take(5) {
        let (page, text) = &pages[position];
        let snippet = snippet_tokens(text, &query_tokens, 160);
        lines.push(format!("- p{page}（相关度 {}）：{snippet}", fmt_score(score)));
    }
    lines.push(String::new());
    lines.push("需要完整上下文就 op=read from=<页码> to=<页码+1>。".to_string());
    lines.join("\n")
}

struct ScenarioData {
    slug: String,
    title: String,
    summary: String,
    scenes: Vec<Value>,
    references: Vec<Value>,
    links: Vec<Value>,
}

fn load_scenario(data_dir: &Path, reference: &str) -> Result<ScenarioData, String> {
    let _ = crate::scenario_io::migrate_link_columns(data_dir);
    let conn = Connection::open_with_flags(
        data_dir.join("scenarios.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|error| format!("打开剧本库失败：{error}"))?;
    let reference = reference.trim();
    let row: Option<(i64, String, String, String)> = if reference.is_empty() {
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM scenarios", [], |row| row.get(0))
            .unwrap_or(0);
        if total == 0 {
            return Err("还没有剧本。把剧本 .md 放进剧本目录，或用 text 参数传入剧本正文。".to_string());
        }
        if total > 1 {
            let titles: Vec<String> = conn
                .prepare("SELECT title FROM scenarios ORDER BY title")
                .map(|mut statement| {
                    statement
                        .query_map([], |row| row.get::<_, String>(0))
                        .map(|rows| rows.filter_map(Result::ok).collect())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            return Err(format!("有多个剧本，请用 scenario 指定：{}", titles.join("、")));
        }
        conn.query_row(
            "SELECT id, slug, title, COALESCE(summary, '') FROM scenarios ORDER BY title LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .ok()
    } else {
        conn.query_row(
            "SELECT id, slug, title, COALESCE(summary, '') FROM scenarios
             WHERE slug = ? OR title LIKE ? ORDER BY title LIMIT 1",
            [reference, &format!("%{reference}%")],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .ok()
    };
    let Some((id, slug, title, summary)) = row else {
        return Err(format!("找不到剧本：{reference}"));
    };

    let mut scenes_statement = conn
        .prepare("SELECT ordinal, title, COALESCE(summary, ''), COALESCE(kind, 'scene'), COALESCE(role, 'main'), COALESCE(body, '') FROM scenes WHERE scenario_id = ? ORDER BY ordinal")
        .map_err(|error| error.to_string())?;
    let scenes: Vec<Value> = scenes_statement
        .query_map([id], |row| {
            Ok(json!({
                "ordinal": row.get::<_, i64>(0)?,
                "title": row.get::<_, String>(1)?,
                "summary": row.get::<_, String>(2)?,
                "kind": row.get::<_, String>(3)?,
                "role": row.get::<_, String>(4)?,
                "body": row.get::<_, String>(5)?,
            }))
        })
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .collect();

    let mut refs_statement = conn
        .prepare("SELECT ordinal, title, COALESCE(kind, 'appendix'), COALESCE(body, ''), COALESCE(chars, 0) FROM scenario_refs WHERE scenario_id = ? ORDER BY ordinal")
        .map_err(|error| error.to_string())?;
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
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .collect();

    let mut links_statement = conn
        .prepare("SELECT from_ordinal, to_ordinal, COALESCE(label, ''), COALESCE(condition, ''), COALESCE(source, ''), COALESCE(to_title, ''), COALESCE(to_hint, ''), COALESCE(to_kind, 'scene'), COALESCE(to_ref, '') FROM scene_links WHERE scenario_id = ? ORDER BY from_ordinal, rowid")
        .map_err(|error| error.to_string())?;
    let links: Vec<Value> = links_statement
        .query_map([id], |row| {
            Ok(json!({
                "from_ordinal": row.get::<_, i64>(0)?,
                "to_ordinal": row.get::<_, i64>(1)?,
                "label": row.get::<_, String>(2)?,
                "condition": row.get::<_, String>(3)?,
                "source": row.get::<_, String>(4)?,
                "to_title": row.get::<_, String>(5)?,
                "to_hint": row.get::<_, String>(6)?,
                "to_kind": row.get::<_, String>(7)?,
                "to_ref": row.get::<_, String>(8)?,
            }))
        })
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .collect();

    Ok(ScenarioData { slug, title, summary, scenes, references, links })
}

fn short_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|item| item.as_nanos()).unwrap_or(0);
    format!("{:04x}", (nanos as u64) & 0xffff)
}

fn slugify(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        if ch.is_alphanumeric() || ch > '\u{2e80}' {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}


async fn begin_ai(ctx: &ToolContext<'_>, args: &Value) -> String {
    let Some(llm) = ctx.llm else {
        return "当前环境没有 llm 服务，无法用 AI 解析。".to_string();
    };
    let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
    let targets: Vec<(String, String)> = if all {
        list_scenario_refs(ctx.data_dir)
            .into_iter()
            .filter(|(slug, _)| {
                scenario_io::read_scenario_file(ctx.data_dir, slug).is_some()
                    || scenario_io::scenario_raw(ctx.data_dir, slug).is_some()
            })
            .collect()
    } else {
        let reference = args.get("scenario").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if reference.is_empty() {
            return "ai 需要 scenario（或 all=true 处理全部）".to_string();
        }
        let refs = list_scenario_refs(ctx.data_dir);
        match refs
            .iter()
            .find(|(slug, _)| slug == &reference)
            .or_else(|| refs.iter().find(|(_, title)| title.contains(&reference)))
            .cloned()
        {
            Some(item) => vec![item],
            None => return format!("找不到剧本：{reference}"),
        }
    };
    if targets.is_empty() {
        return "没有可解析的剧本（都找不到原始 .md）。".to_string();
    }
    let mut lines = vec![format!(
        "AI 解析完成（模型 {}/{}，{} 个剧本）",
        llm.provider,
        llm.model,
        targets.len()
    )];
    for (slug, title) in targets {
        let Some(markdown) = scenario_io::read_scenario_file(ctx.data_dir, &slug)
            .or_else(|| scenario_io::scenario_raw(ctx.data_dir, &slug))
        else {
            lines.push(format!("🤖 **{title}**：找不到原始 .md"));
            continue;
        };
        let settings = crate::scenario_ai::AiSettings {
            base_url: &llm.base_url,
            api_key: &llm.api_key,
            model: &llm.model,
        };
        let window = ctx
        .llm
        .and_then(|llm| llm.context_window)
        .unwrap_or_else(crate::extract::default_context_window);
    let configured_max = ctx.llm.and_then(|llm| llm.max_output);
    let whole_book = std::env::var("TRPG_EXTRACT_MODE").map(|mode| mode == "whole").unwrap_or(false);
    match crate::extract::extract_scenario_with_agent(ctx.http, settings, &markdown, &title, window, configured_max, whole_book).await {
            Ok(result) => match scenario_io::upsert_from_agent(
                ctx.data_dir,
                &slug,
                &title,
                &markdown,
                &result.scenes,
                &result.references,
                &result.links,
            ) {
                Ok((scene_count, ref_count, _link_count)) => lines.push(format!(
                    "🤖 **{title}**：{scene_count} 幕 ｜ {ref_count} 段参考 ｜ 丢弃 {} 段",
                    result.dropped
                )),
                Err(error) => lines.push(format!("🤖 **{title}**：写入失败 {error}")),
            },
            Err(error) => lines.push(format!("🤖 **{title}**：解析失败 {error}")),
        }
    }
    lines.join("\n")
}

fn list_scenario_refs(data_dir: &Path) -> Vec<(String, String)> {
    let Ok(conn) = Connection::open_with_flags(data_dir.join("scenarios.db"), OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    conn.prepare("SELECT slug, title FROM scenarios ORDER BY title")
        .ok()
        .map(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn campaign_rows(data_dir: &Path) -> Vec<(String, String, Value)> {
    let Ok(conn) = Connection::open_with_flags(data_dir.join("saves.db"), OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    conn.prepare("SELECT id, title, state FROM campaigns ORDER BY updated_at DESC")
        .ok()
        .map(|mut statement| {
            statement
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let state: String = row.get(2)?;
                    Ok((id, title, serde_json::from_str::<Value>(&state).unwrap_or(json!({}))))
                })
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn begin_tool(ctx: &ToolContext, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "list" => {
            let scenarios = list_scenario_refs(ctx.data_dir);
            let campaigns = campaign_rows(ctx.data_dir);
            let mut lines = vec![
                format!("**剧本目录**：{}", ctx.data_dir.join("scenarios").display()),
                String::new(),
            ];
            if scenarios.is_empty() {
                lines.push("还没有剧本。把剧本 .md 文件放进上面的目录即可。".to_string());
            } else {
                lines.push(format!(
                    "**剧本 {} 个**：{}",
                    scenarios.len(),
                    scenarios.iter().map(|(_, title)| title.clone()).collect::<Vec<_>>().join("、")
                ));
                lines.push(String::new());
                lines.push("**可用剧本**".to_string());
                for (slug, title) in &scenarios {
                    lines.push(format!("- {title}（{slug}）"));
                }
            }
            lines.push(String::new());
            lines.push("**存档**".to_string());
            if campaigns.is_empty() {
                lines.push("还没有战役。".to_string());
            } else {
                for (id, title, state) in campaigns {
                    let scene_index = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0);
                    let scene_count = state.get("sceneCount").and_then(Value::as_i64).unwrap_or(0);
                    let progress = if scene_count > 0 {
                        format!(" 第 {}/{} 幕", scene_index + 1, scene_count)
                    } else {
                        String::new()
                    };
                    let tag = if state.get("status").and_then(Value::as_str) == Some("finished") {
                        let ending = state.get("ending").and_then(Value::as_str).unwrap_or("结局未记");
                        format!(" · 已完结（{ending}）")
                    } else {
                        String::new()
                    };
                    let owner = state.get("owner").and_then(Value::as_str).unwrap_or("");
                    let owner_tag = if owner.is_empty() {
                        " · 未认领"
                    } else if owner == ctx.session_id {
                        " · 本会话"
                    } else {
                        " · 其它会话"
                    };
                    let characters = state.get("characters").and_then(Value::as_object).map(|map| map.len()).unwrap_or(0);
                    let updated = state.get("updatedAt").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!(
                        "- {title}（{id}）{progress}{tag}{owner_tag} · {characters} 位角色 · 更新于 {}",
                        stamp(updated)
                    ));
                }
            }
            lines.push(String::new());
            lines.push(format!(
                "**素材目录**：{}（地图、玩家笔记放这里，用 trpg_handout 取用）",
                ctx.data_dir.join("handouts").display()
            ));
            lines.join("\n")
        }
        "start" => {
            let inline = args.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let (scenario, source_label) = if !inline.is_empty() {
                let title_hint = args.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let title_hint = if title_hint.is_empty() { "临时剧本".to_string() } else { title_hint };
                let parsed = match scenario_io::parse_scenario(&inline, &title_hint) {
                    Ok(parsed) => parsed,
                    Err(error) => return format!("开局失败：{error}"),
                };
                let saved = match scenario_io::upsert_scenario(ctx.data_dir, &parsed.title, &inline) {
                    Ok(saved) => saved,
                    Err(error) => return format!("保存剧本失败：{error}"),
                };
                let scenes: Vec<Value> = parsed
                    .scenes
                    .iter()
                    .map(|(title, body)| json!({ "title": title, "body": body }))
                    .collect();
                let references: Vec<Value> = parsed
                    .references
                    .iter()
                    .map(|(title, body)| json!({ "title": title, "body": body, "kind": "appendix" }))
                    .collect();
                (
                    ScenarioData {
                        slug: saved.slug.clone(),
                        title: parsed.title,
                        summary: parsed.summary,
                        scenes,
                        references,
                        links: Vec::new(),
                    },
                    saved.slug,
                )
            } else {
                let reference = args.get("scenario").and_then(Value::as_str).unwrap_or("");
                match load_scenario(ctx.data_dir, reference) {
                    Ok(scenario) => {
                        let label = scenario.slug.clone();
                        (scenario, label)
                    }
                    Err(error) => return format!("开局失败：{error}"),
                }
            };
            if scenario.scenes.is_empty() {
                return "这个剧本没有场景数据，无法开局。".to_string();
            }
            let now = chrono::Local::now().to_rfc3339();
            let id = format!(
                "{}-{}",
                slugify(&scenario.title).chars().take(24).collect::<String>(),
                short_id()
            );
            let scene_count = scenario.scenes.len() as i64;
            let mut state = json!({
                "id": id,
                "title": scenario.title,
                "owner": ctx.session_id,
                "scenarioId": source_label,
                "scenarioTitle": scenario.title,
                "summary": scenario.summary,
                "sceneIndex": 0,
                "sceneCount": scene_count,
                "round": 1,
                "status": "active",
                "pushes": {},
                "createdAt": now,
                "updatedAt": now,
                "characters": {},
                "flags": {},
                "clues": [],
                "notes": [],
                "log": [],
            });
            state["scenario"] = json!({
                "summary": scenario.summary,
                "scenes": scenario.scenes,
                "references": scenario.references,
                "links": scenario.links,
            });
            state["visited"] = json!([0]);
            if let Some(log) = state.get_mut("log").and_then(Value::as_array_mut) {
                log.push(json!({ "at": now, "text": format!("开局：{}", scenario.title) }));
            }
            let Ok(conn) = Connection::open(ctx.data_dir.join("saves.db")) else {
                return "打开存档库失败".to_string();
            };
            let text = serde_json::to_string(&state).unwrap_or_default();
            let archive_id = state.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let inserted = conn.execute(
                "INSERT INTO campaigns (id, title, scenario_id, owner, status, round, scene_index, scene_count, ending, created_at, updated_at, state)
                 VALUES (?, ?, ?, ?, 'active', 1, 0, ?, '', ?, ?, ?)",
                rusqlite::params![
                    archive_id,
                    scenario.title,
                    source_label,
                    ctx.session_id,
                    scene_count,
                    now,
                    now,
                    text
                ],
            );
            if let Err(error) = inserted {
                return format!("写入存档失败：{error}");
            }
            scenario_io::write_pointer(ctx.data_dir, ctx.session_id, &archive_id).ok();

            let mut lines = vec![format!("🎭 **{}** 开局（战役 id：`{}`）", scenario.title, archive_id)];
            if !scenario.summary.is_empty() {
                lines.push(String::new());
                lines.push("**引子**".to_string());
                lines.push(clip_section(&scenario.summary));
            }
            for reference in &scenario.references {
                let title = reference.get("title").and_then(Value::as_str).unwrap_or("");
                let body = reference.get("body").and_then(Value::as_str).unwrap_or("");
                lines.push(String::new());
                lines.push(format!("**{title}**（备团参考，不要直接念给玩家）"));
                lines.push(clip_section(body));
            }
            let outline = scenario
                .scenes
                .iter()
                .enumerate()
                .map(|(index, scene)| {
                    format!("{}. {}", index + 1, scene.get("title").and_then(Value::as_str).unwrap_or(""))
                })
                .collect::<Vec<_>>()
                .join("\n");
            lines.push(String::new());
            lines.push(format!("**剧本结构**（共 {} 幕，一次只推进一幕）", scenario.scenes.len()));
            lines.push(outline);
            lines.push(String::new());
            lines.push(render_scene(&state, 0));
            lines.push(String::new());
            lines.push("下一步：先请玩家建卡（用 trpg_state 的 patch 写入 characters），或直接开始第一幕。".to_string());
            lines.join("\n")
        }
        "resume" => {
            let reference = args.get("campaign").and_then(Value::as_str).unwrap_or("");
            let (id, state) = match load_campaign(ctx.data_dir, ctx.session_id, reference) {
                Ok(item) => item,
                Err(error) => return format!("继续失败：{error}"),
            };
            scenario_io::write_pointer(ctx.data_dir, ctx.session_id, &id).ok();
            let title = state.get("title").and_then(Value::as_str).unwrap_or("");
            let mut lines = vec![format!("🎭 继续 **{title}**（战役 id：`{id}`）"), String::new()];
            if state.get("status").and_then(Value::as_str) == Some("finished") {
                let ending = state.get("ending").and_then(Value::as_str).unwrap_or("");
                lines.push(format!(
                    "⚠️ 这个战役已经完结{}：不要续写剧情，只做回顾与后日谈。",
                    if ending.is_empty() { String::new() } else { format!("（{ending}）") }
                ));
                lines.push(String::new());
            }
            lines.push(render_digest(&state, true));
            let scene_index = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
            if !scene_list(&state).is_empty() {
                lines.push(String::new());
                lines.push(render_scene(&state, scene_index));
            }
            lines.join("\n")
        }
        "attach" => {
            let reference = args.get("campaign").and_then(Value::as_str).unwrap_or("").trim();
            if reference.is_empty() {
                return "attach 需要 campaign：要接管的存档 id 或标题".to_string();
            }
            match scenario_io::claim_campaign(ctx.data_dir, ctx.session_id, reference) {
                Ok(state) => {
                    let id = state.get("id").and_then(Value::as_str).unwrap_or("");
                    let title = state.get("title").and_then(Value::as_str).unwrap_or("");
                    format!("📎 已接管 **{title}**（战役 id：`{id}`）\n\n{}", render_digest(&state, true))
                }
                Err(error) => format!("接管失败：{error}"),
            }
        }
        "clear" => {
            let Some(pointer) = scenario_io::read_pointer(ctx.data_dir, ctx.session_id) else {
                return "本会话还没有存档，不需要清。".to_string();
            };
            match load_campaign(ctx.data_dir, ctx.session_id, &pointer) {
                Err(_) => {
                    scenario_io::clear_session_save(ctx.data_dir, ctx.session_id).ok();
                    "本会话的存档已经不存在，绑定指针已清除。".to_string()
                }
                Ok((id, state)) => {
                    if args.get("confirm").and_then(Value::as_bool) != Some(true) {
                        let title = state.get("title").and_then(Value::as_str).unwrap_or("");
                        let characters = state.get("characters").and_then(Value::as_object).map(|map| map.len()).unwrap_or(0);
                        let scene_index = state.get("sceneIndex").and_then(Value::as_i64).unwrap_or(0);
                        let logs = state.get("log").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0);
                        return format!(
                            "⚠️ 将要删除本聊天的存档：**{title}**（战役 id：`{id}`）\n包含 {characters} 位角色、第 {} 幕、{logs} 条记录。\n\n这个操作不可撤销。确认要删就再调用一次，并带上 confirm=true。",
                            scene_index + 1
                        );
                    }
                    match scenario_io::clear_session_save(ctx.data_dir, ctx.session_id) {
                        Ok((_, removed)) if removed.is_empty() => {
                            "本会话的存档已经不存在，绑定指针已清除。".to_string()
                        }
                        Ok((title, removed)) => format!(
                            "🗑 已删除存档 **{title}**（战役 id：`{removed}`）。现在可以用 op=start 开新局。"
                        ),
                        Err(error) => error,
                    }
                }
            }
        }
        "index" => match scenario_io::sync_index(ctx.data_dir) {
            Ok((scenarios, scenes, references, file)) => format!(
                "📇 已重建剧本库：**{scenarios}** 个剧本 ｜ {scenes} 幕 ｜ {references} 段参考\n（文件：`{file}`）"
            ),
            Err(error) => format!("重建失败：{error}"),
        },
        _ => format!("未知的 op：{op}（可用 list / start / attach / resume / clear / index / ai）"),
    }
}

fn weapon_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let Ok(conn) = open_rulebook(ctx.rulebook) else {
        return "规则书库不可用（rulebook.db 缺失），暂时查不了武器表。".to_string();
    };
    struct Weapon {
        name: String,
        category: String,
        skill: String,
        damage: String,
        impale: bool,
        range: String,
        per_round: String,
        capacity: String,
        malfunction: Option<i64>,
        era: Option<String>,
        price_1920s: Option<String>,
        price_modern: Option<String>,
    }
    let Ok(mut statement) = conn.prepare(
        "SELECT name, category, COALESCE(skill, ''), COALESCE(damage, ''), COALESCE(impale, 0), COALESCE(range, ''), COALESCE(per_round, ''), COALESCE(capacity, ''), malfunction, era, price_1920s, price_modern FROM weapons",
    ) else {
        return "读取武器表失败".to_string();
    };
    let all: Vec<Weapon> = statement
        .query_map([], |row| {
            Ok(Weapon {
                name: row.get(0)?,
                category: row.get(1)?,
                skill: row.get(2)?,
                damage: row.get(3)?,
                impale: row.get::<_, i64>(4)? != 0,
                range: row.get(5)?,
                per_round: row.get(6)?,
                capacity: row.get(7)?,
                malfunction: row.get(8)?,
                era: row.get(9)?,
                price_1920s: row.get(10)?,
                price_modern: row.get(11)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();

    let fmt = |weapon: &Weapon| -> String {
        let mut bits = vec![weapon.skill.clone(), format!("伤害 {}", weapon.damage)];
        if weapon.impale {
            bits.push("贯穿".to_string());
        }
        if !weapon.range.is_empty() {
            bits.push(format!("射程 {}", weapon.range));
        }
        if !weapon.per_round.is_empty() {
            bits.push(format!("每轮 {}", weapon.per_round));
        }
        if !weapon.capacity.is_empty() {
            bits.push(format!("装弹 {}", weapon.capacity));
        }
        if let Some(malfunction) = weapon.malfunction {
            bits.push(format!("故障 {malfunction}"));
        }
        if let Some(price) = &weapon.price_1920s {
            bits.push(format!(
                "价格 1920s {price} / 现代 {}",
                weapon.price_modern.clone().unwrap_or_default()
            ));
        }
        if let Some(era) = &weapon.era {
            bits.push(format!("时代 {era}"));
        }
        format!("- {}：{}", weapon.name, bits.join("｜"))
    };

    if op == "list" {
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
        let rows: Vec<&Weapon> = all
            .iter()
            .filter(|weapon| match kind {
                "melee" => weapon.category != "firearms",
                "firearm" => weapon.category == "firearms",
                _ => true,
            })
            .collect();
        return format!(
            "内置武器 {} 条（规则书 p371-375）：\n{}",
            rows.len(),
            rows.iter().map(|weapon| fmt(weapon)).collect::<Vec<_>>().join("\n")
        );
    }
    if op != "lookup" {
        return "weapon 的 op 只能是 lookup 或 list".to_string();
    }
    let query = args.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if query.is_empty() {
        return "lookup 需要 name".to_string();
    }
    let hits: Vec<&Weapon> = all.iter().filter(|weapon| weapon.name.contains(&query)).take(20).collect();
    if hits.is_empty() {
        return format!(
            "内置武器表里没有「{query}」。可以用 trpg_rule 的 op=read from=371 to=372 读原表，或按 p371 的数值补进角色卡。"
        );
    }
    format!(
        "{}\n（数据取自规则书 p371-375 表XVII；76 把枪械全部带射程/每轮/装弹/故障值/价格，其中爆炸物 16 条为对照原书人工核对补录）",
        hits.iter().map(|weapon| fmt(weapon)).collect::<Vec<_>>().join("\n")
    )
}

fn spell_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let Ok(conn) = open_rulebook(ctx.rulebook) else {
        return "规则书库不可用".to_string();
    };
    let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let pattern = if name.is_empty() { "%".to_string() } else { format!("%{name}%") };
    let Ok(mut statement) = conn.prepare(
        "SELECT name, page, COALESCE(cost_raw, ''), COALESCE(cast_time, ''), COALESCE(aliases, '[]') FROM spells
         WHERE name LIKE ? ORDER BY name LIMIT 200",
    ) else {
        return "读取法术表失败".to_string();
    };
    let rows: Vec<(String, Option<i64>, String, String, String)> = statement
        .query_map([pattern], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return format!("没有找到法术「{name}」。");
    }
    let mut lines = vec![if name.is_empty() {
        format!("📖 内置法术 {} 条：", rows.len())
    } else {
        format!("📖 法术匹配「{name}」：")
    }];
    for (name, page, cost, cast_time, aliases) in rows.iter().take(60) {
        let alias_list: Vec<String> = serde_json::from_str(aliases).unwrap_or_default();
        let mut bits = vec![format!("p{}", page.unwrap_or(0))];
        if !cost.is_empty() { bits.push(format!("消耗 {cost}")); }
        if !cast_time.is_empty() { bits.push(format!("施法用时 {cast_time}")); }
        let alias_note = if alias_list.is_empty() { String::new() } else { format!("｜别名 {}", alias_list.join("、")) };
        lines.push(format!("- {name}：{}{alias_note}", bits.join(" ｜ ")));
    }
    lines.join("\n")
}

fn initiative_tool(args: &Value) -> String {
    let entries = match args.get("entries").and_then(Value::as_array) {
        Some(entries) if !entries.is_empty() => entries.clone(),
        _ => return "initiative 需要 entries（至少一个参战者）".to_string(),
    };
    let rank_of = |level: &str| -> i64 {
        match level {
            "大成功" => 5,
            "极难成功" => 4,
            "困难成功" => 3,
            "普通成功" => 2,
            "失败" => 1,
            _ => 0,
        }
    };
    let mut rolled: Vec<(String, i64, i64, bool, i64, String, i64)> = Vec::new();
    for entry in &entries {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if name.is_empty() {
            return "每个参战者都要有 name".to_string();
        }
        let dex = entry.get("dex").and_then(Value::as_i64).unwrap_or(0);
        if dex <= 0 {
            return format!("{name} 缺少有效的 dex");
        }
        let fight = entry.get("fight").and_then(Value::as_i64).unwrap_or(0);
        let armed = entry.get("armed").and_then(Value::as_bool).unwrap_or(false);
        let options = dice::RollOptions { bonus_dice: if armed { 1 } else { 0 }, ..Default::default() };
        let rolled_value = match dice::roll_dice("1d100", options) {
            Ok(value) => value,
            Err(error) => return error,
        };
        let check = match dice::describe_check(rolled_value.total, dex as f64, "regular") {
            Ok(check) => check,
            Err(error) => return error,
        };
        let rank = rank_of(check.level);
        rolled.push((name, dex, fight, armed, rolled_value.total, check.level.to_string(), rank));
    }
    rolled.sort_by(|a, b| {
        b.6.cmp(&a.6)
            .then(b.1.cmp(&a.1))
            .then(b.2.cmp(&a.2))
            .then(a.0.cmp(&b.0))
    });
    let mut lines = vec!["🎲 先攻检定（敏捷检定，规则书 p105）".to_string()];
    for (name, dex, _fight, armed, roll, level, _rank) in &rolled {
        let extra = if level == "大成功" {
            "（大成功：第一次攻击获得一个奖励骰）"
        } else if level == "大失败" {
            "（大失败：失去第一次攻击机会）"
        } else {
            ""
        };
        let armed_note = if *armed { "（枪械已就绪，奖励骰已计入）" } else { "" };
        lines.push(format!("- {name}：敏捷 {dex} → 1d100 = {roll} → {level}{extra}{armed_note}"));
    }
    let order = rolled.iter().map(|item| item.0.as_str()).collect::<Vec<_>>().join(",");
    lines.push(String::new());
    lines.push(format!(
        "顺序：{}",
        rolled.iter().map(|item| format!("{}（{}）", item.0, item.5)).collect::<Vec<_>>().join(" → ")
    ));
    lines.push(format!("trpg_turn order={order}"));
    lines.join("\n")
}

fn roll_expression(expression: &str) -> Result<i64, String> {
    let text = expression.trim().to_lowercase().replace(' ', "");
    let Some((count_text, sides_text)) = text.split_once('d') else {
        return Err(format!("无法解析骰子表达式：{expression}"));
    };
    let count: u32 = if count_text.is_empty() {
        1
    } else {
        count_text.parse().map_err(|_| format!("无法解析骰子表达式：{expression}"))?
    };
    let sides: u32 = sides_text.parse().map_err(|_| format!("无法解析骰子表达式：{expression}"))?;
    if count == 0 || count > 100 || sides < 2 {
        return Err(format!("骰子表达式无效：{expression}"));
    }
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|item| item.as_nanos() as u64)
        .unwrap_or(1);
    seed ^= std::process::id() as u64;
    let mut total = 0i64;
    for _ in 0..count {
        total += (next_random(&mut seed) % sides + 1) as i64;
    }
    Ok(total)
}

fn table_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let Ok(conn) = open_rulebook(ctx.rulebook) else {
        return "规则库不可用".to_string();
    };
    let has_tables = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'tables'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .unwrap_or(false);
    if !has_tables {
        return "规则库缺少 tables 表。请运行 node tools/build/build-tables-db.mjs 重新生成 rulebook.db。".to_string();
    }

    if op == "list" {
        let Ok(mut statement) = conn.prepare("SELECT id, label, dice, source, entries FROM tables ORDER BY label") else {
            return "读取 tables 表失败".to_string();
        };
        let rows: Vec<(String, String, String, String, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        let mut lines = vec![format!("🎲 可用随机表 {} 张：", rows.len())];
        for (id, label, dice, source, entries) in rows {
            let count = serde_json::from_str::<Vec<Value>>(&entries).map(|items| items.len()).unwrap_or(0);
            lines.push(format!("- {label}（{id}）｜{dice}｜{count} 条｜{source}"));
        }
        return lines.join("\n");
    }

    let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return "roll 需要 name".to_string();
    }
    let row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT id, label, dice, source, entries FROM tables WHERE id = ? OR label LIKE ? ORDER BY label LIMIT 1",
            [name, &format!("%{name}%")],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .ok();
    let Some((id, label, dice, source, entries)) = row else {
        return format!("没有找到随机表「{name}」。");
    };
    let roll = match roll_expression(&dice) {
        Ok(value) => value,
        Err(error) => return format!("表「{label}」的骰子无效：{error}"),
    };
    let list: Vec<Value> = serde_json::from_str(&entries).unwrap_or_default();
    let entry = list
        .iter()
        .find(|item| item.get("num").and_then(Value::as_i64) == Some(roll));
    let Some(entry) = entry else {
        return format!(
            "🎲 {label}｜{dice} = {roll} → 该编号在表中缺失（共 {} 条）",
            list.len()
        );
    };
    let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
    format!("🎲 {label}（{id}）｜{dice} = {roll}｜{source}\n结果：{text}")
}

fn handout_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let campaign = args.get("campaign").and_then(Value::as_str).unwrap_or("");
    let (title, scenario_id) = if campaign.trim().is_empty() {
        match load_campaign(ctx.data_dir, ctx.session_id, "") {
            Ok((_, state)) => (
                state.get("title").and_then(Value::as_str).unwrap_or("当前战役").to_string(),
                state.get("scenarioId").and_then(Value::as_str).unwrap_or("").to_string(),
            ),
            Err(_) => ("当前战役".to_string(), String::new()),
        }
    } else {
        match load_campaign(ctx.data_dir, ctx.session_id, campaign) {
            Ok((_, state)) => (
                state.get("title").and_then(Value::as_str).unwrap_or("当前战役").to_string(),
                state.get("scenarioId").and_then(Value::as_str).unwrap_or("").to_string(),
            ),
            Err(_) => ("当前战役".to_string(), campaign.to_string()),
        }
    };
    let root = ctx.data_dir.join("handouts");
    let mut dirs = vec![root.join("_common")];
    if !scenario_id.is_empty() {
        dirs.insert(0, root.join(&scenario_id));
    }
    let mut items: Vec<(String, PathBuf, u64)> = Vec::new();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue; };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                items.push((name, path, size));
            }
        }
    }

    if op == "list" {
        if items.is_empty() {
            return format!(
                "这个剧本还没有素材。把地图、玩家笔记、手牌等图片或文件放进去即可：\n{}\n（放进 {} 则所有剧本共用）",
                root.join(if scenario_id.is_empty() { "_common" } else { &scenario_id }).display(),
                root.join("_common").display()
            );
        }
        let mut lines = vec![format!("**{title} 的素材**（共 {} 个）", items.len())];
        for (name, _, size) in items.iter().take(50) {
            lines.push(format!("- {name}（{} KB）", (size + 1023) / 1024));
        }
        lines.push(String::new());
        lines.push("需要给玩家看时，用 op=path 拿路径，再调用发送工具发送。".to_string());
        return lines.join("\n");
    }

    if op == "path" {
        let needle = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if needle.is_empty() {
            return "path 需要 name 参数（素材文件名）".to_string();
        }
        let lower = needle.to_lowercase();
        let stem_of = |name: &str| -> String {
            name.rsplit_once('.').map(|(stem, _)| stem.to_string()).unwrap_or_else(|| name.to_string())
        };
        let hit = items
            .iter()
            .find(|(name, _, _)| name.to_lowercase() == lower)
            .or_else(|| items.iter().find(|(name, _, _)| name.to_lowercase().contains(&lower)))
            .or_else(|| items.iter().find(|(name, _, _)| needle.contains(stem_of(name).as_str())));
        let Some((_name, path, _)) = hit else {
            return format!(
                "没找到素材「{needle}」。可用：{}",
                if items.is_empty() {
                    "（没有素材）".to_string()
                } else {
                    items.iter().map(|(name, _, _)| name.as_str()).collect::<Vec<_>>().join("、")
                }
            );
        };
        return format!(
            "素材路径：{}\n下一步：调用发送工具并把这个绝对路径传给它。",
            path.display()
        );
    }

    format!("未知的 op：{op}（可用 list / path）")
}

#[allow(dead_code)]
fn chase_action_points(member: &Value, members: &[Value]) -> i64 {
    let mov = member.get("mov").and_then(Value::as_i64).unwrap_or(0);
    let slowest = members
        .iter()
        .map(|item| item.get("mov").and_then(Value::as_i64).unwrap_or(0))
        .min()
        .unwrap_or(mov);
    1 + (mov - slowest).max(0)
}

#[allow(dead_code)]
fn chase_render(chase: &Value) -> String {
    let round = chase.get("round").and_then(Value::as_i64).unwrap_or(1);
    let members: Vec<Value> = chase
        .get("members")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let positions = chase.get("positions").cloned().unwrap_or(json!({}));
    let used = chase.get("apUsed").cloned().unwrap_or(json!({}));
    let locations: Vec<String> = chase
        .get("locations")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let place_of = |index: i64| -> String {
        if index >= 0 && (index as usize) < locations.len() {
            format!("{index}. {}", locations[index as usize])
        } else {
            format!("地点 {index}")
        }
    };

    let mut lines = vec![format!("🏃 追逐第 {round} 轮")];
    for member in &members {
        let name = member.get("name").and_then(Value::as_str).unwrap_or("");
        let mov = member.get("mov").and_then(Value::as_i64).unwrap_or(0);
        let role = member.get("role").and_then(Value::as_str).unwrap_or("chaser");
        let tag = if role == "runner" { "逃" } else { "追" };
        let total = chase_action_points(member, &members);
        let spent = used.get(name).and_then(Value::as_i64).unwrap_or(0);
        let position = positions.get(name).and_then(Value::as_i64).unwrap_or(0);
        lines.push(format!(
            "- [{tag}] {name}：MOV {mov}｜行动点 {}/{}｜{}",
            (total - spent).max(0),
            total,
            place_of(position)
        ));
    }

    let runners: Vec<&Value> = members.iter().filter(|item| item.get("role").and_then(Value::as_str) == Some("runner")).collect();
    let chasers: Vec<&Value> = members.iter().filter(|item| item.get("role").and_then(Value::as_str) != Some("runner")).collect();
    if !runners.is_empty() && !chasers.is_empty() {
        let max_pos = |list: &[&Value]| -> i64 {
            list.iter()
                .map(|item| {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    positions.get(name).and_then(Value::as_i64).unwrap_or(0)
                })
                .max()
                .unwrap_or(0)
        };
        let lead = max_pos(&runners) - max_pos(&chasers);
        lines.push(String::new());
        lines.push(if lead > 0 {
            format!("距离：追逐者落后 {lead} 个地点")
        } else if lead == 0 {
            "距离：已经追上了".to_string()
        } else {
            format!("距离：追逐者反超 {} 个地点", -lead)
        });
    }
    lines.join("\n")
}

fn chase_tool(ctx: &ToolContext<'_>, args: &Value) -> String {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    let reference = args.get("campaign").and_then(Value::as_str).unwrap_or("");
    let (id, mut state) = match load_campaign(ctx.data_dir, ctx.session_id, reference) {
        Ok(item) => item,
        Err(error) => return format!("追逐工具失败：{error}"),
    };
    let has_chase = state.get("chase").map(|value| value.is_object()).unwrap_or(false);

    if op == "start" {
        let members: Vec<Value> = args
            .get("members")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("").trim();
                        if name.is_empty() {
                            return None;
                        }
                        let mov = item.get("mov").and_then(Value::as_i64).unwrap_or(0).max(1);
                        let role = if item.get("role").and_then(Value::as_str) == Some("runner") { "runner" } else { "chaser" };
                        Some(json!({ "name": name, "mov": mov, "role": role }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if members.len() < 2 {
            return "start 需要 members：至少一个 runner 和一个 chaser".to_string();
        }
        if !members.iter().any(|item| item.get("role").and_then(Value::as_str) == Some("runner")) {
            return "至少要有一个 runner（逃离者）".to_string();
        }
        let mut positions = serde_json::Map::new();
        for member in &members {
            let name = member.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let start = if member.get("role").and_then(Value::as_str) == Some("runner") { 2 } else { 0 };
            positions.insert(name, json!(start));
        }
        let locations: Vec<String> = args
            .get("locations")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        state["chase"] = json!({
            "round": 1,
            "members": members,
            "positions": positions,
            "apUsed": {},
            "locations": locations,
        });
        if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
            return format!("保存追逐失败：{error}");
        }
        let chase = state.get("chase").cloned().unwrap_or(json!({}));
        return format!(
            "🏃 追逐开始（逃离者在前 2 个地点）\n\n{}\n\n提示：按敏捷从高到低行动；追逐中不能孤注一掷，但下一轮可以再试。",
            chase_render(&chase)
        );
    }

    if !has_chase {
        return "当前没有进行中的追逐，先用 op=start 建立".to_string();
    }

    match op {
        "move" => {
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if who.is_empty() {
                return "move 需要 character".to_string();
            }
            let steps = args.get("steps").and_then(Value::as_i64).unwrap_or(1).max(1);
            let cost = args.get("cost").and_then(Value::as_i64).unwrap_or(1).max(1);
            let Some(chase) = state.get("chase").cloned() else {
                return "当前没有进行中的追逐".to_string();
            };
            let members: Vec<Value> = chase.get("members").and_then(Value::as_array).cloned().unwrap_or_default();
            let Some(member) = members.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(who.as_str())) else {
                return format!("「{who}」不在追逐里。参与者：{}", members.iter().filter_map(|item| item.get("name").and_then(Value::as_str)).collect::<Vec<_>>().join("、"));
            };
            let total = chase_action_points(member, &members);
            let spent = chase
                .get("apUsed")
                .and_then(|used| used.get(&who))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let need = steps * cost;
            if spent + need > total {
                return format!("{who} 本轮行动点不够：剩 {}，需要 {need}（{steps} 个地点 × {cost} 点/地点）。", total - spent);
            }
            let from = chase.get("positions").and_then(|positions| positions.get(&who)).and_then(Value::as_i64).unwrap_or(0);
            if let Some(chase) = state.get_mut("chase") {
                if let Some(positions) = chase.get_mut("positions").and_then(Value::as_object_mut) {
                    positions.insert(who.clone(), json!(from + steps));
                }
                if let Some(used) = chase.get_mut("apUsed").and_then(Value::as_object_mut) {
                    used.insert(who.clone(), json!(spent + need));
                }
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let chase = state.get("chase").cloned().unwrap_or(json!({}));
            format!(
                "↗️ {who} 前进 {steps} 个地点：{} → {}\n\n{}",
                from,
                chase.get("positions").and_then(|positions| positions.get(&who)).and_then(Value::as_i64).unwrap_or(from + steps),
                chase_render(&chase)
            )
        }
        "setmov" => {
            let who = args.get("character").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let value = args.get("mov").and_then(Value::as_i64).unwrap_or(0).max(1);
            if who.is_empty() {
                return "setmov 需要 character 和 mov".to_string();
            }
            let Some(chase) = state.get_mut("chase") else {
                return "当前没有进行中的追逐".to_string();
            };
            let Some(members) = chase.get_mut("members").and_then(Value::as_array_mut) else {
                return "追逐数据损坏".to_string();
            };
            let Some(member) = members.iter_mut().find(|item| item.get("name").and_then(Value::as_str) == Some(who.as_str())) else {
                return format!("「{who}」不在追逐里");
            };
            let before = member.get("mov").and_then(Value::as_i64).unwrap_or(0);
            member["mov"] = json!(value);
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let chase = state.get("chase").cloned().unwrap_or(json!({}));
            format!("📝 {who} 的 MOV：{before} → {value}（速度检定结果已应用）\n\n{}", chase_render(&chase))
        }
        "round" => {
            let Some(chase) = state.get_mut("chase") else {
                return "当前没有进行中的追逐".to_string();
            };
            let round = chase.get("round").and_then(Value::as_i64).unwrap_or(1) + 1;
            chase["round"] = json!(round);
            chase["apUsed"] = json!({});
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            let chase = state.get("chase").cloned().unwrap_or(json!({}));
            format!("🔄 进入第 {round} 轮，行动点已重置。\n\n{}", chase_render(&chase))
        }
        "status" => {
            let chase = state.get("chase").cloned().unwrap_or(json!({}));
            chase_render(&chase)
        }
        "end" => {
            let rounds = state
                .get("chase")
                .and_then(|chase| chase.get("round"))
                .and_then(Value::as_i64)
                .unwrap_or(1);
            if let Some(object) = state.as_object_mut() {
                object.remove("chase");
            }
            if let Err(error) = save_campaign(ctx.data_dir, &id, &state) {
                return format!("保存失败：{error}");
            }
            format!("🏁 追逐结束（共 {rounds} 轮）。回到普通叙事。")
        }
        _ => format!("chase 的 op 不支持：{op}"),
    }
}

/// 供 agent 循环调用：按工具名分发

pub async fn execute(name: &str, arguments: &str, ctx: &ToolContext<'_>) -> Result<String, String> {
    let parsed: Value = serde_json::from_str(arguments).unwrap_or(json!({}));
    if name == "trpg_begin" && parsed.get("op").and_then(Value::as_str) == Some("ai") {
        return Ok(begin_ai(ctx, &parsed).await);
    }
    let text = match name {
        "trpg_roll" => {
            let expression = parsed.get("expression").and_then(Value::as_str).unwrap_or("").trim();
            if expression.is_empty() {
                return Err("缺少 expression，例如 1d100".to_string());
            }
            let reason = parsed.get("reason").and_then(Value::as_str).unwrap_or("");
            let options = dice::RollOptions {
                advantage: parsed.get("advantage").and_then(Value::as_bool).unwrap_or(false),
                disadvantage: parsed.get("disadvantage").and_then(Value::as_bool).unwrap_or(false),
                bonus_dice: parsed.get("bonusDice").and_then(Value::as_i64).unwrap_or(0),
                penalty_dice: parsed.get("penaltyDice").and_then(Value::as_i64).unwrap_or(0),
            };
            let rolled = match dice::roll_dice(expression, options) {
                Ok(rolled) => rolled,
                Err(error) => return Err(error),
            };
            let check = parsed.get("target").and_then(Value::as_f64).map(|target| {
                let difficulty = parsed.get("difficulty").and_then(Value::as_str).unwrap_or("regular");
                dice::describe_check(rolled.total, target, difficulty)
            });
            match check {
                Some(Ok(check)) => dice::format_roll(&rolled, Some(&check), reason),
                Some(Err(error)) => return Err(error),
                None => dice::format_roll(&rolled, None, reason),
            }
        }
        "trpg_lookup" => {
            let table = parsed.get("table").and_then(Value::as_str).unwrap_or("");
            let query = parsed.get("query").and_then(Value::as_str).unwrap_or("");
            lookup(ctx.rulebook, table, query).unwrap_or_else(|error| format!("查表失败：{error}"))
        }
        "trpg_scene" => scene_tool(ctx, &parsed),
        "trpg_state" => state_tool(ctx, &parsed),
        "trpg_begin" => begin_tool(ctx, &parsed),
        "trpg_weapon" => weapon_tool(ctx, &parsed),
        "trpg_spell" => spell_tool(ctx, &parsed),
        "trpg_initiative" => initiative_tool(&parsed),
        "trpg_table" => table_tool(ctx, &parsed),
        "trpg_handout" => handout_tool(ctx, &parsed),
        "trpg_chase" => chase_tool(ctx, &parsed),
        "trpg_rule" => rule_tool(ctx, &parsed),
        other => return Err(format!("未知工具：{other}")),
    };
    Ok(text)
}

fn tokenize(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    // 拉丁词：字母开头，后接 1 个以上字母/数字/下划线/连字符
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_lowercase() {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_lowercase() || chars[j].is_ascii_digit() || chars[j] == '_' || chars[j] == '-') {
                j += 1;
            }
            if j - i >= 2 {
                tokens.push(chars[i..j].iter().collect());
            }
            i = j;
            continue;
        }
        i += 1;
    }
    // 数字（≥2 位）
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j - i >= 2 {
                tokens.push(chars[i..j].iter().collect());
            }
            i = j;
            continue;
        }
        i += 1;
    }
    // 中文二元组 + 单字
    let cjk: Vec<char> = chars.iter().copied().filter(|ch| ('\u{4e00}'..='\u{9fff}').contains(ch)).collect();
    for pair in cjk.windows(2) {
        tokens.push(format!("{}{}", pair[0], pair[1]));
    }
    for ch in &cjk {
        tokens.push(ch.to_string());
    }
    tokens
}

fn clip_section(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    if chars.len() <= 6000 {
        return body.to_string();
    }
    format!("{}\n…（本节过长已截断，原文 {} 字）", chars[..6000].iter().collect::<String>(), chars.len())
}

fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn snippet_tokens(text: &str, tokens: &[String], width: usize) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut scored: Vec<(usize, isize)> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let mut hit = 0isize;
            for token in tokens {
                if line.contains(token.as_str()) {
                    hit += if token.chars().count() >= 2 { 2 } else { 1 };
                }
            }
            (index, hit)
        })
        .filter(|(_, hit)| *hit > 0)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    let best = scored
        .iter()
        .take(2)
        .map(|(index, _)| lines[*index].trim().to_string())
        .collect::<Vec<_>>()
        .join(" ｜ ");
    let flat = if best.is_empty() { flatten(text) } else { flatten(&best) };
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() > width {
        format!("{}…", chars[..width].iter().collect::<String>())
    } else {
        flat
    }
}

fn fmt_score(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}
