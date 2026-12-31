//! 设置窗：**独立窗口**（对齐 DbGlass 的选项窗）。点标题栏的 `⚙` / 按 `Ctrl+,` 拉起来，
//! 左边分类、右边内容，底部只有「关闭」；窗口自带标题栏与最小化 / 最大化 / 关闭。
//!
//! 三页装完全部开关：通用（语言 / 主题样式 / 默认比较规则 / 操作系统集成）、
//! 快捷键（键位就地点改）、关于（版本信息 + 检查更新与更新源）。
//! 首页不再摆这些开关——一个入口、一处生效，改东西不用先想起来它在哪一页。
//!
//! 为什么要独立窗口：以前它是盖在主窗上的一块浮层，两个毛病都来自「属于主窗」——
//! 开设置要主窗重画（关联 / 键位这类慢活一多，点一下整窗僵住），
//! 浮层盖住标题栏时连最小化 / 最大化 / 关闭都点不着。
//! 现在设置窗只画外框，设置项仍归 `Fcmp`：设置窗 observe 主视图，主视图 `notify` 一次
//! 两个窗口一起刷新，哪边都不需要知道对方的存在。

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, MouseButton, Render, SharedString,
    Subscription, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowControlArea,
    WindowOptions, div, px, rgb, size,
};
use gpui_kit::component::IndexPath;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{FocusableExt, Sizable};

use crate::i18n::{self, Lang, tr, trf, trs};
use crate::update;
use crate::{ACCENT, BG, BORDER, CompareRule, DIM, FG, FIELD, Fcmp, PANEL, shellmenu};

/// 下拉选项：`value` 是存盘 / 识别用的短名，`title` 是界面上看到的文字。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ComboItem {
    pub value: String,
    pub title: SharedString,
}

impl gpui_kit::component::searchable_list::SearchableListItem for ComboItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// 通用页下拉的 gpui-kit 状态：单选 `SelectState`。
pub(crate) type ComboState = SelectState<SearchableVec<ComboItem>>;

/// 设置窗默认 / 最小尺寸（逻辑像素），和 DbGlass 的 860×620 / 720×480 同一量级
const SETTINGS_W: f32 = 860.0;
const SETTINGS_H: f32 = 620.0;
const SETTINGS_MIN_W: f32 = 700.0;
const SETTINGS_MIN_H: f32 = 460.0;

/// 设置窗左侧的分类。操作系统集成并进了「通用」——它只有一两个开关，
/// 单开一页要点两次才够得着，放在通用页底部分一段更顺手。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum SettingsTab {
    #[default]
    General,
    Shortcuts,
    About,
}

impl SettingsTab {
    const ALL: [SettingsTab; 3] = [
        SettingsTab::General,
        SettingsTab::Shortcuts,
        SettingsTab::About,
    ];

    fn title(self) -> &'static str {
        match self {
            SettingsTab::General => trs("通用"),
            SettingsTab::Shortcuts => trs("快捷键"),
            SettingsTab::About => trs("关于"),
        }
    }

    /// 导航项前的小图标：复用现有内嵌 SVG，和工具栏同一套资源。
    fn icon(self) -> &'static str {
        match self {
            SettingsTab::General => "icons/home.svg",
            SettingsTab::Shortcuts => "icons/syntax.svg",
            SettingsTab::About => "icons/sections.svg",
        }
    }

    fn id(self) -> &'static str {
        match self {
            SettingsTab::General => "cfg-nav-general",
            SettingsTab::Shortcuts => "cfg-nav-shortcuts",
            SettingsTab::About => "cfg-nav-about",
        }
    }
}

impl Fcmp {
    /// 打开设置窗：**独立窗口**（和 DbGlass 的选项窗同一形态），不再主窗里盖一块浮层。
    ///
    /// 浮层那套的两个毛病都来自「它是主窗的一部分」：开设置要主窗重画（一卡就整窗僵），
    /// 而且浮层一盖，标题栏上的最小化 / 最大化 / 关闭就点不着了。
    /// 已经开着就抬到最前；句柄失效（用户拿 ✕ 关的）就当没开。
    pub(crate) fn open_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_window.take() {
            let alive = handle
                .update(cx, |_, window, _| {
                    window.activate_window();
                    window.refresh();
                })
                .is_ok();
            if alive {
                self.settings_window = Some(handle);
                return;
            }
        }
        self.show_settings = true;
        cx.notify();

