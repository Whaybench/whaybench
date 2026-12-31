//! The window's picture handed to the desktop without the graphics driver, under WSL. No GPU memory can be shared with
//! the desktop there (no dmabuf), so Mesa's eglSwapBuffers reads the whole picture back and copies it from memory to
//! memory more than once, whatever changed: 11 ms for a window of 2560x1408, most of a frame. Here the rows that
//! changed are read straight into the memory shared with the desktop, in about half the time. Where a dmabuf is
//! shared, eglSwapBuffers copies nothing and stays.
use std::{cell::RefCell, os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd}, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}}};

use smithay::{
    backend::{allocator::Fourcc, renderer::{Offscreen, gles::{GlesRenderer, GlesTexture, ffi}}, winit::WinitGraphicsBackend},
    reexports::winit::{raw_window_handle::{RawDisplayHandle, RawWindowHandle}},
    utils::{Physical, Rectangle, Size},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, backend::{Backend, ObjectId}, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer::{self, WlBuffer}, wl_registry::{self, WlRegistry}, wl_shm::{self, WlShm}, wl_shm_pool::WlShmPool, wl_surface::WlSurface},
};

struct Events;
delegate_noop!(Events: ignore WlShm);
delegate_noop!(Events: WlShmPool);
impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlBuffer, Arc<AtomicBool>> for Events {
    fn event(_: &mut Self, _: &WlBuffer, event: wl_buffer::Event, busy: &Arc<AtomicBool>, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event { busy.store(false, Ordering::Relaxed); }
    }
}

/// One picture in memory shared with the desktop.
struct Buffer {
    wl: WlBuffer,
    at: *mut libc::c_void,
    len: usize,
    /// The desktop still reads it.
    busy: Arc<AtomicBool>,
    /// The rows (from, to) that changed since it was last written.
    stale: (i32, i32),
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
        // SAFETY: the mapping made in `buffer`, used by nothing else.
        unsafe { libc::munmap(self.at, self.len); }
    }
}

/// More than this and the desktop is waited for, as eglSwapBuffers does.
const BUFFERS: usize = 4;

pub struct Straight {
    buffers: Vec<Buffer>,
    /// What the window is drawn into, kept from frame to frame.
    picture: Option<GlesTexture>,
    size: Size<i32, Physical>,
    /// The picture is new: nothing of a frame before is in it.
    pub blank: bool,
    fbo: u32,
    shm: WlShm,
    surface: WlSurface,
    queue: EventQueue<Events>,
    conn: Connection,
    /// Last, so dropped last: the window and the connection the objects above are of.
    _backend: Rc<RefCell<WinitGraphicsBackend<GlesRenderer>>>,
}

impl Straight {
    /// Under WSL only: its GPU is /dev/dxg.
    pub fn new(backend: &Rc<RefCell<WinitGraphicsBackend<GlesRenderer>>>) -> Option<Result<Self, String>> {
        std::path::Path::new("/dev/dxg").exists().then(|| Self::connect(backend))
    }

