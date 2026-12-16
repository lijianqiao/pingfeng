//! 崩溃恢复：启动时（或 --recover）读恢复日志，把上次没恢复完的声音和窗口还回去。
//!
//! 顺序和正常恢复一样：先取消静音，再按写入的逆序恢复窗口（最早藏的最后恢复，层级还原），再放回托盘图标。
//! 弹窗、托盘预览只藏不恢复；已关闭或句柄被别的进程复用的窗口跳过。全部做完清空日志。

use std::path::Path;

use crate::guard::tray;
use crate::guard::window::{self, RestoreResult};
use crate::muter;
use crate::store::journal::{self, Journal};

pub fn recover(path: &Path) -> anyhow::Result<()> {
    let pending = journal::read_pending(path)?;
    if pending.bad_lines > 0 {
        tracing::warn!("恢复日志里有 {} 行读不懂，已跳过", pending.bad_lines);
    }
    if pending.is_empty() {
        tracing::debug!("没有待恢复的记录");
    } else {
        tracing::warn!(
            "发现上次没恢复完的记录：{} 个窗口、{} 路声音、{} 个托盘图标，开始恢复",
            pending.windows.len(),
            pending.audio.len(),
            pending.trays.len()
        );
        let unmuted = muter::restore_records(&pending.audio);
        tracing::info!("已取消静音 {unmuted} 路");
        let (mut ok, mut gone, mut still) = (0, 0, 0);
        for rec in pending.windows.iter().rev().filter(|r| r.kind.restorable()) {
            match window::restore(rec) {
                RestoreResult::Restored => ok += 1,
                RestoreResult::Gone => gone += 1,
                RestoreResult::StillHidden => {
                    still += 1;
                    tracing::warn!("{}（0x{:X}）恢复后仍不可见", rec.exe, rec.hwnd);
                }
                RestoreResult::Hung => {
                    still += 1;
                    tracing::warn!("{}（0x{:X}）所在程序未响应，这次没能恢复", rec.exe, rec.hwnd);
                }
            }
        }
        tracing::info!("窗口恢复 {ok} 个，已关闭跳过 {gone} 个，仍不可见 {still} 个");
        let trays = tray::restore_records(&pending.trays);
        tracing::info!("托盘图标放回 {trays} 个");
    }
    if path.exists() {
        Journal::open(path)?.archive(&crate::win::file_stamp(), journal::KEEP_DONE)?;
    }
    Ok(())
}
