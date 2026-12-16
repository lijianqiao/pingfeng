//! 桌面快捷方式技术验证（系统设计「守护 · 名单程序的桌面快捷方式」）。
//!
//! cargo run --example desktop_probe -- all              # 列出全部图标（含非快捷方式）
//! cargo run --example desktop_probe                      # 列出桌面上的快捷方式、目标 exe、位置，桌面的排列方式
//! cargo run --example desktop_probe -- move Weixin.exe   # 做法 2：挪到屏幕外 8 秒再挪回原位
//! cargo run --example desktop_probe -- hide Weixin.exe   # 做法 1：加「隐藏」属性 8 秒再去掉

#[cfg(windows)]
fn main() {
    if let Err(e) = imp::main() {
        println!("出错：{e:?}");
    }
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::POINT;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, SetFileAttributesW,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, IPersistFile, IServiceProvider, STGM_READ,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{
        FWF_AUTOARRANGE, FWF_SNAPTOGRID, IEnumIDList, IFolderView2, IShellBrowser, IShellFolder, IShellLinkW,
        IShellWindows, SHGDN_FORPARSING, SID_STopLevelBrowser, SVGIO_ALLVIEW, SVSI_POSITIONITEM, SWC_DESKTOP,
        SWFO_NEEDDISPATCH, ShellLink, ShellWindows, StrRetToStrW,
    };
    use windows::core::{HSTRING, Interface, PCWSTR};

    struct Item {
        pidl: *mut ITEMIDLIST,
        path: String,
        target: String,
        pos: POINT,
    }

    fn desktop_view() -> windows::core::Result<IFolderView2> {
        unsafe {
            let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let loc = VARIANT::from(0i32); // CSIDL_DESKTOP
            let empty = VARIANT::default();
            let mut hwnd = 0i32;
            let disp = sw.FindWindowSW(&loc, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
            let sp: IServiceProvider = disp.cast()?;
            let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
            let view = browser.QueryActiveShellView()?;
            view.cast()
        }
    }

    fn lnk_target(path: &str) -> String {
        unsafe {
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else {
                return String::new();
            };
            let Ok(pf) = link.cast::<IPersistFile>() else { return String::new() };
            if pf.Load(&HSTRING::from(path), STGM_READ).is_err() {
                return String::new();
            }
            let mut buf = [0u16; 520];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_err() {
                return String::new();
            }
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..n])
        }
    }

    fn items(view: &IFolderView2) -> windows::core::Result<Vec<Item>> {
        let mut out = Vec::new();
        unsafe {
            let folder: IShellFolder = view.GetFolder()?;
            let en: IEnumIDList = view.Items(SVGIO_ALLVIEW)?;
            loop {
                let mut p = [std::ptr::null_mut()];
                let mut got = 0;
                if en.Next(&mut p, Some(&mut got)).is_err() || got == 0 {
                    break;
                }
                let pidl = p[0];
                let mut sr = STRRET::default();
                if folder.GetDisplayNameOf(pidl, SHGDN_FORPARSING, &mut sr).is_err() {
                    continue;
                }
                let mut s = windows::core::PWSTR::null();
                if StrRetToStrW(&mut sr, Some(pidl), &mut s).is_err() {
                    continue;
                }
                let path = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as _));
                let target = if path.to_lowercase().ends_with(".lnk") { lnk_target(&path) } else { String::new() };
                let pos = view.GetItemPosition(pidl).unwrap_or_default();
                out.push(Item { pidl, path, target, pos });
            }
        }
        Ok(out)
    }

    fn exe_name(p: &str) -> String {
        Path::new(p).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()
    }

    fn move_item(view: &IFolderView2, it: &Item, to: POINT) -> windows::core::Result<()> {
        unsafe {
            let ap = [it.pidl as *const ITEMIDLIST];
            view.SelectAndPositionItems(1, ap.as_ptr(), Some(&to), SVSI_POSITIONITEM.0 as u32)
        }
    }

    pub fn main() -> windows::core::Result<()> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        let args: Vec<String> = std::env::args().skip(1).collect();
        let t = Instant::now();
        let view = desktop_view()?;
        let flags = unsafe { view.GetCurrentFolderFlags()? };
        println!(
            "取桌面 IFolderView 用时 {} ms；自动排列 {}，对齐到网格 {}",
            t.elapsed().as_millis(),
            flags & FWF_AUTOARRANGE.0 as u32 != 0,
            flags & FWF_SNAPTOGRID.0 as u32 != 0
        );
        let all = items(&view)?;
        println!("桌面上 {} 个图标：", all.len());
        for it in &all {
            if !it.target.is_empty() || args.first().is_some_and(|a| a == "all") {
                println!("  ({:>5},{:>5}) {}  →  {}", it.pos.x, it.pos.y, it.path, exe_name(&it.target));
            }
        }
        let (Some(mode), Some(exe)) = (args.first(), args.get(1)) else { return Ok(()) };
        let hit: Vec<&Item> = all.iter().filter(|i| exe_name(&i.target).eq_ignore_ascii_case(exe)).collect();
        if hit.is_empty() {
            println!("桌面上没有指向 {exe} 的快捷方式");
            return Ok(());
        }
        match mode.as_str() {
            "move" => {
                for it in &hit {
                    let r = move_item(&view, it, POINT { x: 30000, y: 30000 });
                    let now = unsafe { view.GetItemPosition(it.pidl).unwrap_or_default() };
                    println!("挪走 {}：{:?}，现在位置 ({},{})", it.path, r.is_ok(), now.x, now.y);
                }
                println!("看一下桌面，8 秒后挪回……");
                std::thread::sleep(Duration::from_secs(8));
                // 先看别的图标有没有被挤动
                let after = items(&view)?;
                let moved: Vec<String> = after
                    .iter()
                    .filter(|a| {
                        all.iter().any(|b| b.path == a.path && (b.pos.x != a.pos.x || b.pos.y != a.pos.y))
                            && !hit.iter().any(|h| h.path == a.path)
                    })
                    .map(|a| a.path.clone())
                    .collect();
                println!("挪走后别的图标被挤动 {} 个", moved.len());
                for it in &hit {
                    let r = move_item(&view, it, it.pos);
                    let now = unsafe { view.GetItemPosition(it.pidl).unwrap_or_default() };
                    println!(
                        "挪回 {}：{:?}，原位置 ({},{})，现在 ({},{})",
                        it.path,
                        r.is_ok(),
                        it.pos.x,
                        it.pos.y,
                        now.x,
                        now.y
                    );
                }
                std::thread::sleep(Duration::from_secs(1));
                let fin = items(&view)?;
                let diff: Vec<&Item> = fin
                    .iter()
                    .filter(|a| all.iter().any(|b| b.path == a.path && (b.pos.x != a.pos.x || b.pos.y != a.pos.y)))
                    .collect();
                println!("挪回 1 秒后位置不对的图标 {} 个", diff.len());
                if !diff.is_empty() {
                    let mut pidls = Vec::new();
                    let mut pts = Vec::new();
                    for a in &fin {
                        if let Some(b) = all.iter().find(|b| b.path == a.path) {
                            pidls.push(a.pidl as *const ITEMIDLIST);
                            pts.push(b.pos);
                        }
                    }
                    let r = unsafe {
                        view.SelectAndPositionItems(
                            pidls.len() as u32,
                            pidls.as_ptr(),
                            Some(pts.as_ptr()),
                            SVSI_POSITIONITEM.0 as u32,
                        )
                    };
                    println!("全部按快照挪回：{r:?}");
                }
            }
            "hide" => {
                for it in &hit {
                    let p = HSTRING::from(it.path.as_str());
                    let old = unsafe { GetFileAttributesW(PCWSTR(p.as_ptr())) };
                    let r = unsafe { SetFileAttributesW(&p, FILE_FLAGS_AND_ATTRIBUTES(old | FILE_ATTRIBUTE_HIDDEN.0)) };
                    println!("加隐藏属性 {}：{:?}", it.path, r);
                }
                println!("看一下桌面，8 秒后去掉……");
                std::thread::sleep(Duration::from_secs(8));
                for it in &hit {
                    let p = HSTRING::from(it.path.as_str());
                    let old = unsafe { GetFileAttributesW(PCWSTR(p.as_ptr())) };
                    let r =
                        unsafe { SetFileAttributesW(&p, FILE_FLAGS_AND_ATTRIBUTES(old & !FILE_ATTRIBUTE_HIDDEN.0)) };
                    let now = unsafe { view.GetItemPosition(it.pidl).unwrap_or_default() };
                    println!(
                        "去掉隐藏属性 {}：{:?}，原位置 ({},{})，现在 ({},{})",
                        it.path, r, it.pos.x, it.pos.y, now.x, now.y
                    );
                }
            }
            _ => println!("用法：move <exe> 或 hide <exe>"),
        }
        Ok(())
    }
}
