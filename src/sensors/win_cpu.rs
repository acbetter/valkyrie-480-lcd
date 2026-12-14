//! User-mode Windows CPU usage, true boost clock (via PDH % Processor Performance),
//! CPU model name, and RAM usage.

use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
};
use windows::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ProcessorPowerInformation {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

pub struct WinCpuSensor {
    pub cpu_name: String,
    base_mhz: u32,
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    pdh_query: PDH_HQUERY,
    pdh_perf_counter: PDH_HCOUNTER,
}

unsafe impl Send for WinCpuSensor {}

impl Drop for WinCpuSensor {
    fn drop(&mut self) {
        if !self.pdh_query.is_invalid() {
            unsafe {
                let _ = PdhCloseQuery(self.pdh_query);
            }
        }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_cpu_name_and_base_mhz() -> (String, u32) {
    let mut name = "CPU".to_string();
    let mut reg_mhz = 0u32;

    unsafe {
        let subkey: Vec<u16> =
            "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0\0"
                .encode_utf16()
                .collect();
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let val_name: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();
            let mut buf = [0u8; 256];
            let mut size = buf.len() as u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            )
            .is_ok()
            {
                let u16s: Vec<u16> = buf[..size as usize]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&v| v != 0)
                    .collect();
                let s = String::from_utf16_lossy(&u16s).trim().to_string();
                if !s.is_empty() {
                    name = s;
                }
            }

            let mhz_name: Vec<u16> = "~MHz\0".encode_utf16().collect();
            let mut mhz_val = 0u32;
            let mut mhz_size = std::mem::size_of::<u32>() as u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(mhz_name.as_ptr()),
                None,
                None,
                Some(&mut mhz_val as *mut u32 as *mut u8),
                Some(&mut mhz_size),
            )
            .is_ok()
            {
                reg_mhz = mhz_val;
            }
            let _ = RegCloseKey(hkey);
        }
    }

    // Fallback/refine base MHz via CallNtPowerInformation
    let power_mhz = read_power_info_max_mhz().unwrap_or(0);
    let base_mhz = if power_mhz > 0 { power_mhz } else { reg_mhz.max(1000) };
    (name, base_mhz)
}

fn read_power_info_max_mhz() -> Option<u32> {
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(16)
        .clamp(1, 256);
    let mut infos = vec![ProcessorPowerInformation::default(); logical_cpus];
    let bytes = (infos.len() * std::mem::size_of::<ProcessorPowerInformation>()) as u32;
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(infos.as_mut_ptr() as *mut c_void),
            bytes,
        )
    };
    if status.0 == 0 && !infos.is_empty() && infos[0].max_mhz > 0 {
        Some(infos[0].max_mhz)
    } else {
        None
    }
}

impl WinCpuSensor {
    pub fn new() -> Self {
        let (cpu_name, base_mhz) = read_cpu_name_and_base_mhz();

        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe {
            let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
        }

        let mut pdh_query = PDH_HQUERY::default();
        let mut pdh_perf_counter = PDH_HCOUNTER::default();
        unsafe {
            if PdhOpenQueryW(None, 0, &mut pdh_query) == 0 {
                let path: Vec<u16> =
                    "\\Processor Information(_Total)\\% Processor Performance\0"
                        .encode_utf16()
                        .collect();
                if PdhAddEnglishCounterW(pdh_query, PCWSTR(path.as_ptr()), 0, &mut pdh_perf_counter)
                    == 0
                {
                    let _ = PdhCollectQueryData(pdh_query);
                } else {
                    let _ = PdhCloseQuery(pdh_query);
                    pdh_query = PDH_HQUERY::default();
                    pdh_perf_counter = PDH_HCOUNTER::default();
                }
            }
        }

        Self {
            cpu_name,
            base_mhz,
            prev_idle: filetime_to_u64(idle),
            prev_kernel: filetime_to_u64(kernel),
            prev_user: filetime_to_u64(user),
            pdh_query,
            pdh_perf_counter,
        }
    }

    pub fn poll_cpu_load_pct(&mut self) -> f32 {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let i = filetime_to_u64(idle);
        let k = filetime_to_u64(kernel);
        let u = filetime_to_u64(user);

        let di = i.saturating_sub(self.prev_idle);
        let dk = k.saturating_sub(self.prev_kernel);
        let du = u.saturating_sub(self.prev_user);
        self.prev_idle = i;
        self.prev_kernel = k;
        self.prev_user = u;

        let total = dk.saturating_add(du);
        if total == 0 {
            return 0.0;
        }
        let busy = total.saturating_sub(di);
        ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }

    pub fn poll_cpu_clock_mhz(&self) -> u32 {
        if !self.pdh_query.is_invalid() && !self.pdh_perf_counter.is_invalid() {
            unsafe {
                if PdhCollectQueryData(self.pdh_query) == 0 {
                    let mut val = PDH_FMT_COUNTERVALUE::default();
                    if PdhGetFormattedCounterValue(
                        self.pdh_perf_counter,
                        PDH_FMT_DOUBLE,
                        None,
                        &mut val,
                    ) == 0
                    {
                        let pct = val.Anonymous.doubleValue;
                        if pct > 5.0 && pct < 300.0 {
                            return ((self.base_mhz as f64) * (pct / 100.0)).round() as u32;
                        }
                    }
                }
            }
        }
        self.base_mhz
    }

    pub fn poll_memory(&self) -> (f32, f32, f32) {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
            let total_gb = status.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0);
            let avail_gb = status.ullAvailPhys as f64 / (1024.0 * 1024.0 * 1024.0);
            let used_gb = (total_gb - avail_gb).max(0.0);
            (used_gb as f32, total_gb as f32, status.dwMemoryLoad as f32)
        } else {
            (0.0, 0.0, 0.0)
        }
    }
}
