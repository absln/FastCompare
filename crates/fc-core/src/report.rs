//! 比较报告：文件差异与目录差异的 HTML / CSV / JSON。
//!
//! 命令行与界面共用这一份，口径只有一套（M4）：命令行打印它，界面把它写进用户选的
//! 文件里。HTML 的报告样式、锚点命名、行号与转义都在这里统一。

use std::io::Read;
use std::path::Path;

use crate::diff::{DiffResult, Tag};
use crate::dirdiff::{DirReport, Status as DirStatus};
use crate::error::Result;

/// 按行号取文本：`TextFile` / 流式读 / 内存里的一堆行都能满足它。
pub trait Lines {
    fn count(&self) -> usize;
    fn line(&mut self, index: usize) -> Result<String>;
}

/// 已经在内存里的行（界面把两侧原文摊在这里）；末尾换行按行剥掉。
pub struct VecLines(pub Vec<String>);

impl VecLines {
    pub fn of_text(text: &str) -> Self {
        VecLines(
            text.split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
                .collect(),
        )
    }

    pub fn of_file(path: &Path) -> std::io::Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.read_to_end(&mut bytes)?;
        Ok(Self::of_text(&String::from_utf8_lossy(&bytes)))
    }
}

impl Lines for VecLines {
    fn count(&self) -> usize {
        self.0.len()
    }

    fn line(&mut self, index: usize) -> Result<String> {
        Ok(self.0.get(index).cloned().unwrap_or_default())
    }
}

impl Lines for crate::textfile::TextFile {
    fn count(&self) -> usize {
        self.line_count()
    }

    fn line(&mut self, index: usize) -> Result<String> {
        Ok(crate::textfile::TextFile::line(self, index).to_string())
    }
}

pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 报告外壳：标题、样式、两侧标签，`<table>` 已经开好，收尾自己补。
pub fn html_shell(left_label: &str, right_label: &str) -> String {
    format!(
        concat!(
            "<!doctype html>\n<html lang=\"zh\">\n<head>\n<meta charset=\"utf-8\">\n",
            "<title>fcmp 比较报告</title>\n<style>\n",
            "body{{background:#14161a;color:#e6e8eb;font:13px/1.5 'Cascadia Mono',Consolas,monospace;margin:24px}}\n",
            "h1{{font-size:16px;font-weight:600;margin:0 0 12px}}\n",
            ".labels{{color:#8b93a1;margin:0 0 16px}}\n",
            ".labels span+span:before{{content:'  ⇄  ';color:#3d7eff}}\n",
            "table{{border-collapse:collapse;width:100%;table-layout:fixed}}\n",
            "td{{padding:1px 8px;vertical-align:top;white-space:pre-wrap;word-break:break-all}}\n",
            "td.no{{width:64px;text-align:right;color:#5d6674;user-select:none}}\n",
            "tr.diff td.code{{background:#2a1f16}}\n",
            "tr.minor td.code{{background:#1b2330;color:#8296b4}}\n",
            "tr.same td.code{{color:#8b93a1}}\n",
            "tr.hunk td{{background:#22262e;color:#3d7eff;padding:2px 8px;font-weight:600}}\n",
            "tr.gap td{{color:#5d6674;background:#191c22;padding:2px 8px}}\n",
            "tr.more td{{color:#5d6674;padding:2px 8px}}\n",
            "a{{color:#7ea6ff;text-decoration:none}}\n",
            "a:hover{{text-decoration:underline}}\n",
            "h2{{font-size:13px;font-weight:600;margin:20px 0 6px;padding-top:8px;border-top:1px solid #2a2e36}}\n",
            "h2:target{{color:#7ea6ff}}\n",
            "</style>\n</head>\n<body>\n<h1>fcmp 比较报告</h1>\n",
            "<p class=\"labels\"><span>{}</span><span>{}</span></p>\n<table>\n"
        ),
        html_escape(left_label),
        html_escape(right_label),
    )
}

