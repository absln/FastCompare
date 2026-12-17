//! 过滤框的通配语法：`*`、`?`、`**`、行首 `/` 锚定、行尾 `/` 只匹配目录。
//!
//! 只有一种读法：**写出来的模式就是「排除」**，命中就藏起来（UX-26 统一口径）。
//! 不提供 `!` 取反，也不提供「只看匹配」白名单——`!` 按字面字符匹配，写 `!*.md`
//! 只会藏掉名字以 `!` 开头、`.md` 结尾的文件。不写任何规则 = 不过滤。
//! 过滤框里一行一条规则，空格或逗号分隔也认；只看规则本身，不读磁盘上的 `.gitignore`。

/// 一条规则。
#[derive(Debug, Clone)]
struct Rule {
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

    /// 命中任意一条规则就排除（藏起来）；没写规则、或哪条都没命中就留下。
    pub fn keeps(&self, rel: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        let path: Vec<String> = rel
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty())
            .map(|seg| seg.to_lowercase())
            .collect();
        !self
            .rules
            .iter()
            .any(|rule| (!rule.dir_only || is_dir) && rule.hits(&path))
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
        let seg = path.get(si)?;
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

/// 目录过滤里的「大小 / 时间」两个维度。
///
/// Beyond Compare 的文件夹过滤有名称 / 大小 / 时间 / 属性 / 内容多维；这里只收最常用的
/// 两项，而且**不额外加控件**——语法直接写进同一个过滤框，解析时摘出来，剩下的一段仍然
/// 交给 [`Patterns`] 当通配规则：
///
/// ```text
/// size>1M      只看大于 1 MB 的文件（K / M / G / T，大小写都认）
/// size<10K     只看小于 10 KB 的文件
/// newer:7d     只看最近 7 天改过的（s / m / h / d / w，也可以写 2026-12-01）
/// older:30d    只看 30 天没动过的
/// ```
///
/// 判定取「任一侧满足」：左或右有一侧够大就算命中——过滤是帮人少看噪声，不是严格判等。
/// 目录不参与大小 / 时间过滤（目录没有这两个口径），否则父子层级会断。
#[derive(Debug, Default, Clone)]
pub struct Limits {
    min_size: Option<u64>,
    max_size: Option<u64>,
    /// 绝对毫秒时间戳：修改时间不早于它的算「新」。
    newer_than: Option<i64>,
    /// 绝对毫秒时间戳：修改时间不晚于它的算「旧」。
    older_than: Option<i64>,
}

impl Limits {
    /// 从过滤文本里摘出大小 / 时间规则，返回 `(规则, 剩下的通配文本)`。
    pub fn take(text: &str) -> (Self, String) {
        let now = now_ms();
        let mut limits = Limits::default();
        let mut rest: Vec<&str> = Vec::new();
        for raw in text.split([' ', ',', ';', '\t', '\n']) {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            if let Some((op, value)) = size_rule(token) {
                match op {
                    ">" | ">=" => limits.min_size = Some(value),
                    _ => limits.max_size = Some(value),
                }
                continue;
            }
            if let Some(at) = moment_rule(token, "newer:", now) {
                limits.newer_than = Some(at);
                continue;
            }
            if let Some(at) = moment_rule(token, "older:", now) {
                limits.older_than = Some(at);
                continue;
            }
            rest.push(token);
        }
        let rest = rest.join(" ");
        (limits, rest)
    }

    pub fn is_empty(&self) -> bool {
        self.min_size.is_none()
            && self.max_size.is_none()
            && self.newer_than.is_none()
            && self.older_than.is_none()
    }

