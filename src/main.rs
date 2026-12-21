//! ds-proxy-rs 入口：参数解析、单实例、托盘主循环、tokio 运行时与退出编排。
//!
//! 线程模型：
//! - 主线程：托盘图标 + Win32 消息泵（`tray-icon` 要求主线程有消息循环）。
//! - tokio 运行时（多线程）：HTTP 代理服务 + 控制循环（重载配置、打开文件、退出）。
//!
//! 退出路径：托盘「退出」→ 控制循环取消 `CancellationToken` → 等待 server task
//! 结束（最多 3s）→ `PostThreadMessageW(WM_QUIT)` 唤醒主线程消息泵 → 主线程
//! 等待控制循环收尾 → 关闭运行时 → 进程退出。

#![windows_subsystem = "windows"]

use ds_proxy_rs::{config, logging, proxy, tray};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW, PostThreadMessageW};

struct Args {
    headless: bool,
    config: Option<PathBuf>,
}

struct ServerHandle {
    token: CancellationToken,
    task: JoinHandle<()>,
    addr: SocketAddr,
}

fn parse_args() -> Args {
    let mut args = Args {
        headless: false,
        config: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--headless" {
            args.headless = true;
        } else if arg == "--config" {
            args.config = it.next().map(PathBuf::from);
        } else if let Some(rest) = arg.strip_prefix("--config=") {
            args.config = Some(PathBuf::from(rest));
        }
    }
    args
}

fn main() {
    let args = parse_args();
    if args.headless {
        attach_parent_console();
    }

    let cfg_path = args
        .config
        .clone()
        .unwrap_or_else(config::default_config_path);

    let cfg = match config::load_or_create(&cfg_path) {
        Ok(c) => c,
        Err(e) => die(
            &args,
            &format!("ds-proxy-rs 启动失败：\n{e}\n\n配置文件：{}", cfg_path.display()),
        ),
    };

    if !args.headless {
        if let Err(e) = acquire_single_instance() {
            message_box(&e);
            std::process::exit(0);
        }
    }

    if args.headless {
        logging::init_console(&cfg.log);
    } else if let Err(e) = logging::init_file(&cfg) {
        die(&args, &format!("日志初始化失败：\n{e}"));
    }

    let addr = match cfg.listen_addr() {
        Ok(a) => a,
        Err(e) => die(&args, &e),
    };
    let display = format!(
        "{}:{} -> {}",
        addr.ip(),
        addr.port(),
        cfg.upstream_trimmed()
    );

    let runtime = match proxy::Runtime::build(cfg.clone()) {
        Ok(r) => r,
        Err(e) => die(&args, &format!("代理初始化失败：\n{e}")),
    };
    let shared = runtime.shared();

    let tokio_rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cfg.runtime.worker_threads)
        .thread_name("ds-proxy")
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => die(&args, &format!("创建异步运行时失败：\n{e}")),
    };

    // 首次绑定：失败直接退出（端口被占用是最常见原因）
    let server = match tokio_rt.block_on(start_server(shared.clone(), addr)) {
        Ok(s) => s,
        Err(e) => die(
            &args,
            &format!("无法监听 {addr}：\n{e}\n\n端口可能已被占用，检查 config.json 的 listen 配置。"),
        ),
    };

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<tray::Command>();
    let main_tid = unsafe { GetCurrentThreadId() };
    let ctl_tx = tx.clone();
    let ctl_shared = shared.clone();
    let ctl_cfg = cfg_path.clone();

    if args.headless {
        let handle = tokio_rt.spawn(control_loop(
            ctl_shared, ctl_cfg, server, rx, main_tid, true,
        ));
        tracing::info!(%addr, upstream = %cfg.upstream_trimmed(), "ds-proxy-rs started (headless)");
        let _ = tokio_rt.block_on(async { tokio::signal::ctrl_c().await });
        let _ = ctl_tx.send(tray::Command::Quit);
        let _ = tokio_rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
        });
        tracing::info!("ds-proxy-rs stopped");
        return;
    }

    // 托盘模式：图标必须在主线程创建
    let tray_icon = match tray::Tray::new(&format!("ds-proxy-rs  |  {display}"), tx.clone()) {
        Ok(t) => t,
        Err(e) => die(&args, &format!("托盘初始化失败：\n{e}")),
    };

    let handle = tokio_rt.spawn(control_loop(
        ctl_shared, ctl_cfg, server, rx, main_tid, false,
    ));
    tracing::info!(%addr, upstream = %cfg.upstream_trimmed(), config = %cfg_path.display(), "ds-proxy-rs started");

    // 阻塞在当前线程，直到「退出」触发 WM_QUIT
    tray_icon.pump();

    let _ = tokio_rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    });
    tracing::info!("ds-proxy-rs exited");
    drop(tray_icon);
    tokio_rt.shutdown_timeout(Duration::from_secs(2));
}