        let weak = cx.weak_entity();
        // 在自己窗口的 update 里再开窗口会重入窗口借用，挪到下一拍
        cx.defer(move |cx: &mut App| {
            if weak.upgrade().is_none() {
                return;
            }
            let bounds = Bounds::centered(None, size(px(SETTINGS_W), px(SETTINGS_H)), cx);
            let for_view = weak.clone();
            let for_store = weak.clone();
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(SETTINGS_MIN_W), px(SETTINGS_MIN_H))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(SharedString::from(format!("FastCompare · {}", trs("设置")))),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    // `open_window` 不会把自己抬到前面
                    window.activate_window();
                    let view = cx.new(|cx| SettingsWindow::new(for_view.clone(), window, cx));
                    let focus = view.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    // 与主窗同一套宿主：Root 才有 Select 浮层 / Dialog / Tooltip / 通知层
                    cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
                },
            );
            // `open_window` 返回 Task：丢掉就等于取消开窗，所以必须等它并记下句柄
            cx.spawn(async move |cx| {
                let opened = opened.await;
                let _ = cx.update(|cx| {
                    for_store.update(cx, |app, cx| {
                        match opened {
                            Ok(handle) => app.settings_window = Some(handle),
                            Err(e) => {
                                app.show_settings = false;
                                app.status = trf(format!("设置窗打不开：{e}")).into();
                            }
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
        });
    }

    /// 关设置窗。`window` 给的是设置窗自己（它内部点「关闭」/ 按 Esc），
    /// 为 `None` 时从主窗那边关（拿句柄关，挪到下一拍避免重入窗口表）。
    pub(crate) fn close_settings(&mut self, window: Option<&mut Window>, cx: &mut App) {
        self.show_settings = false;
        let handle = self.settings_window.take();
        match window {
            Some(window) => window.remove_window(),
            None => {
                if let Some(handle) = handle {
                    cx.defer(move |cx: &mut App| {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    });
                }
            }
        }
    }

    /// 设置窗的主体：左分类 + 右内容。**外框（标题栏、关闭按钮、窗口尺寸）在独立窗口那边**，
    /// 这里只画里面那两块，状态还都归 `Fcmp`。
    pub(crate) fn settings_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .h(px(32.0))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .text_color(rgb(if on { FG } else { DIM }))
                    .when(on, |this| this.bg(rgb(0x1f232b)))
                    .hover(|style| style.bg(rgb(0x1f232b)))
                    .child(
                        gpui::svg()
                            .path(item.icon())
                            .w(px(13.0))
                            .h(px(13.0))
                            .flex_shrink_0()
                            .text_color(rgb(if on { FG } else { DIM })),
                    )
                    .child(item.title())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.settings_tab = item;
                        cx.notify();
                    })),
            );
        }

        let body = match tab {
            SettingsTab::General => self.cfg_general(window, cx),
            SettingsTab::Shortcuts => self.cfg_shortcuts(cx),
            SettingsTab::About => self.cfg_about(window, cx),
        };

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(nav.border_r_1().border_color(rgb(BORDER)))
            .child(
                div()
                    .id("cfg-body")
                    .flex()
                    .flex_col()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p_4()
                    // 窗口拉小 / 内容比窗口高时要能滚：以前 overflow_hidden 会把最后一截直接裁掉
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }

    /// 通用：界面语言 + 主题样式 + 默认比较规则（三项都是 gpui-kit 下拉）
    fn cfg_general(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // 首开时建下拉实体，订阅选中事件；之后每帧回灌选项文字与当前选中项。
        self.ensure_cfg_combos(window, cx);
        self.sync_lang_combo(window, cx);
        self.sync_theme_combo(window, cx);
        self.sync_rule_combo(window, cx);

        let lang_row = cfg_row(
            trs("界面语言"),
            Self::combo_element(self.lang_combo.as_ref().unwrap(), 200.0),
        );
        let theme_row = cfg_row(
            trs("主题样式"),
            Self::combo_element(self.theme_combo.as_ref().unwrap(), 200.0),
        );
        let rule_row = cfg_row(
            trs("默认比较规则"),
            Self::combo_element(self.rule_combo.as_ref().unwrap(), 200.0),
        );
        let rule = self.rule;

        let rule_hint = div()
            .px(px(14.0))
            .pb_3()
            .text_xs()
            .text_color(rgb(DIM))
            .child(rule.hint())
            .into_any_element();

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(cfg_group(
                trs("外观"),
                vec![lang_row, theme_row, rule_row, rule_hint],
            ))
            .child(self.cfg_integration(cx))
            .into_any_element()
    }

    /// 语言下拉选项：`value` 存短名，`title` 显示文案。
    fn lang_items() -> Vec<ComboItem> {
        Lang::all()
            .into_iter()
            .map(|lang| ComboItem {
                value: lang.key().to_string(),
                title: SharedString::from(lang.label()),
            })
            .collect()
    }

    /// 主题下拉选项。
    fn theme_items() -> Vec<ComboItem> {
        [
            ("system", trs("跟随系统")),
            ("light", trs("明色")),
            ("dark", trs("暗色")),
        ]
        .into_iter()
        .map(|(value, label)| ComboItem {
            value: value.to_string(),
            title: SharedString::from(label),
        })
        .collect()
    }

    /// 比较规则下拉选项。
    fn rule_items() -> Vec<ComboItem> {
        CompareRule::ALL
            .iter()
            .map(|rule| ComboItem {
                value: rule.key().to_string(),
                title: SharedString::from(rule.label()),
            })
            .collect()
    }

    /// 更新源下拉选项：只有 CNB / GitHub 两家。
    /// 「自动（CNB 优先）」不是独立行为——它和 CNB 等价，只在底层作为默认与脏值兜底保留，
    /// 不再暴露给用户；两家本来就会互相兜底，选中谁只是把谁排第一。
    fn source_items() -> Vec<ComboItem> {
        [("cnb", "CNB"), ("github", "GitHub")]
            .into_iter()
            .map(|(value, label)| ComboItem {
                value: value.to_string(),
                title: SharedString::from(label),
            })
            .collect()
    }

    /// 通用页三个下拉（语言 / 主题 / 比较规则）的实体懒创建与选中订阅。
    ///
    /// kit 的 `SelectState` 构造需要当前 `Window`，而首帧渲染前没有窗口句柄，所以
    /// 状态实体在 `cfg_general`（已有 `&mut Window`）里建；选项 / 选中值每帧回灌。
    fn ensure_cfg_combos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lang_combo.is_none() {
            self.lang_combo = Some(self.new_lang_combo(window, cx));
        }
        if self.theme_combo.is_none() {
            self.theme_combo = Some(self.new_theme_combo(window, cx));
        }
        if self.rule_combo.is_none() {
            self.rule_combo = Some(self.new_rule_combo(window, cx));
        }
    }

    fn new_lang_combo(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ComboState> {
        let items = Self::lang_items();
        let selected = i18n::lang().key().to_string();
        let state = cx.new(|cx| {
            let ix = items
                .iter()
                .position(|i| i.value == selected)
                .map(IndexPath::new);
            SelectState::new(SearchableVec::new(items), ix, window, cx)
        });
        let sub = cx.subscribe_in(
            &state,
            window,
            move |this, _combo, event: &SelectEvent<SearchableVec<ComboItem>>, _window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                let value = value.clone();
                if let Some(lang) = Lang::of(value.as_str()) {
                    i18n::set_lang(lang);
                    this.saved.lang = lang.key().to_string();
                    this.persist();
                    cx.notify();
                }
            },
        );
        // 订阅挂在宿主实体上，下拉实体释放时随宿主一起断
        self.combo_subs.push(sub);
        state
    }

    fn sync_lang_combo(&self, window: &mut Window, cx: &mut App) {
        let Some(combo) = self.lang_combo.as_ref() else {
            return;
        };
        let items = Self::lang_items();
        let selected = i18n::lang().key().to_string();
        combo.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(items), window, cx);
            state.set_selected_value(&selected, window, cx);
        });
    }

    fn new_theme_combo(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ComboState> {
        let items = Self::theme_items();
        let selected = self.theme_setting().to_string();
        let state = cx.new(|cx| {
            let ix = items
                .iter()
                .position(|i| i.value == selected)
                .map(IndexPath::new);
            SelectState::new(SearchableVec::new(items), ix, window, cx)
        });
        let sub = cx.subscribe_in(
            &state,
            window,
            move |this, _combo, event: &SelectEvent<SearchableVec<ComboItem>>, _window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                let resolved = match value.as_str() {
                    "light" => "light",
                    "dark" => "dark",
                    _ => "system",
                };
                this.set_theme_setting(resolved, cx);
            },
        );
        self.combo_subs.push(sub);
        state
    }

    fn sync_theme_combo(&self, window: &mut Window, cx: &mut App) {
        let Some(combo) = self.theme_combo.as_ref() else {
            return;
        };
        let items = Self::theme_items();
        let selected = self.theme_setting().to_string();
        combo.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(items), window, cx);
            state.set_selected_value(&selected, window, cx);
        });
    }

    fn new_rule_combo(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ComboState> {
        let items = Self::rule_items();
        let selected = self.rule.key().to_string();
        let state = cx.new(|cx| {
            let ix = items
                .iter()
                .position(|i| i.value == selected)
                .map(IndexPath::new);
            SelectState::new(SearchableVec::new(items), ix, window, cx)
        });
        let sub = cx.subscribe_in(
            &state,
            window,
            move |this, _combo, event: &SelectEvent<SearchableVec<ComboItem>>, _window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                let value = value.clone();
                if let Some(rule) = CompareRule::of(value.as_str()) {
                    this.rule = rule;
                    this.content = rule.content();
                    this.status =
                        trf(format!("默认比较规则：{} —— {}", rule.label(), rule.hint())).into();
                    this.persist();
                    cx.notify();
                }
            },
        );
        self.combo_subs.push(sub);
        state
    }

    fn sync_rule_combo(&self, window: &mut Window, cx: &mut App) {
        let Some(combo) = self.rule_combo.as_ref() else {
            return;
        };
        let items = Self::rule_items();
        let selected = self.rule.key().to_string();
        combo.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(items), window, cx);
            state.set_selected_value(&selected, window, cx);
        });
    }

    /// 关于页更新源下拉：懒建实体 + 选中订阅，口径与通用页三个下拉一致。
    fn ensure_source_combo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_combo.is_none() {
            self.source_combo = Some(self.new_source_combo(window, cx));
        }
    }

    fn new_source_combo(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ComboState> {
        let items = Self::source_items();
        let selected = update::source_pref();
        let state = cx.new(|cx| {
            let ix = items
                .iter()
                .position(|i| i.value == selected)
                .map(IndexPath::new);
            SelectState::new(SearchableVec::new(items), ix, window, cx)
        });
        let sub = cx.subscribe_in(
            &state,
            window,
            move |this, _combo, event: &SelectEvent<SearchableVec<ComboItem>>, _window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                let value = value.clone();
                let changed = update::source_pref() != value;
                update::set_source_pref(&value);
                this.saved.update_source = value.clone();
                this.persist();
                this.status = trf(format!("更新源：{}", source_label(&value))).into();
                // 换了源就按新源重查一次：状态行不能还挂着上一个源的结论
                if changed {
                    this.start_update_check(true, cx);
                }
                cx.notify();
            },
        );
        self.combo_subs.push(sub);
        state
    }

    fn sync_source_combo(&self, window: &mut Window, cx: &mut App) {
        let Some(combo) = self.source_combo.as_ref() else {
            return;
        };
        let items = Self::source_items();
        let selected = update::source_pref();
        combo.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(items), window, cx);
            state.set_selected_value(&selected, window, cx);
        });
    }

    /// 把下拉实体包成可塞进设置行的元素；触发框钉死 `width`，弹出层同宽。
    fn combo_element(combo: &Entity<ComboState>, width: f32) -> AnyElement {
        div()
            .w(px(width))
            .child(
                Select::new(combo)
                    .highlight_matches(true)
                    .menu_width(px(width))
                    .cleanable(false)
                    .focus_ring(false)
                    .xsmall(),
            )
            .into_any_element()
    }

    /// 快捷键：键位就在这一页改（点一下再按新组合键），另有完整键位表
    fn cfg_shortcuts(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(tr("点一下键位，再按新键；Backspace 恢复默认，Esc 取消。")),
            )
            .child(self.key_rows(cx))
            .child(div().flex().flex_row().gap_2().child(cfg_button(
                "cfg-keys-open",
                trs("打开完整键位表"),
                true,
                cx,
                |this, cx| {
                    // 键位表是主窗里的浮层：先收设置窗，再把浮层摆出来
                    this.close_settings(None, cx);
                    this.help_open = true;
                    cx.notify();
                },
            )))
            .into_any_element()
    }

    /// 操作系统集成：资源管理器 / 文件管理器里的两个右键动词。
    ///
    /// 单独成页时要点两次（先切页再点按钮）才够得着，开关又只有一两个，
    /// 所以并进「通用」页底部分一组：上面是外观与默认规则，下面是跟系统打交道的那一格。
    fn cfg_integration(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.menu_installed;
        let state = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(if installed { ACCENT } else { DIM }))
                    .child(if installed {
                        trs("已安装")
                    } else {
                        trs("未安装")
                    }),
            )
            .child(cfg_button(
                "cfg-shell-toggle",
                if installed {
                    trs("从系统移除")
                } else {
                    trs("安装到系统")
                },
                true,
                cx,
                |this, cx| this.toggle_menu(cx),
            ));

        cfg_group(
            trs("操作系统集成"),
            vec![cfg_row(
                trf(format!("{}菜单", shellmenu::platform_label())),
                state,
            )],
        )
    }

    /// 关于：应用身份卡 + 软件更新（更新源 / 状态 / 进度 / 按钮）+ 更新日志。
    ///
    /// 版式对齐 DbGlass 的选项窗：一张卡一件东西，标题用小号分组标签，进度条压在状态行下面。
    fn cfg_about(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // 更新源下拉：gpui-kit Select，浮层 / 收起 / 键盘导航都由组件自己管。
        self.ensure_source_combo(window, cx);
        self.sync_source_combo(window, cx);
        let source_row = cfg_row(
            trs("更新源"),
            Self::combo_element(self.source_combo.as_ref().unwrap(), 168.0),
        );

        // 有新版本时「检查更新」让位给「下载并安装」，这里统一问 Status 要这个判断。
        let available = self.update.status.is_available();
        let busy = self.update.status.is_busy();
        let (text, danger) = match &self.update.status {
            update::Status::Idle => (tr("还没检查过；点「检查更新」看看有没有新版本"), false),
            update::Status::Checking => (tr("正在检查更新…"), false),
            update::Status::UpToDate => {
                (trf(format!("已是最新版本 {}", update::APP_VERSION)), false)
            }
            update::Status::Available(version) => {
                (trf(format!("有新版本 {version} 可以安装")), false)
            }
            update::Status::Downloading => (
                match self.update.percent {
                    Some(percent) => trf(format!("正在下载新版本… {percent}%")),
                    None => tr("正在下载新版本…"),
                },
                false,
            ),
            update::Status::Installed(version) => {
                (trf(format!("{version} 已装好，正在重启")), true)
            }
            update::Status::Failed(error) => (trf(format!("检查失败：{error}")), true),
        };

        // 状态行下面那条进度：只有真在下载时才画，条上方的字节数比百分比好判断卡在哪儿
        let progress = matches!(self.update.status, update::Status::Downloading).then(|| {
            let percent = self.update.percent.map(|p| p.min(100));
            let ratio = percent.map(|p| p as f32 / 100.0).unwrap_or(0.0);
            let caption = match (self.update.total, percent) {
                (total, Some(percent)) if total > 0 => format!(
                    "下载 {} / {}（{}%）",
                    update::format_bytes(self.update.downloaded),
                    update::format_bytes(total),
                    percent
                ),
                _ => format!("已下载 {}", update::format_bytes(self.update.downloaded)),
            };
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .w_full()
                .max_w(px(360.0))
                .child(
                    div()
                        .h(px(4.0))
                        .w_full()
                        .rounded_full()
                        .bg(rgb(BORDER))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(ratio.max(0.02)))
                                .rounded_full()
                                .bg(rgb(ACCENT)),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(SharedString::from(caption)),
                )
        });

        let mut actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(cfg_button(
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

        // 更新日志：一段 markdown 只认三种行——版本标题、**分组**、- 条目
        let notes = self.update.notes.clone().unwrap_or_default();
        let mut log = div().flex().flex_col().gap_1().w_full();
        let mut copy_text = String::new();
        for line in notes.lines() {
            let text = line.trim();
            if text.is_empty() || text.starts_with('>') {
                continue;
            }
            copy_text.push_str(text.trim_start_matches("- "));
            copy_text.push('\n');
            log = log.child(if let Some(rest) = text.strip_prefix("## [") {
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(FG))
                    .child(SharedString::from(
                        rest.replace(']', "  ").trim().to_string(),
                    ))
            } else if text.starts_with("**") && text.ends_with("**") {
                div()
                    .mt_1()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(ACCENT))
                    .child(SharedString::from(text.trim_matches('*').to_string()))
            } else if let Some(item) = text.strip_prefix("- ") {
                div()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(SharedString::from(format!("• {item}")))
            } else {
                div()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(text.to_string()))
            });
        }
        let has_notes = !copy_text.trim().is_empty();
        let copy_text = copy_text.trim_end().to_string();

        let log_card = cfg_card().child(
            div()
                .id("cfg-changelog")
                .flex()
                .flex_col()
                .w_full()
                .p_3()
                .child(log),
        );

        let mut page = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .child(cfg_section(trs("关于")))
            // 身份卡：图标 + 名字 + 版本 + 一句话，再挂一行仓库地址
            .child(
                cfg_card()
                    // 只有这张卡把圆角外的子元素裁掉；下面「软件更新」卡不裁，
                    // 否则更新源下拉展开时会被卡片边界切掉。
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .p_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .w(px(44.0))
                                    .h(px(44.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(ACCENT))
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(0xffffff))
                                    .child("FC"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_lg()
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(FG))
                                                    .child("FastCompare"),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(1.0))
                                                    .rounded_full()
                                                    .bg(rgb(BG))
                                                    .text_xs()
                                                    .text_color(rgb(DIM))
                                                    .child(SharedString::from(trf(format!(
                                                        "版本 {}",
                                                        update::APP_VERSION
                                                    )))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(DIM))
                                            .child(trs(
                                                "目录 / 文件 / 归档三路比较，只盯着不一样的地方",
                                            )),
                                    ),
                            ),
                    )
                    .child(div().h(px(1.0)).w_full().bg(rgb(BORDER)))
                    .child(
                        div()
                            .id("cfg-github")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py(px(9.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(BG)))
                            .child(div().text_sm().text_color(rgb(DIM)).child("◆"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(FG))
                                    .child(trs("GitHub 仓库")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(rgb(DIM))
                                    .child("github.com/absln/FastCompare"),
                            )
                            .child(div().text_sm().text_color(rgb(DIM)).child("›"))
                            .on_click(|_event, _window, _cx| {
                                open_in_browser("https://github.com/absln/FastCompare");
                            }),
                    ),
            )
            .child(cfg_section(trs("诊断日志")))
            .child(
                cfg_card().child(
                    div()
                        .id("cfg-logdir")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py(px(9.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(BG)))
                        .child(div().text_sm().text_color(rgb(DIM)).child("▤"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(FG))
                                .child(trs("打开日志目录")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(rgb(DIM))
                                .child(SharedString::from(
                                    crate::crashlog::dir().display().to_string(),
                                )),
                        )
                        .child(div().text_sm().text_color(rgb(DIM)).child("›"))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            let dir = crate::crashlog::dir();
                            let _ = std::fs::create_dir_all(&dir);
                            cx.reveal_path(&dir);
                            this.status = tr("已打开日志目录").into();
                            cx.notify();
                        })),
                ),
            )
            .child(cfg_section(trs("软件更新")))
            .child(
                cfg_card()
                    .relative()
                    .child(div().px_3().pt_3().child(source_row))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap_3()
                            .p_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(if danger { 0xe5484d } else { DIM }))
                                            .child(SharedString::from(text)),
                                    )
                                    .children(progress),
                            )
                            .child(actions),
                    )
                    .child(
                        div()
                            .px_3()
                            .pb_3()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(trs(
                                "选「CNB」先试 CNB，连不上再退回 GitHub；选「GitHub」反过来，两条互为兜底。",
                            )),
                    ),
            );

        if has_notes {
            page = page.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(cfg_section(trs("更新日志")))
                    .child(
                        div()
                            .id("cfg-changelog-copy")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgb(FG)).bg(rgb(FIELD)))
                            .child(trs("复制"))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy_text.clone(),
                                ));
                                this.status = tr("更新日志已复制").into();
                                cx.notify();
                            })),
                    ),
            );
            page = page.child(log_card);
        }

        page.into_any_element()
    }
}

