//! Ultra-lightweight resident daemon (ZERO OpenGL, ZERO egui, ZERO CJK font).
//!
//! Runs a pure Win32 `GetMessageW` tray loop + `DisplayEngine` + local IPC server.
//! Clicking the tray icon spawns `valkyrie-480.exe --gui` on demand; closing the settings
//! window terminates that child process and frees 100% of GPU/OpenGL/font memory immediately.

use crate::autostart;
use crate::config::AppConfig;
use crate::engine::DisplayEngine;
use crate::ipc::IpcServer;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetMessageW, PostThreadMessageW, SetForegroundWindow,
    ShowWindow, TranslateMessage, MSG, SW_RESTORE, WM_APP, WM_QUIT,
};

pub const GUI_WINDOW_TITLE: &str = "Valkyrie 480x480 Rust 驱动";
const WM_APP_SYNC_AUTOSTART: u32 = WM_APP + 1;

pub fn focus_or_spawn_gui() {
    // If settings window already exists, bring it to front instead of spawning a second one.
    unsafe {
        let title: Vec<u16> = GUI_WINDOW_TITLE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
                return;
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg("--gui").spawn();
    }
}

pub fn run_daemon(open_gui_on_start: bool) -> anyhow::Result<()> {
    // If launched elevated while a legacy HKCU\Run entry exists, upgrade to a highest-privilege
    // Scheduled Task so future logins run elevated with zero UAC prompt.
    autostart::upgrade_to_elevated_if_needed();

    let mut cfg = AppConfig::load();
    cfg.auto_start = autostart::is_enabled();
    let engine = Arc::new(DisplayEngine::start(cfg, false));
    let main_tid = unsafe { GetCurrentThreadId() };
    let stop = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, shutdown_rx) = crossbeam_channel::bounded::<()>(1);

    let post_quit = {
        let stop_c = Arc::clone(&stop);
        let tx = shutdown_tx.clone();
        Arc::new(move || {
            if !stop_c.swap(true, Ordering::SeqCst) {
                let _ = tx.try_send(());
                // Spawn a tiny helper to ensure WM_QUIT reaches GetMessageW even if a
                // native Win32 tray context menu modal loop was just closing.
                thread::spawn(move || {
                    for _ in 0..5 {
                        unsafe {
                            let _ = PostThreadMessageW(main_tid, WM_QUIT, WPARAM(0), LPARAM(0));
                        }
                        thread::sleep(Duration::from_millis(60));
                    }
                    // Hard safety net: never hang forever on a stuck kernel/USB driver call
                    thread::sleep(Duration::from_secs(2));
                    std::process::exit(0);
                });
            }
        })
    };

    let sync_autostart = Arc::new(move |enabled: bool| unsafe {
        let _ = PostThreadMessageW(
            main_tid,
            WM_APP_SYNC_AUTOSTART,
            WPARAM(usize::from(enabled)),
            LPARAM(0),
        );
    });

    let _ipc = IpcServer::start(
        Arc::clone(&engine),
        post_quit.clone(),
        sync_autostart.clone(),
    )?;

    // Build native Windows system tray icon on this Win32 message-loop thread
    let elevated = autostart::is_elevated();
    let autostart_on = autostart::is_enabled();

    let menu = Menu::new();
    let item_show = MenuItem::new("打开设置界面", true, None);
    let item_toggle = MenuItem::new("开关屏幕显示", true, None);
    let item_reconnect = MenuItem::new("重新连接水冷屏", true, None);
    let item_autostart = CheckMenuItem::new(
        if elevated {
            "开机自启动 (最高权限)"
        } else {
            "开机自启动"
        },
        true,
        autostart_on,
        None,
    );
    let item_elevate = if elevated {
        MenuItem::new("✓ 已以管理员身份运行", false, None)
    } else {
        MenuItem::new("以管理员身份重启 (读取CPU温度)", true, None)
    };
    let item_quit = MenuItem::new("退出驱动", true, None);

    let id_show = item_show.id().clone();
    let id_toggle = item_toggle.id().clone();
    let id_reconnect = item_reconnect.id().clone();
    let id_autostart = item_autostart.id().clone();
    let id_elevate = item_elevate.id().clone();
    let id_quit = item_quit.id().clone();

    let _ = menu.append(&item_show);
    let _ = menu.append(&item_toggle);
    let _ = menu.append(&item_reconnect);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&item_autostart);
    let _ = menu.append(&item_elevate);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&item_quit);

    let tooltip = if elevated {
        "Valkyrie 480x480 极简驱动 [管理员] (左键打开设置)"
    } else {
        "Valkyrie 480x480 极简驱动 (左键打开设置)"
    };

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(tooltip)
        .with_icon(make_tray_icon())
        .build();

    // Blocking event dispatcher thread (0% CPU while idle, wakes immediately on shutdown_rx)
    let engine_ev = Arc::downgrade(&engine);
    let quit_ev = Arc::clone(&post_quit);
    let sync_auto_ev = Arc::clone(&sync_autostart);
    let stop_ev = Arc::clone(&stop);
    let ev_thread = thread::Builder::new()
        .name("vk-tray-dispatch".to_string())
        .spawn(move || {
            let tray_rx = TrayIconEvent::receiver();
            let menu_rx = MenuEvent::receiver();
            while !stop_ev.load(Ordering::Relaxed) {
                crossbeam_channel::select! {
                    recv(shutdown_rx) -> _ => break,
                    recv(tray_rx) -> msg => {
                        if let Ok(ev) = msg {
                            match ev {
                                TrayIconEvent::Click {
                                    button: MouseButton::Left,
                                    button_state: MouseButtonState::Up,
                                    ..
                                }
                                | TrayIconEvent::DoubleClick {
                                    button: MouseButton::Left,
                                    ..
                                } => focus_or_spawn_gui(),
                                _ => {}
                            }
                        } else {
                            break;
                        }
                    }
                    recv(menu_rx) -> msg => {
                        if let Ok(ev) = msg {
                            if ev.id == id_show {
                                focus_or_spawn_gui();
                            } else if ev.id == id_toggle {
                                if let Some(eng) = engine_ev.upgrade() {
                                    let mut c = eng.config.read().clone();
                                    c.display_enabled = !c.display_enabled;
                                    eng.update_config(c);
                                }
                            } else if ev.id == id_reconnect {
                                if let Some(eng) = engine_ev.upgrade() {
                                    eng.usb.request_reconnect();
                                }
                            } else if ev.id == id_autostart {
                                let next = !autostart::is_enabled();
                                match autostart::set_enabled(next) {
                                    Ok(msg) => tracing::info!("{msg}"),
                                    Err(e) => tracing::warn!("切换开机自启失败: {e:#}"),
                                }
                                let now_on = autostart::is_enabled();
                                sync_auto_ev(now_on);
                                if let Some(eng) = engine_ev.upgrade() {
                                    let mut c = eng.config.read().clone();
                                    c.auto_start = now_on;
                                    eng.update_config(c);
                                }
                            } else if ev.id == id_elevate && !elevated {
                                if autostart::spawn_self_elevated("--wait-takeover --minimized") {
                                    quit_ev();
                                    break;
                                }
                            } else if ev.id == id_quit {
                                quit_ev();
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        })
        .ok();

    if open_gui_on_start {
        focus_or_spawn_gui();
    }

    // Trim any startup cold pages so resident working set stays minimal (~10 MB)
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }

    // Pure blocking Win32 message loop for the tray icon (0.00% CPU when idle)
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_APP_SYNC_AUTOSTART {
                item_autostart.set_checked(msg.wParam.0 != 0);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    stop.store(true, Ordering::SeqCst);
    let _ = shutdown_tx.try_send(());
    if let Some(h) = ev_thread {
        let _ = h.join();
    }
    drop(_tray);
    drop(_ipc);
    drop(engine);
    Ok(())
}

fn make_tray_icon() -> Icon {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let border = x < 4 || x >= size - 4 || y < 4 || y >= size - 4;
            let outer_corner = (x < 2 || x >= size - 2) && (y < 2 || y >= size - 2);
            if outer_corner {
                continue;
            }
            if border {
                rgba[idx..idx + 4].copy_from_slice(&[0, 224, 210, 255]);
            } else if x >= 9 && x <= 22 && y >= 11 && y <= 20 && ((x + y) % 3 != 0) {
                rgba[idx..idx + 4].copy_from_slice(&[255, 178, 36, 255]);
            } else {
                rgba[idx..idx + 4].copy_from_slice(&[14, 20, 28, 255]);
            }
        }
    }
    Icon::from_rgba(rgba, size as u32, size as u32).expect("build tray icon")
}
