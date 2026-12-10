//! 答案载体与解析 —— 对应 core.py 的 `AnswerKind` / `Answer` / `parse_answer`。

use regex::Regex;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerKind {
    /// 代码题
    Code,
    /// 单选题
    Single,
    /// 判断题
    Boolean,
}

impl AnswerKind {
    pub fn name(&self) -> &'static str {
        match self {
            AnswerKind::Code => "CODE",
            AnswerKind::Single => "SINGLE",
            AnswerKind::Boolean => "BOOLEAN",
        }
    }
}

/// 带类型的答案载体。`text` 为代码正文或规范化后的选项串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub kind: AnswerKind,
    pub text: String,
    pub choices: Vec<String>,
    pub value: Option<bool>,
}

impl Answer {
    pub fn code(text: impl Into<String>) -> Self {
        Self {
            kind: AnswerKind::Code,
            text: text.into(),
            choices: Vec::new(),
            value: None,
        }
    }

    pub fn single(letter: impl Into<String>) -> Self {
        let text = letter.into();
        Self {
            kind: AnswerKind::Single,
            choices: vec![text.clone()],
            text,
            value: None,
        }
    }

    pub fn boolean(value: bool) -> Self {
        Self {
            kind: AnswerKind::Boolean,
            text: if value { "正确" } else { "错误" }.to_string(),
            choices: Vec::new(),
            value: Some(value),
        }
    }
}

const TRUE_VALUES: &[&str] = &[
    "T", "TRUE", "对", "正确", "是", "√", "✓", "✔", "YES", "Y",
];
const FALSE_VALUES: &[&str] = &[
    "F", "FALSE", "错", "错误", "否", "×", "✗", "✘", "NO", "N",
];

fn marker_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\[\[\s*(CHOICE|MULTI|BOOL)\s*:\s*([^\]]*?)\s*\]\]").unwrap()
    })
}

fn option_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*[A-DＡ-Ｄ]\s*[.．、):：）]").unwrap())
}

fn bool_option_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*[ABＡＢ]\s*[.．、):：）]\s*(正确|错误|对|错|true|false)").unwrap()
    })
}

fn nfkc(s: &str) -> String {
    s.nfkc().collect()
}

fn looks_like_boolean(text: &str) -> bool {
    text.contains("判断题") || text.contains("对错题") || bool_option_re().is_match(text)
}

fn looks_like_choice(text: &str) -> bool {
    option_line_re().find_iter(text).count() >= 2
        || text.contains("单选题")
        || text.contains("多选题")
        || text.contains("选择题")
}

/**
 * 解析模型响应。
 *
 * - 首行标记合法 → 对应类型的 Answer。
 * - 无标记且题目像选择题/判断题 → None（软失败，绝不打字）。
 * - 无标记且题目不像选择题/判断题 → CODE，保持现有代码题行为。
 */
