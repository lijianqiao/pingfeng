//! guard：管窗口。window.rs 负责枚举、记录位置、隐藏、恢复；fast.rs 是钩子线程里的快路径判断
//! （新窗口露头即藏、共享中你自己点开的放行、放行的窗口一最小化或关闭就恢复保护）；desktop.rs 管桌面图标；
//! tray.rs 找、藏、放回名单程序的托盘图标（含托盘扫描线程）；toast_check.rs 是横幅来源线程
//! （「只藏勾选的程序」时读被藏的系统通知横幅是谁发的，不是勾选的就放回）。

pub mod desktop;
pub mod fast;
pub mod toast_check;
pub mod tray;
pub mod window;
