use crate::hooks::{
    SiftRsUnEmitArithPairsArgs, SiftRsUnEmitChunkArgs, SiftRsUnEmitChunkBatchedArgs,
    SiftRsUnPairBufPushArgs, sift_gather_width, sift_rs_un_emit_arith_pairs, sift_rs_un_emit_chunk,
    sift_rs_un_emit_chunk_batched, sift_rs_un_gather_pair_tail, sift_rs_un_gather_pair_vecs,
    sift_rs_un_late_elem_mask, sift_rs_un_late_pair_derive_on, sift_rs_un_pair_buf_drop,
    sift_rs_un_pair_buf_flush, sift_rs_un_pair_buf_new, sift_rs_un_pair_buf_push,
    sift_rs_un_prep_cells_sel, sift_un_emit_derive_ins, sift_vec_gather,
};
use crate::plan::abi::unnest::{
    CSiftUnArith, CSiftUnPairBuf, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM, SIFT_AGG_MAX_CASE,
    SIFT_AGG_MAX_COLS, SIFT_UN_BATCH, SIFT_UN_FN_EXISTS, SIFT_UN_FN_GROUPS, SIFT_UN_FN_JOIN,
    SVD_PG_EXPR, batch_sel_zero, col_is_flag, sift_vec_dense,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SIFT_GATHER_NONE;
use crate::plan::unnest::host::{
    get_typlenbyvalalign, mcxt_alloc, node_inspect, pull_var_clause, requests, rs_own,
};
use crate::plan::unnest::host_plan::{pgexpr_derive, pgexpr_info, pipe_gated, pipe_run};
use crate::plan::unnest::late::late_probe_check_inner;
use crate::plan::unnest::pairs::{join_reads, late_row_gate_inner, slot_holds};
use crate::plan::views::UnnestPipeView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftVxOut;
use sift_pg_agg_abi::exec_unnest_plan::CSiftUnEmit;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
use sift_pg_base::guard::opt_slice;
pub unsafe fn emit_arith_pairs_inner(em: &CSiftUnEmit, k: c_int, m: u32) -> Result<(), SiftError> {
    let view = UnnestPipeView::new(em);
    let Some(spec) = view.spec() else {
        return Ok(());
    };
    unsafe {
        let d = &spec.derive[k as usize];
        let ar = &opt_slice::<CSiftUnArith>(em.arith.cast(), spec.nderive as usize)[k as usize];
        let slot = (em.ncols + em.nel + k) as usize;
        let nslots = (em.ncols + em.nel + spec.nderive) as usize;
        let data = view.out_data(nslots)[slot];
        let valid = view.out_valid(nslots)[slot];
        let out = view.out(nslots);
        let mut in_vecs = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_CASE + 1];
        let kconst = f64::from_bits(d.aux as u64);
        for c in 0..ar.nin as usize {
            in_vecs[c] = out[ar.r#in[c] as usize].cast_const();
        }
        sift_pg_base::guard::call_host(|__err| {
            sift_rs_un_emit_arith_pairs(SiftRsUnEmitArithPairsArgs {
                m,
                obs_mask: (*em.obs).mask.as_ptr(),
                cval: opt_slice(d.cval.as_ptr(), 4),
                kconst,
                nin: ar.nin,
                in_vecs: opt_slice(in_vecs.as_ptr(), ar.nin.max(0) as usize),
                in_f64: opt_slice(ar.f64.as_ptr(), ar.nin.max(0) as usize),
                out_data: data.cast(),
                out_valid: valid,
                err: __err,
            })
        })?;
        crate::guard::opt_slice_mut(em.outv, nslots)[slot] =
            sift_vec_dense(data.cast(), valid, m as u16, SVEC_F64);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_un_emit_arith_pairs(em: *const CSiftUnEmit, k: c_int, m: u32) {
    pg_call(|| unsafe { emit_arith_pairs_inner(&*em, k, m) });
}
pub unsafe fn emit_pg_pairs_inner(em: &CSiftUnEmit, k: c_int) -> Result<(), SiftError> {
    unsafe {
        let nd = (*em.spec).nderive as usize;
        let nslots = (em.ncols + em.nel) as usize + nd;
        let pg = opt_slice(em.pg, nd)[k as usize];
        let (nin, _, _) = pgexpr_info(pg.cast(), ptr::null_mut(), 0)?;
        let slots = opt_slice(opt_slice(em.pgslot, nd)[k as usize], nin as usize);
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for c in 0..nin as usize {
            inp[c] = opt_slice(em.out, nslots)[slots[c] as usize].cast_const();
        }
        let pgout = em.pgout.cast::<CSiftVxOut>().add(k as usize);
        pgexpr_derive(pg.cast(), inp.as_ptr(), em.obs, pgout)?;
        crate::guard::opt_slice_mut(em.out, nslots)[(em.ncols + em.nel + k) as usize] =
            &raw mut (*pgout).vec;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_un_emit_pg_pairs(em: *const CSiftUnEmit, k: c_int) {
    pg_call(|| unsafe { emit_pg_pairs_inner(&*em, k) });
}
pub unsafe fn emit_derive_pairs_inner(em: &CSiftUnEmit, m: u32) -> Result<(), SiftError> {
    let view = UnnestPipeView::new(em);
    let (Some(pipe), Some(spec)) = (view.pipe(), view.spec()) else {
        return Ok(());
    };
    unsafe {
        let pairs = *em.obs;
        let on = if pipe.gate.is_null() {
            ptr::null()
        } else {
            (*pipe.gate).derive_on
        };
        let nderive = spec.nderive;
        let enabled = opt_slice(on, nderive as usize);
        let res = (|| -> Result<(), SiftError> {
            for k in 0..nderive {
                let active = on.is_null() || enabled[k as usize];
                if active {
                    *em.obs = pairs;
                } else {
                    *em.obs = batch_sel_zero(pairs.n_raw);
                }
                if spec.derive[k as usize].kind == SVD_PG_EXPR {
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
pub unsafe extern "C" fn sift_un_emit_derive_pairs(em: *const CSiftUnEmit, m: u32) {
    pg_call(|| unsafe { emit_derive_pairs_inner(&*em, m) });
}
pub unsafe fn emit_pairs_inner(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_un_gather_pair_vecs(em, fact, elems, m);
        emit_derive_pairs_inner(&*em, m)?;
        sift_rs_un_gather_pair_tail(em, m);
        let em = &*em;
        if (&*em.obs).n_active > 0 {
            pipe_run(em.pipe.cast(), em.out, em.obs)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_un_emit_pairs(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) {
    pg_call(|| unsafe { emit_pairs_inner(em, fact, elems, m) });
}
pub unsafe extern "C" fn sift_un_emit_cells(
    em_ptr: *const CSiftUnEmit,
    ev: *const CSiftVec,
    keep: *const u64,
    acc: *const c_void,
    m: u32,
) {
    pg_call(|| unsafe {
        let em = &*em_ptr;
        let view = UnnestPipeView::new(em);
        let bs = em.obs;
        sift_rs_un_prep_cells_sel(m, keep, em.eidx, bs);
        let nslots = (em.ncols + em.nel).max(0) as usize;
        let out = view.out(nslots);
        let out_valid = view.out_valid(nslots);
        let out_data = view.out_data(nslots);
        for (c, &used) in view.eused().iter().enumerate() {
            if used {
                let s = em.ncols as usize + c;
                sift_vec_gather(
                    out[s],
                    out_valid[s],
                    out_data[s].cast(),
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
            r.arg0 = em.pipe.cast();
            r.arg1 = em.out.cast();
            r.arg2 = bs.cast();
            r.arg3 = acc as *mut sift_abi::PgNode;
            r.execute()?;
        }
        Ok(())
    });
}
#[repr(C)]
struct GatedPair {
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
}
unsafe extern "C" fn gated_pair_cb(arg: *mut c_void) {
    unsafe {
        let gp = &*arg.cast::<GatedPair>();
        sift_un_emit_pairs(gp.em, gp.fact, gp.ev, 1);
    }
}
pub unsafe extern "C" fn sift_un_emit_late_row_stage(
    em_ptr: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut sift_abi::PgErrorData,
    err: *mut sift_abi::PgErrorData,
    at: u32,
    stage: c_int,
) {
    pg_call(|| unsafe {
        let em = &*em_ptr;
        let Some(x) = UnnestPipeView::new(em).ext() else {
            return Ok(());
        };
        let di = sift_un_emit_derive_ins(em_ptr);
        let mut on = [false; SIFT_AGG_MAX_DERIVE];
        let all = mcxt_alloc(
            ptr::null_mut(),
            ((di.ncols + 1) as usize) * size_of::<*mut PgNode>(),
            true,
        )?
        .cast::<*mut PgNode>();
        if !read.is_null() {
            sift_pg_base::guard::copy_opt(read, all.cast(), di.ncols.max(0) as usize);
        }
        crate::guard::opt_slice_mut(all, di.ncols as usize + 1)[di.ncols as usize] =
            if at == SIFT_UN_FN_JOIN {
                err.cast()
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
        crate::guard::opt_slice_mut(all, di.ncols as usize + 1)[di.ncols as usize] = err.cast();
        let eff_stage = if stage >= 0 { stage } else { x.td_after };
        if at == SIFT_UN_FN_EXISTS
            && (if x.elem.semi {
                x.nmain < x.ndims
            } else {
                eff_stage < x.nmain
            })
        {
            g.exists_err = err.cast();
            g.exists_stage = eff_stage;
        } else if at == SIFT_UN_FN_EXISTS && !x.resid.is_null() {
            let mut pos: u32 = if x.elem.semi { 1 } else { 0 };
            if !x.elem.semi {
                'outer: for (i, e) in
                    crate::plan::unnest::host::list_ptrs(x.resid.cast()).enumerate()
                {
                    let vars = pull_var_clause(e.cast(), PVC_RECURSE_PLACEHOLDERS)?;
                    for item in crate::plan::unnest::host::list_ptrs(vars.cast()) {
                        let vn = node_inspect(item)?;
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
            g.late_row = err.cast();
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
    });
}
pub unsafe extern "C" fn sift_un_emit_late_row(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut sift_abi::PgErrorData,
    err: *mut sift_abi::PgErrorData,
    at: u32,
) {
    unsafe { sift_un_emit_late_row_stage(em, fact, ev, row, read, err, at, -1) };
}
#[repr(C)]
struct LatePair {
    em: *const CSiftUnEmit,
    member: u32,
    err: *mut sift_abi::PgErrorData,
}
unsafe extern "C" fn reach_late_cb(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) {
    sift_pg_base::ffi_catch_or!((), {
        pg_call(|| unsafe {
            let lp = &*arg.cast::<LatePair>();
            if (*bs).n_active == 0 {
                return Ok(());
            }
            let em = &*lp.em;
            late_probe_check_inner(em.probe.cast(), em.econtext, lp.member, lp.err.cast())?;
            let Some(pipe) = UnnestPipeView::new(em).pipe() else {
                return Ok(());
            };
            let mut r = requests::PipeExec::default();
            if !pipe.sink.is_null() {
                r.i32s[0] = 8;
                r.arg0 = pipe.sink as *mut sift_abi::PgNode;
                r.arg1 = pipe.sink_arg.cast();
                r.arg2 = bs as *mut sift_abi::PgNode;
                r.arg3 = keyvec as *mut sift_abi::PgNode;
                r.arg4 = argvec as *mut sift_abi::PgNode;
            } else {
                r.i32s[0] = 7;
                r.arg0 = pipe.group.cast();
                r.arg1 = bs as *mut sift_abi::PgNode;
                r.arg2 = keyvec as *mut sift_abi::PgNode;
                r.arg3 = argvec as *mut sift_abi::PgNode;
            }
            r.execute()?;
            Ok(())
        });
    })
}
unsafe fn emit_late_pair_inner(
    em_ptr: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    err: *mut PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let em = &*em_ptr;
        let view = UnnestPipeView::new(em);
        let (Some(pipe), Some(x)) = (view.pipe(), view.ext()) else {
            return Ok(());
        };
        let outer = &*pipe.gate;
        let mut di = sift_un_emit_derive_ins(em_ptr);
        let mut lp = LatePair {
            em: em_ptr,
            member: k,
            err: err.cast(),
        };
        let mut read = [ptr::null_mut(); SIFT_AGG_MAX_COLS + 1];
        let mut on = [false; SIFT_AGG_MAX_DERIVE];
        let mut off = vec![false; pipe.njoined.max(1) as usize];
        let mut g = CSiftAggPipeGate::zero();
        g.joined_off = off.as_ptr();
        g.derive_on = on.as_ptr();
        sift_rs_un_late_pair_derive_on(
            &di,
            sift_rs_un_late_elem_mask(&x.elem),
            outer.derive_on,
            on.as_mut_ptr(),
        );
        for (j, jx) in crate::plan::unnest::host::list_ptrs(x.jexpr.cast()).enumerate() {
            let vars = pull_var_clause(jx.cast(), PVC_RECURSE_PLACEHOLDERS)?;
            off[j] = false;
            for item in crate::plan::unnest::host::list_ptrs(vars.cast()) {
                let vn = node_inspect(item)?;
                off[j] |= !slot_holds(
                    &x.elem,
                    &di,
                    opt_slice(on.as_ptr(), di.nderive.max(0) as usize),
                    pipe.rslot[(vn.i32s[1] - 1) as usize],
                    di.nderive,
                );
            }
        }
        if !outer.raise.is_null() {
            sift_pg_base::guard::copy_opt(
                outer.raise_arg.cast::<*mut PgNode>(),
                read.as_mut_ptr(),
                di.ncols.max(0) as usize,
            );
            g = *outer;
            g.derive_on = on.as_ptr();
        } else {
            g.reach = (reach_late_cb as *const u8).cast();
            g.reach_arg = (&raw mut lp).cast();
        }
        if x.late_joined {
            let mut raise_req = requests::PipeExec::default();
            raise_req.i32s[0] = 11;
            let raise_fn = raise_req.execute()?.arg0;
            read[di.ncols as usize] = err;
            di.late_elem = &x.elem;
            g.raise = raise_fn.cast_const().cast();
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
struct UnChunkCtx<'a> {
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    late: &'a [*mut sift_abi::PgErrorData],
}
unsafe fn un_chunk_flush_cb(arg: *mut c_void, m: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<UnChunkCtx<'_>>();
            emit_pairs_inner(c.em, c.fact, c.ev, m)
        })
    }
}
unsafe fn un_chunk_late_cb(arg: *mut c_void, k: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<UnChunkCtx<'_>>();
            let late = c.late[k as usize].cast();
            emit_late_pair_inner(c.em, c.fact, c.ev, c.row, k, late)
        })
    }
}
pub unsafe extern "C" fn sift_un_emit_chunk(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    late: *const *mut sift_abi::PgErrorData,
) -> u32 {
    pg_call_ret(0, || unsafe {
        let mut ctx = UnChunkCtx {
            em,
            fact,
            ev,
            row,
            late: opt_slice(late, nel as usize),
        };
        sift_pg_base::guard::host_out(0u32, |output, eb| {
            sift_rs_un_emit_chunk(SiftRsUnEmitChunkArgs {
                nel,
                row,
                batch_cap: SIFT_UN_BATCH as u32,
                keep,
                late: late.cast(),
                pidx: (*em).pidx,
                eidx: (*em).eidx,
                ctx: (&raw mut ctx).cast(),
                flush_fn: un_chunk_flush_cb,
                late_fn: un_chunk_late_cb,
                count_out: output,
                err: eb,
            })
        })
    })
}
#[repr(C)]
struct PairBufCtx<'a> {
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    late: &'a [*mut sift_abi::PgErrorData],
}
unsafe fn pair_buf_flush_cb(
    arg: *mut c_void,
    pidx: *const u32,
    eidx: *const u32,
    ev: *const CSiftVec,
    m: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<PairBufCtx<'_>>();
            let em = &*c.em;
            sift_pg_base::guard::copy_opt(pidx, em.pidx, m as usize);
            sift_pg_base::guard::copy_opt(eidx, em.eidx, m as usize);
            emit_pairs_inner(c.em, c.fact, ev, m)?;
            crate::plan::join::pg::mcxt_reset((&*c.buf).str_cx.cast())?;
            Ok(())
        })
    }
}
unsafe fn pair_buf_copy_cb(
    arg: *mut c_void,
    col: c_int,
    orig: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<PairBufCtx<'_>>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*c.buf).str_cx);
            let mut dr = requests::Datum::default();
            dr.i32s[0] = 0;
            dr.u64s[0] = orig;
            dr.i32s[1] = 0;
            dr.i32s[2] = i32::from((*c.buf).typlen[col as usize]);
            let copied = dr.execute();
            drop(_old_mcxt);
            *out = copied?.u64s[0];
            Ok(())
        })
    }
}
unsafe fn pair_buf_late_cb(arg: *mut c_void, k: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<PairBufCtx<'_>>();
            emit_late_pair_inner(c.em, c.fact, c.ev, c.row, k, c.late[k as usize].cast())
        })
    }
}
unsafe fn pair_buf_ensure_init(
    buf: *mut CSiftUnPairBuf,
    em: &CSiftUnEmit,
) -> Result<(), SiftError> {
    unsafe {
        let buffer = &mut *buf;
        if !buffer.rs.is_null() {
            return Ok(());
        }
        let mut mr = requests::Allocate::default();
        mr.i32s[0] = 5;
        mr.arg1 = em.pipe.cast();
        let parent = mr.execute()?.arg0;
        let mut cr = requests::Allocate::default();
        cr.i32s[0] = 6;
        cr.arg0 = parent;
        cr.arg1 = c"sift unnest pair buf strings".as_ptr() as *mut sift_abi::PgNode;
        buffer.str_cx = cr.execute()?.arg0.cast();
        let mut types = [0u32; SIFT_AGG_XELEM_COLS];
        let mut widths = [0usize; SIFT_AGG_XELEM_COLS];
        let mut typids = [0u32; SIFT_AGG_XELEM_COLS];
        let mut typbyval = [false; SIFT_AGG_XELEM_COLS];
        let pipe = &*em.pipe.cast::<CSiftAggPipe>();
        let elem = &(*(*em.spec).ext).elem;
        for c in 0..em.nel as usize {
            let t = opt_slice(pipe.r#type, (em.ncols + em.nel) as usize)[em.ncols as usize + c];
            types[c] = t;
            widths[c] = sift_gather_width(t);
            typids[c] = elem.col_type[c];
            buffer.typlen[c] = 0;
            if t == SVEC_DATUM {
                let (len, byval, _) = get_typlenbyvalalign(elem.col_type[c])?;
                buffer.typlen[c] = len;
                typbyval[c] = byval;
            }
        }
        buffer.rs = sift_rs_un_pair_buf_new(
            em.nel,
            opt_slice(types.as_ptr(), em.nel.max(0) as usize),
            opt_slice(widths.as_ptr(), em.nel.max(0) as usize),
            opt_slice(typids.as_ptr(), em.nel.max(0) as usize),
            opt_slice(buffer.typlen.as_ptr(), em.nel.max(0) as usize),
            opt_slice(typbyval.as_ptr(), em.nel.max(0) as usize),
        );
        buffer.own = rs_own(parent.cast(), buffer.rs.cast(), sift_rs_un_pair_buf_drop)?.cast();
        Ok(())
    }
}
pub unsafe fn sift_un_pair_buf_free(buf: *mut CSiftUnPairBuf) {
    pg_call(|| unsafe {
        let buffer = &*buf;
        if buffer.rs.is_null() {
            return Ok(());
        }
        let mut r = requests::PipeExec::default();
        r.i32s[0] = 14;
        r.arg0 = buffer.own.cast();
        r.execute()?;
        crate::plan::join::pg::mcxt_delete(buffer.str_cx.cast())?;
        *buf = CSiftUnPairBuf {
            rs: ptr::null_mut(),
            own: ptr::null_mut(),
            str_cx: ptr::null_mut(),
            typlen: [0; SIFT_AGG_XELEM_COLS],
        };
        Ok(())
    });
}
pub unsafe extern "C" fn sift_un_pair_buf_flush(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
) {
    pg_call(|| unsafe {
        if (*buf).rs.is_null() {
            return Ok(());
        }
        let mut ctx = PairBufCtx {
            buf,
            em,
            fact,
            ev: ptr::null(),
            row: 0,
            late: &[],
        };
        sift_pg_base::host_result!(sift_rs_un_pair_buf_flush(
            (*buf).rs.cast(),
            (&raw mut ctx).cast(),
            pair_buf_flush_cb
        ))
    });
}
pub unsafe extern "C" fn sift_un_pair_buf_push(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
) {
    pg_call(|| unsafe {
        pair_buf_ensure_init(buf, &*(em))?;
        let mut ctx = PairBufCtx {
            buf,
            em,
            fact,
            ev,
            row,
            late: &[],
        };
        sift_pg_base::guard::call_host(|__err| {
            sift_rs_un_pair_buf_push(SiftRsUnPairBufPushArgs {
                p: (*buf).rs.cast(),
                ev,
                row,
                k,
                cb_ctx: (&raw mut ctx).cast(),
                flush_fn: pair_buf_flush_cb,
                copy_fn: pair_buf_copy_cb,
                err: __err,
            })
        })
    });
}
pub unsafe extern "C" fn sift_un_emit_chunk_batched(
    buf: *mut CSiftUnPairBuf,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    late: *const *mut sift_abi::PgErrorData,
) -> u32 {
    pg_call_ret(0, || unsafe {
        pair_buf_ensure_init(buf, &*(em))?;
        let mut ctx = PairBufCtx {
            buf,
            em,
            fact,
            ev,
            row,
            late: opt_slice(late, nel as usize),
        };
        sift_pg_base::guard::host_out(0u32, |output, eb| {
            sift_rs_un_emit_chunk_batched(SiftRsUnEmitChunkBatchedArgs {
                p: (*buf).rs.cast(),
                ev,
                keep,
                nel,
                row,
                late: late.cast(),
                cb_ctx: (&raw mut ctx).cast(),
                flush_fn: pair_buf_flush_cb,
                copy_fn: pair_buf_copy_cb,
                late_fn: pair_buf_late_cb,
                count_out: output,
                err: eb,
            })
        })
    })
}
