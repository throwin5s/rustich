//! Keeps the display awake while something is playing.
//!
//! libmpv draws through the render API, so it never creates a player window and
//! never runs its own "don't sleep" logic — which is why Windows (and macOS)
//! treated playback as idleness and blanked the screen mid-stream.

pub struct KeepAwake {
    on: bool,
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

impl KeepAwake {
    pub fn new() -> KeepAwake {
        KeepAwake {
            on: false,
            #[cfg(target_os = "macos")]
            child: None,
        }
    }

    pub fn set(&mut self, on: bool) {
        if self.on == on {
            return;
        }
        self.on = on;

        #[cfg(windows)]
        windows::set(on);

        #[cfg(target_os = "macos")]
        {
            if on {
                // `-w` ties it to this process, so it cannot outlive us even
                // if the app is killed instead of closing cleanly.
                self.child = std::process::Command::new("/usr/bin/caffeinate")
                    .args(["-d", "-i", "-w", &std::process::id().to_string()])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok();
            } else if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(windows)]
mod windows {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    const CONTINUOUS: u32 = 0x8000_0000;
    const DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const SYSTEM_REQUIRED: u32 = 0x0000_0001;

    pub fn set(on: bool) {
        let flags = if on {
            CONTINUOUS | DISPLAY_REQUIRED | SYSTEM_REQUIRED
        } else {
            CONTINUOUS
        };
        unsafe {
            SetThreadExecutionState(flags);
        }
    }
}
