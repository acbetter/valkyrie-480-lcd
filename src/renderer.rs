//! Anime-styled 3-layer offscreen 480x480 RGB888 renderer (Background -> Anime HUD -> Pop-out Mascot).
//!
//! Always renders UPRIGHT (0°) for the desktop preview window.
//! Physical LCD orientation correction is applied downstream in `protocol::rgb888_to_bgr565_oriented`.

use crate::config::{AppConfig, MascotMode, MascotPosition, ThemeMode};
use crate::protocol::{SCREEN_HEIGHT, SCREEN_WIDTH};
use crate::sensors::SystemMetrics;
use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use image::imageops::FilterType;
use image::{Rgb, RgbImage, RgbaImage};

const FONT_BOLD_BYTES: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");
const FONT_SEMI_BYTES: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-SemiBold.ttf");

const SAKURA_COOL_PNG: &[u8] = include_bytes!("../assets/mascot/sakura_cool.png");
const SAKURA_WARM_PNG: &[u8] = include_bytes!("../assets/mascot/sakura_warm.png");
const SAKURA_HOT_PNG: &[u8] = include_bytes!("../assets/mascot/sakura_hot.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoodTier {
    Cool, // < 60°C
    Warm, // 60°C ~ 77.9°C
    Hot,  // >= 78°C
}

