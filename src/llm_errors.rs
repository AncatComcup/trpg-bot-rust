//! LLM 错误分类与玩家可读提示（移植 Node `llm-errors.mjs`）。

fn leading_status(text: &str) -> Option<&str> {
    if !text.starts_with('[') {
        return None;
    }
    let close = text.find(']')?;
    let inner = &text[1..close];
    if inner.len() == 3 && inner.chars().all(|ch| ch.is_ascii_digit()) && matches!(inner.chars().next(), Some('4' | '5')) {
        Some(&text[..=close])
    } else {
        None
    }
}

fn context_exceeded(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "context length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "上下文",
        "token",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn classify(message: &str) -> &'static str {
    let text = message;
    let lower = text.to_lowercase();
    let status_source = leading_status(text).unwrap_or(text);

    if status_source.contains("401") || status_source.contains("403") {
        return "AUTH";
    }
    if status_source.contains("429") || lower.contains("rate limit") || lower.contains("rate-limit") {
        return "RATE_LIMIT";
    }
    if lower.contains("insufficient quota") || lower.contains("quota exceeded") || lower.contains("余额不足") || lower.contains("额度") {
        return "QUOTA_EXCEEDED";
    }
    if status_source.contains("413")
        || lower.contains("payload too large")
        || lower.contains("request body too large")
        || lower.contains("length limit exceeded")
    {
        return "INVALID_REQUEST";
    }
    if status_source.contains("400") || lower.contains("invalid request") {
        if context_exceeded(text) {
            return "CONTEXT_WINDOW_EXCEEDED";
        }
        return "INVALID_REQUEST";
    }
    if status_source.contains("500") || status_source.contains("502") || status_source.contains("503")
        || status_source.contains("504") || status_source.contains("529")
    {
        return "SERVER";
    }
    if context_exceeded(text) {
        return "CONTEXT_WINDOW_EXCEEDED";
    }
    if lower.contains("timeout") || lower.contains("timed out") || lower.contains("time out") {
        return "TIMEOUT";
    }
    if lower.contains("stream ended") || lower.contains("ended without a terminal event") || lower.contains("stream closed") {
        return "TRANSPORT";
    }
    if lower.contains("network")
        || lower.contains("connection")
        || lower.contains("socket")
        || lower.contains("fetch")
        || lower.contains("econn")
        || lower.contains("enotfound")
        || lower.contains("etimedout")
        || lower.contains("econnrefused")
        || lower.contains("terminated")
        || lower.contains("premature close")
    {
        return "TRANSPORT";
    }
    "LLM_ERROR"
}

fn hint(code: &str) -> &'static str {
    match code {
        "AUTH" => "API Key 无效或没有权限",
        "QUOTA_EXCEEDED" => "额度不足",
        "RATE_LIMIT" => "请求太频繁，稍后再试",
        "INVALID_REQUEST" => "请求被网关拒绝（参数或体积不合规）",
        "SERVER" => "模型服务暂时异常",
        "TIMEOUT" => "模型请求超时",
        "TRANSPORT" => "网络或代理连接中断",
        "CONTEXT_WINDOW_EXCEEDED" => "对话上下文超出模型窗口，可用 /new 开新对话",
        "EMPTY_RESPONSE" => "模型返回了空内容（多半是网关问题）",
        "OUTPUT_BUDGET" => "模型输出预算不足（思考占满），已自动加大重试",
        "MALFORMED_RESPONSE" => "模型返回格式异常",
        _ => "模型调用失败",
    }
}

pub fn describe(message: &str) -> String {
    let code = classify(message);
    let detail: String = message.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
    format!("{}（{detail}）", hint(code))
}
