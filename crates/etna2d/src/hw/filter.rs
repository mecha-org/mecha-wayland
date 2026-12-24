//! Video-rasterizer (VR) filter blit: the bilinear kernel table and the 16.16 sampling maths.
//! Pure Rust, no FFI.
//!
//! Only the one-pass, 3-tap filter is used: 1 and 9 taps hang the core (measured on the i.MX8MP
//! GC520L, rev 0x5341).

/// Kernel phases: row `r` is the sub-pixel offset `0.5 - r / 32`.
pub const KERNEL_PHASES: usize = 17;
/// Slots per phase; the taps are centred on slot 4.
pub const KERNEL_TAPS: usize = 9;
/// Words of a packed kernel table: two 1.14 coefficients per word.
pub const KERNEL_DWORDS: usize = (KERNEL_PHASES * KERNEL_TAPS).div_ceil(2);

/// The packed HORI/VERTI kernel table for a 3-tap bilinear filter, as the kernel registers take it:
/// 17 phases × 9 slots of signed 1.14 fixed point, two per word (low half first). Row `r` is
/// phase offset `0.5 - r/32` (armada `etnaviv_xv.c` layout), each row sums to `0x4000` with any
/// rounding remainder on slot 4, and only slots 3–5 can be non-zero. Tap `idx` of a row sits at
/// `x = idx - 4 + 0.5` relative to the row's offset, weighted by the bilinear (tent) function.
pub fn bilinear_kernel_3tap() -> [u32; KERNEL_DWORDS] {
    const HALF: usize = 1; // 3 taps
    let mut vals = [0i16; KERNEL_DWORDS * 2];
    for row in 0..KERNEL_PHASES {
        let ofs = 0.5 - row as f64 / 32.0;
        let mut k = [0f64; KERNEL_TAPS];
        let mut sum = 0.0;
        for (idx, k) in k.iter_mut().enumerate().take(4 + HALF + 1).skip(4 - HALF) {
            // Bilinear weight of the tap at signed distance x from the sample point.
            let x = idx as f64 - 4.0 + ofs;
            *k = if x.abs() < 1.0 { 1.0 - x.abs() } else { 0.0 };
            sum += *k;
        }
        if sum == 0.0 {
            k[4] = 1.0;
            sum = 1.0;
        }
        let mut total = 0i32;
        for (idx, k) in k.iter().enumerate() {
            let v = (k / sum * 16384.0).round().clamp(-32768.0, 32767.0) as i16;
            vals[row * KERNEL_TAPS + idx] = v;
            total += v as i32;
        }
        // Exact normalisation on the centre tap.
        vals[row * KERNEL_TAPS + 4] += (0x4000 - total) as i16;
    }
    let mut out = [0u32; KERNEL_DWORDS];
    for (i, w) in out.iter_mut().enumerate() {
        *w = vals[2 * i] as u16 as u32 | (vals[2 * i + 1] as u16 as u32) << 16;
    }
    out
}

/// One axis of a VR scale in 16.16 fixed point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrAxis {
    /// `VR_SOURCE_ORIGIN` for the first destination pixel.
    pub origin: u32,
    /// `STRETCH_FACTOR`: source pixels per destination pixel.
    pub step: u32,
}

/// The VR programming that maps `src_w` source pixels from `src_x0` onto `dst_w` destination
/// pixels.
///
/// The VR samples destination pixel `i` at `origin + i·step − 0.5`. Programming
/// `origin = src_x0 + 0.5·step` gives GL's centre sampling `src_x0 + (i + 0.5)·step − 0.5`
/// (measured on the i.MX8MP GC520L, rev 0x5341: no residual shift at scales 0.45–2, 1:1
/// bit-exact). Negative origins wrap modulo 2^32, as the 32-bit register does.
pub fn vr_axis(src_x0: f64, src_w: f64, dst_w: i32) -> VrAxis {
    let scale = src_w / dst_w as f64;
    VrAxis {
        origin: ((src_x0 + 0.5 * scale) * 65536.0).round() as i64 as u32,
        step: (src_w * 65536.0 / dst_w as f64).round() as i64 as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Coefficient `tap` of `phase`, as `filter_kernel_coef` reads it.
    fn coef(table: &[u32; KERNEL_DWORDS], phase: usize, tap: usize) -> i16 {
        let idx = phase * KERNEL_TAPS + tap;
        let w = table[idx / 2];
        (if idx % 2 == 1 { w >> 16 } else { w & 0xffff }) as u16 as i16
    }

    fn row(table: &[u32; KERNEL_DWORDS], r: usize) -> [i16; KERNEL_TAPS] {
        std::array::from_fn(|t| coef(table, r, t))
    }

    fn row_sum(table: &[u32; KERNEL_DWORDS], r: usize) -> i32 {
        row(table, r).iter().map(|&v| v as i32).sum()
    }

    #[test]
    fn kernel_rows_sum_to_one() {
        let k = bilinear_kernel_3tap();
        for r in 0..KERNEL_PHASES {
            assert_eq!(row_sum(&k, r), 0x4000, "row {r}");
        }
    }

    #[test]
    fn kernel_centre_row_is_identity() {
        // Row 16: offset 0.
        assert_eq!(
            row(&bilinear_kernel_3tap(), 16),
            [0, 0, 0, 0, 0x4000, 0, 0, 0, 0]
        );
    }

    #[test]
    fn kernel_half_row_splits_evenly() {
        // Row 0: offset 0.5; tap idx sits at x = idx - 4 + 0.5, so slots 3 (x = -0.5) and
        // 4 (x = +0.5) get half each and slot 5 (x = 1.5) nothing.
        assert_eq!(
            row(&bilinear_kernel_3tap(), 0),
            [0, 0, 0, 0x2000, 0x2000, 0, 0, 0, 0]
        );
    }

    #[test]
    fn kernel_only_three_taps_nonzero() {
        let k = bilinear_kernel_3tap();
        for r in 0..KERNEL_PHASES {
            let row = row(&k, r);
            for t in [0, 1, 2, 6, 7, 8] {
                assert_eq!(row[t], 0, "row {r} slot {t}");
            }
            assert!(row.iter().all(|&v| v >= 0), "row {r}: {row:?}");
        }
        // The table's padding half-word (slot 153) is zero.
        assert_eq!(k[KERNEL_DWORDS - 1] >> 16, 0);
    }

    #[test]
    fn kernel_matches_probe_rows() {
        // Row r: slot 3 sits at x = -0.5 - r/32 (weight 0.5 - r/32), slot 4 at x = 0.5 - r/32
        // (weight 0.5 + r/32), slot 5 at x ≥ 1 (weight 0). All exact in 1.14.
        let k = bilinear_kernel_3tap();
        for r in 0..KERNEL_PHASES {
            let s3 = ((0.5 - r as f64 / 32.0) * 16384.0).round() as i16;
            assert_eq!(
                row(&k, r),
                [0, 0, 0, s3, 0x4000 - s3, 0, 0, 0, 0],
                "row {r}"
            );
        }
    }

    #[test]
    fn vr_axis_matches_hardware_convention() {
        assert_eq!(
            vr_axis(0.0, 100.0, 100),
            VrAxis {
                origin: 0x8000,
                step: 0x10000
            }
        );
        assert_eq!(vr_axis(10.0, 200.0, 100).step, 0x20000);
        assert_eq!(
            vr_axis(10.0, 200.0, 100).origin,
            ((10.0 + 1.0) * 65536.0) as u32
        );
        assert_eq!(
            vr_axis(2.25, 45.0, 100).origin,
            ((2.25 + 0.225) * 65536.0f64).round() as u32
        );
    }
}
