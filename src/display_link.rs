//! A clock that ticks on every refresh of the main display.
//!
//! A native scroll view, like the one AppKit gives SwiftUI, moves its content
//! on every screen refresh whether or not any input arrived that moment. An
//! egui window only paints when something asks it to, so a scroll that is
//! gliding between input events falls back to painting in bursts that follow
//! the events. This wraps CoreVideo's display link, which calls back once per
//! refresh (120 times a second on a ProMotion screen) and asks egui to paint
//! the next frame, so the glide runs at the same beat as the screen.

use std::ffi::c_void;

type CVDisplayLinkRef = *mut c_void;

type OutputCallback = extern "C" fn(
    link: *mut CVDisplayLinkRef,
    now: *const c_void,
    output_time: *const c_void,
    flags_in: u64,
    flags_out: *mut u64,
    user_info: *mut c_void,
) -> i32;

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVDisplayLinkCreateWithCGDisplay(
        display: u32,
        link_out: *mut CVDisplayLinkRef,
    ) -> i32;
    fn CVDisplayLinkSetOutputCallback(
        link: CVDisplayLinkRef,
        callback: OutputCallback,
        user_info: *mut c_void,
    ) -> i32;
    fn CVDisplayLinkStart(link: CVDisplayLinkRef) -> i32;
    fn CVDisplayLinkStop(link: CVDisplayLinkRef) -> i32;
    fn CVDisplayLinkRelease(link: CVDisplayLinkRef);
    fn CVDisplayLinkGetActualOutputVideoRefreshPeriod(link: CVDisplayLinkRef) -> f64;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
}

pub struct DisplayLink {
    link: CVDisplayLinkRef,
    ctx: *mut eframe::egui::Context,
    running: bool,
}

// The callback only uses the egui context, which is thread-safe, and the
// struct is only ever owned by the app on the main thread.
unsafe impl Send for DisplayLink {}

impl DisplayLink {
    /// Starts a display link for the main display, or returns `None` when the
    /// system will not make one. The link does not run until `start` is called.
    pub fn new(ctx: &eframe::egui::Context) -> Option<Self> {
        let mut link: CVDisplayLinkRef = std::ptr::null_mut();
        let status = unsafe { CVDisplayLinkCreateWithCGDisplay(CGMainDisplayID(), &mut link) };
        if status != 0 || link.is_null() {
            eprintln!("TRACE2 display link create failed status={status}");
            return None;
        }

        let ctx = Box::into_raw(Box::new(ctx.clone()));
        let status =
            unsafe { CVDisplayLinkSetOutputCallback(link, tick, ctx as *mut c_void) };
        if status != 0 {
            eprintln!("TRACE2 display link callback failed status={status}");
            unsafe {
                drop(Box::from_raw(ctx));
                CVDisplayLinkRelease(link);
            }
            return None;
        }

        Some(Self {
            link,
            ctx,
            running: false,
        })
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Seconds between refreshes of the display this link follows.
    pub fn refresh_period(&self) -> f32 {
        let seconds = unsafe { CVDisplayLinkGetActualOutputVideoRefreshPeriod(self.link) };
        if seconds.is_finite() && seconds > 0.0 {
            seconds as f32
        } else {
            1.0 / 120.0
        }
    }

    pub fn start(&mut self) {
        if !self.running {
            let status = unsafe { CVDisplayLinkStart(self.link) };
            if status != 0 {
                eprintln!("TRACE2 display link start failed status={status}");
            }
            self.running = status == 0;
        }
    }

    pub fn stop(&mut self) {
        if self.running {
            unsafe {
                CVDisplayLinkStop(self.link);
            }
            self.running = false;
        }
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        self.stop();
        unsafe {
            CVDisplayLinkRelease(self.link);
            drop(Box::from_raw(self.ctx));
        }
    }
}

extern "C" fn tick(
    _link: *mut CVDisplayLinkRef,
    _now: *const c_void,
    _output_time: *const c_void,
    _flags_in: u64,
    _flags_out: *mut u64,
    user_info: *mut c_void,
) -> i32 {
    // SAFETY: `user_info` is the boxed context owned by the `DisplayLink`
    // that installed this callback. The box is freed only after the link is
    // stopped in `Drop`.
    let ctx = unsafe { &*(user_info as *const eframe::egui::Context) };
    ctx.request_repaint();
    0
}
