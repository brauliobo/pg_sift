//! Rust migration of `src/col/f2/agg/topn.c` (part 1):
//! ABI mirrors, bound calculation, GPU device offering, seeding, partition expansion,
//! and `sift_f2_agg_topn_open`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_abi::format::{
    SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::agg_topn::{
    TopNDevPart, TopNPartOrd, find_dev_part, part_ord_key, sort_dev_parts, sort_dev_row_order,
    sort_part_ord, topn_frontier_pages,
};

use super::bridge::{
    CF2AggCtx, CF2AggGran, CF2AggPart, CF2Src, CSiftAggSkipStats, CSiftAggVexpr, CSiftF2TimeWin,
    SIFT_AGG_MAX_BOUNDS, SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS, eval_bound_leaf,
    eval_entry_meets_keys, eval_leaves, eval_nbounds, eval_new_impl, eval_part_meets_keys,
    eval_ruled_out, eval_skips, eval_slab_wanted, eval_window,
};
use super::topn_scan::{
    top_close_cb, top_expand_cb, top_fetch_cb, top_frontier_next_cb, top_scan_cb,
};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::agg_exec_f2_ffi::f2_proj_pred::sift_f2_agg_lead_range;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftZone};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    mcxt_allocated, mcxt_switch, pg_estate_info, set_inv_err, sift_f2agg_mcxt_create,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset, sift_pg_topn_op, sift_pg_topn_phase_and_cap,
};
use crate::f2e_f2agg_ffi::store_prune::sift_store_gen_skipped;
use crate::r3_aex_ffi::win_plan_ffi::{CSiftTopNWinRow, CSiftTournBound};
use crate::r3_apv_ffi::vexpr_plan_ffi::{CSiftAggInput, sift_agg_input_attno};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_table_arms::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_part_close, sift_r3_rs_f2agg_part_meets_time,
    sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending, sift_r3_rs_f2agg_time_window,
    sift_r3_rs_f2agg_zones,
};
use crate::r3_f2as_ffi::{err_failed, err_status};

pub(super) const SIFT_TOURN_MAX_KEYS: usize = 4;
const SIFT_SOURCE_PAGE_PARTS: u32 = 16;

pub(super) const STOK_L0_SLAB: c_int = 0;
pub(super) const STOK_PARTITION: c_int = 1;
const STOK_PART: c_int = 2;
pub(super) const STOK_GRANULE: c_int = 3;
pub(super) const STOK_KEY_FRONTIER: c_int = 4;

pub(super) const SF2_ORDER_NONE: u32 = 0;
const SF2_ORDER_EXACT: u32 = 1;
pub(super) const SF2_ORDER_REVERSE: u32 = 2;

/// C-ABI mirror of `SiftTournKey` (`src/agg/topn/tourn.h`, 2 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftTopNSchedTok` (`src/agg/topn/tourn.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftTopNSchedTok {
    pub best_val: i64,
    pub best_tie: i64,
    pub part_slot: u32,
    pub local_g: u32,
    pub part_idx: u32,
    pub kind: u8,
    pub null_prio: u8,
    pub tie_prio: u8,
    pub pad: u8,
}

/// C-ABI mirror of `SiftTournOps` (`src/agg/topn/tourn.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftTournOps {
    pub expand: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
    pub frontier_next: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
    pub scan: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
}

/// C-ABI mirror of `SiftTournStats` (`src/agg/topn/tourn.h`, 144 bytes).
#[repr(C)]
pub(super) struct CSiftTournStats {
    pub _head: [u8; 40],
    pub source_bytes: usize,
    pub source_live: usize,
    pub _tie: usize,
    pub unsorted_granules: u64,
    pub key_rows: u64,
    pub simd_pruned_rows: u64,
    pub secondary_rows_decoded: u64,
    pub _tail: [u8; 48],
}

/// C-ABI mirror of `SiftGpuCand` (`src/agg/gpu/scan.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftGpuCand {
    key: i64,
    isnull: bool,
    part_id: u32,
    part_gen: u64,
    granule: u32,
    row: u32,
}

/// C-ABI mirror of `SiftAggTopNDevice` (`src/agg/topn/topn.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftAggTopNDevice {
    cand: *const CSiftGpuCand,
    ncand: u32,
    skip: *const u64,
    nskip: c_int,
}

