//! A render target: one linear ARGB8888/XRGB8888 etnaviv BO and its dmabuf.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use crate::hw::EtnaError;
use crate::hw::cmd::{CmdBuf, SurfDesc, Tiling};
use crate::hw::device::{Bo, Device, PREP_READ};
use crate::hw::regs::{DE_FORMAT_A8R8G8B8, DE_FORMAT_X8R8G8B8};

/// `DRM_FORMAT_XRGB8888`.
pub const XRGB8888: u32 = 0x3432_5258;
/// `DRM_FORMAT_ARGB8888`.
pub const ARGB8888: u32 = 0x3432_5241;

/// One plane of a target's dmabuf, what `zwp_linux_buffer_params_v1.add` takes.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
}

pub struct Target {
    pub(crate) bo: Arc<Bo>,
    fd: OwnedFd,
    width: u32,
    height: u32,
    stride: u32,
    fourcc: u32,
}

impl Target {
    /// A `width` × `height` target, ARGB8888 when `alpha`, else XRGB8888; rows 64-byte aligned.
    pub fn new(dev: &Device, width: u32, height: u32, alpha: bool) -> Result<Target, EtnaError> {
        let stride = (width * 4).next_multiple_of(64);
        let bo = Arc::new(Bo::new(dev, stride * height.max(1))?);
        let fd = bo.dmabuf().ok_or(EtnaError::Device("etna_bo_dmabuf"))?;
        let fourcc = if alpha { ARGB8888 } else { XRGB8888 };
        Ok(Target {
            bo,
            fd,
            width,
            height,
            stride,
            fourcc,
        })
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn fourcc(&self) -> u32 {
        self.fourcc
    }
    /// Always LINEAR.
    pub fn modifier(&self) -> u64 {
        0
    }
    pub fn planes(&self) -> impl Iterator<Item = Plane<'_>> {
        std::iter::once(Plane {
            fd: self.fd.as_fd(),
            offset: 0,
            stride: self.stride,
        })
    }
    /// The target as the 2D core writes it, its BO registered in `c`.
    pub fn desc(&self, c: &mut CmdBuf) -> SurfDesc {
        let alpha = self.fourcc == ARGB8888;
        SurfDesc {
            bo: c.add_bo(&self.bo),
            offset: 0,
            stride: self.stride,
            width: self.width,
            height: self.height,
            format: if alpha {
                DE_FORMAT_A8R8G8B8
            } else {
                DE_FORMAT_X8R8G8B8
            },
            tiling: Tiling::Linear,
            has_alpha: alpha,
            u: None,
            v: None,
        }
    }
    fn bytes(&self, rows: u32) -> Vec<u8> {
        self.bo.cpu_prep(PREP_READ).expect("cpu_prep");
        // SAFETY: the BO is mapped for its whole size and holds `stride * height` bytes.
        let s = unsafe { std::slice::from_raw_parts(self.bo.map(), (self.stride * rows) as usize) }
            .to_vec();
        self.bo.cpu_fini();
        s
    }
    /// The pixels as RGBA8, rows top-down; XRGB reads alpha as 255. For tests.
    pub fn read(&self) -> Vec<u8> {
        let raw = self.bytes(self.height);
        let alpha = self.fourcc == ARGB8888;
        let mut out = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in raw.chunks_exact(self.stride as usize) {
            for p in row[..(self.width * 4) as usize].as_chunks::<4>().0 {
                out.extend_from_slice(&[p[2], p[1], p[0], if alpha { p[3] } else { 255 }]);
            }
        }
        out
    }
    /// The first row as stored, `width * 4` bytes of B, G, R, X/A.
    pub fn first_row(&self) -> Vec<u8> {
        let mut r = self.bytes(1);
        r.truncate((self.width * 4) as usize);
        r
    }
}
