//! Live Rust replacement for `src/col/f2/cube/join.c`.
//!
//! Streaming per-key join (`sift_join_key_stream`, `sift_join_rec_copy_stream`),
//! L1 node coalescing, ref rewriting, ring merge, and month-map re-indexing.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    SIFT_L1_ALL_PURE, SIFT_L1_CELL_REL, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_L1_HAS_IMPURE,
    SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS,
    SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF,
    SIFT_L2_SINGLE_L1, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_TOPK_CAP,
    SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY,
    SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_WIDE, SiftJoinSrcC, SiftKeyExclC, SiftKeyNodeRecC,
    SiftKeyRecC, SiftMonthMapAccC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranRefC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeMonthCellC,
    SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeNewestC, SiftScopeSectionC, SiftScopeShapeC,
    SiftScopeYearTableC, SiftTopKHeapC, StringInfoDataC, sift_f2a_bytes_read,
    sift_f2a_join_call_ref_fn, sift_f2a_phase_visit_join, sift_f2a_scope_node_at,
    sift_f2a_spec_join_full_info, sift_f2a_src_map_gidx,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge,
    sift_rs_f2a_smonth_merge_cube, sift_scube_free, sift_smonth_free, sift_smonth_init,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_read_ext;
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_read, sift_rs_f2a_sday_merge,
    sift_rs_f2a_smonth_from_days, sift_rs_f2a_syear_from_months, sift_sday_free, sift_sday_init,
};
use crate::f2a_cube_ffi::emit::{
    shift_u32_checked, sift_block_end, sift_rs_f2a_l2_block_ex, sift_rs_f2a_put_refs,
    sift_scope_months_cover,
};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, key_excl_free, sift_emit_stream_opt, sift_key_rec_free,
    sift_rs_f2a_emit_stream_key_begin, sift_rs_f2a_emit_stream_key_finish,
    sift_rs_f2a_emit_stream_l1_node,
};
use crate::f2a_cube_ffi::heap::{sift_topk_offer_excl, sift_topk_release};
use crate::f2a_cube_ffi::join_coal::{
    sift_join_bloom_pair_candidate, sift_join_coalescible_pair, sift_join_coalescible_state,
    sift_rs_f2a_join_bloom_nodes_fit, sift_rs_f2a_join_bloom_union_fits,
    sift_rs_f2a_join_coal_fold_members, sift_rs_f2a_join_merge_l2_sources,
    sift_rs_f2a_l1_encode_full,
};
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_refs, sift_rs_f2a_scope_root_ordinal,
};
use crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_ring_excl_mask_ord;
use crate::f2a_cube_ffi::part_contrib::sift_rs_f2a_scope_node_part_id;
use crate::f2a_cube_ffi::topk::{
    sift_mmap_free, sift_rings_excl_masks, sift_rs_f2a_mmap_add, sift_rs_f2a_mmap_write,
    sift_rs_f2a_rings_write, sift_rs_f2a_scope_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_ngranules,
    sift_rs_f2a_scope_monthmap_nmonths, sift_rs_f2a_scope_topk_get_ring, sift_scope_ring_partial,
    sift_scope_ring_present,
};
use crate::f2a_cube_ffi::wire::{SIFT_EXT_TOP2_MIN_ROWS, si_append};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

pub(crate) mod monthmap;
pub(crate) mod stream;

pub use stream::sift_rs_f2a_join_key_stream;

const NO_ORD: u32 = u32::MAX;
const SIFT_COAL_MEM_EXACT: u32 = 0;
const SIFT_COAL_MEM_BLOOM: u32 = 1;
const SIFT_COAL_MEM_RANGE: u32 = 2;

#[inline]
const fn need_all() -> SiftScopeNeedMaskC {
    crate::f2a_cube_ffi::delta::need_all_mask()
}

#[inline]
pub(crate) const fn meas_only_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    SiftScopeShapeC {
        nmeas: s.nmeas,
        ndims: 0,
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        nrollups: 0,
        ndsets: 0,
        minmax: s.minmax,
        dim_bins: false,
        rollup: [crate::f2a_cube_ffi::abi::SiftScopeRollupDefC { nd: 0, dim: [0; 6] };
            crate::f2a_cube_ffi::abi::SIFT_SCOPE_ROLLUPS_CAP],
    }
}

#[inline]
const fn independent_slices(flags: u32, time_leaf: i16) -> bool {
    (flags & (SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL)) == SIFT_SMETA_L1_MEAS_ONLY
        && time_leaf < 0
}