async fn start_server(shared: proxy::Shared, addr: SocketAddr) -> std::io::Result<ServerHandle> {
    let listener = TcpListener::bind(addr).await?;
    let token = CancellationToken::new();
    let tok = token.clone();
    let task = tokio::spawn(proxy::serve(shared, listener, tok));
    Ok(ServerHandle { token, task, addr })
}

async fn stop_server(server: ServerHandle) {
    server.token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), server.task).await;
}

/// 后台控制循环：按顺序处理托盘命令，退出时负责停服务并唤醒主线程。
async fn control_loop(
    shared: proxy::Shared,
    cfg_path: PathBuf,
    mut server: ServerHandle,
    mut rx: UnboundedReceiver<tray::Command>,
    main_tid: u32,
    headless: bool,
) {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            tray::Command::Reload => reload(&shared, &cfg_path, &mut server).await,
            tray::Command::OpenConfig => open_with_default(&cfg_path),
            tray::Command::OpenLog => show_log_location(&shared),
            tray::Command::Quit => break,
        }
    }

    tracing::info!("正在关闭 HTTP 服务…");
    stop_server(server).await;
    if !headless {
        // SAFETY: 主线程的消息循环就在 GetMessageW 上等待。
        unsafe {
            let _ = PostThreadMessageW(main_tid, windows::Win32::UI::WindowsAndMessaging::WM_QUIT, Default::default(), Default::default());
        }
    }
}

async fn reload(shared: &proxy::Shared, cfg_path: &Path, server: &mut ServerHandle) {
    let loaded = config::load(cfg_path).and_then(|cfg| {
        let addr = cfg.listen_addr()?;
        let runtime = proxy::Runtime::build(cfg)?;
        Ok((addr, runtime))
    });

    let (new_addr, new_rt) = match loaded {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "配置重载失败，保留原配置");
            message_box(&format!("配置重载失败，已保留原配置继续运行：\n\n{e}"));
            return;
        }
    };

    let old_addr = server.addr;
    if new_addr == old_addr {
        shared.store(std::sync::Arc::new(new_rt));
        tracing::info!("配置已重载（监听地址未变）");
        return;
    }

    // 先绑定新地址，成功后再替换并停旧服务；失败则完全回滚
    match start_server(shared.clone(), new_addr).await {
        Ok(new_server) => {
            shared.store(std::sync::Arc::new(new_rt));
            let old = std::mem::replace(server, new_server);
            stop_server(old).await;
            tracing::info!(old = %old_addr, new = %new_addr, "配置已重载，监听地址已切换");
        }
        Err(e) => {
            tracing::warn!(addr = %new_addr, error = %e, "新监听地址绑定失败，保留原配置");
            message_box(&format!(
                "新监听地址 {new_addr} 绑定失败，已保留原配置：\n\n{e}"
            ));
        }
    }
}

fn show_log_location(shared: &proxy::Shared) {
    let path = shared.load().cfg.log_file_path();
    let msg = if path.exists() {
        format!("日志文件位置：\n{}", path.display())
    } else {
        format!("日志文件位置：\n{}\n\n（日志文件尚未创建）", path.display())
    };
    message_box(&msg);
}

fn open_with_default(path: &Path) {
    if !path.exists() {
        message_box(&format!("文件不存在：\n{}", path.display()));
        return;
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("cmd")
        .arg("/C")
        .arg("start")
        .arg("")
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn acquire_single_instance() -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};

    // SAFETY: 标准命名互斥量；进程退出时句柄自动释放。
    let handle = unsafe {
        CreateMutexW(None, false, w!("Local\\ds-proxy-rs-single-instance"))
            .map_err(|e| format!("创建单实例互斥量失败: {e}"))?
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err("ds-proxy-rs 已经在运行了（托盘区有图标）。".to_string());
    }
    // HANDLE 是 Copy 包装、没有 Drop，不调用 CloseHandle 就会保持到进程结束
    let _ = handle;
    Ok(())
}

fn message_box(msg: &str) {
    use windows::core::PCWSTR;
    let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = "ds-proxy-rs"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: 两个 UTF-16 缓冲区均以 NUL 结尾。
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn die(args: &Args, msg: &str) -> ! {
    if args.headless {
        eprintln!("{msg}");
    } else {
        message_box(msg);
    }
    std::process::exit(1);
}

fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: 仅把当前进程附着到父控制台，用于 --headless 调试输出。
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