/// 「关于」页的一张卡：边框 + 圆角 + 卡片底色，和 DbGlass 的 settings_card 同一形状。
///
/// 默认不裁子元素：更新源下拉展开时要能压到卡片下沿上，裁了就只剩半截。
/// 需要裁圆角的那张卡自己加 `.overflow_hidden()`。
fn cfg_card() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(FIELD))
}

/// 用系统浏览器打开一个地址（仓库那一行点下去就走这里）。
fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

fn source_label(value: &str) -> String {
    match value {
        "cnb" => "CNB".to_string(),
        "github" => "GitHub".to_string(),
        // 底层默认 / 脏值兜底仍按 CNB 优先，这里只做展示名
        _ => "CNB".to_string(),
    }
}

/// 一组开关的小标题：小字号 + 半粗 + 淡色，读起来是分组标题而不是能点的链接
fn cfg_section(title: impl Into<SharedString>) -> AnyElement {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(DIM))
        .child(title.into())
        .into_any_element()
}

/// 一张分组卡片：标题在卡片外上方，卡片内把若干行设置包成一整块深色底。
/// 对齐参考图里「Appearance & Fonts」那种：行与行之间不再各自描边，只靠卡片底色分隔。
fn cfg_group(title: impl Into<SharedString>, rows: Vec<AnyElement>) -> AnyElement {
    let children: Vec<AnyElement> = rows
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            // 最后一行不画底部分隔线；其余行底部一条发丝线，对齐 DbGlass 的 settings_card。
            if i == 0 {
                row
            } else {
                div()
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(row)
                    .into_any_element()
            }
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(cfg_section(title))
        .child(cfg_card().flex_col().children(children))
        .into_any_element()
}

