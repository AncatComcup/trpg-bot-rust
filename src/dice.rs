//! 骰子与判定（与 Node 版 src/dice.js 行为对齐）
//!
//! - 通用表达式：`1d100`、`3d6`、`2d6+1d4+2`、`1d20-1`
//! - d20 优势 / 劣势
//! - CoC 7 版 d100 奖励骰 / 惩罚骰（最多 2 个）
//! - 成功等级：大成功 / 极难成功 / 困难成功 / 普通成功 / 失败 / 大失败

use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_DICE_COUNT: u32 = 100;
const MAX_DICE_SIDES: u32 = 1000;

thread_local! {
    static RNG: RefCell<u64> = RefCell::new({
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|item| item.as_nanos() as u64).unwrap_or(1);
        let mut seed = nanos ^ ((std::process::id() as u64) << 32);
        if seed == 0 { seed = 0x9e37_79b9_7f4a_7c15; }
        seed
    });
}

fn next_u64() -> u64 {
    RNG.with(|state| {
        let mut x = *state.borrow();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state.borrow_mut() = x;
        x
    })
}

fn rand_int(min: i64, max: i64) -> i64 {
    let span = (max - min + 1) as u64;
    min + (next_u64() % span) as i64
}

#[derive(Debug, Clone)]
enum Term {
    Dice { count: u32, sides: u32, sign: i64 },
    Flat { value: i64, sign: i64 },
}

fn parse_terms(expression: &str) -> Result<Vec<Term>, String> {
    let src: String = expression
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    if src.is_empty() {
        return Err("缺少骰子表达式，例如 1d100、3d6+2".to_string());
    }
    let chars: Vec<char> = src.chars().collect();
    let mut terms = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let mut sign = 1i64;
        if chars[index] == '+' {
            index += 1;
        } else if chars[index] == '-' {
            sign = -1;
            index += 1;
        }
        let rest: String = chars[index..].iter().collect();
        // NdM
        let mut dice_match: Option<(String, u32, u32)> = None;
        {
            let rest_chars: Vec<char> = rest.chars().collect();
            let mut position = 0usize;
            let mut count_text = String::new();
            while position < rest_chars.len() && rest_chars[position].is_ascii_digit() {
                count_text.push(rest_chars[position]);
                position += 1;
            }
            if position < rest_chars.len() && rest_chars[position] == 'd' {
                let mut sides_text = String::new();
                let mut cursor = position + 1;
                while cursor < rest_chars.len() && rest_chars[cursor].is_ascii_digit() {
                    sides_text.push(rest_chars[cursor]);
                    cursor += 1;
                }
                if !sides_text.is_empty() {
                    let count: u32 = if count_text.is_empty() {
                        1
                    } else {
                        count_text.parse().map_err(|_| format!("无法解析骰子表达式：{expression}"))?
                    };
                    let sides: u32 = sides_text.parse().map_err(|_| format!("无法解析骰子表达式：{expression}"))?;
                    let matched: String = rest_chars[..cursor].iter().collect();
                    dice_match = Some((matched, count, sides));
                }
            }
        }
        if let Some((matched, count, sides)) = dice_match {
            if count < 1 || count > MAX_DICE_COUNT {
                return Err(format!("骰子个数需在 1-{MAX_DICE_COUNT} 之间：{matched}"));
            }
            if sides < 2 || sides > MAX_DICE_SIDES {
                return Err(format!("骰子面数需在 2-{MAX_DICE_SIDES} 之间：{matched}"));
            }
            terms.push(Term::Dice { count, sides, sign });
            index += matched.chars().count();
            continue;
        }
        // 常数
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if !digits.is_empty() {
            let value: i64 = digits.parse().map_err(|_| format!("无法解析骰子表达式：{expression}"))?;
            terms.push(Term::Flat { value, sign });
            index += digits.chars().count();
            continue;
        }
        return Err(format!("无法解析骰子表达式：{expression}"));
    }
    if terms.is_empty() {
        return Err(format!("无法解析骰子表达式：{expression}"));
    }
    Ok(terms)
}

#[derive(Debug, Clone)]
pub struct Roll {
    pub expression: String,
    pub total: i64,
    #[allow(dead_code)]
    pub rolls: Vec<i64>,
    pub detail: String,
}

pub struct RollOptions {
    pub advantage: bool,
    pub disadvantage: bool,
    pub bonus_dice: i64,
    pub penalty_dice: i64,
}

impl Default for RollOptions {
    fn default() -> Self {
        Self { advantage: false, disadvantage: false, bonus_dice: 0, penalty_dice: 0 }
    }
}

fn roll_percentile_with_modifier(extra: i64, mode: &str) -> (i64, String) {
    let units = rand_int(0, 9);
    let mut tens_candidates = Vec::new();
    for _ in 0..=extra {
        tens_candidates.push(rand_int(0, 9) * 10);
    }
    let values: Vec<i64> = tens_candidates
        .iter()
        .map(|tens| if tens + units == 0 { 100 } else { tens + units })
        .collect();
    let value = if mode == "bonus" {
        *values.iter().min().unwrap()
    } else {
        *values.iter().max().unwrap()
    };
    let label = if mode == "bonus" { "奖励骰" } else { "惩罚骰" };
    let tens_text = tens_candidates
        .iter()
        .map(|tens| (tens / 10).to_string())
        .collect::<Vec<_>>()
        .join("/");
    let pick = if mode == "bonus" { "取低" } else { "取高" };
    (value, format!("{label} {extra}：个位 {units}，十位 {tens_text} → {value}（{pick}）"))
}

