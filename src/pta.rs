//! 从 Chrome 复制的 PTA 程序填空题中还原代码空位。题干和样例只取自纯文本。

use html5gum::{DefaultEmitter, StartTag, Token, Tokenizer};

const INPUT_PREFIX: &str = "blankProblemAnswerInput";
const UNMATCHED: &str = "无法定位空位，请完整框选一道题或点代码块的「复制内容」";

#[derive(Clone, Copy, Default)]
struct Context {
    block: usize,
    in_line: bool,
    hidden: bool,
    widget: bool,
}

fn attr<'a>(tag: &'a StartTag<()>, key: &[u8]) -> &'a str {
    tag.attributes
        .get(key)
        .and_then(|value| std::str::from_utf8(value).ok())
        .unwrap_or("")
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn hidden(tag: &StartTag<()>) -> bool {
    let style = compact(attr(tag, b"style")).to_ascii_lowercase();
    tag.attributes.contains_key(b"hidden".as_slice())
        || attr(tag, b"aria-hidden") == "true"
        || attr(tag, b"type") == "hidden"
        || style.contains("display:none")
        || style.contains("visibility:hidden")
        || matches!(
            tag.name.as_slice(),
            b"script" | b"style" | b"template" | b"noscript"
        )
}

fn void_element(tag: &StartTag<()>) -> bool {
    tag.self_closing
        || matches!(
            tag.name.as_slice(),
            b"area"
                | b"base"
                | b"br"
                | b"col"
                | b"embed"
                | b"hr"
                | b"img"
                | b"input"
                | b"link"
                | b"meta"
                | b"param"
                | b"source"
                | b"track"
                | b"wbr"
        )
}

/// Chrome 可能在空框处插入换行。忽略空白对照源码，只替换唯一匹配的完整行。
fn replace_code(text: &str, code: &str) -> Option<String> {
    let source = compact(&code.replace("@@", ""));
    if source.is_empty() || text.contains("@@") {
        return None;
    }
    let plain = compact(text);
    let at = plain.find(&source)?;
    if plain.rfind(&source)? != at {
        return None;
    }
    let mut chars = text.char_indices().filter(|(_, c)| !c.is_whitespace());
    let (start, first) = chars.nth(plain[..at].chars().count())?;
    let (last, ch) = chars
        .take(source.chars().count() - 1)
        .last()
        .unwrap_or((start, first));
    let prefix = text[..start].trim_end_matches([' ', '\t', '\u{a0}']);
    let suffix = text[last + ch.len_utf8()..].trim_start_matches([' ', '\t', '\u{a0}']);
    if (!prefix.is_empty() && !prefix.ends_with(['\r', '\n']))
        || (!suffix.is_empty() && !suffix.starts_with(['\r', '\n']))
    {
        return None;
    }
    Some(format!("{prefix}{code}{suffix}"))
}

