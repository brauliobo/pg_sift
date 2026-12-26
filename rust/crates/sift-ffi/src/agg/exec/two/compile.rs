//! Arm collection and outer key/set/agg compilation for Sift Two-Level Aggregate,
//! split from `two_plan_api.rs`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_GEN_PG, SAGG_MAX, SAGG_MIN};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::CSiftAggCall;
use crate::agg::exec::two::abi::{
    CTwoArm, CTwoPlan, SIFT_AGG_MAX_KEYS, pg_bms_add_member, pg_bms_free, pg_bms_is_member,
    pg_cat_op, pg_equal, pg_expr_type_info, pg_lappend, pg_lappend_int, pg_list_len,
    pg_list_member, pg_list_nth, pg_list_nth_int, pg_node_op, pg_pull_vars, two_call,
};
use crate::agg::exec::two::disjoint::two_row_id;
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_agg_kind_shape_ok, sift_rs_two_build_set_mask, sift_rs_two_check_arm_shape,
    sift_rs_two_classify_agg_arg, sift_rs_two_is_numeric_gen_agg,
};
use crate::agg::exec::two::spine::two_side;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::c_host::{sift_host_alloc, sift_host_realloc};
use crate::tgv_host::{CTgvIo, TWO_OP_AGG_CALL, TWO_OP_NODE, TWO_OP_PLAN};

const SIFT_AGG_SCALE_DATUM: i16 = -1;
const AGG_REFUSE_AGGREGATE: u32 = 4;
const AGG_REFUSE_KEY: u32 = 5;
pub(crate) const AGG_REFUSE_TWO_ARMS: u32 = 13;

unsafe fn pg_strdup_msg(s: &str, eb: *mut SiftErrBuf) -> Result<*mut c_char, SiftStatus> {
    let raw =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), s.len() + 1, 0, false, eb) };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    // SAFETY: copies `s` and NUL terminator into freshly allocated PG memory.
    unsafe {
        ptr::copy_nonoverlapping(s.as_ptr(), raw.cast::<u8>(), s.len());
        *raw.cast::<u8>().add(s.len()) = 0;
    }
    Ok(raw.cast::<c_char>())
}

pub(crate) unsafe fn refused(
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

pub(crate) unsafe fn two_phvs(
    n: *mut c_void,
    t: &mut CTwoPlan,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 18; // sift_two_phvs mutator over n using t->root->outer_join_rels and t->srti/dim
    io.p[0] = n;
    io.p[1] = (t as *mut CTwoPlan).cast();
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    Ok(io.p[2])
}

unsafe fn add_arm(
    t: &mut CTwoPlan,
    rel: *mut c_void,
    vars: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 19; // inspect arm rel + subroot->parse shape flags + arm_agg_path
    io.p[0] = rel;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    let arm_no = t.narms + 1;
    if !io.b[0] {
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                eb,
            )
        };
    }
    let f = io.u[0];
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
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!(
                    "arm {arm_no} is not an aggregate (it has DISTINCT, windows, grouping sets or no GROUP BY)"
                ),
                eb,
            )
        };
    }
    if shape == 2 {
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has an OFFSET 0 optimization fence"),
                eb,
            )
        };
    }
    if shape == 3 {
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has LIMIT without ORDER BY"),
                eb,
            )
        };
    }
    let sub = io.p[1];
    let path = io.p[2];
    let is_sift = io.b[1];
    if path.is_null() {
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} has no usable aggregate path"),
                eb,
            )
        };
    }
    if is_sift {
        t.candidate = true;
    }
    let id = unsafe { two_row_id(sub, eb) }?;
    let nv = unsafe { pg_list_len(vars, eb) }?;
    let mut cols: *mut c_void = ptr::null_mut();
    for i in 0..nv {
        let mut cio = CTgvIo::default();
        cio.i[0] = 20; // get_tle_by_resno(sub->parse->targetList, v->varattno)->expr
        cio.p[0] = sub;
        cio.p[1] = unsafe { pg_list_nth(vars, i, eb) }?;
        unsafe { two_call(TWO_OP_PLAN, &mut cio, eb) }?;
        if cio.p[2].is_null() {
            return unsafe {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                    eb,
                )
            };
        }
        cols = unsafe { pg_lappend(cols, cio.p[2], eb) }?;
    }
    let mut pio = CTgvIo::default();
    pio.i[0] = 21; // create_subqueryscan_path + cell_target
    pio.p[0] = t.root;
    pio.p[1] = rel;
    pio.p[2] = path;
    pio.p[3] = sub;
    pio.p[4] = vars;
    pio.i[1] = i64::from(t.ncols);
    unsafe { two_call(TWO_OP_PLAN, &mut pio, eb) }?;
    if t.narms == t.arm_capacity {
        t.arm_capacity = (t.arm_capacity * 2).max(1);
        let bytes = (t.arm_capacity as usize) * size_of::<CTwoArm>();
        let raw = if t.arm.is_null() {
            unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, eb) }
        } else {
            unsafe { sift_host_realloc(t.arm.cast(), ptr::null_mut(), bytes, eb) }
        };
        if raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        t.arm = raw.cast::<CTwoArm>();
    }
    // SAFETY: `t.arm` has capacity > `t.narms`.
    unsafe {
        *t.arm.add(t.narms as usize) = CTwoArm {
            rel,
            sub,
            cols,
            id,
            path: pio.p[5],
        };
    }
    t.narms += 1;
    Ok(true)
}

