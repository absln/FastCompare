//! `fcmp` on GPUI: one native window, no web view.
//!
//! The shell owns three things and nothing else:
//! - two path fields and the scan that runs behind them,
//! - a flattened tree of `fc-core` rows, expanded on click,
//! - a line view of the selected file pair.
//!
//! Scans and file reads run on GPUI's background executor, so typing and
//! scrolling stay responsive while a 100k-entry folder is being read. All the
//! actual comparison logic lives in `fc-core`, which the Tauri build uses too.

mod dpi;
mod model;

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, rgb, size, uniform_list, App, Application, ScrollStrategy, UniformListScrollHandle, Bounds, Context, FocusHandle, Focusable,
    AnyElement, KeyDownEvent, MouseButton, SharedString, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use model::{build_diff, build_rows, FileDiff, LineKind, TreeRow, Verdict};

use fc_core::dircmp::{self, DirSession};
use fc_core::dirdiff::DirOptions;

const BG: u32 = 0x14161a;
const PANEL: u32 = 0x1b1e24;
const FIELD: u32 = 0x22262e;
const FIELD_ACTIVE: u32 = 0x2d3340;
const BORDER: u32 = 0x2c313a;
const FG: u32 = 0xe6e8eb;
const DIM: u32 = 0x8b93a1;
const ACCENT: u32 = 0x3d7eff;
const SAME: u32 = 0x9aa3b2;
const DIFF: u32 = 0xe0a55c;
const LEFT_ONLY: u32 = 0xe06c75;
const RIGHT_ONLY: u32 = 0x8fc46a;
const MINOR: u32 = 0x6fa8dc;

/// Entry limit for one scan. The paged engine keeps the window at one screen of
/// rows, so this only bounds how much of a huge tree is indexed at all.
const SCAN_LIMIT: usize = 200_000;

/// 主区域显示目录表还是文件差异。
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Dir,
    File,
}

/// 目录表的筛选：只看差异、只看某一侧等，对应 Tauri 版顶部的筛选条。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Diff,
    LeftOnly,
    RightOnly,
    Same,
}

impl Filter {
    fn matches(self, verdict: Verdict) -> bool {
        match self {
            Filter::All => true,
            Filter::Diff => matches!(verdict, Verdict::Different | Verdict::Minor),
            Filter::LeftOnly => verdict == Verdict::LeftOnly,
            Filter::RightOnly => verdict == Verdict::RightOnly,
            Filter::Same => verdict == Verdict::Same,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => "全部",
            Filter::Diff => "差异",
            Filter::LeftOnly => "仅左",
            Filter::RightOnly => "仅右",
            Filter::Same => "相同",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

struct Fcmp {
    focus: FocusHandle,
    left_path: String,
    right_path: String,
    editing: Option<Side>,
    session: Option<DirSession>,
    expanded: HashSet<String>,
    rows: Vec<TreeRow>,
    selected: Option<String>,
    diff: Option<FileDiff>,
    status: SharedString,
    busy: bool,
    /// 键盘上下移动时把选中的行滚进视野。
    tree_scroll: UniformListScrollHandle,
    /// 同一次物理点击会被分发多次（GPUI 的重复投递），记下上一次按下用于去重。
    last_press: Option<(std::time::Instant, usize, f32, f32)>,
    /// Bumped for every new scan so a slow reply from an older one is ignored.
    token: u64,
    /// 命令行第三个参数：扫描完成后直接选中这个相对路径。
    preselect: Option<String>,
    /// 目录表 / 文件差异视图。
    view: View,
    /// 目录表的筛选条件。
    filter: Filter,
}

impl Focusable for Fcmp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Fcmp {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let mut app = Self {
            focus,
            left_path: String::new(),
            right_path: String::new(),
            editing: None,
            session: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            diff: None,
            status: "填写左右路径后按回车或点「比较」".into(),
            busy: false,
            tree_scroll: UniformListScrollHandle::new(),
            last_press: None,
            token: 0,
            preselect: None,
            view: View::Dir,
            filter: Filter::All,
        };
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.len() >= 2 {
            app.left_path = args[0].clone();
            app.right_path = args[1].clone();
            app.preselect = args.get(2).cloned();
            app.start_scan(cx);
        }
        app
    }

    fn path_mut(&mut self, side: Side) -> &mut String {
        match side {
            Side::Left => &mut self.left_path,
            Side::Right => &mut self.right_path,
        }
    }

    fn rebuild_rows(&mut self) {
        match self.session.as_mut() {
            Some(session) => {
                build_rows(session, &self.expanded, &mut self.rows);
                let filter = self.filter;
                self.rows.retain(|row| filter.matches(row.verdict));
            }
            None => self.rows.clear(),
        }
    }

    /// 「全部 / 差异 / 仅左 / 仅右 / 相同」筛选条。
    fn filter_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let chip = |target: Filter| -> AnyElement {
            let active = self.filter == target;
            let mut item = div()
                .id(SharedString::from(format!("filter-{}", target.label())))
                .flex()
                .items_center()
                .px_2()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .text_color(rgb(if active { FG } else { DIM }))
                .cursor_pointer();
            if active {
                item = item.bg(rgb(0x2a3140));
            } else {
                item = item.hover(|style| style.bg(rgb(0x22262e)).text_color(rgb(FG)));
            }
            item.child(target.label())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| {
                        if this.filter != target {
                            this.filter = target;
                            this.rebuild_rows();
                            cx.notify();
                        }
                    }),
                )
                .into_any_element()
        };

