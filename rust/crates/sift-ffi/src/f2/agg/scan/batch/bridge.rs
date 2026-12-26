//! Rust migration of `src/col/f2/agg/bridge.c` (part 1):
//! ABI mirrors, parallel morsel cursor, key/time/zone pruning setup, `F2Eval` API,
//! and `sift_f2_agg_index_open`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLOP_IN;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_KEY_ORDER_MAX, SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::bridge_run::{
    batch_finish, batch_reset, bridge_close_cb, bridge_fetch_cb, bridge_next_cb, fill_rows,
};
use super::{bound_preds_rust, source_ruled_out_rust};
use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::agg_exec_f2_ffi::sip::sift_sip_probe_granule;
use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_root_ffi::{sift_f2_spec_key_sig, sift_f2_staged_index};
use crate::f2d_storage_ffi::marks_ffi::sift_f2_key_plan;
use crate::f2d_storage_ffi::prune_ffi::{
    sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted, sift_f2_part_overlaps, sift_rs_f2_key_set,
};
use crate::f2e_f2agg_ffi::card_mstats::card::CSiftPlanSnapshot;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_fill_ffi::SIFT_VEC_ALIGN;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    get_typlenbyval_pg, mcxt_switch, pg_estate_info, sift_f2_key_leaf, sift_f2agg_mcxt_create,
};
use crate::f2e_f2agg_ffi::scan_fill_ffi::scan::CSiftParPartRef;
use crate::f2e_f2agg_ffi::scan_fill_ffi::scan_setup::col_def_value_lanes;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};
use crate::flip5_agg_exec::vexpr_eval::sift_rs_vexpr_ctx_new;
use crate::r3_aex_ffi::win_partsort::{CSiftAggBatch, CSiftAggSource};
use crate::r3_agv_ffi::inset::CSiftAggInSet;
use crate::r3_apv_ffi::agg_root_ffi::CSiftAggBound;
use crate::r3_apv_ffi::vexpr_plan_ffi::{CSiftAggInCol, CSiftAggInput};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_table_arms::{sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_zones};
use crate::r3_f2as_ffi::{err_failed, err_status};

pub(crate) use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
pub(crate) const SIFT_AGG_MAX_MASKS: usize = 16;
pub(crate) use crate::f2::agg::consts::SIFT_AGG_MAX_BOUNDS;
const SIFT_AGG_MAX_INSETS: usize = 4;
use crate::f2::agg::consts::SIFT_COL_MAX_LANES;
use crate::f2::storage::abi::consts::SIFT_MANIFEST_TIME_COLS;
const SIFT_KEY_PLAN_EMPTY: u32 = 1;
pub(crate) const SIFT_PAR_PART_L0_SLAB: u16 = 1 << 0;
pub(crate) const SIFT_VET_VM: c_int = 1;
use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

/// C-ABI mirror of `SiftVexprMaskIn` (`src/agg/vexpr/vexpr.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftVexprMaskIn {
    pub bits: *const u64,
    pub valid: *const u64,
}

/// C-ABI mirror of `SiftAggSkipStats` (`src/agg/topn/topn.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CSiftAggSkipStats {
    pub partitions: u64,
    pub parts: u64,
    pub granules: u64,
}

/// C-ABI mirror of `SiftF2TimeWin` (`src/core/scan_types.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CSiftF2TimeWin {
    pub use_: [bool; SIFT_MANIFEST_TIME_COLS],
    pub _pad: [u8; 6],
    pub lo: [i64; SIFT_MANIFEST_TIME_COLS],
    pub hi: [i64; SIFT_MANIFEST_TIME_COLS],
}

/// C-ABI mirror of `SiftF2Spans` (`src/col/f2/marks.h`, 136 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftF2Spans {
    pub items: *mut [u32; 2],
    pub _inline: [u8; 128],
}

