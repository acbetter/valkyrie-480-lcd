//! Direct AMD Ryzen (Zen 1 ~ Zen 5, Family 17h~1Ah, including Ryzen 7 9800X3D)
//! temperature & package power telemetry via signed PawnIO driver + AMDFamily17 module.

use anyhow::{anyhow, bail, Result};
use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;
use std::time::Instant;
use windows::core::{HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

const AMD_FAMILY17_BLOB: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");

const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
const MSR_PWR_UNIT: u64 = 0xC001_0299;
const MSR_PKG_ENERGY_STAT: u64 = 0xC001_029B;

type FnPawnIoOpen = unsafe extern "system" fn(*mut HANDLE) -> HRESULT;
type FnPawnIoLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> HRESULT;
type FnPawnIoExecute = unsafe extern "system" fn(
    HANDLE,
    *const c_char,
    *const u64,
    usize,
    *mut u64,
    usize,
    *mut usize,
) -> HRESULT;
type FnPawnIoClose = unsafe extern "system" fn(HANDLE) -> HRESULT;

pub struct PawnIoAmd {
    dll: HMODULE,
    handle: HANDLE,
    pci_mutex: Option<HANDLE>,
    fn_execute: FnPawnIoExecute,
    fn_close: FnPawnIoClose,
    energy_unit: f64,
    last_energy_raw: Option<(u32, Instant)>,
}

unsafe impl Send for PawnIoAmd {}

impl Drop for PawnIoAmd {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.fn_close)(self.handle);
            if let Some(m) = self.pci_mutex {
                let _ = CloseHandle(m);
            }
            let _ = FreeLibrary(self.dll);
        }
    }
}

fn find_pawnio_dll() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("PawnIO").join("PawnIOLib.dll"));
    }
    candidates.push(PathBuf::from(r"C:\Program Files\PawnIO\PawnIOLib.dll"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("PawnIOLib.dll"));
        }
    }
    candidates.push(PathBuf::from("PawnIOLib.dll"));
    candidates
}

fn load_symbol<T>(module: HMODULE, name: &CStr) -> Result<T> {
    unsafe {
        let proc = GetProcAddress(module, PCSTR(name.as_ptr() as *const u8))
            .ok_or_else(|| anyhow!("缺少导出函数 {:?}", name))?;
        Ok(std::mem::transmute_copy(&proc))
    }
}

impl PawnIoAmd {
    pub fn try_open() -> Result<Self> {
        let mut loaded_dll: Option<HMODULE> = None;
        for path in find_pawnio_dll() {
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(m) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                loaded_dll = Some(m);
                tracing::info!("已加载 PawnIOLib: {}", path.display());
                break;
            }
        }
        let dll = loaded_dll.ok_or_else(|| anyhow!("未找到 PawnIOLib.dll (未安装 PawnIO 驱动)"))?;

        let fn_open: FnPawnIoOpen = load_symbol(dll, c"pawnio_open")?;
        let fn_load: FnPawnIoLoad = load_symbol(dll, c"pawnio_load")?;
        let fn_execute: FnPawnIoExecute = load_symbol(dll, c"pawnio_execute")?;
        let fn_close: FnPawnIoClose = load_symbol(dll, c"pawnio_close")?;

        let mut handle = HANDLE::default();
        let hr = unsafe { fn_open(&mut handle) };
        if hr.is_err() || handle.is_invalid() || handle.0.is_null() {
            unsafe {
                let _ = FreeLibrary(dll);
            }
            bail!(
                "pawnio_open 失败 (HRESULT=0x{:08X}，若已安装 PawnIO 请以管理员身份运行本程序)",
                hr.0 as u32
            );
        }

        let hr = unsafe { fn_load(handle, AMD_FAMILY17_BLOB.as_ptr(), AMD_FAMILY17_BLOB.len()) };
        if hr.is_err() {
            unsafe {
                let _ = fn_close(handle);
                let _ = FreeLibrary(dll);
            }
            bail!(
                "加载 AMDFamily17 模块失败 (HRESULT=0x{:08X}，当前可能不是 AMD Zen 平台)",
                hr.0 as u32
            );
        }

