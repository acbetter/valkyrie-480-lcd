//! Background display engine tying together SensorHub, MediaPlayer, Renderer, and UsbController.
//!
//! Low-resource design:
//! - Static themes & static images render strictly on-demand (when config or displayed sensor
//!   digits actually change); unchanged frames are skipped and the screen is kept alive by 10B heartbeats.
//! - When the GUI window is hidden in the system tray, preview RGB copying is skipped completely.

use crate::config::{AppConfig, ThemeMode};
use crate::media::{MediaKind, MediaPlayer};
use crate::protocol::{rgb888_to_bgr565_oriented, FRAME_BYTES, SCREEN_HEIGHT, SCREEN_WIDTH};
use crate::renderer::Renderer;
use crate::sensors::{SensorHub, SystemMetrics};
use crate::usb::{DeviceStatus, UsbController};
use image::RgbImage;
use parking_lot::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct MediaStatus {
    pub kind: MediaKind,
    pub last_error: Option<String>,
}

pub struct DisplayEngine {
    pub config: Arc<RwLock<AppConfig>>,
    pub config_gen: Arc<AtomicU64>,
    pub preview_enabled: Arc<AtomicBool>,
    pub preview_rgb: Arc<RwLock<(u64, Option<RgbImage>)>>,
    pub media_status: Arc<RwLock<MediaStatus>>,
    pub usb: Arc<UsbController>,
    pub sensors: Arc<SensorHub>,
    stop: Arc<AtomicBool>,
    render_worker: Option<JoinHandle<()>>,
}

impl DisplayEngine {
    pub fn start(initial_cfg: AppConfig, initial_preview_enabled: bool) -> Self {
        let config = Arc::new(RwLock::new(initial_cfg));
        let config_gen = Arc::new(AtomicU64::new(1));
        let preview_enabled = Arc::new(AtomicBool::new(initial_preview_enabled));
        let preview_rgb = Arc::new(RwLock::new((0u64, None)));
        let media_status = Arc::new(RwLock::new(MediaStatus {
            kind: MediaKind::None,
            last_error: None,
        }));
        let usb = Arc::new(UsbController::start());
        let sensors = Arc::new(SensorHub::start());
        let stop = Arc::new(AtomicBool::new(false));

        let cfg_c = Arc::clone(&config);
        let gen_c = Arc::clone(&config_gen);
        let pen_c = Arc::clone(&preview_enabled);
        let prev_c = Arc::clone(&preview_rgb);
        let med_c = Arc::clone(&media_status);
        let usb_c = Arc::clone(&usb);
        let sen_c = Arc::clone(&sensors);
        let stop_c = Arc::clone(&stop);

        let render_worker = thread::Builder::new()
            .name("vk-render".to_string())
            .spawn(move || {
                render_loop(cfg_c, gen_c, pen_c, prev_c, med_c, usb_c, sen_c, stop_c);
            })
            .expect("spawn vk-render thread");

        Self {
            config,
            config_gen,
            preview_enabled,
            preview_rgb,
            media_status,
            usb,
            sensors,
            stop,
            render_worker: Some(render_worker),
        }
    }

    pub fn update_config(&self, new_cfg: AppConfig) {
        *self.config.write() = new_cfg.clone();
        self.config_gen.fetch_add(1, Ordering::SeqCst);
        if let Err(e) = new_cfg.save() {
            tracing::warn!("保存配置失败: {e:#}");
        }
    }

    pub fn set_preview_enabled(&self, enabled: bool) {
        let prev = self.preview_enabled.swap(enabled, Ordering::SeqCst);
        if enabled && !prev {
            // Force one immediate refresh for the newly shown preview window
            self.config_gen.fetch_add(1, Ordering::SeqCst);
        } else if !enabled {
            // Release cached 690KB preview image while hidden in tray
            *self.preview_rgb.write() = (0, None);
        }
    }

    pub fn device_status(&self) -> DeviceStatus {
        self.usb.status()
    }

    pub fn metrics(&self) -> SystemMetrics {
        self.sensors.snapshot()
    }

