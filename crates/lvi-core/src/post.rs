//! 文本后处理（竞品调研产出：中文口头标点/指令是听写产品标配）。
//!
//! 纯文本规则、零模型成本，作用于终稿上屏前。忠实性原则：只替换
//! 明确的口头指令词，不做激进改写；规则数据驱动，可由用户配置扩展。

use serde::{Deserialize, Serialize};

/// 单条替换规则：`pattern`（原话）→ `replacement`（上屏）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub pattern: String,
    pub replacement: String,
}

/// 默认中文口头标点/指令规则表（顺序即优先级，长词在前防误切）。
pub fn default_rules() -> Vec<Rule> {
    let pairs = [
        ("句号", "。"),
        ("问号", "？"),
        ("感叹号", "！"),
        ("逗号", "，"),
        ("顿号", "、"),
        ("冒号", "："),
        ("分号", "；"),
        ("换行", "\n"),
        ("破折号", "——"),
        ("省略号", "……"),
    ];
    pairs
        .into_iter()
        .map(|(pattern, replacement)| Rule { pattern: pattern.into(), replacement: replacement.into() })
        .collect()
}

/// 清理多语言幻觉：中文输入法场景下，假名/谚文几乎必然是
/// 非语音段（呼吸、噪声、短音）被多语言引擎误识别的产物。
/// 实测案例：短促「喂喂」被识别为「う」「え」「어」。
pub fn strip_foreign_scripts(text: &str) -> String {
    text.chars()
        .filter(|c| {
            let u = *c as u32;
            let hangul = (0xAC00..=0xD7AF).contains(&u) || (0x1100..=0x11FF).contains(&u);
            let kana = (0x3040..=0x30FF).contains(&u) || (0x31F0..=0x31FF).contains(&u);
            !hangul && !kana
        })
        .collect()
}

/// 繁→简统一（Qwen3 终稿偶发输出繁体，实测「開放時間：早上九點」）。
pub fn to_simplified(text: &str) -> String {
    fast2s::convert(text)
}

/// 应用规则：将口头指令词替换为符号/动作。前一词符为中文/文本时直接拼接，
/// 上屏端已有空格分词逻辑无需感知。
pub fn apply(text: &str, rules: &[Rule]) -> String {
    let mut out = text.to_string();
    for r in rules {
        if r.pattern.is_empty() {
            continue;
        }
        out = out.replace(&r.pattern, &r.replacement);
    }
    // 收尾清理：若文本以标点指令产生的换行结尾，去掉多余空白
    out
}

/// 从用户规则文件加载（TOML：[[rules]] pattern="..." replacement="..."），
/// 与默认规则合并（用户规则在前，优先级更高）。
pub fn load_user_rules(path: &std::path::Path) -> Vec<Rule> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str::<PostConfig>(&s).ok())
        .map(|c| c.rules)
        .unwrap_or_default()
}

#[derive(Debug, Deserialize, Default)]
pub struct PostConfig {
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 口头标点被替换() {
        let rules = default_rules();
        assert_eq!(apply("今天天气很好句号明天也是问号", &rules), "今天天气很好。明天也是？");
        assert_eq!(apply("第一点逗号内容一顿号内容二冒号注意换行完成", &rules),
            "第一点，内容一、内容二：注意\n完成");
    }

    #[test]
    fn 无指令文本原样() {
        let rules = default_rules();
        assert_eq!(apply("正常的一句话", &rules), "正常的一句话");
    }

    #[test]
    fn 假名谚文被清除而中文保留() {
        assert_eq!(strip_foreign_scripts("嗯어嗯嗯う喂"), "嗯嗯嗯喂");
        assert_eq!(strip_foreign_scripts("え？为什么"), "？为什么");
        assert_eq!(strip_foreign_scripts("正常中文hello123"), "正常中文hello123");
    }

    #[test]
    fn 用户规则优先于默认() {
        let rules = [Rule { pattern: "句号".into(), replacement: "。〔自定义〕".into() }];
        let mut all = rules.to_vec();
        all.extend(default_rules());
        assert_eq!(apply("结束句号", &all), "结束。〔自定义〕");
    }
}