#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= 4096 {
        SIFT_EXT_TOP2_MIN_ROWS
    } else {
        0
    }
}

#[inline]
const fn block_fits(base: u32, blk_len: u32, off: u32, len: u32) -> bool {
    off >= base && (off - base) <= blk_len && len <= blk_len - (off - base)
}

#[inline]
fn newest_cmp(a: &SiftScopeNewestC, b: &SiftScopeNewestC) -> core::cmp::Ordering {
    a.time
        .cmp(&b.time)
        .then_with(|| a.gidx.cmp(&b.gidx))
        .then_with(|| a.row_ord.cmp(&b.row_ord))
}

#[inline]
fn src_needs_ref_rewrite(s: &SiftJoinSrcC, nd: &SiftScopeL1NodeC, ref_fn: *const c_void) -> bool {
    s.gidx_shift != 0
        || !s.part_gidx_map.is_null()
        || ((s.slice_base != 0 || !ref_fn.is_null()) && (nd.flags & SIFT_L1_HAS_IMPURE) != 0)
}

fn decode_refs_buf(
    p: *const c_char,
    len: u32,
    nrefs: u32,
    out: &mut [SiftScopeGranRefC],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: decodes `nrefs` granule references from `p[..len]`.
    unsafe {
        crate::f2a_cube_ffi::decode_gran_refs(
            p,
            len,
            nrefs,
            out,
            "scope join: a damaged ref list",
            err,
        )
    }
}

