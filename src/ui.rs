//! On-demand egui settings & live-preview client (`valkyrie-480.exe --gui`).
//!
//! Connects to the resident zero-OpenGL daemon over loopback IPC.
//! Closing this window exits the GUI process completely so 100% of OpenGL/GPU/font
//! memory is returned to Windows immediately while the ~10MB daemon keeps driving the LCD.

use crate::autostart;
use crate::config::{AppConfig, FillMode, MascotMode, MascotPosition, Rotation, ThemeMode};
use crate::ipc::{ConnectionStateDto, IpcClient, StatusSnapshot};
use crate::protocol::{SCREEN_HEIGHT, SCREEN_WIDTH};
use eframe::egui;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

struct SharedPollState {
    snapshot: Option<StatusSnapshot>,
    preview_id: u64,
    preview_rgb: Option<Vec<u8>>,
    daemon_lost: bool,
}

pub struct ValkyrieGuiApp {
    cfg: AppConfig,
    shared: Arc<Mutex<SharedPollState>>,
    stop_poll: Arc<AtomicBool>,
    poll_thread: Option<JoinHandle<()>>,
    preview_tex: Option<egui::TextureHandle>,
    uploaded_preview_id: u64,
    status_toast: Option<String>,
}

impl ValkyrieGuiApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_chinese_fonts(&cc.egui_ctx);
        apply_dark_theme(&cc.egui_ctx);

        let mut cfg = IpcClient::get_config().unwrap_or_else(|_| AppConfig::load());
        cfg.auto_start = autostart::is_enabled();

        let shared = Arc::new(Mutex::new(SharedPollState {
            snapshot: None,
            preview_id: 0,
            preview_rgb: None,
            daemon_lost: false,
        }));
        let stop_poll = Arc::new(AtomicBool::new(false));

        let shared_c = Arc::clone(&shared);
        let stop_c = Arc::clone(&stop_poll);
        let wake_ctx = cc.egui_ctx.clone();

        let poll_thread = thread::Builder::new()
            .name("vk-gui-ipc-poll".to_string())
            .spawn(move || {
                let mut last_pid = 0u64;
                let mut consecutive_failures = 0u32;

                while !stop_c.load(Ordering::Relaxed) {
                    match IpcClient::get_state(last_pid) {
                        Ok((snap, maybe_rgb)) => {
                            consecutive_failures = 0;
                            let animated = snap.media_animated;
                            if maybe_rgb.is_some() {
                                last_pid = snap.preview_id;
                            }
                            {
                                let mut g = shared_c.lock();
                                g.snapshot = Some(snap);
                                g.daemon_lost = false;
                                if let Some(rgb) = maybe_rgb {
                                    g.preview_id = last_pid;
                                    g.preview_rgb = Some(rgb);
                                }
                            }
                            wake_ctx.request_repaint();
                            let interval = if animated {
                                Duration::from_millis(66)
                            } else {
                                Duration::from_millis(450)
                            };
                            sleep_stop(&stop_c, interval);
                        }
                        Err(_) => {
                            consecutive_failures += 1;
                            if consecutive_failures >= 3 {
                                shared_c.lock().daemon_lost = true;
                                wake_ctx.request_repaint();
                                break;
                            }
                            sleep_stop(&stop_c, Duration::from_millis(250));
                        }
                    }
                }
            })
            .ok();

        Self {
            cfg,
            shared,
            stop_poll,
            poll_thread,
            preview_tex: None,
            uploaded_preview_id: 0,
            status_toast: None,
        }
    }

    fn commit_config(&mut self) {
        if let Err(e) = IpcClient::set_config(self.cfg.clone()) {
            self.status_toast = Some(format!("同步配置到后台守护进程失败: {e:#}"));
        }
    }

    fn sync_preview_texture(&mut self, ctx: &egui::Context) {
        let mut g = self.shared.lock();
        if g.preview_id != self.uploaded_preview_id {
            if let Some(rgb) = g.preview_rgb.take() {
                let color_img = egui::ColorImage::from_rgb(
                    [SCREEN_WIDTH as usize, SCREEN_HEIGHT as usize],
                    &rgb,
                );
                match &mut self.preview_tex {
                    Some(tex) => tex.set(color_img, egui::TextureOptions::LINEAR),
                    None => {
                        self.preview_tex = Some(ctx.load_texture(
                            "vk-preview",
                            color_img,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
                self.uploaded_preview_id = g.preview_id;
            }
        }
    }
}

impl Drop for ValkyrieGuiApp {
    fn drop(&mut self) {
        self.stop_poll.store(true, Ordering::SeqCst);
        if let Some(h) = self.poll_thread.take() {
            let _ = h.join();
        }
    }
}

impl eframe::App for ValkyrieGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let (snap_opt, daemon_lost) = {
            let g = self.shared.lock();
            (g.snapshot.clone(), g.daemon_lost)
        };

        if daemon_lost {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        self.sync_preview_texture(ctx);

        let mut changed = false;

        // Top bar
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(18, 22, 30))
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Valkyrie 480x480 极简驱动")
                            .size(18.0)
                            .strong()
                            .color(egui::Color32::from_rgb(0, 224, 210)),
                    );
                    ui.add_space(12.0);

                    if let Some(s) = &snap_opt {
                        let dot_color = match s.state {
                            ConnectionStateDto::Connected => egui::Color32::from_rgb(46, 213, 115),
                            ConnectionStateDto::Connecting | ConnectionStateDto::Recovering => {
                                egui::Color32::from_rgb(255, 184, 48)
                            }
                            ConnectionStateDto::BusyByOtherApp
                            | ConnectionStateDto::Disconnected => {
                                egui::Color32::from_rgb(255, 92, 92)
                            }
                        };
                        ui.colored_label(dot_color, format!("● {}", s.state_label));
                        ui.add_space(8.0);
                        if s.is_elevated {
                            ui.colored_label(
                                egui::Color32::from_rgb(100, 225, 190),
                                "✓ 管理员权限",
                            );
                        } else if ui.small_button("以管理员重启").clicked() {
                            if elevate_and_restart_daemon() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            } else {
                                self.status_toast = Some("提权重启已取消或失败".to_string());
                            }
                        }
                    } else {
                        ui.colored_label(egui::Color32::from_rgb(255, 184, 48), "● 正在连接后台...");
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("关闭窗口 (后台零显存运行)").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("彻底退出驱动").clicked() {
                            let _ = IpcClient::shutdown_daemon();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("手动重连").clicked() {
                            let _ = IpcClient::reconnect();
                        }
                        let toggle_text = if self.cfg.display_enabled {
                            "显示: 开"
                        } else {
                            "显示: 关"
                        };
                        if ui
                            .toggle_value(&mut self.cfg.display_enabled, toggle_text)
                            .changed()
                        {
                            changed = true;
                        }
                    });
                });
            });

        // Two-column layout
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(13, 16, 22))
                    .inner_margin(16.0),
            )
            .show(ctx, |ui| {
                ui.columns(2, |cols| {
                    // LEFT COLUMN: Live Preview + Hardware Telemetry + USB Diagnostics
                    let left = &mut cols[0];
                    left.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("实时画面预览 (480×480 · 始终正向)")
                                .strong()
                                .size(15.0)
                                .color(egui::Color32::from_rgb(228, 236, 245)),
                        );
                        ui.add_space(8.0);

                        let preview_size = ui.available_width().min(372.0);
                        egui::Frame::NONE
                            .fill(egui::Color32::BLACK)
                            .stroke(egui::Stroke::new(
                                2.0_f32,
                                egui::Color32::from_rgb(45, 58, 76),
                            ))
                            .corner_radius(10.0)
                            .inner_margin(6.0)
                            .show(ui, |ui| {
                                if let Some(tex) = &self.preview_tex {
                                    ui.add(
                                        egui::Image::new(tex).fit_to_exact_size(egui::vec2(
                                            preview_size,
                                            preview_size,
                                        )),
                                    );
                                } else {
                                    ui.allocate_space(egui::vec2(preview_size, preview_size));
                                }
                            });

                        ui.add_space(12.0);

                        section_box(ui, "实时硬件传感", |ui| {
                            if let Some(s) = &snap_opt {
                                let ct = s
                                    .cpu_temp_c
                                    .map(|t| format!("{t:.1}°C ({})", s.cpu_temp_source))
                                    .unwrap_or_else(|| "未获取".to_string());
                                let cpw = s
                                    .cpu_power_w
                                    .map(|w| format!(" · {w:.1}W"))
                                    .unwrap_or_default();
                                ui.label(format!(
                                    "CPU: {} | {} | {:.0}% · {} MHz{}",
                                    s.cpu_name, ct, s.cpu_load_pct, s.cpu_clock_mhz, cpw
                                ));

                                let gt = s
                                    .gpu_temp_c
                                    .map(|t| format!("{t:.0}°C"))
                                    .unwrap_or_else(|| "--°C".to_string());
                                let gl = s
                                    .gpu_load_pct
                                    .map(|l| format!("{l:.0}%"))
                                    .unwrap_or_else(|| "--%".to_string());
                                let gc = s
                                    .gpu_clock_mhz
                                    .map(|c| format!("{c} MHz"))
                                    .unwrap_or_else(|| "--".to_string());
                                let gp = s
                                    .gpu_power_w
                                    .map(|w| format!(" · {w:.0}W"))
                                    .unwrap_or_default();
                                ui.label(format!(
                                    "GPU: {} | {} | {} · {}{}",
                                    s.gpu_name, gt, gl, gc, gp
                                ));
                                ui.label(format!(
                                    "内存: {:.1} / {:.1} GB ({:.0}%)",
                                    s.ram_used_gb, s.ram_total_gb, s.ram_load_pct
                                ));

                                if s.cpu_temp_c.is_none() {
                                    if let Some(note) = &s.pawnio_note {
                                        ui.add_space(4.0);
                                        ui.colored_label(
                                            egui::Color32::from_rgb(255, 190, 80),
                                            format!("提示: {note}"),
                                        );
                                        if note.contains("0x80070005") {
                                            ui.add_space(4.0);
                                            if ui
                                                .button("以管理员身份重启驱动 (启用 PawnIO 9800X3D 温度)")
                                                .clicked()
                                            {
                                                if elevate_and_restart_daemon() {
                                                    ctx.send_viewport_cmd(
                                                        egui::ViewportCommand::Close,
                                                    );
                                                } else {
                                                    self.status_toast =
                                                        Some("提权重启已取消或失败".to_string());
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                ui.label("正在读取后台传感器...");
                            }
                        });

                        ui.add_space(8.0);

                        section_box(ui, "WinUSB 链路统计 (防掉线引擎)", |ui| {
                            if let Some(s) = &snap_opt {
                                ui.label(format!(
                                    "已推帧: {}  |  心跳: {}  |  单帧耗时: {:.1} ms  |  实测 FPS: {:.1}",
                                    s.frames_sent, s.heartbeats_sent, s.last_frame_ms, s.actual_fps
                                ));
                                ui.label(format!(
                                    "管道自愈: {} 次  |  自动重连: {} 次",
                                    s.soft_recoveries, s.reconnects
                                ));
                                if let Some(err) = &s.last_error {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(255, 120, 110),
                                        format!("最近状态: {err}"),
                                    );
                                }
                            } else {
                                ui.label("等待连接...");
                            }
                        });
                    });

                    // RIGHT COLUMN: All Controls
                    let right = &mut cols[1];
                    egui::ScrollArea::vertical().show(right, |ui| {
                        section_box(ui, "仪表盘与外观", |ui| {
                            ui.horizontal(|ui| {
                                ui.label("显示主题:");
                                egui::ComboBox::from_id_salt("theme_combo")
                                    .selected_text(self.cfg.theme.label())
                                    .width(230.0)
                                    .show_ui(ui, |ui| {
                                        for t in ThemeMode::ALL {
                                            if ui
                                                .selectable_value(&mut self.cfg.theme, t, t.label())
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                            });

                            ui.add_space(4.0);
                            if ui
                                .add(
                                    egui::Slider::new(&mut self.cfg.brightness, 5..=100)
                                        .text("屏幕亮度 (%)"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .add(
                                    egui::Slider::new(&mut self.cfg.overlay_opacity, 0..=100)
                                        .text("文字卡片遮罩 (%)"),
                                )
                                .changed()
                            {
                                changed = true;
                            }

                            ui.horizontal(|ui| {
                                ui.label("主色调:");
                                if ui
                                    .color_edit_button_srgb(&mut self.cfg.accent_color)
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.add_space(8.0);
                                ui.label("强调色:");
                                if ui
                                    .color_edit_button_srgb(&mut self.cfg.secondary_color)
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.add_space(8.0);
                                if ui.small_button("樱瞳花嫁").clicked() {
                                    self.cfg.accent_color = [255, 134, 190];
                                    self.cfg.secondary_color = [120, 224, 255];
                                    changed = true;
                                }
                                if ui.small_button("瓦尔基里").clicked() {
                                    self.cfg.accent_color = [0, 224, 210];
                                    self.cfg.secondary_color = [255, 178, 36];
                                    changed = true;
                                }
                                if ui.small_button("星穹紫金").clicked() {
                                    self.cfg.accent_color = [190, 132, 255];
                                    self.cfg.secondary_color = [255, 212, 110];
                                    changed = true;
                                }
                            });
                        });

                        ui.add_space(10.0);

                        // Pop-out Anime Mascot section
                        section_box(ui, "二次元角色贴纸 (破框前景层)", |ui| {
                            ui.horizontal(|ui| {
                                ui.label("角色来源:");
                                egui::ComboBox::from_id_salt("mascot_mode")
                                    .selected_text(self.cfg.mascot_mode.label())
                                    .width(230.0)
                                    .show_ui(ui, |ui| {
                                        for m in MascotMode::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut self.cfg.mascot_mode,
                                                    m,
                                                    m.label(),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                            });

                            if self.cfg.mascot_mode == MascotMode::CustomImage {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui.button("选择透明 PNG 角色...").clicked() {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .set_title("选择透明底 PNG / WebP 角色贴纸")
                                            .add_filter("透明图片", &["png", "webp"])
                                            .pick_file()
                                        {
                                            self.cfg.custom_mascot_path =
                                                Some(path.to_string_lossy().to_string());
                                            changed = true;
                                        }
                                    }
                                    if ui.button("清除").clicked() {
                                        self.cfg.custom_mascot_path = None;
                                        changed = true;
                                    }
                                });
                                if let Some(p) = &self.cfg.custom_mascot_path {
                                    ui.label(
                                        egui::RichText::new(p)
                                            .small()
                                            .color(egui::Color32::from_rgb(165, 188, 210)),
                                    );
                                }
                            } else if self.cfg.mascot_mode == MascotMode::BuiltinSakura {
                                ui.label(
                                    egui::RichText::new(
                                        "温度联动: <60°C 清凉微笑  ·  60~78°C 元气 Wink  ·  ≥78°C 红温冒汗",
                                    )
                                    .small()
                                    .color(egui::Color32::from_rgb(245, 175, 210)),
                                );
                            }

                            if self.cfg.mascot_mode != MascotMode::Hidden {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label("位置:");
                                    for pos in MascotPosition::ALL {
                                        if ui
                                            .selectable_value(
                                                &mut self.cfg.mascot_position,
                                                pos,
                                                pos.label(),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                                if ui
                                    .add(
                                        egui::Slider::new(&mut self.cfg.mascot_scale, 60..=140)
                                            .text("角色缩放 (%)"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(10.0);

                        section_box(ui, "自定义背景 (图片 / GIF / MP4·WebM 视频)", |ui| {
                            let media_label = snap_opt
                                .as_ref()
                                .map(|s| s.media_kind_label.as_str())
                                .unwrap_or("纯色默认背景");
                            ui.horizontal(|ui| {
                                ui.label(format!("当前类型: {media_label}"));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("清除背景").clicked() {
                                            self.cfg.background_path = None;
                                            changed = true;
                                        }
                                        if ui.button("选择文件...").clicked() {
                                            if let Some(path) = rfd::FileDialog::new()
                                                .set_title("选择背景图片、GIF 或视频")
                                                .add_filter(
                                                    "媒体文件",
                                                    &[
                                                        "png", "jpg", "jpeg", "webp", "bmp", "gif",
                                                        "mp4", "webm", "mkv", "mov",
                                                    ],
                                                )
                                                .pick_file()
                                            {
                                                self.cfg.background_path =
                                                    Some(path.to_string_lossy().to_string());
                                                changed = true;
                                            }
                                        }
                                    },
                                );
                            });

                            if let Some(path) = &self.cfg.background_path {
                                ui.label(
                                    egui::RichText::new(path)
                                        .small()
                                        .color(egui::Color32::from_rgb(165, 188, 210)),
                                );
                            }
                            if let Some(err) = snap_opt.as_ref().and_then(|s| s.media_error.as_ref())
                            {
                                ui.colored_label(
                                    egui::Color32::from_rgb(255, 110, 110),
                                    format!("媒体错误: {err}"),
                                );
                            }

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("填充方式:");
                                egui::ComboBox::from_id_salt("fill_combo")
                                    .selected_text(self.cfg.fill_mode.label())
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        for f in FillMode::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut self.cfg.fill_mode,
                                                    f,
                                                    f.label(),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                            });
                        });

                        ui.add_space(10.0);

                        section_box(ui, "物理屏方向校正 (仅作用于水冷屏，预览保持正向)", |ui| {
                            ui.horizontal(|ui| {
                                ui.label("输出旋转:");
                                egui::ComboBox::from_id_salt("screen_rot")
                                    .selected_text(self.cfg.rotation.label())
                                    .width(155.0)
                                    .show_ui(ui, |ui| {
                                        for r in Rotation::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut self.cfg.rotation,
                                                    r,
                                                    r.label(),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                                if ui.checkbox(&mut self.cfg.flip_h, "横向镜像").changed() {
                                    changed = true;
                                }
                                if ui.checkbox(&mut self.cfg.flip_v, "纵向镜像").changed() {
                                    changed = true;
                                }
                            });
                        });

                        ui.add_space(10.0);

                        section_box(ui, "帧率与极致轻量化说明", |ui| {
                            if ui
                                .add(
                                    egui::Slider::new(&mut self.cfg.static_fps, 1..=10)
                                        .text("仪表盘上限帧率 (按需推送)"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .add(
                                    egui::Slider::new(&mut self.cfg.media_fps, 5..=30)
                                        .text("GIF / 视频帧率 (FPS)"),
                                )
                                .changed()
                            {
                                changed = true;
                            }

                            ui.add_space(4.0);
                            if let Some(s) = &snap_opt {
                                self.cfg.auto_start = s.autostart_enabled;
                            }
                            let auto_label = if snap_opt
                                .as_ref()
                                .map(|s| s.is_elevated || s.autostart_elevated)
                                .unwrap_or(false)
                            {
                                "开机自启动 (最高权限免 UAC)"
                            } else {
                                "开机自启动 (普通权限)"
                            };
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut self.cfg.auto_start, auto_label).changed() {
                                    match IpcClient::set_autostart(self.cfg.auto_start) {
                                        Ok(msg) => {
                                            if let Some(ref mut s) = self.shared.lock().snapshot {
                                                s.autostart_enabled = self.cfg.auto_start;
                                            }
                                            self.status_toast = Some(msg);
                                        }
                                        Err(e) => {
                                            self.status_toast =
                                                Some(format!("设置自启失败: {e:#}"));
                                            self.cfg.auto_start = autostart::is_enabled();
                                        }
                                    }
                                }
                                if ui
                                    .checkbox(
                                        &mut self.cfg.start_minimized,
                                        "启动时不自动弹设置窗口",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("FFmpeg 路径:");
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut self.cfg.ffmpeg_path)
                                            .desired_width(220.0),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });

                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "极致轻量架构: 关闭本窗口后 GUI 进程立即退出，100% 释放 OpenGL 与显存；后台常驻驱动无图形依赖，仅占极低内存与 CPU。",
                                )
                                .small()
                                .color(egui::Color32::from_rgb(145, 175, 195)),
                            );

                            if let Some(toast) = &self.status_toast {
                                ui.add_space(4.0);
                                ui.colored_label(egui::Color32::from_rgb(100, 225, 190), toast);
                            }
                        });
                    });
                });
            });

        if changed {
            self.commit_config();
        }
    }
}

fn sleep_stop(stop: &AtomicBool, dur: Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < dur && !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(20));
    }
}

fn elevate_and_restart_daemon() -> bool {
    if autostart::spawn_self_elevated("--wait-takeover") {
        let _ = IpcClient::shutdown_daemon();
        true
    } else {
        false
    }
}

fn section_box(ui: &mut egui::Ui, title: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .fill(egui::Color32::from_rgb(20, 25, 34))
        .stroke(egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgb(48, 60, 78),
        ))
        .corner_radius(8.0)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new(title)
                    .strong()
                    .size(14.5)
                    .color(egui::Color32::from_rgb(225, 236, 248)),
            );
            ui.add_space(6.0);
            add_body(ui);
        });
}

fn install_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhbd.ttc",
    ];
    for p in candidates {
        if let Ok(bytes) = std::fs::read(p) {
            fonts
                .font_data
                .insert("cjk".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("cjk".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn apply_dark_theme(ctx: &egui::Context) {
    ctx.options_mut(|o| {
        o.theme_preference = egui::ThemePreference::Dark;
    });
    let mut visuals = egui::Visuals::dark();
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    visuals.panel_fill = egui::Color32::from_rgb(13, 16, 22);
    visuals.override_text_color = Some(egui::Color32::from_rgb(222, 230, 240));
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals(visuals);
}