impl MoodTier {
    fn from_temp(temp: Option<f32>) -> Self {
        match temp {
            Some(t) if t >= 78.0 => MoodTier::Hot,
            Some(t) if t >= 60.0 => MoodTier::Warm,
            _ => MoodTier::Cool,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TemplateKey {
    theme: ThemeMode,
    has_bg: bool,
    overlay_opacity: u8,
    accent: [u8; 3],
    secondary: [u8; 3],
    hot_glow: bool,
}

enum CachedTemplate {
    BakedRgb(RgbImage),
    OverlayMask(Vec<(usize, [u8; 4])>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MascotCacheKey {
    mode: MascotMode,
    custom_path: Option<String>,
    mood: MoodTier,
    target_px: u32,
    mirror_x: bool,
}

pub struct Renderer {
    font_bold: Option<FontVec>,
    font_semi: Option<FontVec>,
    template_key: Option<TemplateKey>,
    template: Option<CachedTemplate>,
    mascot_key: Option<MascotCacheKey>,
    mascot_rgba: Option<RgbaImage>,
    work_canvas: RgbImage,
}

impl Renderer {
    pub fn new() -> Self {
        let font_bold = FontVec::try_from_vec(FONT_BOLD_BYTES.to_vec()).ok();
        let font_semi = FontVec::try_from_vec(FONT_SEMI_BYTES.to_vec()).ok();
        Self {
            font_bold,
            font_semi,
            template_key: None,
            template: None,
            mascot_key: None,
            mascot_rgba: None,
            work_canvas: RgbImage::new(SCREEN_WIDTH, SCREEN_HEIGHT),
        }
    }

    /// Always renders an upright 480x480 RGB888 frame into an internal reusable buffer.
    pub fn render_frame(
        &mut self,
        cfg: &AppConfig,
        metrics: &SystemMetrics,
        background: Option<&RgbImage>,
    ) -> &RgbImage {
        if !cfg.display_enabled {
            self.work_canvas.as_mut().fill(0);
            return &self.work_canvas;
        }

        let has_bg = background.is_some();
        let mood = MoodTier::from_temp(metrics.cpu_temp_c);
        let hot_glow = mood == MoodTier::Hot && cfg.mascot_mode == MascotMode::BuiltinSakura;

        self.ensure_template(cfg, has_bg, hot_glow);

        // Layer 1: Background + static cached HUD frame
        if let Some(bg) = background {
            self.work_canvas.as_mut().copy_from_slice(bg.as_raw());
            if let Some(CachedTemplate::OverlayMask(mask)) = &self.template {
                let dst = self.work_canvas.as_mut();
                for &(px_idx, src) in mask {
                    let d = px_idx * 3;
                    let sa = src[3] as u32;
                    if sa == 255 {
                        dst[d] = src[0];
                        dst[d + 1] = src[1];
                        dst[d + 2] = src[2];
                    } else {
                        let inv = 255 - sa;
                        dst[d] = ((src[0] as u32 * sa + dst[d] as u32 * inv) / 255) as u8;
                        dst[d + 1] = ((src[1] as u32 * sa + dst[d + 1] as u32 * inv) / 255) as u8;
                        dst[d + 2] = ((src[2] as u32 * sa + dst[d + 2] as u32 * inv) / 255) as u8;
                    }
                }
            }
        } else if let Some(CachedTemplate::BakedRgb(baked)) = &self.template {
            self.work_canvas.as_mut().copy_from_slice(baked.as_raw());
        }

        // Layer 2: Dynamic telemetry typography & bars
        let mascot_active = cfg.mascot_mode != MascotMode::Hidden && cfg.theme != ThemeMode::MediaOnly;
        match cfg.theme {
            ThemeMode::SakuraBridal => self.draw_sakura_bridal(cfg, metrics, mood, mascot_active),
            ThemeMode::CyberDualAnime => self.draw_cyber_dual(cfg, metrics, mascot_active),
            ThemeMode::AnimeWallpaperHud => self.draw_wallpaper_hud(cfg, metrics, mascot_active),
            ThemeMode::MediaOnly => {}
        }

        // Layer 3: Pop-out anime mascot sticker on top of the HUD border
        if cfg.mascot_mode != MascotMode::Hidden {
            let base_px = match cfg.theme {
                ThemeMode::SakuraBridal => 264.0,
                ThemeMode::CyberDualAnime => 156.0,
                ThemeMode::AnimeWallpaperHud => 140.0,
                ThemeMode::MediaOnly => 240.0,
            };
            let target_px = ((base_px * cfg.mascot_scale.clamp(60, 140) as f32) / 100.0)
                .round()
                .clamp(80.0, 320.0) as u32;
            let mirror_x = cfg.mascot_mode == MascotMode::BuiltinSakura
                && cfg.mascot_position == MascotPosition::BottomRight;

            self.ensure_mascot(cfg, mood, target_px, mirror_x);

            if let Some(sticker) = &self.mascot_rgba {
                let sw = sticker.width() as i32;
                let sh = sticker.height() as i32;
                match cfg.theme {
                    // Full-bleed SakuraBridal main card inner clip: x=15..465, y=15..331
                    // Shift mascot slightly upward (extra ~14px below clip trims lower dress edge cleanly)
                    ThemeMode::SakuraBridal => {
                        let mx = match cfg.mascot_position {
                            MascotPosition::BottomLeft => 6,
                            MascotPosition::BottomRight => SCREEN_WIDTH as i32 - sw - 6,
                        };
                        let my = 341 - sh;
                        blit_rgba_clipped_rounded(
                            &mut self.work_canvas,
                            sticker,
                            mx,
                            my,
                            15,
                            15,
                            450,
                            315,
                            22,
                        );
                    }
                    _ => {
                        let (mx, my) = match cfg.mascot_position {
                            MascotPosition::BottomLeft => (0, SCREEN_HEIGHT as i32 - sh),
                            MascotPosition::BottomRight => {
                                (SCREEN_WIDTH as i32 - sw, SCREEN_HEIGHT as i32 - sh)
                            }
                        };
                        blit_rgba_onto_rgb(&mut self.work_canvas, sticker, mx, my);
                    }
                }
            }
        }

        &self.work_canvas
    }

    fn ensure_mascot(&mut self, cfg: &AppConfig, mood: MoodTier, target_px: u32, mirror_x: bool) {
        let key = MascotCacheKey {
            mode: cfg.mascot_mode,
            custom_path: if cfg.mascot_mode == MascotMode::CustomImage {
                cfg.custom_mascot_path.clone()
            } else {
                None
            },
            mood: if cfg.mascot_mode == MascotMode::BuiltinSakura {
                mood
            } else {
                MoodTier::Cool
            },
            target_px,
            mirror_x,
        };
        if self.mascot_key.as_ref() == Some(&key) {
            return;
        }
        self.mascot_key = Some(key);

        let loaded = match cfg.mascot_mode {
            MascotMode::Hidden => None,
            MascotMode::BuiltinSakura => {
                let bytes = match mood {
                    MoodTier::Cool => SAKURA_COOL_PNG,
                    MoodTier::Warm => SAKURA_WARM_PNG,
                    MoodTier::Hot => SAKURA_HOT_PNG,
                };
                image::load_from_memory(bytes).ok().map(|d| d.to_rgba8())
            }
            MascotMode::CustomImage => cfg
                .custom_mascot_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .and_then(|p| image::open(p).ok())
                .map(|d| d.to_rgba8()),
        };

        self.mascot_rgba = loaded.map(|rgba| {
            let (w, h) = (rgba.width().max(1), rgba.height().max(1));
            let scale = (target_px as f32 / w.max(h) as f32).min(2.0);
            let nw = ((w as f32 * scale).round() as u32).max(16);
            let nh = ((h as f32 * scale).round() as u32).max(16);
            let mut resized = image::imageops::resize(&rgba, nw, nh, FilterType::Triangle);
            if mirror_x {
                image::imageops::flip_horizontal_in_place(&mut resized);
            }
            resized
        });
    }

    fn ensure_template(&mut self, cfg: &AppConfig, has_bg: bool, hot_glow: bool) {
        let key = TemplateKey {
            theme: cfg.theme,
            has_bg,
            overlay_opacity: cfg.overlay_opacity,
            accent: cfg.accent_color,
            secondary: cfg.secondary_color,
            hot_glow,
        };
        if self.template_key == Some(key) {
            return;
        }
        self.template_key = Some(key);

        let bg_alpha = if has_bg {
            ((cfg.overlay_opacity as u16 * 218) / 100) as u8
        } else {
            210
        };

        let mut layer = RgbaMaskBuilder::new(SCREEN_WIDTH, SCREEN_HEIGHT);
        let accent = if hot_glow {
            [255, 86, 118]
        } else {
            cfg.accent_color
        };
        let secondary = cfg.secondary_color;

        match cfg.theme {
            ThemeMode::SakuraBridal => {
                // Main CPU card: x=10..470, y=10..335 (gap to bottom card increased by +2px -> 12px)
                layer.stroke_rounded_rect(6, 6, 468, 333, 28, 10, [accent[0], accent[1], accent[2], 42]);
                layer.fill_rounded_rect(10, 10, 460, 325, 26, [16, 13, 26, bg_alpha]);
                layer.stroke_rounded_rect(10, 10, 460, 325, 26, 5, [accent[0], accent[1], accent[2], 248]);
                layer.stroke_rounded_rect(17, 17, 446, 311, 20, 1, [255, 255, 255, 34]);

                // Full-width bottom GPU + VRAM + RAM card: x=10..470, y=347..470 (123px tall)
                layer.stroke_rounded_rect(6, 343, 468, 131, 22, 9, [secondary[0], secondary[1], secondary[2], 38]);
                layer.fill_rounded_rect(10, 347, 460, 123, 20, [15, 16, 30, bg_alpha]);
                layer.stroke_rounded_rect(10, 347, 460, 123, 20, 4, [secondary[0], secondary[1], secondary[2], 230]);
            }
            ThemeMode::CyberDualAnime => {
                // CPU Card
                layer.stroke_rounded_rect(22, 22, 436, 184, 24, 10, [accent[0], accent[1], accent[2], 38]);
                layer.fill_rounded_rect(26, 26, 428, 176, 22, [16, 14, 28, bg_alpha]);
                layer.stroke_rounded_rect(26, 26, 428, 176, 22, 4, [accent[0], accent[1], accent[2], 235]);
                // GPU Card
                layer.stroke_rounded_rect(22, 214, 436, 184, 24, 10, [secondary[0], secondary[1], secondary[2], 38]);
                layer.fill_rounded_rect(26, 218, 428, 176, 22, [14, 17, 30, bg_alpha]);
                layer.stroke_rounded_rect(26, 218, 428, 176, 22, 4, [secondary[0], secondary[1], secondary[2], 235]);
                // RAM pill
                layer.fill_rounded_rect(26, 408, 428, 46, 16, [16, 16, 30, bg_alpha]);
                layer.stroke_rounded_rect(26, 408, 428, 46, 16, 2, [255, 255, 255, 55]);
            }
            ThemeMode::AnimeWallpaperHud => {
                let alpha = ((cfg.overlay_opacity as u16 * 210) / 100).max(55) as u8;
                layer.stroke_rounded_rect(18, 376, 444, 80, 24, 8, [accent[0], accent[1], accent[2], 45]);
                layer.fill_rounded_rect(22, 380, 436, 72, 22, [14, 13, 24, alpha]);
                layer.stroke_rounded_rect(22, 380, 436, 72, 22, 3, [accent[0], accent[1], accent[2], 230]);
            }
            ThemeMode::MediaOnly => {}
        }

        if has_bg {
            self.template = Some(CachedTemplate::OverlayMask(layer.into_sparse()));
        } else {
            let mut baked = anime_sakura_background(accent, secondary);
            layer.blend_onto(&mut baked);
            self.template = Some(CachedTemplate::BakedRgb(baked));
        }
    }

    /// Theme 1: SakuraBridal — Large-print, high-readability 480x480 layout designed to be read
    /// effortlessly through a PC glass side panel from 1m away.
    fn draw_sakura_bridal(
        &mut self,
        cfg: &AppConfig,
        m: &SystemMetrics,
        mood: MoodTier,
        mascot_active: bool,
    ) {
        let accent = if mood == MoodTier::Hot && cfg.mascot_mode == MascotMode::BuiltinSakura {
            [255, 88, 120]
        } else {
            cfg.accent_color
        };
        let sec = cfg.secondary_color;

        // Unified symmetric inner margins across both cards: left=26, right=454 (width=428)
        let pad_l = 26;
        let pad_r = 454;

        // Top header bar: symmetric left/right alignment, centered vertically in y=15..56
        let (tag, hdr_px) = match mood {
            MoodTier::Cool => ("SAKURA//COOL", 28.0),
            MoodTier::Warm => ("SAKURA//BOOST", 27.5),
            MoodTier::Hot => ("SAKURA//OVERHEAT!", 24.5),
        };
        let tag_col = if mood == MoodTier::Hot {
            [255, 102, 130, 255]
        } else {
            [accent[0], accent[1], accent[2], 245]
        };
        let hdr_y = if mood == MoodTier::Hot { 21 } else { 19 };
        self.draw_text(tag, pad_l, hdr_y, hdr_px, tag_col, true);

        let cpu_top_right = match m.cpu_power_w {
            Some(w) => format!("{}·{:.0}W", shorten_cpu_name(&m.cpu_name), w.round()),
            None => shorten_cpu_name(&m.cpu_name),
        };
        let trw = self.measure_text_width(&cpu_top_right, hdr_px, true);
        self.draw_text(
            &cpu_top_right,
            pad_r - trw.round() as i32,
            hdr_y,
            hdr_px,
            [228, 228, 245, 245],
            true,
        );

        // Right/left CPU telemetry column with laser-aligned vertical axis
        let (content_left, content_right) = if !mascot_active {
            (pad_l, pad_r)
        } else {
            match cfg.mascot_position {
                MascotPosition::BottomLeft => (234, pad_r + 6),
                MascotPosition::BottomRight => (pad_l - 6, 246),
            }
        };
        let content_cx = (content_left + content_right) / 2;

        // 1. Giant monospace CPU temperature: cap-height aligned digits (112px) + °C (58px)
        let (num_str, temp_col) = match m.cpu_temp_c {
            Some(t) => (format!("{:>2.0}", t.round()), temp_color(t, [255, 246, 250], accent)),
            None => ("--".to_string(), [170, 175, 195]),
        };
        let num_px = if mascot_active { 112.0 } else { 136.0 };
        let unit_px = if mascot_active { 58.0 } else { 74.0 };
        let num_w = self.measure_text_width(&num_str, num_px, true);
        let unit_w = self.measure_text_width("°C", unit_px, true);
        let gap = 2.0;
        let total_temp_w = num_w + gap + unit_w;
        // Optical shift (+3px) compensates for lighter weight of °C on the right
        let temp_x = content_cx - (total_temp_w / 2.0).round() as i32 + 3;
        self.draw_text(
            &num_str,
            temp_x,
            56,
            num_px,
            [temp_col[0], temp_col[1], temp_col[2], 255],
            true,
        );
        self.draw_text(
            "°C",
            temp_x + (num_w + gap).round() as i32,
            72,
            unit_px,
            [temp_col[0], temp_col[1], temp_col[2], 235],
            true,
        );

        // 2. Clean single-space CPU load (%) & boost MHz
        let load_val = m.cpu_load_pct.clamp(0.0, 100.0).round() as u32;
        let load_str = if load_val >= 100 {
            format!("CPU{load_val}%")
        } else {
            format!("CPU {load_val:>2}%")
        };
        let mhz_str = format!("{:>4}MHz", m.cpu_clock_mhz);
        if mascot_active {
            self.draw_text_centered(
                &load_str,
                content_cx,
                172,
                48.0,
                [accent[0], accent[1], accent[2], 255],
                true,
            );
            self.draw_text_centered(
                &mhz_str,
                content_cx,
                224,
                42.0,
                [sec[0], sec[1], sec[2], 255],
                true,
            );
        } else {
            self.draw_text(
                &load_str,
                content_left,
                188,
                52.0,
                [accent[0], accent[1], accent[2], 255],
                true,
            );
            let mw = self.measure_text_width(&mhz_str, 48.0, true);
            self.draw_text(
                &mhz_str,
                content_right - mw.round() as i32,
                191,
                48.0,
                [sec[0], sec[1], sec[2], 255],
                true,
            );
        }

        // 4. Plump 5-petal sakura blossom CPU load bar (centered on the exact same axis)
        let blossoms = if mascot_active { 5 } else { 7 };
        let lit = (((m.cpu_load_pct / 100.0) * blossoms as f32).ceil() as usize).clamp(1, blossoms);
        let step_x = if mascot_active { 41 } else { 54 };
        let total_span = (blossoms as i32 - 1) * step_x;
        let start_cx = content_cx - total_span / 2;
        let cy = 295;
        let radius = if mascot_active { 17.0 } else { 20.5 };
        for i in 0..blossoms {
            let cx = start_cx + i as i32 * step_x;
            if i < lit {
                let t = i as f32 / (blossoms.max(2) - 1) as f32;
                let petal_col = [
                    lerp_u8(accent[0], sec[0], t),
                    lerp_u8(accent[1], sec[1], t),
                    lerp_u8(accent[2], sec[2], t),
                    252,
                ];
                let core_col = [255, 246, 250, 255];
                draw_sakura_blossom(&mut self.work_canvas, cx, cy, radius, petal_col, core_col);
            } else {
                let dim = [accent[0] / 4 + 16, accent[1] / 4 + 10, accent[2] / 4 + 18, 150];
                let dim_core = [accent[0] / 3 + 20, accent[1] / 3 + 15, accent[2] / 3 + 22, 160];
                draw_sakura_blossom(&mut self.work_canvas, cx, cy, radius, dim, dim_core);
            }
        }

        // Bottom full-width GPU + VRAM + RAM card (x=10..470, y=346..470)
        // Strictly aligned to pad_l=26 .. pad_r=454 with mathematically equal inter-column gaps!
        let gpu_temp = m
            .gpu_temp_c
            .map(|t| format!("{:.0}°C", t.round()))
            .unwrap_or_else(|| "--°C".to_string());
        let gpu_load = m
            .gpu_load_pct
            .map(|l| format!("{:.0}%", l.round()))
            .unwrap_or_else(|| "--%".to_string());
        let gpu_clk = m
            .gpu_clock_mhz
            .map(|c| format!("{c}MHz"))
            .unwrap_or_else(|| "----MHz".to_string());
        let gpu_pwr = m
            .gpu_power_w
            .map(|w| format!("{:.0}W", w.round()))
            .unwrap_or_else(|| "---W".to_string());

        // Top row vertically centered in y=350..408 -> y=362 (31px bold)
        let row1_px = 31.0;
        let row1_y = 362;
        let s1 = format!("GPU {gpu_temp}");
        let w1 = self.measure_text_width(&s1, row1_px, true);
        let w2 = self.measure_text_width(&gpu_load, row1_px, true);
        let w3 = self.measure_text_width(&gpu_clk, row1_px, true);
        let w4 = self.measure_text_width(&gpu_pwr, row1_px, true);
        let avail_w = (pad_r - pad_l) as f32;
        let eq_gap = ((avail_w - (w1 + w2 + w3 + w4)) / 3.0).max(6.0);

        let x1 = pad_l as f32;
        let x2 = x1 + w1 + eq_gap;
        let x3 = x2 + w2 + eq_gap;
        let x4 = pad_r as f32 - w4;

        self.draw_text(&s1, x1.round() as i32, row1_y, row1_px, [248, 250, 255, 255], true);
        self.draw_text(&gpu_load, x2.round() as i32, row1_y, row1_px, [sec[0], sec[1], sec[2], 255], true);
        self.draw_text(&gpu_clk, x3.round() as i32, row1_y, row1_px, [185, 228, 255, 245], true);
        self.draw_text(&gpu_pwr, x4.round() as i32, row1_y, row1_px, [accent[0], accent[1], accent[2], 255], true);

        // Bottom row vertically centered in y=409..466 -> y=421 (30px bold, flush left/right)
        let row2_px = 30.0;
        let row2_y = 421;
        let vram_cap = match (m.gpu_vram_used_mb, m.gpu_vram_total_mb) {
            (Some(u), Some(t)) => format!(
                "VRAM {:.1}/{:.0}G",
                u as f32 / 1024.0,
                (t as f32 / 1024.0).round()
            ),
            _ => "VRAM --/--G".to_string(),
        };
        self.draw_text(&vram_cap, pad_l, row2_y, row2_px, [sec[0], sec[1], sec[2], 250], true);

        let ram_cap = format!("RAM {:.1}/{:.0}G", m.ram_used_gb, m.ram_total_gb);
        let rw = self.measure_text_width(&ram_cap, row2_px, true);
        self.draw_text(
            &ram_cap,
            pad_r - rw.round() as i32,
            row2_y,
            row2_px,
            [232, 238, 250, 250],
            true,
        );
    }

    /// Theme 2: CyberDualAnime — Dual CPU & GPU cards with space reserved for corner mascot.
    fn draw_cyber_dual(&mut self, cfg: &AppConfig, m: &SystemMetrics, mascot_active: bool) {
        let accent = cfg.accent_color;
        let sec = cfg.secondary_color;

        // Top CPU Card (always unobstructed full width)
        self.draw_text("CPU", 48, 40, 28.0, [accent[0], accent[1], accent[2], 255], true);
        let cpu_sub = if let Some(w) = m.cpu_power_w {
            format!("{} MHz  ·  {:.0}W", m.cpu_clock_mhz, w.round())
        } else {
            format!("{} MHz", m.cpu_clock_mhz)
        };
        let sw = self.measure_text_width(&cpu_sub, 23.0, false);
        self.draw_text(&cpu_sub, 434 - sw as i32, 44, 23.0, [205, 215, 235, 235], false);

        let (ct_str, ct_col) = match m.cpu_temp_c {
            Some(t) => (format!("{:.0}°C", t.round()), temp_color(t, [255, 245, 252], accent)),
            None => ("--°C".to_string(), [160, 170, 185]),
        };
        self.draw_text(&ct_str, 46, 76, 74.0, [ct_col[0], ct_col[1], ct_col[2], 255], true);

        let cl_str = format!("{:>3.0}%", m.cpu_load_pct);
        let clw = self.measure_text_width(&cl_str, 52.0, true);
        self.draw_text(&cl_str, 434 - clw as i32, 92, 52.0, [sec[0], sec[1], sec[2], 255], true);
        draw_bar_rgb(&mut self.work_canvas, 48, 166, 384, 16, m.cpu_load_pct / 100.0, [34, 34, 52], accent);

        // Middle GPU Card (leave bottom corner clear if mascot is visible)
        let (gl_x, gr_x) = if !mascot_active {
            (48, 434)
        } else {
            match cfg.mascot_position {
                MascotPosition::BottomLeft => (162, 434),
                MascotPosition::BottomRight => (48, 326),
            }
        };

        self.draw_text("GPU", gl_x, 232, 28.0, [sec[0], sec[1], sec[2], 255], true);
        let gpu_sub = match (m.gpu_clock_mhz, m.gpu_power_w) {
            (Some(clk), Some(w)) => format!("{clk} MHz · {:.0}W", w.round()),
            (Some(clk), None) => format!("{clk} MHz"),
            (None, Some(w)) => format!("{:.0}W", w.round()),
            _ => String::new(),
        };
        if !gpu_sub.is_empty() {
            let gsw = self.measure_text_width(&gpu_sub, 21.0, false);
            self.draw_text(&gpu_sub, gr_x - gsw as i32, 236, 21.0, [205, 215, 235, 235], false);
        }

        let (gt_str, gt_col) = match m.gpu_temp_c {
            Some(t) => (format!("{:.0}°C", t.round()), temp_color(t, [245, 250, 255], sec)),
            None => ("--°C".to_string(), [160, 170, 185]),
        };
        let gt_size = if mascot_active { 62.0 } else { 74.0 };
        self.draw_text(&gt_str, gl_x, 272, gt_size, [gt_col[0], gt_col[1], gt_col[2], 255], true);

        let gl_val = m.gpu_load_pct.unwrap_or(0.0);
        let gl_str = m
            .gpu_load_pct
            .map(|v| format!("{:>2.0}%", v))
            .unwrap_or_else(|| "--%".to_string());
        let glw = self.measure_text_width(&gl_str, if mascot_active { 42.0 } else { 52.0 }, true);
        self.draw_text(
            &gl_str,
            gr_x - glw as i32,
            288,
            if mascot_active { 42.0 } else { 52.0 },
            [accent[0], accent[1], accent[2], 255],
            true,
        );

        draw_bar_rgb(
            &mut self.work_canvas,
            gl_x,
            358,
            (gr_x - gl_x).max(80),
            16,
            gl_val / 100.0,
            [34, 34, 52],
            sec,
        );

        // Bottom RAM strip (used/total capacity, no percentage)
        let ram_txt = format!("RAM  {:.1} / {:.0} GB", m.ram_used_gb, m.ram_total_gb);
        let ram_cx = (gl_x + gr_x) / 2;
        self.draw_text_centered(&ram_txt, ram_cx, 419, 22.0, [225, 232, 245, 240], false);
    }

    /// Theme 3: AnimeWallpaperHud — Minimal sleek glass bar at bottom for custom anime wallpapers/videos.
    fn draw_wallpaper_hud(&mut self, cfg: &AppConfig, m: &SystemMetrics, mascot_active: bool) {
        let accent = cfg.accent_color;
        let sec = cfg.secondary_color;

        let (lx, rx) = if !mascot_active {
            (42, 438)
        } else {
            match cfg.mascot_position {
                MascotPosition::BottomLeft => (156, 440),
                MascotPosition::BottomRight => (40, 326),
            }
        };

        let ct = m
            .cpu_temp_c
            .map(|t| format!("{:.0}°C", t.round()))
            .unwrap_or_else(|| "--°C".to_string());
        let gt = m
            .gpu_temp_c
            .map(|t| format!("{:.0}°C", t.round()))
            .unwrap_or_else(|| "--°C".to_string());

        let left = format!("CPU {ct}  {:.0}%", m.cpu_load_pct);
        let right = match m.gpu_power_w {
            Some(w) if !mascot_active => format!("GPU {gt}  {:.0}W", w.round()),
            _ => format!("GPU {gt}"),
        };

        let sz = if mascot_active { 26.0 } else { 31.0 };
        let ty = if mascot_active { 401 } else { 398 };
        self.draw_text(&left, lx, ty, sz, [accent[0], accent[1], accent[2], 255], true);
        let rw = self.measure_text_width(&right, sz, true);
        self.draw_text(&right, rx - rw as i32, ty, sz, [sec[0], sec[1], sec[2], 255], true);
    }

    fn font_ref(&self, bold: bool) -> Option<&FontVec> {
        if bold {
            self.font_bold.as_ref().or(self.font_semi.as_ref())
        } else {
            self.font_semi.as_ref().or(self.font_bold.as_ref())
        }
    }

    fn measure_text_width(&self, text: &str, px: f32, bold: bool) -> f32 {
        let Some(font) = self.font_ref(bold) else {
            return text.chars().count() as f32 * px * 0.55;
        };
        let scale = PxScale::from(px);
        let sf = font.as_scaled(scale);
        let mut w = 0.0f32;
        for ch in text.chars() {
            w += sf.h_advance(font.glyph_id(ch));
        }
        w
    }

    fn draw_text_centered(
        &mut self,
        text: &str,
        center_x: i32,
        top_y: i32,
        px: f32,
        color: [u8; 4],
        bold: bool,
    ) {
        let w = self.measure_text_width(text, px, bold);
        let x = center_x - (w / 2.0).round() as i32;
        self.draw_text(text, x, top_y, px, color, bold);
    }

    fn draw_text(&mut self, text: &str, x: i32, top_y: i32, px: f32, color: [u8; 4], bold: bool) {
        let font = if bold {
            self.font_bold.as_ref().or(self.font_semi.as_ref())
        } else {
            self.font_semi.as_ref().or(self.font_bold.as_ref())
        };
        let Some(font) = font else {
            return;
        };
        let scale = PxScale::from(px);
        let sf = font.as_scaled(scale);
        let baseline_y = top_y as f32 + sf.ascent();
        let mut cursor_x = x as f32;
        let canvas = &mut self.work_canvas;

        for ch in text.chars() {
            let gid = font.glyph_id(ch);
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let px_x = bounds.min.x as i32 + gx as i32;
                    let px_y = bounds.min.y as i32 + gy as i32;
                    let a = ((cov.clamp(0.0, 1.0) * color[3] as f32).round() as u8).min(255);
                    if a > 0 {
                        blend_rgb_pixel(canvas, px_x, px_y, [color[0], color[1], color[2], a]);
                    }
                });
            }
            cursor_x += sf.h_advance(gid);
        }
    }
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)).round() as u8
}