unsafe fn finish_node_refs(
    nr: &mut SiftKeyNodeRecC,
    blk: &StringInfoDataC,
    old_len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let copy = blk.data;
    let shift = i64::from(blk.len) - i64::from(nr.block_len);
    let base = if (nr.node.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        nr.node.ref_off
    };
    let cbase = if (nr.node.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
        0
    } else {
        base
    };
    nr.node.ref_len = (blk.len as u32) - (nr.block_len - old_len);
    if nr.node.bloom_len > 0 {
        nr.node.bloom_off =
            match shift_u32_checked(nr.node.bloom_off - base, shift, "scope level-1 bloom", err) {
                Ok(v) => v,
                Err(st) => return st,
            };
    }
    nr.node.all_cube_off = match shift_u32_checked(
        nr.node.all_cube_off - base,
        shift,
        "scope level-1 cube",
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    if nr.node.nmonths > 0 {
        nr.node.month_dir_off = match shift_u32_checked(
            nr.node.month_dir_off - base,
            shift,
            "scope level-1 month directory",
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let csz = size_of::<SiftScopeMonthCellC>();
        for i in 0..usize::from(nr.node.nmonths) {
            let mut c = SiftScopeMonthCellC::default();
            // SAFETY: reads month cell `i` inside `copy`.
            let at = unsafe { copy.add((nr.node.month_dir_off as usize) + i * csz) };
            // SAFETY: copies POD cell.
            unsafe {
                ptr::copy_nonoverlapping(at.cast::<u8>(), ptr::from_mut(&mut c).cast::<u8>(), csz)
            };
            c.cube_off =
                match shift_u32_checked(c.cube_off - cbase, shift, "scope level-1 month cube", err)
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            // SAFETY: writes updated cell back.
            unsafe {
                ptr::copy_nonoverlapping(ptr::from_ref(&c).cast::<u8>(), at.cast::<u8>(), csz)
            };
        }
    }
    if nr.node.day_len > 0 {
        nr.node.day_off =
            match shift_u32_checked(nr.node.day_off - base, shift, "scope level-1 days", err) {
                Ok(v) => v,
                Err(st) => return st,
            };
    }
    if nr.node.excl_len > 0 {
        nr.node.excl_off =
            match shift_u32_checked(nr.node.excl_off - base, shift, "scope level-1 excl", err) {
                Ok(v) => v,
                Err(st) => return st,
            };
    }
    nr.node.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
    nr.block = copy;
    nr.block_len = blk.len as u32;
    SiftStatus::Ok
}

unsafe fn rewrite_node_refs_buf(
    nr: &mut SiftKeyNodeRecC,
    src_blk: *const c_char,
    src_len: u32,
    refs: &[SiftScopeGranRefC],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old_len = nr.node.ref_len;
    // SAFETY: encodes new refs into a fresh `StringInfoDataC`.
    let mut blk = match unsafe { encode_refs_si(refs, u32::from(nr.node.nrefs), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let tail_len = (src_len - old_len) as usize;
    if tail_len > 0 {
        // SAFETY: `src_blk + old_len` spans `tail_len` bytes.
        let tail = unsafe {
            core::slice::from_raw_parts(src_blk.add(old_len as usize).cast::<u8>(), tail_len)
        };
        // SAFETY: appends remaining block payload.
        let st = unsafe { si_append(ptr::from_mut(&mut blk).cast::<c_void>(), tail, err) };
        if !st.is_ok() {
            // SAFETY: frees buffer on failure.
            unsafe { pfree(blk.data.cast::<c_void>()) };
            return st;
        }
    }
    // SAFETY: finalizes node descriptor offsets.
    let st = unsafe { finish_node_refs(nr, &blk, old_len, err) };
    if !st.is_ok() {
        // SAFETY: frees buffer on failure.
        unsafe { pfree(blk.data.cast::<c_void>()) };
    }
    st
}

unsafe fn encode_refs_si(
    refs: &[SiftScopeGranRefC],
    nrefs: u32,
    err: *mut SiftErrBuf,
) -> Result<StringInfoDataC, SiftStatus> {
    // SAFETY: allocates StringInfo buffer for rewritten node block.
    let mut blk = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    // SAFETY: encodes new refs.
    let st = unsafe { sift_rs_f2a_put_refs(&mut blk, refs.as_ptr(), nrefs, err) };
    if !st.is_ok() {
        // SAFETY: frees buffer on failure.
        unsafe { pfree(blk.data.cast::<c_void>()) };
        return Err(st);
    }
    Ok(blk)
}

/// FFI entrypoint for `sift_join_node_refs`.
///
/// # Safety
/// `nr` and `fn_ptr` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_join_node_refs(
    nr: *mut SiftKeyNodeRecC,
    fn_ptr: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `nr` is valid.
    let nrr = unsafe { &mut *nr };
    let old_len = nrr.node.ref_len;
    let nrefs = nrr.node.nrefs as usize;
    let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1)];
    if !nrr.block.is_null() {
        crate::try_status!(decode_refs_buf(
            nrr.block,
            old_len,
            u32::from(nrr.node.nrefs),
            &mut refs,
            err,
        ));
    } else {
        let mut _got = 0u32;
        // SAFETY: reads refs from `nrr.from`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_node_refs(
                nrr.from.cast::<SiftScopeMetaC>(),
                &nrr.node,
                refs.as_mut_ptr(),
                &mut _got,
                err,
            )
        });
    }
    for rf in refs.iter_mut().take(nrefs) {
        let mut out_r = *rf;
        // SAFETY: invokes ref-rewriting callback inside `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { sift_f2a_join_call_ref_fn(fn_ptr, arg, *rf, &mut out_r, err) });
        *rf = out_r;
    }
    // SAFETY: encodes new refs into a fresh `StringInfoDataC`.
    let mut blk = match unsafe { encode_refs_si(&refs, u32::from(nrr.node.nrefs), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let tail_len = (nrr.block_len - old_len) as usize;
    if tail_len > 0 {
        let st = if !nrr.block.is_null() {
            // SAFETY: `nrr.block + old_len` spans `tail_len` bytes.
            let sl = unsafe {
                core::slice::from_raw_parts(nrr.block.add(old_len as usize).cast::<u8>(), tail_len)
            };
            // SAFETY: appends tail bytes.
            unsafe { si_append(ptr::from_mut(&mut blk).cast::<c_void>(), sl, err) }
        } else {
            // SAFETY: `nrr.from` is valid `SiftScopeMetaC`.
            let fm = unsafe { &*nrr.from.cast::<SiftScopeMetaC>() };
            let mut tmp = vec![0u8; tail_len];
            // SAFETY: reads tail bytes from `fm.l1`.
            let s1 = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&fm.l1).cast::<c_void>(),
                    nrr.block_off + u64::from(old_len),
                    tail_len as u64,
                    tmp.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            };
            if s1.is_ok() {
                // SAFETY: appends tail bytes.
                unsafe { si_append(ptr::from_mut(&mut blk).cast::<c_void>(), &tmp, err) }
            } else {
                s1
            }
        };
        if !st.is_ok() {
            // SAFETY: frees buffer on failure.
            unsafe { pfree(blk.data.cast::<c_void>()) };
            return st;
        }
    }
    // SAFETY: updates offsets on `nrr`.
    let st = unsafe { finish_node_refs(nrr, &blk, old_len, err) };
    if !st.is_ok() {
        // SAFETY: frees buffer on failure.
        unsafe { pfree(blk.data.cast::<c_void>()) };
    }
    st
}