unsafe fn collect_arms(
    t: &mut CTwoPlan,
    parent_rti: u32,
    parent_vars: *mut c_void,
    visited: &mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if unsafe { pg_bms_is_member(parent_rti as c_int, *visited) } {
        return unsafe {
            refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                "the UNION ALL arms contain a cycle",
                eb,
            )
        };
    }
    *visited = unsafe { pg_bms_add_member(*visited, parent_rti as c_int, eb) }?;
    let mut aio = CTgvIo::default();
    aio.i[0] = 22; // root->append_rel_list
    aio.p[0] = t.root;
    unsafe { two_call(TWO_OP_PLAN, &mut aio, eb) }?;
    let arl = aio.p[1];
    let n = unsafe { pg_list_len(arl, eb) }?;
    let mut found = false;
    for i in 0..n {
        let ai = unsafe { pg_list_nth(arl, i, eb) }?;
        let mut cio = CTgvIo::default();
        cio.i[0] = 23; // inspect AppendRelInfo for parent_rti -> match, valid, child_relid, child, child_inh, child_vars
        cio.p[0] = t.root;
        cio.p[1] = ai;
        cio.p[2] = parent_vars;
        cio.u[0] = u64::from(parent_rti);
        cio.i[1] = i64::from(t.ncols);
        unsafe { two_call(TWO_OP_PLAN, &mut cio, eb) }?;
        if !cio.b[0] {
            continue;
        }
        found = true;
        if !cio.b[1] {
            let arm_no = t.narms + 1;
            return unsafe {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                    eb,
                )
            };
        }
        let child_rti = cio.u[1] as u32;
        let child = cio.p[3];
        let child_vars = cio.p[4];
        if cio.b[2] {
            if !unsafe { collect_arms(t, child_rti, child_vars, visited, eb) }? {
                return Ok(false);
            }
        } else if !unsafe { add_arm(t, child, child_vars, eb) }? {
            return Ok(false);
        }
    }
    Ok(found && t.narms > 0)
}

pub(crate) unsafe fn arms_of(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 24; // rte->eref->colnames len, rte->inh, arm_vars if !inh
    io.p[0] = t.root;
    io.p[1] = t.rel;
    io.u[0] = u64::from(t.srti);
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    t.ncols = io.i[1] as c_int;
    if !io.b[0] {
        return Ok(unsafe { add_arm(t, t.rel, io.p[2], eb) }? && t.candidate);
    }
    let mut visited: *mut c_void = ptr::null_mut();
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
    let n = unsafe { pg_list_len(t.inputs, eb) }?;
    for i in 0..n {
        let inp = unsafe { pg_list_nth(t.inputs, i, eb) }?;
        if unsafe { pg_equal(inp, e2, eb) }? {
            return Ok(i + 1);
        }
    }
    t.inputs = unsafe { pg_lappend(t.inputs, e2, eb) }?;
    unsafe { pg_list_len(t.inputs, eb) }
}

