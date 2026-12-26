//! Rust outer-spine & dimension-join planner logic for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_spine.c`, 528 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::two::abi::{
    CTwoDim, CTwoPlan, TWO_DIM_INNER, TWO_DIM_SEMI, pg_bms_add_member, pg_bms_is_member,
    pg_bms_next_member, pg_cat_op, pg_lappend, pg_lappend_int, pg_lappend_oid, pg_list_len,
    pg_list_nth, pg_list_nth_int, pg_list_nth_oid, pg_node_op, pg_pull_vars, two_call,
};
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_classify_join_dim, sift_rs_two_join_dims_within_budget,
    sift_rs_two_resolve_vars_side, sift_rs_two_vars_in_step_rels,
};
use crate::c_host::sift_host_alloc;
use crate::tgv_host::{CTgvIo, TWO_OP_NODE, TWO_OP_PLAN};

pub(crate) unsafe fn vars_side(
    t: &CTwoPlan,
    e: *mut c_void,
    split_dim: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let vars = unsafe { pg_pull_vars(e, false, eb) }?;
    let n = unsafe { pg_list_len(vars, eb) }?;
    let mut sides = Vec::with_capacity(n.max(0) as usize);
    for idx in 0..n {
        let vio = unsafe { pg_node_op(6, pg_list_nth(vars, idx, eb)?, eb) }?;
        let mut s: c_int = -2;
        if vio.i[1] == 0 && vio.i[2] > 0 {
            let varno = vio.u[0] as u32;
            if varno == t.srti {
                s = 0;
            } else {
                let lim = if split_dim < 0 {
                    t.ndims
                } else {
                    split_dim + 1
                };
                for d in 0..lim {
                    // SAFETY: `t.dim` covers `t.ndims` entries.
                    let rels = unsafe { (*t.dim.add(d as usize)).rels };
                    if unsafe { pg_bms_is_member(varno as c_int, rels) } {
                        s = if split_dim < 0 {
                            d + 1
                        } else if d == split_dim {
                            1
                        } else {
                            0
                        };
                        break;
                    }
                }
            }
        }
        sides.push(s);
    }
    Ok(unsafe { sift_rs_two_resolve_vars_side(sides.as_ptr(), n) })
}

pub(crate) unsafe fn two_side(
    t: &CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe { vars_side(t, e, -1, eb) }
}

unsafe fn in_step_rels(
    t: &CTwoPlan,
    dim_idx: c_int,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hio = unsafe { pg_node_op(7, e, eb) }?;
    if hio.b[0] || !hio.b[1] {
        return Ok(false);
    }
    let vars = unsafe { pg_pull_vars(e, false, eb) }?;
    let n = unsafe { pg_list_len(vars, eb) }?;
    let mut sides = Vec::with_capacity(n.max(0) as usize);
    for idx in 0..n {
        let v = unsafe { pg_list_nth(vars, idx, eb) }?;
        let vio = unsafe { pg_node_op(6, v, eb) }?;
        let s = if vio.i[1] == 0 && vio.i[2] > 0 {
            unsafe { two_side(t, v, eb) }?
        } else {
            -1
        };
        sides.push(s);
    }
    Ok(unsafe { sift_rs_two_vars_in_step_rels(sides.as_ptr(), n, dim_idx) })
}

