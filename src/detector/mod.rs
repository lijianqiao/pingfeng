//! detector：钩子线程。
//! - share.rs：按规则识别会议软件「开始抓屏 / 共享开始 / 共享结束」
//! - hook.rs：WinEvent 钩子和消息循环，事件先给 share 识别，再给 guard 快路径
//! - intent.rs：低级鼠标钩子，记录最近一次点任务栏/托盘的时刻（单独线程）

pub mod hook;
pub mod intent;
pub mod share;
