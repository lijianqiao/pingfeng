//! 技术验证：Windows 系统通知横幅（toast）能不能在共享期间藏起来（方案 A）。
//!
//! 背景：QQ 的新消息提示走的是 Windows 系统通知，横幅由系统进程画出来，不属于 QQ，
//! 屏风按进程藏窗口的做法管不到它。这个程序回答三个问题：
//! 1. 横幅是哪个进程的哪个窗口（进程名、类名、大小、位置），是每次新建还是一直复用；
//! 2. 普通权限下能不能把它藏掉（SW_HIDE 或移到屏幕外），从露头到藏掉要多久；
//! 3. 藏过之后，下一条通知、通知中心还正不正常。
//!
//! 用法（在仓库根目录）：
//!   cargo run --release --example toast_probe                         观察 60 秒，只记录不动手
//!   cargo run --release --example toast_probe -- hide                 60 秒内横幅一出现就 SW_HIDE
//!   cargo run --release --example toast_probe -- hide --method move   改成移到屏幕外
//! 可选参数：--seconds 60  --exe ShellExperienceHost.exe,ShellHost.exe  --class Windows.UI.Core.CoreWindow（* 表示任意类名）
//!
//! 结果打印在控制台，同时写进 target\toast_probe-HHMMSS.csv（不在仓库根目录运行时写进当前目录）。
//! 隐私：只有 --exe 指定的系统进程才记录窗口标题，其它窗口只记进程名和类名。
//! 程序结束时不会把藏掉的横幅再显示出来（过期的通知再弹出来反而奇怪）。

#[cfg(not(windows))]
fn main() {
    eprintln!("只支持 Windows");
}

#[cfg(windows)]
fn main() {
    probe::run();
}

