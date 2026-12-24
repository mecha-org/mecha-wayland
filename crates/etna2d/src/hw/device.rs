//! The 2D core: probe, device/pipe/stream, buffer objects and submit.

use std::{
    fs::OpenOptions,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::PathBuf,
    ptr::{self, NonNull},
    sync::{Mutex, OnceLock},
};

use super::{
    EtnaError,
    cmd::CmdBuf,
    ffi::{self, Lib},
};

/// The `sync_file` out-fence of a submit.
#[derive(Debug)]
pub struct SyncFileFence(pub OwnedFd);

impl SyncFileFence {
    /// Blocks until the job signals, at most `timeout_ms`; `false` on timeout.
    pub fn wait(&self, timeout_ms: i32) -> Result<bool, EtnaError> {
        let ts = rustix::time::Timespec {
            tv_sec: (timeout_ms / 1000) as i64,
            tv_nsec: (timeout_ms % 1000) as i64 * 1_000_000,
        };
        loop {
            let mut fds = [rustix::event::PollFd::new(
                &self.0,
                rustix::event::PollFlags::IN,
            )];
            match rustix::event::poll(&mut fds, Some(&ts)) {
                Ok(n) => return Ok(n > 0),
                Err(rustix::io::Errno::INTR) | Err(rustix::io::Errno::AGAIN) => continue,
                Err(_) => return Err(EtnaError::Device("poll sync_file")),
            }
        }
    }
}

/// Command stream size in 32-bit words: the kernel rejects a submit whose stream is larger than
/// 128 KiB ("submit arguments out of size limits", `etnaviv_ioctl_gem_submit`).
pub const STREAM_WORDS: u32 = 128 * 1024 / 4;
/// Words libdrm keeps free at the end of a stream for the kernel's LINK.
const END_CLEARANCE: u32 = 2;
/// Most words one [`Device::submit`] takes.
pub const MAX_SUBMIT_WORDS: usize = (STREAM_WORDS - END_CLEARANCE) as usize;
/// Cores probed per render node.
const MAX_CORES: u32 = 4;

/// `etna_bo_cpu_prep` for reading.
pub const PREP_READ: u32 = ffi::DRM_ETNA_PREP_READ;
/// `etna_bo_cpu_prep` for writing.
pub const PREP_WRITE: u32 = ffi::DRM_ETNA_PREP_WRITE;

/// Whether the render node `fd` belongs to the etnaviv driver, from
/// `/sys/dev/char/MAJ:MIN/device/driver`.
fn is_etnaviv(fd: BorrowedFd<'_>) -> bool {
    let Ok(st) = rustix::fs::fstat(fd) else {
        return false;
    };
    let (maj, min) = (rustix::fs::major(st.st_rdev), rustix::fs::minor(st.st_rdev));
    std::fs::read_link(format!("/sys/dev/char/{maj}:{min}/device/driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n == "etnaviv"))
        .unwrap_or(false)
}

/// A 2D-only core found by [`probe_core`]; the caller owns `gpu`.
struct Probed {
    core: u32,
    gpu: *mut ffi::etna_gpu,
    model: u32,
    revision: u32,
}

/// One `etna_gpu_get_param` value of a live `gpu`.
fn gpu_param(lib: &Lib, gpu: *mut ffi::etna_gpu, param: i32) -> Result<u64, EtnaError> {
    let mut v = 0u64;
    // SAFETY: gpu is live; v outlives the call.
    match unsafe { (lib.etna_gpu_get_param)(gpu, param, &mut v) } {
        0 => Ok(v),
        _ => Err(EtnaError::Device("etna_gpu_get_param")),
    }
}

/// First core of `dev` with the 2D pipe and without the 3D pipe.
/// Returns the core index, its `etna_gpu` (which the caller owns), model and revision.
fn probe_core(lib: &Lib, dev: *mut ffi::etna_device) -> Result<Option<Probed>, EtnaError> {
    for core in 0..MAX_CORES {
        // SAFETY: dev is a live etna_device.
        let gpu = unsafe { (lib.etna_gpu_new)(dev, core) };
        if gpu.is_null() {
            break; // no such core
        }
        let probed = gpu_param(lib, gpu, ffi::ETNA_GPU_FEATURES_0).and_then(|f0| {
            if f0 & ffi::CHIP_FEATURES_PIPE_2D == 0 || f0 & ffi::CHIP_FEATURES_PIPE_3D != 0 {
                return Ok(None);
            }
            Ok(Some(Probed {
                core,
                gpu,
                model: gpu_param(lib, gpu, ffi::ETNA_GPU_MODEL)? as u32,
                revision: gpu_param(lib, gpu, ffi::ETNA_GPU_REVISION)? as u32,
            }))
        });
        match probed {
            Ok(Some(p)) => return Ok(Some(p)),
            // SAFETY: gpu is live and not handed out.
            Ok(None) => unsafe { (lib.etna_gpu_del)(gpu) },
            Err(err) => {
                // SAFETY: as above.
                unsafe { (lib.etna_gpu_del)(gpu) };
                return Err(err);
            }
        }
    }
    Ok(None)
}

fn render_nodes() -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<(u32, PathBuf)> = dir
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let n = name.to_str()?.strip_prefix("renderD")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, p)| p).collect()
}