/// C-ABI mirror of `SiftSourceParState` (`src/agg/batch_source.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftSourceParState {
    pub refs: *const c_void,
    pub nrefs: u32,
    pub ref_bytes: u32,
    pub staged_dead: *const u64,
    pub nstaged: u32,
    pub next_unit: *mut u64,
}

/// C-ABI mirror of `F2MorselCursor` (`src/col/f2/agg/scan_int.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2MorselCursor {
    pub r#ref: u32,
    pub base: u64,
}

/// C-ABI mirror of `SiftAggVexpr` (`src/agg/vexpr.h`, 41616 bytes).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftAggVexpr {
    pub _prog: [u8; 40976],
    pub zone: *mut c_void,
    pub nbounds: c_int,
    pub bound: [CSiftAggBound; SIFT_AGG_MAX_BOUNDS],
    pub ninsets: c_int,
    pub inset: [CSiftAggInSet; SIFT_AGG_MAX_INSETS],
    pub nsets: c_int,
    pub _set: [u8; 96],
}

/// C-ABI mirror of `F2AggCtx` (`src/col/f2/agg/read.h`, 1336 bytes).
#[repr(C)]
pub(crate) struct CF2AggCtx {
    pub cx: *mut c_void,
    pub index: *mut c_void,
    pub heap: *mut c_void,
    pub f: *const CSiftF2Rel,
    pub schema: *const SiftColSchema,
    pub rel: *const CSiftColRelPrefix,
    pub plan: *const CSiftPlanSnapshot,
    pub snap: *mut c_void,
    pub staged_px: *const c_void,
    pub _tail: [u8; 1264],
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftColRelPrefix {
    pub _pad0: [u8; 8],
    pub schema: *const SiftColSchema,
    pub _pad1: [u8; 688],
    pub first: *const c_int,
}

/// C-ABI mirror of `F2AggPart` (`src/col/f2/agg/read.h`, 128 bytes).
#[repr(C)]
pub(crate) struct CF2AggPart {
    pub _head: [u8; 88],
    pub part: *mut c_void,
    pub dir: *mut CSiftGranuleDesc,
    pub _mid: [u8; 16],
    pub ngranules: u32,
    pub _tail: [u8; 4],
}

/// C-ABI mirror of `F2AggGran` (`src/col/f2/agg/read.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CF2AggGran {
    pub n: c_int,
    pub views: *mut CColView,
    pub tid: *mut u64,
    pub live: *mut u64,
}

const _: () = {
    assert!(size_of::<CSiftAggSkipStats>() == 24);
    assert!(size_of::<CSiftF2TimeWin>() == 40);
    assert!(size_of::<CSiftF2Spans>() == 136);
    assert!(size_of::<CSiftSourceParState>() == 40);
    assert!(size_of::<CSiftAggVexpr>() == 41616);
    assert!(offset_of!(CSiftAggVexpr, zone) == 40976);
    assert!(offset_of!(CSiftAggVexpr, nbounds) == 40984);
    assert!(offset_of!(CSiftAggVexpr, ninsets) == 41248);
    assert!(size_of::<CF2AggCtx>() == 1336);
    assert!(offset_of!(CF2AggCtx, staged_px) == 64);
    assert!(size_of::<CF2AggPart>() == 128);
    assert!(offset_of!(CF2AggPart, part) == 88);
    assert!(offset_of!(CF2AggPart, dir) == 96);
    assert!(offset_of!(CF2AggPart, ngranules) == 120);
    assert!(size_of::<CF2AggGran>() == 32);
};

#[repr(C)]
pub(super) struct F2Run {
    pub part: *mut CF2AggPart,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const c_void,
    pub l0_head: u32,
    pub cx: *mut c_void,
    pub g: u32,
    pub spans: CSiftF2Spans,
    pub nspans: c_int,
    pub span: c_int,
    pub cur: CF2AggGran,
    pub pos: c_int,
    pub live: bool,
    pub opened: bool,
    pub zones: *mut *mut SiftZone,
    pub sip_zones: *mut SiftZone,
}

