//! 技术验证：系统媒体控制（音量浮窗里那个媒体卡片）能不能用来「清场前暂停、恢复时继续」。
//!
//! 回答三个问题（系统设计「静音与暂停播放 · 暂停播放」）：
//! 1. 现在能看到哪些媒体会话（来源程序的 AppUserModelId、播放状态）；
//! 2. TryPauseAsync 能不能把正在播放的暂停，要多久；
//! 3. 隔几秒后 TryPlayAsync 能不能让它们继续播放。
//!
//! 用法（在仓库根目录）：
//!   cargo run --example media_probe              只列出会话，不动手
//!   cargo run --example media_probe -- pause     暂停正在播放的，等 5 秒，再让它们继续
//! 隐私：只打印来源程序 id 和播放状态，不打印歌名、视频标题。

#[cfg(not(windows))]
fn main() {
    eprintln!("只能在 Windows 上运行");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use std::time::{Duration, Instant};
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };

    let act = std::env::args().nth(1).unwrap_or_default() == "pause";
    let t = Instant::now();
    let mgr = Manager::RequestAsync()?.join()?;
    println!("取会话管理器用时 {} ms", t.elapsed().as_millis());
    let sessions = mgr.GetSessions()?;
    let n = sessions.Size()?;
    println!("共 {n} 个媒体会话");
    let mut playing = Vec::new();
    for i in 0..n {
        let s = sessions.GetAt(i)?;
        let app = String::from_utf16_lossy(&s.SourceAppUserModelId()?);
        let st = s.GetPlaybackInfo()?.PlaybackStatus()?;
        println!("  [{i}] {app}  状态 {st:?}");
        if st == Status::Playing {
            playing.push((app, s));
        }
    }
    if !act {
        return Ok(());
    }
    for (app, s) in &playing {
        let t = Instant::now();
        let ok = s.TryPauseAsync()?.join()?;
        println!("暂停 {app}：{ok}，用时 {} ms", t.elapsed().as_millis());
    }
    std::thread::sleep(Duration::from_millis(500));
    for (app, s) in &playing {
        println!("  {app} 现在 {:?}", s.GetPlaybackInfo()?.PlaybackStatus()?);
    }
    println!("等 5 秒后继续播放……");
    std::thread::sleep(Duration::from_secs(5));
    for (app, s) in &playing {
        let ok = s.TryPlayAsync()?.join()?;
        println!("继续 {app}：{ok}");
    }
    std::thread::sleep(Duration::from_millis(500));
    for (app, s) in &playing {
        println!("  {app} 现在 {:?}", s.GetPlaybackInfo()?.PlaybackStatus()?);
    }
    Ok(())
}
