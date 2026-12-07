//! 平台兼容：Windows HKCU Run / macOS LaunchAgent，以及旧版同名单实例互斥体。

use anyhow::{bail, Result};
#[cfg(target_os = "macos")]
use std::path::PathBuf;

#[cfg(windows)]
const RUN_VALUE_NAME: &str = "LiLink";
#[cfg(windows)]
const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn run_value_name() -> String {
    // 仅自动化验证时隔离注册表项；正式运行仍使用旧版的 LiLink。
    std::env::var("LILINK_RUN_VALUE_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| RUN_VALUE_NAME.to_string())
}

#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    use winreg::enums::*;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey_with_flags(RUN_KEY_PATH, KEY_QUERY_VALUE)
        .and_then(|k| k.get_value::<String, _>(run_value_name()))
        .is_ok()
}

#[cfg(windows)]
pub fn set_autostart_enabled(on: bool) -> Result<()> {
    use winreg::enums::*;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey_with_flags(RUN_KEY_PATH, KEY_SET_VALUE | KEY_QUERY_VALUE)?;
    if !on {
        match key.delete_value(run_value_name()) {
            Ok(()) => {}
            Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let command = format!("\"{}\" --autostart", exe.display());
    key.set_value(run_value_name(), &command)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn plist_path() -> Result<PathBuf> {
    let home = std::env::var("HOME")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join("com.liyou.lilink.plist"))
}

#[cfg(target_os = "macos")]
pub fn autostart_enabled() -> bool {
    plist_path().map(|p| p.exists()).unwrap_or(false)
}

#[cfg(target_os = "macos")]
pub fn set_autostart_enabled(on: bool) -> Result<()> {
    let path = plist_path()?;
    if !on {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let xml_escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.liyou.lilink</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--autostart</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#,
        xml_escape(&exe.to_string_lossy())
    );
    std::fs::write(path, plist)?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn autostart_enabled() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_autostart_enabled(_on: bool) -> Result<()> {
    Ok(())
}

/// 启动时与旧版一致：从未设置过偏好时默认开启，并按当前 exe 路径刷新启动项。
pub fn ensure_autostart() -> Result<()> {
    match crate::config::load_autostart_pref() {
        None | Some(true) => set_autostart_enabled(true),
        Some(false) if autostart_enabled() => set_autostart_enabled(false),
        Some(false) => Ok(()),
    }
}

/// 返回互斥体句柄。若旧版或新版已在运行，则返回 None。
/// 句柄必须由调用方保活至进程退出。
#[cfg(windows)]
fn instance_suffix() -> String {
    if !crate::config::release_mode() {
        if let Ok(value) = std::env::var("LILINK_INSTANCE_TEST") {
            if value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return value;
            }
        }
    }
    String::new()
}

#[cfg(windows)]
pub fn acquire_single_instance() -> Option<isize> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = format!("LiYouP2P-GUI-SingleInstance{}\0", instance_suffix())
        .encode_utf16()
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
        if handle.is_null() {
            return Some(0); // 创建失败不阻止启动
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 只把它当作“暂时未取得启动权”，不能保留这个临时句柄。
            // 否则本进程后续每次 CreateMutex 都会继续得到 ALREADY_EXISTS，
            // 旧实例退出后也无法通过重试接管。
            let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(handle as isize)
    }
}

#[cfg(target_os = "macos")]
fn mac_socket_path() -> Result<PathBuf> {
    Ok(crate::config::data_dir().join("run").join("show.sock"))
}

#[cfg(target_os = "macos")]
static MAC_INSTANCE_LISTENER: std::sync::OnceLock<std::os::unix::net::UnixListener> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
pub fn acquire_single_instance() -> Option<isize> {
    use std::os::unix::net::UnixListener;

    let path = mac_socket_path().ok()?;
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return Some(0); // 目录不可用时不阻止启动。
        }
    }
    match UnixListener::bind(&path) {
        Ok(listener) => {
            let _ = MAC_INSTANCE_LISTENER.set(listener);
            Some(0)
        }
        Err(_) => {
            // 残留的 socket 文件可以清理；仍能连接说明已有健康实例。
            use std::os::unix::net::UnixStream;
            if UnixStream::connect(&path).is_ok() {
                return None;
            }
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(listener) => {
                    let _ = MAC_INSTANCE_LISTENER.set(listener);
                    Some(0)
                }
                Err(_) => None,
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn start_show_wake_listener(on_show: impl Fn() + Send + 'static) {
    use std::io::Read;

    let Some(listener) = MAC_INSTANCE_LISTENER.get().and_then(|l| l.try_clone().ok()) else {
        return;
    };
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut byte = [0u8; 1];
            if stream.read(&mut byte).unwrap_or(0) == 1 && byte[0] == 1 {
                on_show();
            }
        }
    });
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn acquire_single_instance() -> Option<isize> {
    Some(0)
}