#[inline]
fn blend_rgb_pixel(img: &mut RgbImage, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= SCREEN_WIDTH as i32 || y >= SCREEN_HEIGHT as i32 || src[3] == 0 {
        return;
    }
    let raw = img.as_mut();
    let idx = ((y as u32 * SCREEN_WIDTH + x as u32) * 3) as usize;
    let sa = src[3] as u32;
    if sa == 255 {
        raw[idx] = src[0];
        raw[idx + 1] = src[1];
        raw[idx + 2] = src[2];
    } else {
        let inv = 255 - sa;
        raw[idx] = ((src[0] as u32 * sa + raw[idx] as u32 * inv) / 255) as u8;
        raw[idx + 1] = ((src[1] as u32 * sa + raw[idx + 1] as u32 * inv) / 255) as u8;
        raw[idx + 2] = ((src[2] as u32 * sa + raw[idx + 2] as u32 * inv) / 255) as u8;
    }
}

fn blit_rgba_clipped_rounded(
    dst: &mut RgbImage,
    src: &RgbaImage,
    ox: i32,
    oy: i32,
    cx: i32,
    cy: i32,
    cw: i32,
    ch: i32,
    cr: i32,
) {
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    let s_raw = src.as_raw();
    let d_raw = dst.as_mut();
    let r = cr as f32;
    let half_w = cw as f32 / 2.0;
    let half_h = ch as f32 / 2.0;

    for sy in 0..sh {
        let dy = oy + sy;
        if dy < cy || dy >= cy + ch || dy < 0 || dy >= SCREEN_HEIGHT as i32 {
            continue;
        }
        for sx in 0..sw {
            let dx = ox + sx;
            if dx < cx || dx >= cx + cw || dx < 0 || dx >= SCREEN_WIDTH as i32 {
                continue;
            }
            let dist = sd_rounded_box(
                (dx - cx) as f32 - half_w + 0.5,
                (dy - cy) as f32 - half_h + 0.5,
                half_w,
                half_h,
                r,
            );
            if dist > 0.5 {
                continue;
            }
            let clip_cov = (0.5 - dist).clamp(0.0, 1.0);
            let si = ((sy * sw + sx) * 4) as usize;
            let sa = ((s_raw[si + 3] as f32 * clip_cov).round() as u32).min(255);
            if sa == 0 {
                continue;
            }
            let di = ((dy as u32 * SCREEN_WIDTH + dx as u32) * 3) as usize;
            if sa == 255 {
                d_raw[di] = s_raw[si];
                d_raw[di + 1] = s_raw[si + 1];
                d_raw[di + 2] = s_raw[si + 2];
            } else {
                let inv = 255 - sa;
                d_raw[di] = ((s_raw[si] as u32 * sa + d_raw[di] as u32 * inv) / 255) as u8;
                d_raw[di + 1] = ((s_raw[si + 1] as u32 * sa + d_raw[di + 1] as u32 * inv) / 255) as u8;
                d_raw[di + 2] = ((s_raw[si + 2] as u32 * sa + d_raw[di + 2] as u32 * inv) / 255) as u8;
            }
        }
    }
}

