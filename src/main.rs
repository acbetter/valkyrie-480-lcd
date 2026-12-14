#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod daemon;
mod engine;
mod ipc;
mod media;
mod protocol;
mod renderer;
mod sensors;
mod ui;
mod usb;

use crate::config::AppConfig;
use crate::daemon::{focus_or_spawn_gui, run_daemon, GUI_WINDOW_TITLE};
use crate::engine::DisplayEngine;
use crate::ipc::IpcClient;
use crate::ui::ValkyrieGuiApp;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

struct NamedMutexGuard(HANDLE);

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn acquire_mutex(name: &str) -> Option<NamedMutexGuard> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(NamedMutexGuard(handle))
    }
}

fn run_cli_probe(seconds: u64) {
    println!("=== Valkyrie 480x480 实机探针模式 ({seconds}s, 无 OpenGL) ===");
    let cfg = AppConfig::load();
    let engine = DisplayEngine::start(cfg, false);
    for i in 0..seconds {
        std::thread::sleep(Duration::from_secs(1));
        let st = engine.device_status();
        let m = engine.metrics();
        println!(
            "[{:>2}s] USB={:?} frames={} hb={} ms={:.1} fps={:.1} err={:?} | CPU={:?}°C ({}) {:.0}% {}MHz {:?}W | GPU={:?}°C {:?}% {:?}W",
            i + 1,
            st.state,
            st.frames_sent,
            st.heartbeats_sent,
            st.last_frame_ms,
            st.actual_fps,
            st.last_error,
            m.cpu_temp_c,
            m.cpu_temp_source,
            m.cpu_load_pct,
            m.cpu_clock_mhz,
            m.cpu_power_w,
            m.gpu_temp_c,
            m.gpu_load_pct,
            m.gpu_power_w,
        );
    }
}

fn run_gui_client() -> eframe::Result<()> {
    let Some(_gui_guard) = acquire_mutex("Global\\Valkyrie480RustDriver_GuiWindow") else {
        // Another settings window is already open; bring it to front and exit.
        focus_or_spawn_gui();
        return Ok(());
    };

    // Wait briefly if daemon is still binding IPC on cold start
    for _ in 0..20 {
        if IpcClient::ping() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !IpcClient::ping() {
        tracing::warn!("后台守护进程未运行，关闭设置窗口");
        return Ok(());
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(GUI_WINDOW_TITLE)
            .with_inner_size([920.0, 680.0])
            .with_min_inner_size([780.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        GUI_WINDOW_TITLE,
        native_options,
        Box::new(|cc| Ok(Box::new(ValkyrieGuiApp::new(cc)))),
    )
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args: Vec<String> = std::env::args().collect();

    // 1. CLI diagnostic probe mode
    if args.iter().any(|a| a == "--probe") {
        let secs = args
            .windows(2)
            .find(|w| w[0] == "--probe")
            .and_then(|w| w[1].parse::<u64>().ok())
            .unwrap_or(5);
        run_cli_probe(secs);
        return Ok(());
    }

    // 2. On-demand GUI client process (exits completely when closed -> 0 OpenGL/GPU RAM retained)
    if args.iter().any(|a| a == "--gui") {
        return run_gui_client();
    }

    // 3. Resident ultra-light daemon mode (zero OpenGL, pure Win32 tray loop)
    let minimized = args.iter().any(|a| a == "--minimized" || a == "--daemon");
    let wait_takeover = args.iter().any(|a| a == "--wait-takeover");
    let daemon_guard = if wait_takeover {
        let mut acquired = None;
        for _ in 0..60 {
            if let Some(g) = acquire_mutex("Global\\Valkyrie480RustDriver_Daemon") {
                acquired = Some(g);
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        acquired
    } else {
        acquire_mutex("Global\\Valkyrie480RustDriver_Daemon")
    };

    let Some(_daemon_guard) = daemon_guard else {
        // Daemon already running: if user double-clicked the exe, open/focus the settings window!
        if !minimized {
            focus_or_spawn_gui();
        }
        return Ok(());
    };

    let cfg = AppConfig::load();
    let open_gui = !minimized && !cfg.start_minimized;
    if let Err(e) = run_daemon(open_gui) {
        tracing::error!("守护进程运行失败: {e:#}");
    }
    Ok(())
}
