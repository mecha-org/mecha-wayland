//! Reading a theme's `icon-theme.cache` (as `gtk-update-icon-cache` writes
//! it): which icons a theme directory holds, without reading its
//! directories. Optional: a theme without one is read directly.
//!
//! Big-endian. Header: major (u16, 1), minor (u16), hash offset (u32),
//! directory list offset (u32). Directory list: count, then offsets of
//! the directory names. Hash: bucket count, then per bucket the offset of
//! a chain of icons, each (next, name offset, image list offset). Image
//! list: count, then per image (directory index u16, flags u16, data
//! offset u32).

use std::path::Path;
use std::time::SystemTime;

/// An image's flags: which files the directory holds for the icon.
pub(super) const XPM: u16 = 1;
pub(super) const SVG: u16 = 2;
pub(super) const PNG: u16 = 4;

pub(super) struct IconCacheFile {
    bytes: Vec<u8>,
}

impl IconCacheFile {
    /// The cache in `theme_dir`, when it is at least as new as the
    /// directory (an older one misses icons added since).
    pub(super) fn open(theme_dir: &Path, dir_mtime: SystemTime) -> Option<IconCacheFile> {
        let path = theme_dir.join("icon-theme.cache");
        if super::lookup::mtime(&path)? < dir_mtime {
            return None;
        }
        let cache = IconCacheFile {
            bytes: std::fs::read(&path).ok()?,
        };
        (cache.u16(0)? == 1).then_some(cache)
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b = self.bytes.get(at..at + 2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&self, at: usize) -> Option<usize> {
        let b = self.bytes.get(at..at + 4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }

    /// The NUL-terminated string at `at`.
    fn str(&self, at: usize) -> Option<&str> {
        let rest = self.bytes.get(at..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&rest[..end]).ok()
    }

    /// The directories, relative to the theme, by index.
    pub(super) fn dirs(&self) -> Vec<&str> {
        let Some(list) = self.u32(8) else {
            return Vec::new();
        };
        let count = self.u32(list).unwrap_or(0);
        (0..count)
            .map_while(|i| self.str(self.u32(list + 4 + i * 4)?))
            .collect()
    }

    /// The (directory index, flags) of each image of `name`.
    pub(super) fn images(&self, name: &str) -> Vec<(u16, u16)> {
        self.find(name).unwrap_or_default()
    }

    fn find(&self, name: &str) -> Option<Vec<(u16, u16)>> {
        let hash = self.u32(4)?;
        let buckets = self.u32(hash)?;
        if buckets == 0 {
            return None;
        }
        let mut icon = self.u32(hash + 4 + (hash_name(name) as usize % buckets) * 4)?;
        // A chain longer than the file is a corrupt one.
        for _ in 0..self.bytes.len() / 12 {
            if icon == 0xffff_ffff {
                return None;
            }
            if self.str(self.u32(icon + 4)?)? == name {
                let list = self.u32(icon + 8)?;
                let count = self.u32(list)?;
                return (0..count)
                    .map(|i| {
                        let image = list + 4 + i * 8;
                        Some((self.u16(image)?, self.u16(image + 2)?))
                    })
                    .collect();
            }
            icon = self.u32(icon)?;
        }
        None
    }
}

/// The cache's name hash, over signed chars.
fn hash_name(name: &str) -> u32 {
    let mut bytes = name.bytes().map(|b| b as i8 as i32 as u32);
    let Some(first) = bytes.next() else {
        return 0;
    };
    bytes.fold(first, |h, c| (h << 5).wrapping_sub(h).wrapping_add(c))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A cache as `gtk-update-icon-cache` writes it: `icons` are (name,
    /// [(directory index, flags)]).
    pub(crate) fn write(dirs: &[&str], icons: &[(&str, &[(u16, u16)])], buckets: u32) -> Vec<u8> {
        let mut out = vec![0u8; 12];
        out[0..2].copy_from_slice(&1u16.to_be_bytes());
        let put = |out: &mut Vec<u8>, at: usize, v: u32| {
            out[at..at + 4].copy_from_slice(&v.to_be_bytes());
        };
        let string = |out: &mut Vec<u8>, s: &str| {
            let at = out.len();
            out.extend_from_slice(s.as_bytes());
            out.push(0);
            at as u32
        };
        // Directory list.
        let list = out.len();
        put(&mut out, 8, list as u32);
        out.extend_from_slice(&(dirs.len() as u32).to_be_bytes());
        out.resize(out.len() + dirs.len() * 4, 0);
        for (i, d) in dirs.iter().enumerate() {
            let at = string(&mut out, d);
            put(&mut out, list + 4 + i * 4, at);
        }
        // Hash.
        let hash = out.len();
        put(&mut out, 4, hash as u32);
        out.extend_from_slice(&buckets.to_be_bytes());
        out.resize(out.len() + buckets as usize * 4, 0xff);
        for (name, images) in icons {
            let bucket = hash + 4 + (hash_name(name) % buckets) as usize * 4;
            let next = u32::from_be_bytes(out[bucket..bucket + 4].try_into().unwrap());
            let name_at = string(&mut out, name);
            let images_at = out.len() as u32;
            out.extend_from_slice(&(images.len() as u32).to_be_bytes());
            for (dir, flags) in *images {
                out.extend_from_slice(&dir.to_be_bytes());
                out.extend_from_slice(&flags.to_be_bytes());
                out.extend_from_slice(&0u32.to_be_bytes());
            }
            let icon = out.len() as u32;
            out.extend_from_slice(&next.to_be_bytes());
            out.extend_from_slice(&name_at.to_be_bytes());
            out.extend_from_slice(&images_at.to_be_bytes());
            put(&mut out, bucket, icon);
        }
        out
    }

    #[test]
    fn hash_matches_the_cache_format() {
        // h = h * 31 + c over the bytes.
        assert_eq!(hash_name("a"), 97);
        assert_eq!(hash_name("ab"), 97 * 31 + 98);
        assert_eq!(hash_name(""), 0);
        // Non-ASCII bytes count as negative, as signed chars.
        assert_eq!(
            hash_name("é"),
            (0xc3u8 as i8 as u32)
                .wrapping_mul(31)
                .wrapping_add(0xa9u8 as i8 as u32)
        );
    }

    #[test]
    fn reads_dirs_and_images_through_chains() {
        let bytes = write(
            &["48x48/apps", "scalable/apps"],
            &[
                ("viewer", &[(0, PNG), (1, SVG)]),
                ("editor", &[(1, SVG | PNG)]),
                ("player", &[(0, XPM)]),
            ],
            // One bucket: every icon in one chain.
            1,
        );
        let cache = IconCacheFile { bytes };
        assert_eq!(cache.dirs(), ["48x48/apps", "scalable/apps"]);
        assert_eq!(cache.images("viewer"), [(0, PNG), (1, SVG)]);
        assert_eq!(cache.images("editor"), [(1, SVG | PNG)]);
        assert_eq!(cache.images("player"), [(0, XPM)]);
        assert!(cache.images("missing").is_empty());
    }

    #[test]
    fn a_truncated_cache_finds_nothing() {
        let mut bytes = write(&["48x48/apps"], &[("viewer", &[(0, PNG)])], 3);
        bytes.truncate(bytes.len() - 6);
        let cache = IconCacheFile { bytes };
        assert!(cache.images("viewer").is_empty());
    }
}
