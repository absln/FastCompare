//! 目录过滤框用到的两份语法：
//! - 通配规则（`*` / `?` / `**` / 行首锚定 / 行尾只认目录）直接用引擎那份
//!   （`fc_core::pattern::Patterns`）：目录结论也按同一套规则算（UX-38），两处不能有分歧；
//! - 大小 / 时间规则留在界面这一层：它们是「我想看什么」，不参与「目录算不算相同」。
//!
//! 老会话里 `!bin` 这种取反写法在 UX-26 之后已经没有意义（`!` 成了字面字符），
//! 读盘时用 `migrate_bangs` 把行首的 `!` 去掉，还原当年「排除」的意思。

pub use fc_core::pattern::Patterns;

/// 新比较默认带上的过滤规则：一列可以随便改的多行文本（写法跟 `.gitignore` 一个路子）。
///
/// 这个工具是拿来比源码目录的，编译输出、IDE 状态、日志、缓存十次有九次只会在
/// 「仅差异」里制造噪声，还会把父目录一路拖成「不同」。默认这套就是 Beyond Compare
/// 那份常见的排除清单（`.git` / `.vs` / `bin` / `obj` / `target` / `node_modules` /
/// `dist` / `logs` / 缓存目录 / `*.log`），用户可以整段删、整段加。
pub const DEFAULT_RULES: &str = "\
.git/
.vs/
.idea/
wwwroot/
bin/
obj/
target/
node_modules/
dist/
build/
out/
output/
logs/
artifacts/
tests/
.workbuddy/
.ruff_cache/
__pycache__/
*.log";

/// 历史默认清单里出现过的名字：用来判断盘上那套「是不是工具自己发的」。
const PRESET_NAMES: [&str; 22] = [
    ".git",
    ".vs",
    ".idea",
    "wwwroot",
    "bin",
    "obj",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "output",
    "logs",
    "artifacts",
    "tests",
    ".workbuddy",
    ".ruff_cache",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "coverage",
    ".next",
];

