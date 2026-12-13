use anyhow::{anyhow, Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use quota_core::AppConfig;
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::assets::APP_ICON_PNG;
use crate::state::{HostCommand, Preference, QuotaStore};
use crate::win32::ScreenRect;

pub struct TrayHost {
    pub tray: TrayIcon,
    pub menu: Menu,
    item_pill: CheckMenuItem,
    item_pill_tps: CheckMenuItem,
    item_pill_hover: CheckMenuItem,
    item_web: CheckMenuItem,
    item_open_web: MenuItem,
    item_theme: MenuItem,
    hotkey_manager: Option<GlobalHotKeyManager>,
    active_hotkey: Option<HotKey>,
}

impl TrayHost {
    pub fn install(config: &AppConfig, tx: UnboundedSender<HostCommand>) -> Result<Self> {
        let icon = load_tray_icon()?;

        let item_popover = MenuItem::with_id("popover", "打开 / 收起快查弹窗", true, None);
        let item_pill =
            CheckMenuItem::with_id("pill", "显示悬浮胶囊", true, config.desktop.show_pill, None);
        let item_pill_tps = CheckMenuItem::with_id(
            "pill-tps",
            "胶囊显示额度 + TPS / 倒计时",
            true,
            config.desktop.pill_mode == "quota-tps",
            None,
        );
        let item_pill_hover = CheckMenuItem::with_id(
            "pill-hover",
            "悬浮胶囊自动弹出快查",
            true,
            config.desktop.pill_hover_popover,
            None,
        );
        let item_theme =
            MenuItem::with_id("theme", theme_menu_label(&config.desktop.theme), true, None);
        let item_refresh = MenuItem::with_id("refresh", "立即刷新本地日志", true, None);
        let item_web = CheckMenuItem::with_id(
            "web",
            "启用本地只读 WebUI (127.0.0.1)",
            !config.web_server.enabled,
            config.web_server.enabled,
            None,
        );
        let item_open_web = MenuItem::with_id("open-web", "在浏览器打开完整复盘大盘", false, None);
        let sep = PredefinedMenuItem::separator();
        let item_quit = MenuItem::with_id("quit", "退出 AI Quota (GPUI)", true, None);

        let menu = Menu::new();
        menu.append_items(&[
            &item_popover,
            &item_pill,
            &item_pill_tps,
            &item_pill_hover,
            &item_theme,
            &item_refresh,
            &item_web,
            &item_open_web,
            &sep,
            &item_quit,
        ])?;

        let tx_tray = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                let anchor = ScreenRect {
                    x: rect.position.x.round() as i32,
                    y: rect.position.y.round() as i32,
                    width: rect.size.width as i32,
                    height: rect.size.height as i32,
                };
                let _ = tx_tray.send(HostCommand::TogglePopover {
                    anchor: Some(anchor),
                    toggle: true,
                    activate: true,
                });
            }
        }));

        let tx_menu = tx.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let id = event.id().0.as_str();
            crate::log_info(&format!("menu event id={id}"));
            let cmd = match id {
                "popover" => HostCommand::TogglePopover {
                    anchor: None,
                    toggle: true,
                    activate: true,
                },
                "pill" => HostCommand::ChangePreference(Preference::ToggleShowPill),
                "pill-tps" => HostCommand::ChangePreference(Preference::TogglePillMode),
                "pill-hover" => HostCommand::ChangePreference(Preference::TogglePillHoverPopover),
                "theme" => HostCommand::ChangePreference(Preference::CycleTheme),
                "refresh" => HostCommand::ForceRefresh,
                "web" => HostCommand::ToggleWebServer,
                "open-web" => HostCommand::OpenWebUi,
                "quit" => HostCommand::Quit,
                _ => return,
            };
            let _ = tx_menu.send(cmd);
        })));

        let tx_hk = tx;
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                let _ = tx_hk.send(HostCommand::TogglePopover {
                    anchor: None,
                    toggle: true,
                    activate: true,
                });
            }
        }));

        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("AI Quota (GPUI) · 正在读取本地日志…")
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .build()
            .context("创建系统托盘图标失败")?;

        let hotkey_manager = GlobalHotKeyManager::new().ok();
        let mut host = Self {
            tray,
            menu,
            item_pill,
            item_pill_tps,
            item_pill_hover,
            item_web,
            item_open_web,
            item_theme,
            hotkey_manager,
            active_hotkey: None,
        };
        if let Err(error) = host.sync_hotkey(&config.desktop.global_hotkey) {
            crate::log_error(&format!("初始化热键失败: {error:#}"));
        }
        Ok(host)
    }

    pub fn sync_menu(&self, store: &QuotaStore) {
        let config = &store.config;
        let web = &store.web_status;
        self.item_pill.set_checked(config.desktop.show_pill);
        self.item_pill_tps
            .set_checked(config.desktop.pill_mode == "quota-tps");
        self.item_pill_hover
            .set_checked(config.desktop.pill_hover_popover);
        self.item_theme
            .set_text(theme_menu_label(&config.desktop.theme));
        self.item_web.set_enabled(store.web_pending == 0);
        self.item_web.set_checked(web.running);
        self.item_open_web
            .set_enabled(store.web_pending == 0 && web.running && web.url.is_some());
        if let Some(url) = &web.url {
            self.item_open_web
                .set_text(format!("在浏览器打开复盘大盘 ({url})"));
        } else {
            self.item_open_web.set_text("在浏览器打开完整复盘大盘");
        }
    }

    pub fn set_tooltip(&self, tooltip: &str) {
        let _ = self.tray.set_tooltip(Some(tooltip));
    }

    pub fn sync_hotkey(&mut self, raw: &str) -> Result<()> {
        let Some(manager) = &self.hotkey_manager else {
            return Ok(());
        };
        let desired = match raw.trim() {
            "" => None,
            spec => Some(
                spec.parse::<HotKey>()
                    .map_err(|_| anyhow!("全局热键格式无效: {spec}"))?,
            ),
        };
        if self.active_hotkey == desired {
            return Ok(());
        }
        if let Some(prev) = self.active_hotkey.take() {
            let _ = manager.unregister(prev);
        }
        if let Some(next) = desired {
            manager.register(next).context("全局热键注册失败")?;
            self.active_hotkey = Some(next);
        }
        Ok(())
    }

    pub fn popup_context_menu_for_hwnd(&self, hwnd: isize) {
        #[cfg(target_os = "windows")]
        {
            crate::win32::release_capture();
            // SAFETY: hwnd is a valid top-level Win32 window created by GPUI.
            let selected = unsafe { self.menu.show_context_menu_for_hwnd(hwnd, None) };
            crate::log_info(&format!("pill context menu finished selected={selected}"));
            crate::win32::post_null_message(hwnd);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = hwnd;
    }
}

fn theme_menu_label(theme: &str) -> &'static str {
    match theme.trim().to_ascii_lowercase().as_str() {
        "dark" => "切换主题（当前：深色）",
        "light" => "切换主题（当前：浅色）",
        _ => "切换主题（当前：跟随系统）",
    }
}

fn load_tray_icon() -> Result<Icon> {
    let img = image::load_from_memory(APP_ICON_PNG)
        .context("解码内嵌托盘图标失败")?
        .to_rgba8();
    let (width, height) = img.dimensions();
    Icon::from_rgba(img.into_raw(), width, height).context("构建系统托盘图标失败")
}
