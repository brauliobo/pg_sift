use super::late_elem_mask;
use crate::hooks::{
    gather_rows, sift_gather_width, sift_rs_un_emit_arith_pairs, sift_rs_un_gather_pair_tail,
    sift_rs_un_gather_pair_vecs, sift_rs_un_late_pair_derive_on, sift_rs_un_pair_buf_drop, sift_rs_un_pair_buf_flush,
    sift_rs_un_pair_buf_push, sift_rs_un_prep_cells_sel, sift_un_emit_derive_ins,
};
use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{
    CSiftUnArith, CSiftUnPairBuf, CSiftVecParts, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM, SIFT_AGG_MAX_CASE,
    SIFT_AGG_MAX_COLS, SIFT_UN_FN_EXISTS, SIFT_UN_FN_GROUPS, SIFT_UN_FN_JOIN, SVD_PG_EXPR, batch_sel_zero, col_is_flag,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SIFT_GATHER_NONE;
use crate::plan::unnest::host::{get_typlenbyvalalign, mcxt_alloc, node_inspect, pull_var_clause, requests, rs_own};
use crate::plan::unnest::host_plan::{pgexpr_eval, pgexpr_info, pipe_gated, pipe_run};
use crate::plan::unnest::late::late_probe_check_inner;
use crate::plan::unnest::pairs::{join_reads, late_row_gate_inner, slot_holds};
use crate::plan::views::UnnestPipeView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64};
use sift_agg_exec::unnest::emit::{ChunkStep, UnnestPairBuf, drive_unnest_chunk, unnest_count_keep_bits};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftVxOut;
use sift_pg_agg_abi::exec_unnest_plan::CSiftUnEmit;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub unsafe fn emit_arith_pairs_inner(em: &CSiftUnEmit, k: c_int, m: u32) -> Result<(), SiftError> {
    let view = UnnestPipeView::new(em);
    let Some(spec) = view.spec() else {
        return Ok(());
    };
    unsafe {
        let d = &spec.derive[k as usize];
        let ar = &opt_slice::<CSiftUnArith>(em.arith.cast(), spec.nderive as usize)[k as usize];
        let slot = (em.ncols + em.nel + k) as usize;
        let nslots = view.nslots();
        let data = view.out_data(nslots)[slot];
        let valid = view.out_valid(nslots)[slot];
        let out = view.out(nslots);
        let mut in_vecs = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_CASE + 1];
        let kconst = f64::from_bits(d.aux as u64);
        for c in 0..ar.nin as usize {
            in_vecs[c] = out[ar.r#in[c] as usize].cast_const();
        }
        let n = ar.nin.max(0) as usize;
        sift_rs_un_emit_arith_pairs(
            &(*em.obs).mask,
            &d.cval[..4],
            kconst,
            &in_vecs[..n],
            &ar.f64[..n],
            crate::guard::opt_slice_mut(data.cast(), m as usize),
            crate::guard::opt_slice_mut(valid, sift_abi::agg::SIFT_VEC_WORDS),
        )?;
        crate::guard::opt_slice_mut(em.outv, nslots)[slot] = CSiftVec::from_parts(CSiftVecParts {
            data: data.cast(),
            valid,
            len: m as u16,
            r#type: SVEC_F64,
            dense: true,
            ..Default::default()
        })?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_un_emit_arith_pairs(em: *const CSiftUnEmit, k: c_int, m: u32) {
    pg_call(|| unsafe { emit_arith_pairs_inner(&*em, k, m) });
}
pub unsafe fn emit_pg_pairs_inner(em: &CSiftUnEmit, k: c_int) -> Result<(), SiftError> {
    let view = UnnestPipeView::new(em);
    unsafe {
        let nd = (*em.spec).nderive as usize;
        let nslots = view.nslots();
        let pg = opt_slice(em.pg, nd)[k as usize];
        let (nin, _, _) = pgexpr_info(pg.cast(), ptr::null_mut(), 0)?;
        let slots = opt_slice(opt_slice(em.pgslot, nd)[k as usize], nin as usize);
        let mut inp = [None; SIFT_AGG_MAX_COLS];
        for c in 0..nin as usize {
            inp[c] = opt_slice(em.out, nslots)[slots[c] as usize].as_ref();
        }
        let pgout = em.pgout.cast::<CSiftVxOut>().add(k as usize);
        pgexpr_eval(
            PgRef::from_raw(pg.cast()).ok_or_else(|| SiftError::invariant("missing unnest expression"))?,
            &inp,
            &*em.obs,
            Some(&mut *pgout),
        )?;
        crate::guard::opt_slice_mut(em.out, nslots)[(em.ncols + em.nel + k) as usize] = &raw mut (*pgout).vec;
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
        let on = if pipe.gate.is_null() { ptr::null() } else { (*pipe.gate).derive_on };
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
        let em = &*em;
        let facts = (!fact.is_null()).then(|| opt_slice(fact, em.ncols.max(0) as usize));
        sift_rs_un_gather_pair_vecs(em, facts, opt_slice(elems, em.nel.max(0) as usize), m)?;
        emit_derive_pairs_inner(em, m)?;
        sift_rs_un_gather_pair_tail(em, m)?;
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
        sift_rs_un_prep_cells_sel(
            opt_slice(keep, (m as usize).div_ceil(64)),
            crate::guard::opt_slice_mut(em.eidx, m as usize),
            &mut *bs,
        );
        let nslots = (em.ncols + em.nel).max(0) as usize;
        let out = view.out(nslots);
        let out_valid = view.out_valid(nslots);
        let out_data = view.out_data(nslots);
        for (c, &used) in view.eused().iter().enumerate() {
            if used {
                let s = em.ncols as usize + c;
                gather_rows(
                    out[s].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                    out_valid[s].cast::<[_; _]>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(out_data[s].cast()),
                    ev.add(c).as_ref(),
                    opt_slice(em.eidx, sift_pg_agg_exec::gather::gather_len(m)?),
                    m,
                )?;
            }
        }
        emit_derive_pairs_inner(em, m)?;
        if (*bs).n_active > 0 {
            let mut r = requests::PipeExec::default();
            r.i32s[0] = 4;
            r.arg0 = em.pipe.cast();
            r.arg1 = em.out.cast();
            r.arg2 = bs.cast();
            r.arg3 = acc as *mut PgNode;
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
        let all = mcxt_alloc(None, ((di.ncols + 1) as usize) * size_of::<*mut PgNode>(), true)?.cast::<*mut PgNode>();
        if !read.is_null() {
            sift_pg_base::guard::copy_opt(read, all.cast(), di.ncols.max(0) as usize);
        }
        crate::guard::opt_slice_mut(all, di.ncols as usize + 1)[di.ncols as usize] =
            if at == SIFT_UN_FN_JOIN { err.cast() } else { ptr::null_mut() };
        let mut g = late_row_gate_inner(em.pipe.cast(), &di, all, ptr::null(), on.as_mut_ptr(), ptr::null_mut())?;
        crate::guard::opt_slice_mut(all, di.ncols as usize + 1)[di.ncols as usize] = err.cast();
        let eff_stage = if stage >= 0 { stage } else { x.td_after };
        if at == SIFT_UN_FN_EXISTS && (if x.elem.semi { x.nmain < x.ndims } else { eff_stage < x.nmain }) {
            g.exists_err = err.cast();
            g.exists_stage = eff_stage;
        } else if at == SIFT_UN_FN_EXISTS && !x.resid.is_null() {
            let mut pos: u32 = if x.elem.semi { 1 } else { 0 };
            if !x.elem.semi {
                'outer: for (i, e) in crate::plan::unnest::host::list_ptrs(x.resid.cast()).enumerate() {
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
        let mut gp = GatedPair { em: em_ptr, fact, ev };
        pipe_gated(em.pipe.cast(), &g, gated_pair_cb, PgRef::from_raw((&raw mut gp).cast()))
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
    pg_call(|| unsafe {
        let lp = &*arg.cast::<LatePair>();
        if (*bs).n_active == 0 {
            return Ok(());
        }
        let em = &*lp.em;
        late_probe_check_inner(
            PgRef::from_raw(em.probe.cast()),
            PgRef::from_raw(em.econtext),
            lp.member,
            PgRef::from_raw(lp.err.cast()),
        )?;
        let Some(pipe) = UnnestPipeView::new(em).pipe() else {
            return Ok(());
        };
        let mut r = requests::PipeExec::default();
        if !pipe.sink.is_null() {
            r.i32s[0] = 8;
            r.arg0 = pipe.sink as *mut PgNode;
            r.arg1 = pipe.sink_arg.cast();
            r.arg2 = bs as *mut PgNode;
            r.arg3 = keyvec as *mut PgNode;
            r.arg4 = argvec as *mut PgNode;
        } else {
            r.i32s[0] = 7;
            r.arg0 = pipe.group.cast();
            r.arg1 = bs as *mut PgNode;
            r.arg2 = keyvec as *mut PgNode;
            r.arg3 = argvec as *mut PgNode;
        }
        r.execute()?;
        Ok(())
    });
}
unsafe fn emit_late_pair_inner(
    em_ptr: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    err: NodeOpt<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let em = &*em_ptr;
        let view = UnnestPipeView::new(em);
        let (Some(pipe), Some(x)) = (view.pipe(), view.ext()) else {
            return Ok(());
        };
        let outer = &*pipe.gate;
        let mut di = sift_un_emit_derive_ins(em_ptr);
        let mut lp = LatePair { em: em_ptr, member: k, err: err.as_ptr().cast() };
        let mut read = [ptr::null_mut(); SIFT_AGG_MAX_COLS + 1];
        let mut on = [false; SIFT_AGG_MAX_DERIVE];
        let mut off = vec![false; pipe.njoined.max(1) as usize];
        let mut g = CSiftAggPipeGate::zero();
        g.joined_off = off.as_ptr();
        g.derive_on = on.as_ptr();
        sift_rs_un_late_pair_derive_on(&di, late_elem_mask(&x.elem), outer.derive_on, on.as_mut_ptr());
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
            read[di.ncols as usize] = err.as_ptr();
            di.late_elem = &x.elem;
            g.raise = raise_fn.cast_const().cast();
            g.raise_arg = read.as_ptr().cast();
            join_reads(pipe, &di, read.as_ptr(), &mut g)?;
        }
        *em.pidx = row;
        *em.eidx = k;
        let mut gp = GatedPair { em: em_ptr, fact, ev };
        pipe_gated(em.pipe.cast(), &g, gated_pair_cb, PgRef::from_raw((&raw mut gp).cast()))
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
        let n = nel as usize;
        let keep = (!keep.is_null()).then(|| opt_slice(keep, n.div_ceil(64)));
        let late = opt_slice(late, n);
        drive_unnest_chunk(
            n,
            row,
            keep,
            |k| late.get(k).is_some_and(|p| !p.is_null()),
            |step| match step {
                ChunkStep::FlushPairs(parents, elements) => {
                    crate::guard::copy_opt(parents.as_ptr(), (*em).pidx, parents.len());
                    crate::guard::copy_opt(elements.as_ptr(), (*em).eidx, elements.len());
                    emit_pairs_inner(em, fact, ev, parents.len() as u32)
                }
                ChunkStep::LatePair(k) => {
                    emit_late_pair_inner(em, fact, ev, row, k, PgRef::from_raw(late[k as usize].cast()))
                }
            },
        )
    })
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
        crate::plan::join::pg::mcxt_delete(PgRef::from_raw(buffer.str_cx.cast()))?;
        *buf = CSiftUnPairBuf {
            rs: ptr::null_mut(),
            own: ptr::null_mut(),
            str_cx: ptr::null_mut(),
            typlen: [0; SIFT_AGG_XELEM_COLS],
        };
        Ok(())
    });
}
enum PairAction<'a> {
    Flush,
    Push(u32),
    Chunk { count: usize, keep: Option<&'a [u64]>, late: &'a [*mut sift_abi::PgErrorData] },
}