#[repr(C)]
pub(crate) struct CF2Src {
    pub base: CSiftAggSource,
    pub(super) cx: *mut c_void,
    pub(super) batch_cx: *mut c_void,
    pub(super) part_cx: *mut c_void,
    pub(super) run_cx: *mut c_void,
    pub(super) gran_cx: *mut c_void,
    pub(super) c: *mut CF2AggCtx,
    pub(super) in_r: CSiftAggInput,
    pub(super) quals: CSiftAggVexpr,
    pub(super) has_quals: bool,
    pub(super) sorted: bool,
    pub(super) vctx: *mut c_void,
    pub(super) nleaves: c_int,
    pub(super) leaves:
        [c_int; SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES + SIFT_AGG_MAX_MASKS + SIFT_KEY_ORDER_MAX],
    pub(super) leaf: [c_int; SIFT_AGG_MAX_COLS],
    pub(super) mleaf: [c_int; SIFT_AGG_MAX_MASKS],
    pub(super) bound_leaf: [c_int; SIFT_AGG_MAX_BOUNDS],
    pub(super) sip_leaf: c_int,
    pub(super) win: CSiftF2TimeWin,
    pub(super) keys: [u8; 1816],
    pub(super) keyplan: [u8; 1368],
    pub(super) possible: bool,
    pub(super) skips: CSiftAggSkipStats,
    pub(super) pi: c_int,
    pub(super) runs: *mut F2Run,
    pub(super) nruns: c_int,
    pub(super) heap: *mut c_int,
    pub(super) nheap: c_int,
    pub(super) heap_ready: bool,
    pub(super) cur_run: c_int,
    pub(super) vec: [CSiftVec; SIFT_AGG_MAX_COLS],
    pub(super) data: [*mut c_void; SIFT_AGG_MAX_COLS],
    pub(super) valid: [*mut u64; SIFT_AGG_MAX_COLS],
    pub(super) nan: [*mut u64; SIFT_AGG_MAX_COLS],
    pub(super) has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub(super) typlen: [i16; SIFT_AGG_MAX_COLS],
    pub(super) typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub(super) masks: [CSiftVexprMaskIn; SIFT_AGG_MAX_MASKS],
    pub(super) mbits: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub(super) mvalid: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub(super) live_mask: [u64; VEC_WORDS],
    pub(super) mask: [u64; VEC_WORDS],
    pub(super) tag: [u64; VEC_LEN],
    pub(super) batch_why: c_int,
    pub(super) batch_vet: bool,
    pub(super) par: *const CSiftSourceParState,
    pub(super) par_cur: CF2MorselCursor,
    pub(super) par_run: F2Run,
    pub(super) par_e: CSiftPartitionEntry,
    pub(super) par_d: CSiftPartDesc,
    pub(super) par_px_part: u64,
    pub(super) par_px: *const c_void,
    pub(super) par_have_px: bool,
}

#[inline]
pub(crate) const fn agg_in_vec(
    ic: &CSiftAggInCol,
    data: *mut c_void,
    valid: *mut u64,
    nan: *const u64,
    n: u16,
    typlen: i16,
    typbyval: bool,
) -> CSiftVec {
    let datum = ic.r#type == SVEC_DATUM;
    CSiftVec {
        data,
        valid,
        sel: ptr::null_mut(),
        len: n,
        all_valid: false,
        dense: true,
        r#type: ic.r#type,
        scale: ic.scale,
        nan,
        dict: ptr::null(),
        typid: if datum { ic.typid } else { 0 },
        typlen: if datum { typlen } else { 0 },
        typbyval: datum && typbyval,
    }
}