unsafe fn cell_expr_ok(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let e2 = unsafe { two_phvs(e, t, eb) }?;
    if !unsafe { pg_node_op(9, e2, eb) }?.b[0] {
        return Ok(false);
    }
    let vars = unsafe { pg_pull_vars(e2, false, eb) }?;
    let n = unsafe { pg_list_len(vars, eb) }?;
    for i in 0..n {
        if unsafe { two_side(t, pg_list_nth(vars, i, eb)?, eb) }? < 0 {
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
    let native = unsafe { pg_cat_op(6, u64::from(typid), 0, eb) }?.b[0];
    let attno = unsafe { input_of(t, e2, eb) }?;
    let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
    col.attno = attno;
    col.typid = typid;
    col.scale = if native {
        0
    } else {
        i32::from(SIFT_AGG_SCALE_DATUM)
    };
    col.collid = collid;
    Ok(col)
}

pub(crate) unsafe fn compile_keys(
    t: &mut CTwoPlan,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 25; // parse->groupingSets != NIL, sortClause != NIL, groupClause != NIL, processed_groupClause
    io.p[0] = t.root;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    let sets = io.b[0];
    let has_sort = io.b[1];
    let has_group = io.b[2];
    let pgc = io.p[1];
    let nge = unsafe { pg_list_len(t.group_exprs, eb) }?;
    let key_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nge.max(1) as usize) * size_of::<CSiftAggCol>(),
            0,
            true,
            eb,
        )
    };
    if key_raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    // SAFETY: `t.spec` is valid.
    unsafe { (*t.spec).key = key_raw.cast::<CSiftAggCol>() };
    t.sorted = !sets && has_sort;
    let npgc = unsafe { pg_list_len(pgc, eb) }?;
    for idx in 0..nge {
        let e = unsafe { pg_list_nth(t.group_exprs, idx, eb) }?;
        let mut cio = CTgvIo::default();
        cio.i[0] = 10; // is non-null Const?
        cio.p[0] = e;
        unsafe { two_call(TWO_OP_NODE, &mut cio, eb) }?;
        if cio.b[0] && !sets {
            continue;
        }
        let nkeys = unsafe { (*t.spec).nkeys };
        let ok = if (nkeys as usize) < SIFT_AGG_MAX_KEYS && unsafe { cell_expr_ok(t, e, eb) }? {
            let k = unsafe { input_col(t, e, eb) }?;
            let mut kio = CTgvIo::default();
            kio.i[0] = 7; // check key col class (datum -> genkey_supported, else col_order_ok)
            kio.u[0] = u64::from(k.typid);
            kio.u[1] = u64::from(k.collid);
            kio.i[1] = i64::from(k.scale);
            unsafe { two_call(TWO_OP_AGG_CALL, &mut kio, eb) }?;
            if kio.b[0] {
                unsafe { *(*t.spec).key.add(nkeys as usize) = k };
                true
            } else {
                false
            }
        } else {
            false
        };
        if !ok {
            let knum = nkeys + 1;
            return unsafe {
                refused(
                    t,
                    AGG_REFUSE_KEY,
                    &format!("the outer key {knum} is not one the node groups by"),
                    eb,
                )
            };
        }
        unsafe { (*t.spec).nkeys += 1 };
        let mut tio = CTgvIo::default();
        tio.i[0] = 0; // sift_agg_tlist_add(&t->scan_tlist, e, NULL, false)
        tio.p[0] = (&raw mut t.scan_tlist).cast();
        tio.p[1] = e;
        unsafe { two_call(TWO_OP_AGG_CALL, &mut tio, eb) }?;
        if idx < npgc {
            let sgc = unsafe { pg_list_nth(pgc, idx, eb) }?;
            let mut sio = CTgvIo::default();
            sio.i[0] = 26; // sgc->sortop, sgc->nulls_first
            sio.p[0] = sgc;
            unsafe { two_call(TWO_OP_PLAN, &mut sio, eb) }?;
            let sortop = sio.u[0] as u32;
            let nf = sio.b[0];
            t.sorted &= sortop != 0;
            let (_, _, _, coll) = unsafe { pg_expr_type_info(e, eb) }?;
            let mut item = unsafe { pg_lappend_int(ptr::null_mut(), (*t.spec).nkeys, eb) }?;
            item = unsafe { pg_lappend_int(item, sortop as c_int, eb) }?;
            item = unsafe { pg_lappend_int(item, coll as c_int, eb) }?;
            item = unsafe { pg_lappend_int(item, c_int::from(nf), eb) }?;
            t.sort = unsafe { pg_lappend(t.sort, item, eb) }?;
        }
    }
    unsafe { (*t.spec).constant_groups = (*t.spec).nkeys == 0 && has_group && !sets };
    Ok(true)
}

unsafe fn key_index_of(t: &CTwoPlan, sref: u32, eb: *mut SiftErrBuf) -> Result<c_int, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 27; // search root->processed_groupClause for tleSortGroupRef == sref
    io.p[0] = t.root;
    io.u[0] = u64::from(sref);
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    Ok(io.i[1] as c_int)
}

