//! HTML → 纯文本（O6）。
//!
//! 目的只有一个：把一份 HTML 的「内容」摊成一行一行，好进现有的文本视图做逐行
//! 对比。不做排版还原、不跑 CSS、不执行脚本 —— 只把块级标签换成换行、单元格换成
//! 制表符、实体解码，其余按空白折叠。中文原样保留。
//!
//! 不追求 HTML5 规范级别的容错：遇到写坏的标签就当普通字符跳过去。

/// 把一份 HTML 转成纯文本。块级元素各占一行，`<td>` / `<th>` 之间用制表符。
pub fn to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2 + 16);
    let bytes = html.as_bytes();
    let mut at = 0usize;
    // <pre> 里保留原始空白，别把缩进吃掉。
    let mut pre = 0usize;
    // 正在吃 <script> / <style> 的内容。
    let mut skip: Option<&'static str> = None;

    while at < bytes.len() {
        if let Some(tag) = skip {
            // 往后找 </script> / </style>，找不到就整段丢掉。
            let needle = format!("</{tag}");
            match html[at..].to_lowercase().find(&needle) {
                Some(pos) => {
                    at += pos;
                    skip = None;
                }
                None => break,
            }
            continue;
        }

        if bytes[at] == b'<' {
            // 注释整段跳过。
            if html[at..].starts_with("<!--") {
                match html[at + 4..].find("-->") {
                    Some(pos) => at = at + 4 + pos + 3,
                    None => break,
                }
                continue;
            }
            let Some(close) = html[at..].find('>') else {
                break;
            };
            let raw = &html[at + 1..at + close];
            at += close + 1;
            let closing = raw.starts_with('/');
            let body = raw.trim_start_matches('/').trim();
            let name: String = body
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            match name.as_str() {
                "script" | "style" if !closing => {
                    skip = Some(if name == "script" { "script" } else { "style" });
                }
                "pre" if !closing => pre += 1,
                "pre" if closing => pre = pre.saturating_sub(1),
                _ => {}
            }
            match name.as_str() {
                "br" | "p" | "div" | "tr" | "li" | "ul" | "ol" | "dl" | "dt" | "dd" | "table"
                | "thead" | "tbody" | "tfoot" | "section" | "article" | "header" | "footer"
                | "blockquote" | "hr" | "form" | "nav" | "aside" | "main" | "figure"
                | "figcaption" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => newline(&mut out),
                "td" | "th" => {
                    if !closing {
                        if !out.is_empty() && !out.ends_with('\n') && !out.ends_with('\t') {
                            out.push('\t');
                        }
                    } else {
                        out.push('\t');
                    }
                }
                _ => {}
            }
            continue;
        }

        // 文本段：一路吃到下一个 '<'，再按空白规则折叠。
        let end = html[at..]
            .find('<')
            .map(|pos| at + pos)
            .unwrap_or(bytes.len());
        let chunk = &html[at..end];
        at = end;
        if pre > 0 {
            out.push_str(chunk);
            continue;
        }
        push_text(&mut out, chunk);
    }

    tidy(&out)
}

/// 文本段按空白折叠：连续空白算一个空格，行首空格丢掉。
fn push_text(out: &mut String, chunk: &str) {
    let mut chars = chunk.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            // 实体：攒到 ';' 为止，认识就解码，不认识原样写回去。
            let mut entity = String::from("&");
            let mut done = false;
            for _ in 0..12 {
                let Some(&next) = chars.peek() else {
                    break;
                };
                chars.next();
                entity.push(next);
                if next == ';' {
                    done = true;
                    break;
                }
            }
            if done {
                match decode_entity(&entity) {
                    Some(text) => push_plain(out, &text),
                    None => push_plain(out, &entity),
                }
            } else {
                push_plain(out, &entity);
            }
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty()
                && !out.ends_with(' ')
                && !out.ends_with('\n')
                && !out.ends_with('\t')
            {
                out.push(' ');
            }
            continue;
        }
        out.push(ch);
    }
}

fn push_plain(out: &mut String, text: &str) {
    for ch in text.chars() {
        if ch == '\n' {
            newline(out);
        } else if ch.is_whitespace() {
            // 解码出来的空白也按一个空格算（`&nbsp;` 连着正文时不会留两个空格）。
            if !out.is_empty()
                && !out.ends_with(' ')
                && !out.ends_with('\n')
                && !out.ends_with('\t')
            {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
}

fn newline(out: &mut String) {
    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// 每行去尾空白、多余空行合成一行、首尾空行去掉。
fn tidy(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end().to_string();
        if line.is_empty() && lines.last().is_some_and(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    let body = entity.strip_prefix('&')?.strip_suffix(';')?;
    let named = match body {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "copy" => "©",
        "reg" => "®",
        "middot" => "·",
        "times" => "×",
        "ldquo" => "“",
        "rdquo" => "”",
        "lsquo" => "‘",
        "rsquo" => "’",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_string());
    }
    let code = if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        let dec = body.strip_prefix('#')?;
        dec.parse::<u32>().ok()?
    };
    char::from_u32(code).map(|ch| ch.to_string())
}

#[cfg(test)]
mod tests {
    use super::to_text;

    #[test]
    fn block_tags_become_lines() {
        let html = "<html><body><h1>标题</h1><p>第一段</p><div>第二段</div></body></html>";
        assert_eq!(to_text(html), "标题\n第一段\n第二段\n");
    }

    #[test]
    fn cells_are_tab_separated() {
        let html = "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>";
        assert_eq!(to_text(html), "a\tb\nc\td\n");
    }

    #[test]
    fn script_and_style_are_dropped() {
        let html = "<style>p{color:red}</style><p>正文</p><script>var a = 1;</script>";
        assert_eq!(to_text(html), "正文\n");
    }

    #[test]
    fn entities_are_decoded() {
        let html = "<p>&lt;b&gt; &amp; &quot;x&quot; &nbsp;&#20013;&#x6587;</p>";
        assert_eq!(to_text(html), "<b> & \"x\" 中文\n");
    }

    #[test]
    fn pre_keeps_indentation() {
        let html = "<pre>  a\n  b</pre>";
        assert_eq!(to_text(html), "  a\n  b\n");
    }

    #[test]
    fn broken_markup_does_not_panic() {
        assert_eq!(to_text("<p>没闭合"), "没闭合\n");
        assert_eq!(to_text("<"), "");
        assert_eq!(to_text(""), "");
        assert_eq!(to_text("<!-- 只有注释 -->"), "");
    }

    #[test]
    fn whitespace_collapses() {
        let html = "<p>a    b\n\n   c</p>";
        assert_eq!(to_text(html), "a b c\n");
    }
}