fn blit_rgba_onto_rgb(dst: &mut RgbImage, src: &RgbaImage, ox: i32, oy: i32) {
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    let s_raw = src.as_raw();
    let d_raw = dst.as_mut();
    for sy in 0..sh {
        let dy = oy + sy;
        if dy < 0 || dy >= SCREEN_HEIGHT as i32 {
            continue;
        }
        for sx in 0..sw {
            let dx = ox + sx;
            if dx < 0 || dx >= SCREEN_WIDTH as i32 {
                continue;
            }
            let si = ((sy * sw + sx) * 4) as usize;
            let sa = s_raw[si + 3] as u32;
            if sa == 0 {
                continue;
            }
            let di = ((dy as u32 * SCREEN_WIDTH + dx as u32) * 3) as usize;
            if sa == 255 {
                d_raw[di] = s_raw[si];
                d_raw[di + 1] = s_raw[si + 1];
                d_raw[di + 2] = s_raw[si + 2];
            } else {
                let inv = 255 - sa;
                d_raw[di] = ((s_raw[si] as u32 * sa + d_raw[di] as u32 * inv) / 255) as u8;
                d_raw[di + 1] = ((s_raw[si + 1] as u32 * sa + d_raw[di + 1] as u32 * inv) / 255) as u8;
                d_raw[di + 2] = ((s_raw[si + 2] as u32 * sa + d_raw[di + 2] as u32 * inv) / 255) as u8;
            }
        }
    }
}