pub(crate) fn restore_blanks(text: &str, html: &str) -> Result<Option<String>, &'static str> {
    // PTA 只给前五空加 data-e2e，长题后半段可能只剩 CodeMirror 控件。
    if !html.contains(INPUT_PREFIX)
        && !(html.contains("cm-widgetBuffer")
            && (html.contains("<input") || html.contains("<textarea")))
    {
        return Ok(None);
    }
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut stack = Vec::new();
    let mut context = Context::default();
    // 仅框选源码时，剪贴板片段可能从第一条 cm-line 开始，没有 cm-content 外层。
    let mut blocks = vec![String::new()];
    let mut gaps = Vec::new();
    let mut selected = None;
    for token in Tokenizer::new_with_emitter(html, emitter) {
        match token.map_err(|_| UNMATCHED)? {
            Token::StartTag(tag) => {
                let mut next = context;
                next.hidden |= hidden(&tag);
                let class = |name| {
                    attr(&tag, b"class")
                        .split_ascii_whitespace()
                        .any(|s| s == name)
                };
                if !next.hidden {
                    if class("cm-content") {
                        next.block = blocks.len();
                        blocks.push(String::new());
                    }
                    if class("cm-gap") {
                        gaps.push(next.block);
                    }
                    let code = &mut blocks[next.block];
                    if class("cm-line") {
                        next.in_line = true;
                        if !code.is_empty() {
                            code.push('\n');
                        }
                    }
                    if matches!(tag.name.as_slice(), b"input" | b"textarea")
                        && (attr(&tag, b"data-e2e").starts_with(INPUT_PREFIX)
                            || (context.in_line
                                && context.widget
                                && attr(&tag, b"data-e2e").is_empty()))
                    {
                        if !next.in_line {
                            return Err(UNMATCHED);
                        }
                        if selected.is_some_and(|block| block != next.block) {
                            return Err("请一次只复制一道程序填空题");
                        }
                        selected = Some(next.block);
                        code.push_str("@@");
                    }
                    // 分数和已填写的值属于控件，不能作为源码发送。
                    next.widget |= context.in_line
                        && (attr(&tag, b"contenteditable") == "false" || tag.name == b"textarea");
                }
                if !void_element(&tag) {
                    stack.push(context);
                    context = next;
                }
            }
            Token::EndTag(_) => context = stack.pop().unwrap_or_default(),
            Token::String(value) if context.in_line && !context.hidden && !context.widget => {
                blocks[context.block].push_str(std::str::from_utf8(&value).map_err(|_| UNMATCHED)?);
            }
            _ => {}
        }
    }
    let index = selected.ok_or(UNMATCHED)?;
    if gaps.contains(&index) {
        return Err("框选的程序有未展开的代码，请点代码块的「复制内容」");
    }
    replace_code(text, &blocks[index])
        .map(Some)
        .ok_or(UNMATCHED)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDGET: &str = r#"<img class="cm-widgetBuffer" aria-hidden="true"><span contenteditable="false"><span><input data-e2e="blankProblemAnswerInput0" value="旧答案"><span><span>10 分</span></span></span></span><img class="cm-widgetBuffer" aria-hidden="true">"#;

    fn editor(lines: &[&str]) -> String {
        let lines: String = lines
            .iter()
            .map(|line| {
                format!(r#"<div class="cm-line cm-activeLine" data-line-number="1">{line}</div>"#)
            })
            .collect();
        format!(
            r#"<div data-code="隐藏代码"><div class="cm-editor"><div class="cm-panels">工具栏</div><div class="cm-content" contenteditable="false">{lines}</div></div></div>"#
        )
    }

    #[test]
    fn restores_chrome_selection_preserving_question_and_samples() {
        let code = editor(&[
            "#include &lt;iostream&gt;",
            "using namespace std;",
            "int main()",
            "{",
            &format!("    cout&lt;&lt;&quot;{WIDGET}&quot;&lt;&lt;endl;"),
            "    return 0;",
            "}",
        ]);
        let html = format!("<p>题干</p>{code}<p>样例</p>");
        let text = "打印“Hello World!”，占一行。\n\n#include <iostream>\nusing namespace std;\nint main()\n{\n    cout<<\"\n\"<<endl;\n    return 0;\n}\n\n样例：Hello World!";
        assert_eq!(
            restore_blanks(text, &html).unwrap(),
            Some(text.replace("\"\n\"", "\"@@\""))
        );
    }

    #[test]
    fn code_only_with_multiple_and_standalone_fields() {
        let html = editor(&[
            &format!("<span>call</span>({WIDGET},<textarea data-e2e='blankProblemAnswerInput1'>忽略</textarea>);"),
            "<input data-e2e='blankProblemAnswerInput2'>",
            "<input data-e2e='blankProblemAnswerInput3'>",
            "a &amp;&amp; b;",
        ]);
        assert_eq!(
            restore_blanks("call(,);\r\n\r\na && b;", &html)
                .unwrap()
                .as_deref(),
            Some("call(@@,@@);\n@@\n@@\na && b;")
        );
    }

    #[test]
    fn sixth_blank_has_no_test_id_and_clipped_code_must_not_be_used() {
        let sixth = WIDGET.replace(" data-e2e=\"blankProblemAnswerInput0\"", "");
        let html = editor(&[
            &format!("f({WIDGET},{WIDGET},{WIDGET},{WIDGET},{WIDGET});"),
            &format!("out&lt;&lt;{sixth};"),
        ]);
        let text = "f(,,,,);\nout<<;";
        assert_eq!(
            restore_blanks(text, &html).unwrap().unwrap(),
            "f(@@,@@,@@,@@,@@);\nout<<@@;"
        );
        let clipped = html.replace("out&lt;", "<div class=\"cm-gap\"></div>out&lt;");
        assert!(restore_blanks(text, &clipped)
            .unwrap_err()
            .contains("复制内容"));
    }

    #[test]
    fn skips_unrelated_html_and_hidden_text() {
        assert_eq!(restore_blanks("题目", "<input value='123'>").unwrap(), None);
        let html = editor(&[&format!("x<span hidden>隐藏</span><span style='display: none'>隐藏</span><script>隐藏</script>={WIDGET};")]);
        assert_eq!(
            restore_blanks("x=;", &html).unwrap().as_deref(),
            Some("x=@@;")
        );
    }

    #[test]
    fn rejects_multiple_questions_mismatches_and_ambiguous_code() {
        let html = editor(&[&format!("x={WIDGET};")]);
        assert!(restore_blanks("x=;\nx=;", &format!("{html}{html}")).is_err());
        assert!(restore_blanks("x=;\nx=;", &html).is_err());
        assert!(restore_blanks("y=;", &html).is_err());
        assert!(restore_blanks("题目", WIDGET).is_err());
        assert!(restore_blanks("题目", &editor(&[WIDGET])).is_err());
    }
}
