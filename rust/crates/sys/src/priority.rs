//! Фоновая работа не должна мешать просмотру.

/// Понижает важность текущего потока. Не вышло — не страшно: работа пойдёт с обычной.
pub fn low_priority() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 15); // 0 — только этот поток
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}