        div()
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BG))
            .child(chip(Filter::All))
            .child(chip(Filter::Diff))
            .child(chip(Filter::LeftOnly))
            .child(chip(Filter::RightOnly))
            .child(chip(Filter::Same))
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(format!("显示 {} 行", self.rows.len()))),
            )
            .into_any_element()
    }

    /// Shallow scan first so rows appear immediately, then the full scan in the
    /// background. Both run off the UI thread.
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        let left = PathBuf::from(self.left_path.trim());
        let right = PathBuf::from(self.right_path.trim());
        if self.left_path.trim().is_empty() || self.right_path.trim().is_empty() {
            self.status = "左右两边都要有路径".into();
            cx.notify();
            return;
        }

        self.token += 1;
        let token = self.token;
        self.busy = true;
        self.session = None;
        self.rows.clear();
        self.selected = None;
        self.diff = None;
        self.expanded.clear();
        self.status = "正在读取首层…".into();
        self.editing = None;

        let shallow_left = left.clone();
        let shallow_right = right.clone();
        let shallow = cx.background_executor().spawn(async move {
            dircmp::open_shallow(
                &shallow_left,
                &shallow_right,
                DirOptions::plain(),
                SCAN_LIMIT,
                Arc::new(AtomicBool::new(false)),
                &mut |_| {},
            )
            .map_err(|err| err.to_string())
        });

        let full = cx.background_executor().spawn(async move {
            dircmp::open(
                &left,
                &right,
                DirOptions::plain(),
                SCAN_LIMIT,
                Arc::new(AtomicBool::new(false)),
                &mut |_| {},
            )
            .map_err(|err| err.to_string())
        });

        cx.spawn(async move |this, cx| {
            let first = shallow.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                match first {
                    Ok(session) => {
                        this.status = format!("首层 {} 项，后台继续扫描…", session.left_total)
                            .replace("{} 项", "")
                            .into();
                        this.status =
                            format!("首层已就绪（左 {} 项，右 {} 项），后台继续…",
                                session.left_total, session.right_total)
                            .into();
                        this.session = Some(session);
                        this.rebuild_rows();
                    }
                    Err(err) => {
                        this.status = format!("无法读取：{err}").into();
                        this.busy = false;
                    }
                }
                cx.notify();
            })
            .ok();

            let second = full.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                match second {
                    Ok(session) => {
                        let stats = session.stats();
                        this.status = format!(
                            "左 {} 项 / 右 {} 项，{} 毫秒 · 相同 {}，不同 {}，仅左 {}，仅右 {}",
                            session.left_total,
                            session.right_total,
                            session.elapsed_ms,
                            stats.same,
                            stats.different,
                            stats.left_only,
                            stats.right_only
                        )
                        .into();
                        this.session = Some(session);
                        this.rebuild_rows();
                        this.apply_preselect(cx);
                    }
                    Err(err) => this.status = format!("扫描失败：{err}").into(),
                }
                this.busy = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 命令行第三个参数：把祖先目录都展开后选中该文件，直接展示内容差异。
    fn apply_preselect(&mut self, cx: &mut Context<Self>) {
        let Some(raw) = self.preselect.take() else {
            return;
        };
        let want = raw.trim_matches(['/', '\\']).replace('/', "\\");
        let parts: Vec<&str> = want.split('\\').collect();
        for cut in 1..parts.len() {
            self.expanded.insert(parts[..cut].join("\\"));
            self.expanded.insert(parts[..cut].join("/"));
        }
        self.rebuild_rows();
        let found = self
            .rows
            .iter()
            .position(|row| row.rel.replace('/', "\\") == want)
            .or_else(|| self.rows.iter().position(|row| row.rel.ends_with(&want)));
        if let Some(ix) = found {
            if self.rows[ix].is_dir {
                self.status = format!("{want} 是目录，用鼠标点开即可").into();
                cx.notify();
                return;
            }
            self.on_row_click(ix, cx);
        } else {
            self.status = format!("{want} 不在两侧的结果里").into();
            cx.notify();
        }
    }

    /// 过滤掉同一次点击被重复投递的事件，否则目录会展开又立刻收起。
    fn row_pressed(&mut self, index: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        if let Some((at, last_index, last_x, last_y)) = self.last_press {
            let same_row = last_index == index;
            let close = (last_x - x).abs() + (last_y - y).abs() < 8.0;
            if same_row && close && now.duration_since(at).as_millis() < 400 {
                debug_event(&format!("row_pressed: duplicate for {index}, ignored"));
                return;
            }
        }
        self.last_press = Some((now, index, x, y));
        self.on_row_click(index, cx);
    }

    fn on_row_click(&mut self, index: usize, cx: &mut Context<Self>) {
        debug_event(&format!(
            "on_row_click index={index} rows={} selected={:?}",
            self.rows.len(),
            self.selected
        ));
        let Some(row) = self.rows.get(index).cloned() else {
            debug_event("on_row_click: no row at index");
            return;
        };
        debug_event(&format!(
            "on_row_click rel={} is_dir={} verdict={:?}",
            row.rel, row.is_dir, row.verdict
        ));
        if row.is_dir {
            let opened = if self.expanded.contains(&row.rel) {
                self.expanded.remove(&row.rel);
                false
            } else {
                self.expanded.insert(row.rel.clone());
                true
            };
            self.rebuild_rows();
            self.status = format!(
                "{} · {}（{} 项）",
                row.rel,
                if opened { "已展开" } else { "已收起" },
                row.children
            )
            .into();
            cx.notify();
            return;
        }

        self.selected = Some(row.rel.clone());
        self.open_diff(index, cx);
    }

    /// 选中某个文件行，并在后台算出它的逐行差异。
    fn open_diff(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.selected = Some(row.rel.clone());
        self.view = View::File;
        let (Some(session), rel) = (self.session.as_ref(), row.rel.clone()) else {
            return;
        };
        let left = PathBuf::from(&session.left_label).join(&rel);
        let right = PathBuf::from(&session.right_label).join(&rel);
        self.status = format!("读取 {rel} …").into();
        cx.notify();

        let token = self.token;
        let task = cx
            .background_executor()
            .spawn(async move { build_diff(&left, &right) });

        cx.spawn(async move |this, cx| {
            let diff = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                this.status = diff.summary.clone().into();
                this.diff = Some(diff);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 键盘选择：上下移动光标，回车展开目录或打开文件。
    fn move_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        let next = match self.cursor_index() {
            Some(ix) => (ix as isize + step).clamp(0, last) as usize,
            None => 0,
        };
        self.tree_scroll.scroll_to_item(next, ScrollStrategy::Center);
        self.selected = Some(self.rows[next].rel.clone());
        if self.rows[next].is_dir {
            self.diff = None;
            self.view = View::Dir;
            self.status = format!("{} · 回车展开或收起", self.rows[next].rel).into();
            cx.notify();
            return;
        }
        self.open_diff(next, cx);
    }

    fn cursor_index(&self) -> Option<usize> {
        let rel = self.selected.as_ref()?;
        self.rows.iter().position(|row| &row.rel == rel)
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.editing.is_none() && !self.rows.is_empty() {
            match keystroke.key.as_str() {
                "down" => return self.move_cursor(1, cx),
                "up" => return self.move_cursor(-1, cx),
                "enter" | "space" => {
                    if let Some(ix) = self.cursor_index() {
                        return self.on_row_click(ix, cx);
                    }
                }
                _ => {}
            }
        }
        match keystroke.key.as_str() {
            "enter" => self.start_scan(cx),
            "escape" => {
                if self.editing.is_some() {
                    self.editing = None;
                } else if self.view == View::File {
                    self.view = View::Dir;
                }
                cx.notify();
            }
            "backspace" => {
                if let Some(side) = self.editing {
                    self.path_mut(side).pop();
                    cx.notify();
                }
            }
            "tab" => {
                if let Some(side) = self.editing {
                    self.editing = Some(match side {
                        Side::Left => Side::Right,
                        Side::Right => Side::Left,
                    });
                    window.focus(&self.focus);
                    cx.notify();
                }
            }
            _ => {
                let (Some(side), Some(text)) = (self.editing, keystroke.key_char.clone()) else {
                    return;
                };
                if text.is_empty() || keystroke.modifiers.control || keystroke.modifiers.platform {
                    return;
                }
                self.path_mut(side).push_str(&text);
                cx.notify();
            }
        }
    }

    fn path_field(&self, side: Side, label: &str, cx: &mut Context<Self>) -> AnyElement {
        let value = match side {
            Side::Left => self.left_path.clone(),
            Side::Right => self.right_path.clone(),
        };
        let active = self.editing == Some(side);
        let empty = value.trim().is_empty();
        let shown = if empty {
            format!("{label}：点击后输入路径")
        } else {
            value
        };
        let color = if empty { DIM } else { FG };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(if side == Side::Left { "左侧" } else { "右侧" }),
            )
            .child(
                div()
                    .id(if side == Side::Left { "left-field" } else { "right-field" })
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if active { ACCENT } else { BORDER }))
                    .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
                    .text_sm()
                    .text_color(rgb(color))
                    .overflow_hidden()
                    .child(SharedString::from(shown))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _event, window, cx| {
                        this.editing = Some(side);
                        window.focus(&this.focus);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_end()
                    .child(self.path_field(Side::Left, "左侧", cx))
                    .child(self.path_field(Side::Right, "右侧", cx))
                    .child(
                        div()
                            .id("compare")
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(if self.busy { FIELD } else { ACCENT }))
                            .text_sm()
                            .text_color(rgb(FG))
                            .cursor_pointer()
                            .child(if self.busy { "扫描中…" } else { "比较" })
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _event, _window, cx| {
                                this.start_scan(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("swap")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_sm()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .child("交换")
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _event, _window, cx| {
                                std::mem::swap(&mut this.left_path, &mut this.right_path);
                                if this.session.is_some() {
                                    this.start_scan(cx);
                                } else {
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(self.status.clone()))

            )
            .into_any_element()
    }

    /// 顶部标签栏：目录 / 文件，和 Tauri 版一样用标签切换主区域。
    fn view_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_file = self.diff.is_some();
        let tab = |label: &'static str, target: View, enabled: bool| -> AnyElement {
            let active = self.view == target;
            let color = if active {
                FG
            } else if enabled {
                DIM
            } else {
                0x4a505a
            };
            let mut item = div()
                .id(SharedString::from(format!("tab-{label}")))
                .flex()
                .items_center()
                .px_3()
                .py_1()
                .text_sm()
                .text_color(rgb(color))
                .border_b_1()
                .border_color(if active { rgb(ACCENT) } else { rgb(0x00000000) });
            if active {
                item = item.bg(rgb(0x1f232b));
            } else if enabled {
                item = item
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x1f232b)));
            }
            if enabled && !active {
                item = item.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| {
                        this.view = target;
                        cx.notify();
                    }),
                );
            }
            item.child(label).into_any_element()
        };

        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(tab("目录", View::Dir, true))
            .child(tab("文件", View::File, has_file))
            .child(div().flex_1())
            .child(
                div()
                    .pr_2()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(
                        self.selected.clone().unwrap_or_else(|| "未选中文件".to_string()),
                    )),
            )
            .into_any_element()
    }

    /// 目录视图：左右两栏对齐的表格，和 Tauri 版一致（名称 / 大小 / 修改时间 ×2）。
    fn dir_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let header_half = |title: &str| -> AnyElement {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(rgb(DIM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(format!("{title} · 名称"))),
                )
                .child(div().w(px(76.0)).text_right().child("大小"))
                .child(div().w(px(140.0)).text_right().child("修改时间"))
                .into_any_element()
        };

        let header = div()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(header_half("左侧"))
            .child(div().w(px(1.0)).h(px(26.0)).bg(rgb(BORDER)))
            .child(header_half("右侧"))
            .into_any_element();

        let body = if self.rows.is_empty() {
            div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(if self.session.is_some() {
                    "两侧都没有内容"
                } else {
                    "还没有比较结果"
                })
                .into_any_element()
        } else {
            uniform_list(
                "tree",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _window, cx| {
                    let mut items = Vec::with_capacity(range.len());
                    for ix in range {
                        let Some(row) = this.rows.get(ix).cloned() else {
                            continue;
                        };
                        let selected = this.selected.as_deref() == Some(row.rel.as_str());
                        items.push(tree_row(ix, &row, selected, cx));
                    }
                    items
                }),
            )
            .track_scroll(self.tree_scroll.clone())
            .w_full()
            .h_full()
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .child(self.filter_bar(cx))
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(body),
            )
            .into_any_element()
    }

    /// 文件视图：整宽显示一个文件的逐行差异，带返回目录的按钮。
    fn file_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = self.selected.clone().unwrap_or_else(|| "文件".to_string());
        let summary = self
            .diff
            .as_ref()
            .map(|diff| diff.summary.clone())
            .unwrap_or_default();

        let body = match &self.diff {
            None => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child("还没有选中文件")
                .into_any_element(),
            Some(diff) if diff.lines.is_empty() => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child("空文件")
                .into_any_element(),
            Some(diff) => uniform_list(
                "lines",
                diff.lines.len(),
                cx.processor(|this, range: Range<usize>, _window, _cx| {
                    let mut items = Vec::with_capacity(range.len());
                    let Some(diff) = this.diff.as_ref() else {
                        return items;
                    };
                    for ix in range {
                        let Some(line) = diff.lines.get(ix) else {
                            continue;
                        };
                        items.push(diff_row(ix, line));
                    }
                    items
                }),
            )
            .h_full()
            .into_any_element(),
        };

        let back = div()
            .id("back-to-dir")
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(FG))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
            .child("← 返回目录")
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _event, _window, cx| {
                this.view = View::Dir;
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(back)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_sm()
                            .text_color(rgb(FG))
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(summary)),
                    ),
            )
            .child(div().flex_1().min_h_0().min_w_0().child(body))
            .into_any_element()
    }
}

