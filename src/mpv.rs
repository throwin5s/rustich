//! A minimal libmpv binding.
//!
//! Video is rendered into the app's own OpenGL context through libmpv's render
//! API: macOS has no `--wid` support, and it is the supported way to embed mpv
//! anywhere. Decoding, HLS handling and audio all happen inside mpv, which is
//! what keeps this light: no browser engine, no per-tab heaps.
//!
//! libmpv is loaded at runtime rather than linked, so the build needs no mpv
//! development files: on macOS it looks for Homebrew's `libmpv.2.dylib`, on
//! Windows for an `mpv-2.dll` / `libmpv-2.dll` next to the executable (or on
//! PATH), and on Linux for the distribution's `libmpv.so.2`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, Mutex, OnceLock};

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
        "put mpv's DLL (mpv-2.dll or libmpv-2.dll) next to rustich.exe — the release zip already contains it";

    pub fn candidates() -> Vec<String> {
        ["mpv-2.dll", "libmpv-2.dll", "libmpv-1.dll", "libmpv.dll"]
            .iter()
            .map(|name| name.to_string())
            .collect()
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
                if !address.is_null() {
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
    pub fn new() -> Result<Player, String> {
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
            // to seek back into.
            ("demuxer-max-bytes", "24MiB"),
            ("demuxer-max-back-bytes", "0"),
            ("demuxer-readahead-secs", "12"),
            ("ytdl", "no"),
            ("keep-open", "no"),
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

    /// The paint callback that draws the current video frame into egui's frame.
    pub fn render_callback(&self) -> Arc<egui_glow::CallbackFn> {
        let state = self.state.clone();
        Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
            if let Ok(mut state) = state.lock() {
                render(&mut state, painter.gl(), info);
            }
        }))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.lib.terminate_destroy)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

fn render(state: &mut RenderState, gl: &glow::Context, info: eframe::egui::PaintCallbackInfo) {
    if state.handle.is_null() {
        return;
    }

    if state.render.is_null() {
        if state.error.is_some() {
            return;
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
            return;
        }
        state.render = render;
    }

    let [width, height] = info.screen_size_px;
    if width == 0 || height == 0 {
        return;
    }
    let (width, height) = (width as i32, height as i32);

    unsafe {
        // mpv expects standard defaults when it is called.
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.viewport(0, 0, width, height);

        (state.lib.render_context_update)(state.render);

        let mut fbo = sys::mpv_opengl_fbo {
            fbo: 0,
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