#[cfg(windows)]
const SHOW_WAKE_EVENT: &str = "Local\\LiYouP2P-GUI-ShowMainWindow";

#[cfg(windows)]
pub fn create_show_wake_event() -> Option<isize> {
    use windows_sys::Win32::System::Threading::CreateEventW;
    let name: Vec<u16> = format!("{}{}\0", SHOW_WAKE_EVENT, instance_suffix())
        .encode_utf16()
        .collect();
    unsafe {
        let handle = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        if handle.is_null() {
            None
        } else {
            Some(handle as isize)
        }
    }
}

#[cfg(windows)]
pub fn wait_for_show_wake_event(handle: isize) -> bool {
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    if handle == 0 {
        return false;
    }
    unsafe { WaitForSingleObject(handle as _, INFINITE) == 0 }
}

#[cfg(not(windows))]
pub fn create_show_wake_event() -> Option<isize> {
    None
}

#[cfg(target_os = "macos")]
pub fn signal_show_wake_event() -> bool {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    (|| -> std::io::Result<()> {
        let mut stream = UnixStream::connect(mac_socket_path().map_err(std::io::Error::other)?)?;
        stream.write_all(&[1])?;
        Ok(())
    })()
    .is_ok()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn signal_show_wake_event() -> bool {
    false
}

#[cfg(windows)]
pub fn signal_show_wake_event() -> bool {
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    let name: Vec<u16> = format!("{}{}\0", SHOW_WAKE_EVENT, instance_suffix())
        .encode_utf16()
        .collect();
    unsafe {
        let handle = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        let ok = SetEvent(handle) != 0;
        let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
        ok
    }
}

#[cfg(windows)]
fn notify_existing_instance() -> bool {
    // 先兼容旧版通知窗口；新版同时监听同名唤醒事件。
    // 旧版窗口可能正在处理恢复，因此即使事件存在也发送一次非阻塞超时通知。
    let mut notified = signal_show_wake_event();
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
    };
    const SI_COPYDATA_MAGIC: usize = 0x4C50324B;
    let class: Vec<u16> = "LiYouP2PSINotifyWnd\0".encode_utf16().collect();
    unsafe {
        let hwnd = FindWindowExW(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            class.as_ptr(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return notified;
        }
        // 旧版通知窗口按 JSON 字符串数组解析；不能使用 NUL 拼接。
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&args).unwrap_or_else(|_| b"[]".to_vec());
        #[repr(C)]
        struct CopyData {
            dw_data: usize,
            cb_data: u32,
            lp_data: *const u8,
        }
        let data = CopyData {
            dw_data: SI_COPYDATA_MAGIC,
            cb_data: bytes.len() as u32,
            lp_data: bytes.as_ptr(),
        };
        let mut result = 0usize;
        if SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            &data as *const _ as isize,
            SMTO_ABORTIFHUNG,
            3000,
            &mut result,
        ) != 0
        {
            notified = true;
        }
        notified
    }
}

#[cfg(target_os = "macos")]
fn notify_existing_instance() -> bool {
    signal_show_wake_event()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn notify_existing_instance() -> bool {
    false
}

#[cfg(windows)]
fn find_instance_window() -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW};
    // 新版主窗口即使隐藏到托盘也仍然存在；旧版另有专用 WM_COPYDATA 通知窗口。
    // 两者都要检查，否则旧版健康运行时会被误判为“无窗口的升级残留”。
    let class: Vec<u16> = "LiYouP2PSINotifyWnd\0".encode_utf16().collect();
    unsafe {
        let old = FindWindowExW(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            class.as_ptr(),
            std::ptr::null(),
        );
        if !old.is_null() {
            return old;
        }
        let title: Vec<u16> = "励联 LiLink\0".encode_utf16().collect();
        FindWindowW(std::ptr::null(), title.as_ptr())
    }
}