/// C-ABI mirror of `SiftAggTopNSpec` (`src/agg/topn/topn.h`, 320 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone)]
#[allow(missing_debug_implementations)]
pub struct CSiftAggTopNSpec {
    pub indexoid: u32,
    pub is_table: bool,
    pub rti: u32,
    pub nkeys: c_int,
    pub key: [CSiftAggCol; SIFT_TOURN_MAX_KEYS],
    pub(super) order: [CSiftTournKey; SIFT_TOURN_MAX_KEYS],
    _mid: [u8; 96],
    pub(super) with_ties: bool,
    _tail: [u8; 23],
}

/// C-ABI mirror of `SiftAggTopNSource` (`src/agg/topn/topn.h`, 96 bytes).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftAggTopNSource {
    ops: CSiftTournOps,
    src: *mut c_void,
    device: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggTopNDevice)>,
    seed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    fetch: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftTopNWinRow,
            *const i16,
            c_int,
            *mut u64,
            *mut bool,
        ) -> bool,
    >,
    close: Option<unsafe extern "C" fn(*mut c_void)>,
    fetches: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    skips: *const CSiftAggSkipStats,
    skipped: u64,
    unsorted_f2: bool,
    global_order: bool,
}

const _: () = {
    assert!(size_of::<CSiftTopNSchedTok>() == 32);
    assert!(size_of::<CSiftTournOps>() == 24);
    assert!(size_of::<CSiftTournStats>() == 144);
    assert!(offset_of!(CSiftTournStats, source_bytes) == 40);
    assert!(offset_of!(CSiftTournStats, secondary_rows_decoded) == 88);
    assert!(size_of::<CSiftGpuCand>() == 32);
    assert!(size_of::<CSiftAggTopNDevice>() == 32);
    assert!(size_of::<CSiftAggTopNSpec>() == 320);
    assert!(offset_of!(CSiftAggTopNSpec, key) == 16);
    assert!(offset_of!(CSiftAggTopNSpec, order) == 192);
    assert!(offset_of!(CSiftAggTopNSpec, with_ties) == 296);
    assert!(size_of::<CSiftAggTopNSource>() == 96);
};

#[repr(C)]
pub(super) struct TopPart {
    pub part: *mut CF2AggPart,
    pub keyz: [*mut SiftZone; 2],
    pub boundz: [*mut SiftZone; SIFT_AGG_MAX_BOUNDS],
    pub r#match: u32,
}

#[repr(C)]
pub(super) struct TopSrc {
    pub cx: *mut c_void,
    pub gcx: *mut c_void,
    pub c: *mut CF2AggCtx,
    pub ev: *mut CF2Src,
    pub spec: CSiftAggTopNSpec,
    pub key_leaf: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_not_null: [bool; SIFT_TOURN_MAX_KEYS],
    dev: CSiftAggTopNDevice,
    lead_key: bool,
    lead_flags: u32,
    pub pcx: *mut c_void,
    pub metadata: usize,
    pub px: *const c_void,
    pub current: TopPart,
    pub part_page: u32,
    pub partition_page: u32,
    pub granules: u32,
    pub n_eval_leaves: c_int,
    pub nleaves: c_int,
    pub leaves: [c_int; SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + 2 * SIFT_KEY_ORDER_MAX + SIFT_TOURN_MAX_KEYS],
}

pub(super) static TOP_OPS: CSiftTournOps = CSiftTournOps {
    expand: top_expand_cb,
    frontier_next: top_frontier_next_cb,
    scan: top_scan_cb,
};

const UNKNOWN_BOUND: CSiftTournBound = CSiftTournBound {
    known: false,
    has_null: false,
    all_null: false,
    min: 0,
    max: 0,
};

#[inline]
const fn range_bound(min: i64, max: i64, has_null: bool, all_null: bool) -> CSiftTournBound {
    CSiftTournBound {
        known: true,
        has_null: has_null || all_null,
        all_null,
        min,
        max,
    }
}

#[inline]
pub(super) fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let d = if d == 0.0 { 0.0 } else { d };
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

