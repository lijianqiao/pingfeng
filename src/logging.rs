//! 日志：%LOCALAPPDATA%\Pingfeng\logs\pingfeng.YYYY-MM-DD.log，按天滚动，留 7 天；有控制台（--console）时也打到控制台。
//! 级别用环境变量 PINGFENG_LOG 调，默认 info。

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::prelude::*;

/// 用本地时间（不是 UTC）打时间戳，方便和录屏、会议时间对上。
struct LocalTime;

impl FormatTime for LocalTime {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        #[cfg(windows)]
        {
            write!(w, "{}", crate::win::local_time())
        }
        #[cfg(not(windows))]
        {
            let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            write!(w, "{}.{:03}", d.as_secs(), d.subsec_millis())
        }
    }
}

/// 返回的 guard 要一直持有到程序结束，否则文件日志会丢最后几行。
/// prefix：日志文件名前缀（主进程 pingfeng，看门狗 watchdog，两个进程不写同一个文件）。
pub fn init(dir: &Path, console: bool, prefix: &str) -> anyhow::Result<WorkerGuard> {
    std::fs::create_dir_all(dir)?;
    let appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix(prefix)
        .filename_suffix("log")
        .max_log_files(7)
        .build(dir)?;
    let (file, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_env("PINGFENG_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            console.then(|| tracing_subscriber::fmt::layer().with_timer(LocalTime).with_target(false).with_ansi(false)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_timer(LocalTime)
                .with_target(false)
                .with_thread_names(true)
                .with_ansi(false)
                .with_writer(file),
        )
        .try_init()
        .map_err(|e| anyhow::anyhow!("日志初始化失败：{e}"))?;
    Ok(guard)
}
