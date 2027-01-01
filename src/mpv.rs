//! A minimal libmpv binding.
//!
//! Video is rendered into the app's own OpenGL context through libmpv's render
//! API: macOS has no `--wid` support, and it is the supported way to embed mpv
//! anywhere. Decoding, HLS handling and audio all happen inside mpv, which is
//! what keeps this light: no browser engine, no per-tab heaps.
//!
//! libmpv is loaded at runtime rather than linked, so the build needs no mpv
//! development files: on macOS and Linux it looks next to the executable first
//! (which is where the app bundle keeps its own copy), then in Homebrew's or the
//! distribution's library folders; on Windows for an `mpv-2.dll` /
//! `libmpv-2.dll` next to the executable (or on PATH).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use glow::HasContext;

#[allow(non_camel_case_types)]
mod sys {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub struct mpv_handle {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mpv_render_context {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mpv_render_param {
        pub type_: c_int,
        pub data: *mut c_void,
    }

    #[repr(C)]
    pub struct mpv_opengl_init_params {
        pub get_proc_address:
            Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
        pub get_proc_address_ctx: *mut c_void,
    }

    #[repr(C)]
    pub struct mpv_opengl_fbo {
        pub fbo: c_int,
        pub w: c_int,
        pub h: c_int,
        pub internal_format: c_int,
    }

    pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
    pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
    pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
    pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
    pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

    pub const MPV_FORMAT_FLAG: c_int = 3;
    pub const MPV_FORMAT_DOUBLE: c_int = 5;
}

/// The entry points this app needs, resolved from the shared library once.
struct Lib {
    create: unsafe extern "C" fn() -> *mut sys::mpv_handle,
    initialize: unsafe extern "C" fn(*mut sys::mpv_handle) -> c_int,
    set_option_string:
        unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char, *const c_char) -> c_int,
    set_property_string:
        unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char, *const c_char) -> c_int,
    get_property:
        unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char, c_int, *mut c_void) -> c_int,
    command: unsafe extern "C" fn(*mut sys::mpv_handle, *mut *const c_char) -> c_int,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    terminate_destroy: unsafe extern "C" fn(*mut sys::mpv_handle),
    render_context_create: unsafe extern "C" fn(
        *mut *mut sys::mpv_render_context,
        *mut sys::mpv_handle,
        *mut sys::mpv_render_param,
    ) -> c_int,
    render_context_render:
        unsafe extern "C" fn(*mut sys::mpv_render_context, *mut sys::mpv_render_param) -> c_int,
    render_context_update: unsafe extern "C" fn(*mut sys::mpv_render_context) -> u64,
    render_context_free: unsafe extern "C" fn(*mut sys::mpv_render_context),
}

impl Lib {
    fn load() -> Result<Lib, String> {
        let mut tried = Vec::new();

        for candidate in platform::candidates() {
            let Some(handle) = platform::open(&candidate) else {
                tried.push(candidate);
                continue;
            };
            match unsafe { Lib::bind(handle) } {
                Ok(lib) => return Ok(lib),
                Err(err) => tried.push(format!("{candidate}: {err}")),
            }
        }

        Err(format!(
            "libmpv is not available — {}. Looked for: {}",
            platform::HINT,
            if tried.is_empty() {
                "nothing".to_string()
            } else {
                tried.join(", ")
            }
        ))
    }

    unsafe fn bind(handle: *mut c_void) -> Result<Lib, String> {
        unsafe fn symbol<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, String> {
            let pointer = platform::symbol(handle, name);
            if pointer.is_null() {
                return Err(format!("no {name}"));
            }
            Ok(std::mem::transmute_copy(&pointer))
        }

        Ok(Lib {
            create: symbol(handle, "mpv_create")?,
            initialize: symbol(handle, "mpv_initialize")?,
            set_option_string: symbol(handle, "mpv_set_option_string")?,
            set_property_string: symbol(handle, "mpv_set_property_string")?,
            get_property: symbol(handle, "mpv_get_property")?,
            command: symbol(handle, "mpv_command")?,
            error_string: symbol(handle, "mpv_error_string")?,
            terminate_destroy: symbol(handle, "mpv_terminate_destroy")?,
            render_context_create: symbol(handle, "mpv_render_context_create")?,
            render_context_render: symbol(handle, "mpv_render_context_render")?,
            render_context_update: symbol(handle, "mpv_render_context_update")?,
            render_context_free: symbol(handle, "mpv_render_context_free")?,
        })
    }
}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn lib() -> Result<&'static Lib, String> {
    match LIB.get_or_init(Lib::load) {
        Ok(lib) => Ok(lib),
        Err(err) => Err(err.clone()),
    }
}