    fn connect(backend: &Rc<RefCell<WinitGraphicsBackend<GlesRenderer>>>) -> Result<Self, String> {
        let (display, surface) = {
            let b = backend.borrow();
            let (d, w) = (b.window().rwh_06_display_handle().display_handle(), b.window().rwh_06_window_handle().window_handle());
            match (d.map_err(|e| e.to_string())?.as_raw(), w.map_err(|e| e.to_string())?.as_raw()) {
                (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => (d.display, w.surface),
                _ => return Err("not a Wayland window".into()),
            }
        };
        // SAFETY: winit's own connection and surface, kept alive by `_backend`.
        let (conn, id) = unsafe { (Connection::from_backend(Backend::from_foreign_display(display.as_ptr().cast())), ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast())) };
        let surface = WlSurface::from_id(&conn, id.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let (globals, queue) = registry_queue_init::<Events>(&conn).map_err(|e| e.to_string())?;
        let shm = globals.bind(&queue.handle(), 1..=1, ()).map_err(|e| e.to_string())?;
        Ok(Self { buffers: Vec::new(), picture: None, size: Size::default(), blank: true, fbo: 0, shm, surface, queue, conn, _backend: backend.clone() })
    }

    /// The picture to draw a window of this size into.
    pub fn picture(&mut self, renderer: &mut GlesRenderer, size: Size<i32, Physical>) -> Result<&mut GlesTexture, String> {
        if self.size != size || self.picture.is_none() {
            self.buffers.clear();
            self.picture = None;
            (self.size, self.blank) = (size, true);
        }
        match &mut self.picture {
            Some(p) => Ok(p),
            none => Ok(none.insert(renderer.create_buffer(Fourcc::Argb8888, (size.w, size.h).into()).map_err(|e| format!("{e:?}"))?)),
        }
    }

    /// Reads the picture drawn into shared memory, `damage` being what changed since the last one: which buffer has it.
    pub fn read(&mut self, renderer: &mut GlesRenderer, damage: &[Rectangle<i32, Physical>]) -> Result<usize, String> {
        let picture = self.picture.as_ref().ok_or("nothing drawn")?.tex_id();
        self.blank = false;
        let rows = damage.iter().fold((i32::MAX, 0), |(a, z), r| (a.min(r.loc.y), z.max(r.loc.y + r.size.h)));
        for b in &mut self.buffers { b.stale = (b.stale.0.min(rows.0), b.stale.1.max(rows.1)); }
        let at = self.free()?;
        let (Size { w, h, .. }, b) = (self.size, &mut self.buffers[at]);
        let (from, to) = (b.stale.0.max(0), b.stale.1.min(h));
        let fbo = &mut self.fbo;
        // SAFETY: `from..to` lies within the picture's `h` rows, and the mapping holds `h` rows of `w` 4-byte pixels.
        let error = renderer.with_context(|gl| unsafe {
            while gl.GetError() != ffi::NO_ERROR {}
            if *fbo == 0 { gl.GenFramebuffers(1, fbo); }
            gl.BindFramebuffer(ffi::FRAMEBUFFER, *fbo);
            gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D, picture, 0);
            gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
            gl.ReadPixels(0, from, w, to - from, ffi::BGRA_EXT, ffi::UNSIGNED_BYTE, b.at.byte_add(from as usize * w as usize * 4));
            gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
            gl.GetError()
        }).map_err(|e| format!("{e:?}"))?;
        if error != ffi::NO_ERROR { return Err(format!("glReadPixels: {error:#x}")); }
        b.stale = (i32::MAX, 0);
        Ok(at)
    }

    /// Shows the buffer just read into.
    pub fn show(&mut self, at: usize, damage: &[Rectangle<i32, Physical>]) -> Result<(), String> {
        let b = &self.buffers[at];
        b.busy.store(true, Ordering::Relaxed);
        self.surface.attach(Some(&b.wl), 0, 0);
        for d in damage { self.surface.damage_buffer(d.loc.x, d.loc.y, d.size.w, d.size.h); }
        self.surface.commit();
        self.conn.flush().map_err(|e| e.to_string())
    }

    /// A buffer the desktop does not read.
    fn free(&mut self) -> Result<usize, String> {
        self.queue.dispatch_pending(&mut Events).map_err(|e| e.to_string())?;
        loop {
            if let Some(i) = self.buffers.iter().position(|b| !b.busy.load(Ordering::Relaxed)) { return Ok(i); }
            if self.buffers.len() < BUFFERS {
                let b = self.buffer().map_err(|e| e.to_string())?;
                self.buffers.push(b);
                return Ok(self.buffers.len() - 1);
            }
            self.queue.blocking_dispatch(&mut Events).map_err(|e| e.to_string())?;
        }
    }

    fn buffer(&self) -> std::io::Result<Buffer> {
        let (w, h) = (self.size.w, self.size.h);
        let len = w as usize * h as usize * 4;
        // SAFETY: a new file of this process's own, mapped whole; each result is checked.
        let (fd, at) = unsafe {
            let fd = libc::memfd_create(c"whaybench-window".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 { return Err(std::io::Error::last_os_error()); }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) != 0 { return Err(std::io::Error::last_os_error()); }
            let at = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0);
            if at == libc::MAP_FAILED { return Err(std::io::Error::last_os_error()); }
            (fd, at)
        };
        let (events, busy) = (self.queue.handle(), Arc::new(AtomicBool::new(false)));
        let pool = self.shm.create_pool(fd.as_fd(), len as i32, &events, ());
        let wl = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &events, busy.clone());
        pool.destroy();
        Ok(Buffer { wl, at, len, busy, stale: (0, h) })
    }
}
