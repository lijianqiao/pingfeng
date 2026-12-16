//! 托盘图标技术验证（系统设计「守护 · 托盘图标一起藏」）。
//!
//! cargo run --example tray_probe                 # 看托盘窗口结构 + 找微信、QQ 的托盘图标
//! cargo run --example tray_probe -- Weixin.exe   # 指定程序
//! cargo run --example tray_probe -- Weixin.exe hide   # 找到后藏 15 秒再放回
//!
//! 找图标：枚举这个程序的顶层窗口和消息窗口，每个窗口试 uID 0..=MAX_ID，
//! Shell_NotifyIconGetRect 成功就说明托盘里有 (hwnd, uID) 这个图标。
//! 藏：Shell_NotifyIcon(NIM_MODIFY, NIF_STATE, NIS_HIDDEN)；放回：dwState = 0。

#[cfg(windows)]
fn main() {
    imp::main();
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Shell::{
        NIF_STATE, NIM_MODIFY, NIS_HIDDEN, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetWindowThreadProcessId,
        HWND_MESSAGE,
    };
    use windows::core::{BOOL, w};

    const MAX_ID: u32 = 2048;

    fn class(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn pids_of(exe: &str) -> Vec<u32> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut e).is_ok() {
                loop {
                    let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                    if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(exe) {
                        out.push(e.th32ProcessID);
                    }
                    if Process32NextW(snap, &mut e).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn pid_of(h: HWND) -> u32 {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid
    }

    unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
        let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        v.push(h);
        true.into()
    }

    fn windows_of(pids: &[u32]) -> Vec<HWND> {
        let mut all: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
            let mut prev = None;
            loop {
                match FindWindowExW(Some(HWND_MESSAGE), prev, None, None) {
                    Ok(h) if !h.is_invalid() => {
                        all.push(h);
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
        }
        all.into_iter().filter(|&h| pids.contains(&pid_of(h))).collect()
    }

    fn icon_exists(h: HWND, id: u32) -> bool {
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: h,
            uID: id,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&ident).is_ok() }
    }

    fn set_hidden(h: HWND, id: u32, hidden: bool) -> bool {
        let d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: h,
            uID: id,
            uFlags: NIF_STATE,
            dwState: if hidden { NIS_HIDDEN } else { Default::default() },
            dwStateMask: NIS_HIDDEN,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() }
    }

    fn dump_tray() {
        unsafe {
            let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else {
                println!("没找到 Shell_TrayWnd");
                return;
            };
            let mut kids: Vec<HWND> = Vec::new();
            let _ = EnumChildWindows(Some(tray), Some(collect), LPARAM(&mut kids as *mut _ as isize));
            let names: Vec<String> = kids.iter().map(|&h| class(h)).collect();
            println!("Shell_TrayWnd 子窗口 {} 个：{}", names.len(), names.join(", "));
            let toolbars = names.iter().filter(|n| n.as_str() == "ToolbarWindow32").count();
            println!("其中 ToolbarWindow32 {toolbars} 个（Win10 / 老版 Win11 托盘按钮在这里）");
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let hide = args.iter().any(|a| a == "hide");
        let mut exes: Vec<String> =
            args.iter().filter(|a| a.as_str() != "hide" && a.as_str() != "quick").cloned().collect();
        if exes.is_empty() {
            exes = vec!["Weixin.exe".into(), "QQ.exe".into()];
        }
        dump_tray();
        let mut found: Vec<(String, HWND, u32)> = Vec::new();
        for exe in &exes {
            let pids = pids_of(exe);
            if pids.is_empty() {
                println!("{exe}：没在运行");
                continue;
            }
            let t = Instant::now();
            let wins = windows_of(&pids);
            let mut n = 0;
            for &h in &wins {
                for id in 0..=MAX_ID {
                    if icon_exists(h, id) {
                        println!("{exe}：找到图标 hwnd=0x{:X} class={} uID={id}", h.0 as usize, class(h));
                        found.push((exe.clone(), h, id));
                        n += 1;
                    }
                }
            }
            println!(
                "{exe}：{} 个进程，{} 个窗口，找到 {n} 个托盘图标，用时 {} ms",
                pids.len(),
                wins.len(),
                t.elapsed().as_millis()
            );
        }
        if !hide || found.is_empty() {
            return;
        }
        for (exe, h, id) in &found {
            println!("藏 {exe} uID={id}：{}", if set_hidden(*h, *id, true) { "成功" } else { "失败" });
        }
        for (exe, h, id) in &found {
            println!("藏起后 {exe} uID={id} 还能查到：{}", icon_exists(*h, *id));
        }
        println!("看一下任务栏右下角和「^」溢出区，稍后放回……");
        std::thread::sleep(Duration::from_secs(if args.iter().any(|a| a == "quick") { 1 } else { 15 }));
        for (exe, h, id) in &found {
            println!("放回 {exe} uID={id}：{}", if set_hidden(*h, *id, false) { "成功" } else { "失败" });
        }
    }
}
