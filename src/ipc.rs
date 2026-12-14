//! Lightweight local loopback IPC between the resident zero-OpenGL daemon
//! and the on-demand `--gui` settings window.
//!
//! Protocol: length-prefixed frames over `127.0.0.1` TCP:
//! - Request:  `[u32 LE len][JSON Command]`
//! - Response: `[u32 LE len][JSON Reply]` (plus optional raw 480x480 RGB payload for preview)

use crate::autostart;
use crate::config::AppConfig;
use crate::engine::{DisplayEngine, MediaStatus};
use crate::media::MediaKind;
use crate::protocol::{SCREEN_HEIGHT, SCREEN_WIDTH};
use crate::sensors::SystemMetrics;
use crate::usb::{ConnectionState, DeviceStatus};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const IPC_ADDR: &str = "127.0.0.1:48091";
const MAX_MSG_BYTES: usize = 2 * 1024 * 1024;
const RGB_LEN: usize = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize) * 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub state: ConnectionStateDto,
    pub state_label: String,
    pub frames_sent: u64,
    pub heartbeats_sent: u64,
    pub soft_recoveries: u64,
    pub reconnects: u64,
    pub actual_fps: f32,
    pub last_frame_ms: f32,
    pub last_error: Option<String>,

    pub cpu_name: String,
    pub cpu_temp_c: Option<f32>,
    pub cpu_temp_source: String,
    pub cpu_load_pct: f32,
    pub cpu_clock_mhz: u32,
    pub cpu_power_w: Option<f32>,

    pub gpu_name: String,
    pub gpu_temp_c: Option<f32>,
    pub gpu_load_pct: Option<f32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_power_w: Option<f32>,

    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub ram_load_pct: f32,
    pub pawnio_note: Option<String>,

    pub media_kind_label: String,
    pub media_animated: bool,
    pub media_error: Option<String>,
    pub preview_id: u64,

    pub is_elevated: bool,
    pub autostart_enabled: bool,
    pub autostart_elevated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionStateDto {
    Disconnected,
    Connecting,
    Connected,
    BusyByOtherApp,
    Recovering,
}

