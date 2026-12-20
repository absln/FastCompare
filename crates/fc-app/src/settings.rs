//! 设置对话框：和 DbGlass / MarkDocs 长一个样——点标题栏的 `⚙`，中间弹出一块，
//! 左边分类、右边内容，底部只有「关闭」。每一项都是改完立刻生效，没有「应用 / 取消」。
//!
//! 为什么不再散着放：语言在首页、主题在顶栏、检查更新在主页脚注、快捷键在 F1 帮助里，
//! 想改一样东西得先想起来它在哪。现在统一从这一个入口进，四页装完。

use gpui::prelude::*;
use gpui::{AnyElement, Context, div, px, relative, rgb};

use crate::i18n::{Lang, tr, trf, trs};
use crate::{ACCENT, BORDER, DIM, FG, FIELD, Fcmp, PANEL, theme, update};

/// 设置窗左侧的分类
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum SettingsTab {
    #[default]
    General,
    Update,
    Shortcuts,
    About,
}

impl SettingsTab {
    const ALL: [SettingsTab; 4] = [
        SettingsTab::General,
        SettingsTab::Update,
        SettingsTab::Shortcuts,
        SettingsTab::About,
    ];

    fn title(self) -> &'static str {
        match self {
            SettingsTab::General => trs("常规"),
            SettingsTab::Update => trs("更新"),
            SettingsTab::Shortcuts => trs("快捷键"),
            SettingsTab::About => trs("关于"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            SettingsTab::General => "cfg-nav-general",
            SettingsTab::Update => "cfg-nav-update",
            SettingsTab::Shortcuts => "cfg-nav-shortcuts",
            SettingsTab::About => "cfg-nav-about",
        }
    }
}

