//! 性能基准（打磨方案 P1–P7 的基线，每次发布前跑一遍，结果记进发布说明）。
//!
//! 用法（仓库根目录）：
//!   cargo run --release --example bench
//! 界面一帧的基准另见：cargo test ui_frame_bench -- --ignored --nocapture
//!
//! 只读系统信息，不改任何窗口和设置。

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, InternalGetWindowText, IsWindowVisible,
    };
    use windows::core::BOOL;

    fn snapshot() -> usize {
        let mut n = 0;
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return 0 };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut e).is_ok() {
                loop {
                    n += 1;
                    if Process32NextW(snap, &mut e).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        n
    }

    fn windows() -> Vec<HWND> {
        unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
            unsafe { (*(lp.0 as *mut Vec<HWND>)).push(h) };
            BOOL(1)
        }
        let mut v = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
        }
        v
    }

    let per = |t: Instant, n: usize| t.elapsed().as_secs_f64() * 1000.0 / n as f64;

    let t = Instant::now();
    let mut procs = 0;
    for _ in 0..20 {
        procs = snapshot();
    }
    println!("进程快照（{procs} 个进程）：{:.2} ms/次", per(t, 20));

    let t = Instant::now();
    let mut wins = Vec::new();
    for _ in 0..20 {
        wins = windows();
    }
    println!("EnumWindows（{} 个顶层窗口）：{:.3} ms/次", wins.len(), per(t, 20));

    let t = Instant::now();
    for _ in 0..20 {
        for &h in &wins {
            unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if IsWindowVisible(h).as_bool() {
                    let mut c = 0u32;
                    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut u32 as *mut _, 4);
                }
                let mut r = Default::default();
                let _ = GetWindowRect(h, &mut r);
            }
        }
    }
    println!("每个窗口取 pid、可见、云隐、矩形：{:.2} µs", per(t, 20 * wins.len().max(1)) * 1000.0);

    let t = Instant::now();
    let n = wins.len().min(200);
    for &h in wins.iter().take(n) {
        let mut b = [0u16; 512];
        unsafe {
            let _ = InternalGetWindowText(h, &mut b);
        }
    }
    println!("InternalGetWindowText：{:.2} µs/次", per(t, n.max(1)) * 1000.0);

    if let Some(&h) = wins.first() {
        let t = Instant::now();
        for uid in 0..2048u32 {
            let id = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                hWnd: h,
                uID: uid,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconGetRect(&id);
            }
        }
        let total = t.elapsed().as_secs_f64() * 1000.0;
        println!("Shell_NotifyIconGetRect：{:.1} µs/次（试满 2048 个 uID 要 {total:.1} ms）", total * 1000.0 / 2048.0);
    }
}