/// FFI entrypoint for `sift_join_rec_copy_stream`.
///
/// # Safety
/// `st`, `m`, and `root` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_join_rec_copy_stream(
    st: *mut SiftEmitStreamState,
    m: *const SiftScopeMetaC,
    ord: u32,
    root: *const SiftScopeL2RootC,
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `root` are valid.
    let (mr, rr) = unsafe { (&*m, &*root) };
    if mr.topk_packed {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: the rings of the summary were not unpacked",
        );
    }
    let l2_base = if (rr.flags & SIFT_L2_REL_OFF) != 0 {
        0
    } else {
        rr.all_cube_off
    };
    let l2_end = if rr.nmonths > 0 {
        u64::from(rr.month_dir_off)
            + u64::from(rr.nmonths) * (size_of::<SiftScopeMonthCellC>() as u64)
    } else {
        u64::from(l2_base) + u64::from(rr.all_cube_len)
    };
    if l2_end < u64::from(l2_base) || l2_end - u64::from(l2_base) > u64::from(u32::MAX) {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: level-2 block length overflows",
        );
    }
    // SAFETY: begins key on stream.
    crate::try_status!(unsafe { sift_rs_f2a_emit_stream_key_begin(st, err) });
    for i in 0..rr.l1_count {
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node descriptor `rr.l1_first + i`.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(m.cast::<c_void>(), rr.l1_first + i, &mut nd, err)
        });
        let old_base = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            nd.ref_off
        };
        // SAFETY: computes block end.
        let bend = unsafe { sift_block_end(&nd) };
        if bend < u64::from(old_base) || bend - u64::from(old_base) > u64::from(u32::MAX) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope join: level-1 block length overflows",
            );
        }
        let mut blk_off = 0u64;
        // SAFETY: computes 64-bit L1 base offset.
        crate::try_status!(unsafe { sift_rs_f2a_scope_l1_base(m, &nd, &mut blk_off, err) });
        let mut nr = SiftKeyNodeRecC {
            node: nd,
            block: ptr::null(),
            block_len: (bend - u64::from(old_base)) as u32,
            pad0: 0,
            block_off: blk_off,
            from: m.cast::<c_void>(),
            from_ord: 0,
            pad1: 0,
            sec: ptr::null(),
        };
        if !ref_fn.is_null() && (nr.node.flags & SIFT_L1_HAS_IMPURE) != 0 {
            // SAFETY: rewrites impure slice refs.
            crate::try_status!(unsafe {
                sift_rs_f2a_join_node_refs(&mut nr, ref_fn, ref_arg, err)
            });
        }
        // SAFETY: emits L1 node directly to stream.
        let res = unsafe { sift_rs_f2a_emit_stream_l1_node(st, &nr, err) };
        // SAFETY: frees rewritten block if allocated.
        unsafe { pfree(nr.block.cast_mut().cast::<c_void>()) };
        crate::try_status!(res);
    }
    let mut rec = MaybeUninit::<SiftKeyRecC>::zeroed();
    // SAFETY: initializes `rec` for copy finish.
    let rec = unsafe {
        let p = rec.as_mut_ptr();
        (*p).root = *rr;
        (*p).from_ord = ord;
        (*p).from = m.cast::<c_void>();
        (*p).topk_wide = (mr.hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
        (*p).l2block_len = (l2_end - u64::from(l2_base)) as u32;
        (*p).l2block_off = rr.all_cube_off;
        rec.assume_init_mut()
    };
    // SAFETY: finishes key on stream.
    unsafe { sift_rs_f2a_emit_stream_key_finish(st, rec, err) }
}

