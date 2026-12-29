// SPDX-License-Identifier: BSD-2-Clause
//! Fused prediction for two unscaled, integer-position references.
use crate::include::common::bitdepth::{AsPrimitive, BitDepth};
use crate::include::dav1d::headers::Rav1dPixelLayout;
use crate::include::dav1d::picture::Rav1dPictureDataComponentOffset as Plane;
use crate::internal::{Bxy, Rav1dFrameData};
use crate::levels::{Av1BlockInter, GLOBALMV_GLOBALMV};
use crate::strided::Strided as _;

// Without interpolation, prep(a) = (a << intermediate_bits) - PREP_BIAS.
// Both biases and the shift cancel in avg(), leaving (a + b + 1) >> 1.
// Fixed widths let LLVM lower the loop to packed unsigned rounded averages.
#[inline(always)]
fn avg_row<BD: BitDepth, const W: usize>(dst: &mut [BD::Pixel], a: &[BD::Pixel], b: &[BD::Pixel]) {
    let (dst, a, b) = (&mut dst[..W], &a[..W], &b[..W]);
    for i in 0..W {
        dst[i] = ((a[i].as_::<u32>() + b[i].as_::<u32>() + 1) >> 1).as_::<BD::Pixel>();
    }
}

#[inline(always)]
fn avg_block<BD: BitDepth, const W: usize>(dst: Plane, a: Plane, b: Plane, h: i32, serial: bool) {
    let (ds, sa, sb) = (
        dst.pixel_stride::<BD>(),
        a.pixel_stride::<BD>(),
        b.pixel_stride::<BD>(),
    );
    // With one worker the gaps between rows cannot belong to a concurrent
    // tile or filter. Borrow each span once, ending at the last pixel (not
    // at the next stride, which can be beyond the bottom of the plane).
    if serial && ds > 0 && ds == sa && ds == sb {
        let stride = ds as usize;
        let last = stride.checked_mul((h - 1) as usize).unwrap();
        let span = last.checked_add(W).unwrap();
        let mut dst = dst.slice_mut::<BD>(span);
        let a = a.slice::<BD>(span);
        let b = b.slice::<BD>(span);
        let mut start = 0;
        while start <= last {
            let row = start..start + W;
            avg_row::<BD, W>(&mut dst[row.clone()], &a[row.clone()], &b[row]);
            start += stride;
        }
        return;
    }
    // Parallel decoding must keep the guards specific to each row. This
    // path also supports different or negative strides from custom allocators.
    for y in 0..h as isize {
        avg_row::<BD, W>(
            &mut (dst + y * ds).slice_mut::<BD>(W),
            &(a + y * sa).slice::<BD>(W),
            &(b + y * sb).slice::<BD>(W),
        );
    }
}

// Keep CPU dispatch outside the row loop. LLVM recognizes the unsigned
// rounded average, including when it is widened to process 32 bytes at once.
#[cfg(all(feature = "asm", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn avg_avx2<BD: BitDepth>(d: Plane, a: Plane, b: Plane, w: i32, h: i32, serial: bool) {
    avg_plane::<BD>(d, a, b, w, h, serial);
}

#[inline(always)]
fn avg_plane<BD: BitDepth>(d: Plane, a: Plane, b: Plane, w: i32, h: i32, serial: bool) {
    match w {
        4 => avg_block::<BD, 4>(d, a, b, h, serial),
        8 => avg_block::<BD, 8>(d, a, b, h, serial),
        16 => avg_block::<BD, 16>(d, a, b, h, serial),
        32 => avg_block::<BD, 32>(d, a, b, h, serial),
        64 => avg_block::<BD, 64>(d, a, b, h, serial),
        128 => avg_block::<BD, 128>(d, a, b, h, serial),
        _ => unreachable!("AV1 block width"),
    }
}

