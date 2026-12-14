//! Media background engine: static images (PNG/JPG/BMP/WebP), animated GIFs,
//! and looping MP4/WebM/MKV video streams via ffmpeg stdout pipe (zero console window).

use crate::config::FillMode;
use crate::protocol::{SCREEN_HEIGHT, SCREEN_WIDTH};
use anyhow::{anyhow, bail, Context, Result};
use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, RgbImage};
use parking_lot::Mutex;
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RGB_FRAME_BYTES: usize = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize) * 3;
const MAX_GIF_FRAMES: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaKind {
    None,
    StaticImage,
    AnimatedGif,
    Video,
}

impl MediaKind {
    pub fn label(&self) -> &'static str {
        match self {
            MediaKind::None => "纯色默认背景",
            MediaKind::StaticImage => "静态图片",
            MediaKind::AnimatedGif => "GIF 动图",
            MediaKind::Video => "视频背景 (FFmpeg)",
        }
    }
}

struct GifState {
    frames: Vec<(RgbImage, Duration)>,
    index: usize,
    last_switch: Instant,
}

struct VideoStream {
    latest: Arc<Mutex<Option<RgbImage>>>,
    stop: Arc<AtomicBool>,
    child_kill: Arc<Mutex<Option<Child>>>,
    reader_thread: Option<JoinHandle<()>>,
}

impl Drop for VideoStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.child_kill.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
    }
}

enum Source {
    None,
    Static(RgbImage),
    Gif(GifState),
    Video(VideoStream),
}

pub struct MediaPlayer {
    loaded_key: Option<(String, FillMode, u32, String)>,
    source: Source,
    pub kind: MediaKind,
    pub last_error: Option<String>,
}

impl MediaPlayer {
    pub fn new() -> Self {
        Self {
            loaded_key: None,
            source: Source::None,
            kind: MediaKind::None,
            last_error: None,
        }
    }

    pub fn is_animated(&self) -> bool {
        matches!(self.kind, MediaKind::AnimatedGif | MediaKind::Video)
    }

    pub fn sync_config(
        &mut self,
        path: Option<&str>,
        fill_mode: FillMode,
        media_fps: u32,
        ffmpeg_path: &str,
    ) {
        let Some(path_str) = path.map(str::trim).filter(|s| !s.is_empty()) else {
            if !matches!(self.source, Source::None) {
                self.source = Source::None;
                self.loaded_key = None;
                self.kind = MediaKind::None;
                self.last_error = None;
            }
            return;
        };

        let key = (
            path_str.to_string(),
            fill_mode,
            media_fps.clamp(1, 30),
            ffmpeg_path.to_string(),
        );
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }

        // Release previous video process first
        self.source = Source::None;
        self.loaded_key = Some(key);
        self.last_error = None;

        let p = Path::new(path_str);
        if !p.exists() {
            self.kind = MediaKind::None;
            self.last_error = Some(format!("文件不存在: {path_str}"));
            return;
        }

        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let result = match ext.as_str() {
            "gif" => load_gif(p, fill_mode).map(|g| {
                self.kind = MediaKind::AnimatedGif;
                Source::Gif(g)
            }),
            "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" => {
                start_video(p, fill_mode, media_fps.clamp(1, 30), ffmpeg_path).map(|v| {
                    self.kind = MediaKind::Video;
                    Source::Video(v)
                })
            }
            _ => load_static_image(p, fill_mode).map(|img| {
                self.kind = MediaKind::StaticImage;
                Source::Static(img)
            }),
        };

        match result {
            Ok(src) => {
                self.source = src;
                tracing::info!("已加载背景媒体 ({:?}): {}", self.kind, path_str);
            }
            Err(e) => {
                tracing::warn!("加载背景媒体失败 ({}): {e:#}", path_str);
                self.kind = MediaKind::None;
                self.last_error = Some(format!("{e:#}"));
            }
        }
    }

    pub fn current_frame(&mut self) -> Option<RgbImage> {
        match &mut self.source {
            Source::None => None,
            Source::Static(img) => Some(img.clone()),
            Source::Gif(gif) => {
                if gif.frames.is_empty() {
                    return None;
                }
                let (_, delay) = gif.frames[gif.index];
                if gif.last_switch.elapsed() >= delay {
                    gif.index = (gif.index + 1) % gif.frames.len();
                    gif.last_switch = Instant::now();
                }
                Some(gif.frames[gif.index].0.clone())
            }
            Source::Video(v) => v.latest.lock().clone(),
        }
    }
}

