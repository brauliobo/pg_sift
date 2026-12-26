//! Direct C-ABI exports and thin worker-thread runners for `src/agg/par/pin_pg.c`
//! (`star`, `unnest`, `tseries_run`, `pinrun`, `qual`), backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::par::exec_helpers`.

use crate::agg::exec::par::group::SIFT_ARENA_ALIGN;
use crate::agg::exec::par::group::SIFT_PAR_GROUP_MAX_KEYS;
use crate::agg::exec::par::winpart::SIFT_ERR_SERIAL;
use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::agg::exec::par::wordsink::SIFT_ERR_ARENA_FULL;
use crate::agg::exec::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::agg::exec::spill::rows_abi::SIFT_VEC_PAD;
use crate::agg::exec::sweep::state::SDB_OK;
use crate::agg2_planner_ffi::star_abi::SAGG_J_INNER_EQUI;
use crate::agg2_planner_ffi::star_abi::SAGG_J_LEFT_EQUI;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_DIM;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_ELEM;
use crate::core_runtime::shm_par::sift_err_fill;
use crate::r3_apv_ffi::par_compute::{par_arena_full, par_rows_array, sift_rs_pin_fit_threads};
use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use core::slice;

use sift_agg_exec::par::exec_helpers::extract_active_u16;
use sift_agg_exec::par::threads_pack::prep_ts_bin_slice;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::spec::{CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec, SVEC_I64};
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::derive::CColView;
use crate::agg::exec::par::group_key::CSiftParGroupSpec;
use crate::agg::exec::par::tseries::{
    CSiftErr, CSiftParCol, CSiftParGroupBatch, CSiftTsKey, sift_tseries_batch,
};
use crate::agg::exec::par::wordsink::{CSiftParWordShape, sift_par_word_shape};
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::win::datebin::sift_datebin_batch;
use crate::agg::exec::win::tseries::CSiftDateBin;
use crate::agg::exec::{
    common::agg_class_of_oid,
    consts::{
        INT2OID, INT4OID, SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_SUM,
    },
};
use crate::agg2_planner_ffi::CSiftArrayLayout;
use crate::agg2_planner_ffi::unnest_core::{
    CSiftUnnestCursor, CSiftUnnestIn, sift_unnest_done, sift_unnest_expand,
};
use crate::c_host::sift_host_limit_get;

use crate::agg::exec::consts::SIFT_PAR_WORD_AGGS;
use crate::agg::exec::consts::SIFT_TS_LEAVES_MAX;
pub(crate) const SIFT_PIN_ACTIVE_WORDS: usize = 130;
pub(crate) const SIFT_PIN_POINT_ROWS_MAX: u32 = 2048;
const SIFT_UN_COLS_MAX: usize = 16;
const SIFT_UN_ELEMS_MAX: usize = 16;
const SIFT_UN_BATCH: u32 = 1024;

/// Full C-ABI mirror of `SiftTsShape` (`src/agg/par/tseries.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTsShapeFull {
    pub nk: c_int,
    pub key: [CSiftTsKey; SIFT_PAR_GROUP_MAX_KEYS],
    pub nsum: c_int,
    pub sum_at: [c_int; SIFT_PAR_GROUP_MAX_SUM as usize],
    pub ncount: c_int,
    pub count_at: [c_int; SIFT_PAR_GROUP_MAX_SUM as usize],
    pub ncols: c_int,
    pub gs: CSiftParGroupSpec,
}

/// C-ABI mirror of `SiftUnSlot` (`src/agg/par/unnest.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftUnSlot {
    pub n: u32,
    pub nelems: u32,
    pub ncols: c_int,
    pub nel: c_int,
    pub col: [CSiftVec; SIFT_UN_COLS_MAX],
    pub elem: [CSiftVec; SIFT_UN_ELEMS_MAX],
    pub emask: *const u64,
    pub mask: [u64; VEC_WORDS],
    pub doc_valid: [u64; VEC_WORDS],
    pub lengths: [u32; VEC_LEN],
    pub offsets: [u32; VEC_LEN + 1],
    pub block_off: [u32; VEC_LEN / 64 + 1],
    pub data: [*mut c_void; SIFT_UN_COLS_MAX],
    pub valid: [*mut u64; SIFT_UN_COLS_MAX],
    pub edata: [*mut c_void; SIFT_UN_ELEMS_MAX],
    pub evalid: [*mut u64; SIFT_UN_ELEMS_MAX],
    pub ebits: *mut u64,
    pub strings: *mut c_void,
}

use crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::{
    sift_pin_memo_new, sift_pin_slot_filter_a, sift_pin_slot_nrows, sift_pin_slot_view_a,
};

#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec.cast(), c.cast()) }
}

#[inline]
unsafe fn sift_par_words_halted(w: *const c_void) -> bool {
    unsafe { crate::agg::exec::abi::handles::sift_par_words_halted(w.cast()) }
}

#[inline]
pub(crate) unsafe fn arena_alloc(a: *mut CSiftArena, n: usize, align: usize) -> *mut u8 {
    // SAFETY: mirrors `sift_arena_alloc` in `src/core/par/arena.h`.
    unsafe {
        let ar = &mut *a;
        let addr = (ar.base as usize).wrapping_add(ar.used);
        let pad = addr.wrapping_neg() & (align - 1);
        let rem = ar.cap.saturating_sub(ar.used);
        if pad > rem || n > rem - pad {
            return ptr::null_mut();
        }
        let off = ar.used + pad;
        ar.used = off + n;
        if ar.used > ar.high_water {
            ar.high_water = ar.used;
        }
        ar.base.add(off)
    }
}

/* ---- 1. Direct exports for star & unnest shapes / pair expansion ---- */

/// Direct C-ABI export of `sift_par_star_shape` (`src/agg/par/star.h`).
///
/// # Safety
/// `sp` and `sh` must point to valid structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_star_shape(
    sp: *const CSiftAggSpec,
    sh: *mut CSiftParWordShape,
) -> bool {
    if sp.is_null() || sh.is_null() {
        return false;
    }
    // SAFETY: `sp` and `sh` are valid; zeros `sh` and checks star-shape preconditions.
    unsafe {
        ptr::write_bytes(sh, 0, 1);
        let s = &*sp;
        if s.ext.is_null() || s.nfcols != 0 {
            return false;
        }
        let x = &*s.ext;
        if x.unnest || x.ndims < 1 || !x.kexpr.is_null() || !x.jexpr.is_null() || !x.resid.is_null()
        {
            return false;
        }
        let nd = x.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
        for d in 0..nd {
            let m = x.dim[d].mode;
            if (m != SAGG_J_INNER_EQUI && m != SAGG_J_LEFT_EQUI) || !x.on[d].is_null() {
                return false;
            }
        }
        sift_par_word_shape(sp.cast(), SAGG_SRC_DIM, false, sh.cast())
    }
}

/// Direct C-ABI export of `sift_par_unnest_shape` (`src/agg/par/unnest.h`).
///
/// # Safety
/// `spec` and `sh` must point to valid structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_unnest_shape(
    spec: *const CSiftAggSpec,
    sh: *mut CSiftParWordShape,
) -> bool {
    if spec.is_null() || sh.is_null() {
        return false;
    }
    // SAFETY: `spec` and `sh` are valid.
    unsafe {
        ptr::write_bytes(sh, 0, 1);
        let s = &*spec;
        if s.ext.is_null() {
            return false;
        }
        let x = &*s.ext;
        x.unnest && x.ndims == 0 && sift_par_word_shape(spec.cast(), SAGG_SRC_ELEM, true, sh.cast())
    }
}

/// Direct C-ABI export of `sift_un_slot_pairs` (`src/agg/par/unnest.h`).
///
/// # Safety
/// `p` and `sl` must be valid; `halt` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_slot_pairs(
    p: *mut c_void,
    sl: *const CSiftUnSlot,
    left: bool,
    halt: *const c_void,
) {
    if p.is_null() || sl.is_null() {
        return;
    }
    // SAFETY: runs pure unnest expand + emit loop on worker thread (`sift_un_pairs_emit` uses word sink).
    unsafe {
        let s = &*sl;
        let lay = CSiftArrayLayout {
            n_parents: s.n,
            n_elems: s.nelems,
            block_elem_off: s.block_off.as_ptr(),
            lengths: s.lengths.as_ptr(),
            offsets: s.offsets.as_ptr(),
        };
        let input = CSiftUnnestIn {
            lay: &lay,
            parent_mask: s.mask.as_ptr(),
            elem_mask: s.emask,
            poison: ptr::null(),
            doc_valid: s.doc_valid.as_ptr(),
            left,
        };
        let mut cur = CSiftUnnestCursor::default();
        let mut none = [0u64; VEC_WORDS];
        let pidx = crate::unnest_pg::pairs::un_pairs_pidx(p);
        let eidx = crate::unnest_pg::pairs::un_pairs_eidx(p);
        while !sift_unnest_done(&input, &cur) && (halt.is_null() || !sift_par_words_halted(halt)) {
            let m = sift_unnest_expand(
                &input,
                &mut cur,
                pidx,
                eidx,
                SIFT_UN_BATCH,
                none.as_mut_ptr(),
            );
            if m > 0 {
                crate::unnest_pg::pairs::un_pairs_emit(p, s.col.as_ptr(), s.elem.as_ptr(), m);
            }
        }
    }
}

