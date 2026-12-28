use crate::abi::agg::SIFT_PAR_MAX_THREADS;
use crate::abi::handles::{
    sift_par_words_new, sift_par_words_out, sift_par_words_refused, sift_par_words_reset,
    sift_par_words_sink,
};
use crate::abi::par::{SIFT_GRANULE_ROWS, SIFT_TS_LEAVES_MAX, SIFT_UN_PAIRS_MAX};
use crate::abi::pg_leaves::{
    c_try, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, palloc0, pwt_pg_entry,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::CSiftBatchSel;
use crate::abi::win_topn::{CSiftAggPinCol, CSiftAggPinDesc};
pub use crate::consts::PG_CATALOG_NAMESPACE;
use crate::group::abi::CSiftAggGroup;
use crate::group::cmp::CSiftArena;
use crate::host::{
    sift_pin_slot_nrows, sift_rs_par_star_sel, sift_rs_par_star_slice, sift_un_pairs_new,
};
use crate::par::group_key::CSiftParGroupRow;
use crate::par::pin_workers::{
    SiftAggPinSlotColsArgs, sift_agg_pin_slot_cols, sift_par_star_shape, sift_rs_par_ts_fill,
    sift_rs_par_ts_shape, sift_un_slot_pairs,
};
use crate::par::tseries::{CSiftErr, CSiftParCol, CSiftParGroupBatch};
use crate::par::wordsink::CSiftParWordShape;
use crate::pg::externs::pfree;
use crate::pipe::exec::{sift_agg_pipe_clone, sift_agg_pipe_run};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::handles::{SiftAggPipe, SiftUnSlot};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const PQK_INT: u32 = 0;
pub const PQK_TEXT: u32 = 1;
pub const SIFT_AGG_PIPE_NFACT_OFF: usize = 40;
const SIFT_TS_SHAPE_SIZE: usize = 1640;
const SIFT_TS_SHAPE_GS_OFF: usize = 1560;
/* ---- 1. SiftParStar & StarRun ---- */
#[repr(C)]
struct StarW {
    nfact: c_int,
    pipe: *mut c_void,
    fact: *mut *mut CSiftVec,
    vec: *mut CSiftVec,
    data: *mut *mut i64,
    valid: *mut u64,
    bs: *mut CSiftBatchSel,
    words: *mut c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftParStar {
    nthreads: c_int,
    w: [*mut StarW; SIFT_PAR_MAX_THREADS],
}
pub unsafe extern "C" fn sift_par_star_batch(
    st: *mut CSiftParStar,
    worker: c_int,
    fact: *const CSiftParCol,
    active: *const u64,
    n: c_int,
    err: *mut CSiftErr,
    out: *mut CSiftParGroupBatch,
) -> bool {
    unsafe {
        let w = &*(*st).w[worker as usize];
        sift_par_words_reset(w.words.cast());
        let mut at = 0i32;
        while at < n {
            let cnt = (VEC_LEN as i32).min(n - at);
            if sift_rs_par_star_sel(w.bs, active, at, cnt) == 0 {
                at += VEC_LEN as i32;
                continue;
            }
            sift_rs_par_star_slice(w.nfact, fact.cast(), w.vec, w.data, w.valid, at, cnt);
            sift_agg_pipe_run(w.pipe.cast(), w.fact, w.bs);
            if sift_par_words_refused(w.words.cast(), err.cast()) {
                return false;
            }
            at += VEC_LEN as i32;
        }
        sift_par_words_out(w.words.cast(), out.cast());
        true
    }
}
pub unsafe extern "C" fn sift_par_star_new(
    cx: *mut HostMemCtx,
    sh: *const CSiftParWordShape,
    pipe: *const SiftAggPipe,
    nthreads: c_int,
) -> *mut CSiftParStar {
    unsafe {
        pwt_pg_entry(|| {
            let st = mcxt_alloc0(cx, size_of::<CSiftParStar>())?.cast::<CSiftParStar>();
            (*st).nthreads = nthreads;
            let nf = *pipe.byte_add(SIFT_AGG_PIPE_NFACT_OFF).cast::<c_int>();
            let nf_alloc = nf.max(1) as usize;
            for t in 0..(nthreads as usize) {
                let w = mcxt_alloc0(cx, size_of::<StarW>())?.cast::<StarW>();
                (*w).nfact = nf;
                (*w).words =
                    c_try(|| sift_par_words_new(cx, sh.cast(), SIFT_GRANULE_ROWS as u32))?.cast();
                let words = (*w).words;
                (*w).pipe = c_try(|| {
                    sift_agg_pipe_clone(
                        cx.cast(),
                        pipe.cast(),
                        (sift_par_words_sink as *const u8).cast(),
                        words,
                    )
                })?
                .cast();
                (*w).fact = mcxt_alloc(cx, nf_alloc * size_of::<*mut CSiftVec>())?.cast();
                (*w).vec = mcxt_alloc0(cx, nf_alloc * size_of::<CSiftVec>())?.cast();
                (*w).data = mcxt_alloc(cx, nf_alloc * size_of::<*mut i64>())?.cast();
                (*w).valid = mcxt_alloc0(cx, nf_alloc * VEC_WORDS * size_of::<u64>())?.cast();
                (*w).bs = mcxt_alloc_aligned(
                    cx,
                    size_of::<CSiftBatchSel>(),
                    align_of::<CSiftBatchSel>(),
                    true,
                )?
                .cast();
                for i in 0..(nf as usize) {
                    *(*w).data.add(i) = mcxt_alloc_aligned(
                        cx,
                        VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        false,
                    )?
                    .cast();
                    *(*w).fact.add(i) = (*w).vec.add(i);
                }
                (*st).w[t] = w;
            }
            Ok(st)
        })
    }
}
#[repr(C)]
struct StarRun {
    spec: *const CSiftAggSpec,
    g: *mut CSiftAggGroup,
    pipe: *const c_void,
    sh: CSiftParWordShape,
    st: *mut CSiftParStar,
    nfact: c_int,
    leaf: [c_int; 32],
}
unsafe extern "C" fn star_prep_cb(arg: *mut c_void, cx: *mut HostMemCtx, nt: c_int) {
    unsafe {
        let r = &mut *arg.cast::<StarRun>();
        r.st = sift_par_star_new(cx, &raw const r.sh, r.pipe.cast(), nt);
    }
}
unsafe extern "C" fn star_fill_cb(
    arg: *mut c_void,
    w: c_int,
    sl: *const c_void,
    sc: *mut CSiftArena,
    out: *mut CSiftParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    unsafe {
        let r = &*arg.cast::<StarRun>();
        let mut col: [CSiftParCol; 32] = core::mem::zeroed();
        let (mut act, mut na) = (ptr::null_mut(), 0u32);
        if !sift_agg_pin_slot_cols(SiftAggPinSlotColsArgs {
            sl,
            a: sc,
            err,
            leaf: r.leaf.as_ptr(),
            nleaves: r.nfact,
            col: col.as_mut_ptr(),
            active_out: &raw mut act,
            nact_out: &raw mut na,
        }) {
            return false;
        }
        na == 0
            || sift_par_star_batch(
                r.st,
                w,
                col.as_ptr(),
                act,
                sift_pin_slot_nrows(sl) as i32,
                err,
                out,
            )
    }
}
unsafe extern "C" fn star_fold_cb(arg: *mut c_void, row: *const CSiftParGroupRow) {
    unsafe {
        let r = &*arg.cast::<StarRun>();
        sift_agg_pin_fold_words(r.g, r.spec, &raw const r.sh, row);
    }
}
#[derive(Debug)]
pub struct SiftAggStarPinBeginArgs {
    pub spec: *const CSiftAggSpec,
    pub g: *mut CSiftAggGroup,
    pub stats: *mut CSiftAggScanStats,
    pub idx: *mut HostRel,
    pub snap: *mut HostSnap,
    pub ok: *const u8,
    pub parg: *mut u8,
    pub pipe: *const u8,
    pub cols: *const CSiftAggPinCol,
    pub nc: c_int,
}
pub unsafe fn sift_agg_star_pin_begin(
    SiftAggStarPinBeginArgs {
        spec,
        g,
        stats,
        idx,
        snap,
        ok,
        parg,
        pipe,
        cols,
        nc,
    }: SiftAggStarPinBeginArgs,
) -> *mut CSiftAggPinRun {
    unsafe {
        pwt_pg_entry(|| {
            if pipe.is_null() || nc > 32 {
                return Ok(ptr::null_mut());
            }
            for i in 0..(nc as usize) {
                if !(*cols.add(i)).plain_int {
                    return Ok(ptr::null_mut());
                }
            }
            let r = palloc0(size_of::<StarRun>())?.cast::<StarRun>();
            if !sift_par_star_shape(spec, &raw mut (*r).sh) {
                c_try(|| pfree(r.cast()))?;
                return Ok(ptr::null_mut());
            }
            (*r).spec = spec;
            (*r).g = g;
            (*r).pipe = pipe.cast();
            (*r).nfact = nc;
            for i in 0..(nc as usize) {
                (*r).leaf[i] = (*cols.add(i)).leaf;
            }
            let d = CSiftAggPinDesc {
                name: c"star".as_ptr(),
                gs: (*r).sh.gs,
                leaf: (*r).leaf.as_ptr(),
                nleaves: nc,
                _pad: 0,
                scratch_bytes: 8usize << 20,
                prepare: Some(star_prep_cb),
                fill: Some(star_fill_cb),
                fold: Some(star_fold_cb),
                arg: r.cast(),
                bulk: ptr::null_mut(),
            };
            pinrun_new_inner(&raw const d, spec, stats, idx, snap, ok.cast(), parg.cast())
        })
    }
}
/* ---- 2. SiftParUnnest ---- */
#[derive(Debug)]
struct UnnestSlot {
    words: *mut u8,
    pairs: *mut u8,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftParUnnest {
    left: bool,
    nthreads: c_int,
    w: [UnnestSlot; SIFT_PAR_MAX_THREADS],
}
pub unsafe extern "C" fn sift_par_unnest_new(
    cx: *mut HostMemCtx,
    sh: *const CSiftParWordShape,
    pipe: *const SiftAggPipe,
    left: bool,
    nt: c_int,
    ncols: c_int,
    nel: c_int,
    eused: u32,
) -> *mut CSiftParUnnest {
    unsafe {
        pwt_pg_entry(|| {
            let un = mcxt_alloc0(cx, size_of::<CSiftParUnnest>())?.cast::<CSiftParUnnest>();
            (*un).left = left;
            (*un).nthreads = nt;
            for t in 0..(nt as usize) {
                let words = c_try(|| sift_par_words_new(cx, sh.cast(), SIFT_UN_PAIRS_MAX))?;
                let cloned = c_try(|| {
                    sift_agg_pipe_clone(
                        cx.cast(),
                        pipe.cast(),
                        (sift_par_words_sink as *const u8).cast(),
                        words.cast(),
                    )
                })?;
                let pairs = c_try(|| sift_un_pairs_new(cx, cloned, ncols, nel, eused))?;
                (*un).w[t] = UnnestSlot {
                    words: words.cast(),
                    pairs: pairs.cast(),
                };
            }
            Ok(un)
        })
    }
}
pub unsafe extern "C" fn sift_par_unnest_batch(
    un: *mut CSiftParUnnest,
    w: c_int,
    sl: *const SiftUnSlot,
    err: *mut CSiftErr,
    out: *mut CSiftParGroupBatch,
) -> bool {
    unsafe {
        let slot = &(*un).w[w as usize];
        sift_par_words_reset(slot.words.cast());
        sift_un_slot_pairs(slot.pairs.cast(), sl.cast(), (*un).left, slot.words.cast());
        if sift_par_words_refused(slot.words.cast(), err.cast()) {
            return false;
        }
        sift_par_words_out(slot.words.cast(), out.cast());
        true
    }
}
/* ---- 3. TsRun ---- */
#[repr(C)]
struct TsRun {
    spec: *const CSiftAggSpec,
    g: *mut CSiftAggGroup,
    sh: [u8; SIFT_TS_SHAPE_SIZE],
    nleaves: c_int,
    leaf: [c_int; SIFT_TS_LEAVES_MAX],
}
unsafe extern "C" fn ts_fill_cb(
    arg: *mut c_void,
    _w: c_int,
    sl: *const c_void,
    sc: *mut CSiftArena,
    out: *mut CSiftParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    unsafe {
        let t = &*arg.cast::<TsRun>();
        sift_rs_par_ts_fill(
            t.sh.as_ptr().cast(),
            t.leaf.as_ptr(),
            t.nleaves,
            sl,
            sc,
            out,
            err,
        )
    }
}
#[inline]
fn tseries_key_value(raw: u64, out: &mut i64) -> bool {
    if raw == u64::MAX {
        return false;
    }
    *out = (raw ^ (1u64 << 63)) as i64;
    true
}
unsafe extern "C" fn ts_fold_cb(arg: *mut c_void, row: *const CSiftParGroupRow) {
    unsafe {
        let t = &*arg.cast::<TsRun>();
        let nk = *t.sh.as_ptr().cast::<c_int>();
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut nl = 0u64;
        for i in 0..(nk as usize) {
            if !tseries_key_value((*row).key[i], &mut key[i]) {
                nl |= 1u64 << i;
            }
        }
        sift_agg_pin_fold_row(t.g, t.spec, row, key.as_ptr(), ptr::null(), nl, ptr::null());
    }
}
#[derive(Debug)]
pub struct SiftAggTseriesBeginArgs {
    pub sp: *const CSiftAggSpec,
    pub g: *mut CSiftAggGroup,
    pub st: *mut CSiftAggScanStats,
    pub first: *const c_int,
    pub idx: *mut HostRel,
    pub snap: *mut HostSnap,
    pub ok: *const u8,
    pub parg: *mut u8,
}
pub unsafe fn sift_agg_tseries_begin(
    SiftAggTseriesBeginArgs {
        sp,
        g,
        st,
        first,
        idx,
        snap,
        ok,
        parg,
    }: SiftAggTseriesBeginArgs,
) -> *mut CSiftAggPinRun {
    unsafe {
        pwt_pg_entry(|| {
            let t = palloc0(size_of::<TsRun>())?.cast::<TsRun>();
            (*t).spec = sp;
            if !sift_rs_par_ts_shape(
                sp,
                first,
                (*t).sh.as_mut_ptr().cast(),
                (*t).leaf.as_mut_ptr(),
                &raw mut (*t).nleaves,
            ) {
                c_try(|| pfree(t.cast()))?;
                return Ok(ptr::null_mut());
            }
            (*t).g = g;
            let gs = *(*t)
                .sh
                .as_ptr()
                .add(SIFT_TS_SHAPE_GS_OFF)
                .cast::<crate::par::group_key::CSiftParGroupSpec>();
            let d = CSiftAggPinDesc {
                name: c"tseries".as_ptr(),
                gs,
                leaf: (*t).leaf.as_ptr(),
                nleaves: (*t).nleaves,
                _pad: 0,
                scratch_bytes: 2usize << 20,
                prepare: None,
                fill: Some(ts_fill_cb),
                fold: Some(ts_fold_cb),
                arg: t.cast(),
                bulk: g,
            };
            pinrun_new_inner(&raw const d, sp, st, idx, snap, ok.cast(), parg.cast())
        })
    }
}
pub use crate::par::pin_run::*;
