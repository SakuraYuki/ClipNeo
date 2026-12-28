use super::*;
use crate::organizer::Change;
use crate::updates::{self, Mode as UpdateMode, Status, Updater};

fn line(title: &'static str, controls: Div) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .h(px(39.))
        .text_size(px(14.))
        .border_b_1()
        .border_color(rgb(0xeff2f3))
        .child(title)
        .child(controls)
}

fn controls() -> Div {
    div().flex().items_center().gap_1().text_size(px(13.))
}
fn section(title: &'static str) -> Div {
    div()
        .mt_3()
        .mb_1()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(13.))
        .text_color(rgb(0x117968))
        .child(title)
}

use crate::connection::{self, Source};
use crate::sync::api::{Account, Api};
use global_hotkey::hotkey::HotKey;

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab {
    #[default]
    General,
    Server,
    Cleanup,
    Import,
    Updates,
}

#[derive(Default)]
pub(super) struct Preferences {
    tab: Tab,
    server: Option<Form>,
    candidate: Option<HotKey>,
    plan: Option<clipneo_core::import::Plan>,
    pub(super) choosing: bool,
}

struct Form {
    address: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
}

#[derive(PartialEq, Clone, Copy)]
enum Action {
    Test,
    Save,
    Restore,
}

fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .mt_2()
        .text_size(px(12.))
        .line_height(px(19.))
        .text_color(rgb(0x627583))
        .child(text.into())
}

impl Panel {
    pub(super) fn settings_button(cx: &mut Context<Self>) -> Stateful<Div> {
        let (label, tab) = match cx.try_global::<Updater>().map(|u| &u.status) {
            Some(Status::Available(_)) => ("设置 · 有新版", Tab::Updates),
            Some(Status::Ready(..)) => ("设置 · 已下载", Tab::Updates),
            _ => ("设置", Tab::General),
        };
        Self::action(
            "settings",
            label,
            tab == Tab::Updates,
            cx,
            move |s, w, cx| {
                s.manage.draft = s.manage.data.clone();
                s.manage.mode = Mode::Settings;
                s.open_tab(tab, w, cx);
            },
        )
    }

