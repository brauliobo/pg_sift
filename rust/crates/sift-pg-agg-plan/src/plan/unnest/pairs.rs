//! Rust port of `src/host_pg/agg_plan_unnest_pairs_host.c`.
//!
//! Month-column truncation cache, `SiftUnEmit` setup, `SiftUnPairs`, gated
//! late-row / late-pair emission, and batched cross-row pair buffers.

use crate::plan::unnest::host::requests;
use core::ffi::{CStr, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_F64, SVEC_I64};
use sift_abi::pg::{DATEOID, FLOAT8OID};
use sift_agg_exec::unnest::plan::DATEBIN_DAY;
use sift_agg_exec::unnest::plan::DATEBIN_QUARTER;
use sift_agg_exec::unnest::plan::DATEBIN_WEEK;
use sift_agg_exec::unnest::plan::DATEBIN_YEAR;
use sift_host::SiftError;
use sift_vec::VEC_LEN;

use crate::hooks::sift_gather_width;
use crate::hooks::sift_un_derive_clear;
use crate::hooks::{sift_rs_un_late_elem_mask, sift_rs_un_non_attr_slot, sift_rs_un_pairs_gather};
use crate::hooks::{
    sift_rs_un_propagate_derive_on, sift_rs_un_slot_holds, sift_rs_un_slot_raising,
};
use crate::plan::abi::unnest::{
    CSiftAggPgIn, CSiftAggPgItem, CSiftUnArith, CSiftUnLayout, PVC_RECURSE_PLACEHOLDERS,
    SAGG_SRC_DIM, SIFT_AGG_MAX_COLS, SIFT_DATEBIN_MONTH, SIFT_UN_BATCH, SIFT_UN_SLOTS,
    SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVD_PG_EXPR, f6_op_req_zero, key_bin_idx, sift_vec_dense,
    spec_fvec, spec_nvec, xdim_key_is_col,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::node::pipe::exports::{
    sift_agg_pipe_dim_slot, sift_agg_vec_col, sift_agg_vec_fclause,
};
use crate::plan::unnest::host::{
    cstr_to_text_datum, list_concat, list_copy, list_len, list_make2, list_nth, mcxt_alloc,
    mcxt_alloc_aligned, mcxt_current, mcxt_switch, node_inspect, pull_var_clause,
};
use crate::plan::unnest::host_plan::{pgexpr_item, throw_errdata, xdim_key_col};
use crate::plan::unnest::pairs_api::sift_rs_un_pairs_op;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::exec_unnest_plan::{CSiftUnDeriveIns, CSiftUnEmit};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::plan::consts::MONTH_CACHE_LEN;

#[repr(C)]
struct SiftUnMonthVec {
    data: *mut i64,
    valid: *mut u64,
    stride: i64,
    typid: u32,
    date_source: bool,
    unit: u64,
}

#[repr(C)]
struct SiftUnMonths {
    key: [i32; MONTH_CACHE_LEN],
    value: [i32; MONTH_CACHE_LEN],
    cache_stride: i64,
    unit: u64,
    // followed by `ncols` `SiftUnMonthVec` entries
}

impl SiftUnMonths {
    #[inline]
    unsafe fn col_ptr(this: *mut Self, i: usize) -> *mut SiftUnMonthVec {
        // SAFETY: allocated with `ncols` trailing `SiftUnMonthVec` elements.
        unsafe { this.add(1).cast::<SiftUnMonthVec>().add(i) }
    }
}

#[repr(C, align(64))]
#[derive(Debug)]
pub struct SiftUnPairs {
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    bs: CSiftBatchSel,
    pidx: [u32; SIFT_UN_BATCH],
    eidx: [u32; SIFT_UN_BATCH],
    out: [*mut CSiftVec; SIFT_UN_SLOTS],
    outv: [CSiftVec; SIFT_UN_SLOTS],
    out_valid: [*mut u64; SIFT_UN_SLOTS],
    out_data: [*mut c_void; SIFT_UN_SLOTS],
}

fn calendar_unit_name(stride_us: i64) -> &'static CStr {
    match stride_us {
        DATEBIN_DAY => c"day",
        DATEBIN_WEEK => c"week",
        DATEBIN_QUARTER => c"quarter",
        DATEBIN_YEAR => c"year",
        _ => c"month",
    }
}

