//! 运行时记下来、下次启动接着用的东西（%LOCALAPPDATA%\Pingfeng\state.json）。不是用户设置，删掉无妨。
//!
//! - trayUids：名单程序托盘图标用过的 uID，按「exe 名|窗口类名」（小写）记。托盘扫描先试这些，
//!   不用每次把 2048 个 uID 挨个试一遍（打磨方案 P2）。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub tray_uids: BTreeMap<String, Vec<u32>>,
}

impl State {
    /// 读不到、读不懂都当成空的。
    pub fn load(path: &Path) -> State {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// 写临时文件再改名，写到一半崩溃也不会坏。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn tray_key(exe: &str, class: &str) -> String {
        format!("{}|{}", exe.to_lowercase(), class.to_lowercase())
    }

    /// 记下一个找到过的 uID，返回是不是新记的。
    pub fn remember_tray(&mut self, key: String, uid: u32) -> bool {
        let v = self.tray_uids.entry(key).or_default();
        if v.contains(&uid) {
            return false;
        }
        v.push(uid);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_remember() {
        let dir = std::env::temp_dir().join("pingfeng-test-state");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.json");
        assert_eq!(State::load(&path), State::default());
        let mut s = State::default();
        let k = State::tray_key("QQ.exe", "Qt5QWindowIcon");
        assert!(s.remember_tray(k.clone(), 3));
        assert!(!s.remember_tray(k.clone(), 3));
        s.save(&path).unwrap();
        assert_eq!(State::load(&path).tray_uids[&k], vec![3]);
        std::fs::write(&path, "不是 json").unwrap();
        assert_eq!(State::load(&path), State::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
