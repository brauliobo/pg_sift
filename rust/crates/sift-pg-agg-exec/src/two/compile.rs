//! Arm collection and outer key/set/agg compilation for Sift Two-Level Aggregate,
//! split from `two_plan_api.rs`.

use crate::abi::pg_leaves::list_len;
use crate::abi::pg_leaves::list_nth_i32;
use crate::abi::pg_leaves::list_nth_ptr;
use crate::shared::pg_host::TwoHostOp;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_GEN_PG, SAGG_MAX, SAGG_MIN};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::spec::CSiftAggCall;
use crate::c_host::{sift_host_alloc, sift_host_realloc};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::pg_host::CTgvIo;
use crate::two::abi::{
    CTwoArm, CTwoPlan, SIFT_AGG_MAX_KEYS, pg_bms_add_member, pg_bms_free, pg_bms_is_member,
    pg_equal, pg_expr_type_info, pg_lappend, pg_lappend_int, pg_list_member, pg_node_op,
    pg_pull_vars, two_call,
};
use crate::two::disjoint::two_row_id;
use crate::two::plan_exports::{
    sift_rs_two_agg_kind_shape_ok, sift_rs_two_build_set_mask, sift_rs_two_check_arm_shape,
    sift_rs_two_classify_agg_arg, sift_rs_two_is_numeric_gen_agg,
};
use crate::two::spine::two_side;

use sift_pg_base::abi::consts::AGG_REFUSE_AGGREGATE;
use sift_pg_base::abi::consts::AGG_REFUSE_KEY;
use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
pub const AGG_REFUSE_TWO_ARMS: u32 = 13;

unsafe fn pg_strdup_msg(s: &str, eb: *mut SiftErrBuf) -> Result<*mut c_char, SiftStatus> {
    let raw =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), s.len() + 1, 0, false, eb) };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    // SAFETY: copies `s` and NUL terminator into freshly allocated PG memory.
    unsafe { sift_pg_base::guard::write_cstr(raw.cast::<u8>(), s.as_ref()) };
    Ok(raw.cast::<c_char>())
}

pub unsafe fn refused(
    t: &mut CTwoPlan,
    code: u32,
    msg: &str,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if t.why.is_null() {
        t.why_code = code;
        t.why = unsafe { pg_strdup_msg(msg, eb) }?;
    }
    Ok(false)
}

pub unsafe fn two_phvs(
    n: *mut c_void,
    t: &mut CTwoPlan,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default()
        .integers(&[18])
        .ptrs((n, (t as *mut CTwoPlan)));
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    let [_, _, rewritten, ..] = io.p;
    Ok(rewritten)
}

