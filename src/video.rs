//! The player inside the window: libmpv, which paints on a surface of its own
//! right below ours. The compositor puts both together, so a frame costs this
//! program nothing but having it painted.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};
use brentv::net::{library, symbol};

use crate::surface::Below;

type Pointer = *mut c_void;

/// Declares functions of a library that is there only if it is installed.
macro_rules! functions {
    ($name:ident: $($f:ident($($a:ty),*) $(-> $r:ty)?;)*) => {
        #[derive(Clone, Copy)]
        #[allow(non_snake_case)]
        struct $name { $($f: unsafe extern "C" fn($($a),*) $(-> $r)?),* }
        impl $name {
            fn load(names: &[&CStr]) -> Option<$name> {
                let library = library(names)?;
                Some($name { $($f: unsafe {
                    symbol(library, &CString::new(stringify!($f)).ok()?)?
                }),* })
            }
        }
    };
}

functions! { Mpv:
    mpv_create() -> Pointer;
    mpv_initialize(Pointer) -> c_int;
    mpv_set_option_string(Pointer, *const c_char, *const c_char) -> c_int;
    mpv_terminate_destroy(Pointer);
    mpv_render_context_create(*mut Pointer, Pointer, *const Param) -> c_int;
    mpv_render_context_set_update_callback(Pointer, Option<extern "C" fn(Pointer)>, Pointer);
    mpv_render_context_update(Pointer) -> u64;
    mpv_render_context_render(Pointer, *const Param) -> c_int;
    mpv_render_context_report_swap(Pointer);
    mpv_render_context_free(Pointer);
}

functions! { Egl:
    eglGetDisplay(Pointer) -> Pointer;
    eglInitialize(Pointer, *mut c_int, *mut c_int) -> u32;
    eglBindAPI(u32) -> u32;
    eglChooseConfig(Pointer, *const c_int, *mut Pointer, c_int, *mut c_int) -> u32;
    eglCreateContext(Pointer, Pointer, Pointer, *const c_int) -> Pointer;
    eglCreateWindowSurface(Pointer, Pointer, Pointer, *const c_int) -> Pointer;
    eglMakeCurrent(Pointer, Pointer, Pointer, Pointer) -> u32;
    eglSwapInterval(Pointer, c_int) -> u32;
    eglSwapBuffers(Pointer, Pointer) -> u32;
    eglGetProcAddress(*const c_char) -> Pointer;
    eglDestroySurface(Pointer, Pointer) -> u32;
    eglDestroyContext(Pointer, Pointer) -> u32;
    eglReleaseThread() -> u32;
}

functions! { Window:
    wl_egl_window_create(Pointer, c_int, c_int) -> Pointer;
    wl_egl_window_resize(Pointer, c_int, c_int, c_int, c_int);
    wl_egl_window_destroy(Pointer);
}

#[repr(C)]
struct Param {
    kind: c_int,
    data: Pointer,
}

const API: c_int = 1;
const GL_INIT: c_int = 2;
const GL_TARGET: c_int = 3;
const FLIP: c_int = 4;
const WAYLAND: c_int = 9;
const NEW_FRAME: u64 = 1;

#[repr(C)]
struct GlInit {
    address: extern "C" fn(Pointer, *const c_char) -> Pointer,
    own: Pointer,
}

/// Framebuffer, width, height and format.
#[repr(C)]
struct GlTarget(c_int, c_int, c_int, c_int);

#[derive(Default)]
struct Wanted {
    size: (i32, i32),
    resized: bool,
    look: bool,
    end: bool,
}

type Shared = Arc<(Mutex<Wanted>, Condvar)>;

fn tell(shared: &Shared, change: impl FnOnce(&mut Wanted)) {
    change(&mut shared.0.lock().unwrap_or_else(|e| e.into_inner()));
    shared.1.notify_one();
}

pub struct Video {
    shared: Shared,
    painter: JoinHandle<()>,
}

/// What the painter needs for itself.
struct Start {
    mpv: Mpv,
    egl: Egl,
    window: Window,
    player: Pointer,
    below: Below,
}
// mpv's handle may be used by any thread, and nobody else has the rest.
unsafe impl Send for Start {}

