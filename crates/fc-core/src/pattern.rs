//! 过滤框的通配语法：`*`、`?`、`**`、行首 `/` 锚定、行尾 `/` 只匹配目录。
//!
//! 一行一条规则，每条规则有三种口径（UX-61）：
//! - 不写前缀 = **排除**（老写法，命中就藏起来）；
//! - `!` 开头 = 同样排除（写清楚「这条是排除」用）；
//! - `+` 开头 = **包含**：只要写了任意一条 `+`，文件就必须命中其中一条才留下
//!   （白名单），目录照旧留着好让树能下去；
//! - `#` 开头 = **不生效**（临时关掉一条规则，不必删掉它）。
//!
//! 空格或逗号分隔也认；只看规则本身，不读磁盘上的 `.gitignore`。
//!
//! 这套规则同时给两个人用：界面拿它藏行，引擎拿它算目录结论（UX-38）——
//! 被排除的条目既不显示、也不参与父目录「是不是相同」的判定。

/// 一条规则的口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 命中就藏起来。
    Exclude,
    /// 白名单：写了一条 `+` 之后，没命中任何 `+` 的文件都不显示。
    Include,
}

/// 一条规则。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    kind: Kind,
    dir_only: bool,
    anchored: bool,
    /// 已经按 `/` 切好的各段，小写。
    segments: Vec<String>,
}

/// 一组规则；空组表示「不过滤」。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Patterns {
    rules: Vec<Rule>,
    /// 有没有 `+` 规则：有就按白名单走（文件必须命中一条才留下）。
    include: bool,
}

impl Patterns {
    pub fn parse(text: &str) -> Self {
        let mut rules = Vec::new();
        let mut include = false;
        for raw in text.split([' ', ',', ';', '\t', '\n']) {
            let mut token = raw.trim();
            if token.is_empty() || token == "/" {
                continue;
            }
            let mut kind = Kind::Exclude;
            if let Some(rest) = token.strip_prefix('#') {
                // 关掉的一条：整个跳过（但别把 `#` 当路径的一部分）。
                let _ = rest;
                continue;
            }
            if let Some(rest) = token.strip_prefix('+') {
                kind = Kind::Include;
                token = rest;
            } else if let Some(rest) = token.strip_prefix('!') {
                token = rest;
            }
            let mut anchored = false;
            if let Some(rest) = token.strip_prefix('/') {
                anchored = true;
                token = rest;
            }
            let mut dir_only = false;
            if let Some(rest) = token.strip_suffix('/') {
                dir_only = true;
                token = rest;
            }
            // 中间出现空段（`a//b`）就当没写；`**` 段保留。
            let segments: Vec<String> = token
                .split(['/', '\\'])
                .filter(|seg| !seg.is_empty())
                .map(|seg| seg.to_lowercase())
                .collect();
            if segments.is_empty() {
                continue;
            }
            if kind == Kind::Include {
                include = true;
            }
            rules.push(Rule {
                kind,
                dir_only,
                anchored,
                segments,
            });
        }
        Self { rules, include }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// 这条路径要不要留下。
    ///
    /// 口径：先看白名单（有 `+` 规则时，文件必须命中一条），再看排除（命中任一条
    /// 就藏起来）。目录永远留着——目录被藏掉，引擎就不会往下走，`+*.rs` 这种
    /// 「只看源码」的写法会把整个树都读不到。
    ///
    /// 这条函数在扫描 / 建行里是**每个条目都要过一遍**的热路径（几十万条目 ×
    /// 十几条规则），所以不切分、不转小写、不分配：先用「规则的最后一段必须对上
    /// 条目自己的名字」做预筛，绝大多数条目在第一行就被筛掉。
    pub fn keeps(&self, rel: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        let name = rel
            .rsplit(['/', '\\'])
            .find(|seg| !seg.is_empty())
            .unwrap_or(rel);
        // 白名单：目录不算（否则整棵树都进不去），文件必须命中一条 `+`。
        if self.include && !is_dir {
            let hit = self.rules.iter().any(|rule| {
                rule.kind == Kind::Include && rule.hits_if(rule_precheck(rule, is_dir, name), rel)
            });
            if !hit {
                return false;
            }
        }
        for rule in &self.rules {
            if rule.kind != Kind::Exclude {
                continue;
            }
            if rule.hits_if(rule_precheck(rule, is_dir, name), rel) {
                return false;
            }
        }
        true
    }
}

/// 预筛：规则的 `dir_only` 与「最后一段必须对上名字」，对不上就不用往下算。
fn rule_precheck(rule: &Rule, is_dir: bool, name: &str) -> bool {
    if rule.dir_only && !is_dir {
        return false;
    }
    match rule.segments.last() {
        Some(last) => last == "**" || segment_match_ci(last, name),
        None => false,
    }
}

impl Rule {
    /// 预筛通过之后再算「整条路径命中没有」。
    fn hits_if(&self, prechecked: bool, rel: &str) -> bool {
        prechecked && self.hits(rel)
    }

    fn hits(&self, rel: &str) -> bool {
        let path: Vec<&str> = rel
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty())
            .collect();
        if self.anchored {
            return match_from(&self.segments, &path, 0) == Some(path.len());
        }
        // 未锚定：从任意一层开始匹配（`*.rs` 能命中 `src/main.rs`）。
        (0..path.len()).any(|start| match_from(&self.segments, &path, start) == Some(path.len()))
    }
}