unsafe fn add_arm(
    t: &mut CTwoPlan,
    rel: *mut c_void,
    vars: *mut sift_abi::PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut io = CTgvIo::default().integers(&[19]).ptrs((rel,));
        two_call(TwoHostOp::Plan as u32, &mut io, eb)?;
        let arm_no = t.narms + 1;
        let [usable_value, is_custom, ..] = io.b;
        if !usable_value {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                eb,
            );
        }
        let [shape_flags, ..] = io.u;
        let f = shape_flags;
        let shape = sift_rs_two_check_arm_shape(
            (f & 1) != 0,
            (f & 2) != 0,
            (f & 4) != 0,
            (f & 8) != 0,
            (f & 16) != 0,
            (f & 32) != 0,
            (f & 64) != 0,
            (f & 128) != 0,
            (f & 256) != 0,
            (f & 512) != 0,
        );
        if shape == 1 {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!(
                    "arm {arm_no} is not an aggregate (it has DISTINCT, windows, grouping sets or no GROUP BY)"
                ),
                eb,
            );
        }
        if shape == 2 {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has an OFFSET 0 optimization fence"),
                eb,
            );
        }
        if shape == 3 {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has LIMIT without ORDER BY"),
                eb,
            );
        }
        let [_, subroot, arm_path, ..] = io.p;
        let sub = subroot;
        let path = arm_path;
        let is_sift = is_custom;
        if path.is_null() {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has no usable aggregate path"),
                eb,
            );
        }
        if is_sift {
            t.candidate = true;
        }
        let id = two_row_id(sub, eb)?;
        let nv = list_len(vars);
        let mut cols: *mut sift_abi::PgList = ptr::null_mut();
        for i in 0..nv {
            let mut cio = CTgvIo::default()
                .integers(&[20])
                .ptrs((sub, list_nth_ptr(vars, i)));
            two_call(TwoHostOp::Plan as u32, &mut cio, eb)?;
            let [_, _, target_expr, ..] = cio.p;
            if target_expr.is_null() {
                return refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                    eb,
                );
            }
            cols = {
                let [_, _, target_expr, ..] = cio.p;
                pg_lappend(cols, target_expr, eb)
            }?;
        }
        let scan_path = super::ops::subquery_path(t.root, rel, path, sub, vars, i64::from(t.ncols))
            .map_err(|e| crate::guard::write_error(eb, &e))?;
        if t.narms == t.arm_capacity {
            t.arm_capacity = (t.arm_capacity * 2).max(1);
            let bytes = (t.arm_capacity as usize) * size_of::<CTwoArm>();
            let raw = if t.arm.is_null() {
                sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, eb)
            } else {
                sift_host_realloc(t.arm.cast(), ptr::null_mut(), bytes, eb)
            };
            if raw.is_null() {
                return Err(SiftStatus::ErrOom);
            }
            t.arm = raw.cast::<CTwoArm>();
        }

        *t.arm.add(t.narms as usize) = CTwoArm {
            rel: rel.cast(),
            sub,
            cols,
            id,
            path: scan_path,
        };

        t.narms += 1;
        Ok(true)
    }
}

unsafe fn collect_arms(
    t: &mut CTwoPlan,
    parent_rti: u32,
    parent_vars: *mut c_void,
    visited: &mut *mut sift_abi::PgBitmapset,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if pg_bms_is_member(parent_rti as c_int, *visited) {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                "the UNION ALL arms contain a cycle",
                eb,
            );
        }
        *visited = pg_bms_add_member(*visited, parent_rti as c_int, eb)?;
        let mut aio = CTgvIo::default().integers(&[22]).ptrs((t.root,));
        two_call(TwoHostOp::Plan as u32, &mut aio, eb)?;
        let [_, append_relations, ..] = aio.p;
        let arl = append_relations;
        let n = list_len(arl.cast());
        let mut found = false;
        for i in 0..n {
            let ai = list_nth_ptr(arl.cast(), i);
            let mut cio = CTgvIo::default()
                .integers(&[23, i64::from(t.ncols)])
                .ptrs((t.root, ai, parent_vars))
                .unsigned(&[u64::from(parent_rti)]);
            two_call(TwoHostOp::Plan as u32, &mut cio, eb)?;
            let [parent_matches, valid_child, inherited, ..] = cio.b;
            if !parent_matches {
                continue;
            }
            found = true;
            if !valid_child {
                let arm_no = t.narms + 1;
                return refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                    eb,
                );
            }
            let [_, child_index, ..] = cio.u;
            let child_rti = child_index as u32;
            let [_, _, _, child_rel, child_columns, ..] = cio.p;
            let child = child_rel;
            let child_vars = child_columns;
            if inherited {
                if !collect_arms(t, child_rti, child_vars, visited, eb)? {
                    return Ok(false);
                }
            } else if !add_arm(t, child, child_vars.cast(), eb)? {
                return Ok(false);
            }
        }
        Ok(found && t.narms > 0)
    }
}

pub unsafe fn arms_of(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default()
        .integers(&[24])
        .ptrs((t.root, t.rel))
        .unsigned(&[u64::from(t.srti)]);
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    let [_, column_count, ..] = io.i;
    t.ncols = column_count as c_int;
    let [inherited, ..] = io.b;
    if !inherited {
        return Ok(unsafe {
            let [_, _, arm_vars, ..] = io.p;
            add_arm(t, t.rel, arm_vars.cast(), eb)
        }? && t.candidate);
    }
    let mut visited = ptr::null_mut();
    let found = unsafe { collect_arms(t, t.srti, ptr::null_mut(), &mut visited, eb) }?;
    unsafe { pg_bms_free(visited) };
    Ok(found && t.candidate)
}