/// Where the shared library lives, per platform.
#[cfg(unix)]
mod platform {
    use std::ffi::{c_char, c_int, c_void, CString};

    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    const RTLD_LAZY: c_int = 0x1;

    #[cfg(target_os = "macos")]
    pub const HINT: &str = "install it with: brew install mpv";

    #[cfg(not(target_os = "macos"))]
    pub const HINT: &str = "install your distribution's libmpv package";

    pub fn candidates() -> Vec<String> {
        let mut names = Vec::new();

        // The folder the executable is in comes first: that is where the macOS
        // bundle and a folder someone unzipped keep their own copy, and an app
        // that is handed to someone else must not depend on what this Mac
        // happens to have in /opt/homebrew. A `cargo run` build has no library
        // there, so it falls through to the system's copy as it always did.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let dir = dir.to_string_lossy();
                names.push(format!("{dir}/libmpv.2.dylib"));
                names.push(format!("{dir}/libmpv.dylib"));
                names.push(format!("{dir}/libmpv.so.2"));
                names.push(format!("{dir}/libmpv.so"));
            }
        }

        if let Some(dir) = std::env::var_os("MPV_LIB_DIR") {
            let dir = dir.to_string_lossy().to_string();
            names.push(format!("{dir}/libmpv.2.dylib"));
            names.push(format!("{dir}/libmpv.dylib"));
            names.push(format!("{dir}/libmpv.so.2"));
            names.push(format!("{dir}/libmpv.so"));
        }

        for dir in [
            "/opt/homebrew/lib",
            "/usr/local/lib",
            "/usr/lib",
            "/usr/lib/x86_64-linux-gnu",
        ] {
            names.push(format!("{dir}/libmpv.2.dylib"));
            names.push(format!("{dir}/libmpv.dylib"));
        }

        // Plain names go through the system loader (DYLD paths, ldconfig).
        for name in [
            "libmpv.so.2",
            "libmpv.so.1",
            "libmpv.so",
            "libmpv.2.dylib",
            "libmpv.dylib",
        ] {
            names.push(name.to_string());
        }

        names
    }

    pub fn open(name: &str) -> Option<*mut c_void> {
        let path = CString::new(name).ok()?;
        let handle = unsafe { dlopen(path.as_ptr(), RTLD_LAZY) };
        if handle.is_null() {
            None
        } else {
            Some(handle)
        }
    }

    pub fn symbol(handle: *mut c_void, name: &str) -> *mut c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null_mut();
        };
        unsafe { dlsym(handle, name.as_ptr()) }
    }

    /// Resolves a GL entry point by name. On macOS every OpenGL function the
    /// framework exports (core 4.1 and below) is reachable through `dlsym`, so
    /// the current context does not have to provide a loader.
    pub fn gl_address(name: &str) -> *mut c_void {
        static OPENGL_FRAMEWORK: std::sync::atomic::AtomicPtr<c_void> =
            std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
        const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

        let Ok(symbol_name) = CString::new(name) else {
            return std::ptr::null_mut();
        };

        let address = unsafe { dlsym(RTLD_DEFAULT, symbol_name.as_ptr()) };
        if !address.is_null() {
            return address;
        }

        let mut handle = OPENGL_FRAMEWORK.load(std::sync::atomic::Ordering::Relaxed);
        if handle.is_null() {
            if let Ok(path) = CString::new("/System/Library/Frameworks/OpenGL.framework/OpenGL") {
                handle = unsafe { dlopen(path.as_ptr(), RTLD_LAZY) };
            }
            OPENGL_FRAMEWORK.store(handle, std::sync::atomic::Ordering::Relaxed);
        }
        unsafe { dlsym(handle, symbol_name.as_ptr()) }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::{c_char, c_void, CString};

    extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    pub const HINT: &str =
        "put mpv's DLL (mpv-2.dll or libmpv-2.dll) next to rustich.exe — the installer already contains it";

    pub fn candidates() -> Vec<String> {
        let dlls = ["mpv-2.dll", "libmpv-2.dll", "libmpv-1.dll", "libmpv.dll"];
        let mut names = Vec::new();

        // Check next to the executable and MPV_LIB_DIR first, matching Unix so
        // launches from another working directory still find the bundled DLL.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let dir = dir.to_string_lossy();
                for dll in dlls {
                    names.push(format!("{dir}\\{dll}"));
                }
            }
        }
        if let Some(dir) = std::env::var_os("MPV_LIB_DIR") {
            let dir = dir.to_string_lossy();
            for dll in dlls {
                names.push(format!("{dir}\\{dll}"));
            }
        }
        for dll in dlls {
            names.push(dll.to_string());
        }
        names
    }

    pub fn open(name: &str) -> Option<*mut c_void> {
        let path = CString::new(name).ok()?;
        let handle = unsafe { LoadLibraryA(path.as_ptr()) };
        if handle.is_null() {
            None
        } else {
            Some(handle)
        }
    }

    pub fn symbol(handle: *mut c_void, name: &str) -> *mut c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null_mut();
        };
        unsafe { GetProcAddress(handle, name.as_ptr()) }
    }

    /// OpenGL entry points above 1.1 only exist behind `wglGetProcAddress`;
    /// the core ones live in opengl32.dll.
    pub fn gl_address(name: &str) -> *mut c_void {
        type WglGetProcAddress = unsafe extern "system" fn(*const c_char) -> *mut c_void;

        static WGL: std::sync::OnceLock<Option<WglGetProcAddress>> = std::sync::OnceLock::new();
        static OPENGL32: std::sync::atomic::AtomicPtr<c_void> =
            std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

        fn opengl32() -> *mut c_void {
            let mut module = OPENGL32.load(std::sync::atomic::Ordering::Relaxed);
            if module.is_null() {
                module = open("opengl32.dll").unwrap_or(std::ptr::null_mut());
                OPENGL32.store(module, std::sync::atomic::Ordering::Relaxed);
            }
            module
        }

        let wgl = WGL.get_or_init(|| {
            let module = opengl32();
            if module.is_null() {
                return None;
            }
            let pointer = symbol(module, "wglGetProcAddress");
            if pointer.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy(&pointer) })
            }
        });

        if let Some(wgl) = wgl {
            if let Ok(cname) = CString::new(name) {
                let address = unsafe { wgl(cname.as_ptr()) };
                // wglGetProcAddress may use 1, 2, 3 or -1 as "not found".
                let raw = address as usize;
                if raw > 3 && raw != usize::MAX {
                    return address;
                }
            }
        }

        let module = opengl32();
        if module.is_null() {
            return std::ptr::null_mut();
        }
        symbol(module, name)
    }
}

