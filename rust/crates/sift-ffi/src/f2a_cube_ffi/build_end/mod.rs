//! Live Rust replacement for `src/col/f2/cube/build_end.c`.
//!
//! Finalizes L1 nodes (including coalescing), L2 cubes, yearly rollups,
//! entity-month summaries, part contributions, and member postings, then
//! streams out the finished scope summary object.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    KeyAccC, KeyExclAccC, NodeRecC, PG_MAX_ALLOC_SIZE, SIFT_EMIT_STREAM_NPOOLS,
    SIFT_EMIT_STREAM_POOL_CAP, SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_IMPURE,
    SIFT_L1_MONTHS_FROM_DAYS, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS, SIFT_L2_HAS_NULL_TIME,
    SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_PART_LOCAL, SIFT_L2_SINGLE_L1, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_SPILL_BLK, SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_LIST_CUBE,
    SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_TWO_HOP, SIFT_TOPK_COMPACT_GRANS, SiftArrivalRangeC,
    SiftBuildSpecSnapC, SiftBuildViewC, SiftEmitC, SiftKeyExclC, SiftKeyNodeRecC, SiftKeyRecC,
    SiftPartContribWriterC, SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeDayTableC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeShapeC, SiftScopeSortC, SiftScopeWriteC, SiftScopeYearTableC,
    StringInfoDataC, sift_f2a_allocset_exact_create, sift_f2a_bld_base_bins_of,
    sift_f2a_bld_cmp_u32_cb, sift_f2a_bld_coalesced_cmp_cb, sift_f2a_bld_mem_end,
    sift_f2a_bld_mem_used, sift_f2a_bld_phase_visit, sift_f2a_bld_progress_phase,
    sift_f2a_bld_progress_unit, sift_f2a_bld_register_key_cb, sift_f2a_bld_stats_copy,
    sift_f2a_bld_testing_log_fanout, sift_f2a_bld_zero_time_runs, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_mcxt_delete, sift_f2a_mcxt_delete_release,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset, sift_f2a_mcxt_switch,
    sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::build_l1::{
    sift_rs_f2a_sbld_encode_l1_node, sift_rs_f2a_sbld_fold_l1_to_l2, sift_sbld_release_open_l1,
};
use crate::f2a_cube_ffi::build_run::{
    SiftSbldRawIterState, sift_rs_f2a_sbld_raw_close, sift_rs_f2a_sbld_raw_next,
    sift_rs_f2a_sbld_raw_open, sift_rs_f2a_sbld_runs_end,
};
use crate::f2a_cube_ffi::build_time::{
    sift_rs_f2a_sbld_time_cut, sift_rs_f2a_sbld_time_emit, sift_scope_build_abort,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge_cube, sift_scube_free,
    sift_scube_sort, sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_read_bytes;
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_fold, sift_rs_f2a_syear_from_months,
    sift_sday_free, sift_sday_init, sift_sday_sort, sift_syear_free,
};
use crate::f2a_cube_ffi::emit::{scope_l0_entry_bytes, sift_emit_parts, sift_rs_f2a_l2_block_ex};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_abort, sift_emit_stream_is_shard,
    sift_emit_stream_mem_used, sift_emit_stream_opt, sift_emit_stream_set_budget,
    sift_emit_stream_set_peak, sift_emit_stream_share_room, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish, sift_rs_f2a_emit_stream_key_begin,
    sift_rs_f2a_emit_stream_key_finish, sift_rs_f2a_emit_stream_l1_node,
};
use crate::f2a_cube_ffi::ent_month::sift_rs_f2a_em_finish;
use crate::f2a_cube_ffi::evict::{
    BLCKSZ, bld_spec, bld_view, sbld_excl_free, sbld_l1_shape, sbld_node_at, sift_rs_f2a_sbld_room,
    sift_rs_f2a_sbld_unspill, strinfo_init,
};
use crate::f2a_cube_ffi::extrema::{mm_and, mm_any, mm_low_bits};
use crate::f2a_cube_ffi::heap::{sift_mheap_free, sift_topk_release};
use crate::f2a_cube_ffi::join_coal::{
    sift_rs_f2a_join_coal_fold_members, sift_rs_f2a_l1_encode_full_ex,
};
use crate::f2a_cube_ffi::mpost::{sift_rs_f2a_mpost_close, sift_rs_f2a_mpost_finish_source};
use crate::f2a_cube_ffi::part_contrib::{
    sift_rs_f2a_pcw_close, sift_rs_f2a_pcw_finish, sift_rs_f2a_sbld_pcontrib_fold_key,
    sift_rs_f2a_sbld_pcontrib_prepare,
};
use crate::f2a_cube_ffi::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init, sift_rs_f2a_scpool_init_blk,
    sift_rs_f2a_scpool_seal, sift_rs_f2a_scsort_finish, sift_rs_f2a_scsort_put,
    sift_scpool_attach_budget, sift_scpool_close, sift_scpool_close_unwind, sift_scpool_section,
    sift_scsort_close, sift_scsort_init,
};
use crate::f2a_cube_ffi::topk::{
    sift_mmap_free, sift_rings_excl_masks, sift_rs_f2a_mmap_write, sift_rs_f2a_rings_write,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

const SIFT_COAL_MEM_EXACT: u32 = 0;
const SIFT_COAL_MEM_BLOOM: u32 = 1;
const SIFT_COAL_MEM_RANGE: u32 = 2;

#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= 4096 { 128 } else { 0 }
}

