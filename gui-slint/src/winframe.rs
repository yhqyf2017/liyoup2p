//! 窗口底材：Windows 上由界面顶栏承担标题栏职责，并启用系统毛玻璃；
//! 其他平台保持系统标题栏和实色窗口。

#[cfg(windows)]
mod win {
    use crate::AppWindow;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    use slint::{ComponentHandle, Weak};
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{AdjustWindowRectEx, GetClientRect};

    // 与 ui/app.slint 的顶栏高度、窗口按钮尺寸保持一致（逻辑像素）。
    const TOOLBAR_HEIGHT: f32 = 48.0;
    const BUTTON_WIDTH: f32 = 46.0;
    const BUTTON_COUNT: f32 = 2.0;
    const SUBCLASS_ID: usize = 1;

    struct Frame {
        weak: Weak<AppWindow>,
        in_client: Cell<bool>,
        // 最小化/隐藏前的正常窗口矩形，用于系统把位置记成 -32000 时恢复。
        last_normal: Cell<Option<(i32, i32, i32, i32)>>,
    }

    thread_local! {
        static FRAME: RefCell<Option<Frame>> = RefCell::new(None);
    }

    pub fn supports_glass() -> bool {
        // 系统毛玻璃从 Windows 11 起提供。
        use winreg::enums::HKEY_LOCAL_MACHINE;
        let build = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
            .ok()
            .and_then(|value| value.parse::<u32>().ok());
        build.map_or(false, |build| build >= 22000)
    }

    pub fn install(ui: &AppWindow) {
        ui.on_minimize_window(minimize);
        ui.on_close_window(close);
        // 系统窗口要到事件循环开始后才创建；按间隔重试，尽早接管标题栏。
        install_when_ready(ui.as_weak(), vec![0, 16, 50, 150, 400, 1000]);
    }