struct RenderState {
    lib: &'static Lib,
    handle: *mut sys::mpv_handle,
    render: *mut sys::mpv_render_context,
    error: Option<String>,
    frames: u64,
    /// The offscreen picture of one tile of a multi view; empty when the video
    /// fills the window, which is the case for one channel.
    target: Option<Target>,
    /// How often the callback asks mpv for a new picture; `None` is every
    /// pass, which is what a picture being watched wants.
    interval: Option<Duration>,
    /// When the target was last drawn from mpv, for `interval`.
    drawn_at: Option<Instant>,
    /// Holds the picture where it is — for a preview while the window is
    /// being scrolled, so the frames spent scrolling only copy it.
    held: bool,
    /// The framebuffer egui's painter had bound when this player first drew.
    /// Asking the driver for it on every tile of every pass makes the driver
    /// flush its pending work, so it is read once and kept.
    previous_fbo: Option<u32>,
}

// The pointers are only ever touched from the main thread: `handle` from the
// app's update(), `render` from egui's paint callback, which also runs there.
unsafe impl Send for RenderState {}

pub struct Player {
    lib: &'static Lib,
    handle: *mut sys::mpv_handle,
    state: Arc<Mutex<RenderState>>,
}

unsafe impl Send for Player {}

impl Player {
    pub fn new(live: bool) -> Result<Player, String> {
        let lib = lib()?;
        let handle = unsafe { (lib.create)() };
        if handle.is_null() {
            return Err("could not create the mpv player".to_string());
        }

        let options = [
            // Draw through the render API into the app's GL context.
            ("vo", "libmpv"),
            ("idle", "yes"),
            ("config", "no"),
            ("terminal", "no"),
            ("input-default-bindings", "no"),
            ("osc", "no"),
            ("osd-level", "0"),
            // Hardware decoding keeps the CPU (and the fans) quiet.
            ("hwdec", "auto-safe"),
            ("cache", "yes"),
            // Small, bounded buffers. mpv's default is 150 MiB of demuxer cache
            // and 50 MiB of seek-back history; for a live stream a dozen seconds
            // of look-ahead is plenty to ride out a hiccup, and there is nothing
            // to seek back into. The byte ceiling sits above what twelve seconds
            // of a 1080p60 stream takes, so it is the seconds that bound the
            // buffer rather than a byte cap that clips it on the busiest
            // channels.
            ("demuxer-max-bytes", "32MiB"),
            ("demuxer-max-back-bytes", "0"),
            ("demuxer-readahead-secs", "12"),
            ("ytdl", "no"),
            ("keep-open", "no"),
            // A stream the container says cannot be seeked (an HLS broadcast,
            // or a growing live stream) still allows jumping what mpv has
            // already read; past broadcasts need that for their seek bar.
            ("force-seekable", "yes"),
            ("audio-client-name", "Rustich"),
            ("title", "Rustich"),
            ("user-agent", crate::twitch::UA),
        ];

        for (name, value) in options {
            let name = cstr(name);
            let value = cstr(value);
            unsafe {
                (lib.set_option_string)(handle, name.as_ptr(), value.as_ptr());
            }
        }
        if live {
            // The live stream arrives at one second per second. Let mpv keep
            // playing what has already arrived instead of pausing to build a
            // buffer: that wait alone put the picture seconds behind.
            let name = cstr("cache-pause");
            let value = cstr("no");
            unsafe {
                (lib.set_option_string)(handle, name.as_ptr(), value.as_ptr());
            }
        }

        let result = unsafe { (lib.initialize)(handle) };
        if result < 0 {
            let message = error_string(lib, result);
            unsafe { (lib.terminate_destroy)(handle) };
            return Err(format!("could not start the mpv player: {message}"));
        }

        Ok(Player {
            lib,
            handle,
            state: Arc::new(Mutex::new(RenderState {
                lib,
                handle,
                render: std::ptr::null_mut(),
                error: None,
                frames: 0,
                target: None,
                interval: None,
                drawn_at: None,
                held: false,
                previous_fbo: None,
            })),
        })
    }