impl Video {
    /// `link` is mpv's end of a [`brentv::mpv::Link`]. `shown` is called once
    /// there is a picture. The size is in pixels.
    pub fn new(
        options: &[(String, String)],
        link: OwnedFd,
        below: Below,
        size: (i32, i32),
        shown: impl FnOnce() + Send + 'static,
    ) -> Result<Video> {
        let missing = "The embedded player needs libmpv, from the package mpv, libmpv2 or mpv-libs";
        let mpv = Mpv::load(&[c"libmpv.so.2", c"libmpv.so.1"]).context(missing)?;
        let egl = Egl::load(&[c"libEGL.so.1"]).context("libEGL is missing")?;
        let window =
            Window::load(&[c"libwayland-egl.so.1"]).context("libwayland-egl is missing")?;
        // mpv insists on numbers as in C.
        unsafe { libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr()) };
        let player = unsafe { (mpv.mpv_create)() };
        if player.is_null() {
            bail!("libmpv does not start");
        }
        let set = |name: &str, value: &str| {
            if let (Ok(name), Ok(value)) = (CString::new(name), CString::new(value)) {
                unsafe { (mpv.mpv_set_option_string)(player, name.as_ptr(), value.as_ptr()) };
            }
        };
        set("vo", "libmpv");
        set("idle", "yes");
        set("terminal", "no");
        // Frames are shown when they are due, not one refresh earlier.
        set("video-timing-offset", "0");
        // Options it doesn't know are left out.
        options.iter().for_each(|(name, value)| set(name, value));
        if unsafe { (mpv.mpv_initialize)(player) } < 0 {
            unsafe { (mpv.mpv_terminate_destroy)(player) };
            bail!("libmpv does not start");
        }
        let shared = Shared::default();
        tell(&shared, |w| w.size = size);
        let start = Start {
            mpv,
            egl,
            window,
            player,
            below,
        };
        let (ready, wait) = mpsc::channel();
        let own = shared.clone();
        let painter = std::thread::Builder::new()
            .name("video".into())
            .spawn(move || {
                // mpv leaves the link open: it is closed here, after mpv ended.
                let (start, link) = (start, link);
                unsafe {
                    if let Err(e) = paint(&start, &link, &own, &ready, shown) {
                        let _ = ready.send(Err(e));
                    }
                    (start.mpv.mpv_terminate_destroy)(start.player);
                }
            })?;
        let video = Video { shared, painter };
        wait.recv().context("libmpv does not start")??;
        Ok(video)
    }

    pub fn resize(&self, width: i32, height: i32) {
        tell(&self.shared, |w| {
            w.resized |= w.size != (width, height);
            w.size = (width, height);
        });
    }

    /// Has the player end, which may take a moment.
    pub fn end(self) -> JoinHandle<()> {
        tell(&self.shared, |w| w.end = true);
        self.painter
    }
}

extern "C" fn look(shared: Pointer) {
    let shared = unsafe { &*(shared as *const Shared) };
    tell(shared, |w| w.look = true);
}

extern "C" fn address(egl: Pointer, name: *const c_char) -> Pointer {
    unsafe { ((*(egl as *const Egl)).eglGetProcAddress)(name) }
}