/* ---- 2. Direct exports for tseries shape, fill, and pin_slot_cols ---- */

#[inline]
const fn ts_plain(c: &CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR && c.derive == 0 && c.jleaf == 0 && c.scale == 0 && c.attno > 0
}

#[inline]
fn ts_add_leaf(leaves: &mut [c_int], nleaves: &mut c_int, lf: c_int) -> c_int {
    let n = (*nleaves).max(0) as usize;
    for (i, &v) in leaves.iter().enumerate().take(n) {
        if v == lf {
            return i as c_int;
        }
    }
    if n >= leaves.len() {
        return -1;
    }
    leaves[n] = lf;
    *nleaves += 1;
    n as c_int
}

/// Validates and builds `SiftTsShape` and `leaf[..nleaves]` from `sp` (`ts_shape` in `pin_pg.c`).
///
/// # Safety
/// `sp`, `sh_out`, `leaves_out`, `nleaves_out` must be valid; `first` may be null.
pub(crate) unsafe fn sift_rs_par_ts_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh_out: *mut CSiftTsShapeFull,
    leaves_out: *mut c_int,
    nleaves_out: *mut c_int,
) -> bool {
    if sp.is_null() || sh_out.is_null() || leaves_out.is_null() || nleaves_out.is_null() {
        return false;
    }
    // SAFETY: `sp` is valid; output buffers cover `SIFT_TS_LEAVES_MAX`.
    unsafe {
        ptr::write_bytes(sh_out, 0, 1);
        *nleaves_out = 0;
        let s = &*sp;
        let max_keys =
            sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64)
                as c_int;
        let max_sums =
            sift_host_limit_get(c"par_group_sums".as_ptr(), SIFT_PAR_GROUP_MAX_SUM as i64) as c_int;
        if s.is_table
            || s.nparts != 0
            || !s.ext.is_null()
            || s.rows
            || s.nsets != 0
            || s.nbins < 1
            || s.nderive != 0
            || s.nfcols != 0
            || s.nfilters != 0
            || s.lock_k != 0
            || s.affine
            || !s.jsonqual.is_null()
            || !s.vqual.is_null()
            || s.text_indexoid != 0
            || s.naggs < 1
            || s.naggs > SIFT_PAR_WORD_AGGS as i32
            || s.topk != 0
            || s.nkeys < 1
            || s.nkeys > max_keys
        {
            return false;
        }
        let sh = &mut *sh_out;
        let leaves = slice::from_raw_parts_mut(leaves_out, SIFT_TS_LEAVES_MAX);
        let nl = &mut *nleaves_out;
        let keys = opt_slice(s.key, s.nkeys as usize);
        sh.nk = s.nkeys;
        for (i, c) in keys.iter().enumerate() {
            let cl = agg_class_of_oid(c.typid);
            if !ts_plain(c) || (cl != SAGG_C_I32 && cl != SAGG_C_I64) || sift_agg_key_generic(sp, c)
            {
                return false;
            }
            let lf = if first.is_null() {
                0
            } else {
                *first.add(c.attno as usize)
            };
            let at = ts_add_leaf(leaves, nl, lf);
            if at < 0 {
                return false;
            }
            sh.key[i].at = at;
        }
        let bins = &s.bin[..s.nbins.clamp(0, 32) as usize];
        for b in bins {
            let k = &mut sh.key[b.key as usize];
            k.binned = true;
            k.bin = CSiftDateBin {
                stride_us: b.stride_us,
                origin: b.origin,
                date_source: b.date_source,
                out_date: b.out_date,
                stride_status: b.status,
            };
        }
        let aggs = opt_slice(s.agg, s.naggs as usize);
        for a in aggs {
            if a.fclause != 0 || a.nxcols != 0 {
                return false;
            }
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            if !ts_plain(&a.arg) {
                return false;
            }
            let lf = if first.is_null() {
                0
            } else {
                *first.add(a.arg.attno as usize)
            };
            if a.kind == SAGG_COUNT {
                if sh.ncount >= max_sums {
                    return false;
                }
                let at = ts_add_leaf(leaves, nl, lf);
                if at < 0 {
                    return false;
                }
                sh.count_at[sh.ncount as usize] = at;
                sh.ncount += 1;
            } else if (a.kind == SAGG_SUM || a.kind == SAGG_AVG)
                && (a.arg.typid == INT2OID || a.arg.typid == INT4OID)
                && sh.nsum < max_sums
            {
                let at = ts_add_leaf(leaves, nl, lf);
                if at < 0 {
                    return false;
                }
                sh.sum_at[sh.nsum as usize] = at;
                sh.nsum += 1;
            } else {
                return false;
            }
        }
        sh.ncols = *nl;
        sh.gs.nk = sh.nk as u8;
        sh.gs.nsum = sh.nsum as u8;
        true
    }
}