fn month_buffer(em: &mut CSiftUnEmit, i: usize) -> Result<(), SiftError> {
    if em.months.is_null() {
        let sz = size_of::<SiftUnMonths>() + (em.ncols as usize) * size_of::<SiftUnMonthVec>();
        let m = mcxt_alloc(ptr::null_mut(), sz, true)?.cast::<SiftUnMonths>();
        // SAFETY: `m` was just zero-allocated.
        unsafe {
            (*m).unit = cstr_to_text_datum(c"month")?;
            (*m).cache_stride = SIFT_DATEBIN_MONTH;
        }
        em.months = m.cast();
    }
    let m = em.months.cast::<SiftUnMonths>();
    // SAFETY: `i < em.ncols`.
    unsafe {
        let col = SiftUnMonths::col_ptr(m, i);
        (*col).data = mcxt_alloc_aligned(
            ptr::null_mut(),
            VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
            SIFT_VEC_ALIGN,
            0,
        )?
        .cast();
        (*col).valid = mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
        (*col).stride = SIFT_DATEBIN_MONTH;
        (*col).typid = DATEOID;
        (*col).date_source = true;
        (*col).unit = (*m).unit;
    }
    Ok(())
}

/// Exported C-ABI replacement for `sift_un_month_column`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_month_column(
    em: *mut CSiftUnEmit,
    i: c_int,
    src: *const CSiftVec,
    n: c_int,
    mask: *const u64,
    cx: *mut sift_abi::HostMemCtx,
) -> CSiftVec {
    let empty = CSiftVec {
        data: ptr::null_mut(),
        valid: ptr::null_mut(),
        sel: ptr::null_mut(),
        len: 0,
        all_valid: false,
        dense: true,
        r#type: SVEC_I64,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
    pg_call_ret(empty, || {
        // SAFETY: caller provides valid `em`, `src`, `mask`, `cx`.
        unsafe {
            let m = (*em).months.cast::<SiftUnMonths>();
            let v = SiftUnMonths::col_ptr(m, i as usize);
            let old = mcxt_switch(cx)?;
            let res = (|| -> Result<CSiftVec, SiftError> {
                if (*v).typid != DATEOID {
                    let mut freq = f6_op_req_zero();
                    freq.i64[0] = (*v).stride;
                    freq.p[0] = src.cast();
                    freq.p[1] = mask.cast();
                    freq.pm[0] = (*v).data.cast();
                    freq.pm[1] = (*v).valid.cast();
                    freq.u32[0] = u32::from((*v).date_source);
                    freq.i32[0] = n;
                    let _ = sift_rs_un_pairs_op(2, &mut freq);
                } else {
                    ptr::write_bytes((*v).valid, 0, SIFT_VEC_WORDS);
                    let nwords = ((n + 63) / 64).max(0) as usize;
                    for (w, &mw) in sift_pg_base::guard::opt_slice(mask, nwords)
                        .iter()
                        .enumerate()
                    {
                        let vw = if (*src).all_valid {
                            mw
                        } else {
                            mw & *(*src).valid.add(w)
                        };
                        *(*v).valid.add(w) = vw;
                        let mut bits = vw;
                        while bits != 0 {
                            let r = (w * 64) + bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let day = *(*src).data.cast::<i64>().add(r) as i32;
                            let mut preq = f6_op_req_zero();
                            preq.i64[0] = (*v).stride;
                            preq.p[0] = (*m).value.as_ptr().cast();
                            preq.pm[0] = (*m).key.as_mut_ptr().cast();
                            preq.pm[1] = (&raw mut (*m).cache_stride).cast();
                            preq.i32[0] = day;
                            let val = if sift_rs_un_pairs_op(1, &mut preq) == 0 {
                                let mut dr = requests::Datum::default();
                                dr.i32s[0] = 9;
                                dr.i32s[1] = day;
                                dr.u64s[0] = (*v).unit;
                                let d = dr.execute()?.i32s[0];
                                let at = preq.out_u32[0] as usize;
                                (*m).value[at] = d;
                                (*m).key[at] = day;
                                d
                            } else {
                                preq.out_i32[0]
                            };
                            *(*v).data.add(r) = i64::from(val);
                        }
                    }
                }
                Ok(sift_vec_dense(
                    (*v).data.cast(),
                    (*v).valid,
                    n as u16,
                    SVEC_I64,
                ))
            })();
            let _ = mcxt_switch(old);
            res
        }
    })
}

fn un_slot_of(
    em: &CSiftUnEmit,
    layout: &CSiftUnLayout,
    c: &CSiftAggCol,
    month: bool,
) -> Result<c_int, SiftError> {
    // SAFETY: valid pointers in `em` and `layout`.
    unsafe {
        let s = sift_rs_un_non_attr_slot(
            c,
            em.ncols,
            em.nel,
            (*em.spec).nderive,
            em.flag_used,
            em.eused,
        );
        if s >= 0 {
            return Ok(s);
        }
        if c.src == SAGG_SRC_DIM {
            return Ok(sift_agg_pipe_dim_slot(em.pipe.cast(), c.dim, c.slot));
        }
        if let Some(idx_fn) = layout.index {
            Ok(idx_fn(layout.arg, c, month))
        } else {
            Ok(-1)
        }
    }
}

/// Exported C-ABI replacement for `sift_un_setup`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_setup(
    em_ptr: *mut CSiftUnEmit,
    layout_ptr: *const CSiftUnLayout,
    group: *mut c_void,
    star: *const c_void,
) {
    pg_call(|| {
        // SAFETY: caller provides valid `em_ptr`, `layout_ptr`, `group`, optional `star`.
        unsafe {
            let em = &mut *em_ptr;
            let layout = &*layout_ptr;
            let spec = &*em.spec;
            let x = &*spec.ext;
            let derived = em.ncols + x.elem.ncols;
            let flags = derived + spec.nderive;
            let nslots = flags + x.ntests + i32::from(x.elem.semi) + i32::from(!em.rows.is_null());
            let cur_cx = mcxt_current()?;
            let mut types = vec![0u32; nslots as usize];
            em.x = spec.ext;
            em.nel = x.elem.ncols;
            em.ntests = x.ntests;
            em.row_slot = if x.elem.semi { flags + x.ntests } else { -1 };
            em.tid_slot = if !em.rows.is_null() { nslots - 1 } else { -1 };
            em.nan_refused = mcxt_alloc(
                ptr::null_mut(),
                (em.ncols as usize) * size_of::<bool>(),
                false,
            )?
            .cast();
            em.out_nan = mcxt_alloc(
                ptr::null_mut(),
                (em.ncols as usize) * size_of::<*mut u64>(),
                false,
            )?
            .cast();
            for (i, col) in sift_pg_base::guard::opt_slice(layout.cols, em.ncols as usize)
                .iter()
                .enumerate()
            {
                types[i] = col.r#type;
                *em.nan_refused.add(i) = col.nan_refused;
                *em.out_nan.add(i) =
                    mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
                if col.month {
                    month_buffer(em, i)?;
                }
            }
            for c in 0..em.nel as usize {
                types[em.ncols as usize + c] = *layout.etype.add(c);
            }
            for k in 0..spec.nderive as usize {
                let d = &spec.derive[k];
                types[derived as usize + k] = if d.kind == SVD_PG_EXPR {
                    let mut r = requests::VectorExpr::default();
                    r.i32s[0] = 0;
                    r.arg0 = em.spec.cast_mut().cast();
                    r.arg1 = (d as *const CSiftAggDerive).cast_mut().cast();
                    r.execute()?.u64s[0] as u32
                } else {
                    SVEC_F64
                };
            }
            for s in flags as usize..nslots as usize {
                types[s] = SVEC_I64;
            }
            let mut pr = requests::PipeExec::default();
            pr.i32s[0] = 0;
            pr.i32s[1] = nslots;
            pr.arg0 = cur_cx.cast();
            pr.arg1 = em.spec.cast_mut().cast();
            pr.arg2 = group;
            pr.arg3 = em.rows;
            pr.arg4 = types.as_ptr().cast_mut().cast();
            em.pipe = pr.execute()?.arg0;
            if em.row_slot >= 0 {
                let mut sr = requests::PipeExec::default();
                sr.i32s[0] = 1;
                sr.i32s[1] = em.row_slot;
                sr.arg0 = em.pipe;
                sr.execute()?;
            }
            if !star.is_null() {
                let mut ar = requests::PipeExec::default();
                ar.i32s[0] = 2;
                ar.arg0 = star.cast_mut();
                ar.arg1 = em.pipe;
                ar.execute()?;
            }
            let pipe = &mut *em.pipe.cast::<CSiftAggPipe>();
            for i in 0..spec.nkeys as usize {
                *pipe.key_slot.add(i) = un_slot_of(
                    em,
                    layout,
                    &*spec.key.add(i),
                    key_bin_idx(spec, i as c_int).is_some(),
                )?;
            }
            for i in 0..x.nrcol as usize {
                pipe.rslot[i] = un_slot_of(em, layout, &x.rcol[i], false)?;
            }
            for d in 0..layout.ndims as usize {
                let dim = &x.dim[d];
                for k in 0..dim.nkeys as usize {
                    if !xdim_key_is_col(dim, k) {
                        continue;
                    }
                    let key = xdim_key_col(dim, k as i32)?;
                    pipe.fslot[d][k] = un_slot_of(em, layout, &key, false)?;
                }
            }
            for v in 0..spec_nvec(spec) {
                let c = sift_agg_vec_col(em.spec, v);
                *pipe.arg_slot.add(v as usize) = if c.is_null() {
                    -1
                } else {
                    un_slot_of(em, layout, &*c, false)?
                };
            }
            if spec.nderive > 0 {
                let nd = spec.nderive as usize;
                em.arith = mcxt_alloc(ptr::null_mut(), nd * size_of::<CSiftUnArith>(), true)?;
                em.pg = mcxt_alloc(ptr::null_mut(), nd * size_of::<*mut c_void>(), true)?.cast();
                em.pgslot = mcxt_alloc(ptr::null_mut(), nd * size_of::<*mut c_int>(), true)?.cast();
                em.pgout = mcxt_alloc(ptr::null_mut(), nd * size_of::<CSiftVxOut>(), true)?;
                for k in 0..nd {
                    let d = &spec.derive[k];
                    if d.kind == SVD_PG_EXPR {
                        let mut it = CSiftAggPgItem {
                            expr: ptr::null_mut(),
                            restype: 0,
                            nin: 0,
                            col: [CSiftAggCol::zeroed(); SIFT_AGG_MAX_COLS],
                        };
                        let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
                        pgexpr_item(em.spec, d, &mut it)?;
                        let slots = mcxt_alloc(
                            ptr::null_mut(),
                            (it.nin as usize) * size_of::<c_int>(),
                            false,
                        )?
                        .cast::<c_int>();
                        *em.pgslot.add(k) = slots;
                        for c in 0..it.nin as usize {
                            *slots.add(c) = un_slot_of(em, layout, &it.col[c], false)?;
                            pin[c] = CSiftAggPgIn {
                                typid: it.col[c].typid,
                                scale: it.col[c].scale,
                            };
                        }
                        let mut ofr = requests::VectorExpr::default();
                        ofr.i32s[0] = 2;
                        ofr.arg0 = cur_cx.cast();
                        ofr.arg1 = em.spec.cast_mut().cast();
                        ofr.arg2 = (d as *const CSiftAggDerive).cast_mut().cast();
                        ofr.arg3 = (&raw const it).cast_mut().cast();
                        ofr.arg4 = pin.as_ptr().cast_mut().cast();
                        *em.pg.add(k) = ofr.execute()?.arg0;
                        crate::hooks::sift_vx_out_init(
                            em.pgout.cast::<CSiftVxOut>().add(k),
                            cur_cx,
                        );
                    } else {
                        let ar = &mut *em.arith.cast::<CSiftUnArith>().add(k);
                        ar.nin = d.ncond + 1;
                        for c in 0..ar.nin as usize {
                            let col = if c == 0 { &d.src } else { &d.cond[c - 1] };
                            ar.r#in[c] = un_slot_of(em, layout, col, false)?;
                            ar.f64[c] = col.typid == FLOAT8OID;
                        }
                    }
                }
            }
            if !em.months.is_null() {
                let m = em.months.cast::<SiftUnMonths>();
                for b in 0..spec.nbins as usize {
                    let k = spec.bin[b].key as usize;
                    let slot = *pipe.key_slot.add(k);
                    if slot >= 0 && slot < em.ncols {
                        let col = SiftUnMonths::col_ptr(m, slot as usize);
                        if !(*col).data.is_null() {
                            (*col).stride = spec.bin[b].stride_us;
                            (*col).typid = (*spec.key.add(k)).typid;
                            (*col).date_source = spec.bin[b].date_source;
                            if (*spec.key.add(k)).typid == DATEOID {
                                (*col).unit =
                                    cstr_to_text_datum(calendar_unit_name(spec.bin[b].stride_us))?;
                            }
                        }
                    }
                }
            }
            let ns = nslots as usize;
            em.out = mcxt_alloc(ptr::null_mut(), ns * size_of::<*mut CSiftVec>(), false)?.cast();
            em.out_valid = mcxt_alloc(ptr::null_mut(), ns * size_of::<*mut u64>(), false)?.cast();
            em.out_data = mcxt_alloc(ptr::null_mut(), ns * size_of::<*mut c_void>(), false)?.cast();
            em.outv = mcxt_alloc(ptr::null_mut(), ns * size_of::<CSiftVec>(), true)?.cast();
            for s in 0..ns {
                let w = sift_gather_width(types[s]);
                *em.out_data.add(s) = mcxt_alloc_aligned(
                    ptr::null_mut(),
                    VEC_LEN * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                )?;
                *em.out_valid.add(s) =
                    mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
                *em.out.add(s) = em.outv.add(s);
            }
            Ok(())
        }
    });
}