    fn open_tab(&mut self, tab: Tab, w: &mut Window, cx: &mut Context<Self>) {
        cx.global_mut::<Shortcut>().recording = false;
        self.page_focus.focus(w, cx);
        self.prefs.tab = tab;
        if tab != Tab::Import {
            self.prefs.plan = None;
        }
        self.prefs.candidate = None;
        if tab == Tab::Server && self.prefs.server.is_none() {
            let api = self.client.as_ref().map(Client::api);
            let address = api
                .map_or("", |a| a.base.as_str().trim_end_matches('/'))
                .to_string();
            let user = api.map(|a| a.username.clone()).unwrap_or_default();
            let form = Form {
                address: cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder("https://你的服务器地址")
                        .default_value(address)
                }),
                user: cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder("SyncClipboard 用户名")
                        .default_value(user)
                }),
                password: cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder("修改连接时请输入密码")
                        .masked(true)
                }),
            };
            for field in [&form.address, &form.user, &form.password] {
                cx.subscribe_in(field, w, |s, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        s.manage.feedback = None;
                        cx.notify();
                    }
                })
                .detach();
            }
            self.prefs.server = Some(form);
        }
    }
    fn exit_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.manage.saving {
            return;
        }
        cx.global_mut::<Shortcut>().recording = false;
        self.prefs = Preferences::default();
        self.message = None;
        self.back(w, cx);
    }

    fn capture_setting(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let recording = cx.global::<Shortcut>().recording;
        if !recording && e.keystroke.key != "escape" {
            return;
        }
        if self.prefs.tab == Tab::Server
            && self.prefs.server.as_ref().is_some_and(|f| {
                [&f.address, &f.user, &f.password]
                    .iter()
                    .any(|i| i.read(cx).is_composing())
            })
        {
            return;
        }
        w.prevent_default();
        cx.stop_propagation();
        if e.is_held {
            return;
        }
        if recording {
            if e.keystroke.key == "escape" {
                self.manage.feedback = None;
                cx.global_mut::<Shortcut>().recording = false;
            } else {
                match shortcut::from_key(&e.keystroke) {
                    Ok(key) => {
                        self.prefs.candidate = Some(key);
                        cx.global_mut::<Shortcut>().recording = false;
                        self.manage.feedback = Some("点击应用后生效".into());
                    }
                    Err(message) => self.manage.feedback = Some(message.into()),
                }
            }
            cx.notify();
        } else {
            self.exit_settings(w, cx);
        }
    }

    pub(super) fn settings(&self, cx: &mut Context<Self>) -> Div {
        let mut tabs = controls();
        for (id, title, tab) in [
            ("general", "常规", Tab::General),
            ("server", "同步服务器", Tab::Server),
            ("cleanup", "自动清理", Tab::Cleanup),
            ("import", "导入", Tab::Import),
            ("updates", "更新", Tab::Updates),
        ] {
            tabs = tabs.child(Self::action(
                id,
                title,
                self.prefs.tab == tab,
                cx,
                move |s, w, cx| s.open_tab(tab, w, cx),
            ));
        }
        let header = div()
            .flex_none()
            .h(px(46.))
            .px_3()
            .flex()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(rgb(0xe6ebed))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
            .child(Self::action(
                "back",
                "‹  返回",
                false,
                cx,
                Self::exit_settings,
            ))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("设置"))
            .child(div().flex_1().flex().justify_center().child(tabs))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(0x637581))
                    .child(concat!("ClipNeo  ", env!("CARGO_PKG_VERSION"))),
            );
        let body = match self.prefs.tab {
            Tab::General => self.general(cx),
            Tab::Server => self.server(cx),
            Tab::Cleanup => self.cleanup(cx),
            Tab::Import => self.import_page(cx),
            Tab::Updates => self.updates_page(cx),
        };
        let status = self
            .manage
            .feedback
            .clone()
            .unwrap_or_else(|| self.message.unwrap_or("Esc  返回历史").to_owned());
        div()
            .size_full()
            .bg(rgb(0xffffff))
            .flex()
            .flex_col()
            .text_color(rgb(0x1e303b))
            .track_focus(&self.page_focus)
            .capture_key_down(cx.listener(Self::capture_setting))
            .child(header)
            .child(
                div()
                    .id("preferences-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body.px_5().pt_1().pb_3()),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .bg(rgb(0xf5f8f8))
                    .text_size(px(13.))
                    .text_color(rgb(0x385361))
                    .child(status)
                    .child(self.client.as_ref().map_or("仅本机", Client::status)),
            )
    }

    fn updates_page(&self, cx: &mut Context<Self>) -> Div {
        let Some(u) = cx.try_global::<Updater>() else {
            return div().child(hint("演示模式不检查更新。"));
        };
        let (mode, local, busy, error) = (u.mode, u.local, u.busy, u.error);
        let can_install = u.can_install;
        let mut actions = controls();
        let status = match &u.status {
            Status::Idle => "尚未检查更新".to_owned(),
            Status::Current => "当前已是最新版本".to_owned(),
            Status::Available(pkg) => {
                let text = format!(
                    "发现新版 {} · {:.1} MiB",
                    pkg.version,
                    pkg.size as f64 / 1048576.
                );
                if busy.is_none() {
                    actions = actions.child(Self::action(
                        "download-package",
                        "立即下载",
                        true,
                        cx,
                        |_, _, cx| updates::download(cx),
                    ));
                }
                text
            }
            Status::Ready(pkg, _) => {
                let text = format!("{} 已下载，校验通过", pkg.version);
                if busy.is_none() {
                    actions = actions.child(Self::action(
                        "show-update",
                        "显示更新包",
                        true,
                        cx,
                        |_, _, cx| updates::download(cx),
                    ));
                }
                text
            }
        };
        if let Some(progress) = busy {
            actions = actions.child(progress);
        } else {
            actions = actions.child(Self::action(
                "check-now",
                "检查更新",
                false,
                cx,
                |_, _, cx| updates::check(cx),
            ));
        }
        let mut body = div()
            .child(section("客户端更新"))
            .child(line(
                concat!("当前版本  ", env!("CARGO_PKG_VERSION")),
                actions,
            ))
            .child(hint(status))
            .children(error.map(|e| hint(e).text_color(rgb(0xb64b37))));
        if local {
            body = body.child(hint("本次以 --local 启动，仅支持手动检查和下载。"));
        } else {
            let mut buttons = controls();
            for (value, label) in [
                (UpdateMode::Off, "关闭"),
                (UpdateMode::Check, "仅检查"),
                (UpdateMode::Download, "自动下载"),
                (UpdateMode::Install, "自动安装"),
            ] {
                if value == UpdateMode::Install && !can_install {
                    continue;
                }
                buttons = buttons.child(Self::action(
                    value.key(),
                    label,
                    value == mode,
                    cx,
                    move |s, _, cx| {
                        if s.history
                            .lock()
                            .unwrap()
                            .set_update_mode(value.key())
                            .is_err()
                        {
                            s.manage.feedback = Some("无法保存更新设置".into());
                            return;
                        }
                        updates::change_mode(cx, value);
                    },
                ));
            }
            body = body
                .child(line("自动更新 · 仅本机", buttons))
                .child(hint(match mode {
                    UpdateMode::Off => "仅在点击“检查更新”时访问 GitHub。",
                    UpdateMode::Check => {
                        "启动后和运行期间每 24 小时检查一次，有新版时在设置按钮上提醒。"
                    }
                    UpdateMode::Download => {
                        "启动后和运行期间每 24 小时检查一次，发现新版后自动下载。"
                    }
                    UpdateMode::Install => {
                        "启动后和运行期间每 24 小时检查一次，自动下载并安装正式版。"
                    }
                }));
        }
        body.child(hint(if mode == UpdateMode::Install && !local {
            "关闭面板、待上传队列清空后，ClipNeo 会在后台更新并重启。"
        } else if !can_install && !local {
            "开发版不自动替换程序。请沿用原签名构建和安装。"
        } else {
            "更新包来自 GitHub。安装前请退出 ClipNeo，解压后手动替换旧版。"
        }))
    }

    fn apply_key(&mut self, key: HotKey, cx: &mut Context<Self>) {
        let binding = cx.global_mut::<Shortcut>();
        binding.recording = false;
        let msg = match binding.change(key, &self.history) {
            Ok(()) => {
                self.prefs.candidate = None;
                "快捷键已生效"
            }
            Err(e) => e,
        };
        self.manage.feedback = Some(msg.into());
    }

    fn general(&self, cx: &mut Context<Self>) -> Div {
        let key = cx.global::<Shortcut>();
        let recording = key.recording;
        let active = key.active;
        let current = key.key;
        let candidate = self.prefs.candidate.unwrap_or(current);
        let mut buttons = controls().child(Self::action(
            "record",
            if recording {
                "取消录制"
            } else {
                "录制快捷键"
            },
            recording,
            cx,
            |s, w, cx| {
                s.page_focus.focus(w, cx);
                s.prefs.candidate = None;
                let binding = cx.global_mut::<Shortcut>();
                binding.recording = !binding.recording;
            },
        ));
        if !recording {
            if candidate != current || !active {
                buttons = buttons.child(Self::action(
                    "apply-key",
                    "应用",
                    true,
                    cx,
                    move |s, _, cx| s.apply_key(candidate, cx),
                ));
            }
            buttons = buttons.child(Self::action(
                "reset-key",
                "恢复默认",
                false,
                cx,
                |s, _, cx| s.apply_key(shortcut::default_key(), cx),
            ));
        }
        let label = if recording {
            "请按下组合键…".into()
        } else {
            shortcut::label(candidate)
        };
        let selected = self.history.lock().unwrap().file_limit_mib().ok();
        let mut sizes = controls();
        for mib in clipneo_core::FILE_LIMITS {
            sizes = sizes.child(Self::action(
                ("file-limit", mib),
                format!("{mib} MiB"),
                selected == Some(mib),
                cx,
                move |s, _, cx| {
                    s.manage.feedback = s
                        .history
                        .lock()
                        .unwrap()
                        .set_file_limit_mib(mib)
                        .err()
                        .map(|_| "无法保存文件上传上限".into());
                    cx.notify();
                },
            ));
        }
        let body = div()
            .child(section("全局快捷键  ·  仅本机"))
            .child(line(
                "打开剪贴板历史",
                controls()
                    .gap_3()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                    .child(buttons),
            ))
            .child(hint(if recording {
                "按 Esc 取消录制。已被系统或其他程序拦截的组合键可能无法录入。"
            } else if !active {
                "当前快捷键未注册成功，请换用其他组合键。"
            } else if cfg!(target_os = "macos") {
                "使用 Control、Option 或 Command 搭配其他按键。回车粘贴，Shift + 回车仅复制。"
            } else {
                "使用 Ctrl、Alt 或 Windows 键搭配其他按键。回车粘贴，Shift + 回车仅复制。"
            }))
            .child(section("文件同步  ·  仅本机"))
            .child(line("单次上传上限", sizes))
            .child(hint(
                "多选文件和文件夹按压缩前的总大小计算。图片仍限 20 MiB。",
            ))
            .child(section("列表显示  ·  修改后立即生效"))
            .child(line(
                "列表间距",
                controls()
                    .child(Self::action(
                        "compact",
                        "紧凑",
                        self.compact,
                        cx,
                        |s, _, cx| s.display(s.thumbnails, true, cx),
                    ))
                    .child(Self::action(
                        "normal",
                        "标准",
                        !self.compact,
                        cx,
                        |s, _, cx| s.display(s.thumbnails, false, cx),
                    )),
            ))
            .child(line(
                "最大预览行数",
                controls()
                    .child(self.resize_button(-1, cx))
                    .child(
                        div()
                            .w(px(44.))
                            .flex()
                            .justify_center()
                            .child(format!("{} 行", self.lines)),
                    )
                    .child(self.resize_button(1, cx)),
            ))
            .child(line(
                "图片缩略图",
                controls().child(Self::action(
                    "thumbs",
                    if self.thumbnails {
                        "已开启"
                    } else {
                        "已关闭"
                    },
                    self.thumbnails,
                    cx,
                    |s, _, cx| s.display(!s.thumbnails, s.compact, cx),
                )),
            ));
        #[cfg(target_os = "macos")]
        let body = body.when(!self.demo, |el| {
            let allowed = platform::paste_allowed();
            el.child(section("快捷键唤起后按回车")).child(line(
                if allowed {
                    "自动粘贴到原输入框"
                } else {
                    "当前仅复制，需要允许辅助功能"
                },
                if allowed {
                    controls().text_color(rgb(0x117968)).child("已允许")
                } else {
                    controls().child(Self::action(
                        "permission",
                        "开启自动粘贴",
                        true,
                        cx,
                        |_, _, cx| platform::request_paste(cx),
                    ))
                },
            ))
        });
        body
    }

    fn cleanup(&self, cx: &mut Context<Self>) -> Div {
        let draft = &self.manage.draft;
        let now = chrono::Utc::now();
        let n = self
            .rows
            .iter()
            .filter(|e| crate::organizer::candidate(draft, e, now))
            .count();
        let mut limits = controls();
        for limit in [1000, 2000, 3000, 5000, 10000, 50000] {
            limits = limits.child(Self::action(
                ("limit", limit),
                format!("{limit} 字"),
                draft.limit == limit,
                cx,
                move |s, _, _| s.manage.draft.limit = limit,
            ));
        }
        let mut days = controls();
        for d in [1, 7, 30] {
            days = days.child(Self::action(
                ("days", d as usize),
                format!("{d} 天"),
                draft.days == d,
                cx,
                move |s, _, _| s.manage.draft.days = d,
            ));
        }
        let sync = self.client.is_some();
        div()
                .child(section(if sync{"超长文字自动清理  ·  所有同步设备"}else{"超长文字自动清理  ·  仅本机"}))
                .child(line("自动清理",controls().child(Self::action("enabled",if draft.enabled{"已开启"}else{"已关闭"},draft.enabled,cx,
                    |s,_,_|s.manage.draft.enabled = !s.manage.draft.enabled))))
                .child(line("文字超过",limits))
                .child(line("未使用时间",days))
                .child(div().mt_2().text_size(px(12.)).line_height(px(19.)).text_color(rgb(0x627583))
                    .child(format!("按当前条件预计有 {n} 条，包含已有历史。每 10 分钟检查一次，跳过收藏、置顶、已分组和当前剪贴板。")))
            .child(hint("修改清理规则后需要保存，未保存的修改会在返回历史时放弃。"))
            .child(div().mt_3().flex().justify_end().child(Self::action("save","保存清理规则",*draft!=self.manage.data,cx,|s,_,cx|{
                if s.manage.draft!=s.manage.data{s.apply(Change::Save(s.manage.draft.clone()),cx);}
            })))
    }

    fn display(&mut self, thumbs: bool, compact: bool, cx: &mut Context<Self>) {
        if self
            .history
            .lock()
            .unwrap()
            .set_display(thumbs, compact)
            .is_ok()
        {
            self.thumbnails = thumbs;
            self.compact = compact;
            self.scroll.remeasure();
            if !self.visible.is_empty() {
                self.scroll.scroll_to_reveal_item(self.selected);
            }
            if !thumbs {
                self.release_images(cx);
            }
        } else {
            self.message = Some("保存显示设置失败，请重试");
        }
    }
}