#[inline]
const fn scope_independent_slices(flags: u32, time_leaf: i16) -> bool {
    (flags & (SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL)) == SIFT_SMETA_L1_MEAS_ONLY
        && time_leaf < 0
}

#[inline]
const fn mmap_stored(
    a: &crate::f2a_cube_ffi::abi::SiftMonthMapAccC,
    ngranules: u32,
    nl2_months: u32,
) -> bool {
    a.n > 0 && (ngranules > 1 || a.n > nl2_months)
}

#[inline]
fn node_ord(x: &NodeRecC, y: &NodeRecC) -> Ordering {
    x.pm_ord
        .cmp(&y.pm_ord)
        .then_with(|| x.d.member_lo.cmp(&y.d.member_lo))
        .then_with(|| x.first_arrival.cmp(&y.first_arrival))
}

/// FFI comparator for `sift_sbld_key_ord_cmp`.
///
/// # Safety
/// `a` and `b` must point to `*const KeyAccC`.
pub unsafe extern "C" fn sift_rs_f2a_sbld_key_ord_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: `a` and `b` point to `KeyAcc *`.
    let (xo, yo) = unsafe {
        let x = *a.cast::<*const KeyAccC>();
        let y = *b.cast::<*const KeyAccC>();
        ((*x).ord, (*y).ord)
    };
    match xo.cmp(&yo) {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}

