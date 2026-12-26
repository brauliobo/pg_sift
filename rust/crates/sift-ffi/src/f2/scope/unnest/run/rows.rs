//! Row vetting, pre-vet, star filter, batch quals, scope filter, WHERE clause, and Rust-owned `XTestEngine`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg2_planner_ffi::star_probe::sift_star_apply;
use crate::agg2_planner_ffi::star_probe_batch::sift_rs_star_probe;
use crate::f2::scope::unnest::core::{
    sift_rs_unnest_count_active, sift_rs_unnest_drop_failed_mask, sift_rs_unnest_mask_and_any,
    sift_rs_unnest_merge_heap_mask, sift_rs_unnest_split_heap_mask,
};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::col_index;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::colstat::{sift_agg_vis_part, sift_agg_vis_part_visible};
use crate::flip5_agg_exec::filter_eval::{
    CSiftPred, CSiftPredStr, CSiftPredValue, sift_clause_eval, sift_in_set_build,
};
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_unnest_cardinality;
use crate::r3_aex_ffi::vet::{sift_rs_agg_tid_mask, sift_rs_agg_vet_mask};
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_slice::CSiftF2ElemStream;
use crate::r3_tbl2_ffi::col_am_preds::sift_rs_col_key_preds;

use sift_abi::col::{SIFT_COLOP_EQ, SIFT_COLOP_IN};
const SPO_EQ: u32 = 0;
#[allow(unused_imports)]
use crate::abi::consts::SPK_F64;
#[allow(unused_imports)]
use crate::abi::consts::SPK_INT;
#[allow(unused_imports)]
use crate::abi::consts::SPK_STR;
#[allow(unused_imports)]
use crate::abi::consts::SPO_IN;
#[allow(unused_imports)]
use crate::abi::consts::SPO_IS_NULL;

