//! 运行时文件位置：%LOCALAPPDATA%\Pingfeng\

use std::path::PathBuf;

/// 数据目录。取不到 LOCALAPPDATA 时退回到 exe 所在目录（便携场景）。
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Pingfeng")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn journal_file() -> PathBuf {
    data_dir().join("recovery.journal")
}

/// 用户配置。
pub fn config_file() -> PathBuf {
    data_dir().join("config.json")
}

/// 运行时记下来、下次接着用的东西（托盘图标 uID 等），删掉无妨。
pub fn state_file() -> PathBuf {
    data_dir().join("state.json")
}

/// 用户本地覆盖的规则文件，存在就优先用它。
pub fn rules_override() -> PathBuf {
    data_dir().join("rules.json")
}