/// FFI comparator for `sift_sbld_node_arrival_cmp`.
///
/// # Safety
/// `a` and `b` must point to `NodeRecC`.
pub unsafe extern "C" fn sift_rs_f2a_sbld_node_arrival_cmp(
    a: *const c_void,
    b: *const c_void,
) -> i32 {
    // SAFETY: `a` and `b` point to `NodeRec`.
    let (x, y) = unsafe { (&*a.cast::<NodeRecC>(), &*b.cast::<NodeRecC>()) };
    match x
        .pm_ord
        .cmp(&y.pm_ord)
        .then_with(|| x.first_arrival.cmp(&y.first_arrival))
    {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}

#[derive(Copy, Clone)]
struct EndNode {
    block: SiftScopeSectionC,
    refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    nrefs: u32,
    valid: bool,
}

impl EndNode {
    fn empty() -> Self {
        Self {
            block: crate::f2a_cube_ffi::empty_section(),
            refs: [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP],
            nrefs: 0,
            valid: false,
        }
    }
}

#[repr(u32)]
#[derive(Copy, Clone, Eq, PartialEq)]
enum CoalSrcKind {
    L1Pool = 0,
    Final = 1,
    Pool = 2,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CoalescedRec {
    node: SiftScopeL1NodeC,
    block_off: u64,
    block_len: u32,
    first_arrival: u32,
    src: CoalSrcKind,
    pad0: u32,
}

/// Comparator for `CoalescedRec` passed to `SiftScopeSort`.
///
/// # Safety
/// `a` and `b` must point to valid `CoalescedRec`.
pub unsafe extern "C" fn sift_rs_f2a_sbld_coalesced_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: `a` and `b` point to `CoalescedRec`.
    let (x, y) = unsafe { (&*a.cast::<CoalescedRec>(), &*b.cast::<CoalescedRec>()) };
    match x
        .node
        .member_lo
        .cmp(&y.node.member_lo)
        .then_with(|| x.first_arrival.cmp(&y.first_arrival))
    {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}

fn decode_l1_refs(
    blk: *const c_char,
    ref_len: u32,
    nrefs: u32,
    out: &mut [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `blk` spans `ref_len` bytes.
    // SAFETY: decodes `nrefs` granule references from `blk[..ref_len]`.
    unsafe {
        crate::f2a_cube_ffi::decode_gran_refs(
            blk,
            ref_len,
            nrefs,
            out,
            "scope build: damaged L1 ref list",
            err,
        )
    }
}

fn end_node_section(
    l1_sec: &SiftScopeSectionC,
    nd: &NodeRecC,
    out: &mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if nd.block_off > l1_sec.len || u64::from(nd.block_len) > l1_sec.len - nd.block_off {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: L1 block outside pool",
        );
    }
    let mut block = *l1_sec;
    if !block.p.is_null() {
        // SAFETY: `nd.block_off <= l1_sec.len`.
        block.p = unsafe { block.p.add(nd.block_off as usize) };
    }
    block.len = u64::from(nd.block_len);
    block.off += nd.block_off;
    *out = block;
    SiftStatus::Ok
}

unsafe fn raw_node_at(
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    idx: u32,
    out: &mut NodeRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if idx == ev_n {
        // SAFETY: `final_node` is non-null when `idx == ev_n`.
        *out = unsafe { *final_node };
        return SiftStatus::Ok;
    }
    // SAFETY: reads `idx < ev_n` from `ev_nodes`.
    unsafe { sbld_node_at(ev_nodes, idx, out, err) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_end_node_at(
    end: &mut EndNode,
    l1_sec: &SiftScopeSectionC,
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    final_blk: *const StringInfoDataC,
    idx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut node = MaybeUninit::<NodeRecC>::zeroed();
    // SAFETY: fetches node `idx`.
    crate::try_status!(unsafe {
        raw_node_at(ev_nodes, ev_n, final_node, idx, node.assume_init_mut(), err)
    });
    // SAFETY: initialized above.
    let node = unsafe { node.assume_init() };
    if idx == ev_n {
        // SAFETY: `final_blk` is non-null when `idx == ev_n`.
        let fb = unsafe { &*final_blk };
        end.block = SiftScopeSectionC {
            p: fb.data.cast_const(),
            len: fb.len as u64,
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
    } else {
        crate::try_status!(end_node_section(l1_sec, &node, &mut end.block, err));
    }
    // SAFETY: views section bytes.
    let (owned, bytes) = match unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(&end.block).cast::<c_void>(),
            u64::from(node.d.ref_off),
            u64::from(node.d.ref_len),
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = decode_l1_refs(
        bytes,
        node.d.ref_len,
        u32::from(node.d.nrefs),
        &mut end.refs,
        err,
    );
    if !owned.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    crate::try_status!(st);
    end.nrefs = u32::from(node.d.nrefs);
    end.valid = true;
    SiftStatus::Ok
}

unsafe fn view_read_cube_from_block(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
    err_msg: &str,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeCubeAccC, SiftStatus> {
    // SAFETY: views cube bytes.
    let (owned, bytes) = unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(block).cast::<c_void>(),
            u64::from(off),
            u64::from(len),
            err,
        )?
    };
    let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut ok = false;
    // SAFETY: decodes cube bytes.
    let st = unsafe {
        sift_rs_f2a_scube_read_bytes(bytes, len, c.as_mut_ptr(), true, true, &mut ok, err)
    };
    // SAFETY: frees temporary view buffer if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    if !st.is_ok() {
        return Err(st);
    }
    if !ok {
        return Err(set_err(err, SiftStatus::ErrInvariant, err_msg));
    }
    // SAFETY: `c` was initialized by `scube_read_bytes`.
    Ok(unsafe { c.assume_init() })
}

unsafe fn view_block(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_char, *const c_char), SiftStatus> {
    // SAFETY: views bytes from `block`.
    unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(block).cast::<c_void>(),
            u64::from(off),
            u64::from(len),
            err,
        )
    }
}

unsafe fn decode_merge_block_cube(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
    msg: &str,
    err: *mut SiftErrBuf,
    merge_fn: impl FnOnce(&SiftScopeCubeAccC) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: views and decodes cube from `block`.
    let mut c = match unsafe { view_read_cube_from_block(block, off, len, msg, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = merge_fn(&c);
    // SAFETY: frees decoded cube.
    unsafe { sift_scube_free(&mut c) };
    st
}

#[allow(clippy::too_many_arguments)]
unsafe fn decode_end_block(
    sp: &SiftBuildSpecSnapC,
    nd: &SiftScopeL1NodeC,
    block: &SiftScopeSectionC,
    c_all: *mut SiftScopeCubeAccC,
    c_months: *mut SiftScopeMonthTableC,
    c_days: *mut SiftScopeDayTableC,
    c_excl: *mut *mut KeyExclAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let l1_sh = sbld_l1_shape(sp);
    if !c_all.is_null() {
        // SAFETY: decodes and merges L1 all cube.
        crate::try_status!(unsafe {
            decode_merge_block_cube(
                block,
                nd.all_cube_off,
                nd.all_cube_len,
                "scope build: damaged L1 all cube during coalesce",
                err,
                |c| {
                    // SAFETY: merges decoded cube into `c_all`.
                    sift_rs_f2a_scube_merge(c_all, c, ptr::null(), err)
                },
            )
        });
    }
    let mcsz = size_of::<SiftScopeMonthCellC>() as u64;
    for j in 0..u32::from(nd.nmonths) {
        // SAFETY: reads month cell descriptor `j`.
        let cell: SiftScopeMonthCellC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                ptr::from_ref(block).cast::<c_void>(),
                u64::from(nd.month_dir_off) + u64::from(j) * mcsz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: decodes and merges L1 month cube.
        crate::try_status!(unsafe {
            decode_merge_block_cube(
                block,
                cell.cube_off,
                cell.cube_len,
                "scope build: damaged L1 month cube during coalesce",
                err,
                |c| {
                    // SAFETY: merges decoded month cube into `c_months`.
                    sift_rs_f2a_smonth_merge_cube(
                        c_months,
                        l1_sh,
                        cell.month_id,
                        c,
                        ptr::null(),
                        err,
                    )
                },
            )
        });
    }
    if nd.day_len > 0 {
        let from_days = (nd.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0;
        let mut tmp_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
        let dtgt = if from_days {
            // SAFETY: initializes temporary day table.
            unsafe { sift_sday_init(tmp_days.as_mut_ptr()) };
            tmp_days.as_mut_ptr()
        } else {
            c_days
        };
        // SAFETY: views L1 day block.
        let (owned, bytes) = match unsafe { view_block(block, nd.day_off, nd.day_len, err) } {
            Ok(v) => v,
            Err(st) => {
                if from_days {
                    // SAFETY: frees temporary day table.
                    unsafe { sift_sday_free(tmp_days.as_mut_ptr()) };
                }
                return st;
            }
        };
        let mut ok = false;
        // SAFETY: decodes L1 days.
        let st = unsafe { sift_rs_f2a_l1_days_read(bytes, nd.day_len, dtgt, &mut ok, err) };
        // SAFETY: frees temporary view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !st.is_ok() || !ok {
            if from_days {
                // SAFETY: frees temporary day table.
                unsafe { sift_sday_free(tmp_days.as_mut_ptr()) };
            }
            return if !st.is_ok() {
                st
            } else {
                set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope build: damaged L1 day block during coalesce",
                )
            };
        }
        if from_days {
            // SAFETY: rolls days up to `c_months`, merges into `c_days`, and frees `tmp_days`.
            crate::try_status!(unsafe {
                crate::f2a_cube_ffi::join::monthmap::merge_and_free_days(
                    tmp_days.as_mut_ptr(),
                    l1_sh,
                    c_months,
                    c_days,
                    err,
                )
            });
        }
    }
    if (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0 && nd.excl_len > 0 {
        // SAFETY: allocates `KeyExclAccC` if absent.
        if unsafe { (*c_excl).is_null() } {
            // SAFETY: allocates zeroed `KeyExclAccC`.
            let e = unsafe { palloc(size_of::<KeyExclAccC>(), true) }.cast::<KeyExclAccC>();
            // SAFETY: initializes `e->all`.
            crate::try_status!(unsafe { scube_init_inner(&mut (*e).all, l1_sh, err) });
            // SAFETY: writes `*c_excl`.
            unsafe { *c_excl = e };
        }
        let mut ea = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: views L1 excl block.
        let (owned, bytes) = match unsafe { view_block(block, nd.excl_off, nd.excl_len, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut ok = false;
        // SAFETY: folds L1 excl block.
        let ce = unsafe { *c_excl };
        // SAFETY: folds L1 excl block.
        let st = unsafe {
            sift_rs_f2a_l1_excl_fold(
                bytes,
                nd.excl_len,
                if !c_all.is_null() {
                    ea.as_mut_ptr()
                } else {
                    ptr::null_mut()
                },
                &mut (*ce).months,
                &mut (*ce).days,
                &mut ok,
                err,
            )
        };
        // SAFETY: frees temporary view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
        crate::try_status!(st);
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: damaged L1 excl block during coalesce",
            );
        }
        if !c_all.is_null() {
            // SAFETY: merges and frees `ea`.
            let st = unsafe {
                let st = sift_rs_f2a_scube_merge(&mut (*ce).all, ea.as_ptr(), ptr::null(), err);
                sift_scube_free(ea.as_mut_ptr());
                st
            };
            crate::try_status!(st);
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_l2_from_nodes`.
///
/// # Safety
/// `b`, `k`, `l1_sec`, and `nodes` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_l2_from_nodes(
    b: *mut c_void,
    k: *mut KeyAccC,
    l1_sec: *const SiftScopeSectionC,
    nodes: *const SiftScopeSectionC,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads spec and `l1_sec`.
    let (sp, l1r) = unsafe {
        let v = bld_view(b);
        (bld_spec(&v), &*l1_sec)
    };
    for j in 0..n {
        let mut node = MaybeUninit::<NodeRecC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        crate::try_status!(unsafe { sbld_node_at(nodes, j, node.assume_init_mut(), err) });
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let node = unsafe { node.assume_init() };
        let mut block = crate::f2a_cube_ffi::empty_section();
        crate::try_status!(end_node_section(l1r, &node, &mut block, err));
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            decode_end_block(
                &sp,
                &node.d,
                &block,
                ptr::null_mut(),
                &mut (*k).l2_months,
                &mut (*k).l2_days,
                &mut (*k).excl,
                err,
            )
        });
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_time_cut(b, k, false, err) });
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*k).l2_from_l1 = false };
    SiftStatus::Ok
}

pub(crate) mod coalesce;
pub(crate) mod emit;

pub use coalesce::*;
pub use emit::*;

use coalesce::{
    emit_key_nodes_coalesced_stream, emit_node_direct, end_next_key, release_key_acc, settle_key,
    update_stream_room,
};