/// # Safety
/// `u` and `b` must be valid.
pub(crate) unsafe fn vet_rows(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    active_out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut visible = b.visible;
    // SAFETY: updates visibility map part cache directly in Rust.
    unsafe { sift_agg_vis_part(u.vis.as_mut_ptr().cast(), b.part) };
    if !visible && !b.part.is_null() {
        // SAFETY: `SiftPart.part_gen` is at offset 0 of `SiftPart`? Wait: read via `part_gen`!
        let pgen = unsafe {
            (*b.part
                .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
            .hdr
            .part_gen
        };
        if !u.vis_part_set || pgen != u.vis_part_gen {
            u.vis_part_set = true;
            u.vis_part_gen = pgen;
            // SAFETY: checks part visibility directly in Rust.
            u.vis_part_ok = unsafe {
                sift_agg_vis_part_visible(
                    u.vis.as_mut_ptr().cast(),
                    u.vet.as_mut_ptr().cast(),
                    b.part,
                )
            };
        }
        visible = u.vis_part_ok;
    }
    // SAFETY: `u.spec` is valid.
    let spec = unsafe { &*u.spec };
    if spec.tid_range {
        let mut t_act = 0u16;
        // SAFETY: direct Rust `sift_rs_agg_tid_mask`.
        crate::try_status!(unsafe {
            sift_rs_agg_tid_mask(
                u.vet.as_mut_ptr().cast(),
                spec.tid_lo,
                spec.tid_hi,
                b.tid,
                0,
                c_int::from(b.n),
                &mut u.bs,
                &mut t_act,
                err,
            )
        });
        if t_act == 0 {
            *active_out = 0;
            return SiftStatus::Ok;
        }
    }
    let why: u32 = if visible {
        0
    } else if !b.part.is_null() {
        1
    } else {
        2
    };
    // SAFETY: direct Rust `sift_rs_agg_vet_mask`.
    unsafe {
        sift_rs_agg_vet_mask(
            u.vet.as_mut_ptr().cast(),
            b.tid,
            0,
            why,
            c_int::from(b.n),
            &mut u.bs,
            active_out,
            err,
        )
    }
}

fn pre_vet_plain_col(u: &CUnRun, leaf: c_int) -> c_int {
    for i in 0..(u.ncols as usize) {
        // SAFETY: `i < u.ncols`.
        let c = unsafe { &*u.cols.add(i) };
        if c.leaf == leaf && !c.member && c.mask == 0 && !c.month && !c.json && !c.jtype {
            return i as c_int;
        }
    }
    -1
}

fn pre_vet_vec_slot(u: &mut CUnRun, ci: c_int) -> c_int {
    for i in 0..(u.npv_cols as usize) {
        if u.pv_col[i] == ci {
            return i as c_int;
        }
    }
    if u.npv_cols >= UN_CLAUSE_MAX_PREDS as c_int {
        return -1;
    }
    let idx = u.npv_cols;
    u.pv_col[idx as usize] = ci;
    u.npv_cols += 1;
    idx
}

unsafe fn pre_vet_add_isnull(u: &mut CUnRun, r: &CUnLeaves, leaf: c_int) {
    // SAFETY: `r.schema` is valid.
    let ncols = unsafe { (*r.schema).ncols };
    if leaf < 0 || leaf >= ncols || u.pre_vet.npred + 1 > UN_CLAUSE_MAX_PREDS as c_int {
        return;
    }
    let ci = pre_vet_plain_col(u, leaf);
    if ci < 0 {
        return;
    }
    let vec = pre_vet_vec_slot(u, ci);
    if vec < 0 {
        return;
    }
    // SAFETY: zero-init `CSiftPred`.
    let mut p: CSiftPred = unsafe { core::mem::zeroed() };
    p.op = SPO_IS_NULL;
    p.kind = SPK_INT;
    p.group = 0;
    p.vec = vec;
    u.pre_vet.pred[u.pre_vet.npred as usize] = p;
    u.pre_vet.npred += 1;
}

/// # Safety
/// `u`, `r`, `key`, `next_group`, and `err` must be valid.
pub(crate) unsafe fn pre_vet_add(
    u: &mut CUnRun,
    r: &CUnLeaves,
    key: &CScanKeyData,
    allow_null: bool,
    next_group: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r.first` covers `sk_attno`.
    let first_leaf = unsafe { *r.first.add(key.sk_attno as usize) };
    if (key.sk_flags & UN_SK_SEARCHNULL) != 0 {
        unsafe { pre_vet_add_isnull(u, r, first_leaf) };
        return SiftStatus::Ok;
    }
    let mut store: *const c_void = ptr::null();
    let mut td: *mut c_void = ptr::null_mut();
    let mut hdrless = false;
    let mut natts = 0i32;
    // SAFETY: reads `RelationGetDescr(u.host)`.
    crate::try_status!(unsafe {
        u_pg_rel_meta(
            u.host,
            &mut store,
            false,
            &mut td,
            &mut hdrless,
            &mut natts,
            err,
        )
    });
    // SAFETY: `r.schema` is valid.
    let sch = unsafe { &*r.schema };
    let mut ck = make_col_keys(sch, r.first, td, false, false);
    // SAFETY: POD zero init.
    let mut pred: SiftColPred = unsafe { core::mem::zeroed() };
    let mut ok = false;
    // SAFETY: direct Rust `sift_rs_col_key_preds`.
    crate::try_status!(unsafe {
        sift_rs_col_key_preds(
            (key as *const CScanKeyData).cast(),
            1,
            &mut ck,
            &mut pred,
            &mut ok,
            err,
        )
    });
    if !ok {
        if allow_null {
            unsafe { pre_vet_add_isnull(u, r, first_leaf) };
        }
        return SiftStatus::Ok;
    }
    if pred.col < 0
        || ck.recheck
        || (pred.op != SIFT_COLOP_EQ && pred.op != SIFT_COLOP_IN)
        || pred.nvals <= 0
    {
        return SiftStatus::Ok;
    }
    let ci = pre_vet_plain_col(u, pred.col);
    if ci < 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `pred.col < sch.ncols` and `ci < u.ncols`.
    let d = unsafe { &*sch.cols.add(pred.col as usize) };
    let uc_cls = unsafe { (*u.cols.add(ci as usize)).cls };
    let kind = if d.store == UN_COLS_INT
        && d.r#type != UN_COLT_NUMERIC
        && (uc_cls == UN_CLS_I32 || uc_cls == UN_CLS_I64 || uc_cls == UN_CLS_BOOL)
    {
        SPK_INT
    } else if (d.store == UN_COLS_F8 || d.store == UN_COLS_F4) && uc_cls == UN_CLS_F64 {
        SPK_F64
    } else if d.store == UN_COLS_STR
        && d.r#type == UN_COLT_TEXT
        && uc_cls == UN_CLS_TEXT
        // SAFETY: non-throwing `sift_text_bytes_equal`.
        && unsafe { sift_text_bytes_equal(pred.collid) }
    {
        SPK_STR
    } else {
        return SiftStatus::Ok;
    };
    let need_n = if allow_null { 2 } else { 1 };
    if u.pre_vet.npred + need_n > UN_CLAUSE_MAX_PREDS as c_int {
        return SiftStatus::Ok;
    }
    let vec = pre_vet_vec_slot(u, ci);
    if vec < 0 {
        return SiftStatus::Ok;
    }
    let grp = if allow_null {
        *next_group += 1;
        *next_group
    } else {
        0
    };
    // SAFETY: POD zero init.
    let mut p: CSiftPred = unsafe { core::mem::zeroed() };
    p.kind = kind;
    p.group = grp;
    p.vec = vec;
    if pred.op == SIFT_COLOP_EQ || pred.nvals == 1 {
        p.op = SPO_EQ;
        // SAFETY: `pred.vals` has at least 1 entry.
        let v0 = unsafe { &*pred.vals };
        if kind == SPK_INT {
            // SAFETY: integer union arm.
            p.i = unsafe { v0.v.i };
        } else if kind == SPK_F64 {
            // SAFETY: float union arm.
            p.f = unsafe { v0.v.f };
        } else {
            // SAFETY: string union arm.
            p.s = CSiftPredStr {
                bytes: unsafe { v0.v.s.cast::<u8>() },
                len: v0.len,
            };
        }
    } else {
        p.op = SPO_IN;
        p.set.kind = kind;
        p.set.n = pred.nvals as u32;
        let sz = (pred.nvals as usize) * size_of::<CSiftPredValue>();
        // SAFETY: allocates `SiftPredValue` array in `CurrentMemoryContext`.
        let vp = unsafe { u_pg_alloc(ptr::null_mut(), ptr::null_mut(), 0, sz, 0, true, err) };
        if vp.is_null() {
            return status_from_err(err);
        }
        p.set.values = vp.cast();
        for j in 0..(pred.nvals as usize) {
            // SAFETY: `j < pred.nvals`.
            let vj = unsafe { &*pred.vals.add(j) };
            // SAFETY: `j < pred.nvals`.
            let dst = unsafe { &mut *p.set.values.add(j) };
            if kind == SPK_INT {
                // SAFETY: integer union arm.
                dst.i = unsafe { vj.v.i };
            } else if kind == SPK_F64 {
                // SAFETY: float union arm.
                let fv = unsafe { vj.v.f };
                dst.f = fv;
                p.set.has_nan |= fv.is_nan();
            } else {
                // SAFETY: string union arm.
                dst.s = CSiftPredStr {
                    bytes: unsafe { vj.v.s.cast::<u8>() },
                    len: vj.len,
                };
            }
        }
        // SAFETY: builds IN hash set directly in Rust `sift_in_set_build`.
        let cur_cx = unsafe { u_pg_mcxt_ctx(ptr::null_mut(), 1) };
        unsafe { sift_in_set_build(&mut p.set, cur_cx.cast()) };
    }
    u.pre_vet.pred[u.pre_vet.npred as usize] = p;
    u.pre_vet.npred += 1;
    if allow_null {
        // SAFETY: POD zero init.
        let mut np: CSiftPred = unsafe { core::mem::zeroed() };
        np.op = SPO_IS_NULL;
        np.kind = kind;
        np.group = grp;
        np.vec = vec;
        u.pre_vet.pred[u.pre_vet.npred as usize] = np;
        u.pre_vet.npred += 1;
    }
    SiftStatus::Ok
}

/// # Safety
/// `u` and `b` must be valid.
pub(crate) unsafe fn restrict_pre_vet(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> bool {
    let mut vecs: [*mut CSiftVec; UN_CLAUSE_MAX_PREDS] = [ptr::null_mut(); UN_CLAUSE_MAX_PREDS];
    for i in 0..(u.npv_cols as usize) {
        // SAFETY: `u.pv_col[i] < u.ncols`.
        vecs[i] = unsafe { b.col.add(u.pv_col[i] as usize).cast_mut() };
    }
    let mut keep = [0u64; VEC_WORDS];
    // SAFETY: direct Rust `sift_clause_eval`.
    unsafe {
        sift_clause_eval(
            &u.pre_vet,
            vecs.as_ptr().cast(),
            u32::from(b.n),
            u.bs.mask.as_ptr(),
            keep.as_mut_ptr(),
        );
    }
    // SAFETY: direct Rust `sift_rs_unnest_mask_and_any`.
    unsafe {
        sift_rs_unnest_mask_and_any(
            u.bs.mask.as_mut_ptr(),
            keep.as_ptr(),
            (c_int::from(b.n) + 63) / 64,
        )
    }
}

unsafe fn ensure_parent_match(
    u: &mut CUnRun,
    d: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut u32, SiftStatus> {
    if u.parent_match[d].is_null() {
        // SAFETY: gets parent mcxt of `u.bcx`.
        let parent = unsafe { u_pg_mcxt_ctx(u.bcx, 0) };
        let sz = VEC_LEN * size_of::<u32>();
        // SAFETY: allocates match buffers in `bcx->parent`.
        let p1 = unsafe { u_pg_alloc(parent, ptr::null_mut(), 0, sz, 0, false, err) };
        if p1.is_null() {
            return Err(status_from_err(err));
        }
        let p2 = unsafe { u_pg_alloc(parent, ptr::null_mut(), 0, sz, 0, false, err) };
        if p2.is_null() {
            return Err(status_from_err(err));
        }
        u.parent_match[d] = p1.cast();
        u.parent_match_out[d] = p2.cast();
    }
    Ok(u.parent_match[d])
}

unsafe fn fact_keys(
    u: &CUnRun,
    d: usize,
    b: &CSiftF2ExtBatch,
    allow_left: bool,
    pr: &mut crate::agg2_planner_ffi::star_abi::CSiftStarProbe,
) -> bool {
    // SAFETY: `u.pipe` and `u.x` are valid.
    let p = unsafe { &*u.pipe };
    let x = unsafe { &*u.x };
    let xd = &x.dim[d];
    let dim_p = p.dim[d];
    let mode = if !dim_p.is_null() {
        // SAFETY: `dim_p` is valid.
        unsafe { (*dim_p).shape.mode }
    } else {
        0
    };
    if allow_left {
        if dim_p.is_null() {
            return false;
        }
        // SAFETY: `dim_p` is valid.
        let dim = unsafe { &*dim_p };
        if mode != UN_J_LEFT_EQUI
            || !dim.unique_keys
            || !x.on[d].is_null()
            || !dim.lazy.is_null()
            || dim.nrows == 0
        {
            return false;
        }
    } else if !star_emptied_by_dim(mode) {
        return false;
    }
    if x.quals_first
        || !p.found[d].is_null()
        || p.nparts[d] > 1
        || xd.first_row
        || xd.probed
        || xd.nkeys == 0
    {
        return false;
    }
    for k in 0..(xd.nkeys as usize) {
        let i = p.fslot[d][k];
        if !xdim_key_is_col(xd, k) || xd.fsrc[k] != UN_SRC_ATTR || i < 0 || i >= u.ncols {
            return false;
        }
        // SAFETY: `i < u.ncols`.
        let uc = unsafe { &*u.cols.add(i as usize) };
        if uc.mask > 0 || uc.member || uc.json || uc.month {
            return false;
        }
        // SAFETY: `b.col` covers `i`.
        pr.key[k] = unsafe { b.col.add(i as usize).cast() };
    }
    true
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn star_filter(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    keep_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `u.pipe` and `u.x` are valid.
    let (nd, p_ndims) = unsafe {
        let p = &*u.pipe;
        let x = &*u.x;
        let nd = if x.elem.semi { p.ndims } else { x.td_after };
        (nd.max(0) as usize, p.ndims)
    };
    let _ = p_ndims;
    u.parent_match_mask = 0;
    for pass in 0..2 {
        for d in 0..nd {
            // SAFETY: `u.pipe` and `u.x` are valid.
            let dim_p = unsafe { (*u.pipe).dim[d] };
            if dim_p.is_null() {
                continue;
            }
            // SAFETY: `dim_p` is valid.
            let mode = unsafe { (*dim_p).shape.mode };
            if star_period(mode) != (pass == 0) {
                continue;
            }
            // SAFETY: POD zero init.
            let mut pr: crate::agg2_planner_ffi::star_abi::CSiftStarProbe =
                unsafe { core::mem::zeroed() };
            pr.n = b.n;
            pr.active = u.bs.mask.as_ptr();
            if !unsafe { fact_keys(u, d, b, false, &mut pr) } {
                continue;
            }
            // SAFETY: counts active bits in `u.bs.mask`.
            let nact = unsafe { sift_rs_unnest_count_active(u.bs.mask.as_ptr(), c_int::from(b.n)) };
            if nact == 0 {
                *keep_out = false;
                return SiftStatus::Ok;
            }
            // SAFETY: `u.stats` is valid.
            unsafe { (*u.stats).dim_probes += u64::from(nact) };
            // SAFETY: `u.x` and `dim_p` are valid.
            let retain =
                unsafe { (*u.x).on[d].is_null() && ((*dim_p).unique_keys || star_filters(mode)) };
            let dst = if retain {
                match unsafe { ensure_parent_match(u, d, err) } {
                    Ok(ptr) => ptr,
                    Err(st) => return st,
                }
            } else {
                // SAFETY: `u.pipe` is valid.
                unsafe { (*u.pipe).r#match }
            };
            // SAFETY: direct Rust `sift_rs_star_probe` + `sift_star_apply`.
            unsafe {
                sift_rs_star_probe(dim_p, &pr, dst);
                sift_star_apply(dim_p, dst, ptr::null(), b.n, u.bs.mask.as_mut_ptr());
            }
            if retain {
                u.parent_match_mask |= 1u32 << d;
            }
        }
    }
    // SAFETY: counts remaining active bits.
    *keep_out = unsafe { sift_rs_unnest_count_active(u.bs.mask.as_ptr(), c_int::from(b.n)) } != 0;
    SiftStatus::Ok
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn star_parent_left(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if u.bs.n_active == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `u.pipe` and `u.x` are valid.
    let nd = unsafe {
        if (*u.x).elem.semi {
            (*u.pipe).ndims
        } else {
            (*u.x).td_after
        }
    }
    .max(0) as usize;
    for d in 0..nd {
        if ((u.parent_match_mask >> d) & 1) != 0 {
            continue;
        }
        // SAFETY: POD zero init.
        let mut pr: crate::agg2_planner_ffi::star_abi::CSiftStarProbe =
            unsafe { core::mem::zeroed() };
        pr.n = b.n;
        pr.active = u.bs.mask.as_ptr();
        if !unsafe { fact_keys(u, d, b, true, &mut pr) } {
            continue;
        }
        // SAFETY: `u.stats` is valid.
        unsafe { (*u.stats).dim_probes += u64::from(u.bs.n_active) };
        let dst = match unsafe { ensure_parent_match(u, d, err) } {
            Ok(ptr) => ptr,
            Err(st) => return st,
        };
        // SAFETY: `u.pipe.dim[d]` is valid.
        let dim_p = unsafe { (*u.pipe).dim[d] };
        // SAFETY: direct Rust `sift_rs_star_probe`.
        unsafe { sift_rs_star_probe(dim_p, &pr, dst) };
        u.parent_match_mask |= 1u32 << d;
    }
    SiftStatus::Ok
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn restrict_quals(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    active_out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut heap = [0u64; VEC_WORDS];
    let mut cardinality = [0i64; VEC_LEN + UN_VEC_PAD / size_of::<i64>()];
    // SAFETY: splits heap mask via Rust helper.
    let active = unsafe {
        sift_rs_unnest_split_heap_mask(
            u.bs.mask.as_mut_ptr(),
            u.heap.as_ptr(),
            heap.as_mut_ptr(),
            c_int::from(b.n),
        )
    };
    u.bs.n_active = active;
    u.bs.all_active = active == u.bs.n_raw;
    u.bs.has_sel = false;
    if active > 0 {
        // SAFETY: `b.elem` has stream 0.
        let es0 = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
        for i in 0..(u.nbq.max(0) as usize) {
            if u.bqcol[i] < 0 {
                // SAFETY: direct Rust `sift_agg_unnest_cardinality`.
                u.bqv[i] = unsafe {
                    sift_agg_unnest_cardinality(
                        &es0.layout,
                        es0.doc_valid,
                        cardinality.as_mut_ptr(),
                    )
                };
            } else {
                // SAFETY: `u.bqcol[i] < u.ncols`.
                u.bqv[i] = unsafe { *u.fv.add(u.bqcol[i] as usize) };
            }
        }
        // SAFETY: evaluates PG batch quals under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { u_pg_bq_filter(u.bq, &mut u.bs, err) });
    }
    // SAFETY: merges heap mask via Rust helper.
    let final_act = unsafe {
        sift_rs_unnest_merge_heap_mask(u.bs.mask.as_mut_ptr(), heap.as_ptr(), c_int::from(b.n))
    };
    u.bs.n_active = final_act;
    u.bs.all_active = final_act == u.bs.n_raw;
    u.bs.has_sel = false;
    *active_out = final_act;
    SiftStatus::Ok
}

/// # Safety
/// `u` must be valid.
pub(crate) unsafe fn drop_failed(u: &mut CUnRun, n: c_int) -> bool {
    // SAFETY: direct Rust `sift_rs_unnest_drop_failed_mask`.
    let active = unsafe {
        sift_rs_unnest_drop_failed_mask(
            u.held.as_mut_ptr(),
            u.failed.as_ptr(),
            u.raised.as_ptr(),
            u.bs.mask.as_mut_ptr(),
            u.heap.as_mut_ptr(),
            n,
        )
    };
    u.bs.n_active = active;
    u.bs.all_active = active == u.bs.n_raw;
    u.bs.has_sel = false;
    active > 0
}

struct BqCbArg<'a> {
    u: *mut CUnRun,
    r: &'a CUnLeaves,
    err: *mut SiftErrBuf,
    st: SiftStatus,
}

unsafe extern "C" fn bq_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    // SAFETY: `arg` points to `BqCbArg` and `c` is valid.
    let ba = unsafe { &mut *arg.cast::<BqCbArg<'_>>() };
    let u = unsafe { &mut *ba.u };
    let ic = unsafe { &*c };
    let att = c_int::from(ic.attno);
    let col = if vatt_is_json(att) {
        // SAFETY: non-throwing `sift_agg_spec_vatt_col`.
        unsafe { sift_agg_spec_vatt_col(u.spec, att, ic.typid, c_int::from(ic.scale)) }
    } else {
        // SAFETY: POD zero init.
        let mut sc: CSiftAggCol = unsafe { core::mem::zeroed() };
        sc.attno = att;
        sc.typid = ic.typid;
        sc.scale = c_int::from(ic.scale);
        sc
    };
    // SAFETY: `u.x` is valid.
    let xe = unsafe { &(*u.x).elem };
    let is_card = xe.r#fn == UN_E_UNNEST
        && xe.group_leaf >= 0
        && ic.typid == UN_OID_INT4
        && att == UN_VATT_JHELD + xe.group_leaf;
    let idx = u.nbq as usize;
    if is_card {
        u.bqcol[idx] = -1;
    } else if ba.st == SiftStatus::Ok {
        let mut ci = 0i32;
        ba.st = unsafe { col_index(u, ba.r, &col, false, &mut ci, ba.err) };
        u.bqcol[idx] = ci;
    }
    u.nbq += 1;
    &u.bqv[idx]
}

/// # Safety
/// `u`, `r`, and `err` must be valid.
pub(crate) unsafe fn setup_bq(u: &mut CUnRun, r: &CUnLeaves, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `u.spec` is valid.
    if unsafe { (*u.spec).vqual }.is_null() {
        return SiftStatus::Ok;
    }
    let mut cb = BqCbArg {
        u: u as *mut CUnRun,
        r,
        err,
        st: SiftStatus::Ok,
    };
    // SAFETY: opens `SiftAggBq` under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { u_pg_bq_open(u, bq_col_cb, (&raw mut cb).cast(), err) });
    cb.st
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn scope_filter(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    any_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `u.spec` and `b.col` are valid.
    let w = unsafe { (*u.spec).scope_weights };
    let member = unsafe { b.col.add(u.scope_col as usize) };
    let words = (b.n as usize).div_ceil(64);
    let mut any = 0u64;
    for word in 0..words {
        let mut kept = 0u64;
        let mut bits = u.bs.mask[word];
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let row = (word as u16) * 64 + (bit as u16);
            // SAFETY: checks scope membership under `SIFT_HOST_TRY`.
            if unsafe { u_pg_scope_row_wanted(w, member, row, err) } {
                kept |= 1u64 << (row & 63);
            }
            // SAFETY: check error buffer if PG threw.
            if unsafe { (*err).status != 0 } {
                return status_from_err(err);
            }
        }
        u.bs.mask[word] = kept;
        any |= kept;
    }
    *any_out = any != 0;
    SiftStatus::Ok
}

/// # Safety
/// `u` and `b` must be valid.
pub(crate) unsafe fn restrict_where(u: &mut CUnRun, b: &CSiftF2ExtBatch) {
    // SAFETY: `u.spec` is valid.
    let nf = unsafe { (*u.spec).nfcols.max(0) as usize };
    for i in 0..nf {
        // SAFETY: `u.wcol` and `u.wvecs` have `nf` entries.
        let wc = unsafe { *u.wcol.add(i) };
        if wc >= 0 {
            // SAFETY: `wc < u.ncols`.
            unsafe { *u.wvecs.add(i) = b.col.add(wc as usize).cast_mut() };
        }
    }
    let mut keep = [0u64; VEC_WORDS];
    // SAFETY: direct Rust `sift_clause_eval`.
    unsafe {
        sift_clause_eval(
            &u.r#where,
            u.wvecs.cast(),
            u32::from(b.n),
            ptr::null(),
            keep.as_mut_ptr(),
        );
    }
    let words = (b.n as usize).div_ceil(64);
    for w in 0..words {
        let extra = if u.where_flags { !u.held[w] } else { 0 };
        u.bs.mask[w] &= keep[w] | extra;
    }
}

/* ---- Rust-owned XTest engine (`xtest.c`) ---- */

pub(crate) use super::xtest::{decide_tests, xtest_close_inner, xtest_open_inner};
