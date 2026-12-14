//! DPI awareness, set once before the first window is created.
//!
//! Without it Windows treats the process as DPI-unaware and virtualises every
//! size it is given, while GPUI still renders at the monitor scale. On a 200%
//! display that draws the whole UI at double size inside a normally sized
//! window, so panels run off the right edge. Declaring per-monitor support keeps
//! logical pixels and drawn pixels in step.

#[cfg(windows)]
pub fn enable_per_monitor() {
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 is -4; the older
    // SetProcessDPIAware is the fallback for builds before Windows 10 1703.
    unsafe {
        if SetProcessDpiAwarenessContext(-4) == 0 {
            SetProcessDPIAware();
        }
    }
}

#[cfg(not(windows))]
pub fn enable_per_monitor() {}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    fn SetProcessDPIAware() -> i32;
}