/// 只有设置了环境变量 `FCMP_DEBUG_EVENTS=1` 时才把鼠标/键盘事件追加到
/// `%TEMP%\fcmp-gpui-events.log`，平时不产生任何 IO。
fn debug_enabled() -> bool {
    std::env::var_os("FCMP_DEBUG_EVENTS").is_some()
}

fn debug_event(line: &str) {
    if !debug_enabled() {
        return;
    }
    use std::io::Write as _;
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    let path = std::env::temp_dir().join("fcmp-gpui-events.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{:>6} ms] {line}", start.elapsed().as_millis());
    }
}

fn human_size(size: Option<u64>) -> String {
    match size {
        None => String::new(),
        Some(0) => "0".to_string(),
        Some(bytes) => {
            let units = ["B", "KB", "MB", "GB", "TB"];
            let mut value = bytes as f64;
            let mut unit = 0;
            while value >= 1024.0 && unit + 1 < units.len() {
                value /= 1024.0;
                unit += 1;
            }
            if unit == 0 {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {}", units[unit])
            }
        }
    }
}

fn verdict_color(verdict: Verdict) -> u32 {
    match verdict {
        Verdict::Same => SAME,
        Verdict::Different => DIFF,
        Verdict::LeftOnly => LEFT_ONLY,
        Verdict::RightOnly => RIGHT_ONLY,
        Verdict::Minor => MINOR,
    }
}

