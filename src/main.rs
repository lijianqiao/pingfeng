//! 屏风入口：日志 → 单实例 → 按恢复日志补恢复 → 读配置 → 起线程 → 主线程消息循环 → 收尾。
//!
//! 线程：主线程（托盘、热键、界面）、core、音频、钩子、意图（鼠标），见 AGENTS.md「线程模型」。
//! 参数：--recover 只按恢复日志恢复一次然后退出；--console 开一个控制台看日志；--quit 让正在运行的屏风退出；
//! --watchdog <pid> 是主进程自己拉起看门狗时用的（见 watchdog.rs）；--diag 生成排查包（见 diag.rs）。
//! v0.3 起是 Windows 子系统程序，不弹控制台（控制台会出现在共享画面里）。

#![cfg_attr(windows, windows_subsystem = "windows")]

mod core;
#[cfg(windows)]
mod detector;
#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod guard;
mod logging;
#[cfg(windows)]
mod muter;
#[cfg(windows)]
mod restorer;
mod store;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod watchdog;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("屏风只支持 Windows");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = run() {
        tracing::error!("屏风出错退出：{e:#}");
        // 没有控制台，出错要让人看得见
        let text = windows::core::HSTRING::from(format!("屏风出错退出：{e:#}"));
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                None,
                &text,
                windows::core::w!("屏风"),
                windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use store::{config::Config, paths, rules::Rules};