pub fn parse_answer(raw: &str, question: &str) -> Option<Answer> {
    if raw.trim().is_empty() {
        return None;
    }

    let first = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let normalized_first = nfkc(first);
    let trimmed_first =
        normalized_first.trim_matches(|c: char| c.is_whitespace() || c == '`' || c == '*');
    let upper_first = trimmed_first.to_ascii_uppercase();

    // 可选 [[CODE]] 标记（不区分大小写）：剥离后按代码处理。
    if upper_first.starts_with("[[CODE]]") {
        let idx = raw.find(first)?;
        let rest = &raw[idx + first.len()..];
        let same_line_tail = trimmed_first["[[CODE]]".len()..]
            .trim_matches(|c: char| c.is_whitespace() || c == '`' || c == '*');
        let code_owned;
        let code = if same_line_tail.is_empty() {
            rest.trim_start_matches(['\r', '\n'])
        } else {
            code_owned = format!("{same_line_tail}{rest}");
            code_owned.as_str()
        };
        return if code.trim().is_empty() {
            None
        } else {
            Some(Answer::code(code))
        };
    }

    if upper_first.starts_with("[[UNSUPPORTED]]") {
        return None;
    }

    let caps = match marker_re().captures(trimmed_first) {
        Some(c) => c,
        None => {
            if looks_like_boolean(question) || looks_like_choice(question) {
                return None;
            }
            return Some(Answer::code(raw));
        }
    };

    let marker = caps.get(1).map(|m| m.as_str().to_ascii_uppercase())?;
    let payload = nfkc(caps.get(2).map(|m| m.as_str()).unwrap_or(""));

    match marker.as_str() {
        "MULTI" => None,
        "BOOL" => {
            let value = payload.trim().to_uppercase().replace(' ', "");
            if TRUE_VALUES.contains(&value.as_str()) {
                Some(Answer::boolean(true))
            } else if FALSE_VALUES.contains(&value.as_str()) {
                Some(Answer::boolean(false))
            } else {
                None
            }
        }
        "CHOICE" => {
            let mut letters: Vec<char> = Vec::new();
            for ch in payload.to_uppercase().chars() {
                if ch.is_ascii_uppercase() {
                    if !('A'..='D').contains(&ch) {
                        return None;
                    }
                    if !letters.contains(&ch) {
                        letters.push(ch);
                    }
                }
            }
            if letters.len() != 1 {
                return None;
            }
            Some(Answer::single(letters[0].to_string()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(raw: &str, question: &str) -> Option<AnswerKind> {
        parse_answer(raw, question).map(|a| a.kind)
    }

    #[test]
    fn code_without_marker() {
        let raw = "int main() { return 0; }";
        let a = parse_answer(raw, "写一个C程序").unwrap();
        assert_eq!(a.kind, AnswerKind::Code);
        assert_eq!(a.text, raw);
    }

    #[test]
    fn choice_single() {
        let a = parse_answer("[[CHOICE:A]]", "以下说法正确的是").unwrap();
        assert_eq!(a.kind, AnswerKind::Single);
        assert_eq!(a.text, "A");
        assert_eq!(a.choices, vec!["A".to_string()]);
    }

    #[test]
    fn choice_trailing_text_ignored() {
        let a = parse_answer("[[CHOICE:B]] 因为选项 B 正确", "单选题").unwrap();
        assert_eq!(a.kind, AnswerKind::Single);
        assert_eq!(a.text, "B");
    }

    #[test]
    fn multi_is_unsupported() {
        for raw in [
            "[[MULTI:AC]]",
            "[[MULTI:A]]",
            "[[MULTI:A,C]]",
            "[[MULTI:A、C]]",
            "[[ＭＵＬＴＩ：ＡＣ]]",
            "［［ＭＵＬＴＩ：ＡＣ］］",
        ] {
            assert!(parse_answer(raw, "多选题").is_none(), "raw={raw}");
        }
    }

    #[test]
    fn choice_with_multiple_letters_is_unsupported() {
        for raw in ["[[CHOICE:AC]]", "[[CHOICE:AB]]"] {
            assert!(parse_answer(raw, "多选题").is_none(), "raw={raw}");
        }
    }

    #[test]
    fn full_width_single_choice() {
        let a = parse_answer("［［ＣＨＯＩＣＥ：Ａ］］", "单选题").unwrap();
        assert_eq!(a.kind, AnswerKind::Single);
        assert_eq!(a.text, "A");
    }

    #[test]
    fn lowercase_single_choice() {
        let a = parse_answer("[[choice:b]]", "单选题").unwrap();
        assert_eq!(a.kind, AnswerKind::Single);
        assert_eq!(a.text, "B");
    }

    #[test]
    fn boolean_variants() {
        let cases = [
            ("[[BOOL:T]]", true),
            ("[[BOOL:TRUE]]", true),
            ("[[BOOL:正确]]", true),
            ("[[BOOL:√]]", true),
            ("[[BOOL:✓]]", true),
            ("[[BOOL:✔]]", true),
            ("[[BOOL:F]]", false),
            ("[[BOOL:FALSE]]", false),
            ("[[BOOL:错误]]", false),
            ("[[BOOL:×]]", false),
            ("[[BOOL:✗]]", false),
            ("[[BOOL:✘]]", false),
        ];
        for (raw, expected) in cases {
            let a = parse_answer(raw, "判断题").unwrap_or_else(|| panic!("raw={raw}"));
            assert_eq!(a.kind, AnswerKind::Boolean);
            assert_eq!(a.value, Some(expected));
            assert_eq!(a.text, if expected { "正确" } else { "错误" });
        }
    }

    #[test]
    fn invalid_payload_returns_none() {
        for raw in [
            "[[CHOICE:E]]",
            "[[MULTI:AE]]",
            "[[CHOICE:]]",
            "[[BOOL:maybe]]",
            "[[UNSUPPORTED]]",
        ] {
            assert!(parse_answer(raw, "题目").is_none(), "raw={raw}");
        }
    }

    #[test]
    fn no_marker_choice_like_returns_none() {
        let question = "单选题\nA. 1\nB. 2\nC. 3\nD. 4";
        assert!(parse_answer("答案是 A", question).is_none());
    }

    #[test]
    fn no_marker_boolean_like_returns_none() {
        let question = "判断题：1+1=2";
        assert!(parse_answer("正确", question).is_none());
    }

    #[test]
    fn marker_on_later_line_is_treated_as_no_marker() {
        let question = "单选题\nA. 1\nB. 2\nC. 3\nD. 4";
        assert!(parse_answer("答案：\n[[CHOICE:A]]", question).is_none());
    }

    #[test]
    fn code_marker_is_stripped() {
        let raw = "[[CODE]]\nint main() { return 0; }";
        let a = parse_answer(raw, "写一个C程序").unwrap();
        assert_eq!(a.kind, AnswerKind::Code);
        assert_eq!(a.text, "int main() { return 0; }");
    }

    #[test]
    fn decorated_and_case_insensitive_markers() {
        assert_eq!(
            parse_answer("`[[CHOICE:A]]`", "单选题"),
            Some(Answer::single("A"))
        );
        assert_eq!(
            parse_answer("**[[choice:c]]**", "单选题"),
            Some(Answer::single("C"))
        );
        assert_eq!(
            parse_answer("**`[[BOOL:✓]]`**", "判断题"),
            Some(Answer::boolean(true))
        );
        assert_eq!(
            parse_answer("[[bool:✘]]", "判断题"),
            Some(Answer::boolean(false))
        );
        assert!(parse_answer("`[[unsupported]]`", "多选题").is_none());
        assert!(parse_answer("**[[UNSUPPORTED]]**", "题目").is_none());

        let code = parse_answer("**[[code]]**\nint main() { return 0; }", "写程序").unwrap();
        assert_eq!(code.kind, AnswerKind::Code);
        assert_eq!(code.text, "int main() { return 0; }");
    }

    #[test]
    fn empty_response_returns_none() {
        assert!(parse_answer("   ", "题目").is_none());
    }

    #[test]
    fn kind_helper_smoke() {
        assert_eq!(kind("[[CHOICE:A]]", "单选题"), Some(AnswerKind::Single));
        assert_eq!(kind("[[BOOL:F]]", "判断题"), Some(AnswerKind::Boolean));
    }
}
