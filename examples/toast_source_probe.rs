//! 技术验证（v1.1）：系统通知横幅能不能按程序分开藏。
//!
//! 横幅窗口本身不带来源程序的信息（系统设计「守护 · 系统通知横幅」）。这个程序验证两条路：
//! 1. 用 UserNotificationListener（WinRT）读通知中心里的通知和它的来源程序（显示名、AUMID），
//!    看没打包的普通 exe 能不能用、通知到达事件比横幅露头早还是晚、查一次要多久；
//! 2. 横幅一露头先藏，查出来源后不是要藏的程序就用 SW_SHOWNA 放回来，看横幅还能不能正常显示、到时自己消失。
//!
//! 用法（在仓库根目录）：
//!   cargo run --release --example toast_source_probe                       只记录：横幅露头、通知到达、来源程序
//!   cargo run --release --example toast_source_probe -- hide QQ            横幅一露头就藏；来源显示名含 QQ 的不放回，其它放回
//! 可选：--seconds 60
//!
//! 隐私：只打印来源程序的显示名和 AUMID，不打印通知内容。

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    imp::main()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;
    use std::sync::mpsc::{Sender, channel};
    use std::time::{Duration, Instant};

    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
    use windows::UI::Notifications::{NotificationKinds, UserNotification, UserNotificationChangedEventArgs};
    use windows::Win32::Foundation::{CloseHandle, HWND};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_UNCLOAKED, GetClassNameW, GetWindowThreadProcessId, MSG, PM_REMOVE,
        PeekMessageW, SW_HIDE, SW_SHOWNA, ShowWindow, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };
    use windows::core::{PWSTR, Result};

    static T0: OnceLock<Instant> = OnceLock::new();
    static HIDE: OnceLock<Option<String>> = OnceLock::new();
    static TX: OnceLock<Sender<(isize, f64)>> = OnceLock::new();

    fn ms() -> f64 {
        T0.get().unwrap().elapsed().as_secs_f64() * 1000.0
    }

    fn exe_of(hwnd: HWND) -> String {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return String::new();
        };
        let mut buf = [0u16; 520];
        let mut n = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n) };
        unsafe {
            let _ = CloseHandle(h);
        }
        if ok.is_err() {
            return String::new();
        }
        let p = String::from_utf16_lossy(&buf[..n as usize]);
        p.rsplit('\\').next().unwrap_or_default().to_string()
    }

    fn class_of(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    unsafe extern "system" fn on_event(
        _h: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if hwnd.0.is_null() || id_object != 0 {
            return;
        }
        if !exe_of(hwnd).eq_ignore_ascii_case("ShellExperienceHost.exe")
            || class_of(hwnd) != "Windows.UI.Core.CoreWindow"
        {
            return;
        }
        let t = ms();
        let hid = HIDE.get().unwrap().is_some();
        if hid {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        println!("{t:>9.1} ms  横幅露头（去掉云隐）{}", if hid { "，已藏" } else { "" });
        if let Some(tx) = TX.get() {
            let _ = tx.send((hwnd.0 as isize, t));
        }
    }

    /// 横幅窗口里各元素的名字（只取前 3 个，免得打印通知正文）。
    fn uia_names(hwnd: HWND) -> String {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants};
        let r: Result<String> = (|| unsafe {
            let ua: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let el = ua.ElementFromHandle(hwnd)?;
            let all = el.FindAll(TreeScope_Descendants, &ua.CreateTrueCondition()?)?;
            let n = all.Length()?;
            let mut v = Vec::new();
            for i in 0..n {
                let e = all.GetElement(i)?;
                let name = String::from_utf16_lossy(&e.CurrentName()?);
                let aid = String::from_utf16_lossy(&e.CurrentAutomationId()?);
                let cls = String::from_utf16_lossy(&e.CurrentClassName()?);
                if std::env::var("DUMP").is_ok() {
                    println!(
                        "      [{i}] type={} aid={aid:?} class={cls:?} name={:?}",
                        e.CurrentControlType()?.0,
                        name.chars().take(30).collect::<String>()
                    );
                }
                if !name.is_empty() {
                    v.push(name);
                }
            }
            Ok(format!("{} 个元素，前几个名字：{}", n, v.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")))
        })();
        r.unwrap_or_else(|e| format!("失败 {e}"))
    }

    fn describe(n: &UserNotification) -> String {
        let app = n.AppInfo();
        let name = app.as_ref().ok().and_then(|a| a.DisplayInfo().ok()).and_then(|d| d.DisplayName().ok());
        let aumid = app.as_ref().ok().and_then(|a| a.AppUserModelId().ok());
        format!(
            "显示名={:?} AUMID={:?}",
            name.map(|s| s.to_string_lossy()).unwrap_or_default(),
            aumid.map(|s| s.to_string_lossy()).unwrap_or_default()
        )
    }

    fn newest(listener: &UserNotificationListener) -> Result<Option<UserNotification>> {
        let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
        let mut best: Option<(i64, UserNotification)> = None;
        for n in list {
            let t = n.CreationTime()?.universal_time;
            if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
                best = Some((t, n));
            }
        }
        Ok(best.map(|(_, n)| n))
    }

    pub fn main() -> Result<()> {
        T0.set(Instant::now()).ok();
        let args: Vec<String> = std::env::args().skip(1).collect();
        let hide = args.iter().position(|a| a == "hide").map(|i| args.get(i + 1).cloned().unwrap_or_default());
        let secs: u64 = args
            .iter()
            .position(|a| a == "--seconds")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(60);
        HIDE.set(hide.clone()).ok();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let listener = UserNotificationListener::Current()?;
        let status = listener.GetAccessStatus()?;
        println!("{:>9.1} ms  访问状态：{status:?}", ms());
        if status != UserNotificationListenerAccessStatus::Allowed {
            let s = listener.RequestAccessAsync()?.join()?;
            println!("{:>9.1} ms  请求访问后：{s:?}", ms());
        }
        let t = Instant::now();
        let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
        println!(
            "{:>9.1} ms  通知中心里现有 {} 条，查一次 {:.1} ms",
            ms(),
            list.Size()?,
            t.elapsed().as_secs_f64() * 1000.0
        );

        // 通知到达事件（没打包的程序可能不让订阅）
        let l2 = listener.clone();
        let handler =
            TypedEventHandler::<UserNotificationListener, UserNotificationChangedEventArgs>::new(move |_, args| {
                let Some(args) = args.as_ref() else { return Ok(()) };
                let kind = args.ChangeKind()?;
                let id = args.UserNotificationId()?;
                let what = l2.GetNotification(id).ok().map(|n| describe(&n)).unwrap_or_default();
                println!("{:>9.1} ms  通知事件 {kind:?} id={id} {what}", ms());
                Ok(())
            });
        match listener.NotificationChanged(&handler) {
            Ok(_) => println!("{:>9.1} ms  订阅通知到达事件：成功", ms()),
            Err(e) => println!("{:>9.1} ms  订阅通知到达事件：失败 {e}", ms()),
        }

        // 横幅露头后查来源；hide 模式下不是要藏的程序就放回
        let (tx, rx) = channel::<(isize, f64)>();
        TX.set(tx).ok();
        let l3 = listener.clone();
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            for (raw, t_show) in rx {
                for k in 0..4 {
                    let u = Instant::now();
                    let names = uia_names(HWND(raw as *mut _));
                    println!(
                        "{:>9.1} ms  UIA 第{}次（露头后 {:.1} ms，用时 {:.1} ms）：{}",
                        ms(),
                        k + 1,
                        ms() - t_show,
                        u.elapsed().as_secs_f64() * 1000.0,
                        names
                    );
                    if names.contains('|') {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                let q = Instant::now();
                let n = newest(&l3).ok().flatten();
                let desc = n.as_ref().map(describe).unwrap_or_else(|| "没查到".into());
                println!(
                    "{:>9.1} ms  横幅来源：{desc}（露头后 {:.1} ms，查询 {:.1} ms）",
                    ms(),
                    ms() - t_show,
                    q.elapsed().as_secs_f64() * 1000.0
                );
                if let Some(Some(word)) = HIDE.get() {
                    let keep_hidden = !word.is_empty() && desc.to_lowercase().contains(&word.to_lowercase());
                    if !keep_hidden {
                        unsafe {
                            let _ = ShowWindow(HWND(raw as *mut _), SW_SHOWNA);
                        }
                        println!("{:>9.1} ms  不是要藏的程序，SW_SHOWNA 放回", ms());
                    } else {
                        println!("{:>9.1} ms  是要藏的程序，保持隐藏", ms());
                    }
                }
            }
        });

        let _hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_UNCLOAKED,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        println!(
            "{:>9.1} ms  开始观察 {secs} 秒{}",
            ms(),
            match &hide {
                Some(w) => format!("，横幅露头就藏，来源含「{w}」的不放回"),
                None => String::new(),
            }
        );
        let end = Instant::now() + Duration::from_secs(secs);
        let mut msg = MSG::default();
        while Instant::now() < end {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}
