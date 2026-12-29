#![deny(unsafe_op_in_unsafe_fn)]

use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::{cmp, mem, ptr, slice};

use zerocopy::{AsBytes, FromZeroes};

use crate::align::{Align16, AlignedVec64};
use crate::cpu::CpuFlags;
use crate::disjoint_mut::{DisjointMut, DisjointMutArcSlice, DisjointMutGuard, DisjointMutSlice};
use crate::env::{fix_mv_precision, get_gmv_2d, get_poc_diff};
use crate::error::Rav1dResult;
use crate::ffi_safe::FFISafe;
use crate::include::common::intops::{apply_sign, iclip};
use crate::include::dav1d::headers::{
    Rav1dFrameHeader, Rav1dSequenceHeader, Rav1dWarpedMotionType,
};
use crate::internal::Bxy;
use crate::intra_edge::EdgeFlags;
use crate::levels::{BlockSize, Mv, UnalignedMv};
use crate::wrap_fn_ptr::wrap_fn_ptr;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(C, packed)]
pub struct RefMvsTemporalBlock {
    pub mv: UnalignedMv,
    pub r#ref: i8,
}
const _: () = assert!(mem::size_of::<RefMvsTemporalBlock>() == 5);

#[derive(Clone, Copy, Eq, FromZeroes, AsBytes)]
// In C, this is packed and is 2 bytes.
// In Rust, being packed and aligned is tricky
#[repr(C, align(2))]
pub struct RefMvsRefPair {
    pub r#ref: [i8; 2],
}
const _: () = assert!(mem::size_of::<RefMvsRefPair>() == 2);

impl PartialEq for RefMvsRefPair {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        // `#[derive(PartialEq)]` compares per-field with `&&`,
        // which isn't optimized well and isn't coalesced into wider loads.
        // Comparing all of the bytes at once optimizes better with wider loads.
        // See <https://github.com/rust-lang/rust/issues/140167>.
        self.as_bytes() == other.as_bytes()
    }
}

impl From<[i8; 2]> for RefMvsRefPair {
    fn from(from: [i8; 2]) -> Self {
        RefMvsRefPair { r#ref: from }
    }
}

#[derive(Clone, Copy, Default, Eq, FromZeroes, AsBytes)]
#[repr(C)]
#[repr(align(4))] // Is a `union` with a `uint64_t` in C, so `align(8)`, but `align(8)` doesn't allow `align(4)` for `RefMvsBlock`.
pub struct RefMvsMvPair {
    pub mv: [Mv; 2],
}
const _: () = assert!(mem::size_of::<RefMvsMvPair>() == 8);

impl PartialEq for RefMvsMvPair {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        // `#[derive(PartialEq)]` compares per-field with `&&`,
        // which isn't optimized well and isn't coalesced into wider loads.
        // Comparing all of the bytes at once optimizes better with wider loads.
        // See <https://github.com/rust-lang/rust/issues/140167>.
        self.as_bytes() == other.as_bytes()
    }
}

#[derive(Clone, Copy, FromZeroes)]
// In C, this is packed and is 12 bytes.
// In Rust, being packed and aligned is tricky
#[repr(C, align(4))]
pub struct RefMvsBlock {
    pub mv: RefMvsMvPair,
    pub r#ref: RefMvsRefPair,
    pub bs: BlockSize,
    pub mf: u8,
}
const _: () = assert!(mem::size_of::<RefMvsBlock>() == 12);

#[repr(C)]
pub(crate) struct AsmRefMvsFrame<'a> {
    /// This lifetime is for the pointers in this [`refmvs_frame`],
    /// which are borrowed from the parent [`RefMvsFrame`].
    /// Since this is a transient type for asm calls, a lifetime is fine,
    /// and since this is a ZST, the layout stays the same.
    _lifetime: PhantomData<&'a ()>,
    /// A pointer to a [`refmvs_frame`] may be passed to a [`load_tmvs_fn`] function.
    /// However, the [`Self::frm_hdr`] pointer is not accessed in such a function (see [`load_tmvs_c`]).
    /// But we need to keep the layout the same, so we store a `*const ()` null ptr.
    _frm_hdr: *const (),
    pub iw4: i32,
    pub ih4: i32,
    pub iw8: i32,
    pub ih8: i32,
    pub sbsz: i32,
    pub use_ref_frame_mvs: i32,
    pub sign_bias: [u8; 7],
    pub mfmv_sign: [u8; 7],
    pub pocdiff: [i8; 7],
    pub mfmv_ref: [u8; 3],
    pub mfmv_ref2cur: [i32; 3],
    pub mfmv_ref2ref: [[i32; 7]; 3],
    pub n_mfmvs: i32,
    pub n_blocks: i32,
    pub rp: *mut RefMvsTemporalBlock,
    pub rp_ref: *const *mut RefMvsTemporalBlock,
    pub rp_proj: *mut RefMvsTemporalBlock,
    pub rp_stride: isize,
    pub r: *mut RefMvsBlock,
    pub n_tile_threads: i32,
    pub n_frame_threads: i32,
}

const R_PAD: usize = 1; // number of elements added to RefMvsFrame.r to avoid overread

#[derive(Default)]
pub struct RefMvsFrame {
    pub iw4: i32,
    pub ih4: i32,
    pub iw8: i32,
    pub ih8: i32,
    pub sbsz: i32,
    pub use_ref_frame_mvs: i32,
    pub sign_bias: [u8; 7],
    pub mfmv_sign: [u8; 7],
    pub pocdiff: [i8; 7],
    pub mfmv_ref: [u8; 3],
    pub mfmv_ref2cur: [i32; 3],
    pub mfmv_ref2ref: [[i32; 7]; 3],
    pub n_mfmvs: i32,
    pub n_blocks: u32,
    // TODO: The C code uses a single buffer to store `rp_proj` and `r` to minimize
    // the number of allocated buffers.
    pub rp_proj: DisjointMut<AlignedVec64<RefMvsTemporalBlock>>,
    pub rp_stride: u32,
    pub r: DisjointMut<AlignedVec64<RefMvsBlock>>,
    pub n_tile_threads: u32,
    pub n_frame_threads: u32,
}

#[derive(Default)]
#[repr(C)]
pub struct RefmvsTileRange {
    pub start: i32,
    pub end: i32,
}

pub struct RefmvsTile {
    /// Unique indices into [`RefMvsFrame::r`].
    /// Out of bounds indices correspond to null pointers.
    ///
    /// # Safety
    ///
    /// These indices, when in bounds, are unique.
    pub r: [usize; 37],

    /// Index into [`RefMvsFrame::rp_proj`].
    pub rp_proj: usize,

    pub tile_col: RefmvsTileRange,
    pub tile_row: RefmvsTileRange,
}

impl Default for RefmvsTile {
    fn default() -> Self {
        Self {
            r: [Default::default(); 37],
            rp_proj: Default::default(),
            tile_col: Default::default(),
            tile_row: Default::default(),
        }
    }
}

#[derive(Copy, Clone, Default)]
#[repr(C)]
pub struct RefMvsCandidate {
    pub mv: RefMvsMvPair,
    pub weight: i32,
}

wrap_fn_ptr!(pub(crate) unsafe extern "C" fn load_tmvs(
    rf: &AsmRefMvsFrame,
    tile_row_idx: i32,
    col_start8: i32,
    col_end8: i32,
    row_start8: i32,
    row_end8: i32,
    _rp_proj: *const FFISafe<DisjointMut<AlignedVec64<RefMvsTemporalBlock>>>,
    _rp_ref: *const FFISafe<[Option<DisjointMutArcSlice<RefMvsTemporalBlock>>; 7]>,
) -> ());

impl load_tmvs::Fn {
    pub fn call(
        &self,
        rf: &RefMvsFrame,
        rp: &Option<DisjointMutArcSlice<RefMvsTemporalBlock>>,
        rp_ref: &[Option<DisjointMutArcSlice<RefMvsTemporalBlock>>; 7],
        tile_row_idx: i32,
        col_start8: i32,
        col_end8: i32,
        row_start8: i32,
        row_end8: i32,
    ) {
        let RefMvsFrame {
            iw4,
            ih4,
            iw8,
            ih8,
            sbsz,
            use_ref_frame_mvs,
            sign_bias,
            mfmv_sign,
            pocdiff,
            mfmv_ref,
            mfmv_ref2cur,
            mfmv_ref2ref,
            n_mfmvs,
            n_blocks,
            ref rp_proj,
            rp_stride,
            ref r,
            n_tile_threads,
            n_frame_threads,
        } = *rf;
        fn mvs_to_dav1d(
            mvs: &Option<DisjointMutArcSlice<RefMvsTemporalBlock>>,
        ) -> *mut RefMvsTemporalBlock {
            mvs.as_ref()
                .map(|rp| rp.inner.as_mut_ptr())
                .unwrap_or_else(ptr::null_mut)
        }
        let rp_ref_dav1d = rp_ref.each_ref().map(mvs_to_dav1d);
        let rf_dav1d = AsmRefMvsFrame {
            _lifetime: PhantomData,
            _frm_hdr: ptr::null(), // never used
            iw4,
            ih4,
            iw8,
            ih8,
            sbsz,
            use_ref_frame_mvs,
            sign_bias,
            mfmv_sign,
            pocdiff,
            mfmv_ref,
            mfmv_ref2cur,
            mfmv_ref2ref,
            n_mfmvs,
            n_blocks: n_blocks as _,
            rp: mvs_to_dav1d(rp),
            rp_ref: rp_ref_dav1d.as_ptr(),
            rp_proj: rp_proj.as_mut_ptr(),
            rp_stride: rp_stride as _,
            r: r.as_mut_ptr(),
            n_tile_threads: n_tile_threads as _,
            n_frame_threads: n_frame_threads as _,
        };

        let rp_proj = FFISafe::new(&rf.rp_proj);
        let rp_ref = FFISafe::new(rp_ref);
        let rf = &rf_dav1d;
        // SAFETY: Assembly call. Arguments are safe Rust references converted to
        // pointers for use in assembly. For the Rust fallback function the extra args
        // `rp_proj` and `rp_ref` are passed to allow for disjointedness checking.
        unsafe {
            self.get()(
                rf,
                tile_row_idx,
                col_start8,
                col_end8,
                row_start8,
                row_end8,
                rp_proj,
                rp_ref,
            )
        };
    }
}