pub fn html_row(
    out: &mut String,
    class: &str,
    lno: Option<usize>,
    ltext: Option<&str>,
    rno: Option<usize>,
    rtext: Option<&str>,
) {
    out.push_str("<tr class=\"");
    out.push_str(class);
    out.push_str("\"><td class=\"no\">");
    if let Some(n) = lno {
        out.push_str(&n.to_string());
    }
    out.push_str("</td><td class=\"code\">");
    if let Some(text) = ltext {
        out.push_str(&html_escape(text.trim_end_matches(['\r', '\n'])));
    }
    out.push_str("</td><td class=\"no\">");
    if let Some(n) = rno {
        out.push_str(&n.to_string());
    }
    out.push_str("</td><td class=\"code\">");
    if let Some(text) = rtext {
        out.push_str(&html_escape(text.trim_end_matches(['\r', '\n'])));
    }
    out.push_str("</td></tr>\n");
}

pub fn html_hunk(out: &mut String, lstart: usize, llen: usize, rstart: usize, rlen: usize) {
    out.push_str(&format!(
        "<tr class=\"hunk\"><td colspan=\"4\">@@ -{},{} +{},{} @@</td></tr>\n",
        lstart + 1,
        llen,
        rstart + 1,
        rlen
    ));
}

pub fn html_gap(out: &mut String, lines: usize) {
    out.push_str(&format!(
        "<tr class=\"gap\"><td colspan=\"4\">… {lines} 行相同 …</td></tr>\n"
    ));
}

fn html_context(out: &mut String, left: &mut dyn Lines, start: usize, count: usize) -> Result<()> {
    let end = (start + count).min(left.count());
    for index in start..end {
        let text = left.line(index)?;
        html_row(
            out,
            "same",
            Some(index + 1),
            Some(&text),
            Some(index + 1),
            Some(&text),
        );
    }
    Ok(())
}

/// 把一份文件差异画成四列表（不带 `<table>` 头尾），单文件报告和目录报告里的
/// 「跳到这个文件的差异」共用这一段。
pub fn render_html_diff(
    out: &mut String,
    left: &mut dyn Lines,
    right: &mut dyn Lines,
    diff: &DiffResult,
    context: usize,
) -> Result<()> {
    let count = diff.hunks.len();
    for (index, hunk) in diff.hunks.iter().enumerate() {
        match hunk.tag {
            Tag::Equal => {
                let prev_change = index > 0 && diff.hunks[index - 1].tag.is_change();
                let next_change = index + 1 < count && diff.hunks[index + 1].tag.is_change();
                let len = hunk.left_len;
                if prev_change && next_change && len > context * 2 {
                    html_context(out, left, hunk.left_start, context)?;
                    html_gap(out, len - context * 2);
                    html_context(out, left, hunk.left_start + len - context, context)?;
                } else if prev_change {
                    html_context(out, left, hunk.left_start, context)?;
                } else if next_change {
                    html_context(
                        out,
                        left,
                        hunk.left_start + len.saturating_sub(context),
                        context,
                    )?;
                }
            }
            Tag::Minor => {
                for offset in 0..hunk.left_len {
                    let text = left.line(hunk.left_start + offset)?;
                    let other = right.line(hunk.right_start + offset)?;
                    html_row(
                        out,
                        "minor",
                        Some(hunk.left_start + offset + 1),
                        Some(&text),
                        Some(hunk.right_start + offset + 1),
                        Some(&other),
                    );
                }
            }
            _ => {
                html_hunk(
                    out,
                    hunk.left_start,
                    hunk.left_len,
                    hunk.right_start,
                    hunk.right_len,
                );
                for offset in 0..hunk.left_len.max(hunk.right_len) {
                    let lno = (offset < hunk.left_len).then_some(hunk.left_start + offset + 1);
                    let rno = (offset < hunk.right_len).then_some(hunk.right_start + offset + 1);
                    let ltext = match lno {
                        Some(_) => Some(left.line(hunk.left_start + offset)?),
                        None => None,
                    };
                    let rtext = match rno {
                        Some(_) => Some(right.line(hunk.right_start + offset)?),
                        None => None,
                    };
                    html_row(out, "diff", lno, ltext.as_deref(), rno, rtext.as_deref());
                }
            }
        }
    }
    Ok(())
}

/// 一份文件差异的完整 HTML 报告（含外壳与收尾）。
pub fn diff_html(
    left_label: &str,
    right_label: &str,
    left: &mut dyn Lines,
    right: &mut dyn Lines,
    diff: &DiffResult,
    context: usize,
) -> Result<String> {
    let mut out = html_shell(left_label, right_label);
    render_html_diff(&mut out, left, right, diff, context)?;
    out.push_str("</table>\n</body>\n</html>\n");
    Ok(out)
}