unsafe fn input_of(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let e2 = unsafe { two_phvs(e, t, eb) }?;
    let n = list_len(t.inputs);
    for i in 0..n {
        let inp = list_nth_ptr(t.inputs, i);
        if unsafe { pg_equal(inp, e2, eb) }? {
            return Ok(i + 1);
        }
    }
    t.inputs = unsafe { pg_lappend(t.inputs, e2, eb) }?;
    Ok(list_len(t.inputs))
}

unsafe fn cell_expr_ok(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let e2 = unsafe { two_phvs(e, t, eb) }?;
    let [valid, ..] = unsafe { pg_node_op(9, e2, eb) }?.b;
    if !valid {
        return Ok(false);
    }
    let vars = unsafe { pg_pull_vars(e2, false, eb) }?;
    let n = list_len(vars);
    for i in 0..n {
        if unsafe { two_side(t, list_nth_ptr(vars, i), eb) }? < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn input_col(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<CSiftAggCol, SiftStatus> {
    let e2 = unsafe { two_phvs(e, t, eb) }?;
    let (_, typid, _, collid) = unsafe { pg_expr_type_info(e2, eb) }?;
    let native = crate::host::sift_agg_type_native(typid);
    let attno = unsafe { input_of(t, e2, eb) }?;
    let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
    col.attno = attno;
    col.typid = typid;
    col.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
    col.collid = collid;
    Ok(col)
}

pub unsafe fn compile_keys(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut io = CTgvIo::default().integers(&[25]).ptrs((t.root,));
        two_call(TwoHostOp::Plan as u32, &mut io, eb)?;
        let [has_sets, has_sort_value, has_group_value, ..] = io.b;
        let sets = has_sets;
        let has_sort = has_sort_value;
        let has_group = has_group_value;
        let [_, processed_groups, ..] = io.p;
        let pgc = processed_groups;
        let nge = list_len(t.group_exprs);
        let key_raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nge.max(1) as usize) * size_of::<CSiftAggCol>(),
            0,
            true,
            eb,
        );
        if key_raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        (*t.spec).key = key_raw.cast::<CSiftAggCol>();
        t.sorted = !sets && has_sort;
        let npgc = list_len(pgc.cast());
        for idx in 0..nge {
            let e = list_nth_ptr(t.group_exprs, idx);
            let mut cio = CTgvIo::default().integers(&[10]).ptrs((e,));
            two_call(TwoHostOp::Node as u32, &mut cio, eb)?;
            let [non_null_constant, ..] = cio.b;
            if non_null_constant && !sets {
                continue;
            }
            let nkeys = (*t.spec).nkeys;
            let ok = if (nkeys as usize) < SIFT_AGG_MAX_KEYS && cell_expr_ok(t, e, eb)? {
                let k = input_col(t, e, eb)?;
                let supported = super::ops::key_supported(k.typid, k.collid, k.scale as i16)
                    .map_err(|e| crate::guard::write_error(eb, &e))?;
                if supported {
                    *(*t.spec).key.add(nkeys as usize) = k;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !ok {
                let knum = nkeys + 1;
                return refused(
                    t,
                    AGG_REFUSE_KEY,
                    &format!("the outer key {knum} is not one the node groups by"),
                    eb,
                );
            }
            (*t.spec).nkeys += 1;

            super::ops::add_target(&mut t.scan_tlist, e)
                .map_err(|e| crate::guard::write_error(eb, &e))?;
            if idx < npgc {
                let sgc = list_nth_ptr(pgc.cast(), idx);
                let mut sio = CTgvIo::default().integers(&[26]).ptrs((sgc,));
                two_call(TwoHostOp::Plan as u32, &mut sio, eb)?;
                let [sort_operator, ..] = sio.u;
                let sortop = sort_operator as u32;
                let [nulls_first, ..] = sio.b;
                let nf = nulls_first;
                t.sorted &= sortop != 0;
                let (_, _, _, coll) = pg_expr_type_info(e, eb)?;
                let mut item = pg_lappend_int(ptr::null_mut(), (*t.spec).nkeys, eb)?;
                item = pg_lappend_int(item, sortop as c_int, eb)?;
                item = pg_lappend_int(item, coll as c_int, eb)?;
                item = pg_lappend_int(item, c_int::from(nf), eb)?;
                t.sort = (pg_lappend(t.sort.cast(), item.cast(), eb)?).cast();
            }
        }
        (*t.spec).constant_groups = (*t.spec).nkeys == 0 && has_group && !sets;
        Ok(true)
    }
}

unsafe fn key_index_of(t: &CTwoPlan, sref: u32, eb: *mut SiftErrBuf) -> Result<c_int, SiftStatus> {
    let group_position = unsafe {
        super::ops::group_index(t.root.cast(), u64::from(sref))
            .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    Ok(group_position as c_int)
}

pub unsafe fn compile_sets(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut io = CTgvIo::default().integers(&[28]).ptrs((t.root,));
        two_call(TwoHostOp::Plan as u32, &mut io, eb)?;
        let [_, grouping_sets, ..] = io.p;
        let sets = grouping_sets;
        let nsets = list_len(sets.cast());
        let raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nsets.max(1) as usize) * size_of::<u32>(),
            0,
            false,
            eb,
        );
        if raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        (*t.spec).set_mask = raw.cast::<u32>();
        for i in 0..nsets {
            let set = list_nth_ptr(sets.cast(), i);
            let n = list_len(set.cast());
            let mut idxs = Vec::with_capacity(n.max(0) as usize);
            for j in 0..n {
                let sref = list_nth_i32(set.cast(), j) as u32;
                idxs.push(key_index_of(t, sref, eb)?);
            }
            let mut mask = 0u32;
            if !sift_rs_two_build_set_mask(idxs.as_ptr(), n, &mut mask) {
                return refused(
                    t,
                    AGG_REFUSE_KEY,
                    "a grouping set of the outer statement is not over its keys",
                    eb,
                );
            }

            let at = (*t.spec).nsets as usize;
            *(*t.spec).set_mask.add(at) = mask;
            (*t.spec).nsets += 1;
        }
        Ok(true)
    }
}