/// Exported C-ABI replacement for `sift_un_pairs_new`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_pairs_new(
    cx: *mut sift_abi::HostMemCtx,
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: allocates aligned `SiftUnPairs` and per-slot buffers in `cx`.
        unsafe {
            let p = mcxt_alloc_aligned(
                cx,
                size_of::<SiftUnPairs>(),
                align_of::<SiftUnPairs>(),
                crate::plan::abi::unnest::MCXT_ALLOC_ZERO,
            )?
            .cast::<SiftUnPairs>();
            (*p).pipe = pipe;
            (*p).ncols = ncols;
            (*p).nel = nel;
            (*p).eused = eused;
            for s in 0..(ncols + nel) as usize {
                let w = sift_gather_width(*(*pipe).r#type.add(s));
                (*p).out_data[s] =
                    mcxt_alloc_aligned(cx, SIFT_UN_BATCH * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)?;
                (*p).out_valid[s] = mcxt_alloc(cx, SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
                (*p).out[s] = (&raw mut (*p).outv[s]);
            }
            Ok(p.cast())
        }
    })
}

/// Crate-internal direct Rust replacement for `sift_un_pairs_pidx` (zero C callers).
///
/// # Safety
/// `p` must be a valid `SiftUnPairs` pointer.
pub unsafe fn un_pairs_pidx(p: *mut c_void) -> *mut u32 {
    // SAFETY: `p` is a valid `SiftUnPairs`.
    unsafe { (*p.cast::<SiftUnPairs>()).pidx.as_mut_ptr() }
}