wrap_fn_ptr!(pub unsafe extern "C" fn save_tmvs(
    rp_ptr: *mut RefMvsTemporalBlock,
    stride: isize,
    rr: &[*const RefMvsBlock; 31],
    ref_sign: &[u8; 7],
    col_end8: i32,
    row_end8: i32,
    col_start8: i32,
    row_start8: i32,
    _r: *const FFISafe<DisjointMut<AlignedVec64<RefMvsBlock>>>,
    _ri: &[usize; 31],
    _rp: *const FFISafe<DisjointMutArcSlice<RefMvsTemporalBlock>>,
) -> ());

impl save_tmvs::Fn {
    // cache the current tile/sbrow (or frame/sbrow)'s projectable motion vectors
    // into buffers for use in future frame's temporal MV prediction
    pub fn call(
        &self,
        rt: &RefmvsTile,
        rf: &RefMvsFrame,
        rp: &Option<DisjointMutArcSlice<RefMvsTemporalBlock>>,
        col_start8: i32,
        col_end8: i32,
        row_start8: i32,
        row_end8: i32,
    ) {
        assert!(row_start8 >= 0);
        assert!((row_end8 - row_start8) as u32 <= 16);

        let rp = &*rp.as_ref().unwrap();

        let row_end8 = cmp::min(row_end8, rf.ih8);
        let col_end8 = cmp::min(col_end8, rf.iw8);
        let stride = rf.rp_stride as usize;
        let ref_sign = &rf.mfmv_sign;
        let ri = <&[_; 31]>::try_from(&rt.r[6..]).unwrap();

        // SAFETY: Note that for asm calls, disjointedness is unchecked here,
        // even with `#[cfg(debug_assertions)]`.  This is because the disjointedness
        // is more fine-grained than the pointers passed to asm.
        // For the Rust fallback fn, the extra args `&rf.r` and `ri`
        // are passed to allow for disjointedness checking.
        let rr = &ri.map(|ri| {
            if ri > rf.r.len() - R_PAD {
                return ptr::null();
            }

            const _: () = assert!(mem::size_of::<RefMvsBlock>() * (1 + R_PAD) > 16);
            // SAFETY: `.add` is in-bounds; checked above.
            // Also note that asm may read 12-byte `refmvs_block`s in 16-byte chunks.
            // This is safe because we allocate `rf.r` with an extra `R_PAD` (1) elements.
            // These ptrs are only read, so these overlapping reads are safe
            // (only read is only checked in the fallback Rust `fn`).
            // Furthermore, this is provenance safe because
            // we derive the ptrs from `rf.r.as_mut_ptr()`,
            // as opposed to materializing intermediate references.
            unsafe { rf.r.as_mut_ptr().cast_const().add(ri) }
        });

        // SAFETY: Note that for asm calls, disjointedness is unchecked here,
        // even with `#[cfg(debug_assertions)]`. This is because the disjointedness
        // is more fine-grained than the pointers passed to asm.
        // For the Rust fallback fn, the extra arg `rp`
        // is passed to allow for disjointedness checking.
        let rp_offset = row_start8 as usize * stride;
        assert!(rp_offset <= rp.inner.len());
        // SAFETY: `rp_offset` was just bounds checked.
        let rp_ptr = unsafe { rp.inner.as_mut_ptr().add(rp_offset) };
        let stride = stride as isize;
        let r = FFISafe::new(&rf.r);
        let rp = FFISafe::new(rp);
        // SAFETY: Assembly call. Arguments are safe Rust references converted to
        // pointers for use in assembly.
        unsafe {
            self.get()(
                rp_ptr, stride, rr, ref_sign, col_end8, row_end8, col_start8, row_start8, r, ri, rp,
            )
        };
    }
}

wrap_fn_ptr!(pub unsafe extern "C" fn splat_mv(
    rr: *mut *mut RefMvsBlock,
    rmv: &Align16<RefMvsBlock>,
    bx4: i32,
    bw4: i32,
    bh4: i32,
) -> ());

impl splat_mv::Fn {
    pub fn call(
        &self,
        rf: &RefMvsFrame,
        rt: &RefmvsTile,
        rmv: &Align16<RefMvsBlock>,
        b4: Bxy,
        bw4: usize,
        bh4: usize,
    ) {
        let offset = (b4.y as usize & 31) + 5;
        let len = bh4;
        let bx4 = b4.x as usize;

        type Guard<'a> = DisjointMutGuard<'a, AlignedVec64<RefMvsBlock>, [RefMvsBlock]>;

        let mut r_guards = [const { MaybeUninit::uninit() }; 37];
        let mut r_ptrs = [MaybeUninit::uninit(); 37];

        let r_indices = &rt.r[offset..][..len];
        // SAFETY: `r_guards[i]` will be initialized if `r_ptrs[i]` is non-null.
        let r_guards = &mut r_guards[offset..][..len];
        // SAFETY: This `r_ptrs` slice will be fully initialized.
        let r_ptrs = &mut r_ptrs[offset..][..len];

        for i in 0..len {
            let ri = r_indices[i];
            if ri < rf.r.len() - R_PAD {
                // This is the range that will actually be accessed,
                // but `splat_mv` expects a pointer offset `bx4` backwards.
                let guard = rf.r.index_mut((ri + bx4.., ..bw4));
                r_guards[i].write(guard);
                // SAFETY: We just initialized it directly above.
                let guard = unsafe { r_guards[i].assume_init_mut() };
                // SAFETY: The above `index_mut` starts at `ri + bx4`, so we can safely index `bx4` backwards.
                let ptr = unsafe { guard.as_mut_ptr().sub(bx4) };
                r_ptrs[i].write(ptr);
            } else {
                r_ptrs[i].write(ptr::null_mut());
            }
        }

        /// # Safety
        ///
        /// `slice` must be initialized.
        // TODO use `MaybeUninit::slice_assume_init_mut` once `#![feature(maybe_uninit_slice)]` is stabilized.
        unsafe fn slice_assume_init_mut<T>(slice: &mut [MaybeUninit<T>]) -> &mut [T] {
            // SAFETY: `slice` is already initialized and `MaybeUninit` is `#[repr(transparent)]`.
            unsafe { &mut *(ptr::from_mut(slice) as *mut [T]) }
        }

        // SAFETY: The `r_ptrs` slice is fully initialized by the above loop.
        let r_ptrs = unsafe { slice_assume_init_mut(r_ptrs) };

        let rr = r_ptrs.as_mut_ptr();
        let bx4 = b4.x as _;
        let bw4 = bw4 as _;
        let bh4 = bh4 as _;

        // SAFETY: Unsafe asm call. `rr` is `bh4` elements long,
        // and each ptr in `rr` points to at least `bx4 + bw4` elements,
        // which is what will be accessed in `splat_mv`.
        unsafe { self.get()(rr, rmv, bx4, bw4, bh4) };

        if mem::needs_drop::<Guard>() {
            for i in 0..len {
                let ptr = r_ptrs[i];
                if ptr.is_null() {
                    continue;
                }
                // SAFETY: `r_guards[i]` is initialized iff `r_ptrs[i]` is non-null.
                unsafe { r_guards[i].assume_init_drop() };
            }
        }
    }
}

pub struct Rav1dRefmvsDSPContext {
    pub load_tmvs: load_tmvs::Fn,
    pub save_tmvs: save_tmvs::Fn,
    pub splat_mv: splat_mv::Fn,
}

// Only a new entry from the nearest group gets this bonus. Applying it on
// insertion avoids a separate pass over that group before the temporal scan.
const NEAREST_BONUS: i32 = 640;

// Keep the common single-reference lookup in the edge scan. Matching a
// compound block needs two global substitutions and a full pair comparison.
#[inline(never)]
fn add_spatial_pair(
    mvstack: &mut [RefMvsCandidate; 8],
    cnt: &mut usize,
    weight: i32,
    bonus: i32,
    b: &RefMvsBlock,
    gmv: &[Mv; 2],
) {
    let mut pair = b.mv;
    if b.mf & 1 != 0 {
        for n in 0..2 {
            if gmv[n] != Mv::INVALID {
                pair.mv[n] = gmv[n];
            }
        }
    }
    for cand in &mut mvstack[..*cnt] {
        if cand.mv == pair {
            cand.weight += weight;
            return;
        }
    }
    if *cnt < mvstack.len() {
        mvstack[*cnt] = RefMvsCandidate {
            mv: pair,
            weight: weight + bonus,
        };
        *cnt += 1;
    }
}