    pub fn load(&self, url: &str) -> Result<(), String> {
        self.command(&["loadfile", url, "replace"])
    }

    pub fn stop(&self) {
        let _ = self.command(&["stop"]);
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let args: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());

        let result = unsafe { (self.lib.command)(self.handle, pointers.as_mut_ptr()) };
        if result < 0 {
            return Err(error_string(self.lib, result));
        }
        Ok(())
    }

    pub fn set_property(&self, name: &str, value: &str) {
        let name = cstr(name);
        let value = cstr(value);
        unsafe {
            (self.lib.set_property_string)(self.handle, name.as_ptr(), value.as_ptr());
        }
    }

    pub fn set_volume(&self, volume: f64) {
        self.set_property("volume", &format!("{volume:.0}"));
    }

    pub fn set_mute(&self, muted: bool) {
        self.set_property("mute", if muted { "yes" } else { "no" });
    }

    pub fn set_paused(&self, paused: bool) {
        self.set_property("pause", if paused { "yes" } else { "no" });
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        let name = cstr(name);
        let mut value: c_int = 0;
        let result = unsafe {
            (self.lib.get_property)(
                self.handle,
                name.as_ptr(),
                sys::MPV_FORMAT_FLAG,
                &mut value as *mut c_int as *mut c_void,
            )
        };
        if result < 0 {
            None
        } else {
            Some(value != 0)
        }
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        let name = cstr(name);
        let mut value: f64 = 0.0;
        let result = unsafe {
            (self.lib.get_property)(
                self.handle,
                name.as_ptr(),
                sys::MPV_FORMAT_DOUBLE,
                &mut value as *mut f64 as *mut c_void,
            )
        };
        if result < 0 {
            None
        } else {
            Some(value)
        }
    }

    /// True once the OpenGL render context exists, which has to happen before a
    /// file is loaded (otherwise mpv cannot initialise its video output).
    pub fn render_ready(&self) -> bool {
        self.state
            .lock()
            .map(|state| !state.render.is_null())
            .unwrap_or(false)
    }

    /// How many frames the app's render callback has drawn.
    pub fn rendered_frames(&self) -> u64 {
        self.state.lock().map(|state| state.frames).unwrap_or(0)
    }

    pub fn render_error(&self) -> Option<String> {
        self.state.lock().ok().and_then(|s| s.error.clone())
    }

    /// Last resort when the render context cannot be created: let mpv open its
    /// own window instead of showing nothing.
    pub fn use_own_window(&self) {
        self.set_property("vo", "gpu-next");
        self.set_property("force-window", "yes");
    }

    /// Asks the paint callback for a new picture from mpv only this often.
    /// The callback still copies the last picture on every pass, so the window
    /// can repaint for scrolling and hover without making mpv draw each time.
    pub fn set_frame_interval(&self, interval: Duration) {
        if let Ok(mut state) = self.state.lock() {
            state.interval = Some(interval);
        }
    }

    /// Stops fresh pictures while it is set, so the passes spent scrolling
    /// copy the frame already drawn instead of asking mpv for another one.
    pub fn set_frames_held(&self, held: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.held = held;
        }
    }

    /// The paint callback that draws the current video frame into egui's frame.
    pub fn render_callback(&self) -> Arc<egui_glow::CallbackFn> {
        let state = self.state.clone();
        Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
            if let Ok(mut state) = state.lock() {
                render(&mut state, painter.gl(), info);
            }
        }))
    }

    /// Gives the player, its video output and the OpenGL context mpv renders
    /// through back, in the order mpv asks for: the render context before the
    /// core that owns it.
    ///
    /// Both pointers are cleared first, because a paint callback for this tile
    /// may still be queued for the frame being drawn: it then finds nothing to
    /// draw instead of calling into a core that no longer exists, which is what
    /// used to take the whole app down when a stream was stopped or its tab
    /// closed.
    fn close(&mut self) {
        if self.handle.is_null() {
            return;
        }

        let render = match self.state.lock() {
            Ok(mut state) => {
                state.handle = std::ptr::null_mut();
                let render = state.render;
                state.render = std::ptr::null_mut();
                // A tile's off-screen picture is a texture of this app, not of
                // mpv, and can only be deleted with a GL context current.
                if let Some(target) = state.target.take() {
                    if let Ok(mut graves) = GRAVEYARD.lock() {
                        graves.push(target);
                    }
                }
                render
            }
            Err(_) => std::ptr::null_mut(),
        };

        if !render.is_null() {
            unsafe { (self.lib.render_context_free)(render) };
        }
        unsafe { (self.lib.terminate_destroy)(self.handle) };
        self.handle = std::ptr::null_mut();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.close();
    }
}

