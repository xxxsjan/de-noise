/// MMCSS (Multimedia Class Scheduler Service) 线程优先级
/// 为音频线程设置 "Pro Audio" 优先级，降低延迟抖动

use windows::Win32::Foundation::BOOL;
use windows::Win32::System::Threading::{
    SetThreadPriority, SetThreadPriorityBoost, GetCurrentThread, THREAD_PRIORITY_TIME_CRITICAL,
};

pub struct ProAudio {
    // 当前线程伪句柄由系统管理，不能 CloseHandle，否则会影响后续同线程调用。
    // 这里只持有 RAII 标记用于提醒 drop 语义，见 Drop 实现。
    _private: (),
}

impl ProAudio {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let thread = GetCurrentThread();
            // 设置线程优先级为时间关键
            let _ = SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL);
            // 关闭线程时间片切换，减少音频线程被抢占
            let _ = SetThreadPriorityBoost(thread, BOOL(1));
            Ok(Self { _private: () })
        }
    }
}

impl Drop for ProAudio {
    fn drop(&mut self) {
        // 线程伪句柄无需也不能显式关闭，此处仅为对称结构。
    }
}