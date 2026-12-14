use crate::protocol::{
    decode_response, encode_request, frame_transfer_plan, parse_screen_info, ScreenInfo,
    CMD_BRIGHTNESS, CMD_FRAME, CMD_HEARTBEAT, CMD_HELLO, CMD_SCREEN_INFO, EP_IN, EP_OUT,
    FRAME_BYTES, HEARTBEAT_MAGIC, HELLO_MAGIC, PIXEL_FMT_BGR565, PRODUCT_ID, RESPONSE_BUF_SIZE,
    SCREEN_HEIGHT, SCREEN_WIDTH, VENDOR_ID,
};
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::{Condvar, Mutex, RwLock};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::Usb::{
    WinUsb_AbortPipe, WinUsb_Free, WinUsb_Initialize, WinUsb_ReadPipe, WinUsb_ResetPipe,
    WinUsb_SetPipePolicy, WinUsb_WritePipe, AUTO_CLEAR_STALL, PIPE_TRANSFER_TIMEOUT,
    SHORT_PACKET_TERMINATE, WINUSB_INTERFACE_HANDLE,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_NO_MORE_ITEMS, ERROR_SHARING_VIOLATION,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

/// {D6A0CF3F-3825-4BD5-BB19-AAE43828058C}
const VALKYRIE_WINUSB_GUID: GUID = GUID::from_u128(0xD6A0CF3F_3825_4BD5_BB19_AAE43828058C);

const WRITE_TIMEOUT_MS: u32 = 1500;
const READ_TIMEOUT_MS: u32 = 800;
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(950);
const MAX_SKIP_ANSWERS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    BusyByOtherApp,
    Recovering,
}

impl ConnectionState {
    pub fn label(&self) -> &'static str {
        match self {
            ConnectionState::Disconnected => "未连接",
            ConnectionState::Connecting => "正在连接...",
            ConnectionState::Connected => "已连接",
            ConnectionState::BusyByOtherApp => "设备被占用 (请先关闭 Myth.Cool)",
            ConnectionState::Recovering => "通信抖动，正在无感自愈...",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceStatus {
    pub state: ConnectionState,
    pub screen_info: Option<ScreenInfo>,
    pub device_path: Option<String>,
    pub frames_sent: u64,
    pub heartbeats_sent: u64,
    pub soft_recoveries: u64,
    pub reconnects: u64,
    pub actual_fps: f32,
    pub last_frame_ms: f32,
    pub last_error: Option<String>,
}

impl Default for DeviceStatus {
    fn default() -> Self {
        Self {
            state: ConnectionState::Disconnected,
            screen_info: None,
            device_path: None,
            frames_sent: 0,
            heartbeats_sent: 0,
            soft_recoveries: 0,
            reconnects: 0,
            actual_fps: 0.0,
            last_frame_ms: 0.0,
            last_error: None,
        }
    }
}

#[derive(Debug)]
enum OpenError {
    NotFound,
    Busy(String),
    Other(anyhow::Error),
}

struct WinUsbDevice {
    file_handle: HANDLE,
    usb_handle: WINUSB_INTERFACE_HANDLE,
    path: String,
    short_pkt_terminate: bool,
}

// WinUSB handles are used strictly by the single dedicated USB worker thread.
unsafe impl Send for WinUsbDevice {}

impl Drop for WinUsbDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = WinUsb_Free(self.usb_handle);
            let _ = CloseHandle(self.file_handle);
        }
    }
}