    pub fn media_status(&self) -> MediaStatus {
        self.media_status.read().clone()
    }
}

impl Drop for DisplayEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.render_worker.take() {
            let _ = h.join();
        }
    }
}

fn render_loop(
    config: Arc<RwLock<AppConfig>>,
    config_gen: Arc<AtomicU64>,
    preview_enabled: Arc<AtomicBool>,
    preview_rgb: Arc<RwLock<(u64, Option<RgbImage>)>>,
    media_status: Arc<RwLock<MediaStatus>>,
    usb: Arc<UsbController>,
    sensors: Arc<SensorHub>,
    stop: Arc<AtomicBool>,
) {
    let mut renderer = Renderer::new();
    let mut media = MediaPlayer::new();
    let mut bgr565 = Vec::with_capacity(FRAME_BYTES);
    let mut last_cfg_gen = 0u64;
    let mut last_metrics_gen = 0u64;
    let mut last_enabled = true;
    let mut frame_id = 0u64;

    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let cur_cfg_gen = config_gen.load(Ordering::Relaxed);
        let cur_metrics_gen = sensors.generation();
        let cfg = config.read().clone();

        if cfg.display_enabled != last_enabled {
            last_enabled = cfg.display_enabled;
            usb.set_hardware_backlight(if cfg.display_enabled { 100 } else { 0 });
        }

        // Sync media background only when config changed
        if cur_cfg_gen != last_cfg_gen {
            media.sync_config(
                cfg.background_path.as_deref(),
                cfg.fill_mode,
                cfg.media_fps,
                &cfg.ffmpeg_path,
            );
            let mut ms = media_status.write();
            if ms.kind != media.kind || ms.last_error != media.last_error {
                ms.kind = media.kind.clone();
                ms.last_error = media.last_error.clone();
            }
        }

        let animated = cfg.display_enabled && media.is_animated();
        let needs_metrics = cfg.display_enabled && cfg.theme != ThemeMode::MediaOnly;
        let dirty = cur_cfg_gen != last_cfg_gen
            || animated
            || (needs_metrics && cur_metrics_gen != last_metrics_gen);

        if dirty {
            let bg_frame = if cfg.display_enabled {
                media.current_frame()
            } else {
                None
            };
            let metrics = sensors.snapshot();
            let rgb = renderer.render_frame(&cfg, &metrics, bg_frame.as_ref());

            let effective_brightness = if cfg.display_enabled {
                cfg.brightness
            } else {
                0
            };
            // Render is always upright (0°) for human-readable desktop preview;
            // hardware rotation/flip is applied strictly when encoding BGR565 for the physical LCD!
            rgb888_to_bgr565_oriented(
                rgb.as_raw(),
                SCREEN_WIDTH as usize,
                SCREEN_HEIGHT as usize,
                effective_brightness,
                cfg.rotation,
                cfg.flip_h,
                cfg.flip_v,
                &mut bgr565,
            );
            usb.submit_frame(&bgr565);

            if preview_enabled.load(Ordering::Relaxed) {
                frame_id = frame_id.wrapping_add(1);
                *preview_rgb.write() = (frame_id, Some(rgb.clone()));
            }

            last_cfg_gen = cur_cfg_gen;
            last_metrics_gen = cur_metrics_gen;
        }

        let fps = if animated {
            cfg.media_fps.clamp(1, 30)
        } else {
            cfg.static_fps.clamp(1, 10)
        };
        let period = Duration::from_secs_f64(1.0 / fps as f64);

        // Sleep cleanly until next tick, waking early on config change or stop
        while tick_start.elapsed() < period && !stop.load(Ordering::Relaxed) {
            if config_gen.load(Ordering::Relaxed) != last_cfg_gen {
                break;
            }
            if !animated && needs_metrics && sensors.generation() != last_metrics_gen {
                break;
            }
            let remain = period.saturating_sub(tick_start.elapsed());
            let step = if animated {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(100)
            };
            thread::sleep(remain.min(step));
        }
    }
}
