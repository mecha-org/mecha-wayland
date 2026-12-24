//! The renderer a window's buffers are drawn with, chosen once per process from
//! `MECHA_RENDERER`: `gles` (the default) or `etna` (the GC520L 2D core, through `etna2d`;
//! falls back to gles with a warning when there is none). Spike: `spike/etna2d`.

/// Which renderer `MECHA_RENDERER` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Renderer {
    Gles,
    Etna,
}

/// `None` or `gles` is gles, `etna` is etna; anything else is gles, with `Err` naming it.
pub(crate) fn renderer(env: Option<&str>) -> Result<Renderer, Renderer> {
    match env {
        None | Some("gles") => Ok(Renderer::Gles),
        Some("etna") => Ok(Renderer::Etna),
        Some(_) => Err(Renderer::Gles),
    }
}

use std::os::fd::BorrowedFd;

use gles::Budget;

/// One plane of a target's dmabuf.
pub(crate) struct Plane<'a> {
    pub(crate) fd: BorrowedFd<'a>,
    pub(crate) offset: u32,
    pub(crate) stride: u32,
}

/// Either backend's device, with `gles::Device`'s API as presentation uses it.
// One device lives in `Surfaces` for the life of the app, so the size gap costs nothing;
// boxing would put a pointer hop on the gles path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Device {
    Gles(gles::Device),
    Etna(etna2d::Device),
}

/// A target of whichever backend made it.
pub(crate) enum Target {
    Gles(gles::Target),
    Etna(etna2d::Target),
}

impl Target {
    pub(crate) fn fourcc(&self) -> u32 {
        match self {
            Target::Gles(t) => t.fourcc(),
            Target::Etna(t) => t.fourcc(),
        }
    }
    pub(crate) fn modifier(&self) -> u64 {
        match self {
            Target::Gles(t) => t.modifier(),
            Target::Etna(t) => t.modifier(),
        }
    }
    pub(crate) fn planes(&self) -> impl Iterator<Item = Plane<'_>> {
        let planes: Vec<Plane<'_>> = match self {
            Target::Gles(t) => t
                .planes()
                .map(|p| Plane {
                    fd: p.fd,
                    offset: p.offset,
                    stride: p.stride,
                })
                .collect(),
            Target::Etna(t) => t
                .planes()
                .map(|p| Plane {
                    fd: p.fd,
                    offset: p.offset,
                    stride: p.stride,
                })
                .collect(),
        };
        planes.into_iter()
    }
}

macro_rules! both {
    ($self:ident, $d:ident => $e:expr) => {
        match $self {
            Device::Gles($d) => $e,
            Device::Etna($d) => $e,
        }
    };
}

impl Device {
    /// The device `MECHA_RENDERER` asks for; gles when it names something else or etna has
    /// no 2D core here.
    pub(crate) fn open(budget: Budget) -> Device {
        let env = std::env::var("MECHA_RENDERER").ok();
        let want = renderer(env.as_deref()).unwrap_or_else(|fallback| {
            eprintln!(
                "presentation: MECHA_RENDERER={} is not gles or etna; using gles",
                env.as_deref().unwrap_or("")
            );
            fallback
        });
        if want == Renderer::Etna {
            match etna2d::Device::try_open() {
                Ok(d) => {
                    eprintln!("presentation: drawing with etna2d (2D core)");
                    return Device::Etna(d);
                }
                Err(e) => eprintln!("presentation: etna2d unavailable ({e:?}); using gles"),
            }
        }
        Device::Gles(gles::Device::open(budget))
    }

    pub(crate) fn target(&mut self, w: u32, h: u32, modifiers: &[u64]) -> Target {
        match self {
            Device::Gles(d) => Target::Gles(d.target(w, h, modifiers)),
            Device::Etna(d) => Target::Etna(d.target(w, h, modifiers)),
        }
    }
    pub(crate) fn target_with_alpha(&mut self, w: u32, h: u32, modifiers: &[u64]) -> Target {
        match self {
            Device::Gles(d) => Target::Gles(d.target_with_alpha(w, h, modifiers)),
            Device::Etna(d) => Target::Etna(d.target_with_alpha(w, h, modifiers)),
        }
    }
    pub(crate) fn destroy(&mut self, t: Target) {
        match (self, t) {
            (Device::Gles(d), Target::Gles(t)) => d.destroy(t),
            (Device::Etna(d), Target::Etna(t)) => d.destroy(t),
            _ => unreachable!("a target goes back to the device that made it"),
        }
    }
    pub(crate) fn read(&mut self, t: &Target) -> Vec<u8> {
        match (self, t) {
            (Device::Gles(d), Target::Gles(t)) => d.read(t),
            (Device::Etna(d), Target::Etna(t)) => d.read(t),
            _ => unreachable!("a target goes back to the device that made it"),
        }
    }
    pub(crate) fn upload(&mut self, atlas: &atlas::Atlas) {
        both!(self, d => d.upload(atlas))
    }
    pub(crate) fn upload_calls(&self) -> u64 {
        both!(self, d => d.upload_calls())
    }
    pub(crate) fn shift(
        &mut self,
        from: &Target,
        to: &Target,
        shift: render::Shift,
        copy: &[geometry::Rect],
    ) {
        match (self, from, to) {
            (Device::Gles(d), Target::Gles(a), Target::Gles(b)) => d.shift(a, b, shift, copy),
            (Device::Etna(d), Target::Etna(a), Target::Etna(b)) => d.shift(a, b, shift, copy),
            _ => unreachable!("a target goes back to the device that made it"),
        }
    }
    pub(crate) fn draw(&mut self, t: &Target, queue: &render::Queue) {
        match (self, t) {
            (Device::Gles(d), Target::Gles(t)) => d.draw(t, queue),
            (Device::Etna(d), Target::Etna(t)) => d.draw(t, queue),
            _ => unreachable!("a target goes back to the device that made it"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_env_unknown_is_gles() {
        assert_eq!(renderer(None), Ok(Renderer::Gles));
        assert_eq!(renderer(Some("gles")), Ok(Renderer::Gles));
        assert_eq!(renderer(Some("etna")), Ok(Renderer::Etna));
        assert_eq!(renderer(Some("vulkan")), Err(Renderer::Gles));
    }
}