impl WinUsbDevice {
    fn enumerate_paths() -> Result<Vec<String>> {
        unsafe {
            let dev_info = SetupDiGetClassDevsW(
                Some(&VALKYRIE_WINUSB_GUID),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
            .context("SetupDiGetClassDevsW 失败")?;

            let mut paths = Vec::new();
            let mut index = 0u32;

            loop {
                let mut if_data = SP_DEVICE_INTERFACE_DATA {
                    cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..Default::default()
                };

                if SetupDiEnumDeviceInterfaces(
                    dev_info,
                    None,
                    &VALKYRIE_WINUSB_GUID,
                    index,
                    &mut if_data,
                )
                .is_err()
                {
                    let err = GetLastError();
                    if err == ERROR_NO_MORE_ITEMS {
                        break;
                    }
                    break;
                }
                index += 1;

                let mut required_size = 0u32;
                let _ = SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &if_data,
                    None,
                    0,
                    Some(&mut required_size),
                    None,
                );
                if required_size == 0 {
                    continue;
                }

                let mut buf = vec![0u8; required_size as usize];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

                if SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &if_data,
                    Some(detail),
                    required_size,
                    None,
                    None,
                )
                .is_ok()
                {
                    let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                    let mut len = 0usize;
                    while *path_ptr.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(path_ptr, len);
                    let path = String::from_utf16_lossy(slice);
                    let lower = path.to_ascii_lowercase();
                    let vid_pat = format!("vid_{:04x}", VENDOR_ID);
                    let pid_pat = format!("pid_{:04x}", PRODUCT_ID);
                    if lower.contains(&vid_pat) && lower.contains(&pid_pat) {
                        paths.push(path);
                    }
                }
            }

            let _ = SetupDiDestroyDeviceInfoList(dev_info);
            Ok(paths)
        }
    }

    fn open_first() -> std::result::Result<Self, OpenError> {
        let paths = Self::enumerate_paths().map_err(OpenError::Other)?;
        let Some(path) = paths.into_iter().next() else {
            return Err(OpenError::NotFound);
        };

        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let file_handle = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            );

            let file_handle = match file_handle {
                Ok(h) if h != INVALID_HANDLE_VALUE => h,
                Ok(_) => return Err(OpenError::Other(anyhow!("CreateFileW 返回无效句柄"))),
                Err(e) => {
                    let code = GetLastError();
                    if code == ERROR_ACCESS_DENIED || code == ERROR_SHARING_VIOLATION {
                        return Err(OpenError::Busy(format!(
                            "设备被其他程序占用 (请先关闭官方 Myth.Cool): {e}"
                        )));
                    }
                    return Err(OpenError::Other(anyhow!("打开 WinUSB 设备失败: {e}")));
                }
            };

            let mut usb_handle = WINUSB_INTERFACE_HANDLE::default();
            if let Err(e) = WinUsb_Initialize(file_handle, &mut usb_handle) {
                let _ = CloseHandle(file_handle);
                let code = GetLastError();
                if code == ERROR_ACCESS_DENIED || code == ERROR_SHARING_VIOLATION {
                    return Err(OpenError::Busy(format!(
                        "WinUSB 初始化被占用拒绝 (请先关闭官方 Myth.Cool): {e}"
                    )));
                }
                return Err(OpenError::Other(anyhow!("WinUsb_Initialize 失败: {e}")));
            }

            let mut dev = Self {
                file_handle,
                usb_handle,
                path,
                short_pkt_terminate: false,
            };
            if let Err(e) = dev.configure_pipes() {
                return Err(OpenError::Other(e));
            }
            Ok(dev)
        }
    }

    fn configure_pipes(&mut self) -> Result<()> {
        unsafe {
            let out_timeout = WRITE_TIMEOUT_MS;
            WinUsb_SetPipePolicy(
                self.usb_handle,
                EP_OUT,
                PIPE_TRANSFER_TIMEOUT,
                std::mem::size_of::<u32>() as u32,
                &out_timeout as *const u32 as *const c_void,
            )
            .context("设置 EP_OUT 超时失败")?;

            let in_timeout = READ_TIMEOUT_MS;
            WinUsb_SetPipePolicy(
                self.usb_handle,
                EP_IN,
                PIPE_TRANSFER_TIMEOUT,
                std::mem::size_of::<u32>() as u32,
                &in_timeout as *const u32 as *const c_void,
            )
            .context("设置 EP_IN 超时失败")?;

            let auto_clear: u8 = 1;
            let _ = WinUsb_SetPipePolicy(
                self.usb_handle,
                EP_OUT,
                AUTO_CLEAR_STALL,
                1,
                &auto_clear as *const u8 as *const c_void,
            );
            let _ = WinUsb_SetPipePolicy(
                self.usb_handle,
                EP_IN,
                AUTO_CLEAR_STALL,
                1,
                &auto_clear as *const u8 as *const c_void,
            );

            self.set_short_packet_terminate(false)?;
        }
        Ok(())
    }

    fn set_short_packet_terminate(&mut self, enable: bool) -> Result<()> {
        if self.short_pkt_terminate == enable {
            return Ok(());
        }
        unsafe {
            let val: u8 = if enable { 1 } else { 0 };
            WinUsb_SetPipePolicy(
                self.usb_handle,
                EP_OUT,
                SHORT_PACKET_TERMINATE,
                1,
                &val as *const u8 as *const c_void,
            )
            .context("设置 SHORT_PACKET_TERMINATE 失败")?;
        }
        self.short_pkt_terminate = enable;
        Ok(())
    }

    fn reset_pipes(&mut self) {
        unsafe {
            let _ = WinUsb_AbortPipe(self.usb_handle, EP_OUT);
            let _ = WinUsb_AbortPipe(self.usb_handle, EP_IN);
            let _ = WinUsb_ResetPipe(self.usb_handle, EP_OUT);
            let _ = WinUsb_ResetPipe(self.usb_handle, EP_IN);
        }
    }

    fn write_bulk(&mut self, data: &[u8], terminate_with_zlp: bool) -> Result<()> {
        self.set_short_packet_terminate(terminate_with_zlp)?;
        let mut transferred = 0u32;
        unsafe {
            WinUsb_WritePipe(
                self.usb_handle,
                EP_OUT,
                data,
                Some(&mut transferred),
                None,
            )
            .with_context(|| format!("WinUsb_WritePipe 失败 (len={})", data.len()))?;
        }
        if transferred as usize != data.len() {
            bail!(
                "WinUsb_WritePipe 写入不完整: {}/{} bytes",
                transferred,
                data.len()
            );
        }
        Ok(())
    }

    fn read_bulk(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut transferred = 0u32;
        unsafe {
            WinUsb_ReadPipe(
                self.usb_handle,
                EP_IN,
                Some(buf),
                Some(&mut transferred),
                None,
            )
            .context("WinUsb_ReadPipe 失败")?;
        }
        Ok(transferred as usize)
    }

    fn ask(&mut self, cmd: u16, payload: &[u8]) -> Result<Vec<u8>> {
        let req = encode_request(cmd, payload);
        self.write_bulk(&req, false)?;

        let mut buf = [0u8; RESPONSE_BUF_SIZE];
        let mut last_len = 0usize;
        for _ in 0..MAX_SKIP_ANSWERS {
            last_len = self.read_bulk(&mut buf)?;
            if last_len >= 2 {
                let got_cmd = u16::from_le_bytes([buf[0], buf[1]]);
                if got_cmd == (cmd | 0x8000) {
                    break;
                }
                tracing::debug!(
                    "跳过旧命令响应 0x{:04X} (等待 0x{:04X})",
                    got_cmd,
                    cmd | 0x8000
                );
            }
        }
        decode_response(cmd, &buf[..last_len]).map_err(|e| anyhow!(e))
    }

    fn handshake(&mut self) -> Result<ScreenInfo> {
        let _ = self.ask(CMD_HELLO, &HELLO_MAGIC.to_le_bytes())?;
        let info_bytes = self.ask(CMD_SCREEN_INFO, &[])?;
        let info = parse_screen_info(&info_bytes).map_err(|e| anyhow!(e))?;
        if info.width != SCREEN_WIDTH
            || info.height != SCREEN_HEIGHT
            || info.pixel_format != PIXEL_FMT_BGR565
            || info.frame_size as usize != FRAME_BYTES
        {
            bail!(
                "面板参数不匹配: {}x{}, fmt=0x{:X}, size={}",
                info.width,
                info.height,
                info.pixel_format,
                info.frame_size
            );
        }
        // Keep hardware backlight full (100) and apply fine dimming in pixel LUT
        let _ = self.ask(CMD_BRIGHTNESS, &[100u8]);
        Ok(info)
    }

    fn send_heartbeat(&mut self) -> Result<()> {
        let _ = self.ask(CMD_HEARTBEAT, &HEARTBEAT_MAGIC.to_le_bytes())?;
        Ok(())
    }

    fn send_frame(&mut self, bgr565: &[u8]) -> Result<()> {
        if bgr565.len() != FRAME_BYTES {
            bail!("帧长度错误: {} != {}", bgr565.len(), FRAME_BYTES);
        }
        let _ = self.ask(CMD_FRAME, &(bgr565.len() as u32).to_le_bytes())?;
        for (chunk, need_zlp) in frame_transfer_plan(bgr565) {
            self.write_bulk(chunk, need_zlp)?;
        }
        Ok(())
    }
}