/// Lock-free work-stealing parallel morsel claim (`sift_f2_agg_morsel_next`).
///
/// # Safety
/// `c`, `par`, and `g` must be valid pointers.
pub(crate) unsafe fn morsel_next_impl(
    c: *mut CF2MorselCursor,
    par: *const CSiftSourceParState,
    g: *mut u32,
) -> *const CSiftParPartRef {
    // SAFETY: `par.next_unit` is an atomic u64 in DSM; `par.refs` covers `par.nrefs`.
    unsafe {
        let atom = &*(*par).next_unit.cast::<AtomicU64>();
        let u = atom.fetch_add(1, Ordering::Relaxed);
        let nrefs = (*par).nrefs;
        let stride = (*par).ref_bytes as usize;
        while (*c).r#ref < nrefs {
            let pref = (*par)
                .refs
                .cast::<u8>()
                .add(((*c).r#ref as usize) * stride)
                .cast::<CSiftParPartRef>();
            let ng = u64::from((*pref).ngranules);
            if u < (*c).base + ng {
                *g = (u - (*c).base) as u32;
                return pref;
            }
            (*c).base += ng;
            (*c).r#ref += 1;
        }
        ptr::null()
    }
}

#[inline]
pub(super) fn par_part_entry(pref: &CSiftParPartRef) -> CSiftPartitionEntry {
    // SAFETY: `CSiftPartitionEntry` is a C POD struct.
    let mut e: CSiftPartitionEntry = unsafe { core::mem::zeroed() };
    e.part_id = pref.part_id;
    e.key_lo = pref.key_lo;
    e.l0_slab_blk = pref.l0_slab_blk;
    e.pend_del_blk = pref.pend_del_blk;
    e.flags = pref.entry_flags;
    e.manifest_gen = pref.manifest_gen;
    e.manifest_blk = pref.manifest_blk;
    e
}

#[inline]
const fn elem_size(t: u32) -> usize {
    match t {
        SVEC_I32 => size_of::<i32>(),
        SVEC_BOOL => size_of::<u8>(),
        SVEC_STRVIEW => size_of::<CSiftStrView>(),
        _ => size_of::<i64>(),
    }
}

#[inline]
unsafe fn alloc_bm(cx: *mut HostMemCtx) -> *mut u64 {
    // SAFETY: allocates a zeroed `VEC_WORDS` bitmap in `cx`.
    unsafe { host_alloc_in(cx, VEC_WORDS * size_of::<u64>(), SIFT_VEC_ALIGN, true).cast::<u64>() }
}

pub(super) unsafe fn load_run_zones(
    s: *mut CF2Src,
    r: *mut F2Run,
    owner: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `r.part`, `owner` are valid.
    unsafe {
        let nb = (*s).quals.nbounds.max(0) as usize;
        (*r).zones = host_alloc_in(
            owner.cast::<HostMemCtx>(),
            nb.max(1) * size_of::<*mut SiftZone>(),
            8,
            true,
        )
        .cast::<*mut SiftZone>();
        for b in 0..nb {
            let mut zout = ptr::null_mut();
            let _ = sift_r3_rs_f2agg_zones(
                (*s).c.cast(),
                (*r).part.cast(),
                (*s).bound_leaf[b],
                &mut zout,
                err,
            );
            if err_failed(err) {
                return;
            }
            *(*r).zones.add(b) = zout.cast();
        }
        if (*s).sip_leaf >= 0 {
            let mut zout = ptr::null_mut();
            let _ = sift_r3_rs_f2agg_zones(
                (*s).c.cast(),
                (*r).part.cast(),
                (*s).sip_leaf,
                &mut zout,
                err,
            );
            (*r).sip_zones = zout.cast();
        }
    }
}

pub(super) unsafe fn granule_skipped(s: *mut CF2Src, r: *const F2Run, g: u32) -> bool {
    // SAFETY: `r.part` covers granule `g`.
    unsafe {
        let nrows = (*(*(*r).part).dir.add(g as usize)).nrows as u32;
        if eval_ruled_out(s, (*r).zones.cast(), g, nrows) {
            return true;
        }
        if !(*r).sip_zones.is_null() {
            let sz = &*(*r).sip_zones.add(g as usize);
            if (sz.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
                && !sift_sip_probe_granule(
                    (*s).in_r.sip.cast(),
                    sz.min_bits as i64,
                    sz.max_bits as i64,
                    (*s).in_r.sip_stats.cast(),
                )
            {
                return true;
            }
        }
        false
    }
}

unsafe fn key_set_init(s: *mut CF2Src, err: *mut SiftErrBuf) {
    // SAFETY: `s.c.f` and `s.quals` are valid.
    unsafe {
        let f = &*(*(*s).c).f;
        let mut preds = [SiftColPred {
            col: 0,
            op: 0,
            nvals: 0,
            vals: ptr::null(),
            collid: 0,
            exc_pass: false,
        }; 3 * SIFT_AGG_MAX_BOUNDS + SIFT_AGG_MAX_INSETS];
        let mut vals: [SiftColValue; 3 * SIFT_AGG_MAX_BOUNDS] = core::mem::zeroed();
        let mut n = if f.nkey > 0 {
            bound_preds_rust(
                (*s).quals.bound.as_ptr(),
                (*s).bound_leaf.as_ptr(),
                (*s).quals.nbounds,
                preds.as_mut_ptr(),
                vals.as_mut_ptr(),
            ) as usize
        } else {
            0
        };
        if f.nkey > 0 {
            for i in 0..((*s).quals.ninsets.max(0) as usize) {
                let inset = &(*s).quals.inset[i];
                let leaf = (*s).leaf[inset.slot as usize];
                for k in 0..(f.nkey as usize) {
                    if leaf == c_int::from(f.key_cols[k]) {
                        let nv = inset.n.max(0) as usize;
                        let values = host_alloc_in(
                            ptr::null_mut(),
                            nv.max(1) * size_of::<SiftColValue>(),
                            8,
                            true,
                        )
                        .cast::<SiftColValue>();
                        for j in 0..nv {
                            (*values.add(j)).v = SiftColValUnion {
                                i: *inset.vals.add(j),
                            };
                        }
                        preds[n] = SiftColPred {
                            col: leaf,
                            op: SIFT_COLOP_IN,
                            nvals: inset.n,
                            vals: values,
                            collid: 0,
                            exc_pass: false,
                        };
                        n += 1;
                        break;
                    }
                }
            }
        }
        let mut poss = false;
        let _ = sift_rs_f2_key_set(
            (*(*s).c).index,
            (*(*s).c).f.cast(),
            preds.as_ptr().cast(),
            n as c_int,
            (*s).keys.as_mut_ptr().cast(),
            &mut poss,
            err,
        );
        if !err_failed(err) {
            sift_f2_key_plan(
                (*(*s).c).f.cast(),
                (*(*(*s).c).schema).cols.cast(),
                preds.as_ptr().cast(),
                n as c_int,
                (*s).keys.as_mut_ptr().cast(),
                (*s).keyplan.as_mut_ptr().cast(),
            );
            let kp_state = *(*s).keyplan.as_ptr().cast::<u32>();
            (*s).possible = poss && kp_state != SIFT_KEY_PLAN_EMPTY;
        }
        for p in preds.iter().take(n) {
            if p.op == SIFT_COLOP_IN {
                host_free_ptr(p.vals.cast_mut().cast());
            }
        }
    }
}

pub(crate) unsafe fn eval_entry_meets_keys(
    s: *const CF2Src,
    e: *const CSiftPartitionEntry,
) -> bool {
    // SAFETY: `s` and `e` are valid.
    unsafe { (*s).possible && sift_f2_entry_overlaps(e.cast(), (*s).keys.as_ptr().cast()) }
}

pub(crate) unsafe fn eval_part_meets_keys(s: *const CF2Src, d: *const CSiftPartDesc) -> bool {
    // SAFETY: `s` and `d` are valid.
    unsafe { (*s).possible && sift_f2_part_overlaps(d.cast(), (*s).keys.as_ptr().cast()) }
}

pub(crate) unsafe fn eval_slab_wanted(s: *const CF2Src, tv: *const CSiftPartTailView) -> bool {
    // SAFETY: `s` and `tv` are valid.
    unsafe {
        if !(*s).possible {
            return false;
        }
        let f = &*(*(*s).c).f;
        let sig = sift_f2_spec_key_sig(ptr::from_ref(&f.spec).cast());
        sift_f2_l0_bounds_wanted(
            tv.cast(),
            (*s).keys.as_ptr().cast(),
            ptr::addr_of!((*s).win).cast(),
            sig,
        )
    }
}

pub(crate) unsafe fn eval_skips(s: *mut CF2Src) -> *mut CSiftAggSkipStats {
    // SAFETY: `s` is valid.
    unsafe { ptr::addr_of_mut!((*s).skips) }
}

pub(crate) unsafe fn eval_leaves(s: *const CF2Src, n: *mut c_int) -> *const c_int {
    // SAFETY: `s` and `n` are valid.
    unsafe {
        *n = (*s).nleaves;
        (*s).leaves.as_ptr()
    }
}

pub(crate) unsafe fn eval_window(s: *const CF2Src) -> *const CSiftF2TimeWin {
    // SAFETY: `s` is valid.
    unsafe { ptr::addr_of!((*s).win) }
}

pub(crate) unsafe fn eval_bound_leaf(s: *const CF2Src, b: c_int) -> c_int {
    // SAFETY: `b` is in bounds of `bound_leaf`.
    unsafe { (*s).bound_leaf[b as usize] }
}

pub(crate) unsafe fn eval_nbounds(s: *const CF2Src) -> c_int {
    // SAFETY: `s` is valid.
    unsafe { (*s).quals.nbounds }
}

pub(crate) unsafe fn eval_ruled_out(
    s: *const CF2Src,
    zones: *const *const SiftZone,
    g: u32,
    nrows: u32,
) -> bool {
    // SAFETY: forwards validated arrays to `source_ruled_out_rust`.
    unsafe {
        source_ruled_out_rust(
            (*s).quals.bound.as_ptr(),
            (*s).quals.nbounds,
            zones,
            g,
            nrows,
        )
    }
}

unsafe fn leaves_of(s: *mut CF2Src, r: &CSiftColRelPrefix, f: &CSiftF2Rel) {
    // SAFETY: `s`, `r`, `f` are valid.
    unsafe {
        let defs = (*r.schema).cols.cast::<SiftColDef>();
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            let ic = &(*s).in_r.col[i];
            let first_leaf = *r.first.add(ic.attno as usize);
            let lanes = if ic.r#type == SVEC_DATUM {
                col_def_value_lanes(&*defs.add(first_leaf as usize))
            } else {
                1
            };
            (*s).leaf[i] = first_leaf;
            for k in 0..lanes {
                let nl = (*s).nleaves as usize;
                (*s).leaves[nl] = first_leaf + k;
                (*s).nleaves += 1;
            }
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            let im = &(*s).in_r.mask[m];
            let lf = if im.key.is_null() {
                *r.first.add(im.attno as usize)
            } else {
                let klen = core::ffi::CStr::from_ptr(im.key).to_bytes().len();
                sift_f2_key_leaf(
                    ptr::from_ref(f).cast(),
                    c_int::from(im.attno),
                    im.key,
                    klen as c_int,
                )
            };
            (*s).mleaf[m] = lf;
            let nl = (*s).nleaves as usize;
            (*s).leaves[nl] = lf;
            (*s).nleaves += 1;
        }
        if (*s).sorted {
            for k in 0..(f.nkey as usize) {
                let nl = (*s).nleaves as usize;
                (*s).leaves[nl] = c_int::from(f.key_cols[k]);
                (*s).nleaves += 1;
            }
        }
        for b in 0..((*s).quals.nbounds.max(0) as usize) {
            (*s).bound_leaf[b] = (*s).leaf[(*s).quals.bound[b].slot as usize];
        }
        (*s).sip_leaf = if !(*s).in_r.sip.is_null()
            && (*s).in_r.sip_slot >= 0
            && (*s).in_r.sip_slot < (*s).in_r.ncols
        {
            (*s).leaf[(*s).in_r.sip_slot as usize]
        } else {
            -1
        };
    }
}