#[inline(always)]
fn add_spatial_candidate(
    mvstack: &mut [RefMvsCandidate; 8],
    cnt: &mut usize,
    weight: i32,
    bonus: i32,
    b: &RefMvsBlock,
    refs: RefMvsRefPair,
    gmv: &[Mv; 2],
    have_newmv_match: &mut i32,
    have_refmv_match: &mut i32,
) {
    if b.mv.mv[0].is_invalid() {
        // Intra block without intrabc.
        return;
    }
    if refs.r#ref[1] != -1 {
        if b.r#ref == refs {
            *have_refmv_match = 1;
            *have_newmv_match |= b.mf as i32 >> 1;
            add_spatial_pair(mvstack, cnt, weight, bonus, b, gmv);
        }
        return;
    }

    // Prefer the first reference if both match, as in dav1d.
    let mv = if b.r#ref.r#ref[0] == refs.r#ref[0] {
        b.mv.mv[0]
    } else if b.r#ref.r#ref[1] == refs.r#ref[0] {
        b.mv.mv[1]
    } else {
        return;
    };
    let mv = if b.mf & 1 != 0 && gmv[0] != Mv::INVALID {
        gmv[0]
    } else {
        mv
    };

    // Match flags also count when a full stack cannot accept a new entry.
    *have_refmv_match = 1;
    *have_newmv_match |= b.mf as i32 >> 1;
    for cand in &mut mvstack[..*cnt] {
        if cand.mv.mv[0] == mv {
            cand.weight += weight;
            return;
        }
    }
    if *cnt < mvstack.len() {
        mvstack[*cnt].mv.mv[0] = mv;
        mvstack[*cnt].weight = weight + bonus;
        *cnt += 1;
    }
}

// AXIS selects the dimension along the edge (0 for top, 1 for left).
// Specialize the stride and pass each neighbor by reference so the common
// one-block scan need not copy a 12-byte record to the stack.
#[inline(always)]
fn scan_edge<const AXIS: usize>(
    mvstack: &mut [RefMvsCandidate; 8],
    cnt: &mut usize,
    refs: RefMvsRefPair,
    gmv: &[Mv; 2],
    r: &DisjointMut<AlignedVec64<RefMvsBlock>>,
    index: impl Fn(usize) -> usize,
    extent: i32,
    limit: i32,
    max_depth: i32,
    step: i32,
    bonus: i32,
    have_newmv_match: &mut i32,
    have_refmv_match: &mut i32,
) -> u32 {
    let mut pos = 0;
    let mut depth = 1;
    loop {
        let neighbor = r.index(index(pos as usize));
        let span = if extent == 1 || (extent <= step && max_depth == 1) {
            // A 4px edge always visits one cell, weighted by the scan step.
            // The final secondary scan can also skip the dimensions lookup
            // when the entire edge fits in one step.
            step
        } else {
            let dim = neighbor.bs.dimensions();
            let along = dim[AXIS] as i32;
            if along >= extent {
                // Only the first neighbor can span the full edge. Its depth
                // counts toward subsequent 8x8 scans.
                assert!(pos == 0);
                depth = (dim[1 - AXIS] as i32 >> 1).min(max_depth).max(1);
                extent.max(step)
            } else {
                along.max(step)
            }
        };
        add_spatial_candidate(
            mvstack,
            cnt,
            span * (2 * depth),
            bonus,
            &neighbor,
            refs,
            gmv,
            have_newmv_match,
            have_refmv_match,
        );
        pos += span;
        if pos >= limit {
            return depth as u32;
        }
    }
}

// Most short edges contribute at most two unique motion vectors. Preserve
// scan order on ties, and keep nearest and secondary groups independent.
#[inline]
fn sort_candidates(group: &mut [RefMvsCandidate]) {
    match group {
        [] | [_] => {}
        [a, b] => {
            if a.weight < b.weight {
                mem::swap(a, b);
            }
        }
        _ => group.sort_by_key(|cand| -cand.weight),
    }
}

#[test]
fn spatial_edges_preserve_step_weight_and_coverage() {
    let mv = Mv { y: 7, x: -4 };
    let mut rf = RefMvsFrame::default();
    rf.r.resize(
        8,
        RefMvsBlock {
            bs: BlockSize::Bs8x16,
            r#ref: [3, 1].into(),
            mv: RefMvsMvPair { mv: [Mv::ZERO, mv] },
            mf: 2,
        },
    );
    // (extent, visible limit, maximum depth, step, covered depth, weight)
    for (extent, limit, max_depth, step, covered, weight) in [
        (1, 1, 3, 1, 1, 2),
        (1, 1, 2, 2, 1, 4),
        (2, 2, 3, 1, 2, 8),
        (2, 2, 1, 2, 1, 4),
        (8, 5, 3, 2, 1, 12),
    ] {
        let mut stack = [RefMvsCandidate::default(); 8];
        let (mut count, mut newmv, mut matched) = (0, 0, 0);
        let depth = scan_edge::<0>(
            &mut stack,
            &mut count,
            [1, -1].into(),
            &[Mv::INVALID; 2],
            &rf.r,
            |x| x,
            extent,
            limit,
            max_depth,
            step,
            0,
            &mut newmv,
            &mut matched,
        );
        assert_eq!((depth, count, newmv, matched), (covered, 1, 1, 1));
        assert_eq!(stack[0].weight, weight);
        assert!(stack[0].mv.mv[0] == mv);
    }
}

#[test]
fn spatial_pair_substitutes_global_motion_and_keeps_stable_ties() {
    let gmv = Mv { y: 6, x: -2 };
    let refs = [1, 2].into();
    let mut block = RefMvsBlock {
        bs: BlockSize::Bs8x8,
        r#ref: refs,
        mv: RefMvsMvPair::default(),
        mf: 1,
    };
    let mut stack = [RefMvsCandidate::default(); 8];
    let (mut count, mut newmv, mut matched) = (0, 0, 0);
    for y in [1, 2, 1, 2] {
        block.mv.mv[1].y = y;
        add_spatial_candidate(
            &mut stack,
            &mut count,
            4,
            NEAREST_BONUS,
            &block,
            refs,
            &[gmv, Mv::INVALID],
            &mut newmv,
            &mut matched,
        );
    }
    assert_eq!((count, newmv, matched), (2, 0, 1));
    sort_candidates(&mut stack[..count]);
    assert!(stack[0].mv.mv[0] == gmv);
    assert_eq!((stack[0].weight, stack[0].mv.mv[1].y), (648, 1));
    stack[1].weight += 2;
    sort_candidates(&mut stack[..count]);
    assert_eq!((stack[0].weight, stack[0].mv.mv[1].y), (650, 2));
}

#[inline]
fn mv_projection(mv: Mv, num: i32, den: i32) -> Mv {
    static DIV_MULT: [u16; 32] = [
        0, 16384, 8192, 5461, 4096, 3276, 2730, 2340, 2048, 1820, 1638, 1489, 1365, 1260, 1170,
        1092, 1024, 963, 910, 862, 819, 780, 744, 712, 682, 655, 630, 606, 585, 564, 546, 528,
    ];
    assert!(den > 0 && den < 32);
    assert!(num > -32 && num < 32);
    let frac = num * DIV_MULT[den as usize] as i32;
    let y = mv.y as i32 * frac;
    let x = mv.x as i32 * frac;
    // Round and clip according to AV1 spec section 7.9.3
    let max = (1 << 14) - 1;
    return Mv {
        y: iclip(y + 8192 + (y >> 31) >> 14, -max, max) as i16,
        x: iclip(x + 8192 + (x >> 31) >> 14, -max, max) as i16,
    };
}

// Consecutive identical projected cells are a single candidate with their
// combined weight. Keep the run across rows and the three extension points.
// Only the first cell (even if invalid) participates in the global MV context.
#[derive(Default)]
struct TemporalRun {
    mv: Mv,
    den: i32,
    weight: i32,
}

impl TemporalRun {
    #[inline(always)]
    fn push(&mut self, rb: RefMvsTemporalBlock, emit: &mut impl FnMut(&Self)) {
        let mv = rb.mv.into_aligned();
        let den = rb.r#ref as i32;
        if self.mv != mv || self.den != den {
            if self.weight != 0 {
                emit(self);
            }
            self.mv = mv;
            self.den = den;
            self.weight = 0;
        }
        self.weight += 2;
    }
}

