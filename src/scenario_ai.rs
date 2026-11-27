//! 模型连接参数（抽取 agent 与分类器共用）。

pub struct AiSettings<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
}