unsafe fn time_window_init(s: *mut CF2Src) {
    // SAFETY: `s.c.f` and `s.quals` are valid.
    unsafe {
        let f = &*(*(*s).c).f;
        for b in 0..((*s).quals.nbounds.max(0) as usize) {
            let bd = &(*s).quals.bound[b];
            for t in 0..SIFT_MANIFEST_TIME_COLS {
                if c_int::from(f.spec.time_cols[t]) != (*s).bound_leaf[b] + 1 {
                    continue;
                }
                (*s).win.use_[t] = true;
                if bd.has_lo {
                    (*s).win.lo[t] = (*s).win.lo[t].max(bd.lo);
                }
                if bd.has_hi {
                    (*s).win.hi[t] = (*s).win.hi[t].min(bd.hi);
                }
            }
        }
    }
}

pub(crate) unsafe fn eval_new_impl(
    cx: *mut c_void,
    c: *mut CF2AggCtx,
    in_p: *const CSiftAggInput,
    quals: *const CSiftAggVexpr,
    sorted: bool,
    err: *mut SiftErrBuf,
) -> *mut CF2Src {
    // SAFETY: allocates `CF2Src` in `cx` and initializes vectors and key bounds.
    unsafe {
        let old = mcxt_switch(cx, err);
        let hcx = cx.cast::<HostMemCtx>();
        let s = host_alloc_in(hcx, size_of::<CF2Src>(), 8, true).cast::<CF2Src>();
        if s.is_null() {
            let _ = mcxt_switch(old, err);
            return ptr::null_mut();
        }
        (*s).cx = cx;
        (*s).batch_cx = sift_f2agg_mcxt_create(cx, c"sift f2 agg batch".as_ptr(), err);
        (*s).part_cx = sift_f2agg_mcxt_create(cx, c"sift f2 agg partition".as_ptr(), err);
        (*s).in_r = *in_p;
        (*s).sorted = sorted;
        if !quals.is_null() {
            ptr::copy_nonoverlapping(quals, ptr::addr_of_mut!((*s).quals), 1);
            (*s).has_quals = true;
        }
        (*s).c = c;
        let mut vctx = ptr::null_mut();
        let _ = sift_rs_vexpr_ctx_new(hcx, &mut vctx, err);
        (*s).vctx = vctx.cast();
        if !err_failed(err) {
            leaves_of(s, &*(*c).rel, &*(*c).f);
        }
        for t in 0..SIFT_MANIFEST_TIME_COLS {
            (*s).win.lo[t] = i64::MIN;
            (*s).win.hi[t] = i64::MAX;
        }
        if !err_failed(err) {
            time_window_init(s);
            key_set_init(s, err);
        }
        if !err_failed(err) {
            for i in 0..((*in_p).ncols.max(0) as usize) {
                let ic = &(*in_p).col[i];
                if ic.r#type == SVEC_DATUM {
                    get_typlenbyval_pg(ic.typid, &mut (*s).typlen[i], &mut (*s).typbyval[i], err);
                    if err_failed(err) {
                        break;
                    }
                }
                (*s).data[i] = host_alloc_in(
                    hcx,
                    (VEC_LEN + SIFT_VEC_PAD) * elem_size(ic.r#type),
                    SIFT_VEC_ALIGN,
                    true,
                );
                (*s).valid[i] = alloc_bm(hcx);
                (*s).nan[i] = alloc_bm(hcx);
            }
            for m in 0..((*in_p).nmasks.max(0) as usize) {
                (*s).mbits[m] = alloc_bm(hcx);
                (*s).mvalid[m] = alloc_bm(hcx);
            }
        }
        let _ = mcxt_switch(old, err);
        s
    }
}