    fn install_when_ready(weak: Weak<AppWindow>, delays: Vec<u64>) {
        let Some(ui) = weak.upgrade() else { return };
        let Some(hwnd) = hwnd_of(&ui) else {
            let (delay, rest) = match delays.split_first() {
                Some((delay, rest)) => (*delay, rest.to_vec()),
                None => return,
            };
            slint::Timer::single_shot(std::time::Duration::from_millis(delay), move || {
                install_when_ready(weak, rest);
            });
            return;
        };
        FRAME.with(|slot| {
            *slot.borrow_mut() = Some(Frame {
                weak: ui.as_weak(),
                in_client: Cell::new(true),
                last_normal: Cell::new(None),
            });
        });
        unsafe {
            SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0);
            crate::set_taskbar_icon(hwnd);
            // 通知系统重新计算客户区，标题栏随即由界面顶栏接管。
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            remember_normal_rect(hwnd);
        }
    }

    /// 启用系统毛玻璃；成功时界面才使用半透明材质。
    pub fn enable_glass(ui: &AppWindow) -> bool {
        if !supports_glass() {
            return false;
        }
        let Some(hwnd) = hwnd_of(ui) else { return false };
        #[repr(C)]
        struct Margins {
            left: i32,
            right: i32,
            top: i32,
            bottom: i32,
        }
        #[link(name = "dwmapi")]
        extern "system" {
            fn DwmExtendFrameIntoClientArea(hwnd: HWND, margins: *const Margins) -> i32;
        }
        let margins = Margins { left: 0, right: 0, top: 1, bottom: 0 };
        let backdrop: i32 = DWMSBT_TRANSIENTWINDOW;
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                &backdrop as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            ) == 0
        }
    }

    fn hwnd_of(ui: &AppWindow) -> Option<HWND> {
        ui.window().with_winit_window(|window| {
            let Ok(handle) = window.window_handle() else { return None };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
            Some(handle.hwnd.get() as HWND)
        })?
    }

    /// 在窗口过程中读取界面状态并执行操作；窗口尚未装好时返回空。
    fn with_ui<T>(action: impl FnOnce(&Frame, &AppWindow, HWND) -> T) -> Option<T> {
        FRAME.with(|slot| {
            let borrow = slot.borrow();
            let frame = borrow.as_ref()?;
            let ui = frame.weak.upgrade()?;
            let hwnd = hwnd_of(&ui)?;
            Some(action(frame, &ui, hwnd))
        })
    }

    fn minimize() {
        with_ui(|_, _, hwnd| unsafe { hide_to_tray(hwnd) });
    }

    /// 最小化按钮和系统最小化命令都直接隐藏到托盘，不执行真最小化。
    /// 真最小化后再 hide，Windows 会把还原位置写成 -32000，托盘唤回可能只剩任务栏预览。
    unsafe fn hide_to_tray(hwnd: HWND) {
        remember_normal_rect(hwnd);
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }

    unsafe fn remember_normal_rect(hwnd: HWND) {
        if IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            return;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) != 0 && rect.right - rect.left > 200 {
            FRAME.with(|slot| {
                if let Some(frame) = slot.borrow().as_ref() {
                    frame.last_normal.set(Some((rect.left, rect.top, rect.right, rect.bottom)));
                }
            });
        }
    }

    /// 托盘、二次启动和单实例唤醒的统一恢复入口。
    pub fn reveal(ui: &AppWindow) {
        let Some(hwnd) = hwnd_of(ui) else { return };
        unsafe {
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(hwnd, &mut placement) == 0 {
                return;
            }
            let rect = placement.rcNormalPosition;
            let bad_position = rect.left <= -30000 || rect.top <= -30000;
            let bad_size = rect.right - rect.left < 760 || rect.bottom - rect.top < 360;
            let was_iconic = IsIconic(hwnd) != 0;
            if bad_position || bad_size {
                let saved = FRAME.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .and_then(|frame| frame.last_normal.get())
                });
                let normal = saved.filter(|(left, top, right, bottom)| {
                    *left > -30000 && *top > -30000 && right - left >= 760 && bottom - top >= 360
                });
                placement.rcNormalPosition = match normal {
                    Some((left, top, right, bottom)) => RECT {
                        left,
                        top,
                        right,
                        bottom,
                    },
                    None => default_normal_rect(hwnd),
                };
                placement.showCmd = SW_SHOWNORMAL as u32;
                SetWindowPlacement(hwnd, &placement);
            } else {
                remember_normal_rect(hwnd);
            }
            // 普通隐藏用 SHOW，避免把原本最大化的窗口还原成普通尺寸。
            ShowWindowAsync(hwnd, if was_iconic { SW_RESTORE } else { SW_SHOW });
            SetForegroundWindow(hwnd);
        }
    }

    unsafe fn default_normal_rect(hwnd: HWND) -> RECT {
        let (width, height) = (1000, 570);
        let Some(work) = work_area(hwnd) else {
            return RECT {
                left: 120,
                top: 80,
                right: 1120,
                bottom: 650,
            };
        };
        let work_width = work.right - work.left;
        let work_height = work.bottom - work.top;
        let width = width.min((work_width - 16).max(640));
        let height = height.min((work_height - 16).max(360));
        let left = work.left + ((work_width - width) / 2).max(0);
        let top = work.top + ((work_height - height) / 2).max(0);
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn close() {
        with_ui(|frame, _, _| {
            if let Some(ui) = frame.weak.upgrade() {
                // 与系统关闭按钮一致：交给界面已有的“关闭后收到托盘”逻辑处理。
                ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        });
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_NCCALCSIZE && wparam != 0 {
            let rect = &mut (*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            if IsZoomed(hwnd) != 0 {
                // 最大化时贴住屏幕工作区，不越出屏幕。
                if let Some(work) = work_area(hwnd) {
                    *rect = work;
                }
            } else {
                // 只去掉顶部的标题栏；四周细边框仍交给系统处理缩放。
                let (side, bottom) = borders(hwnd);
                rect.left += side;
                rect.right -= side;
                rect.bottom -= bottom;
            }
            return 0;
        }
        if msg == WM_SYSCOMMAND && (wparam & 0xfff0) as u32 == SC_MINIMIZE {
            // 包括任务栏点击、标题栏命令等系统最小化入口；统一改为隐藏到托盘。
            hide_to_tray(hwnd);
            return 0;
        }
        if msg == WM_NCHITTEST && IsIconic(hwnd) == 0 {
            if let Some(Some(hit)) = hit_test(hwnd, lparam) {
                update_client_tracking(hit);
                return hit as isize;
            }
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    /// 返回 Some(命中区域)；窗口边框和其余客户区交给系统判断时返回 None。
    unsafe fn hit_test(hwnd: HWND, lparam: LPARAM) -> Option<Option<u32>> {
        with_ui(|_, ui, _| {
            let scale = ui.window().scale_factor();
            let point = POINT {
                x: lparam as u16 as i16 as i32,
                y: (lparam >> 16) as u16 as i16 as i32,
            };
            let mut origin = POINT { x: 0, y: 0 };
            ClientToScreen(hwnd, &mut origin);
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            let x = (point.x - origin.x) as f32 / scale;
            let y = (point.y - origin.y) as f32 / scale;
            let width = client.right as f32 / scale;
            if x < 0.0 || x >= width || y < 0.0 {
                return None;
            }
            if IsZoomed(hwnd) == 0 && y < top_edge(scale) {
                let side = borders(hwnd).0 as f32 / scale;
                return Some(if x < side {
                    HTTOPLEFT
                } else if x >= width - side {
                    HTTOPRIGHT
                } else {
                    HTTOP
                });
            }
            if y >= TOOLBAR_HEIGHT {
                return None;
            }
            // 顶栏右侧的按钮和状态胶囊可点击，其余区域用于拖动窗口。
            let interactive = (ui.get_caption_client_width() as f32)
                .max(BUTTON_COUNT * BUTTON_WIDTH);
            Some(if width - x <= interactive { HTCLIENT } else { HTCAPTION })
        })
    }

    /// 指针从客户区移到拖动区域时，清掉按钮上残留的悬停高亮。
    fn update_client_tracking(hit: u32) {
        with_ui(|frame, ui, _| {
            let in_client = hit == HTCLIENT;
            let was_in_client = frame.in_client.replace(in_client);
            if was_in_client && !in_client {
                ui.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerExited);
            }
        });
    }

    unsafe fn borders(hwnd: HWND) -> (i32, i32) {
        let mut rect: RECT = std::mem::zeroed();
        AdjustWindowRectEx(
            &mut rect,
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            0,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
        );
        (-rect.left, rect.bottom)
    }

    /// 顶边可拖动缩放的窄条高度（物理像素）。
    fn top_edge(scale: f32) -> f32 {
        (2.0 * scale).max(2.0)
    }

    unsafe fn work_area(hwnd: HWND) -> Option<RECT> {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }
}

/// 当前系统是否支持窗口毛玻璃底材。
pub fn supports_glass() -> bool {
    #[cfg(windows)]
    {
        win::supports_glass()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 让界面顶栏接管标题栏。仅 Windows 生效。
pub fn install(ui: &crate::AppWindow) {
    #[cfg(windows)]
    win::install(ui);
    #[cfg(not(windows))]
    let _ = ui;
}

/// 托盘、二次启动和单实例唤醒时恢复并前置主窗口。
pub fn reveal(ui: &crate::AppWindow) {
    #[cfg(windows)]
    win::reveal(ui);
    #[cfg(not(windows))]
    let _ = ui;
}

/// 启用系统毛玻璃，返回是否成功。
pub fn enable_glass(ui: &crate::AppWindow) -> bool {
    #[cfg(windows)]
    {
        win::enable_glass(ui)
    }
    #[cfg(not(windows))]
    {
        let _ = ui;
        false
    }
}