/// 把老写法 `!bin` 迁成 `bin`：逐行去掉行首的一个 `!`（后面还有内容才动）。
///
/// UX-26 之前 `!` 表示「排除这条」；之后的语义是「写出来就是排除」，
/// 于是 `!bin` 变成了去找名字叫 `!bin` 的条目——老会话里的 bin / obj / output
/// 排除规则就这样全部失效，构建产物重新挤进列表（UX-39）。
pub fn migrate_bangs(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let lead = line.trim_start();
        let indent = &line[..line.len() - lead.len()];
        let body = lead.strip_prefix('!').unwrap_or(lead);
        let fixed = if lead.starts_with('!') && !body.trim().is_empty() {
            body
        } else {
            lead
        };
        out.push(format!("{indent}{fixed}"));
    }
    // 盘上存的如果还是一套「工具自己发的清单」（每条都是历史上任何一个默认清单里的名字，
    // 且不止一两条），直接换成现在的默认清单：那几条本来就不是用户手写的，跟着版本走。
    // 只要有一条不是预设里的名字（`*.bak`、`/build`、`*.log` 之类），就当成用户自己编的，
    // 一个字符都不动；空规则也不动——「什么都不想滤」是明确的意思。
    let names: Vec<&str> = out
        .iter()
        .map(|line| line.trim().trim_end_matches('/'))
        .filter(|name| !name.is_empty())
        .collect();
    if names.len() >= 3 && names.iter().all(|name| PRESET_NAMES.contains(name)) {
        return DEFAULT_RULES.to_string();
    }
    out.join("\n")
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

    /// UX-39：老会话里的 `!bin` 要迁成 `bin`，迁完的文本仍然按「命中即排除」读。
    #[test]
    fn legacy_bang_rules_are_migrated_to_plain_exclusions() {
        // 整条规则集就是当年自带的那几条：直接升到现在的默认预设（补上 target 等）。
        // 已经迁过一遍、盘上存成 `bin/obj/output` 的会话同样升，不然 dev 会话里的
        // `AgentEdge` 还会因为 `src/relay/target/` 挂在「仅差异」上。
        assert_eq!(
            migrate_bangs("!bin\n!obj \n!output"),
            DEFAULT_RULES.to_string()
        );
        assert_eq!(
            migrate_bangs("bin\nobj \noutput"),
            DEFAULT_RULES.to_string()
        );
        // 上一版默认（bin/obj/target/node_modules）和它被「＋ 忽略清单」补过的变体，
        // 也一并升到现在的清单。
        assert_eq!(
            migrate_bangs("bin/\nobj/\ntarget/\nnode_modules/"),
            DEFAULT_RULES.to_string()
        );
        assert_eq!(
            migrate_bangs("bin/\nobj/\ntarget/\nnode_modules/\noutput/"),
            DEFAULT_RULES.to_string()
        );
        // 空规则是「什么都不滤」的意思，不拿预设去盖。
        assert_eq!(migrate_bangs(""), "");
        assert_eq!(migrate_bangs("\n  \n"), "\n  \n");
        // 只要掺了用户自己写的东西，就只去掉 `!`，不擅自加规则。
        assert_eq!(migrate_bangs("!bin\n*.bak"), "bin\n*.bak");
        // 用户把默认清单删到只剩一条：那是他自己编的，不许拿预设盖回去。
        assert_eq!(migrate_bangs("bin"), "bin");
        assert_eq!(migrate_bangs("dist\ndist"), "dist\ndist");
        // 没有 `!` 的照原样，不碰空格和空行。
        assert_eq!(migrate_bangs("bin\n\n*.bak"), "bin\n\n*.bak");
        // 只有一个 `!` 的残行不动（那确实是名字里带 `!`）。
        assert_eq!(migrate_bangs("!"), "!");
        assert_eq!(migrate_bangs("!!bin"), "!bin");
        // 迁完之后那条规则真的挡得住构建产物：`bin` 命中目录本身，
        // 目录下面的 `bin/Release/...` 由引擎 / 列表的「整棵子树跟着藏」负责。
        let migrated = migrate_bangs("!bin\n!obj");
        assert!(!keeps(&migrated, "src/app/bin", true));
        assert!(!keeps(&migrated, "obj", true));
        assert!(keeps(&migrated, "src/app/main.cs", false));
    }

    /// 默认清单：编译输出、IDE 状态、日志、缓存都得挡住，源码不能误伤。
    #[test]
    fn default_rules_hide_build_output_at_any_depth() {
        for rel in [
            "src/app/bin",
            "src/relay/target",
            "crates/fc-core/target",
            "obj",
            "web/node_modules",
            "Gateway/web/dist",
            "MarkDocs/build",
            "AgentLoop/.vs",
            "Fast Compare/.workbuddy",
            "voice/.ruff_cache",
            "svc/__pycache__",
            "api/artifacts",
            "svc/logs",
            "api/tests",
            "AgentLoop/output",
            "AgentLoop/output/win-x64/Agent-win-x64/wwwroot",
        ] {
            assert!(!keeps(DEFAULT_RULES, rel, true), "{rel} 该被默认挡掉");
        }
        // 文件规则：`*.log` 挡住任意深度的日志。
        assert!(!keeps(DEFAULT_RULES, "user-center/api/server.log", false));
        assert!(keeps(DEFAULT_RULES, "crates/fc-core/src/main.rs", false));
        assert!(keeps(DEFAULT_RULES, "target.md", false));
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
    fn bang_means_explicit_exclude_like_the_default() {
        // UX-61：`!` 是「明确排除」，和不写前缀一个意思（`#` 才是关掉、`+` 才是包含）。
        assert!(!keeps("!*.md", "README.md", false));
        assert!(keeps("!*.md", "main.rs", false));
        // 名字真的以 `!` 开头也能排除：`!` 只说口径，不当字面字符。
        assert!(!keeps("!note.md", "note.md", false));
        // 组合起来也一样：命中任意一条排除就是排除；`+` 才反过来留。
        assert!(!keeps("*.rs !main.rs", "main.rs", false));
        assert!(!keeps("*.rs !main.rs", "lib.rs", false));
        assert!(keeps("*.rs !main.rs", "README.md", false));
        // 三档：排除 / 包含 / 关掉。
        assert!(keeps("+*.rs", "main.rs", false));
        assert!(!keeps("+*.rs", "main.c", false));
        assert!(keeps("+*.rs #*.rs !test_*.rs", "main.rs", false));
        assert!(!keeps("+*.rs #*.rs !test_*.rs", "test_main.rs", false));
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
