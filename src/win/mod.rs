//! Win32 小工具：窗口信息、进程识别、单实例锁、时钟。从验证程序的 lib.rs 整理而来。

pub mod app_info;
pub mod autostart;
pub mod heartbeat;
pub mod idle;
pub mod instance;
pub mod process;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount, GetTickCount64};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, InternalGetWindowText, IsWindow, IsWindowVisible,
};

/// 让窗口坐标按物理像素返回。manifest 里也声明了，这里再设一次兜底（GNU 构建没嵌 manifest）。
pub fn init_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 开机以来的毫秒数（64 位，不回绕）。core 的定时器用它。
pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// 32 位 tick，和 WinEvent 回调、低级鼠标钩子里的时间戳同一时钟。
pub fn tick32() -> u32 {
    unsafe { GetTickCount() }
}

/// 本地时间 YYYY-MM-DD HH:MM:SS.mmm，日志用。
pub fn local_time() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// 本地时间 YYYYMMDD-HHMMSS-mmm，归档文件名用（字典序 = 时间序）。
pub fn file_stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn hwnd_of(raw: u64) -> HWND {
    HWND(raw as usize as *mut _)
}

pub fn raw_of(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

pub fn is_window(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

pub fn is_top_level(hwnd: HWND) -> bool {
    unsafe { GetAncestor(hwnd, GA_ROOT) == hwnd }
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// InternalGetWindowText 不给目标窗口发消息：不会卡在无响应窗口上，也不会让钩子回调重入。
pub fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { InternalGetWindowText(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

pub fn visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// DWM 隐藏（cloaked）的窗口 IsWindowVisible 为真，但屏幕上看不到（比如别的虚拟桌面、UWP 挂起）。
pub fn cloaked(hwnd: HWND) -> bool {
    let mut v: u32 = 0;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut v as *mut u32 as *mut _, 4).is_ok() && v != 0 }
}

/// (style, ex_style)
pub fn styles(hwnd: HWND) -> (u32, u32) {
    unsafe { (GetWindowLongW(hwnd, GWL_STYLE) as u32, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) }
}

/// 把各个堆里空闲的内存还给系统，再收缩工作集（界面全关一段时间后调）。返回收缩前后的私有内存（字节）。
pub fn shrink_memory() -> (usize, usize) {
    use windows::Win32::System::Memory::{GetProcessHeaps, HEAP_FLAGS, HeapCompact};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    let private = || unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb);
        c.PrivateUsage
    };
    let before = private();
    unsafe {
        let mut heaps = [windows::Win32::Foundation::HANDLE::default(); 64];
        let n = (GetProcessHeaps(&mut heaps) as usize).min(heaps.len());
        for h in &heaps[..n] {
            let _ = HeapCompact(*h, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
    let after = private();
    tracing::info!(
        "界面已关闭，收缩内存：私有内存 {:.1} MB → {:.1} MB",
        before as f64 / 1048576.0,
        after as f64 / 1048576.0
    );
    (before, after)
}

/// 日志用的窗口描述。隐私边界（系统设计「数据与存储」）：只记类名和位置，不记窗口标题。
pub fn describe(hwnd: HWND) -> String {
    let r = rect(hwnd);
    format!(
        "0x{:X} class=\"{}\" {}x{}@({},{})",
        raw_of(hwnd),
        class_name(hwnd),
        r.right - r.left,
        r.bottom - r.top,
        r.left,
        r.top
    )
}