/// 目录视图的一行：左栏一格 + 右栏一格，两侧列宽一致（名称 / 大小 / 修改时间）。
fn tree_row(index: usize, row: &TreeRow, selected: bool, cx: &mut Context<Fcmp>) -> AnyElement {
    let marker = if row.is_dir {
        if row.open { "▾" } else { "▸" }
    } else {
        "·"
    };
    let color = verdict_color(row.verdict);
    let indent = px(6.0 + row.depth as f32 * 14.0);
    let name = SharedString::from(if row.is_dir && !row.open && row.children > 0 {
        format!("{} （{} 项）", row.name, row.children)
    } else {
        row.name.clone()
    });
    let left_size = SharedString::from(human_size(row.left_size));
    let right_size = SharedString::from(human_size(row.right_size));
    let left_time = SharedString::from(row.left_mtime.map(fc_core::fsutil::fmt_mtime).unwrap_or_default());
    let right_time = SharedString::from(row.right_mtime.map(fc_core::fsutil::fmt_mtime).unwrap_or_default());

    let cell = |present: bool, size: &SharedString, mtime: &SharedString| -> AnyElement {
        if !present {
            return div().flex_1().min_w_0().into_any_element();
        }
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .pl(indent)
            .pr_3()
            .child(div().w(px(12.0)).text_color(rgb(DIM)).child(marker))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_color(rgb(color))
                    .child(name.clone()),
            )
            .child(
                div()
                    .w(px(76.0))
                    .text_right()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(size.clone()),
            )
            .child(
                div()
                    .w(px(140.0))
                    .text_right()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(mtime.clone()),
            )
            .into_any_element()
    };

    div()
        .id(("row", index))
        .flex()
        .w_full()
        .items_center()
        .py_1p5()
        .text_sm()
        .cursor_pointer()
        .when(selected, |style| style.bg(rgb(0x25314a)))
        .hover(|style| style.bg(rgb(0x1f242d)))
        .child(cell(row.verdict != Verdict::RightOnly, &left_size, &left_time))
        .child(div().w(px(1.0)).h(px(22.0)).bg(rgb(BORDER)))
        .child(cell(row.verdict != Verdict::LeftOnly, &right_size, &right_time))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                let (x, y) = (
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                );
                debug_event(&format!("row {index} left down at {x},{y}"));
                this.row_pressed(index, x, y, cx);
            }),
        )
        .into_any_element()
}
/// 文件视图的一行：左栏一行、右栏一行，行号各自独立，样式对齐 Tauri 版。
fn diff_row(index: usize, line: &model::DiffLine) -> AnyElement {
    let (left_bg, right_bg, symbol, fg) = match line.kind {
        LineKind::Same => (None, None, " ", FG),
        LineKind::Removed => (Some(0x3a2024), None, "-", 0xffb3b3),
        LineKind::Added => (None, Some(0x1f3324), "+", 0xb4e3b4),
        LineKind::Note => (Some(0x24292f), Some(0x24292f), "·", DIM),
    };

    let cell = |no: Option<usize>, bg: Option<u32>, text: &str| -> AnyElement {
        let Some(no) = no else {
            // 这一侧没有对应的行：留空，不画行号和 +/-，否则会多出一个孤零零的符号。
            let mut blank = div().flex().flex_1().min_w_0().items_center().py_0p5();
            if let Some(bg) = bg {
                blank = blank.bg(rgb(bg));
            }
            return blank.into_any_element();
        };
        let mut cell = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .py_0p5()
            .pl_1()
            .pr_2()
            .font_family("Consolas")
            .text_sm()
            .child(
                div()
                    .w(px(48.0))
                    .flex_shrink_0()
                    .text_right()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(no.to_string())),
            )
            .child(
                div()
                    .w(px(8.0))
                    .flex_shrink_0()
                    .text_color(rgb(fg))
                    .child(symbol),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(fg))
                    .child(SharedString::from(text.to_string())),
            );
        if let Some(bg) = bg {
            cell = cell.bg(rgb(bg));
        }
        cell.into_any_element()
    };

    let left_text = if matches!(line.kind, LineKind::Added) {
        ""
    } else {
        line.text.as_str()
    };
    let right_text = if matches!(line.kind, LineKind::Removed) {
        ""
    } else {
        line.text.as_str()
    };

    div()
        .id(("line", index))
        .flex()
        .w_full()
        .items_center()
        .child(cell(line.left_no, left_bg, left_text))
        .child(div().w(px(1.0)).h(px(20.0)).bg(rgb(BORDER)))
        .child(cell(line.right_no, right_bg, right_text))
        .into_any_element()
}

impl Render for Fcmp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, event: &gpui::MouseDownEvent, _window, _cx| {
                    debug_event(&format!("window left down at {:?}", event.position));
                }),
            )
            .child(self.toolbar(cx))
            .child(self.view_tabs(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(match self.view {
                        View::Dir => self.dir_table(cx),
                        View::File => self.file_view(cx),
                    }),
            )
            .into_any_element()
    }
}

fn main() {
    // Must happen before any window exists, or the layout is drawn at monitor
    // scale inside a window that was sized for unaware pixels.
    dpi::enable_per_monitor();
    debug_event(&format!("--- start {:?}", std::env::args().skip(1).collect::<Vec<_>>()));

    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("fcmp · 文件与目录比较")),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                let app = cx.new(Fcmp::new);
                window.focus(&app.read(cx).focus);
                app
            },
        )
        .expect("open the fcmp window");
        cx.activate(true);
    });
}




