impl From<&ConnectionState> for ConnectionStateDto {
    fn from(s: &ConnectionState) -> Self {
        match s {
            ConnectionState::Disconnected => Self::Disconnected,
            ConnectionState::Connecting => Self::Connecting,
            ConnectionState::Connected => Self::Connected,
            ConnectionState::BusyByOtherApp => Self::BusyByOtherApp,
            ConnectionState::Recovering => Self::Recovering,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    GetConfig,
    SetConfig(AppConfig),
    SetAutoStart(bool),
    GetState { last_preview_id: u64 },
    Reconnect,
    ShutdownDaemon,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum IpcResponse {
    Pong,
    Ok,
    Message(String),
    Config(AppConfig),
    State {
        status: StatusSnapshot,
        has_preview_bytes: bool,
    },
    Error(String),
}

fn write_packet(stream: &mut TcpStream, bytes: &[u8]) -> Result<()> {
    let len = (bytes.len() as u32).to_le_bytes();
    stream.write_all(&len)?;
    stream.write_all(bytes)?;
    Ok(())
}

fn read_packet(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_MSG_BYTES {
        bail!("IPC 包过大: {len}");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn make_snapshot(
    dev: &DeviceStatus,
    m: &SystemMetrics,
    media: &MediaStatus,
    preview_id: u64,
    is_elevated: bool,
    autostart_enabled: bool,
    autostart_elevated: bool,
) -> StatusSnapshot {
    StatusSnapshot {
        state: ConnectionStateDto::from(&dev.state),
        state_label: dev.state.label().to_string(),
        frames_sent: dev.frames_sent,
        heartbeats_sent: dev.heartbeats_sent,
        soft_recoveries: dev.soft_recoveries,
        reconnects: dev.reconnects,
        actual_fps: dev.actual_fps,
        last_frame_ms: dev.last_frame_ms,
        last_error: dev.last_error.clone(),
        cpu_name: m.cpu_name.clone(),
        cpu_temp_c: m.cpu_temp_c,
        cpu_temp_source: m.cpu_temp_source.clone(),
        cpu_load_pct: m.cpu_load_pct,
        cpu_clock_mhz: m.cpu_clock_mhz,
        cpu_power_w: m.cpu_power_w,
        gpu_name: m.gpu_name.clone(),
        gpu_temp_c: m.gpu_temp_c,
        gpu_load_pct: m.gpu_load_pct,
        gpu_clock_mhz: m.gpu_clock_mhz,
        gpu_power_w: m.gpu_power_w,
        ram_used_gb: m.ram_used_gb,
        ram_total_gb: m.ram_total_gb,
        ram_load_pct: m.ram_load_pct,
        pawnio_note: m.pawnio_note.clone(),
        media_kind_label: media.kind.label().to_string(),
        media_animated: matches!(media.kind, MediaKind::AnimatedGif | MediaKind::Video),
        media_error: media.last_error.clone(),
        preview_id,
        is_elevated,
        autostart_enabled,
        autostart_elevated,
    }
}

pub struct IpcServer {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn start(
        engine: Arc<DisplayEngine>,
        on_shutdown: Arc<dyn Fn() + Send + Sync>,
        on_autostart_sync: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Result<Self> {
        // Retry briefly in case a previous daemon instance is releasing the loopback socket
        let mut listener = None;
        let mut last_err = None;
        for _ in 0..15 {
            match TcpListener::bind(IPC_ADDR) {
                Ok(l) => {
                    listener = Some(l);
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
        let listener = listener
            .ok_or_else(|| last_err.unwrap())
            .with_context(|| format!("绑定本地 IPC 失败: {IPC_ADDR}"))?;
        listener.set_nonblocking(true)?;

        let is_elevated = autostart::is_elevated();
        let cached_autostart = Arc::new(AtomicBool::new(autostart::is_enabled()));
        let cached_elevated_task = Arc::new(AtomicBool::new(autostart::has_elevated_task()));

        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);

        let worker = thread::Builder::new()
            .name("vk-ipc".to_string())
            .spawn(move || {
                let mut active_preview_until = std::time::Instant::now();
                let mut preview_on = false;

                while !stop_c.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                            let _ = stream.set_nodelay(true);

                            let want_preview = handle_client_connection(
                                &mut stream,
                                &engine,
                                &on_shutdown,
                                &on_autostart_sync,
                                is_elevated,
                                &cached_autostart,
                                &cached_elevated_task,
                            );
                            if want_preview {
                                active_preview_until =
                                    std::time::Instant::now() + Duration::from_secs(3);
                                if !preview_on {
                                    engine.set_preview_enabled(true);
                                    preview_on = true;
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if preview_on && std::time::Instant::now() > active_preview_until {
                                engine.set_preview_enabled(false);
                                preview_on = false;
                            }
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .context("创建 IPC 监听线程失败")?;

        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn handle_client_connection(
    stream: &mut TcpStream,
    engine: &DisplayEngine,
    on_shutdown: &Arc<dyn Fn() + Send + Sync>,
    on_autostart_sync: &Arc<dyn Fn(bool) + Send + Sync>,
    is_elevated: bool,
    cached_autostart: &AtomicBool,
    cached_elevated_task: &AtomicBool,
) -> bool {
    let Ok(raw) = read_packet(stream) else {
        return false;
    };
    let Ok(req) = serde_json::from_slice::<IpcRequest>(&raw) else {
        return false;
    };

    match req {
        IpcRequest::Ping => {
            if let Ok(b) = serde_json::to_vec(&IpcResponse::Pong) {
                let _ = write_packet(stream, &b);
            }
            false
        }
        IpcRequest::GetConfig => {
            let cfg = engine.config.read().clone();
            if let Ok(b) = serde_json::to_vec(&IpcResponse::Config(cfg)) {
                let _ = write_packet(stream, &b);
            }
            false
        }
        IpcRequest::SetConfig(cfg) => {
            engine.update_config(cfg);
            if let Ok(b) = serde_json::to_vec(&IpcResponse::Ok) {
                let _ = write_packet(stream, &b);
            }
            true
        }
        IpcRequest::SetAutoStart(enable) => {
            let resp = match autostart::set_enabled(enable) {
                Ok(msg) => {
                    let now_on = autostart::is_enabled();
                    cached_autostart.store(now_on, Ordering::Relaxed);
                    cached_elevated_task.store(autostart::has_elevated_task(), Ordering::Relaxed);
                    let mut cfg = engine.config.read().clone();
                    cfg.auto_start = now_on;
                    engine.update_config(cfg);
                    on_autostart_sync(now_on);
                    IpcResponse::Message(msg)
                }
                Err(e) => IpcResponse::Error(format!("{e:#}")),
            };
            if let Ok(b) = serde_json::to_vec(&resp) {
                let _ = write_packet(stream, &b);
            }
            false
        }
        IpcRequest::Reconnect => {
            engine.usb.request_reconnect();
            if let Ok(b) = serde_json::to_vec(&IpcResponse::Ok) {
                let _ = write_packet(stream, &b);
            }
            false
        }
        IpcRequest::ShutdownDaemon => {
            if let Ok(b) = serde_json::to_vec(&IpcResponse::Ok) {
                let _ = write_packet(stream, &b);
            }
            on_shutdown();
            false
        }
        IpcRequest::GetState { last_preview_id } => {
            let dev = engine.device_status();
            let metrics = engine.metrics();
            let media = engine.media_status();
            let cfg_auto = engine.config.read().auto_start;
            // Keep cached_autostart synced if toggled from tray
            if cfg_auto != cached_autostart.load(Ordering::Relaxed) {
                cached_autostart.store(cfg_auto, Ordering::Relaxed);
                cached_elevated_task.store(autostart::has_elevated_task(), Ordering::Relaxed);
            }

            let (preview_id, preview_bytes) = {
                let guard = engine.preview_rgb.read();
                let (id, ref maybe_img) = *guard;
                if id != 0 && id != last_preview_id {
                    (id, maybe_img.as_ref().map(|img| img.as_raw().clone()))
                } else {
                    (id, None)
                }
            };

            let has_preview = preview_bytes
                .as_ref()
                .map(|b| b.len() == RGB_LEN)
                .unwrap_or(false);
            let snap = make_snapshot(
                &dev,
                &metrics,
                &media,
                preview_id,
                is_elevated,
                cached_autostart.load(Ordering::Relaxed),
                cached_elevated_task.load(Ordering::Relaxed),
            );
            let resp = IpcResponse::State {
                status: snap,
                has_preview_bytes: has_preview,
            };
            if let Ok(b) = serde_json::to_vec(&resp) {
                if write_packet(stream, &b).is_ok() && has_preview {
                    if let Some(rgb) = preview_bytes {
                        let _ = write_packet(stream, &rgb);
                    }
                }
            }
            true
        }
    }
}

pub struct IpcClient;

impl IpcClient {
    fn connect() -> Result<TcpStream> {
        let addr = IPC_ADDR.parse()?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    pub fn ping() -> bool {
        let Ok(mut s) = Self::connect() else {
            return false;
        };
        let Ok(req) = serde_json::to_vec(&IpcRequest::Ping) else {
            return false;
        };
        if write_packet(&mut s, &req).is_err() {
            return false;
        }
        matches!(
            read_packet(&mut s)
                .ok()
                .and_then(|b| serde_json::from_slice::<IpcResponse>(&b).ok()),
            Some(IpcResponse::Pong)
        )
    }

    pub fn get_config() -> Result<AppConfig> {
        let mut s = Self::connect()?;
        write_packet(&mut s, &serde_json::to_vec(&IpcRequest::GetConfig)?)?;
        let resp: IpcResponse = serde_json::from_slice(&read_packet(&mut s)?)?;
        match resp {
            IpcResponse::Config(c) => Ok(c),
            IpcResponse::Error(e) => Err(anyhow!(e)),
            _ => bail!("意外的 IPC 响应"),
        }
    }

    pub fn set_config(cfg: AppConfig) -> Result<()> {
        let mut s = Self::connect()?;
        write_packet(&mut s, &serde_json::to_vec(&IpcRequest::SetConfig(cfg))?)?;
        let _ = read_packet(&mut s)?;
        Ok(())
    }

    pub fn set_autostart(enable: bool) -> Result<String> {
        let mut s = Self::connect()?;
        write_packet(
            &mut s,
            &serde_json::to_vec(&IpcRequest::SetAutoStart(enable))?,
        )?;
        let resp: IpcResponse = serde_json::from_slice(&read_packet(&mut s)?)?;
        match resp {
            IpcResponse::Message(msg) => Ok(msg),
            IpcResponse::Ok => Ok(if enable {
                "已开启开机自启".to_string()
            } else {
                "已取消开机自启".to_string()
            }),
            IpcResponse::Error(e) => Err(anyhow!(e)),
            _ => bail!("意外的 IPC 响应"),
        }
    }

    pub fn reconnect() -> Result<()> {
        let mut s = Self::connect()?;
        write_packet(&mut s, &serde_json::to_vec(&IpcRequest::Reconnect)?)?;
        let _ = read_packet(&mut s)?;
        Ok(())
    }

    pub fn shutdown_daemon() -> Result<()> {
        let mut s = Self::connect()?;
        write_packet(&mut s, &serde_json::to_vec(&IpcRequest::ShutdownDaemon)?)?;
        let _ = read_packet(&mut s)?;
        Ok(())
    }

    pub fn get_state(last_preview_id: u64) -> Result<(StatusSnapshot, Option<Vec<u8>>)> {
        let mut s = Self::connect()?;
        write_packet(
            &mut s,
            &serde_json::to_vec(&IpcRequest::GetState { last_preview_id })?,
        )?;
        let resp: IpcResponse = serde_json::from_slice(&read_packet(&mut s)?)?;
        match resp {
            IpcResponse::State {
                status,
                has_preview_bytes,
            } => {
                let rgb = if has_preview_bytes {
                    let bytes = read_packet(&mut s)?;
                    if bytes.len() == RGB_LEN {
                        Some(bytes)
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok((status, rgb))
            }
            IpcResponse::Error(e) => Err(anyhow!(e)),
            _ => bail!("意外的 IPC 响应"),
        }
    }
}
