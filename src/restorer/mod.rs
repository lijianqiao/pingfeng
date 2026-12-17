//! 崩溃恢复：启动时（或 --recover）读恢复日志，把上次没恢复完的声音和窗口还回去。
//!
//! 顺序和正常恢复一样：先取消静音，再按写入的逆序恢复窗口（最早藏的最后恢复，层级还原），再放回托盘图标。
//! 弹窗、托盘预览只藏不恢复；已关闭或句柄被别的进程复用的窗口跳过。
//! 若有音频记录因对方程序当前未打开音频流而暂无法取消静音，先把已恢复的窗口、托盘和已解开的声音记上 Restored，
//! 未解开的音频记录留在恢复日志里并返回给音频线程，等对方下次发声建会话时当场补恢复；全部做完才归档清空日志。

use std::collections::HashSet;
use std::path::Path;

use crate::guard::tray;
use crate::guard::window;
use crate::muter;
use crate::store::journal::{self, AudioRecord, Entry, Journal};

pub fn recover(path: &Path) -> anyhow::Result<Vec<AudioRecord>> {
    let pending = journal::read_pending(path)?;
    if pending.bad_lines > 0 {
        tracing::warn!("恢复日志里有 {} 行读不懂，已跳过", pending.bad_lines);
    }
    if pending.is_empty() {
        tracing::debug!("没有待恢复的记录");
        if path.exists() {
            Journal::open(path)?.archive(&crate::win::file_stamp(), journal::KEEP_DONE)?;
        }
        return Ok(Vec::new());
    }
    tracing::warn!(
        "发现上次没恢复完的记录：{} 个窗口、{} 路声音、{} 个托盘图标，开始恢复",
        pending.windows.len(),
        pending.audio.len(),
        pending.trays.len()
    );
    let (unmuted, leftover_audio) = muter::restore_records(&pending.audio);
    if leftover_audio.is_empty() {
        tracing::info!("已取消静音 {unmuted} 路");
    } else {
        tracing::info!(
            "已取消静音 {unmuted} 路，另有 {} 路所在程序暂无音频会话，保留在恢复日志里等发声时补恢复",
            leftover_audio.len()
        );
    }
    let (ok, gone, still) = window::restore_logged(&pending.windows);
    tracing::info!("窗口恢复 {ok} 个，已关闭跳过 {gone} 个，仍不可见 {still} 个");
    let trays = tray::restore_records(&pending.trays);
    tracing::info!("托盘图标放回 {trays} 个");

    if path.exists() {
        let mut j = Journal::open(path)?;
        if leftover_audio.is_empty() {
            j.archive(&crate::win::file_stamp(), journal::KEEP_DONE)?;
        } else {
            let left_keys: HashSet<&str> = leftover_audio.iter().map(|r| r.key.as_str()).collect();
            let mut done = Vec::new();
            for w in &pending.windows {
                done.push(Entry::RestoredWindow { hwnd: w.hwnd });
            }
            for t in &pending.trays {
                done.push(Entry::RestoredTray { hwnd: t.hwnd, uid: t.uid });
            }
            for a in &pending.audio {
                if !left_keys.contains(a.key.as_str()) {
                    done.push(Entry::RestoredAudio { key: a.key.clone() });
                }
            }
            j.append_many(&done)?;
        }
    }
    Ok(leftover_audio)
}