/// 一行设置：左边标题（13px 中粗），右边控件；行内 px14 / py11，行间发丝分隔线。
/// 对齐 DbGlass 的 `setting_row`，标题与控件分两端，不再上下堆叠。
fn cfg_row(label: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_4()
        .w_full()
        .px(px(14.0))
        .py(px(11.0))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(FG))
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_none()
                .child(control),
        )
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

/// 设置窗的根视图：**只画外框**（标题栏 / 关闭按钮 / 滚动容器），
/// 里面那两块（左分类、右内容）由 `Fcmp::settings_body` 画——设置项的状态都在 `Fcmp` 上。
///
/// 它 `observe` 主视图：主视图那边任何一次 `notify()`（换主题、改语言、切比较规则、
/// 更新状态变化）都会让设置窗跟着重画一帧，不需要两边互相知道。
pub(crate) struct SettingsWindow {
    app: WeakEntity<Fcmp>,
    focus: FocusHandle,
    _sub: Option<Subscription>,
}

impl SettingsWindow {
    pub(crate) fn new(app: WeakEntity<Fcmp>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = app
            .upgrade()
            .map(|entity| cx.observe(&entity, |_, _, cx| cx.notify()));
        // 系统 ✕ 关窗不经过我们的按钮：这里把「设置窗开着」的标记与句柄清掉
        let weak = app.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(app) = weak.upgrade() {
                app.update(cx, |app, cx| {
                    app.show_settings = false;
                    app.settings_window = None;
                    cx.notify();
                });
            }
            true
        });
        Self {
            app,
            focus: cx.focus_handle(),
            _sub: sub,
        }
    }

    /// 右上角一个窗口按钮：`WindowControlArea` 让系统接管（Snap Layouts、双击最大化都跟原生一致）
    fn win_button(
        id: &'static str,
        area: WindowControlArea,
        glyph: &'static str,
        close: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .text_xs()
            .text_color(rgb(DIM))
            .cursor_pointer()
            .hover(move |style| {
                if close {
                    style
                        .bg(gpui::rgb(0xe81123))
                        .text_color(gpui::rgb(0xffffff))
                } else {
                    style.bg(rgb(0x1f232b)).text_color(rgb(FG))
                }
            })
            .window_control_area(area)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _event, window: &mut Window, _cx| match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => window.zoom_window(),
                    _ => window.remove_window(),
                }),
            )
            .child(glyph)
            .into_any_element()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kit_dark = !crate::theme::is_light();
        if gpui_kit::component::Theme::global(cx).is_dark() != kit_dark {
            gpui_kit::component::Theme::change(
                if kit_dark {
                    gpui_kit::component::ThemeMode::Dark
                } else {
                    gpui_kit::component::ThemeMode::Light
                },
                Some(window),
                cx,
            );
        }
        // 内容由主视图画（状态都在它身上）；主视图没了就画个空壳，别 panic
        let body = self
            .app
            .upgrade()
            .map(|app| app.update(cx, |app, cx| app.settings_body(window, cx)))
            .unwrap_or_else(|| div().into_any_element());

        div()
            .id("cfg-window")
            // 焦点放整窗：改键位 / Esc 都要先收到键盘
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .text_color(rgb(FG))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                // 正在改键位：这一下按键归改键吃（Esc 也是「取消改键」，不关窗）
                let picking = this
                    .app
                    .upgrade()
                    .map(|app| app.read(cx).key_pick.is_some())
                    .unwrap_or(false);
                if picking {
                    let keystroke = ev.keystroke.clone();
                    if let Some(app) = this.app.upgrade() {
                        app.update(cx, |app, cx| {
                            app.key_pick_input(&keystroke, cx);
                        });
                    }
                    cx.notify();
                    return;
                }
                if ev.keystroke.key == "escape"
                    && let Some(app) = this.app.upgrade()
                {
                    app.update(cx, |app, cx| app.close_settings(Some(window), cx));
                }
            }))
            // 标题栏：左整块拖拽区，右边三个窗口按钮
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(32.0))
                    .bg(rgb(BG))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .id("cfg-title-drag")
                            .flex()
                            .flex_1()
                            .items_center()
                            .h_full()
                            .pl_3()
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _event, window: &mut Window, _cx| {
                                    window.start_window_move();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_xs().text_color(rgb(ACCENT)).child("◆"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(DIM))
                                            .child(SharedString::from(tr("FastCompare · 设置"))),
                                    ),
                            ),
                    )
                    .child(Self::win_button(
                        "cfg-win-min",
                        WindowControlArea::Min,
                        "—",
                        false,
                        cx,
                    ))
                    .child(Self::win_button(
                        "cfg-win-max",
                        WindowControlArea::Max,
                        "▢",
                        false,
                        cx,
                    ))
                    .child(Self::win_button(
                        "cfg-win-close",
                        WindowControlArea::Close,
                        "✕",
                        true,
                        cx,
                    )),
            )
            .child(div().flex().flex_1().min_h_0().child(body))
            // 底部：提示 + 关闭
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .h(px(52.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(tr(
                                "改动即时生效，自动记住；Esc 或「关闭」收起本窗",
                            ))),
                    )
                    .child(
                        div()
                            .id("cfg-window-close")
                            .px_4()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .bg(rgb(ACCENT))
                            .child(trs("关闭"))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                if let Some(app) = this.app.upgrade() {
                                    app.update(cx, |app, cx| {
                                        app.close_settings(Some(window), cx);
                                    });
                                }
                            })),
                    ),
            )
    }
}
