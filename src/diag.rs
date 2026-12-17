//! 排查包（`pingfeng.exe --diag`，2026-12-17 v0.1.1，打磨方案 4.2 ⑦）。
//!
//! 用户反馈问题时附上这一个文件就够：版本、系统、规则摘要、名单程序和会议软件正在运行的进程和它们顶层窗口的
//! 类名、记下来的托盘 uID、几项耗时、今天日志的最后 300 行。
//!
//! 隐私（系统设计「数据与存储 · 隐私边界」）：不写窗口标题、不写关键词内容（只写个数）、不写通知内容。
//! 写到 %LOCALAPPDATA%\Pingfeng\diag-时间.txt，写完弹框告诉用户在哪。

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::store::{config::Config, paths, rules::Rules, state::State};
use crate::win::{self, process};

/// 生成排查包，返回文件路径。
pub fn write() -> anyhow::Result<PathBuf> {
    let mut out = String::new();
    let _ = writeln!(out, "屏风排查包 {}", win::local_time());
    let _ = writeln!(out, "版本 {} · 构建 {}", env!("CARGO_PKG_VERSION"), env!("PINGFENG_BUILD_YM"));
    let _ = writeln!(out, "系统 {}", os_version());
    let _ = writeln!(out, "屏风以管理员身份运行：{}", process::self_elevated());
    let _ = writeln!(out, "数据目录 {}", paths::data_dir().display());

    let (base, why) = Rules::load(&paths::rules_override());
    let (config, cwhy) = Config::load(&paths::config_file());
    let mut rules = base.clone();
    config.apply(&mut rules);
    let _ = writeln!(out, "\n== 规则和配置\n{why}；{cwhy}");
    let _ = writeln!(out, "关键词 {} 个（内容不写）", config.keywords.len());
    let _ = writeln!(
        out,
        "开关：通知 {} · 系统通知横幅 {} · 声音 {} · 暂停播放 {} · 桌面图标 {} · 托盘图标 {} · 双击中键 {} · 离开 {} · 共享自动清场 {}",
        config.features.mute_notifications,
        if config.features.toast_only {
            format!("只藏 {:?}", config.features.toast_apps)
        } else {
            "全部藏".into()
        },
        config.features.mute_apps,
        config.features.pause_media,
        config.features.hide_desktop_icons,
        config.features.hide_tray_icons,
        config.triggers.middle_double,
        config.triggers.away,
        config.triggers.share_auto
    );
    for a in &rules.meeting_apps {
        let _ = writeln!(
            out,
            "会议软件 {}：exe {:?} 预警 {:?} 开始 {:?}{}",
            a.id,
            a.exe,
            a.warn_classes,
            a.start_classes,
            if a.start_on_create { "（按创建）" } else { "" }
        );
    }
    for a in rules.protected_apps.iter().filter(|a| a.enabled) {
        let _ = writeln!(out, "名单程序 {}：exe {:?} 子进程 {:?} 整套 {:?}", a.id, a.exe, a.child_exe, a.family);
    }

    // 正在运行的名单程序和会议软件：进程、是否管理员身份、顶层窗口类名（不写标题）
    let _ = writeln!(out, "\n== 正在运行的名单程序和会议软件");
    let table = process::process_table();
    let mut classifier = process::Classifier::new(std::sync::Arc::new(rules.clone()));
    let pids: Vec<u32> = table.keys().copied().collect();
    let infos = classifier.get_many(&pids);
    let interesting: Vec<(u32, String, String)> = pids
        .iter()
        .zip(infos)
        .filter_map(|(&p, i)| {
            let tag =
                i.meeting.clone().map(|m| format!("会议 {m}")).or(i.protected.clone().map(|a| format!("名单 {a}")))?;
            Some((p, i.exe.clone(), tag))
        })
        .collect();
    let windows = crate::guard::window::top_windows();
    for (pid, exe, tag) in &interesting {
        let mut classes: Vec<String> = windows
            .iter()
            .filter(|&&h| win::window_pid(h) == *pid)
            .map(|&h| format!("{}{}", win::class_name(h), if win::visible(h) { "(可见)" } else { "" }))
            .collect();
        classes.sort();
        classes.dedup();
        let _ = writeln!(
            out,
            "{exe}（pid {pid}，{tag}，管理员身份 {}）：{}",
            process::is_elevated(*pid),
            classes.join("、")
        );
    }

    let state = State::load(&paths::state_file());
    let _ = writeln!(out, "\n== 记下来的托盘图标 uID\n{:?}", state.tray_uids);

    let t = std::time::Instant::now();
    let n = process::process_table().len();
    let _ = writeln!(out, "\n== 耗时\n进程快照（{n} 个进程）{:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    let t = std::time::Instant::now();
    let w = crate::guard::window::top_windows().len();
    let _ = writeln!(out, "枚举顶层窗口（{w} 个）{:.3} ms", t.elapsed().as_secs_f64() * 1000.0);

    let _ = writeln!(out, "\n== 今天日志的最后 300 行（日志本身不记窗口标题）");
    if let Some(log) = latest_log() {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        for l in &lines[lines.len().saturating_sub(300)..] {
            let _ = writeln!(out, "{l}");
        }
    }

    let path = paths::data_dir().join(format!("diag-{}.txt", win::file_stamp()));
    std::fs::create_dir_all(paths::data_dir())?;
    std::fs::write(&path, out)?;
    Ok(path)
}

/// 最近改过的主进程日志文件。
fn latest_log() -> Option<PathBuf> {
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(paths::logs_dir())
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("pingfeng")))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    logs.sort();
    logs.pop().map(|(_, p)| p)
}

/// Windows 版本号（注册表 CurrentBuild / UBR / DisplayVersion）。
fn os_version() -> String {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let text = |name: &str| -> String {
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut len),
            )
        };
        if r.is_err() {
            return String::new();
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    };
    let mut ubr = 0u32;
    let mut len = 4u32;
    let _ = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut ubr as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    format!("{} {}（版本 {}.{}）", text("ProductName"), text("DisplayVersion"), text("CurrentBuild"), ubr)
}
