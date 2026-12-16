//! 暂停播放：系统媒体控制（音量浮窗里那个媒体卡片，WinRT GlobalSystemMediaTransportControlsSessionManager）。
//! 系统设计「静音与暂停播放 · 暂停播放」：
//! - 清场前只暂停「正在播放」的会话，记下暂停了哪几个；恢复时只让这几个继续播放。
//! - 不发媒体键：播放/暂停键是来回切换的，原本没在播放的会被它打开。
//! - 清场期间用户自己又点了播放的、或者会话已经没了，恢复时不碰。
//! - 只管暂停，不管来源（媒体会话不一定能对应到进程）；不在系统媒体卡片里的播放器靠静音兜底。
//! - 不写恢复日志：崩溃后没继续播放不会丢东西。
//!
//! 调用线程必须已初始化 COM（音频线程、core 线程都是 MTA）。只记来源程序 id，不记歌名、视频标题。

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

#[derive(Default)]
pub struct Media {
    /// 会话管理器（第一次用时取，取不到下次再试）
    mgr: Option<Manager>,
    /// 本轮被我们暂停的会话：(来源程序 id, 会话)
    paused: Vec<(String, Session)>,
}

fn app_of(s: &Session) -> String {
    s.SourceAppUserModelId().map(|h| String::from_utf16_lossy(&h)).unwrap_or_default()
}

fn status_of(s: &Session) -> Option<Status> {
    s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok()
}

impl Media {
    fn sessions(&mut self) -> Vec<Session> {
        if self.mgr.is_none() {
            match Manager::RequestAsync().and_then(|op| op.join()) {
                Ok(m) => self.mgr = Some(m),
                Err(e) => {
                    tracing::debug!("取系统媒体会话管理器失败：{e}");
                    return Vec::new();
                }
            }
        }
        let Some(mgr) = &self.mgr else { return Vec::new() };
        let Ok(list) = mgr.GetSessions() else { return Vec::new() };
        let n = list.Size().unwrap_or(0);
        (0..n).filter_map(|i| list.GetAt(i).ok()).collect()
    }

    /// 有没有正在播放的音视频（离开计时用：看片、听歌时不算离开）。
    pub fn playing(&mut self) -> bool {
        self.sessions().iter().any(|s| status_of(s) == Some(Status::Playing))
    }

    /// 暂停所有正在播放的，返回暂停成功的来源程序 id。
    pub fn pause_all(&mut self) -> Vec<String> {
        let mut done = Vec::new();
        for s in self.sessions() {
            if status_of(&s) != Some(Status::Playing) {
                continue;
            }
            let app = app_of(&s);
            match s.TryPauseAsync().and_then(|op| op.join()) {
                Ok(true) => {
                    done.push(app.clone());
                    self.paused.push((app, s));
                }
                Ok(false) => tracing::info!("{app} 不支持暂停，靠静音兜底"),
                Err(e) => tracing::info!("暂停 {app} 失败，靠静音兜底：{e}"),
            }
        }
        done
    }

    /// 让本轮被我们暂停、现在仍是暂停状态的会话继续播放，返回继续了几个。
    pub fn resume(&mut self) -> usize {
        let mut n = 0;
        for (app, s) in std::mem::take(&mut self.paused) {
            match status_of(&s) {
                Some(Status::Paused) => match s.TryPlayAsync().and_then(|op| op.join()) {
                    Ok(true) => {
                        n += 1;
                        tracing::info!("继续播放 {app}");
                    }
                    Ok(false) => tracing::info!("{app} 没能继续播放"),
                    Err(e) => tracing::info!("继续播放 {app} 失败：{e}"),
                },
                Some(_) => tracing::info!("{app} 清场期间状态变了（你自己点了播放或停止），不碰"),
                None => tracing::info!("{app} 的媒体会话已经没了，不碰"),
            }
        }
        n
    }
}
