//! libdrm_etnaviv, loaded at runtime through `libloading`.
//!
//! There is no link-time dependency: a machine without libdrm_etnaviv gets
//! `EtnaError::Library` from [`lib()`] and the renderer is simply unavailable.
#![allow(non_camel_case_types)]

use std::{
    fmt,
    os::raw::{c_int, c_uint, c_void},
    sync::OnceLock,
};

use super::EtnaError;

/// The soname loaded by [`lib()`].
pub(crate) const LIB_NAME: &str = "libdrm_etnaviv.so.1";

#[repr(C)]
pub(crate) struct etna_device {
    _p: [u8; 0],
}
#[repr(C)]
pub(crate) struct etna_gpu {
    _p: [u8; 0],
}
#[repr(C)]
pub(crate) struct etna_pipe {
    _p: [u8; 0],
}
#[repr(C)]
pub(crate) struct etna_bo {
    _p: [u8; 0],
}

/// Public head of libdrm's `struct etna_cmd_stream`.
#[repr(C)]
pub(crate) struct etna_cmd_stream {
    pub buffer: *mut u32,
    /// In 32-bit words.
    pub offset: u32,
    /// In 32-bit words.
    pub size: u32,
}

#[repr(C)]
pub(crate) struct etna_reloc {
    pub bo: *mut etna_bo,
    pub flags: u32,
    pub offset: u32,
}

pub(crate) const ETNA_PIPE_2D: c_int = 1;
pub(crate) const ETNA_GPU_MODEL: c_int = 0x1;
pub(crate) const ETNA_GPU_REVISION: c_int = 0x2;
pub(crate) const ETNA_GPU_FEATURES_0: c_int = 0x3;

pub(crate) const DRM_ETNA_GEM_CACHE_WC: u32 = 0x0002_0000;
pub(crate) const DRM_ETNA_PREP_READ: u32 = 0x01;
pub(crate) const DRM_ETNA_PREP_WRITE: u32 = 0x02;

pub(crate) const ETNA_RELOC_READ: u32 = 0x0001;
pub(crate) const ETNA_RELOC_WRITE: u32 = 0x0002;

/// `chipFeatures` bits in `ETNA_GPU_FEATURES_0`.
pub(crate) const CHIP_FEATURES_PIPE_3D: u64 = 0x4;
pub(crate) const CHIP_FEATURES_PIPE_2D: u64 = 0x200;

type ResetNotify = Option<unsafe extern "C" fn(*mut etna_cmd_stream, *mut c_void)>;

/// The libdrm_etnaviv entry points the renderer uses.
pub(crate) struct Lib {
    pub etna_device_new_dup: unsafe extern "C" fn(fd: c_int) -> *mut etna_device,
    pub etna_device_del: unsafe extern "C" fn(dev: *mut etna_device),
    pub etna_gpu_new: unsafe extern "C" fn(dev: *mut etna_device, core: c_uint) -> *mut etna_gpu,
    pub etna_gpu_del: unsafe extern "C" fn(gpu: *mut etna_gpu),
    pub etna_gpu_get_param: unsafe extern "C" fn(gpu: *mut etna_gpu, param: c_int, value: *mut u64) -> c_int,
    pub etna_pipe_new: unsafe extern "C" fn(gpu: *mut etna_gpu, id: c_int) -> *mut etna_pipe,
    pub etna_pipe_del: unsafe extern "C" fn(pipe: *mut etna_pipe),
    pub etna_bo_new: unsafe extern "C" fn(dev: *mut etna_device, size: u32, flags: u32) -> *mut etna_bo,
    pub etna_bo_from_dmabuf: unsafe extern "C" fn(dev: *mut etna_device, fd: c_int) -> *mut etna_bo,
    pub etna_bo_del: unsafe extern "C" fn(bo: *mut etna_bo),
    pub etna_bo_dmabuf: unsafe extern "C" fn(bo: *mut etna_bo) -> c_int,
    pub etna_bo_size: unsafe extern "C" fn(bo: *mut etna_bo) -> u32,
    pub etna_bo_map: unsafe extern "C" fn(bo: *mut etna_bo) -> *mut c_void,
    pub etna_bo_cpu_prep: unsafe extern "C" fn(bo: *mut etna_bo, op: u32) -> c_int,
    pub etna_bo_cpu_fini: unsafe extern "C" fn(bo: *mut etna_bo),
    pub etna_cmd_stream_new: unsafe extern "C" fn(
        pipe: *mut etna_pipe,
        size: u32,
        reset_notify: ResetNotify,
        priv_: *mut c_void,
    ) -> *mut etna_cmd_stream,
    pub etna_cmd_stream_del: unsafe extern "C" fn(stream: *mut etna_cmd_stream),
    pub etna_cmd_stream_flush2:
        unsafe extern "C" fn(stream: *mut etna_cmd_stream, in_fence_fd: c_int, out_fence_fd: *mut c_int),
    pub etna_cmd_stream_reloc: unsafe extern "C" fn(stream: *mut etna_cmd_stream, r: *const etna_reloc),
    /// Keeps the fn pointers above valid.
    _lib: libloading::Library,
}