impl Panel {
    fn server(&self, cx: &mut Context<Self>) -> Div {
        let form = self.prefs.server.as_ref().unwrap();
        let source = *cx.global::<Source>();
        let local = source == Source::Local;
        let busy = self.manage.saving;
        let mut body = div()
            .child(section(match self.client.as_ref() {
                Some(c) if c.uses_v2() => "ClipNeo  ·  同步协议 v2",
                Some(_) => "SyncClipboard  ·  兼容模式",
                None => "仅本机",
            }))
            .child(hint(match source {
                Source::Local => "演示或本地模式下不连接服务器，也不会修改账号。",
                Source::Original if self.client.is_some() => {
                    "当前沿用原版 SyncClipboard 配置。在这里保存独立账号不会改动原版。"
                }
                Source::Original => {
                    "未加载可用账号。可以直接填写服务器地址、用户名和密码，无需安装原版。"
                }
                Source::Custom => {
                    "当前使用 ClipNeo 独立账号。恢复原版配置会移除本机保存的独立账号。"
                }
                Source::Locked if cfg!(target_os = "macos") => "账号读取失败，已暂停同步。请检查本地配置文件权限或首次迁移的钥匙串授权，再重启 ClipNeo。",
                Source::Locked => "账号读取失败，已暂停同步。请检查本地配置文件权限或首次迁移的 Windows 凭据，再重启 ClipNeo。",
            }));
        for (index, (title, field)) in [
            ("服务器地址", &form.address),
            ("用户名", &form.user),
            ("密码", &form.password),
        ]
        .into_iter()
        .enumerate()
        {
            body = body.child(
                div()
                    .mt_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .text_size(px(14.))
                    .child(div().w(px(90.)).child(title))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(field)
                                .tab_index(index as isize)
                                .disabled(busy || local),
                        ),
                    ),
            );
        }
        body=body.child(hint("使用 HTTPS 地址，可包含端口和路径。测试当前连接可留空密码，保存独立账号需重新输入密码。"))
            .child(hint("账号和密码以明文保存在本机配置文件中，仅当前系统用户可读写。"))
            .child(section("切换服务器"))
            .child(hint("先验证登录、历史和实时连接，成功后才会保存并重启 ClipNeo。不同服务器或账号的历史和分组分开显示。"));
        if !local && source != Source::Locked {
            let mut buttons = controls().gap_2();
            if source == Source::Custom {
                buttons = buttons.child(Self::action(
                    "original",
                    "恢复原版并重启",
                    false,
                    cx,
                    |s, _, cx| s.connect(Action::Restore, cx),
                ));
            }
            body = body.child(
                div().mt_3().flex().justify_end().child(
                    buttons
                        .child(Self::action(
                            "test",
                            "测试连接",
                            false,
                            cx,
                            |s, _, cx| s.connect(Action::Test, cx),
                        ))
                        .child(Self::action(
                            "save-server",
                            "保存并重启 ClipNeo",
                            true,
                            cx,
                            |s, _, cx| s.connect(Action::Save, cx),
                        )),
                ),
            );
        }
        body
    }

    fn prepare(&self, action: Action, cx: &App) -> Result<(Api, Option<Account>), &'static str> {
        if action == Action::Restore {
            let api = Account::load()
                .and_then(Api::new)
                .map_err(|_| "找不到可用的原版配置，已保留当前账号")?;
            return Ok((api, None));
        }
        let f = self.prefs.server.as_ref().unwrap();
        let address = f.address.read(cx).value();
        let user = f.user.read(cx).value();
        let password = f.password.read(cx).value();
        // A blank password can check only the exact running endpoint. Never send
        // credentials from the saved account to an edited address.
        if password.is_empty()
            && action == Action::Test
            && let Some(client) = &self.client
        {
            let api = client.api();
            if address.trim().trim_end_matches('/') == api.base.as_str().trim_end_matches('/')
                && user.trim() == api.username
            {
                return Ok((api.clone(), None));
            }
        }
        let account = Account::manual(&address, &user, &password)
            .map_err(|_| "请填写服务器地址、有效用户名和密码")?;
        let api = Api::new(account.clone())
            .map_err(|_| "地址无效，请填写 HTTPS 地址，不要包含账号、参数或片段")?;
        Ok((api, Some(account)))
    }

    fn connect(&mut self, action: Action, cx: &mut Context<Self>) {
        let (api, account) = match self.prepare(action, cx) {
            Ok(pair) => pair,
            Err(message) => {
                self.manage.feedback = Some(message.into());
                return;
            }
        };
        self.manage.saving = true;
        self.manage.feedback = Some("正在检查登录、历史和实时连接…".into());
        let check = cx
            .background_executor()
            .spawn(async move { connection::check(api) });
        cx.spawn(async move |weak, cx| {
            let result = async {
                check.await?;
                if action == Action::Test {
                    return Ok(());
                }
                if weak.upgrade().is_none() {
                    return Err("面板已关闭，未保存");
                }
                connection::save(cx, account).await?;
                cx.update(|cx| cx.restart());
                Ok(())
            }
            .await;
            _ = weak.update(cx, |s, cx| {
                s.manage.saving = false;
                s.manage.feedback = Some(
                    match result {
                        Err(msg) => msg,
                        Ok(()) if action == Action::Test => "连接成功，历史读取和实时同步均可用",
                        Ok(()) => "已保存，正在重启 ClipNeo",
                    }
                    .into(),
                );
                cx.notify();
            });
        })
        .detach();
    }
}