/// Crate-internal direct Rust replacement for `sift_un_pairs_eidx` (zero C callers).
///
/// # Safety
/// `p` must be a valid `SiftUnPairs` pointer.
pub unsafe fn un_pairs_eidx(p: *mut c_void) -> *mut u32 {
    // SAFETY: `p` is a valid `SiftUnPairs`.
    unsafe { (*p.cast::<SiftUnPairs>()).eidx.as_mut_ptr() }
}

/// Crate-internal direct Rust replacement for `sift_un_pairs_emit` (zero C callers).
///
/// # Safety
/// `p`, `fact`, `elems` must be valid per `agg/unnest/pairs.h`.
pub unsafe fn un_pairs_emit(p: *mut c_void, fact: *const CSiftVec, elems: *const CSiftVec, m: u32) {
    // SAFETY: `p` is a valid `SiftUnPairs`; calling `sift_agg_pipe_run` directly keeps
    // worker-thread pure pipelines free of `PG_TRY`/`PG_exception_stack` touches.
    unsafe {
        let up = &mut *p.cast::<SiftUnPairs>();
        sift_rs_un_pairs_gather(
            up.ncols,
            up.nel,
            up.eused,
            (*up.pipe).r#type,
            up.out.as_ptr(),
            up.out_valid.as_ptr(),
            up.out_data.as_ptr(),
            fact,
            elems,
            up.pidx.as_ptr(),
            up.eidx.as_ptr(),
            &mut up.bs,
            m,
        );
        crate::hooks::sift_agg_pipe_run(up.pipe, up.out.as_ptr(), (&raw mut up.bs));
    }
}