pub fn roll_dice(expression: &str, options: RollOptions) -> Result<Roll, String> {
    let terms = parse_terms(expression)?;
    let bonus = options.bonus_dice.max(0);
    let penalty = options.penalty_dice.max(0);
    if bonus > 0 && penalty > 0 {
        return Err("奖励骰与惩罚骰不能同时使用".to_string());
    }
    if bonus > 2 || penalty > 2 {
        return Err("奖励骰 / 惩罚骰最多 2 个".to_string());
    }

    let single = if terms.len() == 1 {
        match &terms[0] {
            Term::Dice { count: 1, sides, .. } => Some(*sides),
            _ => None,
        }
    } else {
        None
    };

    if let Some(sides) = single {
        if sides == 100 && (bonus > 0 || penalty > 0) {
            let extra = if bonus > 0 { bonus } else { penalty };
            let mode = if bonus > 0 { "bonus" } else { "penalty" };
            let (value, detail) = roll_percentile_with_modifier(extra, mode);
            return Ok(Roll { expression: expression.to_string(), total: value, rolls: vec![value], detail });
        }
        if sides == 20 && (options.advantage || options.disadvantage) {
            let a = rand_int(1, 20);
            let b = rand_int(1, 20);
            let value = if options.advantage { a.max(b) } else { a.min(b) };
            let label = if options.advantage { "优势" } else { "劣势" };
            return Ok(Roll {
                expression: expression.to_string(),
                total: value,
                rolls: vec![a, b],
                detail: format!("{label}：{a} / {b} → {value}"),
            });
        }
    }

    let mut parts: Vec<String> = Vec::new();
    let mut total: i64 = 0;
    for term in &terms {
        match term {
            Term::Flat { value, sign } => {
                total += value * sign;
                parts.push(format!("{}{value}", if *sign < 0 { "-" } else { "+" }));
            }
            Term::Dice { count, sides, sign } => {
                let mut rolls = Vec::new();
                for _ in 0..*count {
                    rolls.push(rand_int(1, *sides as i64));
                }
                let sum: i64 = rolls.iter().sum();
                total += sum * sign;
                let sign_text = if *sign < 0 { "-" } else { "" };
                let shown = if *count == 1 {
                    rolls[0].to_string()
                } else {
                    format!("{}={}", rolls.iter().map(|value| value.to_string()).collect::<Vec<_>>().join("+"), sum)
                };
                parts.push(format!("{sign_text}{count}d{sides}({shown})"));
            }
        }
    }
    let detail = if terms.len() == 1 && matches!(terms[0], Term::Dice { count: 1, .. }) {
        String::new()
    } else {
        parts.join(" ")
    };
    Ok(Roll { expression: expression.to_string(), total, rolls: Vec::new(), detail })
}

#[derive(Debug, Clone)]
pub struct Check {
    pub level: &'static str,
    pub passed: bool,
    #[allow(dead_code)]
    pub threshold: i64,
    #[allow(dead_code)]
    pub difficulty: &'static str,
    pub difficulty_label: &'static str,
    pub target: i64,
}

fn difficulty_label(difficulty: &str) -> &'static str {
    match difficulty {
        "hard" => "困难",
        "extreme" => "极难",
        _ => "普通",
    }
}

pub fn describe_check(value: i64, target: f64, difficulty: &str) -> Result<Check, String> {
    if !target.is_finite() {
        return Err("target 必须是数字（技能或属性值）".to_string());
    }
    let goal = (target.round() as i64).max(1);
    let key: &'static str = match difficulty {
        "hard" => "hard",
        "extreme" => "extreme",
        _ => "regular",
    };
    let threshold = match key {
        "hard" => (goal / 2).max(1),
        "extreme" => (goal / 5).max(1),
        _ => goal,
    };
    let extreme = (goal / 5).max(1);
    let hard = (goal / 2).max(1);

    let (level, success) = if value == 1 {
        ("大成功", true)
    } else if value == 100 || (value >= 96 && goal < 50) {
        ("大失败", false)
    } else if value <= extreme {
        ("极难成功", true)
    } else if value <= hard {
        ("困难成功", true)
    } else if value <= goal {
        ("普通成功", true)
    } else {
        ("失败", false)
    };
    let passed = success && (level == "大成功" || value <= threshold);
    Ok(Check {
        level,
        passed,
        threshold,
        difficulty: key,
        difficulty_label: difficulty_label(key),
        target: goal,
    })
}

/// 与 Node formatRoll 完全一致（含“玩家看不到…”前缀）
pub fn format_roll(roll: &Roll, check: Option<&Check>, reason: &str) -> String {
    let head = if reason.is_empty() { "🎲 掷骰".to_string() } else { format!("🎲 {reason}") };
    let detail = if roll.detail.contains('d') { format!("（{}）", roll.detail) } else { String::new() };
    let total = roll.total;
    let line = match check {
        None => format!("{head}：{} = **{total}**{detail}", roll.expression),
        Some(check) => {
            let verdict = if check.passed { "✅ 达成" } else { "❌ 未达成" };
            let goal = format!(
                "目标 {}（困难 {} · 极难 {}）",
                check.target,
                (check.target / 2).max(1),
                (check.target / 5).max(1)
            );
            format!(
                "{head}：{} = **{total}**{detail}｜{goal} · {}难度 → {} {verdict}",
                roll.expression, check.difficulty_label, check.level
            )
        }
    };
    format!(
        "❗玩家看不到这个工具结果。下一条回复必须以这一行开头，一字不改地照抄（不要改写、不要精简成「55 → 52」这种形式）：\n{line}"
    )
}
