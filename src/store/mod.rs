//! 存储：运行时目录、识别规则、用户配置、恢复日志。纯逻辑，不依赖 Win32。

pub mod config;
pub mod journal;
pub mod paths;
pub mod rules;
pub mod state;