#[cfg(windows)]
mod probe {
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount};
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EnumWindows,
        GA_ROOT, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetMessageW, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, HWND_TOP, InternalGetWindowText, IsWindow, IsWindowVisible, MSG, OBJID_WINDOW,
        PostThreadMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow,
        WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
    };
    use windows::core::{BOOL, PWSTR};

    static MAIN_TID: AtomicU32 = AtomicU32::new(0);

    #[derive(Clone, Copy, PartialEq)]
    enum Method {
        Hide,
        Move,
    }

    struct Opts {
        hide: bool,
        method: Method,
        seconds: u64,
        exes: Vec<String>,
        class: String,
    }

    struct Touched {
        hwnd: isize,
        count: u32,
    }

    struct State {
        opts: Opts,
        csv: BufWriter<File>,
        exe_cache: HashMap<u32, String>,
        touched: Vec<Touched>,
        latencies: Vec<u32>,
        candidates: u32,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
        static PENDING: RefCell<VecDeque<(HWND, u32, u32)>> = const { RefCell::new(VecDeque::new()) };
    }

    fn clock() -> String {
        let t = unsafe { GetLocalTime() };
        format!("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
    }

    fn exe_name(pid: u32) -> String {
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return String::from("?");
            };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            if !ok {
                return String::from("?");
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_string()
        }
    }

    fn pid_of(hwnd: HWND) -> u32 {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        pid
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn title(hwnd: HWND) -> String {
        let mut buf = [0u16; 512];
        let n = unsafe { InternalGetWindowText(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn rect(hwnd: HWND) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        r
    }

    fn visible(hwnd: HWND) -> bool {
        unsafe { IsWindowVisible(hwnd).as_bool() }
    }

    fn cloaked(hwnd: HWND) -> u32 {
        let mut v: u32 = 0;
        unsafe {
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut v as *mut u32 as *mut _, 4);
        }
        v
    }

    fn ex_style(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 }
    }

    /// 横幅候选：可见、没被云隐、在所在屏幕工作区的右下四分之一、不大（排除通知中心那种整列面板）。
    fn is_candidate(hwnd: HWND, r: &RECT) -> bool {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if !visible(hwnd) || cloaked(hwnd) != 0 || w <= 0 || h <= 0 || w > 800 || h > 600 {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = unsafe {
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return false;
            }
            mi.rcWork
        };
        r.right > (work.left + work.right) / 2 && r.bottom > (work.top + work.bottom) / 2
    }

    fn event_name(e: u32) -> &'static str {
        match e {
            x if x == EVENT_OBJECT_CREATE => "CREATE",
            x if x == EVENT_OBJECT_DESTROY => "DESTROY",
            x if x == EVENT_OBJECT_SHOW => "SHOW",
            x if x == EVENT_OBJECT_HIDE => "HIDE",
            x if x == EVENT_OBJECT_CLOAKED => "CLOAKED",
            x if x == EVENT_OBJECT_UNCLOAKED => "UNCLOAKED",
            x if x == EVENT_OBJECT_LOCATIONCHANGE => "MOVE",
            _ => "?",
        }
    }

    fn q(s: &str) -> String {
        format!("\"{}\"", s.replace('"', "\"\""))
    }

    fn matches_class(pattern: &str, class: &str) -> bool {
        pattern == "*" || pattern.eq_ignore_ascii_case(class)
    }

    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _thread: u32,
        event_time: u32,
    ) {
        if hwnd.0.is_null() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
            return;
        }
        PENDING.with(|p| p.borrow_mut().push_back((hwnd, event, event_time)));
        STATE.with(|cell| {
            // 借不到说明是重入（跨进程 ShowWindow 是同步的）：外层循环会处理刚入队的事件
            let Ok(mut b) = cell.try_borrow_mut() else { return };
            let Some(st) = b.as_mut() else { return };
            while let Some((h, e, t)) = PENDING.with(|p| p.borrow_mut().pop_front()) {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(st, h, e, t)));
            }
        });
    }

    fn handle(st: &mut State, hwnd: HWND, event: u32, event_time: u32) {
        if event == EVENT_OBJECT_DESTROY {
            if st.touched.iter().any(|t| t.hwnd == hwnd.0 as isize) {
                row(st, &format!("{} DESTROY 0x{:X}（藏过的窗口被系统销毁）", clock(), hwnd.0 as usize), "");
            }
            return;
        }
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return;
        }
        let pid = pid_of(hwnd);
        let exe = st.exe_cache.entry(pid).or_insert_with(|| exe_name(pid)).clone();
        let is_target_exe = st.opts.exes.iter().any(|e| e.eq_ignore_ascii_case(&exe));
        // 位置变化事件太多，只看目标系统进程的
        if event == EVENT_OBJECT_LOCATIONCHANGE && !is_target_exe {
            return;
        }
        let class = class_name(hwnd);
        let r = rect(hwnd);
        let cand = matches!(event, x if x == EVENT_OBJECT_SHOW || x == EVENT_OBJECT_UNCLOAKED || x == EVENT_OBJECT_LOCATIONCHANGE)
            && is_candidate(hwnd, &r);
        // 观察模式下，非目标进程只记显示类事件里的候选，避免刷屏
        if !is_target_exe && !cand {
            return;
        }
        let ttl = if is_target_exe { title(hwnd) } else { String::new() };

        let mut action = String::new();
        let mut latency = String::new();
        if st.opts.hide && is_target_exe && cand && matches_class(&st.opts.class, &class) {
            match st.opts.method {
                Method::Hide => unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                },
                Method::Move => unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOP),
                        -32000,
                        -32000,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                },
            }
            let ms = unsafe { GetTickCount() }.wrapping_sub(event_time);
            st.latencies.push(ms);
            let gone = !visible(hwnd) || rect(hwnd).left <= -30000;
            action = if gone { "藏掉".into() } else { "藏失败".into() };
            latency = ms.to_string();
            match st.touched.iter_mut().find(|t| t.hwnd == hwnd.0 as isize) {
                Some(t) => t.count += 1,
                None => st.touched.push(Touched { hwnd: hwnd.0 as isize, count: 1 }),
            }
        }
        if cand {
            st.candidates += 1;
        }

        let console = format!(
            "{} {:<9} {}{} pid={} 0x{:X} class=\"{}\"{} {}x{}@({},{}) 可见={} 云隐={} ex=0x{:08X}{}",
            clock(),
            event_name(event),
            if cand { "★候选 " } else { "" },
            exe,
            pid,
            hwnd.0 as usize,
            class,
            if ttl.is_empty() { String::new() } else { format!(" title=\"{ttl}\"") },
            r.right - r.left,
            r.bottom - r.top,
            r.left,
            r.top,
            visible(hwnd),
            cloaked(hwnd),
            ex_style(hwnd),
            if action.is_empty() { String::new() } else { format!("  → {action}，用时 {latency} ms") }
        );
        let csv = format!(
            "{},{},{},{},{},0x{:X},{},{},{},{},{},{},{},0x{:08X},{},{},{}",
            clock(),
            event_time,
            event_name(event),
            q(&exe),
            pid,
            hwnd.0 as usize,
            q(&class),
            q(&ttl),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            visible(hwnd),
            ex_style(hwnd),
            cand,
            action,
            latency
        );
        row(st, &console, &csv);
    }

    fn row(st: &mut State, console: &str, csv: &str) {
        println!("{console}");
        if !csv.is_empty() {
            let _ = writeln!(st.csv, "{csv}");
            let _ = st.csv.flush();
        }
    }

    unsafe extern "system" fn on_ctrl(_kind: u32) -> BOOL {
        post_quit();
        BOOL(1)
    }

    fn post_quit() {
        unsafe {
            let _ = PostThreadMessageW(MAIN_TID.load(Ordering::SeqCst), WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    fn parse() -> Opts {
        let args: Vec<String> = std::env::args().collect();
        let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1).cloned());
        Opts {
            hide: args.iter().any(|a| a == "hide"),
            method: if get("--method").as_deref() == Some("move") { Method::Move } else { Method::Hide },
            seconds: get("--seconds").and_then(|s| s.parse().ok()).unwrap_or(60),
            exes: get("--exe")
                .unwrap_or_else(|| "ShellExperienceHost.exe,ShellHost.exe".into())
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            class: get("--class").unwrap_or_else(|| "Windows.UI.Core.CoreWindow".into()),
        }
    }

    /// 开始前把目标系统进程现有的顶层窗口（含不可见的）列一遍，看横幅窗口是不是一直都在。
    fn dump(st: &mut State) {
        let mut all: Vec<HWND> = Vec::new();
        unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
            let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
            v.push(hwnd);
            BOOL(1)
        }
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
        }
        println!("--- 现有窗口（{}）---", st.opts.exes.join(", "));
        for h in all {
            let pid = pid_of(h);
            let exe = st.exe_cache.entry(pid).or_insert_with(|| exe_name(pid)).clone();
            if !st.opts.exes.iter().any(|e| e.eq_ignore_ascii_case(&exe)) {
                continue;
            }
            let r = rect(h);
            println!(
                "  {exe} 0x{:X} class=\"{}\" title=\"{}\" {}x{}@({},{}) 可见={} 云隐={} ex=0x{:08X}",
                h.0 as usize,
                class_name(h),
                title(h),
                r.right - r.left,
                r.bottom - r.top,
                r.left,
                r.top,
                visible(h),
                cloaked(h),
                ex_style(h)
            );
        }
        println!("------------------------------------------\n");
    }

    pub fn run() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let opts = parse();
        // 在仓库根目录运行时写进 target\（git 忽略），免得日志混进源码
        let dir = if std::path::Path::new("target").is_dir() { "target\\" } else { "" };
        let name = format!("{dir}toast_probe-{}.csv", clock().replace([':', '.'], ""));
        let file = match File::create(&name) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("无法创建 {name}：{e}");
                return;
            }
        };
        let mut csv = BufWriter::new(file);
        let _ = csv.write_all(b"\xEF\xBB\xBF");
        let _ =
            writeln!(csv, "time,tick,event,exe,pid,hwnd,class,title,x,y,w,h,visible,ex,candidate,action,latency_ms");

        println!("系统通知横幅技术验证：{}", if opts.hide { "藏横幅模式" } else { "观察模式（只记录不动手）" });
        if opts.hide {
            println!(
                "目标：{} 里类名 {} 的右下角小窗口，方式：{}",
                opts.exes.join(", "),
                opts.class,
                if opts.method == Method::Hide { "SW_HIDE" } else { "移到屏幕外" }
            );
        }
        println!("时长 {} 秒，Ctrl+C 提前结束。日志：{name}\n", opts.seconds);

        let mut st =
            State { opts, csv, exe_cache: HashMap::new(), touched: Vec::new(), latencies: Vec::new(), candidates: 0 };
        dump(&mut st);
        println!("现在让别人发一条 QQ 消息（或任何会弹系统通知的消息），等横幅出现……\n");
        let seconds = st.opts.seconds;
        STATE.with(|c| *c.borrow_mut() = Some(st));

        MAIN_TID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
        }
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(seconds));
            post_quit();
        });

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = unsafe {
            [
                SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, None, Some(on_event), 0, 0, flags),
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
                SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags),
            ]
        };
        if hooks.iter().any(|h| h.0.is_null()) {
            println!("窗口事件钩子安装失败");
        }
        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            for h in hooks {
                if !h.0.is_null() {
                    let _ = UnhookWinEvent(h);
                }
            }
        }

        let Some(st) = STATE.with(|c| c.borrow_mut().take()) else { return };
        println!("\n=== 小结 ===");
        println!("右下角候选窗口出现 {} 次", st.candidates);
        if st.opts.hide {
            if st.latencies.is_empty() {
                println!(
                    "没有藏任何窗口：没等到通知，或横幅不是 {} / {}，先用观察模式看看",
                    st.opts.exes.join(","),
                    st.opts.class
                );
            } else {
                let max = st.latencies.iter().max().copied().unwrap_or(0);
                let avg = st.latencies.iter().map(|&x| x as f64).sum::<f64>() / st.latencies.len() as f64;
                println!("动手 {} 次，事件到藏掉平均 {avg:.1} ms，最长 {max} ms", st.latencies.len());
                for t in &st.touched {
                    let h = HWND(t.hwnd as *mut _);
                    let alive = unsafe { IsWindow(Some(h)).as_bool() };
                    let r = rect(h);
                    println!(
                        "  0x{:X}：藏了 {} 次；现在 {}",
                        t.hwnd,
                        t.count,
                        if alive {
                            format!("还在，可见={} 位置=({},{})", visible(h), r.left, r.top)
                        } else {
                            "已被系统销毁".into()
                        }
                    );
                }
            }
            println!("\n最后一步：程序已退出，再让别人发一条 QQ 消息，确认横幅能正常弹出，并打开通知中心看一眼。");
            println!(
                "如果系统通知从此不再显示：任务管理器里结束「Windows Shell Experience 主机」（会自动重启），或注销重新登录。"
            );
        }
    }
}