/// Paints until it is told to end.
unsafe fn paint(
    s: &Start,
    link: &OwnedFd,
    shared: &Shared,
    ready: &mpsc::Sender<Result<()>>,
    shown: impl FnOnce(),
) -> Result<()> {
    unsafe {
        let egl = &s.egl;
        let display = (egl.eglGetDisplay)(s.below.display());
        if display.is_null() || (egl.eglInitialize)(display, null_mut(), null_mut()) == 0 {
            bail!("no OpenGL on this display");
        }
        const GLES: u32 = 0x30a0;
        (egl.eglBindAPI)(GLES);
        // Eight bits of each color, for windows, and OpenGL ES 2 or later.
        let look_for = [
            0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 0, 0x3033, 4, 0x3040, 4, 0x3038,
        ];
        let (mut config, mut count) = (null_mut(), 0);
        (egl.eglChooseConfig)(display, look_for.as_ptr(), &mut config, 1, &mut count);
        let context = [3, 2].map(|version| [0x3098, version, 0x3038]);
        let context = context
            .iter()
            .map(|v| (egl.eglCreateContext)(display, config, null_mut(), v.as_ptr()));
        let context = { context }.find(|c| !c.is_null()).filter(|_| count > 0);
        let context = context.context("no OpenGL ES on this display")?;
        let mut size = shared.0.lock().unwrap_or_else(|e| e.into_inner()).size;
        let window =
            (s.window.wl_egl_window_create)(s.below.surface(), size.0.max(1), size.1.max(1));
        let surface = (egl.eglCreateWindowSurface)(display, config, window, null());
        let close = || {
            (egl.eglMakeCurrent)(display, null_mut(), null_mut(), null_mut());
            if !surface.is_null() {
                (egl.eglDestroySurface)(display, surface);
            }
            (egl.eglDestroyContext)(display, context);
            (s.window.wl_egl_window_destroy)(window);
            (egl.eglReleaseThread)();
        };
        if surface.is_null() || (egl.eglMakeCurrent)(display, surface, surface, context) == 0 {
            close();
            bail!("no OpenGL surface for the video");
        }
        // The compositor takes the newest frame; mpv knows when it is due.
        (egl.eglSwapInterval)(display, 0);
        let mut init = GlInit {
            address,
            own: egl as *const Egl as Pointer,
        };
        let api = c"opengl".as_ptr() as Pointer;
        let params = [
            Param {
                kind: API,
                data: api,
            },
            Param {
                kind: GL_INIT,
                data: &raw mut init as Pointer,
            },
            Param {
                kind: WAYLAND,
                data: s.below.display(),
            },
            Param {
                kind: 0,
                data: null_mut(),
            },
        ];
        let mut painter = null_mut();
        if (s.mpv.mpv_render_context_create)(&mut painter, s.player, params.as_ptr()) < 0 {
            close();
            bail!("libmpv cannot paint on this display");
        }
        let own = shared as *const Shared as Pointer;
        (s.mpv.mpv_render_context_set_update_callback)(painter, Some(look), own);
        // Not before: without a painter, mpv leaves the picture out.
        if let Ok(link) = CString::new(format!("fd://{}", link.as_raw_fd())) {
            let name = c"input-ipc-client".as_ptr();
            (s.mpv.mpv_set_option_string)(s.player, name, link.as_ptr());
        }
        let _ = ready.send(Ok(()));
        let mut shown = Some(shown);
        loop {
            let mut wanted = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            while !(wanted.look || wanted.resized || wanted.end) {
                wanted = shared.1.wait(wanted).unwrap_or_else(|e| e.into_inner());
            }
            if wanted.end {
                break;
            }
            let looked = std::mem::take(&mut wanted.look);
            let resized = std::mem::take(&mut wanted.resized);
            size = wanted.size;
            drop(wanted);
            if resized {
                (s.window.wl_egl_window_resize)(window, size.0.max(1), size.1.max(1), 0, 0);
            }
            let new = looked && (s.mpv.mpv_render_context_update)(painter) & NEW_FRAME != 0;
            if !new && (!resized || shown.is_some()) {
                continue;
            }
            let mut target = GlTarget(0, size.0.max(1), size.1.max(1), 0);
            let mut flip: c_int = 1;
            let params = [
                Param {
                    kind: GL_TARGET,
                    data: &raw mut target as Pointer,
                },
                Param {
                    kind: FLIP,
                    data: &raw mut flip as Pointer,
                },
                Param {
                    kind: 0,
                    data: null_mut(),
                },
            ];
            (s.mpv.mpv_render_context_render)(painter, params.as_ptr());
            (egl.eglSwapBuffers)(display, surface);
            (s.mpv.mpv_render_context_report_swap)(painter);
            if let Some(shown) = shown.take() {
                shown();
            }
        }
        (s.mpv.mpv_render_context_free)(painter);
        close();
    }
    Ok(())
}
