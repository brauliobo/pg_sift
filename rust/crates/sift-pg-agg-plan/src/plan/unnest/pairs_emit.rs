//! Submodule split from `pairs.rs`.

use crate::hooks::{sift_gather_width, sift_vec_gather};
use crate::hooks::{
    sift_rs_un_emit_arith_pairs, sift_rs_un_emit_chunk, sift_rs_un_emit_chunk_batched,
    sift_rs_un_pair_buf_drop, sift_rs_un_pair_buf_flush, sift_rs_un_pair_buf_new,
    sift_rs_un_pair_buf_push, sift_rs_un_prep_cells_sel,
};
use crate::hooks::{
    sift_rs_un_gather_pair_tail, sift_rs_un_gather_pair_vecs, sift_rs_un_late_pair_derive_on,
};
use crate::hooks::{sift_rs_un_late_elem_mask, sift_un_emit_derive_ins};
use crate::plan::abi::unnest::{
    CSiftUnArith, CSiftUnPairBuf, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM, SIFT_AGG_MAX_CASE,
    SIFT_AGG_MAX_COLS, SIFT_UN_BATCH, SIFT_UN_FN_EXISTS, SIFT_UN_FN_GROUPS, SIFT_UN_FN_JOIN,
    SVD_PG_EXPR, batch_sel_zero, col_is_flag, sift_vec_dense,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SIFT_GATHER_NONE;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    get_typlenbyvalalign, list_len, list_nth, mcxt_alloc, mcxt_switch, node_inspect,
    pull_var_clause, rs_own,
};
use crate::plan::unnest::host_plan::{pgexpr_derive, pgexpr_info, pipe_gated, pipe_run};
use crate::plan::unnest::late::late_probe_check_inner;
use crate::plan::unnest::pairs::{join_reads, late_row_gate_inner, slot_holds};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftVxOut;
use sift_pg_agg_abi::exec_unnest_plan::CSiftUnEmit;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
use sift_pg_base::host_result;

