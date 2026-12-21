//! Windows 系统托盘：图标 + 菜单 + 手写 Win32 消息泵。
//!
//! 不引入 tao/winit：`tray-icon` / `muda` 只要求主线程上有一个消息循环，
//! 这里直接用 `GetMessageW` / `DispatchMessageW`。

use crate::icon;
use muda::accelerator::Accelerator;
use muda::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, TranslateMessage, MSG,
};

/// 托盘菜单能发出的命令（由后台控制循环执行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Reload,
    OpenConfig,
    OpenLog,
    Quit,
}

pub struct Tray {
    /// 持有即保持托盘图标存活；同时保活内部菜单。
    _icon: TrayIcon,
    ids: Vec<(MenuId, Command)>,
    tx: UnboundedSender<Command>,
}

impl Tray {
    /// 必须在主线程调用（`tray-icon` 内部是 `Rc`，非 `Send`）。
    pub fn new(status_text: &str, tx: UnboundedSender<Command>) -> Result<Self, String> {
        let status = MenuItem::with_id("status", status_text, false, None::<Accelerator>);
        let sep1 = PredefinedMenuItem::separator();
        let open_cfg = MenuItem::with_id("open-config", "打开配置文件", true, None::<Accelerator>);
        let reload = MenuItem::with_id("reload", "重载配置", true, None::<Accelerator>);
        let open_log = MenuItem::with_id("open-log", "显示日志文件位置", true, None::<Accelerator>);
        let sep2 = PredefinedMenuItem::separator();
        let quit = MenuItem::with_id("quit", "退出", true, None::<Accelerator>);

        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &sep1,
            &open_cfg,
            &reload,
            &open_log,
            &sep2,
            &quit,
        ])
        .map_err(|e| format!("构建托盘菜单失败: {e}"))?;

        let ids = vec![
            (open_cfg.id().clone(), Command::OpenConfig),
            (reload.id().clone(), Command::Reload),
            (open_log.id().clone(), Command::OpenLog),
            (quit.id().clone(), Command::Quit),
        ];

        let decoded = icon::load_builtin()?;
        let tray_icon = Icon::from_rgba(decoded.rgba, decoded.width, decoded.height)
            .map_err(|e| format!("托盘图标无效: {e}"))?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(status_text)
            .with_icon(tray_icon)
            .build()
            .map_err(|e| format!("创建托盘图标失败: {e}"))?;

        Ok(Self {
            _icon: tray,
            ids,
            tx,
        })
    }

    /// 主线程消息循环，阻塞直到收到 `WM_QUIT`（由退出流程 `PostThreadMessageW` 投递）。
    pub fn pump(&self) {
        let mut msg = MSG::default();
        loop {
            // SAFETY: 标准 Win32 消息循环；主线程消息队列由首次调用 GetMessageW 创建。
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                // 0 = WM_QUIT，-1 = 错误
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            self.drain_events();
        }
    }

    fn drain_events(&self) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            self.on_menu(event.id());
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            // 托盘图标左键双击 = 打开配置文件；其余事件忽略
            if let TrayIconEvent::DoubleClick { button, .. } = event {
                if matches!(button, tray_icon::MouseButton::Left) {
                    let _ = self.tx.send(Command::OpenConfig);
                }
            }
        }
    }

    fn on_menu(&self, id: &MenuId) {
        for (mid, cmd) in &self.ids {
            if mid == id {
                let _ = self.tx.send(*cmd);
                return;
            }
        }
    }
}