/// FFI entrypoint for `sift_l1_encode`.
///
/// # Safety
/// Delegates directly to `sift_rs_f2a_l1_encode_full`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_l1_encode(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    members: *const i64,
    nmembers: u32,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_l1_encode_full`.
    unsafe {
        sift_rs_f2a_l1_encode_full(
            blk,
            d,
            refs,
            nrefs,
            members,
            nmembers,
            ptr::null(),
            0,
            all,
            months,
            days,
            excl_all,
            excl_months,
            excl_days,
            err,
        )
    }
}

/* ---- Multi-source streaming key join ---- */

#[derive(Copy, Clone)]
struct NodeSrc {
    meta: *const SiftScopeMetaC,
    nd: SiftScopeL1NodeC,
    origin: u32,
    idx: u32,
    part_id: u64,
}

struct NodeLoaded {
    blk: *const c_char,
    blk_len: u32,
    buf: Vec<u8>,
    refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    nrefs: u32,
    refs_decoded: bool,
    valid: bool,
}

impl NodeLoaded {
    fn new() -> Self {
        Self {
            blk: ptr::null(),
            blk_len: 0,
            buf: Vec::new(),
            refs: [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP],
            nrefs: 0,
            refs_decoded: false,
            valid: false,
        }
    }
}

unsafe fn ensure_refs(
    nl: &mut NodeLoaded,
    ns: &NodeSrc,
    s: &SiftJoinSrcC,
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if nl.refs_decoded {
        return SiftStatus::Ok;
    }
    if ns.nd.ref_len > nl.blk_len {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope join: level-1 ref range outside block",
        );
    }
    crate::try_status!(decode_refs_buf(
        nl.blk,
        ns.nd.ref_len,
        u32::from(ns.nd.nrefs),
        &mut nl.refs,
        err,
    ));
    nl.nrefs = u32::from(ns.nd.nrefs);
    for q in 0..(nl.nrefs as usize) {
        let mut rf = nl.refs[q];
        // SAFETY: maps granule index through `s->part_gidx_map` / `gidx_shift`.
        rf.global_granule_idx = unsafe {
            sift_f2a_src_map_gidx(
                s.part_gidx_map.cast::<u32>(),
                s.npart_gidx_map,
                s.gidx_shift,
                rf.global_granule_idx,
            )
        };
        if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
            rf.slice_id += s.slice_base;
        }
        if !ref_fn.is_null() {
            let mut mapped = rf;
            // SAFETY: invokes `ref_fn` inside `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                sift_f2a_join_call_ref_fn(ref_fn, ref_arg, rf, &mut mapped, err)
            });
            rf = mapped;
        }
        nl.refs[q] = rf;
    }
    nl.refs_decoded = true;
    SiftStatus::Ok
}

unsafe fn load_node(
    nl: &mut NodeLoaded,
    ns: &NodeSrc,
    s: &SiftJoinSrcC,
    need_refs: bool,
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let patched = if !s.patched_nodes.is_null() {
        // SAFETY: `ns.idx < s.root.l1_count`.
        let p = unsafe { &*s.patched_nodes.add(ns.idx as usize) };
        if !p.block.is_null() { Some(p) } else { None }
    } else {
        None
    };
    if let Some(p) = patched {
        nl.blk = p.block;
        nl.blk_len = p.block_len;
    } else {
        let nd = &ns.nd;
        let old_base = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            nd.ref_off
        };
        let mut blk_off = 0u64;
        // SAFETY: computes 64-bit L1 base offset.
        crate::try_status!(unsafe { sift_rs_f2a_scope_l1_base(ns.meta, nd, &mut blk_off, err) });
        // SAFETY: computes block end.
        let bend = unsafe { sift_block_end(nd) };
        if bend < u64::from(old_base) || bend - u64::from(old_base) > u64::from(u32::MAX) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope join: level-1 block length overflows",
            );
        }
        let blen = (bend - u64::from(old_base)) as u32;
        // SAFETY: `ns.meta` is valid.
        let l1_sec = unsafe { &(*ns.meta).l1 };
        if !l1_sec.p.is_null() {
            if blk_off > l1_sec.len || u64::from(blen) > l1_sec.len - blk_off {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join: level-1 block outside section",
                );
            }
            // SAFETY: bounds checked above.
            nl.blk = unsafe { l1_sec.p.add(blk_off as usize) };
        } else {
            if (blen as usize) > nl.buf.len() {
                nl.buf.resize((blen as usize).max(4096), 0);
            }
            if blen > 0 {
                // SAFETY: reads node block bytes into `nl.buf`.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        ptr::from_ref(l1_sec).cast::<c_void>(),
                        blk_off,
                        u64::from(blen),
                        nl.buf.as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
            }
            nl.blk = nl.buf.as_ptr().cast::<c_char>();
        }
        nl.blk_len = blen;
    }
    nl.refs_decoded = false;
    nl.valid = true;
    if need_refs {
        // SAFETY: decodes & maps refs.
        return unsafe { ensure_refs(nl, ns, s, ref_fn, ref_arg, err) };
    }
    SiftStatus::Ok
}