/// The offscreen picture of one tile of a multi view: mpv draws into a texture
/// of the tile's own size, and the picture is copied into the window where the
/// tile sits. A quarter of the pixels is a quarter of the work, and mpv never
/// has to know that it shares the window with three other streams.
struct Target {
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    width: i32,
    height: i32,
}

/// Targets of players that are gone. They belong to the app's OpenGL context,
/// so they cannot be deleted where the player is dropped — a player gives its
/// pictures back from `App::tick`, which runs before the frame is painted but
/// without a context of its own to delete anything in. The next paint callback
/// collects them.
static GRAVEYARD: Mutex<Vec<Target>> = Mutex::new(Vec::new());

/// Deletes the off-screen pictures of players that have gone, now that a GL
/// context is at hand.
fn sweep(gl: &glow::Context) {
    let Ok(mut graves) = GRAVEYARD.lock() else {
        return;
    };
    if graves.is_empty() {
        return;
    }
    for target in graves.drain(..) {
        unsafe {
            gl.delete_framebuffer(target.fbo);
            gl.delete_texture(target.texture);
        }
    }
}

/// Creates the render context once, on the first frame; false when it failed.
fn ensure_context(state: &mut RenderState) -> bool {
    if !state.render.is_null() {
        return true;
    }
    if state.error.is_some() {
        return false;
    }

    let mut init = sys::mpv_opengl_init_params {
        get_proc_address: Some(get_proc_address),
        get_proc_address_ctx: std::ptr::null_mut(),
    };
    let api = cstr("opengl");
    let mut params = [
        sys::mpv_render_param {
            type_: sys::MPV_RENDER_PARAM_API_TYPE,
            data: api.as_ptr() as *mut c_void,
        },
        sys::mpv_render_param {
            type_: sys::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
            data: &mut init as *mut sys::mpv_opengl_init_params as *mut c_void,
        },
        sys::mpv_render_param {
            type_: 0,
            data: std::ptr::null_mut(),
        },
    ];

    let mut render: *mut sys::mpv_render_context = std::ptr::null_mut();
    let result = unsafe {
        (state.lib.render_context_create)(&mut render, state.handle, params.as_mut_ptr())
    };
    if result < 0 {
        state.error = Some(error_string(state.lib, result));
        return false;
    }
    state.render = render;
    true
}