/// Draw a plump, cute anti-aliased 5-petal sakura blossom with notched tips & glowing core.
fn draw_sakura_blossom(
    img: &mut RgbImage,
    cx: i32,
    cy: i32,
    radius: f32,
    petal_color: [u8; 4],
    core_color: [u8; 4],
) {
    let bound = (radius + 2.0).ceil() as i32;
    let core_r = radius * 0.25;
    let petal_dist = radius * 0.50;
    let petal_rx = radius * 0.33;
    let petal_ry = radius * 0.48;
    let notch_dist = radius * 1.02;
    let notch_r = radius * 0.16;

    // Precompute 5 petal orientations (one pointing straight up)
    let mut dirs = [(0.0f32, 0.0f32); 5];
    for (k, slot) in dirs.iter_mut().enumerate() {
        let ang = -std::f32::consts::FRAC_PI_2 + (k as f32) * (std::f32::consts::TAU / 5.0);
        *slot = (ang.cos(), ang.sin());
    }

    for dy in -bound..=bound {
        for dx in -bound..=bound {
            let fx = dx as f32;
            let fy = dy as f32;
            let r = (fx * fx + fy * fy).sqrt();
            if r > radius + 1.5 {
                continue;
            }

            // Union of 5 plump elliptical petals minus subtle V-notch at each petal tip
            let mut min_d = r - core_r * 1.15;
            for &(ux, uy) in &dirs {
                // Local coords along petal axis (t) and perpendicular (s)
                let t = fx * ux + fy * uy;
                let s = -fx * uy + fy * ux;
                let et = (t - petal_dist) / petal_ry;
                let es = s / petal_rx;
                let d_petal = ((et * et + es * es).sqrt() - 1.0) * petal_rx;
                // Carve subtle sakura tip notch
                let nt = t - notch_dist;
                let d_notch = (nt * nt + s * s).sqrt() - notch_r;
                let d = d_petal.max(-d_notch);
                if d < min_d {
                    min_d = d;
                }
            }

            if min_d <= 0.8 {
                let cov = (0.8 - min_d).clamp(0.0, 1.0);
                if r <= core_r + 0.8 {
                    let core_cov = (core_r + 0.8 - r).clamp(0.0, 1.0);
                    let col = [
                        lerp_u8(petal_color[0], core_color[0], core_cov),
                        lerp_u8(petal_color[1], core_color[1], core_cov),
                        lerp_u8(petal_color[2], core_color[2], core_cov),
                        ((petal_color[3] as f32 * cov).round() as u8).min(255),
                    ];
                    blend_rgb_pixel(img, cx + dx, cy + dy, col);
                } else {
                    let a = ((petal_color[3] as f32 * cov).round() as u8).min(255);
                    blend_rgb_pixel(
                        img,
                        cx + dx,
                        cy + dy,
                        [petal_color[0], petal_color[1], petal_color[2], a],
                    );
                }
            }
        }
    }
}