unsafe fn dim_pair(
    t: &mut CTwoPlan,
    dim_idx: c_int,
    ri: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 0; // inspect RestrictInfo equality clause for dim_pair
    io.p[0] = ri.cast_mut();
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(false);
    }
    let null_safe = io.b[1];
    let opno = io.u[0] as u32;
    let collid = io.u[1] as u32;
    let l = unsafe { crate::agg::exec::two::plan::two_phvs(io.p[1], t, eb) }?;
    let r = unsafe { crate::agg::exec::two::plan::two_phvs(io.p[2], t, eb) }?;
    let mut hl = CTgvIo::default();
    hl.i[0] = 7;
    hl.p[0] = l;
    unsafe { two_call(TWO_OP_NODE, &mut hl, eb) }?;
    let mut hr = CTgvIo::default();
    hr.i[0] = 7;
    hr.p[0] = r;
    unsafe { two_call(TWO_OP_NODE, &mut hr, eb) }?;
    if hl.b[0] || hr.b[0] {
        return Ok(false);
    }
    let ls = unsafe { vars_side(t, l, dim_idx, eb) }?;
    let rs = unsafe { vars_side(t, r, dim_idx, eb) }?;
    if ls < 0 || rs < 0 || ls == rs {
        return Ok(false);
    }
    let mut pl = CTgvIo::default();
    pl.i[0] = 8; // pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS) != NIL
    pl.p[0] = l;
    unsafe { two_call(TWO_OP_NODE, &mut pl, eb) }?;
    let mut pr = CTgvIo::default();
    pr.i[0] = 8;
    pr.p[0] = r;
    unsafe { two_call(TWO_OP_NODE, &mut pr, eb) }?;
    if !pl.b[0] || !pr.b[0] {
        return Ok(false);
    }
    let eff_op = if ls == 0 {
        opno
    } else {
        unsafe { pg_cat_op(0, u64::from(opno), 0, eb) }?.u[0] as u32
    };
    // SAFETY: `t.dim` covers `dim_idx`.
    let d = unsafe { &mut *t.dim.add(dim_idx as usize) };
    d.cell_keys = unsafe { pg_lappend(d.cell_keys, if ls == 0 { l } else { r }, eb) }?;
    d.spine_keys = unsafe { pg_lappend(d.spine_keys, if ls == 0 { r } else { l }, eb) }?;
    d.ops = unsafe { pg_lappend_oid(d.ops, eff_op, eb) }?;
    d.colls = unsafe { pg_lappend_oid(d.colls, collid, eb) }?;
    d.null_safe = unsafe { pg_lappend_int(d.null_safe, c_int::from(null_safe), eb) }?;
    Ok(eff_op != 0)
}

struct JoinStep {
    restrictlist: *mut c_void,
    dim: *mut c_void,
    kind: c_int,
}

unsafe fn decompose_join(
    t: &CTwoPlan,
    mut p: *const c_void,
    steps: &mut Vec<JoinStep>,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut depth = 0usize;
    while depth < 256 {
        depth += 1;
        let mut io = CTgvIo::default();
        io.i[0] = 1; // strip_proj + inspect path (done / join / outer / inner / restrictlist / jtag / is_unique_dim)
        io.p[0] = p.cast_mut();
        io.p[1] = t.rel;
        unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
        if io.i[1] == 1 {
            return Ok(true); // reached t->rel
        }
        if io.i[1] != 2 {
            return Ok(false);
        }
        let outer = io.p[2];
        let inner = io.p[3];
        let restrictlist = io.p[4];
        let jtag = io.u[0] as u8;
        let in_outer = io.b[0];
        let in_inner = io.b[1];
        if in_outer == in_inner {
            return Ok(false);
        }
        let arms_child = if in_outer { outer } else { inner };
        let dim_child = if in_outer { inner } else { outer };
        let mut uio = CTgvIo::default();
        uio.i[0] = 2; // is_unique_dim(dim_child), dim_child->parent, strip_proj(arms_child)->parent == t->rel
        uio.p[0] = dim_child;
        uio.p[1] = arms_child;
        uio.p[2] = t.rel;
        unsafe { two_call(TWO_OP_PLAN, &mut uio, eb) }?;
        let k = sift_rs_two_classify_join_dim(jtag, in_outer, in_inner, uio.b[0], uio.b[1]);
        if k < 0 {
            return Ok(false);
        }
        steps.push(JoinStep {
            restrictlist,
            dim: uio.p[3],
            kind: k,
        });
        p = arms_child;
    }
    Ok(false)
}

