//! 过滤框的 gitignore 语法：`*`、`?`、`**`、行首 `/` 锚定、行尾 `/` 只匹配目录、`!` 取反。
//!
//! 过滤框里空格或逗号分隔多条规则，和 `.gitignore` 一样：先按顺序判定，
//! 后面的规则覆盖前面的，最后一条说了算；只看规则本身，不读磁盘上的 `.gitignore`。

/// 一条规则。
#[derive(Debug, Clone)]
struct Rule {
    negate: bool,
    dir_only: bool,
    anchored: bool,
    /// 已经按 `/` 切好的各段，小写。
    segments: Vec<String>,
}

/// 一组规则；空组表示「不过滤」。
#[derive(Debug, Default, Clone)]
pub struct Patterns {
    rules: Vec<Rule>,
}

impl Patterns {
    pub fn parse(text: &str) -> Self {
        let mut rules = Vec::new();
        for raw in text.split([' ', ',', ';', '\t', '\n']) {
            let mut token = raw.trim();
            if token.is_empty() || token == "/" {
                continue;
            }
            let mut negate = false;
            if let Some(rest) = token.strip_prefix('!') {
                negate = true;
                token = rest.trim();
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
            rules.push(Rule {
                negate,
                dir_only,
                anchored,
                segments,
            });
        }
        Self { rules }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// 这一行要不要留下。没有任何「保留」规则时，只要不是被 `!` 命中就留下。
    pub fn keeps(&self, rel: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        let path: Vec<String> = rel
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty())
            .map(|seg| seg.to_lowercase())
            .collect();
        let mut kept: Option<bool> = None;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule.hits(&path) {
                kept = Some(!rule.negate);
            }
        }
        kept.unwrap_or_else(|| !self.rules.iter().any(|rule| !rule.negate))
    }
}

impl Rule {
    fn hits(&self, path: &[String]) -> bool {
        if self.anchored {
            return match_from(&self.segments, path, 0) == Some(path.len());
        }
        // 未锚定：从任意一层开始匹配（`*.rs` 能命中 `src/main.rs`）。
        (0..path.len()).any(|start| match_from(&self.segments, path, start) == Some(path.len()))
    }
}

/// 从 `pat[pi]` 与 `path[si]` 开始比，能整段吃完就返回吃到的位置。
fn match_from(pat: &[String], path: &[String], si: usize) -> Option<usize> {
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
        let Some(seg) = path.get(si) else {
            return None;
        };
        if !segment_match(&pat[pi], seg) {
            return None;
        }
        pi += 1;
        si += 1;
    }
    Some(si)
}

/// 单段通配：`*` 任意字符、`?` 单个字符，其余按字面。
fn segment_match(pat: &str, text: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    let text: Vec<char> = text.chars().collect();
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
        assert!(keeps("main.rs", "src/main.rs", false));
        assert!(keeps("main.rs", "main.rs", false));
        assert!(!keeps("main.rs", "src/main.rs.bak", false));
    }

    #[test]
    fn wildcards_work_inside_a_segment() {
        assert!(keeps("*.rs", "src/main.rs", false));
        assert!(!keeps("*.rs", "README.md", false));
        assert!(keeps("main.?s", "main.rs", false));
        assert!(!keeps("main.?s", "main.rss", false));
    }

    #[test]
    fn anchored_pattern_only_matches_from_the_root() {
        assert!(keeps("/src/main.rs", "src/main.rs", false));
        assert!(!keeps("/src/main.rs", "crates/src/main.rs", false));
    }

    #[test]
    fn double_star_spans_directories() {
        assert!(keeps("src/**/*.rs", "src/a/b/c.rs", false));
        assert!(keeps("src/**", "src/a/b/c.rs", false));
        assert!(!keeps("src/**", "tests/a.rs", false));
    }

    #[test]
    fn trailing_slash_only_matches_directories() {
        assert!(keeps("target/", "target", true));
        assert!(!keeps("target/", "target", false));
    }

    #[test]
    fn negation_removes_a_match() {
        assert!(!keeps("*.rs !main.rs", "main.rs", false));
        assert!(keeps("*.rs !main.rs", "lib.rs", false));
    }

    #[test]
    fn only_negation_hides_the_matched_entries() {
        assert!(!keeps("!*.md", "README.md", false));
        assert!(keeps("!*.md", "main.rs", false));
    }

    #[test]
    fn later_rules_win() {
        assert!(keeps("*.rs !main.rs main.rs", "main.rs", false));
    }
}
