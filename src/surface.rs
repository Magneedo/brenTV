//! Shows what was painted in the window, and makes room under it for video.
//! winit keeps the connection to the compositor; this adds what it leaves out.

use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use anyhow::{Context, Result};
use brentv::ui::draw::Area;
use wayland_backend::client::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_registry::WlRegistry,
    wl_shm::{Format, WlShm},
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, backend::Backend, delegate_noop,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

struct Events;

pub struct Surface {
    connection: Connection,
    queue: EventQueue<Events>,
    shm: WlShm,
    compositor: WlCompositor,
    subcompositor: Option<WlSubcompositor>,
    viewporter: Option<WpViewporter>,
    inhibit: Option<ZwpIdleInhibitManagerV1>,
    /// While it is there, the screen stays on.
    awake: Option<ZwpIdleInhibitorV1>,
    surface: WlSurface,
    /// The one shown last, and the one before.
    buffers: [Option<Buffer>; 2],
    /// For the first one, if it fits.
    memory: Option<Arc<Memory>>,
}

/// Pixels that the compositor can read, too.
pub struct Memory {
    file: File,
    at: *mut c_void,
    size: usize,
}

// It is only a place.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    pub fn new(width: usize, height: usize) -> Result<Memory> {
        let size = width * height * 4;
        let file = unsafe { libc::memfd_create(c"brentv".as_ptr(), libc::MFD_CLOEXEC) };
        if file < 0 {
            return Err(std::io::Error::last_os_error()).context("no memory for the window");
        }
        let file = unsafe { File::from_raw_fd(file) };
        file.set_len(size as u64)?;
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let share = libc::MAP_SHARED;
        let at = unsafe { libc::mmap(null_mut(), size, access, share, file.as_raw_fd(), 0) };
        if at == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("no memory for the window");
        }
        Ok(Memory { file, at, size })
    }

    /// Has the system find it now. Otherwise it does while it is painted,
    /// which takes longer than the painting.
    pub fn reserve(&self) {
        unsafe { libc::madvise(self.at, self.size, libc::MADV_POPULATE_WRITE) };
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.at, self.size) };
    }
}

struct Buffer {
    buffer: WlBuffer,
    memory: Arc<Memory>,
    width: usize,
    height: usize,
    /// Not read by the compositor any more.
    free: Arc<AtomicBool>,
    /// How many frames ago it was painted.
    age: usize,
}