unsafe fn dim_join(
    t: &mut CTwoPlan,
    dim_idx: c_int,
    restrictlist: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let n = unsafe { pg_list_len(restrictlist, eb) }?;
    // SAFETY: `t.dim` covers `dim_idx`.
    let dkind = unsafe { (*t.dim.add(dim_idx as usize)).kind };
    for i in 0..n {
        let ri = unsafe { pg_list_nth(restrictlist, i, eb) }?;
        let mut rio = CTgvIo::default();
        rio.i[0] = 3; // ri->is_pushed_down, ri->clause
        rio.p[0] = ri;
        unsafe { two_call(TWO_OP_PLAN, &mut rio, eb) }?;
        let post = dkind != TWO_DIM_INNER && dkind != TWO_DIM_SEMI && rio.b[0];
        if !post && unsafe { dim_pair(t, dim_idx, ri, eb) }? {
            continue;
        }
        let e = unsafe { crate::agg::exec::two::plan::two_phvs(rio.p[1], t, eb) }?;
        if !unsafe { in_step_rels(t, dim_idx, e, eb) }? {
            return Ok(false);
        }
        if post {
            t.post_quals = unsafe { pg_lappend(t.post_quals, e, eb) }?;
        } else {
            let d = unsafe { &mut *t.dim.add(dim_idx as usize) };
            d.match_quals = unsafe { pg_lappend(d.match_quals, e, eb) }?;
        }
    }
    // SAFETY: checks `cell_keys != NIL`.
    Ok(unsafe { !(*t.dim.add(dim_idx as usize)).cell_keys.is_null() })
}

