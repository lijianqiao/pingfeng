//! 单实例锁：命名互斥量 Global\Pingfeng。

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

pub struct InstanceLock(HANDLE);

impl InstanceLock {
    /// 拿到锁返回 Some；已有一个屏风在运行返回 None。
    pub fn acquire() -> anyhow::Result<Option<InstanceLock>> {
        unsafe {
            let h = CreateMutexW(None, true, w!("Global\\Pingfeng"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return Ok(None);
            }
            Ok(Some(InstanceLock(h)))
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// 句柄只在主线程持有和释放，跨线程移动是安全的
unsafe impl Send for InstanceLock {}