#[inline]
fn zone_bound(z: *const SiftZone, nrows: u32) -> CSiftTournBound {
    if z.is_null() {
        return UNKNOWN_BOUND;
    }
    // SAFETY: `z` is non-null.
    let zr = unsafe { &*z };
    if (zr.flags & SIFT_ZONE_NONE) != 0 {
        return UNKNOWN_BOUND;
    }
    let (lo, hi) = if (zr.flags & SIFT_ZONE_FLOAT) != 0 {
        if (zr.flags & SIFT_ZONE_HAS_NAN) != 0 {
            return UNKNOWN_BOUND;
        }
        (
            f64_order_i64(f64::from_bits(zr.min_bits)),
            f64_order_i64(f64::from_bits(zr.max_bits)),
        )
    } else {
        (zr.min_bits as i64, zr.max_bits as i64)
    };
    range_bound(lo, hi, zr.nnull > 0, zr.nnull >= nrows)
}

#[inline]
const fn order_match(p_desc: bool, p_nf: bool, w_desc: bool, w_nf: bool) -> u32 {
    if p_desc == w_desc && p_nf == w_nf {
        SF2_ORDER_EXACT
    } else if p_desc != w_desc && p_nf != w_nf {
        SF2_ORDER_REVERSE
    } else {
        SF2_ORDER_NONE
    }
}

unsafe fn time_flags(s: &TopSrc, e: *const CSiftPartitionEntry, err: *mut SiftErrBuf) -> u32 {
    let both = CSiftF2TimeWin {
        use_: [true, true],
        _pad: [0; 6],
        lo: [0; 2],
        hi: [0; 2],
    };
    let mut clean = CSiftF2TimeWin::default();
    // SAFETY: calls Rust `sift_r3_rs_f2agg_time_window`.
    unsafe {
        let _ = sift_r3_rs_f2agg_time_window(
            s.c.cast(),
            e.cast(),
            ptr::addr_of!(both).cast(),
            ptr::addr_of_mut!(clean).cast(),
            err,
        );
    }
    (if clean.use_[0] { SIFT_PART_FLAG_HAS_TIME0 } else { 0 })
        | (if clean.use_[1] { SIFT_PART_FLAG_HAS_TIME1 } else { 0 })
}

#[inline]
fn time_bound(
    s: &TopSrc,
    key: usize,
    flags: u32,
    tmin: &[i64; 2],
    tmax: &[i64; 2],
) -> CSiftTournBound {
    let slot = s.time_slot[key];
    let has = if slot == 0 {
        SIFT_PART_FLAG_HAS_TIME0
    } else {
        SIFT_PART_FLAG_HAS_TIME1
    };
    if slot < 0 || (flags & has) == 0 {
        return UNKNOWN_BOUND;
    }
    let su = slot as usize;
    range_bound(tmin[su], tmax[su], !s.time_not_null[key], tmin[su] > tmax[su])
}

#[inline]
fn lead_bound(s: &TopSrc, key: usize, lo: &[u8; 40], hi: &[u8; 40]) -> CSiftTournBound {
    if key != 0 || !s.lead_key {
        return UNKNOWN_BOUND;
    }
    let mut min = 0i64;
    let mut max = 0i64;
    // SAFETY: `lo` and `hi` are 40-byte key bounds.
    if unsafe { sift_f2_agg_lead_range(lo.as_ptr(), hi.as_ptr(), s.lead_flags, &mut min, &mut max) }
    {
        range_bound(min, max, false, false)
    } else {
        UNKNOWN_BOUND
    }
}