    /// 这一行还留不留。目录一律留下（层级要连续），没有大小 / 时间信息的行也留下。
    pub fn keeps(&self, row: &crate::model::TreeRow) -> bool {
        if self.is_empty() || row.is_dir {
            return true;
        }
        let sizes: Vec<u64> = [row.left_size, row.right_size]
            .into_iter()
            .flatten()
            .collect();
        if let Some(min) = self.min_size
            && sizes.iter().copied().max().is_some_and(|size| size < min)
        {
            return false;
        }
        if let Some(max) = self.max_size
            && sizes.iter().copied().min().is_some_and(|size| size > max)
        {
            return false;
        }
        let times: Vec<i64> = [row.left_mtime, row.right_mtime]
            .into_iter()
            .flatten()
            .collect();
        if let Some(at) = self.newer_than
            && times.iter().copied().max().is_some_and(|time| time < at)
        {
            return false;
        }
        if let Some(at) = self.older_than
            && times.iter().copied().min().is_some_and(|time| time > at)
        {
            return false;
        }
        true
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0)
}

/// `size>1M` / `size<=2g` → `(">", 1048576)`；不是大小规则就返回 `None`。
fn size_rule(token: &str) -> Option<(&'static str, u64)> {
    let head = token.get(..4)?;
    if !head.eq_ignore_ascii_case("size") {
        return None;
    }
    let body = token.get(4..)?;
    let (op, value) = if let Some(value) = body.strip_prefix(">=") {
        (">=", value)
    } else if let Some(value) = body.strip_prefix("<=") {
        ("<=", value)
    } else if let Some(value) = body.strip_prefix('>') {
        (">", value)
    } else {
        ("<", body.strip_prefix('<')?)
    };
    Some((op, parse_size(value)?))
}

/// `newer:7d` / `older:2026-12-01` → 绝对毫秒时间戳。
fn moment_rule(token: &str, prefix: &str, now: i64) -> Option<i64> {
    let head = token.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    parse_moment(token.get(prefix.len()..)?, now)
}

/// `1024`、`512k`、`1.5M` → 字节数。
fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let (number, unit) = match text.chars().last()? {
        'k' | 'K' => (&text[..text.len() - 1], 1024u64),
        'm' | 'M' => (&text[..text.len() - 1], 1024 * 1024),
        'g' | 'G' => (&text[..text.len() - 1], 1024 * 1024 * 1024),
        't' | 'T' => (&text[..text.len() - 1], 1024 * 1024 * 1024 * 1024),
        'b' | 'B' => (&text[..text.len() - 1], 1),
        _ => (text, 1),
    };
    let value: f64 = number.trim().parse().ok()?;
    if value < 0.0 {
        return None;
    }
    Some((value * unit as f64) as u64)
}

/// `30s` / `15m` / `12h` / `7d` / `2w` → 毫秒。
fn parse_duration(text: &str) -> Option<i64> {
    let text = text.trim();
    let (number, _unit) = text.split_at(text.len().checked_sub(1)?);
    let scale = match text.chars().last()? {
        's' | 'S' => 1_000,
        'm' | 'M' => 60_000,
        'h' | 'H' => 3_600_000,
        'd' | 'D' => 86_400_000,
        'w' | 'W' => 7 * 86_400_000,
        _ => return None,
    };
    let value: i64 = number.trim().parse().ok()?;
    Some(value * scale)
}

/// `2026-12-01` / `2026/12/01` → 当天 00:00 的毫秒时间戳（按 UTC，够用）。
fn parse_date(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text
        .trim()
        .split(['-', '/', '.'])
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }
    let year: i64 = parts[0].parse().ok()?;
    let month: i64 = parts[1].parse().ok()?;
    let day: i64 = parts[2].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400_000)
}

/// 相对时间（`7d`）按「距现在多久」换算成绝对时间戳；日期字面量直接解析。
fn parse_moment(text: &str, now: i64) -> Option<i64> {
    if let Some(span) = parse_duration(text) {
        return Some(now - span);
    }
    parse_date(text)
}