/// Try to predict every plane without materializing two i16 predictors.
/// Validate both references and all planes before modifying any pixels.
pub(crate) fn try_avg<BD: BitDepth>(
    f: &Rav1dFrameData,
    pos: Bxy,
    inter: &Av1BlockInter,
    w: i32,
    h: i32,
) -> bool {
    let p = &f.cur.p;
    let has_uv = p.layout != Rav1dPixelLayout::I400;
    let sx = (has_uv && p.layout != Rav1dPixelLayout::I444) as i32;
    let sy = (p.layout == Rav1dPixelLayout::I420) as i32;
    let [a, b] = inter.r#ref.map(|r| r as usize);
    if w < 8
        || h < 8
        || (inter.inter_mode == GLOBALMV_GLOBALMV
            && (f.gmv_warp_allowed[a] | f.gmv_warp_allowed[b]) != 0)
    {
        return false;
    }
    let [ma, mb] = inter.nd.one_d.mv;
    // MVs are in eighths of a luma pixel. A chroma sample may span two
    // luma samples. If either plane needs interpolation, use normal MC.
    if (ma.x | mb.x) & ((8 << sx) - 1) != 0 || (ma.y | mb.y) & ((8 << sy) - 1) != 0 {
        return false;
    }
    let refs = [&f.refp[a].p, &f.refp[b].p];
    let x = pos.x * 4;
    let y = pos.y * 4;
    let xy = [ma, mb].map(|m| (x + (m.x as i32 >> 3), y + (m.y as i32 >> 3)));
    for (r, (rx, ry)) in refs.into_iter().zip(xy) {
        if r.p.w != p.w || r.p.h != p.h || rx < 0 || ry < 0 || rx + w > p.w || ry + h > p.h {
            return false;
        }
    }
    let dst = &f.cur.data.as_ref().unwrap().data;
    let [ra, rb] = refs.map(|r| &r.data.as_ref().unwrap().data);
    // rav1d_refmvs_init_frame records both worker counts for every inter frame.
    let serial = f.rf.n_tile_threads == 1 && f.rf.n_frame_threads == 1;
    #[cfg(all(feature = "asm", target_arch = "x86_64"))]
    let avx2 = crate::cpu::rav1d_get_cpu_flags().contains(crate::cpu::CpuFlags::AVX2);
    for pl in 0..if has_uv { 3 } else { 1 } {
        let (sx, sy) = if pl == 0 { (0, 0) } else { (sx, sy) };
        let mut planes = [
            dst[pl].with_offset::<BD>(),
            ra[pl].with_offset::<BD>(),
            rb[pl].with_offset::<BD>(),
        ];
        for (plane, (x, y)) in planes.iter_mut().zip([(x, y), xy[0], xy[1]]) {
            *plane += (x >> sx) as isize + (y >> sy) as isize * plane.pixel_stride::<BD>();
        }
        let [d, l, r] = planes;
        let (w, h) = (w >> sx, h >> sy);
        #[cfg(all(feature = "asm", target_arch = "x86_64"))]
        if avx2 {
            // SAFETY: dispatch uses the detected CPU and OS flags, subject
            // to the same user mask as the other MC functions.
            unsafe { avg_avx2::<BD>(d, l, r, w, h, serial) };
            continue;
        }
        avg_plane::<BD>(d, l, r, w, h, serial);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::Align64;
    use crate::include::common::bitdepth::{BitDepth16, BitDepth8};
    use crate::include::dav1d::picture::Rav1dPictureDataComponent as Component;
    use crate::internal::COMPINTER_LEN;
    use crate::mc::{avg_rust, prep_rust};

    fn check<BD: BitDepth, const W: usize>(bd: BD) {
        const H: usize = 8;
        const STRIDE: usize = 192;
        // Different offsets exercise unaligned sources, an odd sum with the
        // maximum pixel value, and guard pixels on both sides of each row.
        let max: i32 = bd.bitdepth_max().into();
        let mut a = Align64([0.into(); STRIDE * H]);
        let mut b = Align64([0.into(); STRIDE * H]);
        for i in 0..STRIDE * H {
            a[i] = ((i as i32 * 91) & max).as_::<BD::Pixel>();
            b[i] = ((i as i32 * 19 + 7) & max).as_::<BD::Pixel>();
        }
        a[3] = bd.bitdepth_max();
        b[1] = 0.into();
        let a = Component::wrap_buf::<BD>(&mut a.0, STRIDE);
        let b = Component::wrap_buf::<BD>(&mut b.0, STRIDE);
        let a = a.with_offset::<BD>() + 3usize;
        let b = b.with_offset::<BD>() + 1usize;
        let mut expected = Align64([42.into(); STRIDE * H]);
        let mut tmp = [[0; COMPINTER_LEN]; 2];
        prep_rust::<BD>(&mut tmp[0], a, W, H, bd);
        prep_rust::<BD>(&mut tmp[1], b, W, H, bd);
        let dst = Component::wrap_buf::<BD>(&mut expected.0, STRIDE);
        avg_rust::<BD>(dst.with_offset::<BD>() + 4usize, &tmp[0], &tmp[1], W, H, bd);
        for serial in [false, true] {
            let mut actual = Align64([42.into(); STRIDE * H]);
            let dst = Component::wrap_buf::<BD>(&mut actual.0, STRIDE);
            avg_block::<BD, W>(dst.with_offset::<BD>() + 4usize, a, b, H as i32, serial);
            assert!(
                actual.0 == expected.0,
                "width {W}, max {max}, serial {serial}"
            );
            #[cfg(all(feature = "asm", target_arch = "x86_64"))]
            if is_x86_feature_detected!("avx2") {
                let mut wide = Align64([42.into(); STRIDE * H]);
                let dst = Component::wrap_buf::<BD>(&mut wide.0, STRIDE);
                let d = dst.with_offset::<BD>() + 4usize;
                // SAFETY: AVX2 is available.
                unsafe { avg_avx2::<BD>(d, a, b, W as i32, H as i32, serial) };
                assert!(
                    wide.0 == expected.0,
                    "AVX2 width {W}, max {max}, serial {serial}"
                );
            }
        }
    }

    #[test]
    fn direct_average_matches_both_prepare_passes() {
        fn widths<BD: BitDepth>(bd: BD) {
            check::<BD, 4>(bd);
            check::<BD, 8>(bd);
            check::<BD, 16>(bd);
            check::<BD, 32>(bd);
            check::<BD, 64>(bd);
            check::<BD, 128>(bd);
        }
        widths(BitDepth8::new(()));
        widths(BitDepth16::new(1023));
        widths(BitDepth16::new(4095));
    }
}
