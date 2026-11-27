//! Markdown 渲染：Telegram HTML、纯文本、HTML 标签平衡检查。
//!
//! 对齐 Node `src/lib/markdown.mjs`：`toTelegramHtml` / `toPlainText` / `isBalancedHtml`。

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_hr(line: &str) -> bool {
    let chars: Vec<char> = line.trim().chars().collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    chars.iter().all(|ch| *ch == first)
}

fn is_heading(line: &str) -> Option<&str> {
    let lead = line.trim_start();
    let hashes = lead.chars().take_while(|ch| *ch == '#').count();
    if (1..=6).contains(&hashes) && lead.chars().nth(hashes) == Some(' ') {
        return Some(&lead[hashes + 1..]);
    }
    None
}

fn strip_code_spans(text: &str, html: bool, codes: &mut Vec<String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '`' {
            if let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == '`') {
                let inner: String = chars[index + 1..close].iter().collect();
                codes.push(if html { format!("<code>{}</code>", escape_html(&inner)) } else { inner });
                out.push_str(&format!("\u{0}CODE{}\u{0}", codes.len() - 1));
                index = close + 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn restore(text: &str, marker: &str, items: &[String]) -> String {
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\u{0}' {
            if let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == '\u{0}') {
                let token: String = chars[index + 1..close].iter().collect();
                if let Some(number) = token.strip_prefix(marker).and_then(|value| value.parse::<usize>().ok()) {
                    if let Some(item) = items.get(number) {
                        out.push_str(item);
                        index = close + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn wrap_pairs(text: &str, marker: char, width: usize, open: &str, close: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let is_marker = chars[index] == marker
            && index + width <= chars.len()
            && (width == 1 || chars[index + 1] == marker);
        if is_marker {
            let mut probe = index + width;
            let mut found = None;
            while probe + width <= chars.len() {
                let matches = chars[probe] == marker
                    && (width == 1 || chars[probe + 1] == marker);
                if matches {
                    // 单标记的斜体/粗体需要一个非空、首尾非空白的区间
                    let inner_start = index + width;
                    if inner_start < probe {
                        found = Some(probe);
                        break;
                    }
                }
                probe += 1;
            }
            if let Some(close_at) = found {
                let inner: String = chars[index + width..close_at].iter().collect();
                out.push_str(open);
                out.push_str(&inner);
                out.push_str(close);
                index = close_at + width;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn links_to_html(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            if let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = (close + 2..chars.len()).find(|at| chars[*at] == ')') {
                        let label: String = chars[index + 1..close].iter().collect();
                        let url: String = chars[close + 2..paren].iter().collect();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str(&format!("<a href=\"{url}\">{label}</a>"));
                            index = paren + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn links_to_plain(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            if let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = (close + 2..chars.len()).find(|at| chars[*at] == ')') {
                        let label: String = chars[index + 1..close].iter().collect();
                        let url: String = chars[close + 2..paren].iter().collect();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str(&format!("{label}（{url}）"));
                            index = paren + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

pub fn to_telegram_html(markdown: &str) -> String {
    let source = markdown.replace("\r\n", "\n");
    let mut fences: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut in_code = false;
    let mut code = String::new();
    for line in source.split('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code {
                fences.push(format!("<pre>{}</pre>", escape_html(code.trim_end_matches('\n'))));
                text.push_str(&format!("\u{0}FENCE{}\u{0}\n", fences.len() - 1));
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            code.push_str(line);
            code.push('\n');
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    if in_code {
        fences.push(format!("<pre>{}</pre>", escape_html(code.trim_end_matches('\n'))));
        text.push_str(&format!("\u{0}FENCE{}\u{0}\n", fences.len() - 1));
    }

    let mut out = String::new();
    for line in escape_html(&text).split('\n') {
        let mut value = line.to_string();
        if let Some(rest) = is_heading(&value) {
            value = format!("<b>{rest}</b>");
        } else if let Some(rest) = value.trim_start().strip_prefix("&gt;") {
            value = format!("<blockquote>{}</blockquote>", rest.trim_start());
        } else if is_hr(&value) {
            value = "———".to_string();
        } else {
            let lead = value.trim_start();
            if lead.starts_with("- ") || lead.starts_with("* ") || lead.starts_with("+ ") {
                value = format!("• {}", &lead[2..]);
            }
        }

        let mut codes: Vec<String> = Vec::new();
        let mut value = strip_code_spans(&value, true, &mut codes);
        value = wrap_pairs(&value, '*', 2, "<b>", "</b>");
        value = wrap_pairs(&value, '_', 2, "<b>", "</b>");
        value = wrap_pairs(&value, '~', 2, "<s>", "</s>");
        value = wrap_pairs(&value, '*', 1, "<i>", "</i>");
        value = wrap_pairs(&value, '_', 1, "<i>", "</i>");
        value = links_to_html(&value);
        value = restore(&value, "CODE", &codes);
        value = restore(&value, "FENCE", &fences);
        out.push_str(&value);
        out.push('\n');
    }
    out.trim().to_string()
}

fn strip_inline(text: &str) -> String {
    let mut codes: Vec<String> = Vec::new();
    let mut value = strip_code_spans(text, false, &mut codes);
    value = wrap_pairs(&value, '*', 2, "", "");
    value = wrap_pairs(&value, '_', 2, "", "");
    value = wrap_pairs(&value, '~', 2, "", "");
    value = wrap_pairs(&value, '*', 1, "", "");
    value = wrap_pairs(&value, '_', 1, "", "");
    value = links_to_plain(&value);
    value = restore(&value, "CODE", &codes);
    value
}

pub fn to_plain_text(markdown: &str) -> String {
    let source = markdown.replace("\r\n", "\n");
    let mut text = String::new();
    let mut in_code = false;
    let mut code = String::new();
    for line in source.split('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code {
                text.push_str(code.trim_end_matches('\n'));
                text.push('\n');
                code.clear();
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            code.push_str(line);
            code.push('\n');
            continue;
        }
        let mut value = line.to_string();
        if let Some(rest) = is_heading(&value) {
            value = rest.to_string();
        } else if let Some(rest) = value.trim_start().strip_prefix("&gt;") {
            value = rest.trim_start().to_string();
        } else if let Some(rest) = value.trim_start().strip_prefix('>') {
            value = rest.trim_start().to_string();
        } else {
            let lead = value.trim_start();
            if lead.starts_with("- ") || lead.starts_with("* ") || lead.starts_with("+ ") {
                value = format!("• {}", &lead[2..]);
            }
        }
        text.push_str(&strip_inline(&value));
        text.push('\n');
    }
    if in_code && !code.is_empty() {
        text.push_str(code.trim_end_matches('\n'));
    }
    text.trim().to_string()
}

/// 标签必须成对，否则 Telegram 会整体拒收
pub fn is_balanced_html(html: &str) -> bool {
    let mut stack: Vec<String> = Vec::new();
    let chars: Vec<char> = html.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '<' {
            if let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == '>') {
                let tag: String = chars[index + 1..close].iter().collect();
                let tag = tag.trim().to_lowercase();
                if let Some(name) = tag.strip_prefix('/') {
                    let name = name.split_whitespace().next().unwrap_or("");
                    if matches!(name, "b" | "i" | "s" | "u" | "code" | "pre" | "blockquote" | "a") {
                        if stack.pop().as_deref() != Some(name) {
                            return false;
                        }
                    }
                } else {
                    let name = tag.split_whitespace().next().unwrap_or("");
                    if matches!(name, "b" | "i" | "s" | "u" | "code" | "pre" | "blockquote" | "a") {
                        stack.push(name.to_string());
                    }
                }
                index = close + 1;
                continue;
            }
        }
        index += 1;
    }
    stack.is_empty()
}