fn draw_bar_rgb(
    img: &mut RgbImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ratio: f32,
    track: [u8; 3],
    fill: [u8; 3],
) {
    let fw = ((w as f32) * ratio.clamp(0.0, 1.0)).round() as i32;
    let r = h / 2;
    for dy in 0..h {
        let py = y + dy;
        for dx in 0..w {
            let in_left = dx < r;
            let in_right = dx >= w - r;
            if in_left || in_right {
                let cx = if in_left { r } else { w - r - 1 };
                let ddx = dx - cx;
                let ddy = dy - r;
                if ddx * ddx + ddy * ddy > r * r {
                    continue;
                }
            }
            let c = if dx < fw { fill } else { track };
            blend_rgb_pixel(img, x + dx, py, [c[0], c[1], c[2], 255]);
        }
    }
}

fn shorten_cpu_name(full: &str) -> String {
    let cleaned = full
        .replace("AMD ", "")
        .replace("Ryzen 7 ", "")
        .replace("Ryzen 9 ", "")
        .replace("Ryzen 5 ", "")
        .replace("Intel(R) Core(TM) ", "")
        .replace("8-Core Processor", "")
        .replace("12-Core Processor", "")
        .replace("16-Core Processor", "")
        .replace("Processor", "");
    let s = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 12 {
        s.chars().take(12).collect()
    } else {
        s
    }
}