struct FrameSlot {
    seq: u64,
    data: Vec<u8>,
    force_reconnect: bool,
    backlight: Option<u8>,
}

/// Lock-free-feel single-slot mailbox: producer always overwrites with the latest frame,
/// so rendering or USB stalls never queue up stale frames or leak memory.
pub struct UsbController {
    mailbox: Arc<(Mutex<FrameSlot>, Condvar)>,
    status: Arc<RwLock<DeviceStatus>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl UsbController {
    pub fn start() -> Self {
        let mailbox = Arc::new((
            Mutex::new(FrameSlot {
                seq: 0,
                data: vec![0u8; FRAME_BYTES],
                force_reconnect: false,
                backlight: None,
            }),
            Condvar::new(),
        ));
        let status = Arc::new(RwLock::new(DeviceStatus::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let m_clone = Arc::clone(&mailbox);
        let s_clone = Arc::clone(&status);
        let stop_clone = Arc::clone(&stop);

        let worker = thread::Builder::new()
            .name("vk-usb-io".to_string())
            .spawn(move || usb_worker_loop(m_clone, s_clone, stop_clone))
            .expect("spawn vk-usb-io thread");

        Self {
            mailbox,
            status,
            stop,
            worker: Some(worker),
        }
    }

    /// Submit a complete 480x480 BGR565 frame (460,800 bytes).
    /// Non-blocking: overwrites any unsent older frame immediately.
    pub fn submit_frame(&self, bgr565: &[u8]) {
        if bgr565.len() != FRAME_BYTES {
            return;
        }
        let (lock, cvar) = &*self.mailbox;
        let mut slot = lock.lock();
        slot.data.clear();
        slot.data.extend_from_slice(bgr565);
        slot.seq = slot.seq.wrapping_add(1);
        cvar.notify_one();
    }

    pub fn set_hardware_backlight(&self, level: u8) {
        let (lock, cvar) = &*self.mailbox;
        let mut slot = lock.lock();
        slot.backlight = Some(level.min(100));
        cvar.notify_one();
    }

    pub fn request_reconnect(&self) {
        let (lock, cvar) = &*self.mailbox;
        let mut slot = lock.lock();
        slot.force_reconnect = true;
        cvar.notify_one();
    }

    pub fn status(&self) -> DeviceStatus {
        self.status.read().clone()
    }
}

impl Drop for UsbController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.mailbox.1.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn elevate_current_thread() {
    unsafe {
        if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) {
            tracing::warn!("提升 USB 线程优先级失败: {e}");
        } else {
            tracing::info!("USB 通信线程优先级已提升至 THREAD_PRIORITY_HIGHEST");
        }
    }
}

fn usb_worker_loop(
    mailbox: Arc<(Mutex<FrameSlot>, Condvar)>,
    status: Arc<RwLock<DeviceStatus>>,
    stop: Arc<AtomicBool>,
) {
    elevate_current_thread();

    let mut device: Option<WinUsbDevice> = None;
    let mut last_sent_seq: u64 = 0;
    let mut local_frame = vec![0u8; FRAME_BYTES];
    let mut has_frame = false;
    let mut last_io = Instant::now();
    let mut backoff_ms: u64 = 250;
    let mut fps_window_start = Instant::now();
    let mut fps_window_frames = 0u32;

    while !stop.load(Ordering::Relaxed) {
        // 1. Connect if disconnected
        if device.is_none() {
            {
                let mut st = status.write();
                if st.state != ConnectionState::BusyByOtherApp {
                    st.state = ConnectionState::Connecting;
                }
            }

            match WinUsbDevice::open_first() {
                Ok(mut dev) => match dev.handshake() {
                    Ok(info) => {
                        tracing::info!(
                            "已连接 Valkyrie 480x480 ({}x{}, fmt=0x{:X}, path={})",
                            info.width,
                            info.height,
                            info.pixel_format,
                            dev.path
                        );
                        let mut st = status.write();
                        st.state = ConnectionState::Connected;
                        st.screen_info = Some(info);
                        st.device_path = Some(dev.path.clone());
                        st.last_error = None;
                        if st.frames_sent > 0 {
                            st.reconnects += 1;
                        }
                        backoff_ms = 250;
                        last_io = Instant::now();
                        device = Some(dev);

                        // Immediately push the latest cached frame upon reconnect
                        if has_frame {
                            if let Some(ref mut d) = device {
                                let _ = d.send_frame(&local_frame);
                                last_io = Instant::now();
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("设备握手失败: {e:#}");
                        let mut st = status.write();
                        st.state = ConnectionState::Disconnected;
                        st.last_error = Some(format!("握手失败: {e:#}"));
                        drop(dev);
                        sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                        backoff_ms = (backoff_ms * 2).min(2000);
                        continue;
                    }
                },
                Err(OpenError::NotFound) => {
                    let mut st = status.write();
                    st.state = ConnectionState::Disconnected;
                    st.screen_info = None;
                    st.last_error = Some("未检测到 Valkyrie 480x480 (VID_374A PID_A005)".to_string());
                    sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(1500);
                    continue;
                }
                Err(OpenError::Busy(msg)) => {
                    let mut st = status.write();
                    st.state = ConnectionState::BusyByOtherApp;
                    st.last_error = Some(msg);
                    sleep_interruptible(&stop, Duration::from_millis(1000));
                    continue;
                }
                Err(OpenError::Other(e)) => {
                    tracing::warn!("打开设备异常: {e:#}");
                    let mut st = status.write();
                    st.state = ConnectionState::Disconnected;
                    st.last_error = Some(format!("{e:#}"));
                    sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(2000);
                    continue;
                }
            }
        }

        // 2. Wait for next frame, control command, or heartbeat deadline
        let (has_new_frame, force_reconnect, pending_backlight) = {
            let (lock, cvar) = &*mailbox;
            let mut slot = lock.lock();
            if slot.seq == last_sent_seq && !slot.force_reconnect && slot.backlight.is_none() {
                let elapsed = last_io.elapsed();
                let wait = HEARTBEAT_INTERVAL.saturating_sub(elapsed);
                if !wait.is_zero() {
                    cvar.wait_for(&mut slot, wait);
                }
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let force = slot.force_reconnect;
            slot.force_reconnect = false;
            let bl = slot.backlight.take();
            let got_frame = if slot.seq != last_sent_seq && slot.data.len() == FRAME_BYTES {
                local_frame.copy_from_slice(&slot.data);
                last_sent_seq = slot.seq;
                has_frame = true;
                true
            } else {
                false
            };
            (got_frame, force, bl)
        };

        if force_reconnect {
            tracing::info!("收到手动重连指令，重建 WinUSB 会话");
            device = None;
            backoff_ms = 200;
            continue;
        }

        let Some(dev) = device.as_mut() else {
            continue;
        };

        // 3. Apply hardware backlight update if requested
        if let Some(level) = pending_backlight {
            if let Err(e) = dev.ask(CMD_BRIGHTNESS, &[level]) {
                tracing::warn!("设置背光失败: {e:#}");
            }
        }

        // 4. Send frame or heartbeat, with soft pipe recovery before full reconnect
        let io_result = if has_new_frame {
            let t0 = Instant::now();
            let r = dev.send_frame(&local_frame);
            if r.is_ok() {
                let ms = t0.elapsed().as_secs_f32() * 1000.0;
                last_io = Instant::now();
                fps_window_frames += 1;
                let mut st = status.write();
                st.frames_sent += 1;
                st.last_frame_ms = ms;
                let win_elapsed = fps_window_start.elapsed().as_secs_f32();
                if win_elapsed >= 1.0 {
                    st.actual_fps = fps_window_frames as f32 / win_elapsed;
                    fps_window_frames = 0;
                    fps_window_start = Instant::now();
                }
            }
            r
        } else if last_io.elapsed() >= HEARTBEAT_INTERVAL {
            let r = dev.send_heartbeat();
            if r.is_ok() {
                last_io = Instant::now();
                let mut st = status.write();
                st.heartbeats_sent += 1;
                let win_elapsed = fps_window_start.elapsed().as_secs_f32();
                if win_elapsed >= 1.0 {
                    st.actual_fps = fps_window_frames as f32 / win_elapsed;
                    fps_window_frames = 0;
                    fps_window_start = Instant::now();
                }
            }
            r
        } else {
            Ok(())
        };

        if let Err(err) = io_result {
            tracing::warn!("USB 传输异常，启动软自愈 (ResetPipe + Hello): {err:#}");
            {
                let mut st = status.write();
                st.state = ConnectionState::Recovering;
                st.last_error = Some(format!("传输抖动: {err:#}"));
            }

            let mut recovered = false;
            for attempt in 1..=2 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                dev.reset_pipes();
                thread::sleep(Duration::from_millis(40 * attempt));
                if dev.ask(CMD_HELLO, &HELLO_MAGIC.to_le_bytes()).is_ok() {
                    if has_new_frame {
                        if dev.send_frame(&local_frame).is_ok() {
                            recovered = true;
                            break;
                        }
                    } else if dev.send_heartbeat().is_ok() {
                        recovered = true;
                        break;
                    }
                }
            }

            if recovered {
                tracing::info!("USB 管道软自愈成功，无需重启设备");
                last_io = Instant::now();
                let mut st = status.write();
                st.state = ConnectionState::Connected;
                st.soft_recoveries += 1;
                st.last_error = None;
            } else {
                tracing::warn!("软自愈未恢复，释放句柄并自动重连");
                device = None;
                let mut st = status.write();
                st.state = ConnectionState::Disconnected;
                st.last_error = Some(format!("断开待重连: {err:#}"));
                backoff_ms = 250;
            }
        }
    }

    // Do NOT send close/blank command on exit so the cooler falls back to its built-in image cleanly.
    drop(device);
}

fn sleep_interruptible(stop: &AtomicBool, total: Duration) {
    let start = Instant::now();
    while start.elapsed() < total && !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(50));
    }
}