        let pci_mutex = unsafe {
            let name: Vec<u16> = "Global\\Access_PCI\0".encode_utf16().collect();
            CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()
        };

        let mut me = Self {
            dll,
            handle,
            pci_mutex,
            fn_execute,
            fn_close,
            energy_unit: 0.0,
            last_energy_raw: None,
        };

        // Read energy unit from MSR_PWR_UNIT bits [12:8]: 0.5 ^ ESU Joules
        if let Ok(pwr_unit) = me.read_msr(MSR_PWR_UNIT) {
            let esu = ((pwr_unit >> 8) & 0x1F) as i32;
            if (1..=31).contains(&esu) {
                me.energy_unit = 0.5f64.powi(esu);
            }
        }
        if let Ok(raw) = me.read_msr(MSR_PKG_ENERGY_STAT) {
            me.last_energy_raw = Some((raw as u32, Instant::now()));
        }

        // Verify temperature read works
        let t = me.read_tctl_temp()?;
        tracing::info!("PawnIO AMD 传感器初始化成功，当前 Tctl = {:.1}°C", t);
        Ok(me)
    }

    fn execute(&self, name: &CStr, input: &[u64], output: &mut [u64]) -> Result<usize> {
        let mut ret_size = 0usize;
        let hr = unsafe {
            (self.fn_execute)(
                self.handle,
                name.as_ptr(),
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
                &mut ret_size,
            )
        };
        if hr.is_err() {
            bail!("pawnio_execute({:?}) 失败: 0x{:08X}", name, hr.0 as u32);
        }
        Ok(ret_size)
    }

    fn read_msr(&self, msr: u64) -> Result<u64> {
        let mut out = [0u64; 1];
        self.execute(c"ioctl_read_msr", &[msr], &mut out)?;
        Ok(out[0])
    }

    fn read_smn(&self, offset: u64) -> Result<u32> {
        let acquired = if let Some(m) = self.pci_mutex {
            unsafe { WaitForSingleObject(m, 50) == WAIT_OBJECT_0 }
        } else {
            false
        };

        let mut out = [0u64; 1];
        let res = self.execute(c"ioctl_read_smn", &[offset], &mut out);

        if acquired {
            if let Some(m) = self.pci_mutex {
                unsafe {
                    let _ = ReleaseMutex(m);
                }
            }
        }

        res?;
        Ok(out[0] as u32)
    }

    /// Read AMD Zen Tctl temperature (°C) from SMN 0x00059800 (THM_TCON_CUR_TMP).
    pub fn read_tctl_temp(&self) -> Result<f32> {
        let val = self.read_smn(SMN_THM_TCON_CUR_TMP)?;
        if val == 0 || val == u32::MAX {
            bail!("SMN 温度寄存器返回无效值: 0x{:08X}", val);
        }
        let raw = (val >> 21) & 0x7FF;
        let mut temp = (raw as f32) * 0.125;
        // Bit 19 indicates range adjustment (-49°C)
        if (val & (1 << 19)) != 0 {
            temp -= 49.0;
        }
        if !(-10.0..=135.0).contains(&temp) {
            bail!("SMN 温度超出合理范围: {:.1}°C (raw=0x{:08X})", temp, val);
        }
        Ok(temp)
    }

    /// Read AMD CPU Package Power (Watts) via MSR_PKG_ENERGY_STAT delta.
    pub fn read_package_power_w(&mut self) -> Option<f32> {
        if self.energy_unit <= 0.0 {
            return None;
        }
        let now_raw = self.read_msr(MSR_PKG_ENERGY_STAT).ok()? as u32;
        let now = Instant::now();
        let power = if let Some((prev_raw, prev_t)) = self.last_energy_raw {
            let dt = now.duration_since(prev_t).as_secs_f64();
            if dt >= 0.15 {
                let delta = now_raw.wrapping_sub(prev_raw) as f64;
                let watts = (delta * self.energy_unit) / dt;
                if (0.0..=500.0).contains(&watts) {
                    Some(watts as f32)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        self.last_energy_raw = Some((now_raw, now));
        power
    }
}

#[allow(dead_code)]
fn _keep_c_void(_: *const c_void) {}