impl Fcmp {
    pub(crate) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = true;
        cx.notify();
    }

    /// 整块设置对话框。调用方把它挂在根节点最后，盖住正文。
    pub(crate) fn settings_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.settings_tab;

        // 左列分类
        let mut nav = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(150.0))
            .flex_shrink_0()
            .p_3();
        for item in SettingsTab::ALL {
            let on = item == tab;
            nav = nav.child(
                div()
                    .id(item.id())
                    .flex()
                    .items_center()
                    .h(px(32.0))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .text_color(rgb(if on { ACCENT } else { FG }))
                    .when(on, |this| this.bg(rgb(FIELD)))
                    .hover(|style| style.bg(rgb(FIELD)))
                    .child(item.title())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.settings_tab = item;
                        cx.notify();
                    })),
            );
        }

        let body = match tab {
            SettingsTab::General => self.cfg_general(cx),
            SettingsTab::Update => self.cfg_update(cx),
            SettingsTab::Shortcuts => self.cfg_shortcuts(cx),
            SettingsTab::About => Self::cfg_about(),
        };

        let panel = div()
            .id("cfg-panel")
            // 面板自己吃掉点击：底下正文的列表会把选中挪走
            .occlude()
            .w(px(780.0))
            .h(px(520.0))
            // 窗口被拉小的时候整块跟着缩，否则底部「关闭」会被裁掉
            .max_w(relative(0.94))
            .max_h(relative(0.92))
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .h(px(44.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(FG))
                            .child(trs("设置")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(format!("FastCompare {}", update::APP_VERSION)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(nav.border_r_1().border_color(rgb(BORDER)))
                    .child(
                        div()
                            .id("cfg-body")
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .min_w_0()
                            .p_4()
                            .overflow_hidden()
                            .child(body),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .px_4()
                    .h(px(52.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .id("cfg-close")
                            .px_4()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .bg(rgb(ACCENT))
                            .child(trs("关闭"))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.show_settings = false;
                                cx.notify();
                            })),
                    ),
            );

        // 遮罩：点空白处关掉
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00000066))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.show_settings = false;
                    cx.notify();
                }),
            )
            .child(panel)
            .into_any_element()
    }

    /// 常规：界面语言 + 明暗主题
    fn cfg_general(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let current = crate::i18n::lang();
        let lang_buttons = div()
            .flex()
            .flex_row()
            .gap_1()
            .children(Lang::all().into_iter().map(|lang| {
                let on = lang == current;
                div()
                    .id(gpui::SharedString::from(format!("cfg-lang-{}", lang.key())))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if on { ACCENT } else { BORDER }))
                    .text_sm()
                    .text_color(rgb(if on { FG } else { DIM }))
                    .cursor_pointer()
                    .hover(|style| style.border_color(rgb(ACCENT)))
                    .child(lang.label())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        crate::i18n::set_lang(lang);
                        this.saved.lang = lang.key().to_string();
                        this.persist();
                        cx.notify();
                    }))
            }));

        let light = theme::is_light();
        let theme_buttons = div()
            .flex()
            .flex_row()
            .gap_1()
            .child(cfg_choice(
                "cfg-theme-dark",
                trs("暗色"),
                !light,
                cx,
                |this, cx| {
                    if theme::is_light() {
                        this.toggle_theme(cx);
                    }
                },
            ))
            .child(cfg_choice(
                "cfg-theme-light",
                trs("明色"),
                light,
                cx,
                |this, cx| {
                    if !theme::is_light() {
                        this.toggle_theme(cx);
                    }
                },
            ));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(cfg_row(trs("界面语言"), lang_buttons))
            .child(cfg_row(trs("主题"), theme_buttons))
            .into_any_element()
    }

    /// 更新：版本、更新源、检查 / 安装
    fn cfg_update(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let pref = update::source_pref();
        let mut seg = div().flex().flex_row().gap_1();
        for (value, label) in [
            ("auto", trs("自动（Gitee 优先）")),
            ("gitee", "Gitee"),
            ("github", "GitHub"),
        ] {
            let on = pref == value;
            let picked = value.to_string();
            seg = seg.child(
                div()
                    .id(gpui::SharedString::from(format!("cfg-src-{value}")))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if on { ACCENT } else { BORDER }))
                    .text_sm()
                    .text_color(rgb(if on { FG } else { DIM }))
                    .cursor_pointer()
                    .hover(|style| style.border_color(rgb(ACCENT)))
                    .child(label)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        update::set_source_pref(&picked);
                        this.saved.update_source = picked.clone();
                        this.persist();
                        this.status = trf(format!("更新源：{}", source_label(&picked))).into();
                        cx.notify();
                    })),
            );
        }

        let (text, busy, available) = match &self.update.status {
            update::Status::Idle => (
                tr("还没检查过；点「检查更新」看看有没有新版本"),
                false,
                false,
            ),
            update::Status::Checking => (tr("正在检查更新…"), true, false),
            update::Status::UpToDate => (
                trf(format!("已是最新版本 {}", update::APP_VERSION)),
                false,
                false,
            ),
            update::Status::Available(version) => {
                (trf(format!("有新版本 {version} 可以安装")), false, true)
            }
            update::Status::Downloading => (
                match self.update.percent {
                    Some(percent) => trf(format!("正在下载新版本… {percent}%")),
                    None => tr("正在下载新版本…"),
                },
                true,
                false,
            ),
            update::Status::Installed(version) => {
                (trf(format!("{version} 已装好，正在重启")), true, false)
            }
            update::Status::Failed(error) => (trf(format!("检查失败：{error}")), false, false),
        };

        let mut actions = div().flex().flex_row().gap_2().child(cfg_button(
            "cfg-check",
            trs("检查更新"),
            !busy && !available,
            cx,
            |this, cx| {
                this.start_update_check(true, cx);
            },
        ));
        if available {
            actions = actions.child(cfg_button(
                "cfg-install",
                trs("下载并安装"),
                !busy,
                cx,
                |this, cx| this.install_update(cx),
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(cfg_row(
                trs("当前版本"),
                div()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(update::APP_VERSION.to_string()),
            ))
            .child(cfg_row(trs("更新源"), seg))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child(trf(format!("{text}"))),
            )
            .child(actions)
            .into_any_element()
    }

    /// 快捷键：键位改在首页那一栏，这里只负责把用户指过去
    fn cfg_shortcuts(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().text_color(rgb(FG)).child(tr(
                "键位一栏在首页右半边：点一下再按新组合键就能改，改过的会记进会话文件。",
            )))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child(tr("想一次看全所有键位，打开完整键位表（F1）。")),
            )
            .child(div().flex().flex_row().gap_2().child(cfg_button(
                "cfg-keys-open",
                trs("打开完整键位表"),
                true,
                cx,
                |this, cx| {
                    this.show_settings = false;
                    this.help_open = true;
                    cx.notify();
                },
            )))
            .into_any_element()
    }

    /// 关于
    fn cfg_about() -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(FG))
                    .child("FastCompare"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child(trs("目录 / 文件 / 归档三路比较，只盯着不一样的地方")),
            )
            .child(cfg_row(
                trs("版本"),
                div()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(update::APP_VERSION.to_string()),
            ))
            .child(cfg_row(
                trs("许可"),
                div().text_sm().text_color(rgb(FG)).child("MIT"),
            ))
            .child(cfg_row(
                trs("项目主页"),
                div()
                    .text_sm()
                    .text_color(rgb(ACCENT))
                    .child("github.com/absln/FastCompare · gitee.com/absln/fastcompare"),
            ))
            .into_any_element()
    }
}

fn source_label(value: &str) -> String {
    match value {
        "gitee" => "Gitee".to_string(),
        "github" => "GitHub".to_string(),
        _ => tr("自动（Gitee 优先）"),
    }
}

/// 一行设置：左边标题，右边控件
fn cfg_row(label: &'static str, control: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_4()
        .min_h(px(32.0))
        .child(
            div()
                .flex_shrink_0()
                .text_sm()
                .text_color(rgb(FG))
                .child(label),
        )
        .child(control)
        .into_any_element()
}

/// 两个互斥选项里的一颗
fn cfg_choice(
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<Fcmp>,
    action: fn(&mut Fcmp, &mut Context<Fcmp>),
) -> AnyElement {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(if on { ACCENT } else { BORDER }))
        .text_sm()
        .text_color(rgb(if on { FG } else { DIM }))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(ACCENT)))
        .child(label)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            action(this, cx);
            cx.notify();
        }))
        .into_any_element()
}

/// 一个普通按钮；`enabled` 为假时只画不放事件
fn cfg_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    cx: &mut Context<Fcmp>,
    action: fn(&mut Fcmp, &mut Context<Fcmp>),
) -> AnyElement {
    let base = div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER))
        .text_sm()
        .text_color(rgb(if enabled { FG } else { DIM }))
        .child(label);
    if !enabled {
        return base.into_any_element();
    }
    base.cursor_pointer()
        .hover(|style| style.border_color(rgb(ACCENT)).bg(rgb(FIELD)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            action(this, cx);
            cx.notify();
        }))
        .into_any_element()
}