pub(crate) unsafe fn eval_rows_impl(
    s: *mut CF2Src,
    g: &CF2AggGran,
    cand: *const u64,
    pass: *mut u64,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `s`, `g`, `cand`, `pass` are valid for `g.n`.
    unsafe {
        let mut total = 0u32;
        let total_words = (g.n.max(0) as usize).div_ceil(64);
        ptr::write_bytes(pass, 0, total_words);
        let mut r0: c_int = 0;
        while r0 < g.n {
            let n = (VEC_LEN as c_int).min(g.n - r0);
            let words = (n as usize).div_ceil(64);
            let w0 = (r0 as usize) / 64;
            let mut any = 0u64;
            for w in 0..words {
                any |= *cand.add(w0 + w);
            }
            if any == 0 {
                r0 += VEC_LEN as c_int;
                continue;
            }
            batch_reset(s, err);
            if err_failed(err) {
                return 0;
            }
            (*s).batch_vet = !g.tid.is_null();
            fill_rows(s, g, r0, n, 0, false, err);
            if err_failed(err) {
                return 0;
            }
            (*s).live_mask.fill(0);
            ptr::copy_nonoverlapping(cand.add(w0), (*s).live_mask.as_mut_ptr(), words);
            if (n & 63) != 0 {
                (*s).live_mask[(n as usize) / 64] &= (1u64 << (n & 63)) - 1;
            }
            let mut b = CSiftAggBatch {
                n: 0,
                col: ptr::null(),
                masks: ptr::null(),
                mask: ptr::null(),
                tag: ptr::null(),
                raises: ptr::null(),
            };
            if batch_finish(s, n, &mut b, err) {
                ptr::copy_nonoverlapping((*s).mask.as_ptr(), pass.add(w0), words);
                for w in 0..words {
                    total += (*s).mask[w].count_ones();
                }
            }
            if err_failed(err) {
                return 0;
            }
            r0 += VEC_LEN as c_int;
        }
        total
    }
}