fn temp_color(temp_c: f32, normal: [u8; 3], accent: [u8; 3]) -> [u8; 3] {
    if temp_c >= 84.0 {
        [255, 82, 108]
    } else if temp_c >= 72.0 {
        accent
    } else {
        normal
    }
}

/// Dreamy dark-night sakura gradient + soft dual bokeh glow + subtle tech dot grid + sparkles.
fn anime_sakura_background(accent: [u8; 3], secondary: [u8; 3]) -> RgbImage {
    let mut img = RgbImage::new(SCREEN_WIDTH, SCREEN_HEIGHT);
    for y in 0..SCREEN_HEIGHT {
        let fy = y as f32 / SCREEN_HEIGHT as f32;
        for x in 0..SCREEN_WIDTH {
            let fx = x as f32 / SCREEN_WIDTH as f32;
            // Base deep midnight plum-indigo gradient
            let mut r = 12.0 + fy * 14.0;
            let mut g = 10.0 + fy * 10.0;
            let mut b = 24.0 + (1.0 - fy) * 18.0;

            // Soft sakura radial glow bottom-left
            let d1 = ((fx - 0.18).powi(2) + (fy - 0.82).powi(2)).sqrt();
            let g1 = (1.0 - d1 * 1.45).max(0.0).powi(2) * 0.28;
            r += accent[0] as f32 * g1;
            g += accent[1] as f32 * g1;
            b += accent[2] as f32 * g1;

            // Soft ice-blue radial glow top-right
            let d2 = ((fx - 0.85).powi(2) + (fy - 0.16).powi(2)).sqrt();
            let g2 = (1.0 - d2 * 1.5).max(0.0).powi(2) * 0.24;
            r += secondary[0] as f32 * g2;
            g += secondary[1] as f32 * g2;
            b += secondary[2] as f32 * g2;

            // Subtle anime-cyber dot grid every 16px
            if x % 16 == 0 && y % 16 == 0 {
                r += 14.0;
                g += 12.0;
                b += 20.0;
            }

            img.put_pixel(
                x,
                y,
                Rgb([
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }

    // Subtle 4-point anime sparkles around the corners
    for &(sx, sy, sz, col) in &[
        (24, 24, 7, [accent[0], accent[1], accent[2], 180]),
        (456, 28, 6, [secondary[0], secondary[1], secondary[2], 190]),
        (458, 456, 7, [accent[0], accent[1], accent[2], 170]),
        (20, 170, 5, [255, 255, 255, 130]),
        (462, 220, 5, [255, 255, 255, 130]),
    ] {
        draw_sparkle(&mut img, sx, sy, sz, col);
    }

    img
}

fn draw_sparkle(img: &mut RgbImage, cx: i32, cy: i32, radius: i32, col: [u8; 4]) {
    for d in -radius..=radius {
        let falloff = 1.0 - (d.abs() as f32 / (radius as f32 + 1.0));
        let a = (col[3] as f32 * falloff) as u8;
        blend_rgb_pixel(img, cx + d, cy, [col[0], col[1], col[2], a]);
        blend_rgb_pixel(img, cx, cy + d, [col[0], col[1], col[2], a]);
    }
}

struct RgbaMaskBuilder {
    w: u32,
    h: u32,
    data: Vec<u8>,
}

impl RgbaMaskBuilder {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            data: vec![0u8; (w * h * 4) as usize],
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, src: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || src[3] == 0 {
            return;
        }
        let idx = ((y as u32 * self.w + x as u32) * 4) as usize;
        let sa = src[3] as u32;
        if sa == 255 {
            self.data[idx..idx + 4].copy_from_slice(&src);
            return;
        }
        let da = self.data[idx + 3] as u32;
        let inv_sa = 255 - sa;
        let out_a = sa + (da * inv_sa + 127) / 255;
        if out_a == 0 {
            return;
        }
        for ch in 0..3 {
            let sc = src[ch] as u32;
            let dc = self.data[idx + ch] as u32;
            let num = sc * sa * 255 + dc * da * inv_sa;
            self.data[idx + ch] = (num / (out_a * 255)).min(255) as u8;
        }
        self.data[idx + 3] = out_a.min(255) as u8;
    }

    fn blend_onto(&self, dst: &mut RgbImage) {
        let dst_raw = dst.as_mut();
        for i in 0..(self.w * self.h) as usize {
            let sa = self.data[i * 4 + 3] as u32;
            if sa == 0 {
                continue;
            }
            let d = i * 3;
            if sa == 255 {
                dst_raw[d] = self.data[i * 4];
                dst_raw[d + 1] = self.data[i * 4 + 1];
                dst_raw[d + 2] = self.data[i * 4 + 2];
            } else {
                let inv = 255 - sa;
                dst_raw[d] = ((self.data[i * 4] as u32 * sa + dst_raw[d] as u32 * inv) / 255) as u8;
                dst_raw[d + 1] =
                    ((self.data[i * 4 + 1] as u32 * sa + dst_raw[d + 1] as u32 * inv) / 255) as u8;
                dst_raw[d + 2] =
                    ((self.data[i * 4 + 2] as u32 * sa + dst_raw[d + 2] as u32 * inv) / 255) as u8;
            }
        }
    }

    fn into_sparse(self) -> Vec<(usize, [u8; 4])> {
        let mut out = Vec::new();
        for i in 0..(self.w * self.h) as usize {
            let a = self.data[i * 4 + 3];
            if a > 0 {
                out.push((
                    i,
                    [self.data[i * 4], self.data[i * 4 + 1], self.data[i * 4 + 2], a],
                ));
            }
        }
        out
    }

    fn fill_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: [u8; 4]) {
        let r = r.min(w / 2).min(h / 2) as f32;
        for py in y..(y + h) {
            for px in x..(x + w) {
                let dist = sd_rounded_box(
                    (px - x) as f32 - w as f32 / 2.0 + 0.5,
                    (py - y) as f32 - h as f32 / 2.0 + 0.5,
                    w as f32 / 2.0,
                    h as f32 / 2.0,
                    r,
                );
                if dist <= 0.5 {
                    let cov = (0.5 - dist).clamp(0.0, 1.0);
                    let a = (color[3] as f32 * cov).round() as u8;
                    self.blend_pixel(px, py, [color[0], color[1], color[2], a]);
                }
            }
        }
    }

    fn stroke_rounded_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        r: i32,
        thickness: i32,
        color: [u8; 4],
    ) {
        let r = r.min(w / 2).min(h / 2) as f32;
        let t = thickness as f32;
        for py in (y - 1)..=(y + h) {
            for px in (x - 1)..=(x + w) {
                let dist = sd_rounded_box(
                    (px - x) as f32 - w as f32 / 2.0 + 0.5,
                    (py - y) as f32 - h as f32 / 2.0 + 0.5,
                    w as f32 / 2.0,
                    h as f32 / 2.0,
                    r,
                );
                if dist <= 0.5 && dist >= -(t + 0.5) {
                    let outer = (0.5 - dist).clamp(0.0, 1.0);
                    let inner = (dist + t + 0.5).clamp(0.0, 1.0);
                    let cov = outer.min(inner);
                    let a = (color[3] as f32 * cov).round() as u8;
                    self.blend_pixel(px, py, [color[0], color[1], color[2], a]);
                }
            }
        }
    }
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_sakura_states() {
        let mut r = Renderer::new();
        assert!(r.font_bold.is_some(), "JetBrainsMono-Bold.ttf 必须加载成功");
        assert!(r.font_semi.is_some(), "JetBrainsMono-SemiBold.ttf 必须加载成功");
        let cfg = AppConfig::default();
        let mut m = SystemMetrics {
            cpu_name: "AMD Ryzen 7 9800X3D 8-Core Processor".to_string(),
            cpu_temp_c: Some(52.0),
            cpu_load_pct: 22.0,
            cpu_clock_mhz: 5120,
            cpu_power_w: Some(48.0),
            gpu_name: "NVIDIA GeForce RTX 3080".to_string(),
            gpu_temp_c: Some(42.0),
            gpu_load_pct: Some(28.0),
            gpu_clock_mhz: Some(1440),
            gpu_vram_used_mb: Some(4300),
            gpu_vram_total_mb: Some(10240),
            gpu_power_w: Some(96.0),
            ram_used_gb: 21.4,
            ram_total_gb: 64.0,
            ram_load_pct: 33.0,
            ..Default::default()
        };

        let out_dir = std::env::var("VK_PREVIEW_OUT").ok();
        for (name, temp, load) in [("cool", 52.0, 22.0), ("warm", 68.0, 62.0), ("hot", 86.0, 95.0)] {
            m.cpu_temp_c = Some(temp);
            m.cpu_load_pct = load;
            let frame = r.render_frame(&cfg, &m, None);
            assert_eq!(frame.dimensions(), (SCREEN_WIDTH, SCREEN_HEIGHT));
            if let Some(ref dir) = out_dir {
                let _ = std::fs::create_dir_all(dir);
                let _ = frame.save(format!("{dir}/preview_{name}.png"));
            }
        }
    }
}
