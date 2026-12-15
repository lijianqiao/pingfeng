//! 屏风入口：日志 → 单实例 → 按恢复日志补恢复 → 起线程 → 主线程消息循环 → 收尾。
//!
//! 线程：主线程（热键）、core、音频、钩子、意图（鼠标），见 AGENTS.md「线程模型」。
//! 参数：--recover 只按恢复日志恢复一次然后退出。

mod core;
#[cfg(windows)]
mod detector;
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
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("屏风只支持 Windows");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = run() {
        tracing::error!("屏风出错退出：{e:#}");
        eprintln!("屏风出错退出：{e:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use store::{paths, rules::Rules};

    win::init_dpi();
    let _log_guard = logging::init(&paths::logs_dir())?;
    let recover_only = std::env::args().any(|a| a == "--recover");
    let Some(_lock) = win::instance::InstanceLock::acquire()? else {
        tracing::warn!("已有一个屏风在运行，本次退出");
        return Ok(());
    };
    tracing::info!("屏风 {} 启动，数据目录 {}", env!("CARGO_PKG_VERSION"), paths::data_dir().display());

    // 上次崩溃或被强杀时没恢复完的窗口和声音，先还回去
    let journal = paths::journal_file();
    if let Err(e) = restorer::recover(&journal) {
        tracing::error!("按恢复日志恢复失败：{e:#}");
    }
    if recover_only {
        tracing::info!("--recover 完成");
        return Ok(());
    }

    let (rules, why) = Rules::load(&paths::rules_override());
    tracing::info!("{why}：{} 个会议软件，{} 个受保护程序", rules.meeting_apps.len(), rules.protected_apps.len());
    let shared = core::Shared::new(rules);

    let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
    let (audio_tx, audio_rx) = crossbeam_channel::unbounded();
    // core 线程退出时丢掉 done_tx，等它的人就知道恢复做完了
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);

    let audio = muter::spawn(shared.clone(), audio_rx, ev_tx.clone(), journal.clone())?;
    let runtime = core::runtime::Runtime::new(shared.clone(), audio_tx, &journal)?;
    let core = std::thread::Builder::new().name("core".into()).spawn(move || {
        let _done = done_tx;
        runtime.run(ev_rx);
    })?;
    let (hook, hook_tid) = detector::hook::spawn(shared.clone(), ev_tx.clone())?;
    let (intent, intent_tid) = detector::intent::spawn(shared)?;
    tracing::info!("屏风已就绪：Ctrl+Alt+H 手动清场/恢复（共享中无效），Ctrl+C 退出");

    ui::run(ev_tx.clone(), done_rx);

    tracing::info!("正在退出，先恢复全部");
    let _ = ev_tx.send(core::Event::Quit);
    let _ = core.join();
    ui::post_quit(hook_tid);
    ui::post_quit(intent_tid);
    let _ = hook.join();
    let _ = intent.join();
    let _ = audio.join();
    tracing::info!("屏风已退出");
    Ok(())
}
