//! 定位：终稿上屏前的文本后处理。
//!
//! 功能：中文口头标点替换（句号/逗号/换行…）、用户自定义规则加载、
//! 多语言幻觉过滤、繁→简统一。
//!
//! 设计原则：忠实性——只替换明确的口头指令词，不做激进改写；单遍从左
//! 到右先到先得，排前的规则（用户规则）优先且其产出不会被后面的规则
//! 二次改写；规则数据驱动，用户可配。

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
            let hangul = (0xAC00..=0xD7AF).contains(&u)      // 谚文音节
                || (0x1100..=0x11FF).contains(&u)            // 谚文字母
                || (0x3130..=0x318F).contains(&u)            // 谚文兼容字母
                || (0x3040..=0x30FF).contains(&u)            // 假名
                || (0x31F0..=0x31FF).contains(&u)            // 片假名注音
                || (0xFF66..=0xFF9F).contains(&u);           // 半角片假名
            !hangul
        })
        .collect()
}

/// 繁→简统一（Qwen3 终稿偶发输出繁体，实测「開放時間：早上九點」）。
pub fn to_simplified(text: &str) -> String {
    fast2s::convert(text)
}

/// 应用规则：单遍左到右重写，每个位置按规则表顺序取第一条命中的规则，
/// 命中后跳过 replacement——排在前面的规则（用户规则）优先且其产出
/// 不会被后面的规则二次改写。
pub fn apply(text: &str, rules: &[Rule]) -> String {
    let rules: Vec<&Rule> = rules.iter().filter(|r| !r.pattern.is_empty()).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text.is_char_boundary(i) {
            if let Some(r) = rules.iter().find(|r| text[i..].starts_with(&r.pattern)) {
                out.push_str(&r.replacement);
                i += r.pattern.len();
                continue;
            }
        }
        let mut end = i + 1;
        while end < text.len() && !text.is_char_boundary(end) {
            end += 1;
        }
        out.push_str(&text[i..end]);
        i = end;
    }
    out
}

/// 从用户规则文件加载（TOML：[[rules]] pattern="..." replacement="..."），
/// 与默认规则合并时放在前面（先到先得，优先级更高）。
/// 文件不存在视为未配置；存在但解析失败则告警并忽略，不让配置错误静默失效。
pub fn load_user_rules(path: &std::path::Path) -> Vec<Rule> {
    let Ok(s) = std::fs::read_to_string(path) else {
        return Vec::new(); // 未配置属正常路径
    };
    match toml::from_str::<PostConfig>(&s) {
        Ok(c) => c.rules,
        Err(e) => {
            eprintln!(
                "warning: failed to parse user post-rules ({}), ignored: {e}",
                path.display()
            );
            Vec::new()
        }
    }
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
    fn spoken_punctuation_replaced() {
        let rules = default_rules();
        assert_eq!(apply("今天天气很好句号明天也是问号", &rules), "今天天气很好。明天也是？");
        assert_eq!(apply("第一点逗号内容一顿号内容二冒号注意换行完成", &rules),
            "第一点，内容一、内容二：注意\n完成");
    }

    #[test]
    fn plain_text_untouched() {
        let rules = default_rules();
        assert_eq!(apply("正常的一句话", &rules), "正常的一句话");
    }

    #[test]
    fn foreign_scripts_stripped_chinese_kept() {
        assert_eq!(strip_foreign_scripts("嗯어嗯嗯う喂"), "嗯嗯嗯喂");
        assert_eq!(strip_foreign_scripts("え？为什么"), "？为什么");
        assert_eq!(strip_foreign_scripts("半角ｶﾀｶﾅ也清"), "半角也清");
        assert_eq!(strip_foreign_scripts("正常中文hello123"), "正常中文hello123");
    }

    #[test]
    fn user_rules_take_precedence() {
        let rules = [Rule { pattern: "句号".into(), replacement: "。〔自定义〕".into() }];
        let mut all = rules.to_vec();
        all.extend(default_rules());
        assert_eq!(apply("结束句号", &all), "结束。〔自定义〕");
    }

    #[test]
    fn user_rule_output_not_rewritten_by_defaults() {
        // 用户把「换行」替换成含「逗号」字样的文本：单遍重写下不再被默认规则改写
        let rules = [Rule { pattern: "换行".into(), replacement: "这是逗号吗".into() }];
        let mut all = rules.to_vec();
        all.extend(default_rules());
        assert_eq!(apply("完成换行", &all), "完成这是逗号吗");
    }
}