#[inline]
fn mark_slot(di: &CSiftUnDeriveIns, on: *mut bool, slot: c_int) {
    let k = slot - di.ncols - di.nel;
    if k >= 0 && k < di.nderive {
        // SAFETY: `k < di.nderive`.
        unsafe { *on.add(k as usize) = true };
    }
}

#[inline]
unsafe fn slot_raising(di: &CSiftUnDeriveIns, slot: c_int, read: *const *mut c_void) -> c_int {
    // SAFETY: delegates to crate-internal `sift_rs_un_slot_raising`.
    unsafe {
        sift_rs_un_slot_raising(
            di.ncols,
            di.nel,
            di.nderive,
            sift_rs_un_late_elem_mask(di.late_elem),
            !di.late_elem.is_null(),
            di.nin.as_ptr(),
            di.r#in.as_ptr(),
            read.cast(),
            slot,
        )
    }
}

#[inline]
pub unsafe fn slot_holds(
    e: *const CSiftAggXElem,
    di: &CSiftUnDeriveIns,
    on: *const bool,
    slot: c_int,
    below: c_int,
) -> bool {
    // SAFETY: delegates to crate-internal `sift_rs_un_slot_holds`.
    unsafe {
        sift_rs_un_slot_holds(
            di.ncols,
            di.nel,
            sift_rs_un_late_elem_mask(e),
            on,
            slot,
            below,
        )
    }
}