impl fmt::Debug for Lib {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lib").finish_non_exhaustive()
    }
}

/// Load `name` and resolve every entry point.
pub(crate) fn load_lib(name: &str) -> Result<Lib, EtnaError> {
    // SAFETY: libdrm_etnaviv has no load-time side effects beyond libc/libdrm init.
    let lib = unsafe { libloading::Library::new(name) }.map_err(|e| EtnaError::Library(e.to_string()))?;

    macro_rules! sym {
        ($name:ident) => {{
            // SAFETY: the fn pointer type of each field matches the C prototype in etnaviv_drmif.h.
            let s = unsafe { lib.get(concat!(stringify!($name), "\0").as_bytes()) }
                .map_err(|e| EtnaError::Library(e.to_string()))?;
            *s
        }};
    }

    Ok(Lib {
        etna_device_new_dup: sym!(etna_device_new_dup),
        etna_device_del: sym!(etna_device_del),
        etna_gpu_new: sym!(etna_gpu_new),
        etna_gpu_del: sym!(etna_gpu_del),
        etna_gpu_get_param: sym!(etna_gpu_get_param),
        etna_pipe_new: sym!(etna_pipe_new),
        etna_pipe_del: sym!(etna_pipe_del),
        etna_bo_new: sym!(etna_bo_new),
        etna_bo_from_dmabuf: sym!(etna_bo_from_dmabuf),
        etna_bo_del: sym!(etna_bo_del),
        etna_bo_dmabuf: sym!(etna_bo_dmabuf),
        etna_bo_size: sym!(etna_bo_size),
        etna_bo_map: sym!(etna_bo_map),
        etna_bo_cpu_prep: sym!(etna_bo_cpu_prep),
        etna_bo_cpu_fini: sym!(etna_bo_cpu_fini),
        etna_cmd_stream_new: sym!(etna_cmd_stream_new),
        etna_cmd_stream_del: sym!(etna_cmd_stream_del),
        etna_cmd_stream_flush2: sym!(etna_cmd_stream_flush2),
        etna_cmd_stream_reloc: sym!(etna_cmd_stream_reloc),
        _lib: lib,
    })
}

/// libdrm_etnaviv, loaded once per process. A load failure is cached too.
pub(crate) fn lib() -> Result<&'static Lib, EtnaError> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        load_lib(LIB_NAME).map_err(|e| match e {
            EtnaError::Library(s) => s,
            e => e.to_string(),
        })
    })
    .as_ref()
    .map_err(|s| EtnaError::Library(s.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_is_error_not_panic() {
        assert!(matches!(
            load_lib("libdrm_etnaviv_does_not_exist.so.9"),
            Err(EtnaError::Library(_))
        ));
    }
}