impl CandidateSearch<'_> {
    fn add_temporal_candidate(
        &self,
        mvstack: &mut [RefMvsCandidate; 8],
        cnt: &mut usize,
        run: &TemporalRun,
        globalmv: Option<&mut i32>,
    ) {
        if run.mv.is_invalid() {
            return;
        }
        let project = |id: i8| {
            // Zero displacement is invariant under projection and precision rounding.
            if run.mv == Mv::ZERO {
                return Mv::ZERO;
            }
            let diff = self.rf.pocdiff[id as usize - 1];
            let mut mv = mv_projection(run.mv, diff as i32, run.den);
            fix_mv_precision(self.frame_hdr, &mut mv);
            mv
        };
        let mv = project(self.refs.r#ref[0]);
        let weight = run.weight;
        let last = *cnt;
        if self.refs.r#ref[1] == -1 {
            if let Some(globalmv_ctx) = globalmv {
                let gmv = &self.tgmv;
                *globalmv_ctx = ((mv.x - gmv[0].x).abs() | (mv.y - gmv[0].y).abs() >= 16) as i32;
            }

            for cand in &mut mvstack[..last] {
                if cand.mv.mv[0] == mv {
                    cand.weight += weight;
                    return;
                }
            }
            if last < 8 {
                let cand = &mut mvstack[last];
                cand.mv.mv[0] = mv;
                cand.weight = weight;
                *cnt = last + 1;
            }
        } else {
            let mvp = RefMvsMvPair {
                mv: [mv, project(self.refs.r#ref[1])],
            };

            for cand in &mut mvstack[..last] {
                if cand.mv == mvp {
                    cand.weight += weight;
                    return;
                }
            }
            if last < 8 {
                let cand = &mut mvstack[last];
                cand.mv = mvp;
                cand.weight = weight;
                *cnt = last + 1;
            }
        };
    }

    // Share the temporal scan across all spatial specializations.
    #[inline(never)]
    fn scan_temporal(
        &self,
        mvstack: &mut [RefMvsCandidate; 8],
        cnt: &mut usize,
        bw4: i32,
        bh4: i32,
    ) -> i32 {
        let Self {
            rt, rf, bx4, by4, ..
        } = *self;
        let stride = rf.rp_stride as usize;
        let by8 = by4 >> 1;
        let bx8 = bx4 >> 1;
        let rbi = rt.rp_proj + (by8 as usize & 15) * stride + bx8 as usize;
        let mut globalmv_ctx = self.frame_hdr.use_ref_frame_mvs as i32;
        let mut first = Some(&mut globalmv_ctx);
        let mut emit = |run: &TemporalRun| {
            self.add_temporal_candidate(mvstack, cnt, run, first.take());
        };
        let mut run = TemporalRun::default();
        let w4 = bw4.min(rt.tile_col.end - bx4);
        let h4 = bh4.min(rt.tile_row.end - by4);
        if (1..=2).contains(&w4) && (1..=2).contains(&h4) {
            // A small block has exactly one primary temporal cell.
            run.push(*rf.rp_proj.index(rbi), &mut emit);
        } else {
            let step_h = if bw4 >= 16 { 2 } else { 1 };
            let step_v = if bh4 >= 16 { 2 } else { 1 };
            let w8 = cmp::min(w4 + 1 >> 1, 8) as usize;
            let h8 = cmp::min(h4 + 1 >> 1, 8) as usize;
            let mut y = 0;
            while y < h8 {
                let row = rf.rp_proj.index((rbi + y * stride.., ..w8));
                let mut x = 0;
                while x < w8 {
                    run.push(row[x], &mut emit);
                    x += step_h;
                }
                y += step_v;
            }
        }
        if cmp::min(bw4, bh4) >= 2 && cmp::max(bw4, bh4) < 16 {
            let bh8 = bh4 >> 1;
            let bw8 = bw4 >> 1;
            let rbi = rbi + bh8 as usize * stride;
            let end_y = cmp::min(rt.tile_row.end >> 1, (by8 & !7) + 8);
            let has_bottom = by8 + bh8 < end_y;
            if has_bottom && bx8 - 1 >= cmp::max(rt.tile_col.start >> 1, bx8 & !7) {
                run.push(*rf.rp_proj.index(rbi - 1), &mut emit);
            }
            if bx8 + bw8 < cmp::min(rt.tile_col.end >> 1, (bx8 & !7) + 8) {
                if has_bottom {
                    run.push(*rf.rp_proj.index(rbi + bw8 as usize), &mut emit);
                }
                if by8 + bh8 - 1 < end_y {
                    run.push(*rf.rp_proj.index(rbi + bw8 as usize - stride), &mut emit);
                }
            }
        }
        if run.weight != 0 {
            emit(&run);
        }
        globalmv_ctx
    }
}

#[test]
fn temporal_runs_match_individual_candidates() {
    let mut rt = RefmvsTile::default();
    rt.tile_col.end = 32;
    rt.tile_row.end = 32;
    let mut rf = RefMvsFrame::default();
    rf.pocdiff[..2].copy_from_slice(&[3, -2]);
    rf.rp_stride = 16;
    rf.use_ref_frame_mvs = 1;
    let mut header = Rav1dFrameHeader::default();
    header.use_ref_frame_mvs = 1;
    let cell = |mv: Mv, id| RefMvsTemporalBlock {
        mv: mv.into_unaligned(),
        r#ref: id,
    };
    let motion = Mv { y: -32, x: 8 };
    let a = cell(motion, 1);
    let b = cell(motion, 2);
    let z = cell(Mv::ZERO, 1);
    let invalid = cell(Mv::INVALID, 0);
    rf.rp_proj.resize(16 * 16, invalid);
    // Explicit scan order for (bx8, by8) = (2, 2), including the extension
    // points in bottom-left, bottom-right, right order and step-2 scans.
    for (bs, indices) in [
        (BlockSize::Bs4x4, &[34usize][..]),
        (BlockSize::Bs8x8, &[34, 49, 51, 35]),
        (BlockSize::Bs16x16, &[34, 35, 50, 51, 65, 68, 52]),
        (BlockSize::Bs64x16, &[34, 36, 38, 40, 50, 52, 54, 56]),
        (BlockSize::Bs16x64, &[34, 35, 66, 67, 98, 99, 130, 131]),
    ] {
        for pattern in [
            [a, a, a, b, z, z, invalid, a],
            [invalid, z, a, a, a, a, b, b],
        ] {
            for (&index, rb) in indices.iter().zip(pattern) {
                rf.rp_proj.get_mut()[index] = rb;
            }
            for refs in [[1, -1], [1, 2]] {
                let search = CandidateSearch {
                    rt: &rt,
                    rf: &rf,
                    frame_hdr: &header,
                    refs: refs.into(),
                    bs,
                    edge_flags: EdgeFlags::default(),
                    bx4: 4,
                    by4: 4,
                    top: None,
                    left: None,
                    gmv: [Mv::INVALID; 2],
                    tgmv: [Mv::ZERO; 2],
                };
                let dim = bs.dimensions();
                for initial in [0, 7, 8] {
                    let mut expected = [RefMvsCandidate::default(); 8];
                    let mut actual = expected;
                    let (mut n, mut m) = (initial, initial);
                    let mut expected_ctx = 1;
                    for (i, rb) in pattern[..indices.len()].iter().enumerate() {
                        let run = TemporalRun {
                            mv: rb.mv.into_aligned(),
                            den: rb.r#ref as i32,
                            weight: 2,
                        };
                        search.add_temporal_candidate(
                            &mut expected,
                            &mut n,
                            &run,
                            (i == 0).then_some(&mut expected_ctx),
                        );
                    }
                    let ctx =
                        search.scan_temporal(&mut actual, &mut m, dim[0] as i32, dim[1] as i32);
                    assert_eq!((m, ctx), (n, expected_ctx));
                    for (a, b) in actual.iter().zip(expected) {
                        assert!(a.mv == b.mv);
                        assert_eq!(a.weight, b.weight);
                    }
                }
            }
        }
    }
}

fn add_compound_extended_candidate(
    same: &mut [RefMvsCandidate],
    same_count: &mut [usize; 4],
    cand_b: RefMvsBlock,
    sign0: u8,
    sign1: u8,
    r#ref: RefMvsRefPair,
    sign_bias: &[u8; 7],
) {
    let (same, diff) = same.split_at_mut(2);
    let (same_count, diff_count) = same_count.split_at_mut(2);

    for n in 0..2 {
        let cand_ref = cand_b.r#ref.r#ref[n];

        if cand_ref <= 0 {
            break;
        }

        let sign_bias = sign_bias[cand_ref as usize - 1];
        let mut cand_mv = cand_b.mv.mv[n];
        if cand_ref == r#ref.r#ref[0] {
            if same_count[0] < 2 {
                same[same_count[0]].mv.mv[0] = cand_mv;
                same_count[0] += 1;
            }
            if diff_count[1] < 2 {
                if (sign1 ^ sign_bias) != 0 {
                    cand_mv = -cand_mv;
                }
                diff[diff_count[1]].mv.mv[1] = cand_mv;
                diff_count[1] += 1;
            }
        } else if cand_ref == r#ref.r#ref[1] {
            if same_count[1] < 2 {
                same[same_count[1]].mv.mv[1] = cand_mv;
                same_count[1] += 1;
            }
            if diff_count[0] < 2 {
                if (sign0 ^ sign_bias) != 0 {
                    cand_mv = -cand_mv;
                }
                diff[diff_count[0]].mv.mv[0] = cand_mv;
                diff_count[0] += 1;
            }
        } else {
            let i_cand_mv = -cand_mv;

            if diff_count[0] < 2 {
                diff[diff_count[0]].mv.mv[0] = if (sign0 ^ sign_bias) != 0 {
                    i_cand_mv
                } else {
                    cand_mv
                };
                diff_count[0] += 1;
            }

            if diff_count[1] < 2 {
                diff[diff_count[1]].mv.mv[1] = if (sign1 ^ sign_bias) != 0 {
                    i_cand_mv
                } else {
                    cand_mv
                };
                diff_count[1] += 1;
            }
        }
    }
}

fn add_single_extended_candidate(
    mvstack: &mut [RefMvsCandidate; 8],
    cnt: &mut usize,
    cand_b: RefMvsBlock,
    sign: u8,
    sign_bias: &[u8; 7],
) {
    for n in 0..2 {
        let cand_ref = cand_b.r#ref.r#ref[n];

        if cand_ref <= 0 {
            // we need to continue even if cand_ref == ref.ref[0], since
            // the candidate could have been added as a globalmv variant,
            // which changes the value
            // FIXME if scan_{row,col}() returned a mask for the nearest
            // edge, we could skip the appropriate ones here
            break;
        }

        let mut cand_mv = cand_b.mv.mv[n];
        if (sign ^ sign_bias[cand_ref as usize - 1]) != 0 {
            cand_mv = -cand_mv;
        }

        let last = *cnt;
        let mut broke_early = false;
        for cand in &mut mvstack[..last] {
            if cand_mv == cand.mv.mv[0] {
                broke_early = true;
                break;
            }
        }
        if !broke_early {
            mvstack[last].mv.mv[0] = cand_mv;
            mvstack[last].weight = 2; // "minimal"
            *cnt = last + 1;
        }
    }
}