unsafe fn vars_raising(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    e: *const c_void,
    read: *const *mut c_void,
) -> Result<c_int, SiftError> {
    let vars = pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS)?;
    let n = list_len(vars)?;
    for i in 0..n {
        let vn = node_inspect(list_nth(vars, i)?)?;
        let att = (vn.i32s[1] - 1) as usize;
        // SAFETY: `att < SIFT_AGG_RESID_COLS`.
        let col = unsafe { slot_raising(di, pipe.rslot[att], read) };
        if col >= 0 {
            return Ok(col);
        }
    }
    Ok(-1)
}

unsafe fn first_read(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    conds: *const c_void,
    read: *const *mut c_void,
    col_out: &mut c_int,
) -> Result<u32, SiftError> {
    let n = list_len(conds)?;
    for i in 0..n {
        let e = list_nth(conds, i)?;
        // SAFETY: valid `pipe`, `di`, `read`.
        let c = unsafe { vars_raising(pipe, di, e, read)? };
        *col_out = c;
        if c >= 0 {
            return Ok((i + 1) as u32);
        }
    }
    Ok(0)
}

#[repr(C)]
struct PairsRaiseCtx {
    di: *const CSiftUnDeriveIns,
    read: *const *mut c_void,
}

unsafe extern "C" fn pairs_slot_raising_cb(arg: *mut c_void, slot: c_int) -> c_int {
    // SAFETY: `arg` points to stack `PairsRaiseCtx`.
    unsafe {
        let c = &*arg.cast::<PairsRaiseCtx>();
        slot_raising(&*c.di, slot, c.read)
    }
}

pub unsafe fn join_reads(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    read: *const *mut c_void,
    g: &mut CSiftAggPipeGate,
) -> Result<(), SiftError> {
    // SAFETY: valid `pipe.spec` and `ext`.
    unsafe {
        let x = &*(*pipe.spec).ext;
        if x.series.lo > 0 {
            let pair = list_make2(
                list_nth(x.kexpr, x.series.lo - 1)?,
                list_nth(x.kexpr, x.series.hi - 1)?,
            )?;
            let col = vars_raising(pipe, di, pair, read)?;
            if col >= 0 {
                throw_errdata(*read.add(col as usize))?;
            }
        }
        for d in 0..x.ndims as usize {
            let xd = &x.dim[d];
            let mut kc = -1;
            for k in 0..xd.nkeys as usize {
                if kc >= 0 {
                    break;
                }
                kc = if xdim_key_is_col(xd, k) {
                    slot_raising(di, pipe.fslot[d][k], read)
                } else {
                    vars_raising(pipe, di, list_nth(x.kexpr, xd.kx[k] - 1)?, read)?
                };
            }
            g.key_col[d] = kc + 1;
        }
        for d in -1..x.ndims {
            let conds = if d < 0 { x.resid } else { x.on[d as usize] };
            let idx = (d + 1) as usize;
            let mut fc = g.first_col[idx];
            g.first[idx] = first_read(pipe, di, conds, read, &mut fc)?;
            g.first_col[idx] = fc;
        }
        Ok(())
    }
}