/// The offscreen target for a tile, rebuilt when the tile changes size.
fn ensure_target(
    state: &mut RenderState,
    gl: &glow::Context,
    width: i32,
    height: i32,
) -> Option<u32> {
    if let Some(target) = &state.target {
        if target.width == width && target.height == height {
            return Some(target.fbo.0.get());
        }
    }

    release_target(state, gl);

    unsafe {
        // Whatever egui's painter had bound, so its own drawing is not moved
        // onto the window or off it by this.
        let previous = *state
            .previous_fbo
            .get_or_insert_with(|| gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) as u32);

        let texture = gl.create_texture().ok()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );

        let Some(fbo) = gl.create_framebuffer().ok() else {
            gl.delete_texture(texture);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, framebuffer(previous));
            return None;
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let complete = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;

        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, framebuffer(previous));

        if !complete {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(texture);
            return None;
        }

        state.target = Some(Target {
            fbo,
            texture,
            width,
            height,
        });
        Some(fbo.0.get())
    }
}

fn release_target(state: &mut RenderState, gl: &glow::Context) {
    if let Some(target) = state.target.take() {
        unsafe {
            gl.delete_framebuffer(target.fbo);
            gl.delete_texture(target.texture);
        }
    }
}

fn render(state: &mut RenderState, gl: &glow::Context, info: eframe::egui::PaintCallbackInfo) {
    sweep(gl);

    if state.handle.is_null() || !ensure_context(state) {
        return;
    }

    let viewport = info.viewport_in_pixels();
    if viewport.width_px <= 0 || viewport.height_px <= 0 {
        return;
    }
    // Where egui clips this callback, in window coordinates. mpv sets the
    // scissor box in its own target's coordinates while it renders, so the
    // copy below has to put egui's window-space box back first or the picture
    // is clipped to the window's bottom-left corner whenever a new frame is
    // drawn, and only shows on passes that copy the old one.
    let clip = info.clip_rect_in_pixels();

    // One channel fills the window, and mpv draws straight into it as it always
    // has. A tile of a multi view draws into a texture of its own size instead,
    // which is then copied into the window where the tile sits.
    let whole = viewport.width_px == info.screen_size_px[0] as i32
        && viewport.height_px == info.screen_size_px[1] as i32;

    if whole {
        draw(state, gl, None, viewport.width_px, viewport.height_px);
        return;
    }

    // Wherever egui's painter had been drawing before this callback.
    let previous = *state
        .previous_fbo
        .get_or_insert_with(|| unsafe { gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) as u32 });

    // A small preview goes at a frame rate of its own: the window paints
    // again for every scroll and hover, far more often than a thumbnail
    // needs a new picture, and asking mpv to draw on every one of those
    // passes is what made scrolling the home screen stutter. While the screen
    // is scrolling mpv is never asked for a picture, even when the preview's
    // width moved a pixel because the scrollbar slid in: the old picture is
    // copied across scaled until the scroll ends. A target of a new size is
    // rebuilt on the next picture that is due, not on the pass that noticed
    // the size, so a sliding scrollbar cannot trigger a burst of draws.
    let due = !state.held
        && match (state.interval, state.drawn_at) {
            (Some(interval), Some(at)) => at.elapsed() >= interval,
            _ => true,
        };
    let (target, source_width, source_height) = if due {
        let Some(target) = ensure_target(state, gl, viewport.width_px, viewport.height_px) else {
            return;
        };
        (target, viewport.width_px, viewport.height_px)
    } else {
        let Some(target) = state.target.as_ref() else {
            return;
        };
        (target.fbo.0.get(), target.width, target.height)
    };

    unsafe {
        if due {
            // The scissor egui set is in window coordinates, where it would clip a
            // texture that has a corner of its own.
            gl.disable(glow::SCISSOR_TEST);
            draw(
                state,
                gl,
                Some(target),
                viewport.width_px,
                viewport.height_px,
            );
        }

        // The copy reads the tile and writes the window, which are two
        // different framebuffers: one binding cannot be both ends of it.
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, framebuffer(target));
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, framebuffer(previous));
        gl.enable(glow::SCISSOR_TEST);
        gl.scissor(
            clip.left_px,
            clip.from_bottom_px,
            clip.width_px.max(0),
            clip.height_px.max(0),
        );

        // The tile's picture, into the window at the place egui gave us.
        gl.blit_framebuffer(
            0,
            0,
            source_width,
            source_height,
            viewport.left_px,
            viewport.from_bottom_px,
            viewport.left_px + viewport.width_px,
            viewport.from_bottom_px + viewport.height_px,
            glow::COLOR_BUFFER_BIT,
            glow::NEAREST,
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, framebuffer(previous));
        gl.viewport(
            0,
            0,
            info.screen_size_px[0] as i32,
            info.screen_size_px[1] as i32,
        );
    }

    if due {
        state.drawn_at = Some(Instant::now());
    }
}