struct CandidateSearch<'a> {
    rt: &'a RefmvsTile,
    rf: &'a RefMvsFrame,
    frame_hdr: &'a Rav1dFrameHeader,
    refs: RefMvsRefPair,
    bs: BlockSize,
    edge_flags: EdgeFlags,
    by4: i32,
    bx4: i32,
    top: Option<usize>,
    left: Option<&'a [usize]>,
    gmv: [Mv; 2],
    tgmv: [Mv; 2],
}

#[derive(Debug, PartialEq, Eq)]
struct SearchMatches {
    nearest_cnt: usize,
    nearest_match: i32,
    ref_match_count: i32,
    have_newmv: i32,
    globalmv_ctx: i32,
}

impl CandidateSearch<'_> {
    #[inline]
    fn find(&self, mvstack: &mut [RefMvsCandidate; 8], cnt: &mut usize) -> SearchMatches {
        match (self.refs.r#ref[1], self.bs) {
            (-1, BlockSize::Bs4x4) => self.collect::<1>(mvstack, cnt),
            (-1, BlockSize::Bs8x8) => self.collect::<2>(mvstack, cnt),
            _ => self.collect::<0>(mvstack, cnt),
        }
    }

    // SIDE is measured in 4x4 cells. Zero selects the general search.
    // Specialize just the scan: sorting, extended candidates and clipping
    // stay in one shared copy in rav1d_refmvs_find.
    #[inline(never)]
    fn collect<const SIDE: i32>(
        &self,
        mvstack: &mut [RefMvsCandidate; 8],
        out_count: &mut usize,
    ) -> SearchMatches {
        let Self {
            rt,
            rf,
            frame_hdr,
            refs,
            bs,
            edge_flags,
            by4,
            bx4,
            gmv,
            ..
        } = *self;
        let (bw4, bh4, r#ref) = if SIDE == 0 {
            let dim = bs.dimensions();
            (dim[0] as i32, dim[1] as i32, refs)
        } else {
            debug_assert!(SIDE == 1 || SIDE == 2);
            debug_assert_eq!(refs.r#ref[1], -1);
            (SIDE, SIDE, [refs.r#ref[0], -1].into())
        };
        let w4 = bw4.min(16).min(rt.tile_col.end - bx4);
        let h4 = bh4.min(16).min(rt.tile_row.end - by4);
        let mut count = 0;
        let cnt = &mut count;
        // top
        let mut have_newmv = 0;
        let mut have_col_mvs = 0;
        let mut have_row_mvs = 0;
        let max_rows;
        let n_rows;
        if let Some(b_top) = self.top {
            max_rows = cmp::min(by4 - rt.tile_row.start + 1 >> 1, 2 + (bh4 > 1) as i32) as u32;
            n_rows = scan_edge::<0>(
                mvstack,
                cnt,
                r#ref,
                &gmv,
                &rf.r,
                |x| b_top + x,
                bw4,
                w4,
                max_rows as i32,
                if bw4 >= 16 { 4 } else { 1 },
                NEAREST_BONUS,
                &mut have_newmv,
                &mut have_row_mvs,
            );
        } else {
            max_rows = 0;
            n_rows = !0;
        }

        // left
        let max_cols;
        let n_cols;
        if let Some(b_left) = self.left {
            max_cols = cmp::min(bx4 - rt.tile_col.start + 1 >> 1, 2 + (bw4 > 1) as i32) as u32;
            n_cols = scan_edge::<1>(
                mvstack,
                cnt,
                r#ref,
                &gmv,
                &rf.r,
                |y| b_left[y] + (bx4 - 1) as usize,
                bh4,
                h4,
                max_cols as i32,
                if bh4 >= 16 { 4 } else { 1 },
                NEAREST_BONUS,
                &mut have_newmv,
                &mut have_col_mvs,
            );
        } else {
            max_cols = 0;
            n_cols = !0;
        }

        // top/right
        if let Some(b_top) = self.top.filter(|_| {
            edge_flags.contains(EdgeFlags::I444_TOP_HAS_RIGHT)
                && cmp::max(bw4, bh4) <= 16
                && bw4 + bx4 < rt.tile_col.end
        }) {
            add_spatial_candidate(
                mvstack,
                cnt,
                4,
                NEAREST_BONUS,
                &rf.r.index(b_top + bw4 as usize),
                r#ref,
                &gmv,
                &mut have_newmv,
                &mut have_row_mvs,
            );
        }

        let nearest_match = have_col_mvs + have_row_mvs;
        let nearest_cnt = *cnt;

        let globalmv_ctx = if rf.use_ref_frame_mvs != 0 {
            self.scan_temporal(mvstack, cnt, bw4, bh4)
        } else {
            frame_hdr.use_ref_frame_mvs as i32
        };
        assert!(*cnt <= 8);

        // top/left (which, confusingly, is part of "secondary" references)
        let mut have_dummy_newmv_match = 0;
        if let (Some(b_top), Some(_)) = (self.top, self.left) {
            add_spatial_candidate(
                mvstack,
                cnt,
                4,
                0,
                &rf.r.index(b_top - 1),
                r#ref,
                &gmv,
                &mut have_dummy_newmv_match,
                &mut have_row_mvs,
            );
        }

        // "secondary" (non-direct neighbour) top & left edges
        // what is different about secondary is that everything is now in 8x8 resolution
        let mut n_rows = n_rows;
        let mut n_cols = n_cols;
        // Both max_rows and max_cols are at most two for a 4x4 block.
        let last = if SIDE == 1 { 2 } else { 3 };
        for n in 2..=last {
            if n > n_rows && n <= max_rows {
                let ri =
                    rt.r[(((by4 & 31) - 2 * n as i32 + 1 | 1) + 5) as usize] + (bx4 as usize | 1);
                n_rows += scan_edge::<0>(
                    mvstack,
                    cnt,
                    r#ref,
                    &gmv,
                    &rf.r,
                    |x| ri + x,
                    bw4,
                    w4,
                    (1 + max_rows - n) as _,
                    if bw4 >= 16 { 4 } else { 2 },
                    0,
                    &mut have_dummy_newmv_match,
                    &mut have_row_mvs,
                );
            }
            if n > n_cols && n <= max_cols {
                let rows = &rt.r[(by4 as usize & 31 | 1) + 5..];
                let col = (bx4 - n as i32 * 2 + 1 | 1) as usize;
                n_cols += scan_edge::<1>(
                    mvstack,
                    cnt,
                    r#ref,
                    &gmv,
                    &rf.r,
                    |y| rows[y] + col,
                    bh4,
                    h4,
                    (1 + max_cols - n) as _,
                    if bh4 >= 16 { 4 } else { 2 },
                    0,
                    &mut have_dummy_newmv_match,
                    &mut have_col_mvs,
                );
            }
        }
        assert!(*cnt <= 8);

        *out_count = *cnt;
        let ref_match_count = have_col_mvs + have_row_mvs;

        SearchMatches {
            nearest_cnt,
            nearest_match,
            ref_match_count,
            have_newmv,
            globalmv_ctx,
        }
    }
}

#[test]
fn small_single_reference_scans_match_generic() {
    let mut rt = RefmvsTile::default();
    rt.tile_col.end = 16;
    rt.tile_row.end = 16;
    for (i, offset) in rt.r.iter_mut().enumerate() {
        *offset = i * 16;
    }
    let mut rf = RefMvsFrame::default();
    rf.r.resize(
        rt.r.len() * 16,
        RefMvsBlock {
            bs: BlockSize::Bs4x4,
            mv: RefMvsMvPair::default(),
            r#ref: [1, -1].into(),
            mf: 0,
        },
    );
    rf.rp_stride = 8;
    rf.rp_proj.resize(
        8 * 8,
        RefMvsTemporalBlock {
            mv: Mv::ZERO.into_unaligned(),
            r#ref: 1,
        },
    );
    // Keep the header flag independent of the actual temporal search.
    let mut header = Rav1dFrameHeader::default();
    header.use_ref_frame_mvs = 1;
    for temporal in [0, 1] {
        rf.use_ref_frame_mvs = temporal;
        for neighbor in [BlockSize::Bs4x4, BlockSize::Bs8x16, BlockSize::Bs16x8] {
            for (i, cell) in rf.r.get_mut().iter_mut().enumerate() {
                cell.bs = neighbor;
                cell.mv.mv[0].x = (i % 5) as i16;
                cell.mf = (i % 3) as u8;
            }
            for bs in [BlockSize::Bs4x4, BlockSize::Bs8x8] {
                for (bx4, by4) in [(0, 0), (0, 6), (6, 0), (6, 6), (14, 14), (15, 15)] {
                    let search = CandidateSearch {
                        rt: &rt,
                        rf: &rf,
                        frame_hdr: &header,
                        refs: [1, -1].into(),
                        bs,
                        edge_flags: EdgeFlags::I444_TOP_HAS_RIGHT,
                        bx4,
                        by4,
                        top: (by4 > 0).then(|| rt.r[by4 as usize + 4] + bx4 as usize),
                        left: (bx4 > 0).then(|| &rt.r[by4 as usize + 5..]),
                        gmv: [Mv::INVALID; 2],
                        tgmv: [Mv::ZERO; 2],
                    };
                    let mut expected = [RefMvsCandidate::default(); 8];
                    let mut actual = expected;
                    let (mut n, mut m) = (0, 0);
                    let generic = search.collect::<0>(&mut expected, &mut n);
                    let specialized = search.find(&mut actual, &mut m);
                    assert_eq!(generic, specialized);
                    assert_eq!(n, m);
                    for (a, b) in actual.iter().zip(expected) {
                        assert!(a.mv == b.mv);
                        assert_eq!(a.weight, b.weight);
                    }
                }
            }
        }
    }
}

/// refmvs_frame allocates memory for one sbrow (32 blocks high, whole frame
/// wide) of 4x4-resolution refmvs_block entries for spatial MV referencing.
/// mvrefs_tile[] keeps a list of 35 (32 + 3 above) pointers into this memory,
/// and each sbrow, the bottom entries (y=27/29/31) are exchanged with the top
/// (-5/-3/-1) pointers by calling dav1d_refmvs_tile_sbrow_init() at the start
/// of each tile/sbrow.
///
/// For temporal MV referencing, we call dav1d_refmvs_save_tmvs() at the end of
/// each tile/sbrow (when tile column threading is enabled), or at the start of
/// each interleaved sbrow (i.e. once for all tile columns together, when tile
/// column threading is disabled). This will copy the 4x4-resolution spatial MVs
/// into 8x8-resolution refmvs_temporal_block structures. Then, for subsequent
/// frames, at the start of each tile/sbrow (when tile column threading is
/// enabled) or at the start of each interleaved sbrow (when tile column
/// threading is disabled), we call load_tmvs(), which will project the MVs to
/// their respective position in the current frame.
pub(crate) fn rav1d_refmvs_find(
    rt: &RefmvsTile,
    rf: &RefMvsFrame,
    mvstack: &mut [RefMvsCandidate; 8],
    cnt: &mut usize,
    ctx: &mut i32,
    r#ref: RefMvsRefPair,
    bs: BlockSize,
    edge_flags: EdgeFlags,
    by4: i32,
    bx4: i32,
    frame_hdr: &Rav1dFrameHeader,
) {
    let b_dim = bs.dimensions();
    let bw4 = b_dim[0] as i32;
    let w4 = cmp::min(cmp::min(bw4, 16), rt.tile_col.end - bx4);
    let bh4 = b_dim[1] as i32;
    let h4 = cmp::min(cmp::min(bh4, 16), rt.tile_row.end - by4);
    let mut gmv = [Mv::INVALID, Mv::ZERO];
    let mut tgmv = [Mv::ZERO; 2];

    assert!(
        r#ref.r#ref[0] >= 0 && r#ref.r#ref[0] <= 8 && r#ref.r#ref[1] >= -1 && r#ref.r#ref[1] <= 8
    );
    for n in 0..2 {
        let id = r#ref.r#ref[n];
        if id <= 0 {
            continue;
        }
        let params = &frame_hdr.gmv[id as usize - 1];
        gmv[n] = Mv::INVALID;
        // Identity is common. Avoid calling the affine projection helper for it.
        if params.r#type != Rav1dWarpedMotionType::Identity {
            tgmv[n] = get_gmv_2d(params, bx4, by4, bw4, bh4, frame_hdr);
            if params.r#type > Rav1dWarpedMotionType::Translation {
                gmv[n] = tgmv[n];
            }
        }
    }

    let top = (by4 > rt.tile_row.start).then(|| rt.r[(by4 as usize & 31) + 4] + bx4 as usize);
    let left = (bx4 > rt.tile_col.start).then(|| &rt.r[(by4 as usize & 31) + 5..]);
    let search = CandidateSearch {
        rt,
        rf,
        frame_hdr,
        refs: r#ref,
        bs,
        edge_flags,
        by4,
        bx4,
        top,
        left,
        gmv,
        tgmv,
    };
    let SearchMatches {
        nearest_cnt,
        nearest_match,
        ref_match_count,
        have_newmv,
        globalmv_ctx,
    } = search.find(mvstack, cnt);

    // context build-up
    let (refmv_ctx, newmv_ctx) = match nearest_match {
        0 => (cmp::min(2, ref_match_count), (ref_match_count > 0) as i32),
        1 => (cmp::min(ref_match_count * 3, 4), 3 - have_newmv),
        2 => (5, 5 - have_newmv),
        _ => (0, 0),
    };

    sort_candidates(&mut mvstack[..nearest_cnt]);
    sort_candidates(&mut mvstack[nearest_cnt..*cnt]);

    if r#ref.r#ref[1] > 0 {
        if *cnt < 2 {
            let sign0 = rf.sign_bias[r#ref.r#ref[0] as usize - 1];
            let sign1 = rf.sign_bias[r#ref.r#ref[1] as usize - 1];
            let sz4 = cmp::min(w4, h4);
            let cur_cnt = *cnt;
            let same = &mut mvstack[cur_cnt..];
            let mut same_count = [0; 4];

            // non-self references in top
            if let Some(b_top) = top {
                let mut x = 0;
                while x < sz4 {
                    let cand_b = *rf.r.index(b_top + x as usize);
                    add_compound_extended_candidate(
                        same,
                        &mut same_count,
                        cand_b,
                        sign0,
                        sign1,
                        r#ref,
                        &rf.sign_bias,
                    );
                    x += cand_b.bs.dimensions()[0] as i32;
                }
            }

            // non-self references in left
            if let Some(b_left) = left {
                let mut y = 0;
                while y < sz4 {
                    let cand_b = *rf.r.index(b_left[y as usize] + bx4 as usize - 1);
                    add_compound_extended_candidate(
                        same,
                        &mut same_count,
                        cand_b,
                        sign0,
                        sign1,
                        r#ref,
                        &rf.sign_bias,
                    );
                    y += cand_b.bs.dimensions()[1] as i32;
                }
            }

            // Below, `same` will only be accessed by `m`, which is `< 2`,
            // so this `same.split_at_mut(2).0` won't be accessed out of bounds.
            let (same, diff) = same.split_at_mut(2);
            let diff = &diff[..]; // not &mut
            let diff_count = &same_count[2..];

            // merge together
            for n in 0..2 {
                let mut m = same_count[n];

                if m >= 2 {
                    continue;
                }

                let l = diff_count[n];
                if l != 0 {
                    same[m].mv.mv[n] = diff[0].mv.mv[n];
                    m += 1;
                    if m == 2 {
                        continue;
                    }
                    if l == 2 {
                        same[1].mv.mv[n] = diff[1].mv.mv[n];
                        continue;
                    }
                }
                for cand in &mut same[m..2] {
                    cand.mv.mv[n] = tgmv[n];
                }
            }

            // if the first extended was the same as the non-extended one,
            // then replace it with the second extended one
            let n = *cnt;
            let same = &mvstack[cur_cnt..]; // need to reborrow to get a &, not &mut
            if n == 1 && mvstack[0].mv == same[0].mv {
                mvstack[1].mv = mvstack[2].mv;
            }
            for cand in &mut mvstack[n..2] {
                cand.weight = 2;
            }
            *cnt = 2;
        }

        // clamping
        let left = -(bx4 + bw4 + 4) * 4 * 8;
        let right = (rf.iw4 - bx4 + 4) * 4 * 8;
        let top = -(by4 + bh4 + 4) * 4 * 8;
        let bottom = (rf.ih4 - by4 + 4) * 4 * 8;

        let n_refmvs = *cnt;

        for cand in &mut mvstack[..n_refmvs] {
            let mv = &mut cand.mv.mv;
            mv[0].x = iclip(mv[0].x as i32, left, right) as i16;
            mv[0].y = iclip(mv[0].y as i32, top, bottom) as i16;
            mv[1].x = iclip(mv[1].x as i32, left, right) as i16;
            mv[1].y = iclip(mv[1].y as i32, top, bottom) as i16;
        }

        *ctx = match refmv_ctx >> 1 {
            0 => cmp::min(newmv_ctx, 1),
            1 => 1 + cmp::min(newmv_ctx, 3),
            2 => iclip(3 + newmv_ctx, 4, 7),
            _ => *ctx,
        };

        return;
    } else if *cnt < 2 && r#ref.r#ref[0] > 0 {
        let sign = rf.sign_bias[r#ref.r#ref[0] as usize - 1];
        let sz4 = cmp::min(w4, h4);

        // non-self references in top
        if let Some(b_top) = top {
            let mut x = 0;
            while x < sz4 && *cnt < 2 {
                let cand_b = *rf.r.index(b_top + x as usize);
                add_single_extended_candidate(mvstack, cnt, cand_b, sign, &rf.sign_bias);
                x += cand_b.bs.dimensions()[0] as i32;
            }
        }

        // non-self references in left
        if let Some(b_left) = left {
            let mut y = 0;
            while y < sz4 && *cnt < 2 {
                let cand_b = *rf.r.index(b_left[y as usize] + bx4 as usize - 1);
                add_single_extended_candidate(mvstack, cnt, cand_b, sign, &rf.sign_bias);
                y += cand_b.bs.dimensions()[1] as i32;
            }
        }
    }
    assert!(*cnt <= 8);

    // clamping
    let n_refmvs = *cnt;
    if n_refmvs != 0 {
        let left = -(bx4 + bw4 + 4) * 4 * 8;
        let right = (rf.iw4 - bx4 + 4) * 4 * 8;
        let top = -(by4 + bh4 + 4) * 4 * 8;
        let bottom = (rf.ih4 - by4 + 4) * 4 * 8;

        for cand in &mut mvstack[..n_refmvs] {
            let mv = &mut cand.mv.mv;
            mv[0].x = iclip(mv[0].x as i32, left, right) as i16;
            mv[0].y = iclip(mv[0].y as i32, top, bottom) as i16;
        }
    }

    // Need to use `min` so we don't get a backwards range,
    // which will fail on slicing.
    for cand in &mut mvstack[cmp::min(*cnt, 2)..2] {
        cand.mv.mv[0] = tgmv[0];
    }

    *ctx = refmv_ctx << 4 | globalmv_ctx << 3 | newmv_ctx;
}

pub(crate) fn rav1d_refmvs_tile_sbrow_init(
    rf: &RefMvsFrame,
    tile_col_start4: i32,
    tile_col_end4: i32,
    tile_row_start4: i32,
    tile_row_end4: i32,
    sby: i32,
    mut tile_row_idx: i32,
    pass: i32,
) -> RefmvsTile {
    if rf.n_tile_threads == 1 {
        tile_row_idx = 0;
    }
    let rp_stride = rf.rp_stride as usize;
    let r_stride = rp_stride * 2;
    let rp_proj = 16 * rp_stride * tile_row_idx as usize;
    let pass_off = if rf.n_frame_threads > 1 && pass == 2 {
        35 * 2 * rf.n_blocks as usize
    } else {
        0
    };
    let mut r = 35 * r_stride * tile_row_idx as usize + pass_off;
    let sbsz = rf.sbsz;
    let off = sbsz * sby & 16;
    let invalid_r = usize::MAX;
    let mut rr = [invalid_r; 37];
    // SAFETY: All of the valid `r`s that are set are unique, as we add `rf.r_stride` every time.
    for i in 0..sbsz {
        rr[(off + 5 + i) as usize] = r;
        r += r_stride;
    }
    rr[(off + 0) as usize] = r;
    r += r_stride;
    rr[(off + 1) as usize] = invalid_r;
    rr[(off + 2) as usize] = r;
    r += r_stride;
    rr[(off + 3) as usize] = invalid_r;
    rr[(off + 4) as usize] = r;
    if sby & 1 != 0 {
        for i in [0, 2, 4] {
            // SAFETY: Swapping doesn't affect uniqueness.
            rr.swap((off + i) as usize, (off + sbsz + i) as usize);
        }
    }

    RefmvsTile {
        r: rr,
        rp_proj,
        tile_col: RefmvsTileRange {
            start: tile_col_start4,
            end: cmp::min(tile_col_end4, rf.iw4),
        },
        tile_row: RefmvsTileRange {
            start: tile_row_start4,
            end: cmp::min(tile_row_end4, rf.ih4),
        },
    }
}

/// # Safety
///
/// Must be called by [`load_tmvs::Fn::call`].
#[deny(unsafe_op_in_unsafe_fn)]
unsafe extern "C" fn load_tmvs_c(
    rf: &AsmRefMvsFrame,
    tile_row_idx: i32,
    col_start8: i32,
    col_end8: i32,
    row_start8: i32,
    row_end8: i32,
    rp_proj: *const FFISafe<DisjointMut<AlignedVec64<RefMvsTemporalBlock>>>,
    rp_ref: *const FFISafe<[Option<DisjointMutArcSlice<RefMvsTemporalBlock>>; 7]>,
) {
    // SAFETY: Was passed as `FFISafe::new(_)` in `load_tmvs::Fn::call`.
    let rp_proj = unsafe { FFISafe::get(rp_proj) };
    // SAFETY: Was passed as `FFISafe::new(_)` in `load_tmvs::Fn::call`.
    let rp_ref = unsafe { FFISafe::get(rp_ref) };
    load_tmvs_rust(
        rf,
        tile_row_idx,
        col_start8,
        col_end8,
        row_start8,
        row_end8,
        rp_proj,
        rp_ref,
    )
}

fn load_tmvs_rust(
    rf: &AsmRefMvsFrame,
    mut tile_row_idx: i32,
    col_start8: i32,
    col_end8: i32,
    row_start8: i32,
    mut row_end8: i32,
    rp_proj: &DisjointMut<AlignedVec64<RefMvsTemporalBlock>>,
    rp_ref: &[Option<DisjointMutArcSlice<RefMvsTemporalBlock>>; 7],
) {
    if rf.n_tile_threads == 1 {
        tile_row_idx = 0;
    }
    assert!(row_start8 >= 0);
    assert!((row_end8 - row_start8) as u32 <= 16);
    row_end8 = cmp::min(row_end8, rf.ih8);
    let col_start8i = cmp::max(col_start8 - 8, 0);
    let col_end8i = cmp::min(col_end8 + 8, rf.iw8);
    let stride = rf.rp_stride as usize;
    let rp_proj_offset = 16 * stride * tile_row_idx as usize;
    for y in row_start8..row_end8 {
        let offset = rp_proj_offset + (y & 15) as usize * stride;
        for rp_proj in
            &mut *rp_proj.index_mut(offset + col_start8 as usize..offset + col_end8 as usize)
        {
            rp_proj.mv = Mv::INVALID.into_unaligned();
        }
    }
    for n in 0..rf.n_mfmvs {
        let ref2cur = rf.mfmv_ref2cur[n as usize];
        if ref2cur == i32::MIN {
            continue;
        }
        let r#ref = rf.mfmv_ref[n as usize];
        let ref_sign = r#ref as i32 - 4;
        let r = &*rp_ref[r#ref as usize].as_ref().unwrap().inner;
        for y in row_start8..row_end8 {
            let y_sb_align = y & !7;
            let y_proj_start = cmp::max(y_sb_align, row_start8);
            let y_proj_end = cmp::min(y_sb_align + 8, row_end8);
            let mut x = col_start8i;
            while x < col_end8i {
                let mut rbi = y as usize * stride + x as usize;
                let mut rb = *r.index(rbi);
                if rb.r#ref == 0 {
                    x += 1;
                    continue;
                }
                let ref2ref = rf.mfmv_ref2ref[n as usize][(rb.r#ref - 1) as usize];
                if ref2ref == 0 {
                    x += 1;
                    continue;
                }
                let offset = mv_projection(rb.mv.into_aligned(), ref2cur, ref2ref);
                let mut pos_x =
                    x + apply_sign((offset.x as i32).abs() >> 6, offset.x as i32 ^ ref_sign);
                let pos_y =
                    y + apply_sign((offset.y as i32).abs() >> 6, offset.y as i32 ^ ref_sign);
                if pos_y >= y_proj_start && pos_y < y_proj_end {
                    let pos = (pos_y & 15) as usize * stride;
                    loop {
                        let x_sb_align = x & !7;
                        if pos_x >= cmp::max(x_sb_align - 8, col_start8)
                            && pos_x < cmp::min(x_sb_align + 16, col_end8)
                        {
                            *rp_proj.index_mut(
                                rp_proj_offset + (pos as isize + pos_x as isize) as usize,
                            ) = RefMvsTemporalBlock {
                                mv: rb.mv,
                                r#ref: ref2ref as i8,
                            };
                        }
                        x += 1;
                        if x >= col_end8i {
                            break;
                        }
                        let prev_rb = rb;
                        rbi += 1;
                        rb = *r.index(rbi);
                        if rb != prev_rb {
                            break;
                        }
                        pos_x += 1;
                    }
                } else {
                    loop {
                        x += 1;
                        if x >= col_end8i {
                            break;
                        }
                        let prev_rb = rb;
                        rbi += 1;
                        rb = *r.index(rbi);
                        if rb != prev_rb {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// # Safety
///
/// Must be called by [`save_tmvs::Fn::call`].
#[deny(unsafe_op_in_unsafe_fn)]
unsafe extern "C" fn save_tmvs_c(
    _rp: *mut RefMvsTemporalBlock,
    stride: isize,
    _rr: &[*const RefMvsBlock; 31],
    ref_sign: &[u8; 7],
    col_end8: i32,
    row_end8: i32,
    col_start8: i32,
    row_start8: i32,
    r: *const FFISafe<DisjointMut<AlignedVec64<RefMvsBlock>>>,
    ri: &[usize; 31],
    rp: *const FFISafe<DisjointMutArcSlice<RefMvsTemporalBlock>>,
) {
    let stride = stride as usize;
    let [col_end8, row_end8, col_start8, row_start8] =
        [col_end8, row_end8, col_start8, row_start8].map(|it| it as usize);
    // SAFETY: Was passed as `FFISafe::new(_)` in `save_tmvs::Fn::call`.
    let r = unsafe { FFISafe::get(r) };
    // SAFETY: Was passed as `FFISafe::new(_)` in `save_tmvs::Fn::call`.
    let rp = unsafe { FFISafe::get(rp) };
    let rp = &*rp.inner;
    save_tmvs_rust(
        stride, ref_sign, col_end8, row_end8, col_start8, row_start8, r, ri, rp,
    )
}

fn save_tmvs_rust(
    stride: usize,
    ref_sign: &[u8; 7],
    col_end8: usize,
    row_end8: usize,
    col_start8: usize,
    row_start8: usize,
    r: &DisjointMut<AlignedVec64<RefMvsBlock>>,
    ri: &[usize; 31],
    rp: &DisjointMutSlice<RefMvsTemporalBlock>,
) {
    for y in row_start8..row_end8 {
        let b = ri[(y & 15) * 2];
        let mut x = col_start8;
        while x < col_end8 {
            let cand_b = *r.index(b + x * 2 + 1);
            let bw8 = cand_b.bs.dimensions()[0] + 1 >> 1;
            let block = |i: usize| {
                let mv = cand_b.mv.mv[i];
                let r#ref = cand_b.r#ref.r#ref[i];
                if r#ref > 0 && ref_sign[r#ref as usize - 1] != 0 && mv.y.abs() | mv.x.abs() < 4096
                {
                    Some(RefMvsTemporalBlock {
                        mv: mv.into_unaligned(),
                        r#ref,
                    })
                } else {
                    None
                }
            };
            let block = block(1).or_else(|| block(0)).unwrap_or_default();
            let offset = y * stride + x;
            rp.index_mut(offset..offset + bw8 as usize).fill(block);
            x += bw8 as usize;
        }
    }
}

pub(crate) fn rav1d_refmvs_init_frame(
    rf: &mut RefMvsFrame,
    seq_hdr: &Rav1dSequenceHeader,
    frm_hdr: &Rav1dFrameHeader,
    ref_poc: &[u32; 7],
    ref_ref_poc: &[[u32; 7]; 7],
    rp_ref: &[Option<DisjointMutArcSlice<RefMvsTemporalBlock>>; 7],
    n_tile_threads: u32,
    n_frame_threads: u32,
) -> Rav1dResult {
    let rp_stride = ((frm_hdr.size.width[0] + 127 & !127) >> 3) as u32;
    let n_tile_rows = if n_tile_threads > 1 {
        frm_hdr.tiling.rows as u32
    } else {
        1
    };
    let n_blocks = rp_stride * n_tile_rows;

    rf.sbsz = 16 << seq_hdr.sb128;
    rf.iw8 = frm_hdr.size.width[0] + 7 >> 3;
    rf.ih8 = frm_hdr.size.height + 7 >> 3;
    rf.iw4 = rf.iw8 << 1;
    rf.ih4 = rf.ih8 << 1;
    rf.rp_stride = rp_stride;
    rf.n_tile_threads = n_tile_threads;
    rf.n_frame_threads = n_frame_threads;

    if n_blocks != rf.n_blocks {
        // `mem::size_of::<RefMvsBlock>() == 12`,
        // but it's accessed using 16-byte unaligned loads in save_tmvs() asm,
        // so add `R_PAD` elements to avoid buffer overreads.
        let r_sz = 35 * 2 * n_blocks as usize * (1 + (n_frame_threads > 1) as usize) + R_PAD;
        let rp_proj_sz = 16 * n_blocks as usize;
        // TODO fallible allocation
        rf.r.resize(r_sz, FromZeroes::new_zeroed());
        rf.rp_proj.resize(rp_proj_sz, Default::default());
        rf.n_blocks = n_blocks;
    }

    let poc = frm_hdr.frame_offset as u32;
    for i in 0..7 {
        let poc_diff = get_poc_diff(seq_hdr.order_hint_n_bits, ref_poc[i] as i32, poc as i32);
        rf.sign_bias[i] = (poc_diff > 0) as u8;
        rf.mfmv_sign[i] = (poc_diff < 0) as u8;
        rf.pocdiff[i] = iclip(
            get_poc_diff(seq_hdr.order_hint_n_bits, poc as i32, ref_poc[i] as i32),
            -31,
            31,
        ) as i8;
    }

    // temporal MV setup
    rf.n_mfmvs = 0;
    if frm_hdr.use_ref_frame_mvs != 0 && seq_hdr.order_hint_n_bits != 0 {
        let mut total = 2;
        if rp_ref[0].is_some() && ref_ref_poc[0][6] != ref_poc[3] {
            rf.mfmv_ref[rf.n_mfmvs as usize] = 0; // last
            rf.n_mfmvs += 1;
            total = 3;
        }
        if rp_ref[4].is_some()
            && get_poc_diff(
                seq_hdr.order_hint_n_bits,
                ref_poc[4] as i32,
                frm_hdr.frame_offset as i32,
            ) > 0
        {
            rf.mfmv_ref[rf.n_mfmvs as usize] = 4; // bwd
            rf.n_mfmvs += 1;
        }
        if rp_ref[5].is_some()
            && get_poc_diff(
                seq_hdr.order_hint_n_bits,
                ref_poc[5] as i32,
                frm_hdr.frame_offset as i32,
            ) > 0
        {
            rf.mfmv_ref[rf.n_mfmvs as usize] = 5; // altref2
            rf.n_mfmvs += 1;
        }
        if rf.n_mfmvs < total
            && rp_ref[6].is_some()
            && get_poc_diff(
                seq_hdr.order_hint_n_bits,
                ref_poc[6] as i32,
                frm_hdr.frame_offset as i32,
            ) > 0
        {
            rf.mfmv_ref[rf.n_mfmvs as usize] = 6; // altref
            rf.n_mfmvs += 1;
        }
        if rf.n_mfmvs < total && rp_ref[1].is_some() {
            rf.mfmv_ref[rf.n_mfmvs as usize] = 1; // last2
            rf.n_mfmvs += 1;
        }

        for n in 0..rf.n_mfmvs as usize {
            let rpoc = ref_poc[rf.mfmv_ref[n] as usize];
            let diff1 = get_poc_diff(
                seq_hdr.order_hint_n_bits,
                rpoc as i32,
                frm_hdr.frame_offset as i32,
            );
            if diff1.abs() > 31 {
                rf.mfmv_ref2cur[n] = i32::MIN;
            } else {
                rf.mfmv_ref2cur[n] = if rf.mfmv_ref[n] < 4 { -diff1 } else { diff1 };
                for m in 0..7 {
                    let rrpoc = ref_ref_poc[rf.mfmv_ref[n] as usize][m];
                    let diff2 = get_poc_diff(seq_hdr.order_hint_n_bits, rpoc as i32, rrpoc as i32);
                    // unsigned comparison also catches the < 0 case
                    rf.mfmv_ref2ref[n][m] = if diff2 as u32 > 31 { 0 } else { diff2 };
                }
            }
        }
    }
    rf.use_ref_frame_mvs = (rf.n_mfmvs > 0) as i32;

    Ok(())
}

/// # Safety
///
/// Must be called by [`splat_mv::Fn::call`].
#[deny(unsafe_op_in_unsafe_fn)]
unsafe extern "C" fn splat_mv_c(
    rr: *mut *mut RefMvsBlock,
    rmv: &Align16<RefMvsBlock>,
    bx4: i32,
    bw4: i32,
    bh4: i32,
) {
    let [bx4, bw4, bh4] = [bx4, bw4, bh4].map(|it| it as usize);
    // SAFETY: Length sliced in `splat_mv::Fn::call`.
    let rr = unsafe { slice::from_raw_parts_mut(rr, bh4) };
    let rr = rr.into_iter().map(|&mut r| {
        // SAFETY: `r` is from `rf.r.index_mut((ri + bx4.., ..bw4)).as_mut_ptr().sub(bx4)` in `splat_mv::Fn::call`.
        unsafe { slice::from_raw_parts_mut(r.add(bx4), bw4) }
    });
    splat_mv_rust(rr, rmv)
}

fn splat_mv_rust<'a>(rr: impl Iterator<Item = &'a mut [RefMvsBlock]>, rmv: &Align16<RefMvsBlock>) {
    let rmv = rmv.0;
    for r in rr {
        r.fill_with(|| rmv)
    }
}

impl Rav1dRefmvsDSPContext {
    pub const fn default() -> Self {
        Self {
            load_tmvs: load_tmvs::Fn::new(load_tmvs_c),
            save_tmvs: save_tmvs::Fn::new(save_tmvs_c),
            splat_mv: splat_mv::Fn::new(splat_mv_c),
        }
    }

    #[cfg(all(feature = "asm", any(target_arch = "x86", target_arch = "x86_64")))]
    #[inline(always)]
    const fn init_x86(mut self, flags: CpuFlags) -> Self {
        if !flags.contains(CpuFlags::SSE2) {
            return self;
        }

        self.splat_mv = splat_mv::decl_fn!(fn dav1d_splat_mv_sse2);

        if !flags.contains(CpuFlags::SSSE3) {
            return self;
        }

        self.save_tmvs = save_tmvs::decl_fn!(fn dav1d_save_tmvs_ssse3);

        if !flags.contains(CpuFlags::SSE41) {
            return self;
        }

        #[cfg(target_arch = "x86_64")]
        {
            self.load_tmvs = load_tmvs::decl_fn!(fn dav1d_load_tmvs_sse4);

            if !flags.contains(CpuFlags::AVX2) {
                return self;
            }

            self.save_tmvs = save_tmvs::decl_fn!(fn dav1d_save_tmvs_avx2);
            self.splat_mv = splat_mv::decl_fn!(fn dav1d_splat_mv_avx2);

            if !flags.contains(CpuFlags::AVX512ICL) {
                return self;
            }

            self.save_tmvs = save_tmvs::decl_fn!(fn dav1d_save_tmvs_avx512icl);
            self.splat_mv = splat_mv::decl_fn!(fn dav1d_splat_mv_avx512icl);
        }

        self
    }

    #[cfg(all(feature = "asm", any(target_arch = "arm", target_arch = "aarch64")))]
    #[inline(always)]
    const fn init_arm(mut self, flags: CpuFlags) -> Self {
        if !flags.contains(CpuFlags::NEON) {
            return self;
        }

        #[cfg(target_arch = "aarch64")]
        {
            self.load_tmvs = load_tmvs::decl_fn!(fn dav1d_load_tmvs_neon);
        }

        self.save_tmvs = save_tmvs::decl_fn!(fn dav1d_save_tmvs_neon);
        self.splat_mv = splat_mv::decl_fn!(fn dav1d_splat_mv_neon);

        self
    }

    #[inline(always)]
    const fn init(self, flags: CpuFlags) -> Self {
        #[cfg(feature = "asm")]
        {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            {
                return self.init_x86(flags);
            }
            #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
            {
                return self.init_arm(flags);
            }
        }

        #[allow(unreachable_code)] // Reachable on some #[cfg]s.
        {
            let _ = flags;
            self
        }
    }

    pub const fn new(flags: CpuFlags) -> Self {
        Self::default().init(flags)
    }
}

impl Default for Rav1dRefmvsDSPContext {
    fn default() -> Self {
        Self::default()
    }
}