#[cfg(windows)]
fn same_client_process(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut size)
                != 0;
        let _ = CloseHandle(process);
        if !ok {
            return false;
        }
        String::from_utf16_lossy(&path[..size as usize])
            .rsplit(['\\', '/'])
            .next()
            .map(|name| {
                name.eq_ignore_ascii_case("LiYouP2P.exe")
                    || name.eq_ignore_ascii_case("LiYouP2P-Slint.exe")
                    || name.eq_ignore_ascii_case("lilink-slint.exe")
            })
            .unwrap_or(false)
    }
}

#[cfg(windows)]
fn existing_instance_responsive() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsHungAppWindow};
    let hwnd = find_instance_window();
    if hwnd.is_null() || unsafe { IsHungAppWindow(hwnd) != 0 } {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    same_client_process(pid)
}

#[cfg(target_os = "macos")]
fn existing_instance_responsive() -> bool {
    use std::os::unix::net::UnixStream;
    mac_socket_path()
        .map(|path| UnixStream::connect(path).is_ok())
        .unwrap_or(false)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn existing_instance_responsive() -> bool {
    false
}

pub fn check_single_instance() -> Result<Option<isize>> {
    if std::env::var("LILINK_ALLOW_MULTI").ok().as_deref() == Some("1") {
        return Ok(Some(0));
    }
    match acquire_single_instance() {
        Some(h) => {
            crate::diag::log("单实例检查：已取得启动权");
            Ok(Some(h))
        }
        None => {
            // 健康的首实例即使隐藏到托盘，窗口仍然存在；此时立即唤醒并退出。
            crate::diag::log("单实例检查：已有实例，检查窗口状态");
            if existing_instance_responsive() {
                let _ = notify_existing_instance();
                crate::diag::log("单实例检查：已唤醒现有实例，本实例退出");
                return Ok(None);
            }
            // 升级器可能在旧进程完全退出前就拉起新版。此时旧通知窗口可能已销毁，
            // 短暂等待旧进程释放互斥体，不能把正常的升级重启误报为启动失败。
            crate::diag::log("单实例检查：暂未找到可唤醒窗口，等待旧实例退出");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if let Some(handle) = acquire_single_instance() {
                    crate::diag::log("单实例检查：等待后取得启动权");
                    return Ok(Some(handle));
                }
            }
            // 与旧版一致：确认无响应的是同一客户端后，结束其进程树并接管。
            if hang_takeover() {
                if let Some(handle) = acquire_single_instance() {
                    crate::diag::log("单实例检查：无响应旧实例已结束，接管启动");
                    return Ok(Some(handle));
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                if let Some(handle) = acquire_single_instance() {
                    return Ok(Some(handle));
                }
            }
            crate::diag::log("单实例检查：等待和接管均失败，显示诊断提示");
            bail!("励联已在运行，请从任务栏或系统托盘打开");
        }
    }
}

#[cfg(windows)]
fn hang_takeover() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HWND};
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsHungAppWindow};
    unsafe {
        let hwnd = find_instance_window();
        if hwnd.is_null() || IsHungAppWindow(hwnd as HWND) == 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd as HWND, &mut pid);
        if pid == 0 || pid == std::process::id() || !same_client_process(pid) {
            crate::diag::log(format!("单实例检查：拒绝结束非励联或未知进程 pid={pid}"));
            return false;
        }
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if process.is_null() {
            return false;
        }
        let ok = TerminateProcess(process, 1) != 0;
        let _ = CloseHandle(process);
        crate::diag::log(format!("单实例检查：结束无响应旧进程 pid={pid} ok={ok}"));
        ok
    }
}

#[cfg(not(windows))]
fn hang_takeover() -> bool {
    false
}