/// An etnaviv render node with a 2D-only core, from [`find_2d_device`].
#[derive(Debug)]
pub struct Core2d {
    /// The open render node, for [`EtnaRenderer::new`](super::EtnaRenderer::new).
    pub fd: OwnedFd,
    /// The render node's path.
    pub path: PathBuf,
    /// The core's `ETNA_GPU_MODEL`, e.g. `0x520`.
    pub model: u32,
    /// The core's `ETNA_GPU_REVISION`, e.g. `0x5341`.
    pub revision: u32,
}

/// Find the first etnaviv render node with a 2D-only core.
///
/// A node whose probe fails unexpectedly (an `etna_device_new` or param ioctl error) is logged
/// and skipped, and the search goes on to the next node. Returns `Ok(None)` when libdrm_etnaviv
/// is missing or no node has such a core, and `Err` only when no node has one and at least one
/// node failed to probe (the first such error).
pub fn find_2d_device() -> Result<Option<Core2d>, EtnaError> {
    let lib = match ffi::lib() {
        Ok(lib) => lib,
        Err(err) => {
            if std::env::var_os("MECHA_ETNA_DEBUG").is_some() {
                eprintln!("etna2d: unavailable: {err}");
            }
            return Ok(None);
        }
    };
    let mut first_err = None;
    for path in render_nodes() {
        let Ok(file) = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::CLOEXEC.bits() as i32)
            .open(&path)
        else {
            continue;
        };
        let fd = OwnedFd::from(file);
        if !is_etnaviv(fd.as_fd()) {
            continue;
        }
        // SAFETY: fd is a valid etnaviv render node; the dup is owned by the etna_device.
        let dev = unsafe { (lib.etna_device_new_dup)(fd.as_raw_fd()) };
        if dev.is_null() {
            let err = EtnaError::Device("etna_device_new");
            eprintln!(
                "etna2d: probing {} failed ({err}), skipping it",
                path.display()
            );
            first_err.get_or_insert(err);
            continue;
        }
        let found = probe_core(lib, dev);
        if let Ok(Some(p)) = &found {
            // SAFETY: p.gpu came from probe_core and is not handed out; it is deleted once.
            unsafe { (lib.etna_gpu_del)(p.gpu) };
        }
        // SAFETY: dev is live, every gpu made from it is deleted, and it is deleted once.
        unsafe { (lib.etna_device_del)(dev) };
        match found {
            Ok(Some(p)) => {
                return Ok(Some(Core2d {
                    fd,
                    path,
                    model: p.model,
                    revision: p.revision,
                }));
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "etna2d: probing {} failed ({err}), skipping it",
                    path.display()
                );
                first_err.get_or_insert(err);
            }
        }
    }
    first_err.map_or(Ok(None), Err)
}

/// An etnaviv 2D core with its pipe and command stream.
#[derive(Debug)]
pub struct Device {
    lib: &'static Lib,
    fd: OwnedFd,
    dev: *mut ffi::etna_device,
    gpu: *mut ffi::etna_gpu,
    pipe: *mut ffi::etna_pipe,
    stream: *mut ffi::etna_cmd_stream,
    core: u32,
    model: u32,
    revision: u32,
    features: [u64; 7],
}

// SAFETY: the libdrm objects are only touched through `&mut self` (stream) or
// libdrm's own table lock (bo/device refcounts); nothing is thread-local.
unsafe impl Send for Device {}

