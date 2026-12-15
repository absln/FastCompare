//! 语法着色的最小实现：按扩展名挑语言，逐行把文字切成带色调的区间。
//!
//! 目标不是做 IDE 级的解析器，而是让差异视图里的关键字、字符串、注释、数字
//! 有颜色可分。注释和字符串只按单行处理——对比较视图来说，跨行状态收益不大，
//! 但代价是整窗重算。

use std::path::Path;

use fc_core::inline::Segment;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Keyword,
    Str,
    Num,
    Comment,
    Type,
    Macro,
    Tag,
    Attr,
    Punct,
}

impl Tone {
    /// 深色底上的配色，接近常见编辑器的深色高亮主题。
    pub fn color(self) -> u32 {
        match self {
            Tone::Plain => 0xd7dae0,
            Tone::Keyword => 0xc792ea,
            Tone::Str => 0xa9dc76,
            Tone::Num => 0xf78c6c,
            Tone::Comment => 0x66707d,
            Tone::Type => 0x82aaff,
            Tone::Macro => 0xffcb6b,
            Tone::Tag => 0xf07178,
            Tone::Attr => 0xffcb6b,
            Tone::Punct => 0x8f96a3,
        }
    }
}

/// 一段字符区间（按 `char` 下标，不是字节），方便直接和行内差分对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tok {
    pub start: usize,
    pub end: usize,
    pub tone: Tone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Plain,
    Rust,
    C,
    Js,
    Python,
    Shell,
    Json,
    Toml,
    Yaml,
    Html,
    Css,
    Markdown,
    Sql,
}

impl Lang {
    /// 手动指定时下拉里列出的全部语言（顺序按常用度）。
    pub const ALL: [Lang; 13] = [
        Lang::Plain,
        Lang::Rust,
        Lang::C,
        Lang::Js,
        Lang::Python,
        Lang::Shell,
        Lang::Json,
        Lang::Toml,
        Lang::Yaml,
        Lang::Html,
        Lang::Css,
        Lang::Markdown,
        Lang::Sql,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Lang::Plain => "纯文本",
            Lang::Rust => "Rust",
            Lang::C => "C 系",
            Lang::Js => "JS/TS",
            Lang::Python => "Python",
            Lang::Shell => "Shell",
            Lang::Json => "JSON",
            Lang::Toml => "TOML",
            Lang::Yaml => "YAML",
            Lang::Html => "HTML",
            Lang::Css => "CSS",
            Lang::Markdown => "Markdown",
            Lang::Sql => "SQL",
        }
    }
}

/// 按扩展名挑语言；认不出来就当纯文本（也许只开行内高亮）。
pub fn lang_of(path: &Path) -> Lang {
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => Lang::Rust,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "m" | "mm" | "java" | "cs" | "go" | "kt"
        | "swift" | "scala" | "dart" => Lang::C,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "vue" => Lang::Js,
        "py" | "pyi" => Lang::Python,
        "sh" | "bash" | "zsh" | "ps1" | "psm1" | "bat" | "cmd" => Lang::Shell,
        "json" | "jsonc" | "json5" => Lang::Json,
        "toml" => Lang::Toml,
        "yml" | "yaml" => Lang::Yaml,
        "html" | "htm" | "xml" | "xhtml" | "svg" | "vue.html" => Lang::Html,
        "css" | "scss" | "less" => Lang::Css,
        "md" | "markdown" | "mdx" => Lang::Markdown,
        "sql" => Lang::Sql,
        _ => Lang::Plain,
    }
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "unsafe", "use",
    "where", "while", "true", "false",
];

const C_KEYWORDS: &[&str] = &[
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constexpr",
    "continue",
    "default",
    "delete",
    "do",
    "double",
    "else",
    "enum",
    "explicit",
    "extern",
    "false",
    "final",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "int",
    "interface",
    "long",
    "namespace",
    "new",
    "nullptr",
    "operator",
    "override",
    "package",
    "private",
    "protected",
    "public",
    "register",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "struct",
    "super",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
    "func",
    "var",
    "go",
    "defer",
    "chan",
    "map",
    "range",
    "import",
    "extends",
    "implements",
    "throws",
    "val",
    "fun",
    "when",
    "object",
    "data",
];