/// Direct C-ABI export of `sift_f2_agg_index_open` (called by `f2as_store_hooks.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_index_open` in `col/f2/agg/bridge.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_index_open(
    estate: *mut c_void,
    in_p: *const CSiftAggInput,
    quals: *const CSiftAggVexpr,
    sorted: bool,
) -> *mut CSiftAggSource {
    let mut out = ptr::null_mut();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let (qcx, snap) = pg_estate_info(estate, eb);
            let cx = sift_f2agg_mcxt_create(qcx, c"sift f2 agg source".as_ptr(), eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let mut c_ptr = ptr::null_mut();
            let _ = sift_r3_rs_f2agg_begin(cx.cast(), snap, (*in_p).indexoid, &mut c_ptr, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let c = c_ptr.cast::<CF2AggCtx>();
            if !(*in_p).par.is_null() {
                let par = &*(*in_p).par.cast::<CSiftSourceParState>();
                let old = mcxt_switch(cx, eb);
                (*c).staged_px = sift_f2_staged_index(par.staged_dead, par.nstaged as c_int);
                let _ = mcxt_switch(old, eb);
            }
            let s = eval_new_impl(cx, c, in_p, quals, sorted, eb);
            if err_failed(eb) || s.is_null() {
                return err_status(eb);
            }
            (*s).par = (*in_p).par.cast();
            (*s).base = CSiftAggSource {
                next: Some(bridge_next_cb),
                skip: None,
                fetch: Some(bridge_fetch_cb),
                close: Some(bridge_close_cb),
                _pad: [0; 2],
            };
            out = ptr::addr_of_mut!((*s).base);
            err_status(eb)
        });
    }
    out
}
