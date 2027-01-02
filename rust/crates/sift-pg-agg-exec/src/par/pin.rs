use crate::abi::agg::SIFT_PAR_MAX_THREADS;
use crate::abi::handles::{
    sift_par_words_new, sift_par_words_out, sift_par_words_refused, sift_par_words_reset, sift_par_words_sink,
};
use crate::abi::par::{SIFT_GRANULE_ROWS, SIFT_TS_LEAVES_MAX, SIFT_UN_PAIRS_MAX};
use crate::abi::pg_leaves::{c_try, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, palloc0, pwt_pg_entry};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::CSiftBatchSel;
use crate::abi::win_topn::{CSiftAggPinCol, CSiftAggPinDesc};
pub use crate::consts::PG_CATALOG_NAMESPACE;
use crate::group::abi::CSiftAggGroup;
use crate::group::cmp::CSiftArena;
use crate::host::{sift_pin_slot_nrows, sift_rs_par_star_sel, sift_rs_par_star_slice, sift_un_pairs_new};
use crate::par::group_key::CSiftParGroupRow;
use crate::par::pin_workers::{
    sift_agg_pin_slot_cols, sift_par_star_shape, sift_rs_par_ts_fill, sift_rs_par_ts_shape, slot_pairs,
};
use crate::par::tseries::{CSiftErr, CSiftParCol, CSiftParGroupBatch};
use crate::par::wordsink::CSiftParWordShape;
use crate::pg::externs::pfree;
use crate::pipe::exec::{sift_agg_pipe_clone, sift_agg_pipe_run};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::handles::{SiftAggPipe, SiftUnSlot};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const PQK_INT: u32 = 0;
pub const PQK_TEXT: u32 = 1;
pub const SIFT_AGG_PIPE_NFACT_OFF: usize = 40;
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
        let nf = w.nfact as usize;
        let active = opt_slice(active, (n as usize).div_ceil(64));
        let facts = opt_slice(fact, nf);
        let data = opt_slice(w.data.cast(), nf);
        for at in (0..n).step_by(VEC_LEN) {
            let cnt = (VEC_LEN as i32).min(n - at);
            if sift_rs_par_star_sel(&mut *w.bs, active, at as usize, cnt as usize) == 0 {
                continue;
            }
            sift_rs_par_star_slice(
                facts,
                opt_slice_mut(w.vec, nf),
                data,
                opt_slice_mut(w.valid, nf * VEC_WORDS),
                at,
                cnt,
            );
            sift_agg_pipe_run(w.pipe.cast(), w.fact, w.bs);
            if sift_par_words_refused(
                &*w.words.cast(),
                err.cast::<sift_pg_core::sys::runtime::shm_par::CShmErr>().as_mut(),
            ) {
                return false;
            }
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
            let st = &mut *mcxt_alloc0(&*cx.cast(), size_of::<CSiftParStar>())?.cast::<CSiftParStar>();
            st.nthreads = nthreads;
            let nf = (*pipe.cast::<crate::abi::spec::CSiftAggPipe>()).nfact;
            let nf_u = nf.max(0) as usize;
            let nf_alloc = nf.max(1) as usize;
            for t in 0..(nthreads as usize) {
                let w = &mut *mcxt_alloc0(&*cx.cast(), size_of::<StarW>())?.cast::<StarW>();
                w.nfact = nf;
                w.words = c_try(|| sift_par_words_new(cx, sh.cast(), SIFT_GRANULE_ROWS as u32))?.cast();
                w.pipe = c_try(|| {
                    sift_agg_pipe_clone(cx.cast(), pipe.cast(), (sift_par_words_sink as *const u8).cast(), w.words)
                })?
                .cast();
                w.fact = mcxt_alloc(&*cx.cast(), nf_alloc * size_of::<*mut CSiftVec>())?.cast();
                w.vec = mcxt_alloc0(&*cx.cast(), nf_alloc * size_of::<CSiftVec>())?.cast();
                w.data = mcxt_alloc(&*cx.cast(), nf_alloc * size_of::<*mut i64>())?.cast();
                w.valid = mcxt_alloc0(&*cx.cast(), nf_alloc * VEC_WORDS * size_of::<u64>())?.cast();
                w.bs = mcxt_alloc_aligned(&*cx.cast(), size_of::<CSiftBatchSel>(), align_of::<CSiftBatchSel>(), true)?
                    .cast();
                let datas = opt_slice_mut(w.data, nf_u);
                let facts = opt_slice_mut(w.fact, nf_u);
                let vecs = opt_slice_mut(w.vec, nf_u);
                for (i, vec) in vecs.iter_mut().enumerate() {
                    datas[i] = mcxt_alloc_aligned(
                        &*cx.cast(),
                        VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        false,
                    )?
                    .cast();
                    facts[i] = ptr::from_mut(vec);
                }
                st.w[t] = ptr::from_mut(w);
            }
            Ok(ptr::from_mut(st))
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
        let Some(slot) = super::run::PinSlot::from_raw(sl.cast()) else {
            return super::run::missing_slot(&mut *err);
        };
        let r = &*arg.cast::<StarRun>();
        let mut col: [CSiftParCol; 32] = sift_pg_base::zero::FromZeros::new_zeroed();
        let nf = r.nfact.max(0) as usize;
        let Some((act, na)) = sift_agg_pin_slot_cols(slot, &mut *sc, &mut *err, &r.leaf[..nf], &mut col[..nf]) else {
            return false;
        };
        na == 0 || sift_par_star_batch(r.st, w, col.as_ptr(), act, sift_pin_slot_nrows(&*sl.cast()) as i32, err, out)
    }
}
unsafe extern "C" fn star_fold_cb(arg: *mut c_void, row: *const CSiftParGroupRow) {
    unsafe {
        let r = &*arg.cast::<StarRun>();
        sift_agg_pin_fold_words(&mut *r.g, &*r.spec, &raw const r.sh, row);
    }
}
macro_rules! finish_pin_run {
    ($name:expr, $gs:expr, $leaf:expr, $nleaves:expr, $scratch:expr, $prep:expr, $fill:expr, $fold:expr, $arg:expr, $bulk:expr, $spec:expr, $stats:expr, $idx:expr, $snap:expr, $ok:expr, $parg:expr) => {{
        let d = CSiftAggPinDesc {
            name: $name.as_ptr(),
            gs: $gs,
            leaf: $leaf,
            nleaves: $nleaves,
            _pad: 0,
            scratch_bytes: $scratch,
            prepare: $prep,
            fill: Some($fill),
            fold: Some($fold),
            arg: ptr::from_mut($arg).cast(),
            bulk: $bulk,
        };
        pinrun_new_inner(&d, $spec, $stats, $idx, $snap, $ok.cast(), $parg.cast())
    }};
}
pub unsafe fn sift_agg_star_pin_begin(
    spec: &CSiftAggSpec,
    g: &mut CSiftAggGroup,
    stats: *mut CSiftAggScanStats,
    idx: *mut HostRel,
    snap: *mut HostSnap,
    ok: *const u8,
    parg: *mut u8,
    pipe: *const u8,
    cols: *const CSiftAggPinCol,
    nc: c_int,
) -> *mut CSiftAggPinRun {
    unsafe {
        pwt_pg_entry(|| {
            if pipe.is_null() || nc > 32 {
                return Ok(ptr::null_mut());
            }
            let cols_s = opt_slice(cols, nc.max(0) as usize);
            if cols_s.iter().any(|c| !c.plain_int) {
                return Ok(ptr::null_mut());
            }
            let r = &mut *palloc0(size_of::<StarRun>())?.cast::<StarRun>();
            if !sift_par_star_shape(spec, &raw mut r.sh) {
                c_try(|| pfree(ptr::from_mut(r).cast()))?;
                return Ok(ptr::null_mut());
            }
            r.spec = spec;
            r.g = g;
            r.pipe = pipe.cast();
            r.nfact = nc;
            for (dst, c) in r.leaf.iter_mut().zip(cols_s) {
                *dst = c.leaf;
            }
            finish_pin_run!(
                c"star",
                r.sh.gs,
                r.leaf.as_ptr(),
                nc,
                8usize << 20,
                Some(star_prep_cb),
                star_fill_cb,
                star_fold_cb,
                r,
                ptr::null_mut(),
                spec,
                stats,
                idx,
                snap,
                ok,
                parg
            )
        })
    }
}
/* ---- 2. SiftParUnnest ---- */
#[repr(C)]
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
            let un = &mut *mcxt_alloc0(&*cx.cast(), size_of::<CSiftParUnnest>())?.cast::<CSiftParUnnest>();
            un.left = left;
            un.nthreads = nt;
            for slot in &mut un.w[..nt.max(0) as usize] {
                let words = c_try(|| sift_par_words_new(cx, sh.cast(), SIFT_UN_PAIRS_MAX))?;
                let cloned = c_try(|| {
                    sift_agg_pipe_clone(cx.cast(), pipe.cast(), (sift_par_words_sink as *const u8).cast(), words.cast())
                })?;
                let pairs = c_try(|| sift_un_pairs_new(cx, cloned, ncols, nel, eused))?;
                *slot = UnnestSlot { words: words.cast(), pairs: pairs.cast() };
            }
            Ok(ptr::from_mut(un))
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
        let un = &*un;
        let slot = &un.w[w as usize];
        sift_par_words_reset(slot.words.cast());
        if let (Some(pairs), Some(sl_r)) = (
            slot.pairs.cast::<sift_abi::handles::SiftUnPairs>().as_mut(),
            sl.cast::<super::pin_workers::CSiftUnSlot>().as_ref(),
        ) && let Err(e) =
            slot_pairs(pairs, sl_r, un.left, slot.words.cast::<sift_abi::handles::SiftParWords>().as_ref())
        {
            if let Some(err) = err.as_mut() {
                super::tseries::vector_error(err, e);
            }
            return false;
        }
        if sift_par_words_refused(
            &*slot.words.cast(),
            err.cast::<sift_pg_core::sys::runtime::shm_par::CShmErr>().as_mut(),
        ) {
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
    sh: super::pin_workers::CSiftTsShapeFull,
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
        let Some(slot) = super::run::PinSlot::from_raw(sl.cast()) else {
            return super::run::missing_slot(&mut *err);
        };
        let t = &*arg.cast::<TsRun>();
        sift_rs_par_ts_fill(&t.sh, &t.leaf[..t.nleaves as usize], slot, &mut *sc, &mut *out, &mut *err)
    }
}
#[inline]
fn tseries_key_value(raw: u64) -> Option<i64> {
    (raw != u64::MAX).then_some((raw ^ (1u64 << 63)) as i64)
}
unsafe extern "C" fn ts_fold_cb(arg: *mut c_void, row: *const CSiftParGroupRow) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let (t, row_r) = (&*arg.cast::<TsRun>(), &*row);
            let nk = t.sh.nk;
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut nl = 0u64;
            for i in 0..(nk as usize) {
                match tseries_key_value(row_r.key[i]) {
                    Some(v) => key[i] = v,
                    None => nl |= 1u64 << i,
                }
            }
            sift_agg_pin_fold_row(&mut *t.g, &*t.spec, row_r, &key, None, nl, None);
        }
    })
}
pub unsafe fn sift_agg_tseries_begin(
    sp: &CSiftAggSpec,
    g: &mut CSiftAggGroup,
    st: *mut CSiftAggScanStats,
    first: &dyn Fn(usize) -> c_int,
    idx: *mut HostRel,
    snap: *mut HostSnap,
    ok: *const u8,
    parg: *mut u8,
) -> *mut CSiftAggPinRun {
    unsafe {
        pwt_pg_entry(|| {
            let t = &mut *palloc0(size_of::<TsRun>())?.cast::<TsRun>();
            t.spec = sp;
            if !sift_rs_par_ts_shape(sp, first, &mut t.sh, &mut t.leaf, &mut t.nleaves) {
                c_try(|| pfree(ptr::from_mut(t).cast()))?;
                return Ok(ptr::null_mut());
            }
            t.g = g;
            let gs = t.sh.gs;
            let (leaf, nleaves) = (t.leaf.as_ptr(), t.nleaves);
            finish_pin_run!(
                c"tseries",
                gs,
                leaf,
                nleaves,
                2usize << 20,
                None,
                ts_fill_cb,
                ts_fold_cb,
                t,
                g,
                sp,
                st,
                idx,
                snap,
                ok,
                parg
            )
        })
    }
}
pub use crate::par::pin_run::*;