/// Draws the current frame into `target` at `width`×`height`; none means the
/// window, drawn into wherever egui's painter had been drawing.
fn draw(state: &mut RenderState, gl: &glow::Context, target: Option<u32>, width: i32, height: i32) {
    unsafe {
        if let Some(target) = target {
            gl.bind_framebuffer(glow::FRAMEBUFFER, framebuffer(target));
        }

        // mpv expects standard defaults when it is called.
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.viewport(0, 0, width, height);

        (state.lib.render_context_update)(state.render);

        let mut fbo = sys::mpv_opengl_fbo {
            fbo: target.unwrap_or(0) as i32,
            w: width,
            h: height,
            internal_format: 0,
        };
        let mut flip: c_int = 1;
        let mut block_for_target_time: c_int = 0;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_OPENGL_FBO,
                data: &mut fbo as *mut sys::mpv_opengl_fbo as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_FLIP_Y,
                data: &mut flip as *mut c_int as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: &mut block_for_target_time as *mut c_int as *mut c_void,
            },
            sys::mpv_render_param {
                type_: 0,
                data: std::ptr::null_mut(),
            },
        ];
        let code = (state.lib.render_context_render)(state.render, params.as_mut_ptr());
        state.frames = state.frames.wrapping_add(1);
        if code < 0 {
            state.error = Some(error_string(state.lib, code));
        }

        // Whatever mpv changed, egui needs premultiplied alpha blending again.
        gl.enable(glow::BLEND);
        gl.blend_equation_separate(glow::FUNC_ADD, glow::FUNC_ADD);
        gl.blend_func_separate(
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
        );
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.color_mask(true, true, true, true);
        gl.viewport(0, 0, width, height);
    }
}

/// A framebuffer by its GL name; zero is the window.
fn framebuffer(id: u32) -> Option<glow::NativeFramebuffer> {
    std::num::NonZeroU32::new(id).map(glow::NativeFramebuffer)
}

/// The loader mpv uses to resolve OpenGL entry points in the app's context.
unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(name) = CStr::from_ptr(name).to_str() else {
        return std::ptr::null_mut();
    };
    platform::gl_address(name)
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn error_string(lib: &Lib, code: c_int) -> String {
    unsafe {
        let message = (lib.error_string)(code);
        if message.is_null() {
            format!("mpv error {code}")
        } else {
            CStr::from_ptr(message).to_string_lossy().to_string()
        }
    }
}