pub unsafe fn emit_arith_pairs_inner(em: &CSiftUnEmit, k: c_int, m: u32) -> Result<(), SiftError> {
    // SAFETY: `em`, `spec`, `arith`, `out*` are valid.
    unsafe {
        let d = &(*em.spec).derive[k as usize];
        let ar = &*em.arith.cast::<CSiftUnArith>().add(k as usize);
        let slot = (em.ncols + em.nel + k) as usize;
        let mut in_vecs = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_CASE + 1];
        let kconst = f64::from_bits(d.aux as u64);
        for c in 0..ar.nin as usize {
            in_vecs[c] = (*em.out.add(ar.r#in[c] as usize)).cast_const();
        }
        host_result!(sift_rs_un_emit_arith_pairs(
            m,
            (*em.obs).mask.as_ptr(),
            d.cval.as_ptr(),
            kconst,
            ar.nin,
            in_vecs.as_ptr(),
            ar.f64.as_ptr(),
            (*em.out_data.add(slot)).cast(),
            *em.out_valid.add(slot)
        ))?;
        *em.outv.add(slot) = sift_vec_dense(
            *em.out_data.add(slot),
            *em.out_valid.add(slot),
            m as u16,
            SVEC_F64,
        );
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_un_emit_arith_pairs`.
///
/// # Safety
/// `em` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_arith_pairs(em: *const CSiftUnEmit, k: c_int, m: u32) {
    pg_call(|| {
        // SAFETY: `em` is valid.
        unsafe { emit_arith_pairs_inner(&*em, k, m) }
    });
}

pub unsafe fn emit_pg_pairs_inner(em: &CSiftUnEmit, k: c_int) -> Result<(), SiftError> {
    // SAFETY: `em.pg[k]`, `em.pgslot[k]`, `em.pgout[k]` are valid.
    unsafe {
        let pg = *em.pg.add(k as usize);
        let (nin, _, _) = pgexpr_info(pg, ptr::null_mut(), 0)?;
        let slots = *em.pgslot.add(k as usize);
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for c in 0..nin as usize {
            inp[c] = (*em.out.add(*slots.add(c) as usize)).cast_const();
        }
        let pgout = em.pgout.cast::<CSiftVxOut>().add(k as usize);
        pgexpr_derive(pg, inp.as_ptr(), em.obs, pgout)?;
        *em.out.add((em.ncols + em.nel + k) as usize) = &raw mut (*pgout).vec;
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_un_emit_pg_pairs`.
///
/// # Safety
/// `em` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_pg_pairs(em: *const CSiftUnEmit, k: c_int) {
    pg_call(|| {
        // SAFETY: `em` is valid.
        unsafe { emit_pg_pairs_inner(&*em, k) }
    });
}

pub unsafe fn emit_derive_pairs_inner(em: &CSiftUnEmit, m: u32) -> Result<(), SiftError> {
    // SAFETY: `em`, `em.obs`, `em.pipe`, `em.spec` are valid.
    unsafe {
        let pairs = *em.obs;
        let pipe = &*em.pipe.cast::<CSiftAggPipe>();
        let on = if pipe.gate.is_null() {
            ptr::null()
        } else {
            (*pipe.gate).derive_on
        };
        let nderive = (*em.spec).nderive;
        let res = (|| -> Result<(), SiftError> {
            for k in 0..nderive {
                let active = on.is_null() || *on.add(k as usize);
                if active {
                    *em.obs = pairs;
                } else {
                    *em.obs = batch_sel_zero(pairs.n_raw);
                }
                if (*em.spec).derive[k as usize].kind == SVD_PG_EXPR {
                    emit_pg_pairs_inner(em, k)?;
                } else {
                    emit_arith_pairs_inner(em, k, m)?;
                }
            }
            Ok(())
        })();
        *em.obs = pairs;
        res
    }
}

/// Exported C-ABI replacement for `sift_un_emit_derive_pairs`.
///
/// # Safety
/// `em` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_derive_pairs(em: *const CSiftUnEmit, m: u32) {
    pg_call(|| {
        // SAFETY: `em` is valid.
        unsafe { emit_derive_pairs_inner(&*em, m) }
    });
}

pub unsafe fn emit_pairs_inner(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) -> Result<(), SiftError> {
    // SAFETY: `em`, `fact`, `elems` are valid.
    unsafe {
        sift_rs_un_gather_pair_vecs(em, fact, elems, m);
        emit_derive_pairs_inner(&*em, m)?;
        sift_rs_un_gather_pair_tail(em, m);
        if (*(*em).obs).n_active > 0 {
            pipe_run((*em).pipe.cast(), (*em).out, (*em).obs)?;
        }
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_un_emit_pairs`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_pairs(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) {
    pg_call(|| {
        // SAFETY: pointers are valid.
        unsafe { emit_pairs_inner(em, fact, elems, m) }
    });
}

/// Exported C-ABI replacement for `sift_un_emit_cells`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_cells(
    em_ptr: *const CSiftUnEmit,
    ev: *const CSiftVec,
    keep: *const u64,
    acc: *const c_void,
    m: u32,
) {
    pg_call(|| {
        // SAFETY: caller provides valid pointers.
        unsafe {
            let em = &*em_ptr;
            let bs = em.obs;
            sift_rs_un_prep_cells_sel(m, keep, em.eidx, bs);
            for c in 0..em.nel as usize {
                if *em.eused.add(c) {
                    let s = em.ncols as usize + c;
                    sift_vec_gather(
                        *em.out.add(s),
                        *em.out_valid.add(s),
                        *em.out_data.add(s),
                        ev.add(c),
                        em.eidx,
                        m,
                    );
                }
            }
            emit_derive_pairs_inner(em, m)?;
            if (*bs).n_active > 0 {
                let mut r = requests::PipeExec::default();
                r.i32s[0] = 4;
                r.arg0 = em.pipe;
                r.arg1 = em.out.cast();
                r.arg2 = bs.cast();
                r.arg3 = acc.cast_mut();
                r.execute()?;
            }
            Ok(())
        }
    });
}

#[repr(C)]
struct GatedPair {
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
}

unsafe extern "C" fn gated_pair_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to stack `GatedPair`.
    unsafe {
        let gp = &*arg.cast::<GatedPair>();
        sift_un_emit_pairs(gp.em, gp.fact, gp.ev, 1);
    }
}

/// Exported C-ABI replacement for `sift_un_emit_late_row_stage`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_late_row_stage(
    em_ptr: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    err: *mut c_void,
    at: u32,
    stage: c_int,
) {
    pg_call(|| {
        // SAFETY: caller provides valid pointers.
        unsafe {
            let em = &*em_ptr;
            let x = &*em.x;
            let di = sift_un_emit_derive_ins(em_ptr);
            let mut on = [false; SIFT_AGG_MAX_DERIVE];
            let all = mcxt_alloc(
                ptr::null_mut(),
                ((di.ncols + 1) as usize) * size_of::<*mut c_void>(),
                true,
            )?
            .cast::<*mut c_void>();
            if !read.is_null() {
                ptr::copy_nonoverlapping(read, all, di.ncols as usize);
            }
            *all.add(di.ncols as usize) = if at == SIFT_UN_FN_JOIN {
                err
            } else {
                ptr::null_mut()
            };
            let mut g = late_row_gate_inner(
                em.pipe.cast(),
                &di,
                all,
                ptr::null(),
                on.as_mut_ptr(),
                ptr::null_mut(),
            )?;
            *all.add(di.ncols as usize) = err;
            let eff_stage = if stage >= 0 { stage } else { x.td_after };
            if at == SIFT_UN_FN_EXISTS
                && (if x.elem.semi {
                    x.nmain < x.ndims
                } else {
                    eff_stage < x.nmain
                })
            {
                g.exists_err = err;
                g.exists_stage = eff_stage;
            } else if at == SIFT_UN_FN_EXISTS && !x.resid.is_null() {
                let mut pos: u32 = if x.elem.semi { 1 } else { 0 };
                if !x.elem.semi {
                    'outer: for i in 0..list_len(x.resid)? {
                        let e = list_nth(x.resid, i)?;
                        let vars = pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS)?;
                        for vi in 0..list_len(vars)? {
                            let vn = node_inspect(list_nth(vars, vi)?)?;
                            let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
                            if col_is_flag(rc) || rc.src == SAGG_SRC_ELEM {
                                pos = (i + 1) as u32;
                                break 'outer;
                            }
                        }
                    }
                }
                if pos > 0 && (g.first[0] == 0 || pos <= g.first[0]) {
                    g.first[0] = pos;
                    g.first_col[0] = di.ncols;
                }
            }
            if at != SIFT_UN_FN_GROUPS {
                g.late_row = err;
            } else if !g.raise_groups {
                g.groups_col = di.ncols;
                g.raise_groups = true;
            }
            *em.pidx = row;
            *em.eidx = SIFT_GATHER_NONE;
            let mut gp = GatedPair {
                em: em_ptr,
                fact,
                ev,
            };
            pipe_gated(em.pipe.cast(), &g, gated_pair_cb, (&raw mut gp).cast())
        }
    });
}

/// Exported C-ABI replacement for `sift_un_emit_late_row`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_late_row(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    err: *mut c_void,
    at: u32,
) {
    // SAFETY: forwards to `sift_un_emit_late_row_stage`.
    unsafe { sift_un_emit_late_row_stage(em, fact, ev, row, read, err, at, -1) };
}

#[repr(C)]
struct LatePair {
    em: *const CSiftUnEmit,
    member: u32,
    err: *mut c_void,
}

unsafe extern "C" fn reach_late_cb(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) {
    pg_call(|| {
        // SAFETY: `arg` points to stack `LatePair`.
        unsafe {
            let lp = &*arg.cast::<LatePair>();
            if (*bs).n_active == 0 {
                return Ok(());
            }
            let em = &*lp.em;
            late_probe_check_inner(em.probe, em.econtext, lp.member, lp.err)?;
            let pipe = &*em.pipe.cast::<CSiftAggPipe>();
            let mut r = requests::PipeExec::default();
            if !pipe.sink.is_null() {
                r.i32s[0] = 8;
                r.arg0 = pipe.sink.cast_mut();
                r.arg1 = pipe.sink_arg;
                r.arg2 = bs.cast_mut().cast();
                r.arg3 = keyvec.cast_mut().cast();
                r.arg4 = argvec.cast_mut().cast();
            } else {
                r.i32s[0] = 7;
                r.arg0 = pipe.group;
                r.arg1 = bs.cast_mut().cast();
                r.arg2 = keyvec.cast_mut().cast();
                r.arg3 = argvec.cast_mut().cast();
            }
            r.execute()?;
            Ok(())
        }
    });
}

unsafe fn emit_late_pair_inner(
    em_ptr: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    err: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: valid pointers in `em_ptr`.
    unsafe {
        let em = &*em_ptr;
        let pipe = &*em.pipe.cast::<CSiftAggPipe>();
        let outer = &*pipe.gate;
        let x = &*em.x;
        let mut di = sift_un_emit_derive_ins(em_ptr);
        let mut lp = LatePair {
            em: em_ptr,
            member: k,
            err,
        };
        let mut read = [ptr::null_mut::<c_void>(); SIFT_AGG_MAX_COLS + 1];
        let mut on = [false; SIFT_AGG_MAX_DERIVE];
        let mut off = vec![false; pipe.njoined.max(1) as usize];
        let mut g = CSiftAggPipeGate::zeroed();
        g.joined_off = off.as_ptr();
        g.derive_on = on.as_ptr();
        sift_rs_un_late_pair_derive_on(
            &di,
            sift_rs_un_late_elem_mask(&x.elem),
            outer.derive_on,
            on.as_mut_ptr(),
        );
        for j in 0..list_len(x.jexpr)? {
            let jx = list_nth(x.jexpr, j)?;
            let vars = pull_var_clause(jx, PVC_RECURSE_PLACEHOLDERS)?;
            off[j as usize] = false;
            for vi in 0..list_len(vars)? {
                let vn = node_inspect(list_nth(vars, vi)?)?;
                off[j as usize] |= !slot_holds(
                    &x.elem,
                    &di,
                    on.as_ptr(),
                    pipe.rslot[(vn.i32s[1] - 1) as usize],
                    di.nderive,
                );
            }
        }
        if !outer.raise.is_null() {
            ptr::copy_nonoverlapping(
                outer.raise_arg.cast::<*mut c_void>(),
                read.as_mut_ptr(),
                di.ncols as usize,
            );
            g = *outer;
            g.derive_on = on.as_ptr();
        } else {
            g.reach = reach_late_cb as *const c_void;
            g.reach_arg = (&raw mut lp).cast();
        }
        if x.late_joined {
            let mut raise_req = requests::PipeExec::default();
            raise_req.i32s[0] = 11;
            let raise_fn = raise_req.execute()?.arg0;
            read[di.ncols as usize] = err;
            di.late_elem = &x.elem;
            g.raise = raise_fn;
            g.raise_arg = read.as_ptr().cast();
            join_reads(pipe, &di, read.as_ptr(), &mut g)?;
        }
        *em.pidx = row;
        *em.eidx = k;
        let mut gp = GatedPair {
            em: em_ptr,
            fact,
            ev,
        };
        pipe_gated(em.pipe.cast(), &g, gated_pair_cb, (&raw mut gp).cast())
    }
}

#[repr(C)]
struct UnChunkCtx {
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    late: *const *mut c_void,
}

unsafe extern "C" fn un_chunk_flush_cb(
    arg: *mut c_void,
    m: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let c = &*arg.cast::<UnChunkCtx>();
            emit_pairs_inner(c.em, c.fact, c.ev, m)
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe extern "C" fn un_chunk_late_cb(
    arg: *mut c_void,
    k: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let c = &*arg.cast::<UnChunkCtx>();
            emit_late_pair_inner(c.em, c.fact, c.ev, c.row, k, *c.late.add(k as usize))
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// Exported C-ABI replacement for `sift_un_emit_chunk`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_chunk(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    late: *const *mut c_void,
) -> u32 {
    pg_call_ret(0, || {
        // SAFETY: valid pointers; callbacks run under `ffi_guard!`.
        unsafe {
            let mut ctx = UnChunkCtx {
                em,
                fact,
                ev,
                row,
                late,
            };
            sift_pg_base::guard::host_out(0u32, |output, eb| {
                sift_rs_un_emit_chunk(
                    nel,
                    row,
                    SIFT_UN_BATCH as u32,
                    keep,
                    late.cast(),
                    (*em).pidx,
                    (*em).eidx,
                    (&raw mut ctx).cast(),
                    un_chunk_flush_cb,
                    un_chunk_late_cb,
                    output,
                    eb,
                )
            })
        }
    })
}

#[repr(C)]
struct PairBufCtx {
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    late: *const *mut c_void,
}

unsafe extern "C" fn pair_buf_flush_cb(
    arg: *mut c_void,
    pidx: *const u32,
    eidx: *const u32,
    ev: *const CSiftVec,
    m: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let c = &*arg.cast::<PairBufCtx>();
            ptr::copy_nonoverlapping(pidx, (*c.em).pidx, m as usize);
            ptr::copy_nonoverlapping(eidx, (*c.em).eidx, m as usize);
            emit_pairs_inner(c.em, c.fact, ev, m)?;
            if !(*c.buf).str_cx.is_null() {
                let mut eb = SiftErrBuf::zeroed();
                let st = crate::hooks::sift_host_pg_mcxt_reset((*c.buf).str_cx, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe extern "C" fn pair_buf_copy_cb(
    arg: *mut c_void,
    col: c_int,
    orig: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let c = &*arg.cast::<PairBufCtx>();
            let old = mcxt_switch((*c.buf).str_cx)?;
            let mut dr = requests::Datum::default();
            dr.i32s[0] = 0;
            dr.u64s[0] = orig;
            dr.i32s[1] = 0;
            dr.i32s[2] = i32::from((*c.buf).typlen[col as usize]);
            let copied = dr.execute();
            let _ = mcxt_switch(old);
            *out = copied?.u64s[0];
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe extern "C" fn pair_buf_late_cb(
    arg: *mut c_void,
    k: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let c = &*arg.cast::<PairBufCtx>();
            emit_late_pair_inner(c.em, c.fact, c.ev, c.row, k, *c.late.add(k as usize))
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe fn pair_buf_ensure_init(
    buf: *mut CSiftUnPairBuf,
    em: &CSiftUnEmit,
) -> Result<(), SiftError> {
    // SAFETY: valid `buf` and `em`.
    unsafe {
        if !(*buf).rs.is_null() {
            return Ok(());
        }
        let mut mr = requests::Allocate::default();
        mr.i32s[0] = 5;
        mr.arg1 = em.pipe;
        let parent = mr.execute()?.arg0;
        let mut cr = requests::Allocate::default();
        cr.i32s[0] = 6;
        cr.arg0 = parent;
        cr.arg1 = c"sift unnest pair buf strings".as_ptr().cast_mut().cast();
        (*buf).str_cx = cr.execute()?.arg0.cast();
        let mut types = [0u32; SIFT_AGG_XELEM_COLS];
        let mut widths = [0usize; SIFT_AGG_XELEM_COLS];
        let mut typids = [0u32; SIFT_AGG_XELEM_COLS];
        let mut typbyval = [false; SIFT_AGG_XELEM_COLS];
        let pipe = &*em.pipe.cast::<CSiftAggPipe>();
        let elem = &(*(*em.spec).ext).elem;
        for c in 0..em.nel as usize {
            let t = *pipe.r#type.add(em.ncols as usize + c);
            types[c] = t;
            widths[c] = sift_gather_width(t);
            typids[c] = elem.col_type[c];
            (*buf).typlen[c] = 0;
            if t == SVEC_DATUM {
                let (len, byval, _) = get_typlenbyvalalign(elem.col_type[c])?;
                (*buf).typlen[c] = len;
                typbyval[c] = byval;
            }
        }
        (*buf).rs = sift_rs_un_pair_buf_new(
            em.nel,
            types.as_ptr(),
            widths.as_ptr(),
            typids.as_ptr(),
            (*buf).typlen.as_ptr(),
            typbyval.as_ptr(),
        );
        (*buf).own = rs_own(parent.cast(), (*buf).rs, sift_rs_un_pair_buf_drop)?;
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_un_pair_buf_free`.
///
/// # Safety
/// `buf` must be valid.
pub unsafe fn sift_un_pair_buf_free(buf: *mut CSiftUnPairBuf) {
    pg_call(|| {
        // SAFETY: `buf` is valid.
        unsafe {
            if (*buf).rs.is_null() {
                return Ok(());
            }
            let mut r = requests::PipeExec::default();
            r.i32s[0] = 14;
            r.arg0 = (*buf).own;
            r.execute()?;
            if !(*buf).str_cx.is_null() {
                let mut eb = SiftErrBuf::zeroed();
                let st = crate::hooks::sift_host_pg_mcxt_delete((*buf).str_cx, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
            }
            *buf = CSiftUnPairBuf {
                rs: ptr::null_mut(),
                own: ptr::null_mut(),
                str_cx: ptr::null_mut(),
                typlen: [0; SIFT_AGG_XELEM_COLS],
            };
            Ok(())
        }
    });
}

/// Exported C-ABI replacement for `sift_un_pair_buf_flush`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_pair_buf_flush(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
) {
    pg_call(|| {
        // SAFETY: valid pointers.
        unsafe {
            if (*buf).rs.is_null() {
                return Ok(());
            }
            let mut ctx = PairBufCtx {
                buf,
                em,
                fact,
                ev: ptr::null(),
                row: 0,
                late: ptr::null(),
            };
            sift_pg_base::host_result!(sift_rs_un_pair_buf_flush(
                (*buf).rs,
                (&raw mut ctx).cast(),
                pair_buf_flush_cb
            ))
        }
    });
}

/// Exported C-ABI replacement for `sift_un_pair_buf_push`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_pair_buf_push(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
) {
    pg_call(|| {
        // SAFETY: valid pointers.
        unsafe {
            pair_buf_ensure_init(buf, &*(em))?;
            let mut ctx = PairBufCtx {
                buf,
                em,
                fact,
                ev,
                row,
                late: ptr::null(),
            };
            host_result!(sift_rs_un_pair_buf_push(
                (*buf).rs,
                ev,
                row,
                k,
                (&raw mut ctx).cast(),
                pair_buf_flush_cb,
                pair_buf_copy_cb
            ))
        }
    });
}

/// Exported C-ABI replacement for `sift_un_emit_chunk_batched`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/pairs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_chunk_batched(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    late: *const *mut c_void,
) -> u32 {
    pg_call_ret(0, || {
        // SAFETY: valid pointers.
        unsafe {
            pair_buf_ensure_init(buf, &*(em))?;
            let mut ctx = PairBufCtx {
                buf,
                em,
                fact,
                ev,
                row,
                late,
            };
            sift_pg_base::guard::host_out(0u32, |output, eb| {
                sift_rs_un_emit_chunk_batched(
                    (*buf).rs,
                    ev,
                    keep,
                    nel,
                    row,
                    late.cast(),
                    (&raw mut ctx).cast(),
                    pair_buf_flush_cb,
                    pair_buf_copy_cb,
                    pair_buf_late_cb,
                    output,
                    eb,
                )
            })
        }
    })
}
