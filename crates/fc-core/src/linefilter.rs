//! 忽略行规则：命中的行整行不参与比较。
//!
//! 一行一条规则，`#` 开头的行当注释；`re:` 前缀按正则（命中即算），其余按通配
//! （`*` 任意串、`?` 单字符，整行匹配）。

use std::fmt;

#[derive(Debug, Clone, Default)]
pub struct LineMatcher {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone)]
enum Rule {
    Glob(String),
    Regex(regex::Regex),
}

impl LineMatcher {
    /// 一行一条；`re:` 走正则，空行与 `#` 开头忽略。正则写错直接报出来。
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut rules = Vec::new();
        for raw in text.lines() {
            let rule = raw.trim();
            if rule.is_empty() || rule.starts_with('#') {
                continue;
            }
            rules.push(match rule.strip_prefix("re:") {
                Some(source) => match regex::Regex::new(source) {
                    Ok(re) => Rule::Regex(re),
                    Err(err) => return Err(format!("{rule}（{err}）")),
                },
                None => Rule::Glob(rule.to_string()),
            });
        }
        Ok(Self { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn matches(&self, line: &str) -> bool {
        self.rules.iter().any(|rule| match rule {
            Rule::Glob(pattern) => glob_hit(pattern, line),
            Rule::Regex(re) => re.is_match(line),
        })
    }
}

impl fmt::Display for LineMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (ix, rule) in self.rules.iter().enumerate() {
            if ix > 0 {
                f.write_str("；")?;
            }
            match rule {
                Rule::Glob(pattern) => f.write_str(pattern)?,
                Rule::Regex(re) => write!(f, "re:{}", re.as_str())?,
            }
        }
        Ok(())
    }
}

/// 整行通配：`*` 吞任意串，`?` 收一个字符，其余按字面。
fn glob_hit(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<usize> = None;
    let mut mark = 0;
    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(at) = star {
            pi = at + 1;
            mark += 1;
            ti = mark;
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

    #[test]
    fn globs_match_whole_lines() {
        let rules = LineMatcher::parse("-- *\nts=?*").unwrap();
        assert!(rules.matches("-- 生成时间 2026-12-31"));
        assert!(rules.matches("ts=9"));
        assert!(!rules.matches("x -- y"));
        assert!(!rules.matches("ts="));
    }

    #[test]
    fn regex_rules_and_comments() {
        let rules = LineMatcher::parse("# 注释\nre:^\\s*//.*\n\nre:^id=\\d+$").unwrap();
        assert_eq!(rules.len(), 2);
        assert!(rules.matches("  // 编译产物"));
        assert!(rules.matches("id=42"));
        assert!(!rules.matches("id=x"));
        assert!(LineMatcher::parse("").unwrap().is_empty());
        assert!(LineMatcher::parse("re:[").is_err());
    }
}