impl Buffer {
    fn new(
        shm: &WlShm,
        queue: &QueueHandle<Events>,
        memory: Arc<Memory>,
        width: usize,
        height: usize,
    ) -> Buffer {
        let free = Arc::new(AtomicBool::new(true));
        let pool = shm.create_pool(memory.file.as_fd(), memory.size as i32, queue, ());
        let (w, h) = (width as i32, height as i32);
        let buffer = pool.create_buffer(0, w, h, w * 4, Format::Argb8888, queue, free.clone());
        pool.destroy();
        Buffer {
            buffer,
            memory,
            width,
            height,
            free,
            age: 0,
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl Surface {
    /// Both pointers have to outlive this.
    pub unsafe fn new(
        display: *mut c_void,
        surface: *mut c_void,
        memory: Option<Arc<Memory>>,
    ) -> Result<Surface> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<Events>(&connection)?;
        let own = queue.handle();
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }?;
        Ok(Surface {
            shm: globals.bind(&own, 1..=1, ())?,
            compositor: globals.bind(&own, 1..=4, ())?,
            subcompositor: globals.bind(&own, 1..=1, ()).ok(),
            viewporter: globals.bind(&own, 1..=1, ()).ok(),
            inhibit: globals.bind(&own, 1..=1, ()).ok(),
            awake: None,
            surface: WlSurface::from_id(&connection, id)?,
            connection,
            queue,
            buffers: [None, None],
            memory,
        })
    }

    /// The pixels to paint the next frame to, and how many frames ago they
    /// were shown; 0 if nobody knows what they hold.
    pub fn pixels(&mut self, width: usize, height: usize) -> Result<(&mut [u32], usize)> {
        self.queue.dispatch_pending(&mut Events)?;
        while let Some(b) = &self.buffers[1]
            && !b.free.load(SeqCst)
        {
            self.queue.blocking_dispatch(&mut Events)?;
        }
        let fits = |b: &Buffer| (b.width, b.height) == (width, height);
        if !self.buffers[1].as_ref().is_some_and(fits) {
            // The shown one will do if the compositor has its copy.
            let shown = self.buffers[0].as_ref();
            if shown.is_some_and(|b| fits(b) && b.free.load(SeqCst)) {
                self.buffers.swap(0, 1);
            } else {
                let ready = self.memory.take();
                let memory = match ready.filter(|m| m.size == width * height * 4) {
                    Some(memory) => memory,
                    None => Arc::new(Memory::new(width, height)?),
                };
                let queue = self.queue.handle();
                self.buffers[1] = Some(Buffer::new(&self.shm, &queue, memory, width, height));
            }
        }
        let b = self.buffers[1]
            .as_mut()
            .context("no memory for the window")?;
        let pixels = unsafe { std::slice::from_raw_parts_mut(b.memory.at.cast(), width * height) };
        Ok((pixels, b.age))
    }

    /// Shows them.
    pub fn show(&mut self, changed: Area) {
        self.buffers.swap(0, 1);
        let [Some(new), old] = &mut self.buffers else {
            return;
        };
        new.age = 1;
        if let Some(old) = old.as_mut().filter(|b| b.age > 0) {
            old.age += 1;
        }
        new.free.store(false, SeqCst);
        self.surface.attach(Some(&new.buffer), 0, 0);
        let (w, h) = (changed.x1 - changed.x0, changed.y1 - changed.y0);
        self.surface.damage_buffer(changed.x0, changed.y0, w, h);
        self.surface.commit();
        let _ = self.queue.flush();
    }

    /// Gives the memory back that the compositor doesn't need, while nothing
    /// changes. The next frame is painted whole.
    pub fn rest(&mut self) {
        let _ = self.queue.dispatch_pending(&mut Events);
        for b in &mut self.buffers {
            b.take_if(|b| b.free.load(SeqCst));
        }
        let _ = self.queue.flush();
    }

    /// Keeps the screen from going dark or being locked, or lets it again.
    pub fn stay_awake(&mut self, on: bool) {
        if on == self.awake.is_some() {
            return;
        }
        let own = self.queue.handle();
        let new = self.inhibit.as_ref().filter(|_| on);
        let new = new.map(|i| i.create_inhibitor(&self.surface, &own, ()));
        if let Some(old) = std::mem::replace(&mut self.awake, new) {
            old.destroy();
        }
        let _ = self.queue.flush();
    }

    /// A surface for video under the window's own, which has to be let
    /// through; see [`brentv::ui::Canvas::hole`].
    pub fn below(&self) -> Option<Below> {
        let own = self.queue.handle();
        let surface = self.compositor.create_surface(&own, ());
        let sub = self
            .subcompositor
            .as_ref()?
            .get_subsurface(&surface, &self.surface, &own, ());
        sub.place_below(&self.surface);
        sub.set_desync();
        // The pointer is the window's.
        let nowhere = self.compositor.create_region(&own, ());
        surface.set_input_region(Some(&nowhere));
        nowhere.destroy();
        let view = self
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(&surface, &own, ()));
        let _ = self.queue.flush();
        Some(Below {
            surface,
            sub,
            view,
            connection: self.connection.clone(),
        })
    }
}

pub struct Below {
    surface: WlSurface,
    sub: WlSubsurface,
    view: Option<WpViewport>,
    connection: Connection,
}

impl Below {
    pub fn display(&self) -> *mut c_void {
        self.connection.backend().display_ptr().cast()
    }

    pub fn surface(&self) -> *mut c_void {
        self.surface.id().as_ptr().cast()
    }

    /// The size it takes in the window; its picture can have more pixels.
    pub fn size(&self, width: i32, height: i32) {
        if let Some(view) = &self.view {
            view.set_destination(width.max(1), height.max(1));
        }
    }
}

impl Drop for Below {
    fn drop(&mut self) {
        if let Some(view) = &self.view {
            view.destroy();
        }
        self.sub.destroy();
        self.surface.destroy();
        let _ = self.connection.flush();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Events,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Events>,
    ) {
    }
}

impl Dispatch<WlBuffer, Arc<AtomicBool>> for Events {
    fn event(
        _: &mut Events,
        _: &WlBuffer,
        event: wl_buffer::Event,
        free: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Events>,
    ) {
        if let wl_buffer::Event::Release = event {
            free.store(true, SeqCst);
        }
    }
}

delegate_noop!(Events: ignore WlShm);
delegate_noop!(Events: WlShmPool);
delegate_noop!(Events: WlCompositor);
delegate_noop!(Events: WlSubcompositor);
delegate_noop!(Events: WlSubsurface);
delegate_noop!(Events: WlRegion);
delegate_noop!(Events: ignore WlSurface);
delegate_noop!(Events: WpViewporter);
delegate_noop!(Events: ZwpIdleInhibitManagerV1);
delegate_noop!(Events: ZwpIdleInhibitorV1);
delegate_noop!(Events: WpViewport);
