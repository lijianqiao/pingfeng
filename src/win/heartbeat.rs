//! 主进程和看门狗之间的心跳（系统设计「可靠性与边界情况 · 看门狗」）。
//!
//! 一块命名共享内存 Local\Pingfeng.Watchdog.<主进程 pid>，只有三个原子量：
//! - beat：core 线程每秒写一次 now_ms，看门狗据此判断主进程是不是卡住了；
//! - state：运行中 / 正常退出，看门狗据此区分「正常退出」和「崩溃」；
//! - forced：看门狗要求强制恢复时置 1。钩子线程的快路径看到它就不再藏任何东西（主进程卡住时，
//!   看门狗按恢复日志放出来的窗口不能又被快路径藏回去）；core 处理完强制恢复后清 0。
//!
//! 主进程里用全局的 MAIN（install 之后才有），没装时所有函数都是空操作。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::HSTRING;

/// 主进程正在运行
pub const RUNNING: u32 = 1;
/// 主进程已经恢复完全部、正常退出
pub const CLEAN_EXIT: u32 = 2;

#[repr(C)]
pub struct Block {
    pub beat: AtomicU64,
    pub state: AtomicU32,
    pub forced: AtomicU32,
}

pub struct Heartbeat {
    map: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

// SAFETY: 映射的内存只通过原子量访问，句柄在 Drop 前一直有效。
unsafe impl Send for Heartbeat {}
unsafe impl Sync for Heartbeat {}

fn name(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\Pingfeng.Watchdog.{pid}"))
}

impl Heartbeat {
    /// 主进程建：心跳块初始全 0。
    pub fn create(pid: u32) -> windows::core::Result<Heartbeat> {
        unsafe {
            let size = std::mem::size_of::<Block>() as u32;
            let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, &name(pid))?;
            Self::map(map)
        }
    }

    /// 看门狗打开主进程建好的心跳块。
    pub fn open(pid: u32) -> windows::core::Result<Heartbeat> {
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, &name(pid))?;
            Self::map(map)
        }
    }

    /// # Safety
    /// `map` 是有效的文件映射句柄，大小至少一个 Block。
    unsafe fn map(map: HANDLE) -> windows::core::Result<Heartbeat> {
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, std::mem::size_of::<Block>()) };
        if view.Value.is_null() {
            let e = windows::core::Error::from_thread();
            unsafe {
                let _ = CloseHandle(map);
            }
            return Err(e);
        }
        Ok(Heartbeat { map, view })
    }

    pub fn block(&self) -> &Block {
        // SAFETY: view 指向至少 size_of::<Block>() 字节、按页对齐的共享内存，存活期和 self 一样长
        unsafe { &*(self.view.Value as *const Block) }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.map);
        }
    }
}

static MAIN: OnceLock<Heartbeat> = OnceLock::new();

/// 主进程启动时装上自己的心跳块。
pub fn install(hb: Heartbeat) {
    hb.block().state.store(RUNNING, Ordering::Release);
    hb.block().beat.store(super::now_ms(), Ordering::Release);
    let _ = MAIN.set(hb);
}

/// core 每秒跳一次。
pub fn beat(now_ms: u64) {
    if let Some(h) = MAIN.get() {
        h.block().beat.store(now_ms, Ordering::Release);
    }
}

/// 主进程正常退出前调。
pub fn set_clean_exit() {
    if let Some(h) = MAIN.get() {
        h.block().state.store(CLEAN_EXIT, Ordering::Release);
    }
}

/// 看门狗要求强制恢复中（快路径据此停手）。
pub fn forced() -> bool {
    MAIN.get().is_some_and(|h| h.block().forced.load(Ordering::Acquire) != 0)
}

/// core 处理完强制恢复。
pub fn clear_forced() {
    if let Some(h) = MAIN.get() {
        h.block().forced.store(0, Ordering::Release);
    }
}
