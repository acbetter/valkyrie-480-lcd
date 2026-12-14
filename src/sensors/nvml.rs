//! Lightweight dynamic NVML loader (`nvml.dll`) for NVIDIA GPUs (zero external crate/driver needed).

use anyhow::{anyhow, bail, Result};
use std::ffi::{c_char, c_uint, c_void, CStr};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type NvmlReturn = i32;
type NvmlDevice = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type FnInit = unsafe extern "C" fn() -> NvmlReturn;
type FnShutdown = unsafe extern "C" fn() -> NvmlReturn;
type FnGetHandle = unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn;
type FnGetName = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn;
type FnGetTemp = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type FnGetUtil = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;
type FnGetClock = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type FnGetMem = unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn;
type FnGetPower = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;

#[derive(Debug, Clone, Default)]
pub struct GpuReading {
    pub name: String,
    pub temp_c: Option<f32>,
    pub load_pct: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub vram_used_mb: Option<u32>,
    pub vram_total_mb: Option<u32>,
    pub power_w: Option<f32>,
}

pub struct NvmlSensor {
    dll: HMODULE,
    device: NvmlDevice,
    name: String,
    fn_shutdown: FnShutdown,
    fn_get_temp: FnGetTemp,
    fn_get_util: FnGetUtil,
    fn_get_clock: FnGetClock,
    fn_get_mem: FnGetMem,
    fn_get_power: FnGetPower,
}

unsafe impl Send for NvmlSensor {}

impl Drop for NvmlSensor {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.fn_shutdown)();
            let _ = FreeLibrary(self.dll);
        }
    }
}

fn sym<T>(dll: HMODULE, name: &CStr) -> Result<T> {
    unsafe {
        let p = GetProcAddress(dll, PCSTR(name.as_ptr() as *const u8))
            .ok_or_else(|| anyhow!("nvml 缺少符号 {:?}", name))?;
        Ok(std::mem::transmute_copy(&p))
    }
}

impl NvmlSensor {
    pub fn try_open() -> Result<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];
        let mut dll = None;
        for c in candidates {
            let wide: Vec<u16> = c.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(m) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                dll = Some(m);
                break;
            }
        }
        let dll = dll.ok_or_else(|| anyhow!("未找到 nvml.dll"))?;

        let fn_init: FnInit = sym(dll, c"nvmlInit_v2").or_else(|_| sym(dll, c"nvmlInit"))?;
        let fn_shutdown: FnShutdown = sym(dll, c"nvmlShutdown")?;
        let fn_get_handle: FnGetHandle = sym(dll, c"nvmlDeviceGetHandleByIndex_v2")
            .or_else(|_| sym(dll, c"nvmlDeviceGetHandleByIndex"))?;
        let fn_get_name: FnGetName = sym(dll, c"nvmlDeviceGetName")?;
        let fn_get_temp: FnGetTemp = sym(dll, c"nvmlDeviceGetTemperature")?;
        let fn_get_util: FnGetUtil = sym(dll, c"nvmlDeviceGetUtilizationRates")?;
        let fn_get_clock: FnGetClock = sym(dll, c"nvmlDeviceGetClockInfo")?;
        let fn_get_mem: FnGetMem = sym(dll, c"nvmlDeviceGetMemoryInfo")?;
        let fn_get_power: FnGetPower = sym(dll, c"nvmlDeviceGetPowerUsage")?;

        if unsafe { fn_init() } != 0 {
            unsafe {
                let _ = FreeLibrary(dll);
            }
            bail!("nvmlInit 失败");
        }

        let mut device: NvmlDevice = std::ptr::null_mut();
        if unsafe { fn_get_handle(0, &mut device) } != 0 || device.is_null() {
            unsafe {
                let _ = fn_shutdown();
                let _ = FreeLibrary(dll);
            }
            bail!("nvmlDeviceGetHandleByIndex(0) 失败");
        }

        let mut name_buf = [0 as c_char; 96];
        let name = if unsafe { fn_get_name(device, name_buf.as_mut_ptr(), name_buf.len() as u32) } == 0 {
            unsafe { CStr::from_ptr(name_buf.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_string()
        } else {
            "NVIDIA GPU".to_string()
        };

        tracing::info!("NVML 初始化成功: {}", name);
        Ok(Self {
            dll,
            device,
            name,
            fn_shutdown,
            fn_get_temp,
            fn_get_util,
            fn_get_clock,
            fn_get_mem,
            fn_get_power,
        })
    }

    pub fn poll(&self) -> GpuReading {
        let mut r = GpuReading {
            name: self.name.clone(),
            ..Default::default()
        };

        unsafe {
            let mut temp = 0u32;
            if (self.fn_get_temp)(self.device, 0, &mut temp) == 0 {
                r.temp_c = Some(temp as f32);
            }
            let mut util = NvmlUtilization::default();
            if (self.fn_get_util)(self.device, &mut util) == 0 {
                r.load_pct = Some(util.gpu as f32);
            }
            let mut clock = 0u32;
            if (self.fn_get_clock)(self.device, 0, &mut clock) == 0 {
                r.clock_mhz = Some(clock);
            }
            let mut mem = NvmlMemory::default();
            if (self.fn_get_mem)(self.device, &mut mem) == 0 {
                r.vram_used_mb = Some((mem.used / (1024 * 1024)) as u32);
                r.vram_total_mb = Some((mem.total / (1024 * 1024)) as u32);
            }
            let mut mw = 0u32;
            if (self.fn_get_power)(self.device, &mut mw) == 0 {
                r.power_w = Some(mw as f32 / 1000.0);
            }
        }

        r
    }
}