impl Panel {
    fn import_page(&self, cx: &mut Context<Self>) -> Div {
        let destination = self.client.as_ref().map_or_else(
            || "仅导入本机文字和富文本。图片和文件需要先连接同步服务器。".to_string(),
            |c| {
                format!(
                    "确认后将上传到 {}，并同步给同一账号的其他设备。",
                    c.api().base.host_str().unwrap_or_default()
                )
            },
        );
        let mut body=div().child(section("从其他剪贴板导入"))
            .child(line("Ditto 或 SyncClipboard",controls().child(Self::action("pick-db","选择数据库…",false,cx,Self::choose_database))))
            .child(hint("请选择 Ditto.db 或 history.db。请保留原来的附件目录结构，只读扫描时不会上传内容。"))
            .child(hint(destination))
            .child(hint("保留原使用时间，重复记录会跳过。导入不会替换当前剪贴板，旧记录仍受自动清理规则影响。"));
        if let Some(plan) = &self.prefs.plan {
            body = body
                .child(section(plan.source()))
                .child(hint(plan.summary.to_string()));
            if !plan.rows.is_empty() {
                body = body.child(controls().mt_3().child(Self::action(
                    "apply-import",
                    format!("确认导入 {} 条", plan.rows.len()),
                    true,
                    cx,
                    Self::apply_import,
                )));
            }
        }
        body
    }
    fn choose_database(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.prefs.plan = None;
        self.prefs.choosing = true;
        self.manage.saving = true;
        #[cfg(target_os = "macos")]
        if let Some(p) = platform::native_panel(w) {
            p.setHidesOnDeactivate(false);
        }
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("预览导入".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            let selected = selection.await;
            _ = weak.update_in(cx, |s, w, cx| {
                s.prefs.choosing = false;
                #[cfg(target_os = "macos")]
                if let Some(p) = platform::native_panel(w) {
                    p.setHidesOnDeactivate(!s.keep_open);
                }
                s.page_focus.focus(w, cx);
                s.manage.saving = false;
                cx.notify();
                match selected {
                    Ok(Ok(Some(mut paths))) => {
                        if let Some(path) = paths.pop() {
                            s.preview_database(path, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => s.manage.feedback = Some("无法打开文件选择器".into()),
                }
            });
        })
        .detach();
    }
    fn preview_database(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let local = self.client.is_none();
        let known = self
            .rows
            .iter()
            .map(|e| {
                if local {
                    clipneo_core::Profile::text(e.text()).id()
                } else {
                    e.key.clone()
                }
            })
            .collect();
        self.manage.saving = true;
        self.manage.feedback = Some("正在只读扫描历史和附件…".into());
        let task = cx.background_executor().spawn(async move {
            let mut plan = clipneo_core::import::Plan::open(&path, known)?;
            if local {
                plan.rows.retain(|(_, key)| key.starts_with("Text-"));
                plan.summary.invalid += plan.summary.ready - plan.rows.len();
                plan.summary.ready = plan.rows.len();
            }
            Ok::<_, anyhow::Error>(plan)
        });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            _ = weak.update(cx, |s, cx| {
                s.manage.saving = false;
                s.manage.feedback = Some(match result {
                    Ok(plan) => {
                        s.prefs.plan = Some(plan);
                        "扫描完成，尚未写入".into()
                    }
                    Err(e) => {
                        if e.is::<rusqlite::Error>() || e.is::<std::io::Error>() {
                            "无法读取数据库，请检查文件和权限".into()
                        } else {
                            e.to_string()
                        }
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }
    fn apply_import(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self
            .client
            .as_ref()
            .is_some_and(|c| c.status() != "实时同步")
        {
            self.manage.feedback = Some("请等同步连接恢复后再导入".into());
            return;
        }
        let Some(plan) = self.prefs.plan.take() else {
            return;
        };
        let history = self.history.clone();
        let client = self.client.clone();
        self.manage.saving = true;
        self.manage.feedback = Some("正在导入历史，请勿退出 ClipNeo…".into());
        let task = cx.background_executor().spawn(async move {
            let result = crate::sync::import::apply(plan, history.clone(), client);
            let view = history.lock().unwrap().snapshot();
            (result, view)
        });
        cx.spawn(async move |weak, cx| {
            let (result, view) = task.await;
            _ = weak.update(cx, |s, cx| {
                s.manage.saving = false;
                if let Ok(view) = view {
                    s.refresh(view, cx);
                }
                s.manage.feedback = Some(match result {
                    Ok(n) => format!("已导入 {n} 条，当前剪贴板未改变"),
                    Err(_) => "导入中断，请检查连接和附件。已写入的记录会保留".into(),
                });
                cx.notify();
            });
        })
        .detach();
    }
}