const JS_KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "of",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "yield",
    "enum",
    "declare",
    "readonly",
    "as",
    "satisfies",
];

const PY_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while",
    "with", "yield", "match", "case", "self",
];

const SH_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "case", "esac",
    "function", "return", "local", "export", "set", "unset", "echo", "cd", "exit", "source",
    "param", "begin", "process", "end", "foreach", "try", "catch", "finally", "throw", "using",
];

const SQL_KEYWORDS: &[&str] = &[
    "select", "from", "where", "insert", "into", "values", "update", "set", "delete", "create",
    "table", "drop", "alter", "join", "left", "right", "inner", "outer", "on", "group", "by",
    "order", "having", "limit", "offset", "union", "all", "distinct", "as", "and", "or", "not",
    "null", "is", "in", "like", "case", "when", "then", "else", "end", "with",
];

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn is_number_start(c: char) -> bool {
    c.is_ascii_digit()
}

fn keyword_tone(word: &str, keywords: &[&str]) -> Option<Tone> {
    if keywords.contains(&word) {
        return Some(Tone::Keyword);
    }
    // SQL 之类习惯大写，按大小写不敏感再试一次。
    if keywords
        .iter()
        .any(|kw| kw.len() == word.len() && kw.eq_ignore_ascii_case(word))
    {
        return Some(Tone::Keyword);
    }
    None
}

struct Rules {
    line_comment: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    keywords: &'static [&'static str],
    lifetime: bool,
}

fn rules_for(lang: Lang) -> Rules {
    match lang {
        Lang::Rust => Rules {
            line_comment: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: &['"', '\''],
            keywords: RUST_KEYWORDS,
            lifetime: true,
        },
        Lang::C => Rules {
            line_comment: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: &['"', '\''],
            keywords: C_KEYWORDS,
            lifetime: false,
        },
        Lang::Js => Rules {
            line_comment: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: &['"', '\'', '`'],
            keywords: JS_KEYWORDS,
            lifetime: false,
        },
        Lang::Python => Rules {
            line_comment: &["#"],
            block_comment: None,
            quotes: &['"', '\''],
            keywords: PY_KEYWORDS,
            lifetime: false,
        },
        Lang::Shell => Rules {
            line_comment: &["#"],
            block_comment: Some(("<#", "#>")),
            quotes: &['"', '\''],
            keywords: SH_KEYWORDS,
            lifetime: false,
        },
        Lang::Json => Rules {
            line_comment: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: &['"'],
            keywords: &["true", "false", "null"],
            lifetime: false,
        },
        Lang::Toml => Rules {
            line_comment: &["#"],
            block_comment: None,
            quotes: &['"', '\''],
            keywords: &["true", "false"],
            lifetime: false,
        },
        Lang::Yaml => Rules {
            line_comment: &["#"],
            block_comment: None,
            quotes: &['"', '\''],
            keywords: &["true", "false", "null", "yes", "no"],
            lifetime: false,
        },
        Lang::Sql => Rules {
            line_comment: &["--"],
            block_comment: Some(("/*", "*/")),
            quotes: &['\'', '"'],
            keywords: SQL_KEYWORDS,
            lifetime: false,
        },
        Lang::Css => Rules {
            line_comment: &[],
            block_comment: Some(("/*", "*/")),
            quotes: &['"', '\''],
            keywords: &[],
            lifetime: false,
        },
        Lang::Html | Lang::Markdown | Lang::Plain => Rules {
            line_comment: &[],
            block_comment: None,
            quotes: &['"'],
            keywords: &[],
            lifetime: false,
        },
    }
}

/// 一行文字切成带色调的区间，区间不含首尾空白。
pub fn tokens(lang: Lang, line: &str) -> Vec<Tok> {
    match lang {
        Lang::Plain => Vec::new(),
        Lang::Markdown => markdown(line),
        Lang::Html => html(line),
        _ => generic(lang, line),
    }
}