unsafe fn patched(s: &TopSrc, pi: usize, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s.c.plan` covers `pi`.
    unsafe {
        let plan = &*(*s.c).plan;
        if !plan.tails.is_null() {
            (*plan.tails.cast::<CSiftPartTailView>().add(pi)).has_col_delta
        } else {
            sift_pg_topn_op(
                1,
                (*s.c).index,
                plan.partitions.add(pi).cast(),
                ptr::null_mut(),
                0,
                err,
            )
        }
    }
}

pub(super) unsafe fn pending(s: &TopSrc, pi: usize, err: *mut SiftErrBuf) -> *const c_void {
    // SAFETY: `s.c.plan` covers `pi`.
    unsafe {
        let plan = &*(*s.c).plan;
        let part_id = (*plan.partitions.add(pi)).part_id;
        let pd_head = (*plan.tails.cast::<CSiftPartTailView>().add(pi)).pd_head;
        let mut px = ptr::null();
        let _ = sift_r3_rs_f2agg_pending(s.c.cast(), part_id, pd_head, &mut px, err);
        px
    }
}

pub(super) unsafe fn part_of(
    s: *mut TopSrc,
    pi: u32,
    pj: u32,
    err: *mut SiftErrBuf,
) -> *mut TopPart {
    // SAFETY: `s` and `s.c.plan` are valid.
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(1);
        let p = ptr::addr_of_mut!((*s).current);
        let plan = &*(*(*s).c).plan;
        let old = mcxt_switch((*s).pcx, err);
        let mut part_out = ptr::null_mut();
        let _ = sift_r3_rs_f2agg_part_open(
            (*s).c.cast(),
            plan.partitions.add(pi as usize).cast(),
            (*plan.partlists.add(pi as usize)).parts.add(pj as usize).cast(),
            (*s).px,
            &mut part_out,
            err,
        );
        (*p).part = part_out.cast();
        if !err_failed(err) {
            for k in 0..((*s).spec.nkeys.min(2).max(0) as usize) {
                let mut zout = ptr::null_mut();
                let _ = sift_r3_rs_f2agg_zones(
                    (*s).c.cast(),
                    (*p).part.cast(),
                    (*s).key_leaf[k],
                    &mut zout,
                    err,
                );
                (*p).keyz[k] = zout.cast();
                if err_failed(err) {
                    break;
                }
            }
        }
        if !err_failed(err) {
            let nb = eval_nbounds((*s).ev).max(0) as usize;
            for b in 0..nb {
                let mut zout = ptr::null_mut();
                let _ = sift_r3_rs_f2agg_zones(
                    (*s).c.cast(),
                    (*p).part.cast(),
                    eval_bound_leaf((*s).ev, b as c_int),
                    &mut zout,
                    err,
                );
                (*p).boundz[b] = zout.cast();
                if err_failed(err) {
                    break;
                }
            }
        }
        let f = &*(*(*s).c).f;
        (*p).r#match = if f.nkey > 0 && c_int::from(f.key_cols[0]) == (*s).key_leaf[0] {
            let sf = u32::from(f.spec.sort_flags[0]);
            order_match(
                (sf & SIFT_KEY_DESC) != 0,
                (sf & SIFT_KEY_NULLS_FIRST) != 0,
                (*s).spec.order[0].desc,
                (*s).spec.order[0].nulls_first,
            )
        } else {
            SF2_ORDER_NONE
        };
        let _ = mcxt_switch(old, err);
        p
    }
}

pub(super) unsafe fn part_close(
    s: *mut TopSrc,
    stats: *mut CSiftTournStats,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s` and `stats` are valid.
    unsafe {
        let pcx_sz = mcxt_allocated((*s).pcx, err);
        let cx_sz = mcxt_allocated((*s).cx, err);
        (*stats).source_bytes = (*stats).source_bytes.max((*s).metadata + pcx_sz);
        (*stats).source_live = (*stats).source_live.max(cx_sz);
        let _ = sift_r3_rs_f2agg_part_close((*s).current.part.cast(), err);
        (*s).current.part = ptr::null_mut();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn tourn_push(
    t: *mut c_void,
    kind: c_int,
    slot: u32,
    g: u32,
    idx: u32,
    k0: *const CSiftTournBound,
    k1: *const CSiftTournBound,
    err: *mut SiftErrBuf,
) -> bool {
    let u = [slot, g, idx];
    let kb = [k0, k1];
    // SAFETY: guarded PG helper calls `sift_tourn_push`.
    unsafe { sift_pg_topn_op(5, t, u.as_ptr().cast(), kb.as_ptr().cast_mut().cast(), kind, err) }
}

pub(super) unsafe fn push_granule(
    s: *mut TopSrc,
    t: *mut c_void,
    kind: c_int,
    pi: u32,
    pj: u32,
    g: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s.current.part` is open and covers `g`.
    unsafe {
        let p = &(*s).current;
        let nrows = (*(*p.part).dir.add(g as usize)).nrows as u32;
        let k0 = zone_bound(
            if p.keyz[0].is_null() { ptr::null() } else { p.keyz[0].add(g as usize) },
            nrows,
        );
        let k1 = if (*s).spec.nkeys > 1 {
            zone_bound(
                if p.keyz[1].is_null() { ptr::null() } else { p.keyz[1].add(g as usize) },
                nrows,
            )
        } else {
            UNKNOWN_BOUND
        };
        if eval_ruled_out((*s).ev, p.boundz.as_ptr().cast(), g, nrows) {
            (*eval_skips((*s).ev)).granules += 1;
            return;
        }
        let _ = tourn_push(
            t,
            kind,
            pi,
            g,
            pj,
            &k0,
            if (*s).spec.nkeys > 1 { &k1 } else { ptr::null() },
            err,
        );
    }
}

unsafe fn offer_device(s: *mut TopSrc, t: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: `s.dev` and `s.c.plan` are valid.
    unsafe {
        let ncand = (*s).dev.ncand as usize;
        if ncand == 0 {
            return;
        }
        let plan = &*(*(*s).c).plan;
        let mut parts = Vec::with_capacity((*s).dev.nskip.max(1) as usize);
        for i in 0..(plan.npartitions.max(0) as usize) {
            let pl = &*plan.partlists.add(i);
            for j in 0..(pl.nparts.max(0) as usize) {
                let gen_id = (*pl.parts.add(j)).part_gen;
                if sift_store_gen_skipped((*s).dev.skip, (*s).dev.nskip, gen_id) {
                    parts.push(TopNDevPart {
                        gen_id,
                        slot: i as u32,
                        idx: j as u32,
                    });
                }
            }
        }
        sort_dev_parts(&mut parts);
        let cand = (*s).dev.cand;
        let mut gens = Vec::with_capacity(ncand);
        let mut grans = Vec::with_capacity(ncand);
        for i in 0..ncand {
            let c = &*cand.add(i);
            gens.push(c.part_gen);
            grans.push(c.granule);
        }
        let mut order = vec![0u32; ncand];
        sort_dev_row_order(&gens, &grans, &mut order);
        let mut at: *const CSiftGpuCand = ptr::null();
        let mut g: CF2AggGran = core::mem::zeroed();
        let mut cur_slot = 0u32;
        for &oi in &order {
            let c = cand.add(oi as usize);
            let cr = &*c;
            if at.is_null() || (*at).part_gen != cr.part_gen || (*at).granule != cr.granule {
                let Some(pidx) = find_dev_part(&parts, cr.part_gen) else {
                    set_inv_err(err, "device read part missing from plan");
                    return;
                };
                let part = parts[pidx];
                cur_slot = part.slot;
                let _ = sift_host_pg_mcxt_reset((*s).gcx, err);
                let old = mcxt_switch((*s).gcx, err);
                if at.is_null() || (*at).part_gen != cr.part_gen {
                    let _ = sift_host_pg_mcxt_reset((*s).pcx, err);
                    let _ = mcxt_switch((*s).pcx, err);
                    (*s).px = pending(&*s, part.slot as usize, err);
                    if !err_failed(err) {
                        let _ = part_of(s, part.slot, part.idx, err);
                    }
                    let _ = mcxt_switch((*s).gcx, err);
                }
                if !err_failed(err) {
                    let _ = sift_r3_rs_f2agg_granule(
                        (*s).c.cast(),
                        (*s).current.part.cast_const().cast(),
                        cr.granule,
                        ptr::null(),
                        0,
                        ptr::addr_of_mut!(g).cast(),
                        err,
                    );
                }
                let _ = mcxt_switch(old, err);
                if err_failed(err) {
                    return;
                }
                at = c;
            }
            let row = CSiftTopNWinRow {
                key: [if cr.isnull { 0 } else { cr.key }, 0, 0, 0],
                tid: *g.tid.add(cr.row as usize),
                part_slot: cur_slot,
                local_g: cr.granule as u16,
                row_ord: cr.row as u16,
                nulls: u8::from(cr.isnull),
            };
            let _ = sift_pg_topn_op(6, t, ptr::addr_of!(row).cast(), ptr::null_mut(), 0, err);
            if err_failed(err) {
                return;
            }
        }
        let _ = sift_host_pg_mcxt_reset((*s).pcx, err);
        (*s).current.part = ptr::null_mut();
    }
}

unsafe extern "C" fn top_device_cb(src: *mut c_void, dev: *const CSiftAggTopNDevice) {
    // SAFETY: `src` is `TopSrc*`, `dev` is valid.
    unsafe { (*src.cast::<TopSrc>()).dev = *dev };
}

unsafe extern "C" fn top_seed_cb(src: *mut c_void, t: *mut c_void) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let s = src.cast::<TopSrc>();
            let plan = &*(*(*s).c).plan;
            let skips = eval_skips((*s).ev);
            let cap = sift_pg_topn_phase_and_cap(0);
            let _ = sift_pg_topn_op(4, t, ptr::null(), ptr::null_mut(), cap as c_int, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let (pp, ptp, gr) = topn_frontier_pages(cap, SIFT_SOURCE_PAGE_PARTS);
            (*s).part_page = pp;
            (*s).partition_page = ptp;
            (*s).granules = gr;
            offer_device(s, t, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let nparts = plan.npartitions.max(0) as usize;
            for i in 0..nparts {
                let mut tv_local: CSiftPartTailView = core::mem::zeroed();
                let tvp = if !plan.tails.is_null() {
                    plan.tails.cast::<CSiftPartTailView>().add(i)
                } else {
                    let _ = sift_pg_topn_op(
                        2,
                        (*(*s).c).index,
                        plan.partitions.add(i).cast(),
                        ptr::addr_of_mut!(tv_local).cast(),
                        0,
                        eb,
                    );
                    if err_failed(eb) {
                        return err_status(eb);
                    }
                    ptr::addr_of!(tv_local)
                };
                if eval_slab_wanted((*s).ev, tvp) && eval_entry_meets_keys((*s).ev, plan.partitions.add(i))
                {
                    let _ = tourn_push(t, STOK_L0_SLAB, i as u32, 0, 0, ptr::null(), ptr::null(), eb);
                    if err_failed(eb) {
                        return err_status(eb);
                    }
                }
                if (i + 1) % ((*s).partition_page as usize) == 0 {
                    let _ = sift_pg_topn_op(0, t, ptr::addr_of!(TOP_OPS).cast(), src, 0, eb);
                    if err_failed(eb) {
                        return err_status(eb);
                    }
                }
            }
            let _ = sift_pg_topn_op(0, t, ptr::addr_of!(TOP_OPS).cast(), src, 0, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            for i in 0..nparts {
                let e = plan.partitions.add(i);
                let list = &*plan.partlists.add(i);
                let mut flags = time_flags(&*s, e, eb);
                if err_failed(eb) {
                    return err_status(eb);
                }
                if i > 0 && i % ((*s).partition_page as usize) == 0 {
                    let _ = sift_pg_topn_op(0, t, ptr::addr_of!(TOP_OPS).cast(), src, 0, eb);
                    if err_failed(eb) {
                        return err_status(eb);
                    }
                }
                let mut meets_t = false;
                let _ = sift_r3_rs_f2agg_entry_meets_time(
                    (*s).c.cast(),
                    e.cast(),
                    eval_window((*s).ev).cast(),
                    &mut meets_t,
                    eb,
                );
                if err_failed(eb) {
                    return err_status(eb);
                }
                if !eval_entry_meets_keys((*s).ev, e) || !meets_t {
                    (*skips).partitions += 1;
                    continue;
                }
                if list.nparts == 0 {
                    flags = 0;
                } else if (*s).time_slot[0] >= 0
                    || ((*s).spec.nkeys > 1 && (*s).time_slot[1] >= 0)
                {
                    for j in 0..(list.nparts as usize) {
                        flags &= u32::from((*list.parts.add(j)).flags);
                    }
                }
                let is_p = patched(&*s, i, eb);
                if err_failed(eb) {
                    return err_status(eb);
                }
                let er = &*e;
                let mut k0 = if is_p {
                    UNKNOWN_BOUND
                } else {
                    lead_bound(&*s, 0, &er.key_lo, &er.key_hi)
                };
                if !k0.known {
                    k0 = time_bound(&*s, 0, flags, &er.time_min, &er.time_max);
                }
                let k1 = if (*s).spec.nkeys > 1 {
                    time_bound(&*s, 1, flags, &er.time_min, &er.time_max)
                } else {
                    UNKNOWN_BOUND
                };
                let _ = tourn_push(
                    t,
                    STOK_PARTITION,
                    i as u32,
                    0,
                    0,
                    &k0,
                    if (*s).spec.nkeys > 1 { &k1 } else { ptr::null() },
                    eb,
                );
                if err_failed(eb) {
                    return err_status(eb);
                }
            }
            SiftStatus::Ok
        });
    }
}

#[inline]
fn part_k0(s: &TopSrc, d: &CSiftPartDesc, clean: u32, has_patches: bool) -> CSiftTournBound {
    let mut k0 = if has_patches {
        UNKNOWN_BOUND
    } else {
        lead_bound(s, 0, &d.key_lo, &d.key_hi)
    };
    if !k0.known {
        k0 = time_bound(s, 0, clean & u32::from(d.flags), &d.time_min, &d.time_max);
    }
    k0
}

pub(super) unsafe fn expand_partition(
    s: *mut TopSrc,
    t: *mut c_void,
    pi: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s` and `s.c.plan` are valid.
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(2);
        let plan = &*(*(*s).c).plan;
        let list = &*plan.partlists.add(pi as usize);
        let e = plan.partitions.add(pi as usize);
        let clean = time_flags(&*s, e, err);
        let has_patches = patched(&*s, pi as usize, err);
        if err_failed(err) {
            return;
        }
        let nparts = list.nparts.max(0) as u32;
        let order_parts =
            nparts > (*s).part_page && ((!has_patches && (*s).lead_key) || (*s).time_slot[0] >= 0);
        let mut ord = Vec::with_capacity(nparts as usize);
        let o0 = (*s).spec.order[0];
        let old = mcxt_switch((*s).pcx, err);
        (*s).px = pending(&*s, pi as usize, err);
        let _ = mcxt_switch(old, err);
        if err_failed(err) {
            return;
        }
        for j in 0..nparts {
            let d = list.parts.add(j as usize);
            let mut meets_t = false;
            if !sift_store_gen_skipped((*s).dev.skip, (*s).dev.nskip, (*d).part_gen) {
                let _ = sift_r3_rs_f2agg_part_meets_time(
                    (*s).c.cast(),
                    e.cast(),
                    d.cast(),
                    eval_window((*s).ev).cast(),
                    &mut meets_t,
                    err,
                );
                if err_failed(err) {
                    return;
                }
            }
            if !meets_t || !eval_part_meets_keys((*s).ev, d) {
                (*eval_skips((*s).ev)).parts += 1;
                continue;
            }
            let (best_val, null_prio) = if order_parts {
                let k0 = part_k0(&*s, &*d, clean, has_patches);
                part_ord_key(
                    k0.known,
                    k0.all_null,
                    k0.has_null,
                    k0.min,
                    k0.max,
                    o0.desc,
                    o0.nulls_first,
                )
            } else {
                (0, 0)
            };
            ord.push(TopNPartOrd {
                best_val,
                idx: j,
                null_prio,
            });
        }
        if order_parts && ord.len() > 1 {
            sort_part_ord(&mut ord, o0.desc);
        }
        let mut p = 0usize;
        while p < ord.len() {
            let end = (p + (*s).part_page as usize).min(ord.len());
            let mut pushed = false;
            while p < end {
                let j = ord[p].idx;
                let d = &*list.parts.add(j as usize);
                let k0 = part_k0(&*s, d, clean, has_patches);
                let k1 = if (*s).spec.nkeys > 1 {
                    time_bound(&*s, 1, clean & u32::from(d.flags), &d.time_min, &d.time_max)
                } else {
                    UNKNOWN_BOUND
                };
                pushed |= tourn_push(
                    t,
                    STOK_PART,
                    pi,
                    0,
                    j,
                    &k0,
                    if (*s).spec.nkeys > 1 { &k1 } else { ptr::null() },
                    err,
                );
                if err_failed(err) {
                    return;
                }
                p += 1;
            }
            if pushed {
                let _ = sift_pg_topn_op(0, t, ptr::addr_of!(TOP_OPS).cast(), s.cast(), 0, err);
                if err_failed(err) {
                    return;
                }
            }
        }
        let _ = sift_host_pg_mcxt_reset((*s).pcx, err);
    }
}

/// Direct C-ABI export of `sift_f2_agg_topn_open` (called by `col/f2/store/ops_ext.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_topn_open` in `col/f2/agg/bridge.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_topn_open(
    estate: *mut c_void,
    spec: *const CSiftAggTopNSpec,
    in_p: *const CSiftAggInput,
    quals: *const CSiftAggVexpr,
    _clauses: *mut c_void,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    let mut opened = false;
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(3);
        pg_rs_call(ptr::null_mut(), |eb| {
            let (qcx, snap) = pg_estate_info(estate, eb);
            let cx = sift_f2agg_mcxt_create(qcx, c"sift f2 agg topn".as_ptr(), eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let old = mcxt_switch(cx, eb);
            let s = host_alloc_in(cx.cast::<HostMemCtx>(), size_of::<TopSrc>(), 8, true)
                .cast::<TopSrc>();
            (*s).cx = cx;
            (*s).spec = *spec;
            let mut c_ptr = ptr::null_mut();
            let _ = sift_r3_rs_f2agg_begin(cx.cast(), snap, (*spec).indexoid, &mut c_ptr, eb);
            if err_failed(eb) {
                let _ = mcxt_switch(old, eb);
                return err_status(eb);
            }
            (*s).c = c_ptr.cast();
            (*s).metadata = mcxt_allocated(cx, eb);
            (*s).gcx = sift_f2agg_mcxt_create(cx, c"sift f2 agg topn granule".as_ptr(), eb);
            (*s).pcx = sift_f2agg_mcxt_create(cx, c"sift f2 agg topn partition".as_ptr(), eb);
            (*s).ev = eval_new_impl(cx, (*s).c, in_p, quals, false, eb);
            if err_failed(eb) {
                let _ = mcxt_switch(old, eb);
                return err_status(eb);
            }
            let rel = &*(*(*s).c).rel;
            let defs = (*rel.schema).cols.cast::<SiftColDef>();
            let evl = eval_leaves((*s).ev, ptr::addr_of_mut!((*s).n_eval_leaves));
            (*s).nleaves = (*s).n_eval_leaves;
            ptr::copy_nonoverlapping(evl, (*s).leaves.as_mut_ptr(), (*s).nleaves.max(0) as usize);
            let f = &*(*(*s).c).f;
            for k in 0..((*spec).nkeys.max(0) as usize) {
                let lf = *rel.first.add((*spec).key[k].attno as usize);
                let d = &*defs.add(lf as usize);
                if d.lanes > 1
                    || (d.store != SIFT_COLS_INT && d.store != SIFT_COLS_F4 && d.store != SIFT_COLS_F8)
                {
                    let _ = sift_r3_rs_f2agg_end((*s).c.cast(), eb);
                    let _ = mcxt_switch(old, eb);
                    let _ = sift_host_pg_mcxt_delete(cx, eb);
                    return err_status(eb);
                }
                let did = c_int::from(d.id);
                (*s).key_leaf[k] = did;
                let nl = (*s).nleaves as usize;
                (*s).leaves[nl] = did;
                (*s).nleaves += 1;
                (*s).time_slot[k] = if c_int::from(f.spec.time_cols[0]) == did + 1 {
                    0
                } else if c_int::from(f.spec.time_cols[1]) == did + 1 {
                    1
                } else {
                    -1
                };
                if (*s).time_slot[k] >= 0 && (*spec).order[k].nulls_first {
                    let hatt = sift_agg_input_attno(in_p, (*spec).key[k].attno);
                    (*s).time_not_null[k] =
                        sift_pg_topn_op(3, (*s).c.cast(), ptr::null(), ptr::null_mut(), hatt, eb);
                    if err_failed(eb) {
                        let _ = mcxt_switch(old, eb);
                        return err_status(eb);
                    }
                }
            }
            (*s).lead_key = f.nkey > 0
                && (*s).key_leaf[0] == c_int::from(f.key_cols[0])
                && (*defs.add((*s).key_leaf[0] as usize)).store == SIFT_COLS_INT;
            (*s).lead_flags = u32::from(f.spec.sort_flags[0]);
            let _ = mcxt_switch(old, eb);
            *dst = CSiftAggTopNSource {
                ops: TOP_OPS,
                src: s.cast(),
                device: Some(top_device_cb),
                seed: Some(top_seed_cb),
                fetch: Some(top_fetch_cb),
                close: Some(top_close_cb),
                fetches: None,
                skips: eval_skips((*s).ev),
                skipped: 0,
                unsorted_f2: !(*s).lead_key,
                global_order: false,
            };
            opened = true;
            SiftStatus::Ok
        });
    }
    opened
}
