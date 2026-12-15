//! guard：管窗口。window.rs 负责枚举、记录位置、隐藏、恢复；fast.rs 是钩子线程里的快路径判断
//! （新窗口露头即藏、你自己点开的放行、放行的窗口一最小化或关闭就恢复保护）。

pub mod fast;
pub mod window;