fn generic(lang: Lang, line: &str) -> Vec<Tok> {
    let rules = rules_for(lang);
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;

    while i < n {
        let c = chars[i];

        if c.is_whitespace() {
            i += 1;
            continue;
        }

        // 行注释：一直吃到行尾。
        if rules
            .line_comment
            .iter()
            .any(|mark| starts_with(&chars, i, mark))
        {
            push(&mut out, i, n, Tone::Comment);
            break;
        }

        // 块注释：单行内的 /* … */；没闭合就吃到行尾。
        if let Some((open, close)) = rules.block_comment {
            if starts_with(&chars, i, open) {
                let end = find_from(&chars, i + open.chars().count(), close).unwrap_or(n);
                let end = (end + close.chars().count()).min(n);
                push(&mut out, i, end, Tone::Comment);
                i = end;
                continue;
            }
        }

        // Rust 的生命周期 `'a` 不是字符字面量，别当成没闭合的字符串。
        if rules.lifetime
            && c == '\''
            && chars.get(i + 1).is_some_and(|next| is_ident_start(*next))
            && chars.get(i + 2) != Some(&'\'')
        {
            let mut end = i + 2;
            while end < n && is_ident(chars[end]) {
                end += 1;
            }
            push(&mut out, i, end, Tone::Plain);
            i = end;
            continue;
        }

        // 字符串：同引号闭合，支持反斜杠转义。
        if rules.quotes.contains(&c) {
            let end = string_end(&chars, i, c);
            push(&mut out, i, end, Tone::Str);
            i = end;
            continue;
        }

        if is_number_start(c) {
            let mut end = i + 1;
            while end < n
                && (chars[end].is_ascii_alphanumeric()
                    || chars[end] == '.'
                    || chars[end] == '_'
                    || ((chars[end] == '+' || chars[end] == '-')
                        && matches!(chars[end - 1], 'e' | 'E')))
            {
                end += 1;
            }
            push(&mut out, i, end, Tone::Num);
            i = end;
            continue;
        }

        if is_ident_start(c) {
            let mut end = i + 1;
            while end < n && is_ident(chars[end]) {
                end += 1;
            }
            let word: String = chars[i..end].iter().collect();
            let tone = if let Some(tone) = keyword_tone(&word, rules.keywords) {
                tone
            } else if chars.get(end) == Some(&'!') {
                // 宏调用：foo!(...)
                end += 1;
                Tone::Macro
            } else if word.chars().next().is_some_and(|c| c.is_uppercase()) {
                Tone::Type
            } else if lang == Lang::Css && next_significant(&chars, end) == Some(':') {
                Tone::Attr
            } else if lang == Lang::Toml && next_significant(&chars, end) == Some('=') {
                Tone::Attr
            } else {
                Tone::Plain
            };
            push(&mut out, i, end, tone);
            i = end;
            continue;
        }

        // 其它可见字符按标点处理，连续的标点合成一段。
        let mut end = i + 1;
        while end < n
            && !chars[end].is_whitespace()
            && !is_ident(chars[end])
            && !rules.quotes.contains(&chars[end])
        {
            end += 1;
        }
        push(&mut out, i, end.min(n), Tone::Punct);
        i = end.min(n);
    }

    out
}

/// HTML / XML：标签名、属性、字符串分开着色，注释整行灰掉。
fn html(line: &str) -> Vec<Tok> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0;

    while i < n {
        if starts_with(&chars, i, "<!--") {
            push(&mut out, i, n, Tone::Comment);
            break;
        }
        if chars[i] == '<' {
            let mut end = i + 1;
            while end < n && chars[end] != '>' {
                end += 1;
            }
            let end = (end + 1).min(n);
            // 标签内部再切：第一个名字是标签，`=` 前面的名字是属性。
            let mut j = i + 1;
            let mut first = true;
            while j < end {
                let c = chars[j];
                if c.is_whitespace() || c == '<' || c == '>' || c == '/' || c == '=' {
                    j += 1;
                    continue;
                }
                if c == '"' || c == '\'' {
                    let q_end = string_end(&chars, j, c).min(end);
                    push(&mut out, j, q_end, Tone::Str);
                    j = q_end;
                    continue;
                }
                let mut k = j + 1;
                while k < end && is_ident(chars[k]) {
                    k += 1;
                }
                let tone = if first { Tone::Tag } else { Tone::Attr };
                push(&mut out, j, k, tone);
                first = false;
                j = k;
            }
            i = end;
            continue;
        }
        i += 1;
    }

    out
}