/// Howard Hinnant 的 `days_from_civil`：公历年月日 → 1970-01-01 起的天数。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TreeRow, Verdict};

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

    #[test]
    fn bang_is_just_a_literal_character() {
        // UX-26：过滤只有「命中即排除」，`!` 不再取反、也不再放回。
        assert!(keeps("!*.md", "README.md", false), "带 ! 的规则不该反转");
        assert!(keeps("!*.md", "main.rs", false));
        // 真的是名字以 `!` 开头才命中：照样排除，没有「放回」。
        assert!(!keeps("!*.md", "!note.md", false));
        assert!(keeps("!note.md", "note.md", false));
        assert!(!keeps("!note.md", "!note.md", false));
        // 组合起来也一样：命中任意一条就是排除。
        assert!(!keeps("*.rs !main.rs", "main.rs", false));
        assert!(!keeps("*.rs !main.rs", "lib.rs", false));
        assert!(keeps("*.rs !main.rs", "README.md", false));
    }

    fn file(left: Option<u64>, right: Option<u64>, mtime: Option<i64>) -> TreeRow {
        TreeRow {
            rel: "a.txt".to_string(),
            name: "a.txt".to_string(),
            depth: 1,
            is_dir: false,
            verdict: Verdict::Different,
            left_size: left,
            right_size: right,
            left_mtime: mtime,
            right_mtime: mtime,
            left_crc: None,
            right_crc: None,
            left_sha: None,
            right_sha: None,
            open: false,
            children: 0,
        }
    }

    fn folder() -> TreeRow {
        let mut row = file(None, None, None);
        row.rel = "dir".to_string();
        row.is_dir = true;
        row
    }

    #[test]
    fn limits_are_carved_out_of_the_filter_text() {
        let (limits, rest) = Limits::take("*.bak size>1M newer:7d");
        assert!(!limits.is_empty());
        // 摘掉之后剩下的才是通配规则，`size>` / `newer:` 不该被当成文件名。
        assert_eq!(rest, "*.bak");
        assert!(!Patterns::parse(&rest).is_empty());
        assert!(Limits::take("*.rs").0.is_empty());
    }

    #[test]
    fn size_limits_need_only_one_side_to_match() {
        let megabyte = 1024 * 1024;
        let (limits, _) = Limits::take("size>1M");
        // 只有一侧有文件也算数：过滤是少看噪声，不是严格判等。
        assert!(limits.keeps(&file(Some(2 * megabyte), None, None)));
        assert!(limits.keeps(&file(Some(10), Some(2 * megabyte), None)));
        assert!(!limits.keeps(&file(Some(10), Some(10), None)));
        // 小于号反过来。
        let (limits, _) = Limits::take("size<1K");
        assert!(limits.keeps(&file(Some(10), Some(20), None)));
        assert!(!limits.keeps(&file(Some(2048), Some(4096), None)));
    }

    #[test]
    fn time_limits_read_relative_windows() {
        let day = 86_400_000i64;
        let now = now_ms();
        let (limits, _) = Limits::take("newer:7d");
        assert!(limits.keeps(&file(Some(1), Some(1), Some(now - day))));
        assert!(!limits.keeps(&file(Some(1), Some(1), Some(now - 10 * day))));
        let (limits, _) = Limits::take("older:30d");
        assert!(limits.keeps(&file(Some(1), Some(1), Some(now - 60 * day))));
        assert!(!limits.keeps(&file(Some(1), Some(1), Some(now - day))));
    }

    #[test]
    fn a_date_literal_works_as_a_cutoff() {
        let (limits, _) = Limits::take("older:2020-01-01");
        // 2019-06-01 早于 2020-01-01
        assert!(limits.keeps(&file(Some(1), Some(1), Some(1_559_347_200_000))));
        // 2021-06-01 晚于它
        assert!(!limits.keeps(&file(Some(1), Some(1), Some(1_622_505_600_000))));
    }

    #[test]
    fn folders_and_unknown_syntax_survive_a_size_filter() {
        let (limits, _) = Limits::take("size>1G");
        assert!(limits.keeps(&folder()));
        // 没有大小信息的文件也不该被这条规则吃掉。
        assert!(limits.keeps(&file(None, None, None)));
        // 写错的语法退回普通通配，不会被静默丢弃。
        let (limits, rest) = Limits::take("size~1M");
        assert!(limits.is_empty());
        assert_eq!(rest, "size~1M");
    }
}
