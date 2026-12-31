//! The window's picture handed to the desktop without the graphics driver, under WSL. No GPU memory can be shared with
//! the desktop there (no dmabuf), so Mesa's eglSwapBuffers reads the whole picture back and copies it from memory to
//! memory more than once, whatever changed: 11 ms for a window of 2560x1408, most of a frame. Here the rows that
//! changed are read straight into the memory shared with the desktop, in about half the time. Where a dmabuf is
//! shared, eglSwapBuffers copies nothing and stays.
use std::{cell::RefCell, os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd}, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}}};

use smithay::{
    backend::{allocator::Fourcc, renderer::{Offscreen, gles::{GlesRenderer, GlesTexture, ffi}}, winit::WinitGraphicsBackend},
    reexports::winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle},
    utils::{Physical, Rectangle, Size},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, backend::{Backend, ObjectId, WaylandError}, delegate_noop,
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
    /// The rows (from, to) that changed since it was last written; (height, 0) for none.
    stale: (i32, i32),
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
        // SAFETY: the mapping made in `buffer`, used by nothing else.
        unsafe { libc::munmap(self.at, self.len); }
    }
}

/// The stale rows of a picture `h` high and those of `damage`, as one range.
fn with_rows(stale: (i32, i32), damage: &[Rectangle<i32, Physical>], h: i32) -> (i32, i32) {
    damage.iter().fold(stale, |(from, to), r| (from.min(r.loc.y.max(0)), to.max((r.loc.y + r.size.h).min(h))))
}

/// More than this and the desktop is waited for, as eglSwapBuffers does.
const BUFFERS: usize = 4;

pub struct Straight {
    buffers: Vec<Buffer>,
    /// Of the size before: the desktop still shows one until the next commit.
    old: Vec<Buffer>,
    /// What the window is drawn into, kept from frame to frame.
    picture: Option<GlesTexture>,
    size: Size<i32, Physical>,
    shm: WlShm,
    surface: WlSurface,
    queue: EventQueue<Events>,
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
        Ok(Self { buffers: Vec::new(), old: Vec::new(), picture: None, size: Size::default(), shm, surface, queue, _backend: backend.clone() })
    }

    /// How old what the picture holds is, for a window of this size: 1, the frame before, or 0, nothing yet.
    pub fn age(&mut self, size: Size<i32, Physical>) -> usize {
        if self.size != size {
            self.old.append(&mut self.buffers);
            (self.picture, self.size) = (None, size);
        }
        usize::from(!self.buffers.is_empty())
    }

    /// The picture to draw the window into.
    pub fn picture(&mut self, renderer: &mut GlesRenderer) -> Result<&mut GlesTexture, String> {
        match &mut self.picture {
            Some(p) => Ok(p),
            none => Ok(none.insert(renderer.create_buffer(Fourcc::Argb8888, (self.size.w, self.size.h).into()).map_err(|e| format!("{e:?}"))?)),
        }
    }

    /// Reads the picture drawn into shared memory, `damage` being what changed since the last one: which buffer has it.
    pub fn read(&mut self, renderer: &mut GlesRenderer, damage: &[Rectangle<i32, Physical>]) -> Result<usize, String> {
        let picture = self.picture.as_ref().ok_or("nothing drawn")?.tex_id();
        let Size { w, h, .. } = self.size;
        for b in &mut self.buffers { b.stale = with_rows(b.stale, damage, h); }
        let at = self.free()?;
        let b = &mut self.buffers[at];
        let (from, to) = b.stale;
        // SAFETY: `from..to` lies within the picture's `h` rows, and the mapping holds `h` rows of `w` 4-byte pixels.
        let error = renderer.with_context(|gl| unsafe {
            while gl.GetError() != ffi::NO_ERROR {}
            let mut fbo = 0;
            gl.GenFramebuffers(1, &mut fbo);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D, picture, 0);
            gl.ReadPixels(0, from, w, to - from, ffi::BGRA_EXT, ffi::UNSIGNED_BYTE, b.at.byte_add(from as usize * w as usize * 4));
            gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
            gl.DeleteFramebuffers(1, &fbo);
            gl.GetError()
        }).map_err(|e| format!("{e:?}"))?;
        if error != ffi::NO_ERROR { return Err(format!("glReadPixels: {error:#x}")); }
        b.stale = (h, 0);
        Ok(at)
    }

    /// Shows the buffer just read into.
    pub fn show(&mut self, at: usize, damage: &[Rectangle<i32, Physical>]) -> Result<(), String> {
        let b = &self.buffers[at];
        b.busy.store(true, Ordering::Relaxed);
        self.surface.attach(Some(&b.wl), 0, 0);
        for d in damage { self.surface.damage_buffer(d.loc.x, d.loc.y, d.size.w, d.size.h); }
        self.surface.commit();
        self.old.clear();
        match self.queue.flush() {
            // The desktop is slow to read: winit's loop sends the rest.
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            r => r.map_err(|e| e.to_string()),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_buffer_left_out_of_a_frame_takes_its_rows_the_next_time() {
        let rows = |y, h| [Rectangle::<i32, Physical>::new((5, y).into(), (10, h).into())];
        let clean = (100, 0);
        assert_eq!(with_rows((0, 100), &rows(10, 5), 100), (0, 100), "a new buffer is read whole");
        assert_eq!(with_rows(with_rows(clean, &rows(60, 5), 100), &rows(10, 5), 100), (10, 65), "both frames' rows");
        assert_eq!(with_rows(clean, &rows(-20, 500), 100), (0, 100), "never past the picture");
    }
}