pub unsafe fn late_row_gate_inner(
    pipe_ptr: *const CSiftAggPipe,
    di_ptr: *const CSiftUnDeriveIns,
    read: *const *mut c_void,
    lazy: *const bool,
    on: *mut bool,
    lazy_out: *mut bool,
) -> Result<CSiftAggPipeGate, SiftError> {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        let pipe = &*pipe_ptr;
        let di = &*di_ptr;
        let spec = &*pipe.spec;
        let x = &*spec.ext;
        let mut raise_req = requests::PipeExec::default();
        raise_req.i32s[0] = 11;
        let raise_fn = raise_req.execute()?.arg0;
        let mut g = CSiftAggPipeGate::zeroed();
        g.raise = raise_fn;
        g.raise_arg = read.cast();
        g.derive_on = on;
        ptr::write_bytes(on, 0, di.nderive.max(1) as usize);
        let mut conds = list_concat(list_copy(x.kexpr)?, x.resid)?;
        for d in 0..x.ndims as usize {
            conds = list_concat(conds, x.on[d])?;
            for k in 0..x.dim[d].nkeys as usize {
                if xdim_key_is_col(&x.dim[d], k) {
                    mark_slot(di, on, pipe.fslot[d][k]);
                }
            }
        }
        let cvars = pull_var_clause(conds, PVC_RECURSE_PLACEHOLDERS)?;
        for i in 0..list_len(cvars)? {
            let vn = node_inspect(list_nth(cvars, i)?)?;
            mark_slot(di, on, pipe.rslot[(vn.i32s[1] - 1) as usize]);
        }
        let fvec = spec_fvec(spec);
        for i in 0..spec.nfcols {
            let sl = *pipe.arg_slot.add((fvec + i) as usize);
            if sl >= 0 {
                mark_slot(di, on, sl);
            }
        }
        sift_rs_un_propagate_derive_on(
            di.ncols,
            di.nel,
            di.nderive,
            di.nin.as_ptr(),
            di.r#in.as_ptr(),
            on,
        );
        join_reads(pipe, di, read, &mut g)?;
        sift_un_derive_clear(di_ptr, read.cast(), on);
        let mut col = -1;
        let jvars = pull_var_clause(x.jexpr, PVC_RECURSE_PLACEHOLDERS)?;
        for i in 0..list_len(jvars)? {
            let vn = node_inspect(list_nth(jvars, i)?)?;
            let slot = pipe.rslot[(vn.i32s[1] - 1) as usize];
            let rc = slot_raising(di, slot, read);
            if rc < 0 {
                continue;
            }
            if lazy.is_null() || slot != rc || !*lazy.add(rc as usize) {
                col = rc;
                break;
            }
            sift_pg_base::guard::write_opt(lazy_out, true);
        }
        for k in 0..spec.nkeys as usize {
            if col >= 0 {
                break;
            }
            col = slot_raising(di, *pipe.key_slot.add(k), read);
        }
        for j in 0..fvec {
            if col >= 0 {
                break;
            }
            if sift_agg_vec_fclause(pipe.spec, j) == 0 && *pipe.arg_slot.add(j as usize) >= 0 {
                col = slot_raising(di, *pipe.arg_slot.add(j as usize), read);
            }
        }
        if !pipe.rows.is_null() {
            for c in 0..di.ncols {
                if col >= 0 {
                    break;
                }
                if !(*read.add(c as usize)).is_null() {
                    col = c;
                }
            }
        }
        g.groups_col = col;
        g.raise_groups = col >= 0;
        if !g.raise_groups {
            let mut ctx = PairsRaiseCtx { di: di_ptr, read };
            let mut fr = requests::PipeExec::default();
            fr.i32s[0] = 6;
            fr.arg0 = pipe_ptr.cast_mut().cast();
            fr.arg1 = pairs_slot_raising_cb as *mut c_void;
            fr.arg2 = (&raw mut ctx).cast();
            g.filter_col = fr.execute()?.arg0.cast();
        }
        Ok(g)
    }
}

/// Exported C-ABI replacement for `sift_un_late_row_gate`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
pub unsafe fn sift_un_late_row_gate(
    pipe: *const CSiftAggPipe,
    di: *const CSiftUnDeriveIns,
    read: *const *mut c_void,
    lazy: *const bool,
    on: *mut bool,
    lazy_out: *mut bool,
) -> CSiftAggPipeGate {
    pg_call_ret(CSiftAggPipeGate::zeroed(), || {
        // SAFETY: caller provides valid pointers.
        unsafe { late_row_gate_inner(pipe, di, read, lazy, on, lazy_out) }
    })
}