/// Direct C-ABI export of `sift_agg_tseries_wanted` (`src/agg/par/tseries_run.h`).
///
/// # Safety
/// `sp` must be valid.
pub unsafe extern "C" fn sift_agg_tseries_wanted(sp: *const CSiftAggSpec) -> bool {
    let mut sh = core::mem::MaybeUninit::<CSiftTsShapeFull>::zeroed();
    let mut leaves = [0; SIFT_TS_LEAVES_MAX];
    let mut nl: c_int = 0;
    // SAFETY: passes valid stack outputs to `sift_rs_par_ts_shape`.
    unsafe {
        sift_rs_par_ts_shape(
            sp,
            ptr::null(),
            sh.as_mut_ptr(),
            leaves.as_mut_ptr(),
            &mut nl,
        )
    }
}

/// Direct C-ABI export of `sift_agg_pin_wanted` (`src/agg/par/pinrun.h`).
///
/// # Safety
/// `sp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pin_wanted(sp: *const CSiftAggSpec) -> bool {
    if sp.is_null() {
        return false;
    }
    // SAFETY: `sp` is valid; `sift_par_pool_threads` and `sift_rs_pin_fit_threads` are pure.
    unsafe {
        let s = &*sp;
        s.jmembers.is_null()
            && s.vqual.is_null()
            && sift_agg_tseries_wanted(sp)
            && sift_rs_pin_fit_threads(2usize << 20, sift_par_pool_threads()) >= 2
    }
}

/// Direct C-ABI export of `sift_agg_pin_slot_cols` (`src/agg/par/pinrun.h`).
///
/// # Safety
/// All pointers must be valid for `nleaves` columns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pin_slot_cols(
    sl: *const c_void,
    a: *mut CSiftArena,
    err: *mut CSiftErr,
    leaf: *const c_int,
    nleaves: c_int,
    col: *mut CSiftParCol,
    active_out: *mut *mut u64,
    nact_out: *mut u32,
) -> bool {
    // SAFETY: worker-thread bump arena + pin-slot decode; zero PG calls.
    unsafe {
        let memo = sift_pin_memo_new(a.cast());
        let n = sift_pin_slot_nrows(sl);
        let act = arena_alloc(a, SIFT_PIN_ACTIVE_WORDS * 8, SIFT_ARENA_ALIGN).cast::<u64>();
        *active_out = act;
        if memo.is_null() || act.is_null() {
            return par_arena_full(a, err);
        }
        if !sift_pin_slot_filter_a(sl, a.cast(), err.cast(), memo, act, nact_out) {
            return false;
        }
        let nact = *nact_out;
        if nact == 0 {
            return true;
        }
        let mut rows: *mut u16 = ptr::null_mut();
        if nact.saturating_mul(4) < n && nact <= SIFT_PIN_POINT_ROWS_MAX {
            rows = par_rows_array(a, nact, size_of::<u16>(), err).cast::<u16>();
            if rows.is_null() {
                return false;
            }
            let act_s = slice::from_raw_parts(act, (n as usize).div_ceil(64));
            let rows_s = slice::from_raw_parts_mut(rows, nact as usize);
            let _ = extract_active_u16(n, act_s, rows_s);
        }
        let nrows_arg = if rows.is_null() { 0 } else { nact as c_int };
        for i in 0..(nleaves.max(0) as usize) {
            let mut cv = core::mem::MaybeUninit::<CColView>::zeroed();
            if !sift_pin_slot_view_a(
                sl,
                a.cast(),
                err.cast(),
                memo,
                *leaf.add(i),
                false,
                rows,
                nrows_arg,
                cv.as_mut_ptr().cast(),
            ) {
                return false;
            }
            let cv_val = cv.assume_init();
            *col.add(i) = CSiftParCol {
                v: cv_val.i,
                isnull: cv_val.isnull.cast::<bool>(),
            };
        }
        true
    }
}