    win::init_dpi();
    let console = std::env::args().any(|a| a == "--console");
    if console {
        unsafe {
            let _ = windows::Win32::System::Console::AllocConsole();
        }
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--watchdog") {
        let _log_guard = logging::init(&paths::logs_dir(), false, "watchdog")?;
        let pid: u32 =
            args.get(i + 1).and_then(|s| s.parse().ok()).ok_or_else(|| anyhow::anyhow!("--watchdog 缺主进程 pid"))?;
        if let Err(e) = watchdog::run(pid) {
            tracing::error!("看门狗出错退出：{e:#}");
        }
        return Ok(());
    }
    let _log_guard = logging::init(&paths::logs_dir(), console, "pingfeng")?;
    let recover_only = std::env::args().any(|a| a == "--recover");
    if std::env::args().any(|a| a == "--diag") {
        let msg = match diag::write() {
            Ok(p) => {
                tracing::info!("排查包已生成：{}", p.display());
                format!("排查包已生成：\n{}\n\n反馈问题时附上这个文件就行（不含窗口标题和关键词内容）。", p.display())
            }
            Err(e) => format!("生成排查包失败：{e:#}"),
        };
        if console {
            println!("{msg}");
        } else {
            let text = windows::core::HSTRING::from(msg);
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    None,
                    &text,
                    windows::core::w!("屏风"),
                    windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION,
                );
            }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--quit") {
        // 安装包覆盖安装、卸载前用：让正在运行的屏风先恢复全部再退出
        let r = win::instance::quit_running(10_000);
        tracing::info!(
            "--quit：{}",
            match r {
                win::instance::QuitResult::NotRunning => "没有在运行的屏风",
                win::instance::QuitResult::Quit => "正在运行的屏风已退出",
                win::instance::QuitResult::Timeout => "等了 10 秒屏风还没退出",
                win::instance::QuitResult::Elevated => "正在运行的屏风以管理员身份运行，普通权限没法让它退出",
            }
        );
        // 退出码给安装包用：1 超时，2 对方是管理员身份
        match r {
            win::instance::QuitResult::Timeout => std::process::exit(1),
            win::instance::QuitResult::Elevated => std::process::exit(2),
            _ => {}
        }
        return Ok(());
    }
    let Some(_lock) = win::instance::InstanceLock::acquire()? else {
        tracing::warn!("已有一个屏风在运行，本次退出");
        return Ok(());
    };
    tracing::info!("屏风 {} 启动，数据目录 {}", env!("CARGO_PKG_VERSION"), paths::data_dir().display());

    // 上次崩溃或被强杀时没恢复完的窗口和声音，先还回去；对方暂无音频会话的留给音频线程等发声时补恢复
    let journal = paths::journal_file();
    let leftover_audio = match restorer::recover(&journal) {
        Ok(left) => left,
        Err(e) => {
            tracing::error!("按恢复日志恢复失败：{e:#}");
            Vec::new()
        }
    };
    if recover_only {
        tracing::info!("--recover 完成");
        return Ok(());
    }

    let (base_rules, why) = Rules::load(&paths::rules_override());
    let mut rules = base_rules.clone();
    let config_path = paths::config_file();
    let (config, cwhy) = Config::load(&config_path);
    config.apply(&mut rules);
    tracing::info!("{why}：{} 个会议软件，{} 个名单程序；{cwhy}", rules.meeting_apps.len(), rules.protected_apps.len());
    let elevated: Vec<String> = {
        let ids = win::process::elevated_apps(&rules);
        rules.protected_apps.iter().filter(|a| a.enabled && ids.contains(&a.id)).map(|a| a.name.clone()).collect()
    };
    if !elevated.is_empty() {
        tracing::warn!(
            "{} 以管理员身份运行，普通权限的屏风藏不了（Windows 限制），以管理员身份运行屏风才行",
            elevated.join("、")
        );
    }
    if !config_path.exists()
        && let Err(e) = config.save(&config_path)
    {
        tracing::warn!("写默认配置失败：{e}");
    }
    // 开机启动跟配置走（exe 挪了位置也会更新成新路径）
    if let Err(e) = win::autostart::set(config.autostart) {
        tracing::warn!("设置开机启动失败：{e}");
    }
    let shared = core::Shared::new(rules, &config);
    // 心跳块先建好，再拉起看门狗
    match win::heartbeat::Heartbeat::create(std::process::id()) {
        Ok(hb) => {
            win::heartbeat::install(hb);
            watchdog::spawn_for_self();
        }
        Err(e) => tracing::warn!("建心跳块失败，这次没有看门狗：{e}"),
    }

    let ui_hwnd = ui::create_window()?;
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
    let (audio_tx, audio_rx) = crossbeam_channel::unbounded();
    let (ui_tx, ui_rx) = crossbeam_channel::unbounded();
    // core 线程退出时丢掉 done_tx，等它的人就知道恢复做完了
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);

    let initial_deferred = leftover_audio.len();
    let audio = muter::spawn(shared.clone(), audio_rx, ev_tx.clone(), journal.clone(), leftover_audio)?;
    let link = core::runtime::UiLink { tx: ui_tx, hwnd: ui_hwnd.0 as usize as u64 };
    let runtime = core::runtime::Runtime::new(
        shared.clone(),
        base_rules.clone(),
        audio_tx,
        &journal,
        config.clone(),
        config_path.clone(),
        link,
    )?
    .with_deferred_audio(initial_deferred);
    let core = std::thread::Builder::new().name("core".into()).spawn(move || {
        let _done = done_tx;
        runtime.run(ev_rx);
    })?;
    let (hook, hook_tid) = detector::hook::spawn(shared.clone(), ev_tx.clone())?;
    let (intent, intent_tid) = detector::intent::spawn(shared.clone(), ev_tx.clone())?;
    // 托盘扫描线程：只找不改，core 退出后下次要发结果时自己结束，不用等它
    let _tray = guard::tray::spawn(shared, ev_tx.clone())?;
    tracing::info!("屏风已就绪：托盘图标左键打开弹窗、右键打开菜单；老板键 {} 清场/恢复", config.hotkeys.toggle_clear);

    ui::run(ui_hwnd, ev_tx.clone(), ui_rx, done_rx, config, base_rules, console);

    tracing::info!("正在退出，先恢复全部");
    let _ = ev_tx.send(core::Event::Quit);
    let _ = core.join();
    ui::post_quit(hook_tid);
    ui::post_quit(intent_tid);
    let _ = hook.join();
    let _ = intent.join();
    let _ = audio.join();
    // 恢复全部做完了：告诉看门狗这是正常退出
    win::heartbeat::set_clean_exit();
    tracing::info!("屏风已退出");
    Ok(())
}
