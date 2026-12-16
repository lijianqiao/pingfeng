//! 会议软件共享识别的采样程序（系统设计「触发方式 · 共享屏幕时自动清场 · 其它会议软件」）。
//!
//! cargo run --example share_watch                    # 默认看腾讯会议和企业微信里的会议（exe 名含 wemeet 或 wwmapp）
//! cargo run --example share_watch -- feishu lark     # 看别的：exe 名包含任一关键字的进程
//!
//! 只记录不动手：会议软件进程（含它们启动的子进程）的窗口创建、显示、隐藏、销毁，
//! 另外任何进程里类名像抓屏、边框、共享的窗口也记。在控制台按回车打一条「标记」，方便对时间。
//! 同时写到 target/share_watch.log。

#[cfg(windows)]
fn main() {
    imp::main();
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::fs::File;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, GWL_EXSTYLE,
        GWL_STYLE, GetClassNameW, GetMessageW, GetParent, GetWindowLongW, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsWindowVisible, MSG, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };

    struct State {
        start: Instant,
        keys: Vec<String>,
        /// pid → exe（会议软件进程及其子进程），定期刷新
        targets: HashMap<u32, String>,
        last_refresh: Instant,
        /// 记过的窗口：销毁时还能说出它是谁
        known: HashMap<isize, String>,
        log: Option<File>,
    }

    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// 类名里带这些字的窗口，不管哪个进程都记（抓屏辅助窗口、共享边框常见名字）
    const ANY_PROC: [&str; 6] = ["wgc", "magnifier", "capture", "share", "border", "screen"];

    fn emit(st: &mut State, line: String) {
        let s = format!("{:>8.3}  {line}", st.start.elapsed().as_secs_f64());
        println!("{s}");
        if let Some(f) = st.log.as_mut() {
            let _ = writeln!(f, "{s}");
        }
    }

    fn snapshot() -> HashMap<u32, (u32, String)> {
        let mut out = HashMap::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut e).is_ok() {
                loop {
                    let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                    out.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                    if Process32NextW(snap, &mut e).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    /// exe 名含关键字的进程，加上它们的子孙进程。
    fn targets(keys: &[String]) -> HashMap<u32, String> {
        let table = snapshot();
        let mut out: HashMap<u32, String> = table
            .iter()
            .filter(|(_, (_, exe))| keys.iter().any(|k| exe.to_lowercase().contains(k)))
            .map(|(&p, (_, e))| (p, e.clone()))
            .collect();
        loop {
            let more: Vec<(u32, String)> = table
                .iter()
                .filter(|(p, (parent, _))| !out.contains_key(p) && out.contains_key(parent))
                .map(|(&p, (_, e))| (p, e.clone()))
                .collect();
            if more.is_empty() {
                break;
            }
            out.extend(more);
        }
        out
    }

    fn text(h: HWND, class: bool) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { if class { GetClassNameW(h, &mut buf) } else { GetWindowTextW(h, &mut buf) } };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    unsafe extern "system" fn on_event(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _: u32,
        _: u32,
    ) {
        if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
            return;
        }
        let Ok(mut g) = STATE.try_lock() else { return };
        let Some(st) = g.as_mut() else { return };
        let name = match event {
            EVENT_OBJECT_CREATE => "创建",
            EVENT_OBJECT_DESTROY => "销毁",
            EVENT_OBJECT_SHOW => "显示",
            EVENT_OBJECT_HIDE => "隐藏",
            _ => return,
        };
        if event == EVENT_OBJECT_DESTROY {
            if let Some(who) = st.known.remove(&(hwnd.0 as isize)) {
                emit(st, format!("{name}  0x{:08X}  {who}", hwnd.0 as usize));
            }
            return;
        }
        if st.last_refresh.elapsed().as_millis() > 1000 {
            st.targets = targets(&st.keys);
            st.last_refresh = Instant::now();
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let class = text(hwnd, true);
        let lc = class.to_lowercase();
        let exe = match st.targets.get(&pid) {
            Some(e) => e.clone(),
            None if ANY_PROC.iter().any(|k| lc.contains(k)) => {
                snapshot().get(&pid).map(|(_, e)| format!("{e}（非会议进程）")).unwrap_or_default()
            }
            None => return,
        };
        let title = text(hwnd, false);
        let mut r = RECT::default();
        let (style, ex, vis, top) = unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
            (
                GetWindowLongW(hwnd, GWL_STYLE) as u32,
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
                IsWindowVisible(hwnd).as_bool(),
                GetParent(hwnd).map(|p| p.is_invalid()).unwrap_or(true),
            )
        };
        let who = format!("{exe}({pid})  class=\"{class}\"  title=\"{title}\"");
        st.known.insert(hwnd.0 as isize, who.clone());
        emit(
            st,
            format!(
                "{name}  0x{:08X}  {who}  {}x{}@({},{})  可见={vis} 顶层={top} style=0x{style:08X} ex=0x{ex:08X}",
                hwnd.0 as usize,
                r.right - r.left,
                r.bottom - r.top,
                r.left,
                r.top
            ),
        );
    }

    pub fn main() {
        let mut keys: Vec<String> = std::env::args().skip(1).map(|a| a.to_lowercase()).collect();
        if keys.is_empty() {
            keys = vec!["wemeet".into(), "wwmapp".into()];
        }
        let _ = std::fs::create_dir_all("target");
        let log = File::options().create(true).append(true).open("target/share_watch.log").ok();
        let t = targets(&keys);
        let names: HashSet<&String> = t.values().collect();
        {
            let mut st = State {
                start: Instant::now(),
                keys: keys.clone(),
                targets: t.clone(),
                last_refresh: Instant::now(),
                known: HashMap::new(),
                log,
            };
            emit(&mut st, format!("==== 开始采样，关键字 {keys:?}，现在的会议进程 {} 个：{names:?}", t.len()));
            *STATE.lock().unwrap() = Some(st);
        }
        println!("在这个窗口按回车打一条「标记」；Ctrl+C 结束。");
        std::thread::spawn(|| {
            let mut n = 0;
            let mut line = String::new();
            while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                n += 1;
                if let Ok(mut g) = STATE.lock()
                    && let Some(st) = g.as_mut()
                {
                    emit(st, format!("==== 标记 {n} ===="));
                }
                line.clear();
            }
        });
        unsafe {
            let hook = SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_HIDE,
                None,
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = UnhookWinEvent(hook);
        }
    }
}