unsafe fn compile_agg(
    t: &mut CTwoPlan,
    a: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default().integers(&[1]).ptrs((a,));
    unsafe { two_call(TwoHostOp::AggCall as u32, &mut io, eb) }?;
    let [local_aggregate, known, row_input, ..] = io.b;
    if !local_aggregate {
        return Ok(false);
    }
    let mut g: CSiftAggCall = unsafe { core::mem::zeroed() };
    let [result_type, ..] = io.u;
    g.restype = result_type as u32;
    let is_known = known;
    let [_, argument_count, ..] = io.i;
    let nargs = argument_count as c_int;
    let is_row = row_input;
    let mut is_gen = false;
    if is_known {
        let [_, aggregate_kind, ..] = io.u;
        g.kind = aggregate_kind as u32;
        if !sift_rs_two_agg_kind_shape_ok(g.kind, nargs, is_row) {
            return Ok(false);
        }
    } else {
        let mut gio = CTgvIo::default().integers(&[2]).ptrs((a,));
        unsafe { two_call(TwoHostOp::AggCall as u32, &mut gio, eb) }?;
        let ok_gen = unsafe {
            let [_, name_ptr, ..] = gio.p;
            let [numeric, strict, ordered, distinct, variadic, ..] = gio.b;
            sift_rs_two_is_numeric_gen_agg(
                numeric,
                name_ptr.cast::<c_char>().cast_const(),
                strict,
                ordered,
                distinct,
                nargs,
                is_row,
                variadic,
            )
        };
        if !ok_gen {
            return Ok(false);
        }
        g.kind = SAGG_GEN_PG;
        is_gen = true;
    }
    let mut aio = CTgvIo::default()
        .integers(&[3])
        .ptrs((a,))
        .unsigned(&[u64::from(g.kind)]);
    unsafe { two_call(TwoHostOp::AggCall as u32, &mut aio, eb) }?;
    let [input_kind, ..] = aio.u;
    g.kind = input_kind as u32;
    let [_, argument, ..] = aio.p;
    let arg = argument;
    if !arg.is_null() {
        let (_, _, _, coll) = unsafe { pg_expr_type_info(arg, eb) }?;
        if !unsafe { cell_expr_ok(t, arg, eb) }? {
            return Ok(false);
        }
        g.arg = unsafe { input_col(t, arg, eb) }?;
        let (takes, order_ok, native) = unsafe {
            super::ops::aggregate_support(
                g.kind,
                g.arg.typid,
                coll,
                !is_gen,
                g.kind == SAGG_MIN || g.kind == SAGG_MAX,
            )
            .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        let act = sift_rs_two_classify_agg_arg(
            is_gen,
            g.kind,
            g.arg.typid,
            !is_gen && takes,
            !is_gen && order_ok,
            native,
        );
        if act == 0 {
            return Ok(false);
        }
        if act == 2 {
            let mut gen_io =
                CTgvIo::default()
                    .integers(&[5])
                    .ptrs(((t as *mut CTwoPlan), a, (&raw mut g), arg));
            unsafe { two_call(TwoHostOp::AggCall as u32, &mut gen_io, eb) }?;
            let [compiled, ..] = gen_io.b;
            return Ok(compiled);
        }
        if act == 3 {
            let fuse_index = unsafe {
                super::labels::sift_two_dist_fuse_key(t, a, g.arg.typid)
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            g.dist_fuse_key = fuse_index;
        }
    }
    unsafe {
        let at = (*t.spec).naggs as usize;
        *(*t.spec).agg.add(at) = g;
        (*t.spec).naggs += 1;
    }
    Ok(true)
}

pub unsafe fn compile_aggs(
    t: &mut CTwoPlan,
    exprs: *mut sift_abi::PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let all = pg_pull_vars(exprs.cast(), true, eb)?;
        let nall = list_len(all);
        let mut aggs: *mut c_void = ptr::null_mut();
        for i in 0..nall {
            let n = list_nth_ptr(all, i);
            let [_, tag, ..] = pg_node_op(12, n, eb)?.i;
            if (tag == 1 || tag == 2) && !pg_list_member(aggs.cast(), n, eb)? {
                aggs = (pg_lappend(aggs.cast(), n, eb)?).cast();
            }
        }
        let na = list_len(aggs.cast());
        let agg_raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (na.max(1) as usize) * size_of::<CSiftAggCall>(),
            0,
            true,
            eb,
        );
        let fn_sz = { super::ops::SIFT_AGG_FUNC_SIZE };
        let func_raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (na.max(1) as usize) * fn_sz,
            0,
            true,
            eb,
        );
        if agg_raw.is_null() || func_raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }

        (*t.spec).agg = agg_raw.cast::<CSiftAggCall>();
        (*t.spec).func = func_raw;

        for idx in 0..na {
            let n = list_nth_ptr(aggs.cast(), idx);
            let mut in_tl = false;
            let ntl = list_len(t.scan_tlist);
            for k in 0..ntl {
                let te = list_nth_ptr(t.scan_tlist, k);
                let mut teo = CTgvIo::default().integers(&[13]).ptrs((te,));
                two_call(TwoHostOp::Node as u32, &mut teo, eb)?;
                if {
                    let [_, target_expr, ..] = teo.p;
                    pg_equal(target_expr, n, eb)
                }? {
                    in_tl = true;
                    break;
                }
            }
            if in_tl {
                continue;
            }
            let mut tio = CTgvIo::default().integers(&[12]).ptrs((n,));
            two_call(TwoHostOp::Node as u32, &mut tio, eb)?;
            let [_, node_kind, ..] = tio.i;
            let ok = if node_kind == 1 {
                compile_agg(t, n, eb)?
            } else {
                let compiled = super::ops_exec::compile_grouping(core::ptr::from_mut(t).cast(), n)
                    .map_err(|e| crate::guard::write_error(eb, &e))?;
                compiled
            };
            if !ok {
                let num = idx + 1;
                return refused(
                    t,
                    AGG_REFUSE_AGGREGATE,
                    &format!("the outer aggregate {num} is not one the node folds the cells into"),
                    eb,
                );
            }

            super::ops::add_target(&mut t.scan_tlist, n)
                .map_err(|e| crate::guard::write_error(eb, &e))?;
        }
        Ok(true)
    }
}