impl Device {
    /// Open the first 2D-only core of the etnaviv render node `fd`.
    pub fn new(fd: OwnedFd) -> Result<Device, EtnaError> {
        let lib = ffi::lib()?;
        reserve_fd0();
        let mut d = Device {
            lib,
            fd,
            dev: ptr::null_mut(),
            gpu: ptr::null_mut(),
            pipe: ptr::null_mut(),
            stream: ptr::null_mut(),
            core: 0,
            model: 0,
            revision: 0,
            features: [0; 7],
        };
        // SAFETY: the etna_device owns a dup of fd, so its lifetime is independent of `d.fd`.
        d.dev = unsafe { (lib.etna_device_new_dup)(d.fd.as_raw_fd()) };
        if d.dev.is_null() {
            return Err(EtnaError::Device("etna_device_new"));
        }
        let p = probe_core(lib, d.dev)?.ok_or(EtnaError::NoCore)?;
        (d.core, d.gpu, d.model, d.revision) = (p.core, p.gpu, p.model, p.revision);
        for (i, f) in d.features.iter_mut().enumerate() {
            *f = gpu_param(lib, d.gpu, ffi::ETNA_GPU_FEATURES_0 + i as i32)?;
        }
        // SAFETY: gpu is live.
        d.pipe = unsafe { (lib.etna_pipe_new)(d.gpu, ffi::ETNA_PIPE_2D) };
        if d.pipe.is_null() {
            return Err(EtnaError::Device("etna_pipe_new"));
        }
        // SAFETY: pipe is live; no reset callback.
        d.stream =
            unsafe { (lib.etna_cmd_stream_new)(d.pipe, STREAM_WORDS, None, ptr::null_mut()) };
        if d.stream.is_null() {
            return Err(EtnaError::Device("etna_cmd_stream_new"));
        }
        Ok(d)
    }

    /// The render node fd.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Core index on the render node.
    pub fn core(&self) -> u32 {
        self.core
    }

    /// `ETNA_GPU_MODEL`, e.g. `0x520`.
    pub fn model(&self) -> u32 {
        self.model
    }

    /// `ETNA_GPU_REVISION`, e.g. `0x5341`.
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// `ETNA_GPU_FEATURES_0..=6`.
    pub fn features(&self) -> &[u64; 7] {
        &self.features
    }

