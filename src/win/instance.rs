//! 单实例锁：命名互斥量 Local\Pingfeng（每个登录会话一把）。
//! 2026-12-17（v0.1.1，打磨方案 B1）：原来用 Global\，同一台电脑上第二个 Windows 用户（快速切换用户、
//! 远程桌面）启动屏风会直接退出。屏风只管本会话桌面上的窗口，按会话各跑一个才对。

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

pub struct InstanceLock(HANDLE);

impl InstanceLock {
    /// 拿到锁返回 Some；已有一个屏风在运行返回 None。
    pub fn acquire() -> anyhow::Result<Option<InstanceLock>> {
        unsafe {
            let h = CreateMutexW(None, true, w!("Local\\Pingfeng"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return Ok(None);
            }
            Ok(Some(InstanceLock(h)))
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// 句柄只在主线程持有和释放，跨线程移动是安全的
unsafe impl Send for InstanceLock {}

/// --quit 专用的退出消息名（RegisterWindowMessage）。不复用 WM_CLOSE：别的工具也会发 WM_CLOSE，
/// 屏风对它在共享保护中会推迟处理（打磨方案 A7），而 --quit 是用户自己要装 / 卸，要立即退出。
pub const QUIT_MSG: windows::core::PCWSTR = w!("Pingfeng.Quit.v1");

/// 让正在运行的屏风退出（安装包覆盖安装、卸载时用）：给它的隐藏主窗口发专用退出消息，
/// 它照托盘「退出」处理，先把藏着的窗口和声音还回去。等它退出，最多等 timeout_ms。
/// 返回：没有在运行的 / 已退出 / 超时还没退出。
pub fn quit_running(timeout_ms: u32) -> QuitResult {
    use windows::Win32::Foundation::{LPARAM, WAIT_OBJECT_0, WPARAM};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowThreadProcessId, PostMessageW, RegisterWindowMessageW,
    };
    unsafe {
        let Ok(hwnd) = FindWindowW(w!("PingfengMain"), None) else { return QuitResult::NotRunning };
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // 屏风以管理员身份运行而我们不是：消息会被 Windows 拦掉（UIPI），直接说清楚（打磨方案 B14）
        if super::process::is_elevated(pid) && !super::process::self_elevated() {
            return QuitResult::Elevated;
        }
        let proc = OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok();
        let msg = RegisterWindowMessageW(QUIT_MSG);
        if msg == 0 || PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)).is_err() {
            if let Some(p) = proc {
                let _ = CloseHandle(p);
            }
            return QuitResult::Timeout;
        }
        let Some(p) = proc else { return QuitResult::Quit };
        let r = WaitForSingleObject(p, timeout_ms);
        let _ = CloseHandle(p);
        if r != WAIT_OBJECT_0 {
            return QuitResult::Timeout;
        }
        // 主进程退了，它的看门狗随后自己退；等一下，免得安装包覆盖 exe 时文件还被占着
        wait_other_instances(3_000);
        QuitResult::Quit
    }
}

/// 等同名的其它屏风进程（看门狗）退出，最多 timeout_ms。
fn wait_other_instances(timeout_ms: u32) {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    let me = std::process::id();
    let Some(name) = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
    else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
    for (pid, (_, exe)) in super::process::process_table() {
        if pid == me || !exe.eq_ignore_ascii_case(&name) {
            continue;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(h, left);
                let _ = CloseHandle(h);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitResult {
    NotRunning,
    Quit,
    Timeout,
    /// 正在运行的屏风以管理员身份运行，普通权限发不了退出请求
    Elevated,
}