pub(crate) unsafe fn compile_sets(
    t: &mut CTwoPlan,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 28; // root->parse->groupingSets
    io.p[0] = t.root;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    let sets = io.p[1];
    let nsets = unsafe { pg_list_len(sets, eb) }?;
    let raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nsets.max(1) as usize) * size_of::<u32>(),
            0,
            false,
            eb,
        )
    };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    unsafe { (*t.spec).set_mask = raw.cast::<u32>() };
    for i in 0..nsets {
        let set = unsafe { pg_list_nth(sets, i, eb) }?;
        let n = unsafe { pg_list_len(set, eb) }?;
        let mut idxs = Vec::with_capacity(n.max(0) as usize);
        for j in 0..n {
            let sref = unsafe { pg_list_nth_int(set, j, eb) }? as u32;
            idxs.push(unsafe { key_index_of(t, sref, eb) }?);
        }
        let mut mask = 0u32;
        if !unsafe { sift_rs_two_build_set_mask(idxs.as_ptr(), n, &mut mask) } {
            return unsafe {
                refused(
                    t,
                    AGG_REFUSE_KEY,
                    "a grouping set of the outer statement is not over its keys",
                    eb,
                )
            };
        }
        unsafe {
            let at = (*t.spec).nsets as usize;
            *(*t.spec).set_mask.add(at) = mask;
            (*t.spec).nsets += 1;
        }
    }
    Ok(true)
}

unsafe fn compile_agg(
    t: &mut CTwoPlan,
    a: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 1; // inspect Aggref: agglevelsup, restype, sift_agg_agg_kind, nargs, is_row, numeric_gen_agg fields, arg/filter
    io.p[0] = a;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(false);
    }
    let mut g: CSiftAggCall = unsafe { core::mem::zeroed() };
    g.restype = io.u[0] as u32;
    let is_known = io.b[1];
    let nargs = io.i[1] as c_int;
    let is_row = io.b[2];
    let mut is_gen = false;
    if is_known {
        g.kind = io.u[1] as u32;
        if !sift_rs_two_agg_kind_shape_ok(g.kind, nargs, is_row) {
            return Ok(false);
        }
    } else {
        let mut gio = CTgvIo::default();
        gio.i[0] = 2; // numeric_gen_agg fields
        gio.p[0] = a;
        unsafe { two_call(TWO_OP_AGG_CALL, &mut gio, eb) }?;
        let ok_gen = unsafe {
            sift_rs_two_is_numeric_gen_agg(
                gio.b[0],
                gio.p[1].cast::<c_char>().cast_const(),
                gio.b[1],
                gio.b[2],
                gio.b[3],
                nargs,
                is_row,
                gio.b[4],
            )
        };
        if !ok_gen {
            return Ok(false);
        }
        g.kind = SAGG_GEN_PG;
        is_gen = true;
    }
    let mut aio = CTgvIo::default();
    aio.i[0] = 3; // agg_input(a, &g.kind)
    aio.p[0] = a;
    aio.u[0] = u64::from(g.kind);
    unsafe { two_call(TWO_OP_AGG_CALL, &mut aio, eb) }?;
    g.kind = aio.u[0] as u32;
    let arg = aio.p[1];
    if !arg.is_null() {
        let (_, _, _, coll) = unsafe { pg_expr_type_info(arg, eb) }?;
        if !unsafe { cell_expr_ok(t, arg, eb) }? {
            return Ok(false);
        }
        g.arg = unsafe { input_col(t, arg, eb) }?;
        let mut cio = CTgvIo::default();
        cio.i[0] = 4; // kind_takes, col_order_ok, type_native
        cio.u[0] = u64::from(g.kind);
        cio.u[1] = u64::from(g.arg.typid);
        cio.u[2] = u64::from(coll);
        cio.b[0] = !is_gen;
        cio.b[1] = g.kind == SAGG_MIN || g.kind == SAGG_MAX;
        unsafe { two_call(TWO_OP_AGG_CALL, &mut cio, eb) }?;
        let act = sift_rs_two_classify_agg_arg(
            is_gen,
            g.kind,
            g.arg.typid,
            !is_gen && cio.b[0],
            !is_gen && cio.b[1],
            cio.b[2],
        );
        if act == 0 {
            return Ok(false);
        }
        if act == 2 {
            let mut gen_io = CTgvIo::default();
            gen_io.i[0] = 5; // compile_gen_agg(t, a, &g, arg)
            gen_io.p[0] = (t as *mut CTwoPlan).cast();
            gen_io.p[1] = a;
            gen_io.p[2] = (&raw mut g).cast();
            gen_io.p[3] = arg;
            unsafe { two_call(TWO_OP_AGG_CALL, &mut gen_io, eb) }?;
            return Ok(gen_io.b[0]);
        }
        if act == 3 {
            let mut dio = CTgvIo::default();
            dio.i[0] = 6; // sift_two_dist_fuse_key(t, a, g.arg.typid)
            dio.p[0] = (t as *mut CTwoPlan).cast();
            dio.p[1] = a;
            dio.u[0] = u64::from(g.arg.typid);
            unsafe { two_call(TWO_OP_AGG_CALL, &mut dio, eb) }?;
            g.dist_fuse_key = dio.i[1] as i16;
        }
    }
    unsafe {
        let at = (*t.spec).naggs as usize;
        *(*t.spec).agg.add(at) = g;
        (*t.spec).naggs += 1;
    }
    Ok(true)
}

