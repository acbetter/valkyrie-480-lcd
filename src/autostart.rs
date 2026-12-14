//! Windows autostart management + elevation detection.
//!
//! - When elevated (Administrator): registers a Scheduled Task (`Valkyrie480Driver`) with
//!   `/rl highest` so the driver launches on logon with PawnIO access and ZERO UAC prompt.
//! - When non-elevated: falls back to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use anyhow::{Context, Result};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "Valkyrie480Driver";
const TASK_NAME: &str = "Valkyrie480Driver";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns true if the current process is running with Administrator elevation.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

fn has_run_key() -> bool {
    unsafe {
        let subkey = to_wide(RUN_SUBKEY);
        let name = to_wide(VALUE_NAME);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let res = RegQueryValueExW(hkey, PCWSTR(name.as_ptr()), None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        res
    }
}

pub fn has_elevated_task() -> bool {
    Command::new("schtasks")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/query", "/tn", TASK_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn is_enabled() -> bool {
    has_elevated_task() || has_run_key()
}

fn set_run_key(enable: bool, cmd_value: Option<&str>) -> Result<()> {
    unsafe {
        let subkey = to_wide(RUN_SUBKEY);
        let name = to_wide(VALUE_NAME);
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
        .ok()
        .context("打开注册表 Run 键失败")?;

        let result = if enable {
            let cmd = cmd_value.context("缺少启动命令")?;
            let wide = to_wide(cmd);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * std::mem::size_of::<u16>(),
            );
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .context("写入开机自启注册表项失败")
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        result
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn create_elevated_task(exe: &std::path::Path) -> bool {
    let exe_str = exe.to_string_lossy();
    let user_id = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !d.is_empty() && !u.is_empty() => format!("{d}\\{u}"),
        (_, Ok(u)) if !u.is_empty() => u,
        _ => String::new(),
    };

    if !user_id.is_empty() {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>Valkyrie 480x480 AIO LCD Driver (Highest Privilege)</Description>\r\n\
  </RegistrationInfo>\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
      <UserId>{user}</UserId>\r\n\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
      <UserId>{user}</UserId>\r\n\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>true</AllowHardTerminate>\r\n\
    <StartWhenAvailable>true</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>false</Hidden>\r\n\
    <RunOnlyIfIdle>false</RunOnlyIfIdle>\r\n\
    <WakeToRun>false</WakeToRun>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>7</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>{cmd}</Command>\r\n\
      <Arguments>--minimized</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
            user = xml_escape(&user_id),
            cmd = xml_escape(&exe_str),
        );

        let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
        utf16_bytes.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM
        for unit in xml.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }

        let tmp_xml = std::env::temp_dir().join(format!("vk480_task_{}.xml", std::process::id()));
        if std::fs::write(&tmp_xml, &utf16_bytes).is_ok() {
            let ok = Command::new("schtasks")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "/create",
                    "/tn",
                    TASK_NAME,
                    "/xml",
                    &tmp_xml.to_string_lossy(),
                    "/f",
                ])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            let _ = std::fs::remove_file(&tmp_xml);
            if ok {
                return true;
            }
        }
    }

    // Fallback to simple /tr if XML import failed for any reason
    let cmd = format!("\"{}\" --minimized", exe.display());
    Command::new("schtasks")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "/create",
            "/tn",
            TASK_NAME,
            "/tr",
            &cmd,
            "/sc",
            "onlogon",
            "/rl",
            "highest",
            "/f",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// If running elevated and a legacy non-elevated Run key exists, seamlessly upgrade it
/// to the highest-privilege Scheduled Task so future logins require no UAC prompt.
pub fn upgrade_to_elevated_if_needed() {
    if is_elevated() && has_run_key() {
        if let Ok(msg) = set_enabled(true) {
            tracing::info!("自启项已自动升级: {msg}");
        }
    }
}

/// Enable or disable autostart.
/// Returns a human-readable status message describing the mode applied.
pub fn set_enabled(enable: bool) -> Result<String> {
    if !enable {
        let _ = set_run_key(false, None);
        let _ = Command::new("schtasks")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/delete", "/tn", TASK_NAME, "/f"])
            .output();
        return Ok("已取消开机自启".to_string());
    }

    let exe = std::env::current_exe().context("获取当前程序路径失败")?;
    let cmd = format!("\"{}\" --minimized", exe.display());

    // When running elevated, prefer a highest-privilege Scheduled Task (no UAC popup on logon + PawnIO works!)
    if is_elevated() && create_elevated_task(&exe) {
        // Remove standard Run key to avoid launching twice
        let _ = set_run_key(false, None);
        return Ok("已开启开机自启 (最高权限免 UAC 计划任务)".to_string());
    }

    set_run_key(true, Some(&cmd))?;
    Ok("已开启开机自启 (普通权限，如需开机读 CPU 温度请以管理员开启)".to_string())
}

/// Launch current exe elevated via UAC (`ShellExecuteW("runas")`) with optional arguments.
pub fn spawn_self_elevated(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let verb = to_wide("runas");
    let file = to_wide(&exe.to_string_lossy());
    let params = to_wide(args);
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            if args.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(params.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (ret.0 as isize) > 32
}