/// Worker-thread `ts_fill` implementation (`src/agg/par/pin_pg.c`).
///
/// # Safety
/// All pointers must be valid for the granule slot.
pub(crate) unsafe fn sift_rs_par_ts_fill(
    base_sh: *const CSiftTsShapeFull,
    leaves: *const c_int,
    nleaves: c_int,
    sl: *const c_void,
    sc: *mut CSiftArena,
    out: *mut CSiftParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: runs purely on bump arena `sc`; zero PG calls.
    unsafe {
        let mut col = [CSiftParCol {
            v: ptr::null(),
            isnull: ptr::null(),
        }; SIFT_TS_LEAVES_MAX + SIFT_PAR_GROUP_MAX_KEYS];
        let mut act: *mut u64 = ptr::null_mut();
        let mut na: u32 = 0;
        if !sift_agg_pin_slot_cols(
            sl,
            sc,
            err,
            leaves,
            nleaves,
            col.as_mut_ptr(),
            &mut act,
            &mut na,
        ) {
            return false;
        }
        if na == 0 {
            return true;
        }
        let orig = &*base_sh;
        let nrows = sift_pin_slot_nrows(sl) as c_int;
        let mut need_date = false;
        for j in 0..(orig.nk.max(0) as usize) {
            let k = &orig.key[j];
            need_date |= k.binned && (k.bin.date_source || k.bin.out_date);
        }
        if !need_date {
            return sift_tseries_batch(base_sh.cast(), col.as_ptr(), act, na, nrows, sc, err, out);
        }
        let mut sh = *orig;
        let mut nc = nleaves.max(0) as usize;
        for j in 0..(sh.nk.max(0) as usize) {
            if !sh.key[j].binned || (!sh.key[j].bin.date_source && !sh.key[j].bin.out_date) {
                continue;
            }
            let c = col[sh.key[j].at as usize];
            let bs = arena_alloc(sc, size_of::<CSiftBatchSel>(), SIFT_ARENA_ALIGN)
                .cast::<CSiftBatchSel>();
            let valid = arena_alloc(sc, VEC_WORDS * 8, SIFT_ARENA_ALIGN).cast::<u64>();
            let bins = arena_alloc(
                sc,
                (nrows.max(1) as usize) * 8 + SIFT_VEC_PAD,
                SIFT_ARENA_ALIGN,
            )
            .cast::<i64>();
            if bs.is_null() || valid.is_null() || bins.is_null() {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_ARENA_FULL,
                    0,
                    (*sc).cap.saturating_sub((*sc).used) as u32,
                    c"the arena of the thread has no room for a granule".as_ptr(),
                );
                return false;
            }
            let mut at = 0usize;
            while at < (nrows as usize) {
                let cnt = VEC_LEN.min((nrows as usize) - at);
                let act_w = slice::from_raw_parts(act.add(at / 64), cnt.div_ceil(64));
                let nul_s = slice::from_raw_parts(c.isnull.add(at), cnt);
                let bsr = &mut *bs;
                bsr.n_raw = cnt as u16;
                bsr.all_active = false;
                bsr.has_sel = false;
                let valid_s = slice::from_raw_parts_mut(valid, VEC_WORDS);
                bsr.n_active = prep_ts_bin_slice(cnt, act_w, nul_s, &mut bsr.mask, valid_s);
                if bsr.n_active == 0 {
                    at += VEC_LEN;
                    continue;
                }
                let mut inv = core::mem::MaybeUninit::<CSiftVec>::zeroed().assume_init();
                inv.data = c.v.add(at).cast_mut().cast();
                inv.valid = valid;
                inv.len = cnt as u16;
                inv.r#type = SVEC_I64;
                let mut err_row = 0u32;
                if sift_datebin_batch(&sh.key[j].bin, bs, &inv, bins.add(at), &mut err_row)
                    != SDB_OK
                {
                    sift_err_fill(
                        err.cast(),
                        SIFT_ERR_SERIAL,
                        0,
                        0,
                        c"a bin that raises is the scan's".as_ptr(),
                    );
                    return false;
                }
                at += VEC_LEN;
            }
            col[nc] = CSiftParCol {
                v: bins,
                isnull: c.isnull,
            };
            sh.key[j].at = nc as c_int;
            sh.key[j].binned = false;
            nc += 1;
        }
        sift_tseries_batch(
            ptr::addr_of!(sh).cast(),
            col.as_ptr(),
            act,
            na,
            nrows,
            sc,
            err,
            out,
        )
    }
}

/// Ensures `align_of::<CColView>()` matches C `_Alignof(ColView)` (used by `par_load`).
#[inline]
pub(crate) const fn colview_align() -> usize {
    align_of::<CColView>()
}
