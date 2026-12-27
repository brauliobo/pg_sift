//! Rust outer-spine & dimension-join planner logic for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_spine.c`, 528 LOC).

use crate::abi::pg_leaves::list_len;
use crate::abi::pg_leaves::list_nth_i32;
use crate::abi::pg_leaves::list_nth_oid;
use crate::abi::pg_leaves::list_nth_ptr;
use crate::shared::pg_host::TwoHostOp;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{PgList, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_alloc;
use crate::shared::pg_host::CTgvIo;
use crate::two::abi::{
    CTwoDim, CTwoPlan, TWO_DIM_INNER, TWO_DIM_SEMI, pg_bms_add_member, pg_bms_is_member,
    pg_bms_next_member, pg_lappend, pg_lappend_int, pg_lappend_oid, pg_node_op, pg_pull_vars,
    two_call,
};
use crate::two::plan_exports::{
    sift_rs_two_classify_join_dim, sift_rs_two_join_dims_within_budget,
    sift_rs_two_resolve_vars_side, sift_rs_two_vars_in_step_rels,
};

pub unsafe fn vars_side(
    t: &CTwoPlan,
    e: *mut c_void,
    split_dim: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let vars = unsafe { pg_pull_vars(e, false, eb) }?;
    let n = list_len(vars);
    let mut sides = Vec::with_capacity(n.max(0) as usize);
    for idx in 0..n {
        let vio = unsafe { pg_node_op(6, list_nth_ptr(vars, idx), eb) }?;
        let mut s: c_int = -2;
        let [_, level, attribute, ..] = vio.i;
        if level == 0 && attribute > 0 {
            let [relation, ..] = vio.u;
            let varno = relation as u32;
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

pub unsafe fn two_side(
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
    let [forbidden, has_vars, ..] = hio.b;
    if forbidden || !has_vars {
        return Ok(false);
    }
    let vars = unsafe { pg_pull_vars(e, false, eb) }?;
    let n = list_len(vars);
    let mut sides = Vec::with_capacity(n.max(0) as usize);
    for idx in 0..n {
        let v = list_nth_ptr(vars, idx);
        let vio = unsafe { pg_node_op(6, v, eb) }?;
        let [_, level, attribute, ..] = vio.i;
        let s = if level == 0 && attribute > 0 {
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut io = CTgvIo::default().integers(&[0]).ptrs((ri.cast_mut(),));
        two_call(TwoHostOp::Plan as u32, &mut io, eb)?;
        let [equality, null_safe_value, ..] = io.b;
        if !equality {
            return Ok(false);
        }
        let null_safe = null_safe_value;
        let [operator_id, collation_id, ..] = io.u;
        let opno = operator_id as u32;
        let collid = collation_id as u32;
        let l = {
            let [_, left_expr, ..] = io.p;
            crate::two::plan::two_phvs(left_expr, t, eb)
        }?;
        let r = {
            let [_, _, right_expr, ..] = io.p;
            crate::two::plan::two_phvs(right_expr, t, eb)
        }?;
        let mut hl = CTgvIo::default().integers(&[7]).ptrs((l,));
        two_call(TwoHostOp::Node as u32, &mut hl, eb)?;
        let mut hr = CTgvIo::default().integers(&[7]).ptrs((r,));
        two_call(TwoHostOp::Node as u32, &mut hr, eb)?;
        let [left_volatile, ..] = hl.b;
        let [right_volatile, ..] = hr.b;
        if left_volatile || right_volatile {
            return Ok(false);
        }
        let ls = vars_side(t, l, dim_idx, eb)?;
        let rs = vars_side(t, r, dim_idx, eb)?;
        if ls < 0 || rs < 0 || ls == rs {
            return Ok(false);
        }
        let left_has_vars =
            super::ops::contains_vars(l).map_err(|e| crate::guard::write_error(eb, &e))?;
        let right_has_vars =
            super::ops::contains_vars(r).map_err(|e| crate::guard::write_error(eb, &e))?;
        if !left_has_vars || !right_has_vars {
            return Ok(false);
        }
        let eff_op = if ls == 0 {
            opno
        } else {
            crate::abi::pg_leaves::c_try(|| super::ops::get_commutator(opno))
                .map_err(|e| crate::guard::write_error(eb, &e))?
        };
        let d = &mut *t.dim.add(dim_idx as usize);
        d.cell_keys = (pg_lappend(d.cell_keys.cast(), if ls == 0 { l } else { r }, eb)?).cast();
        d.spine_keys = pg_lappend(d.spine_keys, if ls == 0 { r } else { l }, eb)?;
        d.ops = pg_lappend_oid(d.ops, eff_op, eb)?;
        d.colls = pg_lappend_oid(d.colls, collid, eb)?;
        d.null_safe = pg_lappend_int(d.null_safe, c_int::from(null_safe), eb)?;
        Ok(eff_op != 0)
    }
}

struct JoinStep {
    restrictlist: *mut PgList,
    dim: *mut sift_abi::HostRelOptInfo,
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
        let mut io = CTgvIo::default().integers(&[1]).ptrs((p.cast_mut(), t.rel));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
        let [_, path_kind, ..] = io.i;
        if path_kind == 1 {
            return Ok(true); // reached t->rel
        }
        if path_kind != 2 {
            return Ok(false);
        }
        let [_, _, outer_path, inner_path, restrictions, ..] = io.p;
        let outer = outer_path;
        let inner = inner_path;
        let restrictlist = restrictions;
        let [join_type, ..] = io.u;
        let jtag = join_type as u8;
        let [has_outer, has_inner, ..] = io.b;
        let in_outer = has_outer;
        let in_inner = has_inner;
        if in_outer == in_inner {
            return Ok(false);
        }
        let arms_child = if in_outer { outer } else { inner };
        let dim_child = if in_outer { inner } else { outer };
        let mut uio = CTgvIo::default()
            .integers(&[2])
            .ptrs((dim_child, arms_child, t.rel));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut uio, eb) }?;
        let [unique_dimension, projected, ..] = uio.b;
        let k =
            sift_rs_two_classify_join_dim(jtag, in_outer, in_inner, unique_dimension, projected);
        if k < 0 {
            return Ok(false);
        }
        let [_, _, _, dimension_rel, ..] = uio.p;
        steps.push(JoinStep {
            restrictlist: restrictlist.cast(),
            dim: dimension_rel.cast(),
            kind: k,
        });
        p = arms_child;
    }
    Ok(false)
}

unsafe fn dim_join(
    t: &mut CTwoPlan,
    dim_idx: c_int,
    restrictlist: *const PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let n = list_len(restrictlist);
    // SAFETY: `t.dim` covers `dim_idx`.
    let dkind = unsafe { (*t.dim.add(dim_idx as usize)).kind };
    for i in 0..n {
        let ri = list_nth_ptr(restrictlist, i);
        let mut rio = CTgvIo::default().integers(&[3]).ptrs((ri,));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut rio, eb) }?;
        let [pushed_down, ..] = rio.b;
        let post = dkind != TWO_DIM_INNER && dkind != TWO_DIM_SEMI && pushed_down;
        if !post && unsafe { dim_pair(t, dim_idx, ri, eb) }? {
            continue;
        }
        let e = unsafe {
            let [_, clause, ..] = rio.p;
            crate::two::plan::two_phvs(clause, t, eb)
        }?;
        if !unsafe { in_step_rels(t, dim_idx, e, eb) }? {
            return Ok(false);
        }
        if post {
            t.post_quals = (unsafe { pg_lappend(t.post_quals.cast(), e, eb) }?).cast();
        } else {
            let d = unsafe { &mut *t.dim.add(dim_idx as usize) };
            d.match_quals = (unsafe { pg_lappend(d.match_quals.cast(), e, eb) }?).cast();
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut steps = Vec::new();
        if !decompose_join(t, p, &mut steps, eb)? || steps.is_empty() {
            return Ok(false);
        }
        steps.reverse();
        t.ndims = steps.len() as c_int;
        let raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            steps.len() * size_of::<CTwoDim>(),
            0,
            true,
            eb,
        );
        if raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        t.dim = raw.cast::<CTwoDim>();
        t.post_quals = ptr::null_mut();
        let mut drows = Vec::with_capacity(steps.len());
        let mut dwidths = Vec::with_capacity(steps.len());
        let mut dnattrs = Vec::with_capacity(steps.len());
        for (d, step) in steps.iter().enumerate() {
            let (valid, dimension_rows, dimension_width, columns, relids, cheapest) =
                super::ops::dimension_info(t.root.cast(), step.dim)
                    .map_err(|e| crate::guard::write_error(eb, &e))?;
            let dim = &mut *t.dim.add(d);
            dim.rel = step.dim.cast();
            dim.rels = relids;
            dim.path = cheapest;
            dim.kind = step.kind;
            if !valid {
                return Ok(false);
            }
            drows.push(dimension_rows);
            dwidths.push(dimension_width as c_int);
            dnattrs.push(columns as c_int);
        }
        let budget = crate::host::sift_hash_budget() as f64;
        if !sift_rs_two_join_dims_within_budget(
            drows.as_ptr(),
            dwidths.as_ptr(),
            dnattrs.as_ptr(),
            t.ndims,
            budget,
        ) {
            return Ok(false);
        }
        for (d, step) in steps.iter().enumerate() {
            if !dim_join(t, d as c_int, step.restrictlist, eb)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub unsafe fn two_candidates(
    root: *mut c_void,
    input: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default().integers(&[6]).ptrs((root, input));
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    let [_, relation_kind, ..] = io.i;
    if relation_kind == 1 {
        let [arms_relation, ..] = io.b;
        return Ok(if arms_relation {
            (unsafe { pg_lappend(ptr::null_mut(), input, eb) }?).cast()
        } else {
            ptr::null_mut()
        });
    }
    if relation_kind != 2 {
        return Ok(ptr::null_mut());
    }
    let [_, _, base_relids, ..] = io.p;
    let base = base_relids;
    let mut cands: *mut c_void = ptr::null_mut();
    let mut idx = -1;
    loop {
        idx = unsafe { pg_bms_next_member(base.cast(), idx) };
        if idx < 0 {
            break;
        }
        let mut cio = CTgvIo::default()
            .integers(&[7, i64::from(idx)])
            .ptrs((root,));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut cio, eb) }?;
        let [candidate, ..] = cio.b;
        if candidate {
            cands = (unsafe {
                let [_, candidate_rel, ..] = cio.p;
                pg_lappend(cands.cast(), candidate_rel, eb)
            }?)
            .cast();
        }
    }
    Ok(cands)
}

pub unsafe fn two_from(
    t: &mut CTwoPlan,
    cand: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default().integers(&[8]).ptrs((cand, t.input));
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    t.rel = cand;
    let [relation_id, ..] = io.u;
    t.srti = relation_id as u32;
    let [base_relation, ..] = io.b;
    if base_relation {
        return Ok(true);
    }
    let [_, _, paths, ..] = io.p;
    let pathlist = paths;
    let npaths = list_len(pathlist.cast());
    let mut best = CTwoPlan::default();
    let mut best_cost = -1.0f64;
    for i in 0..npaths {
        let p = list_nth_ptr(pathlist.cast(), i);
        let mut trial = *t;
        if unsafe { try_join_path(&mut trial, p, eb) }? {
            let mut dcost = 0.0f64;
            for d in 0..trial.ndims {
                let mut cio = CTgvIo::default()
                    .integers(&[9])
                    .ptrs((unsafe { (*trial.dim.add(d as usize)).path },));
                unsafe { two_call(TwoHostOp::Plan as u32, &mut cio, eb) }?;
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

pub unsafe fn two_pack_dims(
    dims_raw: *mut c_void,
    narms: c_int,
    custom_plans: *mut PgList,
    inputs: &mut *mut PgList,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if dims_raw.is_null() {
        return Ok(ptr::null_mut());
    }
    let raw_list = list_nth_ptr(dims_raw.cast(), 0);
    let post0 = list_nth_ptr(dims_raw.cast(), 1);
    let ndims = list_len(raw_list.cast());
    let mut rels_v = Vec::with_capacity(ndims as usize);
    let mut tlists_v = Vec::with_capacity(ndims as usize);
    let mut offs_v = Vec::with_capacity(ndims as usize);
    let mut offset = 0;
    for d in 0..ndims {
        let entry = list_nth_ptr(raw_list.cast(), d);
        let il = list_nth_ptr(entry.cast(), 1);
        let mut r: *mut sift_abi::PgBitmapset = ptr::null_mut();
        let nil = list_len(il.cast());
        for k in 0..nil {
            let m = list_nth_i32(il.cast(), k);
            r = unsafe { pg_bms_add_member(r, m, eb) }?;
        }
        let dp = list_nth_ptr(custom_plans, narms + d);
        let mut tio = CTgvIo::default().integers(&[10]).ptrs((dp,));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut tio, eb) }?;
        let [_, target_list, ..] = tio.p;
        let tl = target_list;
        rels_v.push(r);
        tlists_v.push(tl);
        offs_v.push(offset);
        offset += list_len(tl.cast());
    }
    let mutate = |node: *mut c_void,
                  outer_dim: c_int,
                  earlier_inner: bool|
     -> Result<*mut c_void, SiftStatus> {
        let mut mio = CTgvIo::default()
            .integers(&[11, i64::from(ndims), i64::from(outer_dim)])
            .ptrs((
                node,
                rels_v.as_ptr().cast_mut(),
                tlists_v.as_ptr().cast_mut(),
                offs_v.as_ptr().cast_mut(),
            ))
            .flags(&[earlier_inner]);
        unsafe { two_call(TwoHostOp::Plan as u32, &mut mio, eb) }?;
        let [_, _, _, _, rewritten, ..] = mio.p;
        Ok(rewritten)
    };
    *inputs = mutate((*inputs).cast(), -1, false)?.cast();
    let post = mutate(post0, -1, false)?;
    let mut packed: *mut PgList = ptr::null_mut();
    for d in 0..ndims {
        let entry = list_nth_ptr(raw_list.cast(), d);
        let ops = list_nth_ptr(entry.cast(), 4);
        let mut ops4 = unsafe { pg_lappend(ptr::null_mut(), list_nth_ptr(ops.cast(), 0), eb) }?;
        ops4 = unsafe { pg_lappend(ops4, list_nth_ptr(ops.cast(), 1), eb) }?;
        ops4 = unsafe { pg_lappend(ops4, list_nth_ptr(ops.cast(), 2), eb) }?;
        ops4 = unsafe { pg_lappend(ops4, mutate(list_nth_ptr(ops.cast(), 3), d, true)?, eb) }?;
        let mut item = unsafe { pg_lappend(ptr::null_mut(), list_nth_ptr(entry.cast(), 0), eb) }?;
        item = unsafe { pg_lappend(item, mutate(list_nth_ptr(entry.cast(), 2), -1, false)?, eb) }?;
        item = unsafe { pg_lappend(item, mutate(list_nth_ptr(entry.cast(), 3), d, false)?, eb) }?;
        item = unsafe { pg_lappend(item, ops4.cast(), eb) }?;
        packed = unsafe { pg_lappend(packed, item.cast(), eb) }?;
    }
    let mut res = unsafe { pg_lappend(ptr::null_mut(), packed.cast(), eb) }?;
    res = unsafe { pg_lappend(res, post, eb) }?;
    Ok(res.cast())
}

pub unsafe fn two_outer_parallel_safe(
    t: &CTwoPlan,
    output_rel: *mut c_void,
    having: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default().integers(&[12]).ptrs((
        t.root,
        t.inputs,
        having,
        output_rel,
        t.post_quals,
    ));
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    let [inputs_safe, ..] = io.b;
    if !inputs_safe {
        return Ok(false);
    }
    for dm in unsafe { sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) } {
        let nops = list_len(dm.ops);
        for k in 0..nops {
            let op = list_nth_oid(dm.ops, k);
            if !unsafe {
                super::ops::hash_parallel_safe(op).map_err(|e| crate::guard::write_error(eb, &e))
            }? {
                return Ok(false);
            }
        }
        let mut dio = CTgvIo::default().integers(&[13]).ptrs((
            t.root,
            dm.cell_keys,
            dm.spine_keys,
            dm.match_quals,
        ));
        unsafe { two_call(TwoHostOp::Plan as u32, &mut dio, eb) }?;
        let [dimension_safe, ..] = dio.b;
        if !dimension_safe {
            return Ok(false);
        }
    }
    if t.sorted {
        let ns = list_len(t.sort.cast());
        for i in 0..ns {
            let s = list_nth_ptr(t.sort.cast(), i);
            let op = list_nth_i32(s.cast(), 1) as u32;
            if !unsafe {
                super::ops::sort_parallel_safe(op).map_err(|e| crate::guard::write_error(eb, &e))
            }? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