/// Markdown：标题、列表符号、行内代码、链接。
fn markdown(line: &str) -> Vec<Tok> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let trimmed = line.trim_start();
    let indent = n - trimmed.chars().count();

    if trimmed.starts_with('#') {
        push(&mut out, indent, n, Tone::Keyword);
        return out;
    }
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        push(&mut out, indent, n, Tone::Comment);
        return out;
    }
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("> ") {
        push(&mut out, indent, indent + 1, Tone::Punct);
    }

    let mut i = indent;
    while i < n {
        if chars[i] == '`' {
            let end = find_char(&chars, i + 1, '`').map(|e| e + 1).unwrap_or(n);
            push(&mut out, i, end, Tone::Str);
            i = end;
            continue;
        }
        if chars[i] == '[' {
            if let Some(close) = find_char(&chars, i + 1, ']') {
                push(&mut out, i, close + 1, Tone::Type);
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }

    out
}

fn starts_with(chars: &[char], at: usize, mark: &str) -> bool {
    let mark: Vec<char> = mark.chars().collect();
    at + mark.len() <= chars.len() && chars[at..at + mark.len()] == mark[..]
}

fn find_from(chars: &[char], from: usize, mark: &str) -> Option<usize> {
    let mark: Vec<char> = mark.chars().collect();
    if mark.is_empty() {
        return None;
    }
    let mut i = from;
    while i + mark.len() <= chars.len() {
        if chars[i..i + mark.len()] == mark[..] {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|ix| chars[*ix] == target)
}

/// 从 `from` 开始跳过空白，取第一个可见字符（TOML / CSS 用来判断 `=`、`:`）。
fn next_significant(chars: &[char], from: usize) -> Option<char> {
    chars[from.min(chars.len())..]
        .iter()
        .copied()
        .find(|c| !c.is_whitespace())
}

fn string_end(chars: &[char], start: usize, quote: char) -> usize {
    let n = chars.len();
    let mut i = start + 1;
    while i < n {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    n
}

fn push(out: &mut Vec<Tok>, start: usize, end: usize, tone: Tone) {
    if end <= start || tone == Tone::Plain {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.tone == tone && last.end == start {
            last.end = end;
            return;
        }
    }
    out.push(Tok { start, end, tone });
}

/// 行内差分的结果展开成逐字符掩码，方便和语法着色逐字合并。
pub fn changed_mask(text: &str, segments: &[Segment]) -> Vec<bool> {
    let mut mask = Vec::with_capacity(text.chars().count());
    for segment in segments {
        let len = segment.text.chars().count();
        mask.extend(std::iter::repeat(segment.changed).take(len));
    }
    let want = text.chars().count();
    mask.resize(want, false);
    mask
}

/// 渲染用的最终片段：文字 + 前景色 + 是否要画改动底色。
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub text: String,
    pub color: u32,
    pub changed: bool,
}

/// 把语法着色和行内改动合成一串片段：同色、同改动状态的相邻字符并成一段。
pub fn pieces(text: &str, toks: &[Tok], mask: Option<&[bool]>, plain: u32) -> Vec<Piece> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut colors = vec![plain; chars.len()];
    for tok in toks {
        for slot in colors
            .iter_mut()
            .take(tok.end.min(chars.len()))
            .skip(tok.start)
        {
            *slot = tok.tone.color();
        }
    }

    let mut out: Vec<Piece> = Vec::new();
    let mut start = 0;
    let changed_at = |ix: usize| mask.and_then(|mask| mask.get(ix).copied()).unwrap_or(false);
    for ix in 1..chars.len() {
        if colors[ix] != colors[start] || changed_at(ix) != changed_at(start) {
            out.push(Piece {
                text: chars[start..ix].iter().collect(),
                color: colors[start],
                changed: changed_at(start),
            });
            start = ix;
        }
    }
    out.push(Piece {
        text: chars[start..].iter().collect(),
        color: colors[start],
        changed: changed_at(start),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn langs(path: &str) -> Lang {
        lang_of(&PathBuf::from(path))
    }

    fn tone_at(line: &str, lang: Lang, word: &str) -> Tone {
        let chars: Vec<char> = line.chars().collect();
        let start = line.find(word).expect("word in line");
        let start = line[..start].chars().count();
        let end = start + word.chars().count();
        assert!(end <= chars.len());
        tokens(lang, line)
            .into_iter()
            .find(|tok| tok.start <= start && tok.end >= end)
            .map(|tok| tok.tone)
            .unwrap_or(Tone::Plain)
    }

    #[test]
    fn extensions_map_to_languages() {
        assert_eq!(langs("a.rs"), Lang::Rust);
        assert_eq!(langs("a.TSX"), Lang::Js);
        assert_eq!(langs("a.py"), Lang::Python);
        assert_eq!(langs("a.json"), Lang::Json);
        assert_eq!(langs("a.md"), Lang::Markdown);
        assert_eq!(langs("a.unknown"), Lang::Plain);
    }

    #[test]
    fn rust_keywords_strings_comments() {
        let line = "pub fn main() -> Result<()> { let s = \"hi\"; } // tail";
        assert_eq!(tone_at(line, Lang::Rust, "pub"), Tone::Keyword);
        assert_eq!(tone_at(line, Lang::Rust, "Result"), Tone::Type);
        assert_eq!(tone_at(line, Lang::Rust, "\"hi\""), Tone::Str);
        assert_eq!(tone_at(line, Lang::Rust, "// tail"), Tone::Comment);
    }

    #[test]
    fn numbers_and_macros_in_rust() {
        let line = "let n = 0x1F_u8 + 3.5; println!(\"x\");";
        assert_eq!(tone_at(line, Lang::Rust, "0x1F_u8"), Tone::Num);
        assert_eq!(tone_at(line, Lang::Rust, "println!"), Tone::Macro);
    }

    #[test]
    fn lifetime_is_not_a_string() {
        let line = "fn f<'a>(x: &'a str) {}";
        let toks = tokens(Lang::Rust, line);
        assert!(
            toks.iter().all(|tok| tok.tone != Tone::Str),
            "lifetime 不该被当成字符串：{toks:?}"
        );
    }

    #[test]
    fn python_hash_comment() {
        let line = "def f(x):  # 注释";
        assert_eq!(tone_at(line, Lang::Python, "def"), Tone::Keyword);
        assert_eq!(tone_at(line, Lang::Python, "# 注释"), Tone::Comment);
    }

    #[test]
    fn html_tags_and_attrs() {
        let line = "<div class=\"row\" id='x'>";
        assert_eq!(tone_at(line, Lang::Html, "div"), Tone::Tag);
        assert_eq!(tone_at(line, Lang::Html, "class"), Tone::Attr);
        assert_eq!(tone_at(line, Lang::Html, "\"row\""), Tone::Str);
    }

    #[test]
    fn markdown_heading_and_code() {
        assert_eq!(tone_at("## 标题", Lang::Markdown, "## 标题"), Tone::Keyword);
        assert_eq!(
            tone_at("看 `code` 就行", Lang::Markdown, "`code`"),
            Tone::Str
        );
    }

    #[test]
    fn pieces_merge_equal_runs_and_track_changes() {
        let text = "let x = 1;";
        let toks = tokens(Lang::Rust, text);
        let mask = vec![false, false, false, false, false, false, true, false, false];
        let pieces = pieces(text, &toks, Some(&mask), 0xd7dae0);
        let rebuilt: String = pieces.iter().map(|piece| piece.text.clone()).collect();
        assert_eq!(rebuilt, text, "片段必须能拼回原文");
        assert!(pieces.iter().any(|piece| piece.changed));
        assert_eq!(
            pieces.first().map(|piece| piece.color),
            Some(Tone::Keyword.color())
        );
    }

    #[test]
    fn mask_matches_char_count() {
        let segments = vec![
            Segment {
                text: "ab".to_string(),
                changed: false,
            },
            Segment {
                text: "中".to_string(),
                changed: true,
            },
        ];
        assert_eq!(changed_mask("ab中", &segments), vec![false, false, true]);
    }
}