unsafe fn emit_buffered(
    buffer: &mut CSiftUnPairBuf,
    em: &CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    action: PairAction<'_>,
) -> Result<u32, SiftError> {
    unsafe {
        if buffer.rs.is_null() {
            let mut mr = requests::Allocate::default();
            mr.i32s[0] = 5;
            mr.arg1 = em.pipe.cast();
            let parent = mr.execute()?.arg0;
            let mut cr = requests::Allocate::default();
            cr.i32s[0] = 6;
            cr.arg0 = parent;
            cr.arg1 = c"sift unnest pair buf strings".as_ptr() as *mut PgNode;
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
            let n = em.nel.max(0) as usize;
            buffer.rs = Box::into_raw(Box::new(UnnestPairBuf::new(
                &types[..n],
                &widths[..n],
                &typids[..n],
                &buffer.typlen[..n],
                &typbyval[..n],
            )))
            .cast();
            buffer.own = rs_own(
                sift_pg_base::pg::McxtRef::from_raw(parent.cast()),
                PgRef::from_raw(buffer.rs.cast()),
                sift_rs_un_pair_buf_drop,
            )?
            .cast();
        }
        let pairs = &mut *buffer.rs.cast::<UnnestPairBuf>();
        let cx = buffer.str_cx;
        let flush = |parents: &[u32], elements: &[u32], vecs: &[CSiftVec]| {
            crate::guard::copy_opt(parents.as_ptr(), em.pidx, parents.len());
            crate::guard::copy_opt(elements.as_ptr(), em.eidx, elements.len());
            emit_pairs_inner(em, fact, vecs.as_ptr(), parents.len() as u32)?;
            crate::plan::join::pg::mcxt_reset(PgRef::from_raw(cx.cast()))
        };
        let copy = |typlen: i16, orig: u64| {
            McxtRef::from_raw(cx).switch(|| {
                let mut dr = requests::Datum::default();
                dr.u64s[0] = orig;
                dr.i32s[2] = i32::from(typlen);
                Ok(dr.execute()?.u64s[0])
            })
        };
        match action {
            PairAction::Flush => sift_rs_un_pair_buf_flush(pairs, flush)?,
            PairAction::Push(k) => {
                let vecs = if k == SIFT_GATHER_NONE { &[] } else { opt_slice(ev, pairs.nel) };
                sift_rs_un_pair_buf_push(pairs, vecs, row, k, flush, copy)?;
            }
            PairAction::Chunk { count, keep, late } => {
                for k in 0..count {
                    if let Some(&error) = late.get(k).filter(|e| !e.is_null()) {
                        sift_rs_un_pair_buf_flush(pairs, flush)?;
                        emit_late_pair_inner(em, fact, ev, row, k as u32, PgRef::from_raw(error.cast()))?;
                    } else if keep.is_none_or(|bits| (bits[k >> 6] >> (k & 63)) & 1 != 0) {
                        sift_rs_un_pair_buf_push(pairs, opt_slice(ev, pairs.nel), row, k as u32, flush, copy)?;
                    }
                }
                return Ok(unnest_count_keep_bits(keep, count));
            }
        }
        Ok(0)
    }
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
        emit_buffered(&mut *buf, &*em, fact, ptr::null(), 0, PairAction::Flush).map(drop)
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
    pg_call(|| unsafe { emit_buffered(&mut *buf, &*em, fact, ev, row, PairAction::Push(k)).map(drop) });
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
        let count = nel as usize;
        let keep = (!keep.is_null()).then(|| opt_slice(keep, count.div_ceil(64)));
        let late = opt_slice(late, count);
        emit_buffered(&mut *buf, &*em, fact, ev, row, PairAction::Chunk { count, keep, late })
    })
}