unsafe fn try_join_path(
    t: &mut CTwoPlan,
    p: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut steps = Vec::new();
    if !unsafe { decompose_join(t, p, &mut steps, eb) }? || steps.is_empty() {
        return Ok(false);
    }
    steps.reverse();
    t.ndims = steps.len() as c_int;
    // SAFETY: allocates zeroed `TwoDim[ndims]` in `CurrentMemoryContext`.
    let raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            steps.len() * size_of::<CTwoDim>(),
            0,
            true,
            eb,
        )
    };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    t.dim = raw.cast::<CTwoDim>();
    t.post_quals = ptr::null_mut();
    let mut drows = Vec::with_capacity(steps.len());
    let mut dwidths = Vec::with_capacity(steps.len());
    let mut dnattrs = Vec::with_capacity(steps.len());
    for (d, step) in steps.iter().enumerate() {
        let mut dio = CTgvIo::default();
        dio.i[0] = 4; // dim rel info: base_relids, cheapest_total_path, ok, rows, width, nattrs
        dio.p[0] = t.root;
        dio.p[1] = step.dim;
        unsafe { two_call(TWO_OP_PLAN, &mut dio, eb) }?;
        // SAFETY: `t.dim` covers `steps.len()`.
        let dim = unsafe { &mut *t.dim.add(d) };
        dim.rel = step.dim;
        dim.rels = dio.p[2];
        dim.path = dio.p[3];
        dim.kind = step.kind;
        if !dio.b[0] {
            return Ok(false);
        }
        drows.push(dio.f[0]);
        dwidths.push(dio.i[1] as c_int);
        dnattrs.push(dio.i[2] as c_int);
    }
    let mut bio = CTgvIo::default();
    bio.i[0] = 5; // (double) sift_hash_budget()
    unsafe { two_call(TWO_OP_PLAN, &mut bio, eb) }?;
    if !unsafe {
        sift_rs_two_join_dims_within_budget(
            drows.as_ptr(),
            dwidths.as_ptr(),
            dnattrs.as_ptr(),
            t.ndims,
            bio.f[0],
        )
    } {
        return Ok(false);
    }
    for (d, step) in steps.iter().enumerate() {
        if !unsafe { dim_join(t, d as c_int, step.restrictlist, eb) }? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn two_candidates(
    root: *mut c_void,
    input: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 6; // input->reloptkind, arms_rel(root, input), base_relids
    io.p[0] = root;
    io.p[1] = input;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    if io.i[1] == 1 {
        return Ok(if io.b[0] {
            unsafe { pg_lappend(ptr::null_mut(), input, eb) }?
        } else {
            ptr::null_mut()
        });
    }
    if io.i[1] != 2 {
        return Ok(ptr::null_mut());
    }
    let base = io.p[2];
    let mut cands: *mut c_void = ptr::null_mut();
    let mut idx = -1;
    loop {
        idx = unsafe { pg_bms_next_member(base, idx) };
        if idx < 0 {
            break;
        }
        let mut cio = CTgvIo::default();
        cio.i[0] = 7; // check base rel idx is candidate subquery rel
        cio.p[0] = root;
        cio.i[1] = i64::from(idx);
        unsafe { two_call(TWO_OP_PLAN, &mut cio, eb) }?;
        if cio.b[0] {
            cands = unsafe { pg_lappend(cands, cio.p[1], eb) }?;
        }
    }
    Ok(cands)
}

pub(crate) unsafe fn two_from(
    t: &mut CTwoPlan,
    cand: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 8; // cand->relid, input->reloptkind == BASEREL, input->pathlist
    io.p[0] = cand;
    io.p[1] = t.input;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    t.rel = cand;
    t.srti = io.u[0] as u32;
    if io.b[0] {
        return Ok(true);
    }
    let pathlist = io.p[2];
    let npaths = unsafe { pg_list_len(pathlist, eb) }?;
    let mut best = CTwoPlan::default();
    let mut best_cost = -1.0f64;
    for i in 0..npaths {
        let p = unsafe { pg_list_nth(pathlist, i, eb) }?;
        let mut trial = *t;
        if unsafe { try_join_path(&mut trial, p, eb) }? {
            let mut dcost = 0.0f64;
            for d in 0..trial.ndims {
                let mut cio = CTgvIo::default();
                cio.i[0] = 9; // path->total_cost
                // SAFETY: `trial.dim` covers `trial.ndims`.
                cio.p[0] = unsafe { (*trial.dim.add(d as usize)).path };
                unsafe { two_call(TWO_OP_PLAN, &mut cio, eb) }?;
                dcost += cio.f[0];
            }
            if best_cost < 0.0 || dcost < best_cost {
                best = trial;
                best_cost = dcost;
            }
        }
    }
    if best_cost < 0.0 {
        return Ok(false);
    }
    *t = best;
    Ok(true)
}

pub(crate) unsafe fn two_pack_dims(
    dims_raw: *mut c_void,
    narms: c_int,
    custom_plans: *mut c_void,
    inputs: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if dims_raw.is_null() {
        return Ok(ptr::null_mut());
    }
    let raw_list = unsafe { pg_list_nth(dims_raw, 0, eb) }?;
    let post0 = unsafe { pg_list_nth(dims_raw, 1, eb) }?;
    let ndims = unsafe { pg_list_len(raw_list, eb) }?;
    let mut rels_v = Vec::with_capacity(ndims as usize);
    let mut tlists_v = Vec::with_capacity(ndims as usize);
    let mut offs_v = Vec::with_capacity(ndims as usize);
    let mut offset = 0;
    for d in 0..ndims {
        let entry = unsafe { pg_list_nth(raw_list, d, eb) }?;
        let il = unsafe { pg_list_nth(entry, 1, eb) }?;
        let mut r: *mut c_void = ptr::null_mut();
        let nil = unsafe { pg_list_len(il, eb) }?;
        for k in 0..nil {
            let m = unsafe { pg_list_nth_int(il, k, eb) }?;
            r = unsafe { pg_bms_add_member(r, m, eb) }?;
        }
        let dp = unsafe { pg_list_nth(custom_plans, narms + d, eb) }?;
        let mut tio = CTgvIo::default();
        tio.i[0] = 10; // dp->targetlist
        tio.p[0] = dp;
        unsafe { two_call(TWO_OP_PLAN, &mut tio, eb) }?;
        let tl = tio.p[1];
        rels_v.push(r);
        tlists_v.push(tl);
        offs_v.push(offset);
        offset += unsafe { pg_list_len(tl, eb) }?;
    }
    let mutate = |node: *mut c_void,
                  outer_dim: c_int,
                  earlier_inner: bool|
     -> Result<*mut c_void, SiftStatus> {
        let mut mio = CTgvIo::default();
        mio.i[0] = 11; // dim_vars_mutator via C expression_tree_mutator using rels/tlists/offs arrays
        mio.p[0] = node;
        mio.p[1] = rels_v.as_ptr().cast_mut().cast();
        mio.p[2] = tlists_v.as_ptr().cast_mut().cast();
        mio.p[3] = offs_v.as_ptr().cast_mut().cast();
        mio.i[1] = i64::from(ndims);
        mio.i[2] = i64::from(outer_dim);
        mio.b[0] = earlier_inner;
        unsafe { two_call(TWO_OP_PLAN, &mut mio, eb) }?;
        Ok(mio.p[4])
    };
    // SAFETY: `*inputs` is valid writable pointer.
    unsafe { *inputs = mutate(*inputs, -1, false)? };
    let post = mutate(post0, -1, false)?;
    let mut packed: *mut c_void = ptr::null_mut();
    for d in 0..ndims {
        let entry = unsafe { pg_list_nth(raw_list, d, eb) }?;
        let ops = unsafe { pg_list_nth(entry, 4, eb) }?;
        let mut ops4 = unsafe { pg_lappend(ptr::null_mut(), pg_list_nth(ops, 0, eb)?, eb) }?;
        ops4 = unsafe { pg_lappend(ops4, pg_list_nth(ops, 1, eb)?, eb) }?;
        ops4 = unsafe { pg_lappend(ops4, pg_list_nth(ops, 2, eb)?, eb) }?;
        ops4 = unsafe { pg_lappend(ops4, mutate(pg_list_nth(ops, 3, eb)?, d, true)?, eb) }?;
        let mut item = unsafe { pg_lappend(ptr::null_mut(), pg_list_nth(entry, 0, eb)?, eb) }?;
        item = unsafe { pg_lappend(item, mutate(pg_list_nth(entry, 2, eb)?, -1, false)?, eb) }?;
        item = unsafe { pg_lappend(item, mutate(pg_list_nth(entry, 3, eb)?, d, false)?, eb) }?;
        item = unsafe { pg_lappend(item, ops4, eb) }?;
        packed = unsafe { pg_lappend(packed, item, eb) }?;
    }
    let mut res = unsafe { pg_lappend(ptr::null_mut(), packed, eb) }?;
    res = unsafe { pg_lappend(res, post, eb) }?;
    Ok(res)
}

pub(crate) unsafe fn two_outer_parallel_safe(
    t: &CTwoPlan,
    output_rel: *mut c_void,
    having: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 12; // parallelModeOK + is_parallel_safe(inputs, having, reltarget->exprs, post_quals)
    io.p[0] = t.root;
    io.p[1] = t.inputs;
    io.p[2] = having;
    io.p[3] = output_rel;
    io.p[4] = t.post_quals;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(false);
    }
    for d in 0..t.ndims {
        // SAFETY: `t.dim` covers `t.ndims`.
        let dm = unsafe { &*t.dim.add(d as usize) };
        let nops = unsafe { pg_list_len(dm.ops, eb) }?;
        for k in 0..nops {
            let op = unsafe { pg_list_nth_oid(dm.ops, k, eb) }?;
            if !unsafe { pg_cat_op(1, u64::from(op), 0, eb) }?.b[0] {
                return Ok(false);
            }
        }
        let mut dio = CTgvIo::default();
        dio.i[0] = 13; // is_parallel_safe(root, list_make3(cell_keys, spine_keys, match_quals))
        dio.p[0] = t.root;
        dio.p[1] = dm.cell_keys;
        dio.p[2] = dm.spine_keys;
        dio.p[3] = dm.match_quals;
        unsafe { two_call(TWO_OP_PLAN, &mut dio, eb) }?;
        if !dio.b[0] {
            return Ok(false);
        }
    }
    if t.sorted {
        let ns = unsafe { pg_list_len(t.sort, eb) }?;
        for i in 0..ns {
            let s = unsafe { pg_list_nth(t.sort, i, eb) }?;
            let op = unsafe { pg_list_nth_int(s, 1, eb) }? as u32;
            if !unsafe { pg_cat_op(2, u64::from(op), 0, eb) }?.b[0] {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