fn fit_to_480(img: DynamicImage, fill_mode: FillMode) -> RgbImage {
    let w = SCREEN_WIDTH;
    let h = SCREEN_HEIGHT;
    match fill_mode {
        FillMode::Stretch => img.resize_exact(w, h, FilterType::Triangle).to_rgb8(),
        FillMode::Cover => img.resize_to_fill(w, h, FilterType::Triangle).to_rgb8(),
        FillMode::Contain => {
            let resized = img.resize(w, h, FilterType::Triangle).to_rgb8();
            let mut canvas = RgbImage::new(w, h);
            let ox = (w - resized.width()) / 2;
            let oy = (h - resized.height()) / 2;
            image::imageops::overlay(&mut canvas, &resized, ox as i64, oy as i64);
            canvas
        }
    }
}

fn load_static_image(path: &Path, fill_mode: FillMode) -> Result<RgbImage> {
    let img = image::open(path).with_context(|| format!("解码图片失败: {}", path.display()))?;
    Ok(fit_to_480(img, fill_mode))
}

fn load_gif(path: &Path, fill_mode: FillMode) -> Result<GifState> {
    let file = File::open(path).with_context(|| format!("打开 GIF 失败: {}", path.display()))?;
    let decoder = GifDecoder::new(BufReader::new(file)).context("初始化 GIF 解码器失败")?;
    let raw_frames: Vec<_> = decoder
        .into_frames()
        .take(MAX_GIF_FRAMES)
        .collect::<image::ImageResult<Vec<_>>>()
        .context("解码 GIF 帧失败")?;

    if raw_frames.is_empty() {
        bail!("GIF 中没有有效帧");
    }

    let mut frames = Vec::with_capacity(raw_frames.len());
    for f in raw_frames {
        let (num, den) = f.delay().numer_denom_ms();
        let ms = if den == 0 { 50 } else { (num / den).max(20) };
        let rgb = fit_to_480(DynamicImage::ImageRgba8(f.into_buffer()), fill_mode);
        frames.push((rgb, Duration::from_millis(ms as u64)));
    }

    Ok(GifState {
        frames,
        index: 0,
        last_switch: Instant::now(),
    })
}

fn resolve_ffmpeg(configured: &str) -> PathBuf {
    let trimmed = configured.trim();
    if !trimmed.is_empty() && trimmed != "ffmpeg" && Path::new(trimmed).exists() {
        return PathBuf::from(trimmed);
    }
    PathBuf::from(if trimmed.is_empty() { "ffmpeg" } else { trimmed })
}

fn start_video(
    path: &Path,
    fill_mode: FillMode,
    fps: u32,
    ffmpeg_path: &str,
) -> Result<VideoStream> {
    let vf = match fill_mode {
        FillMode::Stretch => format!("fps={fps},scale={SCREEN_WIDTH}:{SCREEN_HEIGHT}"),
        FillMode::Cover => format!(
            "fps={fps},scale={SCREEN_WIDTH}:{SCREEN_HEIGHT}:force_original_aspect_ratio=increase,crop={SCREEN_WIDTH}:{SCREEN_HEIGHT}"
        ),
        FillMode::Contain => format!(
            "fps={fps},scale={SCREEN_WIDTH}:{SCREEN_HEIGHT}:force_original_aspect_ratio=decrease,pad={SCREEN_WIDTH}:{SCREEN_HEIGHT}:(ow-iw)/2:(oh-ih)/2:black"
        ),
    };

    let bin = resolve_ffmpeg(ffmpeg_path);
    let mut cmd = Command::new(&bin);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-stream_loop",
            "-1",
            "-i",
        ])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-vf",
            &vf,
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().map_err(|e| {
        anyhow!(
            "启动 FFmpeg 失败 ({}): {e}。请确认 ffmpeg 已安装或在设置中指定 ffmpeg.exe 路径",
            bin.display()
        )
    })?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法获取 FFmpeg stdout 管道"))?;

    let latest = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let child_kill = Arc::new(Mutex::new(Some(child)));

    let latest_c = Arc::clone(&latest);
    let stop_c = Arc::clone(&stop);

    let reader_thread = thread::Builder::new()
        .name("vk-ffmpeg-reader".to_string())
        .spawn(move || {
            let mut raw = vec![0u8; RGB_FRAME_BYTES];
            while !stop_c.load(Ordering::Relaxed) {
                match stdout.read_exact(&mut raw) {
                    Ok(()) => {
                        if let Some(img) = RgbImage::from_raw(SCREEN_WIDTH, SCREEN_HEIGHT, raw.clone())
                        {
                            *latest_c.lock() = Some(img);
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .context("创建 FFmpeg 读取线程失败")?;

    Ok(VideoStream {
        latest,
        stop,
        child_kill,
        reader_thread: Some(reader_thread),
    })
}