pub fn csv_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn csv_row(out: &mut String, side: &str, line: usize, kind: &str, text: &str) {
    out.push_str(side);
    out.push(',');
    out.push_str(&line.to_string());
    out.push(',');
    out.push_str(kind);
    out.push_str(",\"");
    for ch in text.trim_end_matches(['\r', '\n']).chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push_str("\"\n");
}

/// 差异行清单 CSV：`side,line,kind,text`。
///
/// `kind` 区分「内容改动」与「次要差异（空白 / 大小写）」：没有它脚本会把只差行尾
/// 空格的行也当成实改动。
pub fn diff_csv(left: &mut dyn Lines, right: &mut dyn Lines, diff: &DiffResult) -> Result<String> {
    let mut out = String::from("side,line,kind,text\n");
    for hunk in &diff.hunks {
        if hunk.tag == Tag::Equal {
            continue;
        }
        let kind = if hunk.tag == Tag::Minor {
            "minor"
        } else {
            "change"
        };
        for offset in 0..hunk.left_len {
            let text = left.line(hunk.left_start + offset)?;
            csv_row(&mut out, "left", hunk.left_start + offset + 1, kind, &text);
        }
        for offset in 0..hunk.right_len {
            let text = right.line(hunk.right_start + offset)?;
            csv_row(
                &mut out,
                "right",
                hunk.right_start + offset + 1,
                kind,
                &text,
            );
        }
    }
    Ok(out)
}

pub fn status_word(status: DirStatus) -> &'static str {
    match status {
        DirStatus::Same => "same",
        DirStatus::LeftOnly => "left_only",
        DirStatus::RightOnly => "right_only",
        DirStatus::Different => "different",
    }
}

/// 目录报告的 CSV 清单：`rel,status,depth,is_dir`。
pub fn dir_csv(report: &DirReport) -> String {
    let mut out = String::from("rel,status,depth,is_dir\n");
    for entry in &report.entries {
        out.push_str(&csv_quote(&entry.rel));
        out.push(',');
        out.push_str(status_word(entry.status));
        out.push(',');
        out.push_str(&entry.depth.to_string());
        out.push(',');
        out.push_str(if entry.is_dir { "true" } else { "false" });
        out.push('\n');
    }
    out
}

/// 目录报告的 JSON（与命令行 `--format json` 同一份结构）。
pub fn dir_json(report: &DirReport) -> std::result::Result<String, serde_json::Error> {
    serde_json::to_string_pretty(report)
}

/// 目录报告的 HTML 外壳 + 目录表。
///
/// `anchor_of` 给差异文件一个锚点：命令行用它链到后面那份详细差异，界面导出时
/// 直接给 `None`（只出清单）。返回 `(html, 链接了几个)`。
pub fn dir_html_table(
    report: &DirReport,
    anchor_of: impl Fn(&crate::dirdiff::DirEntry) -> Option<String>,
) -> (String, usize) {
    let mut out = html_shell(&report.left_label, &report.right_label);
    out.push_str("<a id=\"top\"></a>\n");
    let mut linked = 0usize;
    out.push_str("<tr class=\"hunk\"><td colspan=\"4\">目录比较</td></tr>\n");
    for entry in &report.entries {
        let class = if entry.status == DirStatus::Same {
            "same"
        } else {
            "diff"
        };
        let name = if entry.is_dir {
            format!("{}/", entry.rel)
        } else {
            entry.rel.clone()
        };
        let label = format!("{}{}", "  ".repeat(entry.depth), name);
        let mut name_html = html_escape(&label);
        if let Some(anchor) = anchor_of(entry) {
            name_html = format!("<a href=\"#{anchor}\">{name_html}</a>");
            linked += 1;
        }
        out.push_str(&format!(
            "<tr class=\"{class}\"><td class=\"no\"></td><td class=\"code\">{}</td>\
             <td class=\"no\">{}</td><td class=\"code\">{name_html}</td></tr>\n",
            html_escape(status_word(entry.status)),
            entry.depth
        ));
    }
    html_gap(
        &mut out,
        report.stats.same
            + report.stats.different
            + report.stats.left_only
            + report.stats.right_only,
    );
    out.push_str("</table>\n");
    (out, linked)
}

/// 只有清单的目录 HTML 报告（界面导出用）。
pub fn dir_html(report: &DirReport) -> String {
    let (mut out, _) = dir_html_table(report, |_| None);
    out.push_str("</body>\n</html>\n");
    out
}