/// 从 `pat[pi]` 与 `path[si]` 开始比，能整段吃完就返回吃到的位置。
fn match_from(pat: &[String], path: &[&str], si: usize) -> Option<usize> {
    let mut pi = 0;
    let mut si = si;
    while pi < pat.len() {
        if pat[pi] == "**" {
            // `**` 吃掉任意多段（含 0 段）。
            if pi + 1 == pat.len() {
                return Some(path.len());
            }
            for next in si..=path.len() {
                if let Some(end) = match_from(&pat[pi + 1..], path, next) {
                    return Some(end);
                }
            }
            return None;
        }
        let seg = path.get(si)?;
        if !segment_match_ci(&pat[pi], seg) {
            return None;
        }
        pi += 1;
        si += 1;
    }
    Some(si)
}

/// 同上，但忽略大小写、且常见路径**一次分配都没有**（`keeps` 每个条目都要调它）。
///
/// - 全 ASCII（99% 的路径）走字节 + `eq_ignore_ascii_case`，不建字符数组；
/// - 出现非 ASCII 字符（中文目录名之类）才退回 Unicode 折小写那条路，语义不变。
fn segment_match_ci(pat: &str, text: &str) -> bool {
    if pat.is_ascii() && text.is_ascii() {
        return ascii_glob(pat.as_bytes(), text.as_bytes());
    }
    let pat: Vec<char> = pat.chars().collect();
    let text: Vec<char> = text
        .chars()
        .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
        .collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

/// ASCII 版单段通配：`pat` 已小写，`text` 按 ASCII 忽略大小写比。
fn ascii_glob(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi].eq_ignore_ascii_case(&text[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star = Some(pi + 1);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            // 回溯到最近的 `*`，让它多吞一个字符。
            pi = sp;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keeps(text: &str, rel: &str, is_dir: bool) -> bool {
        Patterns::parse(text).keeps(rel, is_dir)
    }

    #[test]
    fn empty_pattern_keeps_everything() {
        assert!(keeps("", "src/main.rs", false));
        assert!(Patterns::parse("  ").is_empty());
    }

    #[test]
    fn bare_name_matches_at_any_depth() {
        assert!(!keeps("main.rs", "src/main.rs", false));
        assert!(!keeps("main.rs", "main.rs", false));
        assert!(keeps("main.rs", "src/main.rs.bak", false));
    }

    #[test]
    fn wildcards_work_inside_a_segment() {
        assert!(!keeps("*.rs", "src/main.rs", false));
        assert!(keeps("*.rs", "README.md", false));
        assert!(!keeps("main.?s", "main.rs", false));
        assert!(keeps("main.?s", "main.rss", false));
    }

    #[test]
    fn anchored_pattern_only_matches_from_the_root() {
        assert!(!keeps("/src/main.rs", "src/main.rs", false));
        assert!(keeps("/src/main.rs", "crates/src/main.rs", false));
    }

    #[test]
    fn double_star_spans_directories() {
        assert!(!keeps("src/**/*.rs", "src/a/b/c.rs", false));
        assert!(!keeps("src/**", "src/a/b/c.rs", false));
        assert!(keeps("src/**", "tests/a.rs", false));
    }

    #[test]
    fn trailing_slash_only_matches_directories() {
        assert!(!keeps("target/", "target", true));
        assert!(keeps("target/", "target", false));
    }

    /// UX-61：前缀决定这条规则的三种口径 —— 不写 / `!` = 排除，`+` = 包含，
    /// `#` = 这一条先关掉。
    #[test]
    fn a_rule_prefix_picks_exclude_include_or_off() {
        // 不写前缀就是排除（老写法照旧）。
        assert!(!keeps("*.md", "README.md", false));
        // `!` 写清楚也是排除，效果一样。
        assert!(!keeps("!*.md", "README.md", false));
        assert!(!keeps("!note.md", "note.md", false));
        assert!(!keeps("*.rs !main.rs", "main.rs", false));
        assert!(!keeps("*.rs !main.rs", "lib.rs", false));
        assert!(keeps("*.rs !main.rs", "README.md", false));
        // `#` 关掉一条：写什么都当没写（`#` 要紧贴规则，空一格就成了另一条规则）。
        assert!(keeps("#*.md", "README.md", false));
        assert!(keeps("#target/", "target", true));
        assert!(Patterns::parse("#*.md").is_empty());
    }

    /// `+` 是白名单：文件必须命中一条 `+` 才留下，目录照旧留着好让树能下去。
    #[test]
    fn include_rules_keep_only_what_they_match() {
        assert!(keeps("+*.rs", "src/main.rs", false));
        assert!(!keeps("+*.rs", "src/main.c", false));
        assert!(keeps("+*.rs", "src", true), "目录不能用白名单挡掉");
        // 白名单里还能再排除掉几条。
        assert!(!keeps("+*.rs !test_*.rs", "src/test_main.rs", false));
        assert!(keeps("+*.rs !test_*.rs", "src/main.rs", false));
        // 两条 `+` 是「或」：命中任一就留下。
        assert!(keeps("+*.rs\n+*.md", "README.md", false));
        assert!(keeps("+*.rs\n+*.md", "src/main.rs", false));
        assert!(!keeps("+*.rs\n+*.md", "build.sh", false));
    }
}