    /// Copy `cmd` into the stream, patch its relocations and submit it to the 2D pipe.
    /// Never passes an in-fence; returns the job's `sync_file` out-fence.
    pub fn submit(&mut self, cmd: &CmdBuf) -> Result<SyncFileFence, EtnaError> {
        let lib = self.lib;
        if cmd.words.is_empty() {
            return Err(EtnaError::Unsupported("empty command buffer"));
        }
        if cmd.words.len() > MAX_SUBMIT_WORDS {
            return Err(EtnaError::TooLarge);
        }
        let mut prev = None;
        for r in &cmd.relocs {
            if r.word >= cmd.words.len()
                || r.bo.0 >= cmd.bos.len()
                || prev.is_some_and(|p| r.word <= p)
            {
                return Err(EtnaError::Unsupported("bad relocation"));
            }
            prev = Some(r.word);
        }

        // libdrm reads and writes `*stream` inside the `etna_cmd_stream_*` calls, so no Rust
        // reference to it may live across them: every access goes through the raw pointer.
        let stream = self.stream;
        // SAFETY: stream is live; offset is 0 after every flush.
        debug_assert_eq!(unsafe { (*stream).offset }, 0);
        let mut relocs = cmd.relocs.iter().peekable();
        for (i, &w) in cmd.words.iter().enumerate() {
            // SAFETY: stream is live; no reference to it is held.
            unsafe { (*stream).offset = i as u32 };
            match relocs.next_if(|r| r.word == i) {
                Some(r) => {
                    let reloc = ffi::etna_reloc {
                        bo: cmd.bos[r.bo.0].ptr.as_ptr(),
                        flags: ffi::ETNA_RELOC_READ
                            | if r.write { ffi::ETNA_RELOC_WRITE } else { 0 },
                        offset: r.offset,
                    };
                    // SAFETY: emits the placeholder word at `offset` and records the bo; the bo is kept
                    // alive by `cmd` for the duration of this call and by the kernel afterwards.
                    unsafe { (lib.etna_cmd_stream_reloc)(stream, &reloc) };
                }
                // SAFETY: stream is live, its buffer STREAM_WORDS long, and i < STREAM_WORDS.
                None => unsafe { *(*stream).buffer.add(i) = w },
            }
        }
        // SAFETY: stream is live; no reference to it is held.
        unsafe { (*stream).offset = cmd.words.len() as u32 };

        let mut out: i32 = -1;
        // SAFETY: stream is live; out outlives the call.
        unsafe { (lib.etna_cmd_stream_flush2)(stream, -1, &mut out) };
        let Some(fd) = out_fence_fd(out) else {
            eprintln!("etna2d: submit failed ({out})");
            return Err(EtnaError::Submit(out));
        };
        // SAFETY: fd > 0, and `Device::new` keeps fd 0 occupied, so the kernel just installed it for us.
        Ok(SyncFileFence(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}

impl Device {
    /// [`Device::submit`] split at op boundaries into streams that fit, each waited for in
    /// turn (1 s each, then [`EtnaError::Submit`]`(-62)`, ETIME). Empty `cmd` does nothing.
    pub fn submit_wait(&mut self, cmd: &CmdBuf) -> Result<(), EtnaError> {
        if cmd.is_empty() {
            return Ok(());
        }
        for r in cmd.split_ops(MAX_SUBMIT_WORDS) {
            let fence = self.submit(&cmd.slice(r))?;
            if !fence.wait(1000)? {
                return Err(EtnaError::Submit(-62));
            }
        }
        Ok(())
    }

    /// [`Device::submit`] split at op boundaries into streams that fit, none waited for: the
    /// 2D core runs them in order, and the BOs they touch carry implicit fences that
    /// `cpu_prep`, another process's submit or a KMS commit wait on. The last stream's fence,
    /// `None` for an empty `cmd`.
    pub fn submit_all(&mut self, cmd: &CmdBuf) -> Result<Option<SyncFileFence>, EtnaError> {
        let mut last = None;
        for r in cmd.split_ops(MAX_SUBMIT_WORDS) {
            last = Some(self.submit(&cmd.slice(r))?);
        }
        Ok(last)
    }
}

/// The fence fd `etna_cmd_stream_flush2` returned, or `None` if the submit failed.
///
/// libdrm reports a failed submit only by leaving the zero-initialised `req.fence_fd` at 0.
/// [`reserve_fd0`] keeps fd 0 open, so a fresh fence can never be 0 and 0 always means failure.
fn out_fence_fd(out: i32) -> Option<i32> {
    (out > 0).then_some(out)
}

/// Make sure fd 0 is open (on `/dev/null` if it was closed), so the kernel never hands out 0 as
/// a fence fd. The `/dev/null` fd is deliberately leaked for the life of the process.
fn reserve_fd0() {
    // SAFETY: fd 0 is only probed, not used or closed.
    let fd0 = unsafe { BorrowedFd::borrow_raw(0) };
    if rustix::io::fcntl_getfd(fd0) != Err(rustix::io::Errno::BADF) {
        return;
    }
    // The lowest free fd is 0, so this lands there unless another thread raced us to it;
    // either way fd 0 is open afterwards. Keep ours only if it is 0.
    if let Ok(fd) = rustix::fs::open(
        "/dev/null",
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) && fd.as_raw_fd() == 0
    {
        std::mem::forget(fd);
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let lib = self.lib;
        // SAFETY: each pointer is either null or owned by us; children go before parents.
        unsafe {
            if !self.stream.is_null() {
                (lib.etna_cmd_stream_del)(self.stream);
            }
            if !self.pipe.is_null() {
                (lib.etna_pipe_del)(self.pipe);
            }
            if !self.gpu.is_null() {
                (lib.etna_gpu_del)(self.gpu);
            }
            if !self.dev.is_null() {
                (lib.etna_device_del)(self.dev);
            }
        }
    }
}

/// An etnaviv buffer object. Holds its own reference on the etna_device.
#[derive(Debug)]
pub struct Bo {
    lib: &'static Lib,
    ptr: NonNull<ffi::etna_bo>,
    size: u32,
    /// CPU mapping, created on first `map()`; stored as an address so the cell is Send + Sync.
    map: OnceLock<usize>,
}

/// Serialises `etna_bo_map`, which assigns `bo->map` lazily without a lock. Two `Bo` wrappers may
/// share one `etna_bo` (libdrm dedups dmabuf imports by GEM handle), so a per-wrapper cell alone
/// would not be enough.
static MAP_LOCK: Mutex<()> = Mutex::new(());

// SAFETY: every libdrm call a `Bo` makes is thread-safe for a shared `etna_bo`:
// - etna_bo_del / etna_bo_from_dmabuf / etna_bo_new: refcount and handle table under libdrm's table lock;
// - etna_bo_map: the only call that mutates the etna_bo without a lock; serialised by `MAP_LOCK`;
// - etna_bo_size: reads an immutable field;
// - etna_bo_cpu_prep / etna_bo_cpu_fini: plain ioctls, no libdrm state.
unsafe impl Send for Bo {}
unsafe impl Sync for Bo {}

impl Bo {
    fn wrap(
        lib: &'static Lib,
        ptr: *mut ffi::etna_bo,
        what: &'static str,
    ) -> Result<Bo, EtnaError> {
        let ptr = NonNull::new(ptr).ok_or(EtnaError::Device(what))?;
        // SAFETY: ptr is a live bo.
        let size = unsafe { (lib.etna_bo_size)(ptr.as_ptr()) };
        Ok(Bo {
            lib,
            ptr,
            size,
            map: OnceLock::new(),
        })
    }

    /// Allocate a write-combined BO of at least `size` bytes.
    pub fn new(dev: &Device, size: u32) -> Result<Bo, EtnaError> {
        // SAFETY: dev.dev is live.
        let ptr = unsafe { (dev.lib.etna_bo_new)(dev.dev, size, ffi::DRM_ETNA_GEM_CACHE_WC) };
        Self::wrap(dev.lib, ptr, "etna_bo_new")
    }

    /// Import a dmabuf. Importing the same buffer twice yields the same GEM object.
    pub fn from_dmabuf(dev: &Device, fd: BorrowedFd<'_>) -> Result<Bo, EtnaError> {
        // SAFETY: dev.dev is live; libdrm does not take ownership of fd.
        let ptr = unsafe { (dev.lib.etna_bo_from_dmabuf)(dev.dev, fd.as_raw_fd()) };
        Self::wrap(dev.lib, ptr, "etna_bo_from_dmabuf")
    }

    /// CPU mapping of the whole BO, or null if mapping failed.
    pub fn map(&self) -> *mut u8 {
        *self.map.get_or_init(|| {
            let _guard = MAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: ptr is live; MAP_LOCK serialises the lazy `bo->map` assignment; libdrm keeps the
            // mapping until the last reference to the etna_bo goes away, which outlives this wrapper.
            unsafe { (self.lib.etna_bo_map)(self.ptr.as_ptr()) as usize }
        }) as *mut u8
    }

    /// Wait for the GPU and start CPU access ([`PREP_READ`] / [`PREP_WRITE`]).
    pub fn cpu_prep(&self, op: u32) -> Result<(), EtnaError> {
        // SAFETY: ptr is live.
        match unsafe { (self.lib.etna_bo_cpu_prep)(self.ptr.as_ptr(), op) } {
            0 => Ok(()),
            _ => Err(EtnaError::Device("etna_bo_cpu_prep")),
        }
    }

    /// End CPU access.
    pub fn cpu_fini(&self) {
        // SAFETY: ptr is live.
        unsafe { (self.lib.etna_bo_cpu_fini)(self.ptr.as_ptr()) }
    }

    /// A dmabuf fd for this BO, `None` if the export failed.
    pub fn dmabuf(&self) -> Option<OwnedFd> {
        // SAFETY: ptr is live; the returned fd is new and ours.
        let fd = unsafe { (self.lib.etna_bo_dmabuf)(self.ptr.as_ptr()) };
        // SAFETY: a non-negative return is a fresh fd we own.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Size in bytes.
    pub fn size(&self) -> u32 {
        self.size
    }
}

impl Drop for Bo {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { (self.lib.etna_bo_del)(self.ptr.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_fence_zero_or_negative_is_failure() {
        assert_eq!(out_fence_fd(-1), None);
        assert_eq!(out_fence_fd(0), None);
        assert_eq!(out_fence_fd(7), Some(7));
    }

    #[test]
    fn reserve_fd0_leaves_fd0_open() {
        reserve_fd0();
        // SAFETY: fd 0 is open after reserve_fd0 and is only probed, not used or closed.
        let fd0 = unsafe { BorrowedFd::borrow_raw(0) };
        assert!(rustix::io::fcntl_getfd(fd0).is_ok());
    }
}