pub(crate) unsafe fn compile_aggs(
    t: &mut CTwoPlan,
    exprs: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let all = unsafe { pg_pull_vars(exprs, true, eb) }?;
    let nall = unsafe { pg_list_len(all, eb) }?;
    let mut aggs: *mut c_void = ptr::null_mut();
    for i in 0..nall {
        let n = unsafe { pg_list_nth(all, i, eb) }?;
        let tag = unsafe { pg_node_op(12, n, eb) }?.i[1];
        if (tag == 1 || tag == 2) && !unsafe { pg_list_member(aggs, n, eb) }? {
            aggs = unsafe { pg_lappend(aggs, n, eb) }?;
        }
    }
    let na = unsafe { pg_list_len(aggs, eb) }?;
    let agg_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (na.max(1) as usize) * size_of::<CSiftAggCall>(),
            0,
            true,
            eb,
        )
    };
    let fn_sz = {
        let mut fio = CTgvIo::default();
        fio.i[0] = 8; // sizeof(SiftAggFunc)
        unsafe { two_call(TWO_OP_AGG_CALL, &mut fio, eb) }?;
        fio.u[0] as usize
    };
    let func_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (na.max(1) as usize) * fn_sz,
            0,
            true,
            eb,
        )
    };
    if agg_raw.is_null() || func_raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    unsafe {
        (*t.spec).agg = agg_raw.cast::<CSiftAggCall>();
        (*t.spec).func = func_raw;
    }
    for idx in 0..na {
        let n = unsafe { pg_list_nth(aggs, idx, eb) }?;
        let mut in_tl = false;
        let ntl = unsafe { pg_list_len(t.scan_tlist, eb) }?;
        for k in 0..ntl {
            let te = unsafe { pg_list_nth(t.scan_tlist, k, eb) }?;
            let mut teo = CTgvIo::default();
            teo.i[0] = 13; // ((TargetEntry*)te)->expr
            teo.p[0] = te;
            unsafe { two_call(TWO_OP_NODE, &mut teo, eb) }?;
            if unsafe { pg_equal(teo.p[1], n, eb) }? {
                in_tl = true;
                break;
            }
        }
        if in_tl {
            continue;
        }
        let mut tio = CTgvIo::default();
        tio.i[0] = 12;
        tio.p[0] = n;
        unsafe { two_call(TWO_OP_NODE, &mut tio, eb) }?;
        let ok = if tio.i[1] == 1 {
            unsafe { compile_agg(t, n, eb) }?
        } else {
            let mut gio = CTgvIo::default();
            gio.i[0] = 9; // compile_grouping(t, gf)
            gio.p[0] = (t as *mut CTwoPlan).cast();
            gio.p[1] = n;
            unsafe { two_call(TWO_OP_AGG_CALL, &mut gio, eb) }?;
            gio.b[0]
        };
        if !ok {
            let num = idx + 1;
            return unsafe {
                refused(
                    t,
                    AGG_REFUSE_AGGREGATE,
                    &format!("the outer aggregate {num} is not one the node folds the cells into"),
                    eb,
                )
            };
        }
        let mut alo = CTgvIo::default();
        alo.i[0] = 0; // sift_agg_tlist_add(&t->scan_tlist, n, NULL, false)
        alo.p[0] = (&raw mut t.scan_tlist).cast();
        alo.p[1] = n;
        unsafe { two_call(TWO_OP_AGG_CALL, &mut alo, eb) }?;
    }
    Ok(true)
}
