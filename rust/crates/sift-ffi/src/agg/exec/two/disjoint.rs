//! Rust disjointness, row-id, per-granule pair, and arm cost/read logic for
//! Sift Two-Level Aggregate (replaces `src/host_pg/agg_exec_two_disjoint.c`, 733 LOC).

use crate::agg::exec::abi::pg_sys::cpu_operator_cost;
use crate::agg::exec::abi::pg_sys::cpu_tuple_cost;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::two::abi::{
    CTwoDim, CTwoPlan, SIFT_AGG_MAX_KEYS, STWO_KEY_CONST, TWO_ARM_PG, TWO_ARM_SCOPE,
    TWO_ARM_STORED, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SPINE_LEFT, pg_bms_add_member,
    pg_bms_is_subset, pg_bms_next_member, pg_bms_num_members, pg_cat_op, pg_equal,
    pg_expr_type_info, pg_lappend_int, pg_list_len, pg_list_nth, pg_list_nth_int, pg_list_nth_oid,
    pg_strip_nulling, pg_strip_relabel, two_call,
};
use crate::agg::exec::two::plan_bridges::{
    CTwoSummaryMemo, sift_rs_two_arm_raw_cost, sift_rs_two_arm_scope_cost,
    sift_rs_two_arm_stored_blend, sift_rs_two_arm_stored_fallback_cost,
    sift_rs_two_arm_summary_oid, sift_rs_two_common_key_mask, sift_rs_two_memo_find,
    sift_rs_two_memo_put,
};
use crate::agg::exec::two::plan_exports::{
    CTwoDisjointCell, sift_rs_two_arm_stored_cells, sift_rs_two_find_per_gran_pair,
    sift_rs_two_solve_disjoint_arms,
};
use crate::tgv_host::{
    CTgvIo, TWO_OP_EXTPLAN, TWO_OP_NODE, TWO_OP_PLAN, TWO_OP_STORE, mcxt_pfree, tgv_pg_rs_call,
};

const SIFT_OPEN_F2_PART_OPS: f64 = 1000.0;
const SIFT_SCOPE_PAGE_OPS: f64 = 200.0;

pub(crate) unsafe fn two_row_id(
    sub: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 14; // sift_two_row_id PG index scan over sub->simple_rel_array
    io.p[0] = sub;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    Ok(io.p[1])
}

unsafe fn spine_key_in_common_inputs(
    spec: &CSiftAggSpec,
    inputs: *mut c_void,
    nin: c_int,
    common_mask: u32,
    sk_type: u32,
    sk_coll: Option<u32>,
    sk_norm: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    for k in 0..spec.nkeys {
        if ((common_mask >> k) & 1) == 0 {
            continue;
        }
        // SAFETY: `spec.key` covers `spec.nkeys`.
        let ck = unsafe { &*spec.key.add(k as usize) };
        if c_int::from(ck.attno) < 1 || c_int::from(ck.attno) > nin {
            continue;
        }
        let ke = unsafe { pg_list_nth(inputs, c_int::from(ck.attno) - 1, eb) }?;
        let (_, ke_type, _, _) = unsafe { pg_expr_type_info(ke, eb) }?;
        if ke_type != sk_type {
            continue;
        }
        if let Some(sc) = sk_coll {
            if (ck.collid != 0) != (sc != 0) || (ck.collid != 0 && ck.collid != sc) {
                continue;
            }
            if ck.collid != 0 && !unsafe { pg_cat_op(4, u64::from(ck.collid), 0, eb) }?.b[0] {
                continue;
            }
        }
        let ke_norm = unsafe { pg_strip_nulling(ke, eb) }?;
        if unsafe { pg_equal(ke_norm, sk_norm, eb) }? {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn spine_join_keys_in_common(
    t: &CTwoPlan,
    d: &CTwoDim,
    common_mask: u32,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !d.match_quals.is_null() || !t.post_quals.is_null() || d.spine_keys.is_null() {
        return Ok(false);
    }
    let ns = unsafe { pg_list_len(d.spine_keys, eb) }?;
    let nin = unsafe { pg_list_len(t.inputs, eb) }?;
    // SAFETY: `t.spec` is valid.
    let spec = unsafe { &*t.spec };
    for s in 0..ns {
        if unsafe { pg_list_nth_int(d.null_safe, s, eb) }? != 0 {
            return Ok(false);
        }
        let sk = unsafe { pg_list_nth(d.spine_keys, s, eb) }?;
        let (_, sk_type, _, _) = unsafe { pg_expr_type_info(sk, eb) }?;
        let sk_coll = unsafe { pg_list_nth_oid(d.colls, s, eb) }?;
        let op = unsafe { pg_list_nth_oid(d.ops, s, eb) }?;
        let chk = unsafe { pg_cat_op(3, u64::from(op), u64::from(sk_type), eb) }?;
        if !chk.b[0] {
            return Ok(false);
        }
        if sk_coll != 0 && !unsafe { pg_cat_op(4, u64::from(sk_coll), 0, eb) }?.b[0] {
            return Ok(false);
        }
        let sk_norm = unsafe { pg_strip_nulling(sk, eb) }?;
        if !unsafe {
            spine_key_in_common_inputs(
                spec,
                t.inputs,
                nin,
                common_mask,
                sk_type,
                Some(sk_coll),
                sk_norm,
                eb,
            )
        }? {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn arm_id_attno(
    t: &CTwoPlan,
    arm_idx: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    if arm_idx < 0 || arm_idx >= t.narms {
        return Ok(0);
    }
    // SAFETY: `t.arm` covers `t.narms`.
    let a = unsafe { &*t.arm.add(arm_idx as usize) };
    if a.id.is_null() {
        return Ok(-1);
    }
    if unsafe { pg_list_len(a.id, eb) }? != 1 {
        return Ok(0);
    }
    let id_expr = unsafe { pg_list_nth(a.id, 0, eb) }?;
    let mut io = CTgvIo::default();
    io.i[0] = 15; // verify row_column(id_expr) is non-null in a.sub base rel
    io.p[0] = a.sub;
    io.p[1] = id_expr;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(0);
    }
    let nc = unsafe { pg_list_len(a.cols, eb) }?;
    for c in 0..nc {
        let col = unsafe { pg_list_nth(a.cols, c, eb) }?;
        if unsafe { pg_equal(col, id_expr, eb) }? {
            return Ok(c + 1);
        }
    }
    Ok(0)
}

pub(crate) unsafe fn two_disjoint_arms(
    t: &CTwoPlan,
    arm_id_attnos: &mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    *arm_id_attnos = ptr::null_mut();
    for a in 0..t.narms {
        let id = unsafe { arm_id_attno(t, a, eb) }?;
        *arm_id_attnos = unsafe { pg_lappend_int(*arm_id_attnos, id, eb) }?;
    }
    // SAFETY: `t.spec` is valid.
    let spec = unsafe { &*t.spec };
    if t.narms <= 1 || spec.nkeys == 0 {
        return Ok(ptr::null_mut());
    }
    let common_mask = unsafe { sift_rs_two_common_key_mask(t.spec) };
    if common_mask == 0 {
        return Ok(ptr::null_mut());
    }
    let mut has_spine_left = false;
    let mut allow_null_disjoint = true;
    for d in 0..t.ndims {
        // SAFETY: `t.dim` covers `t.ndims`.
        let dm = unsafe { &*t.dim.add(d as usize) };
        if dm.kind == TWO_DIM_SPINE_LEFT {
            has_spine_left = true;
            allow_null_disjoint &= unsafe { spine_join_keys_in_common(t, dm, common_mask, eb) }?;
        }
    }
    let nin = unsafe { pg_list_len(t.inputs, eb) }?;
    let mut key_att = [0i16; SIFT_AGG_MAX_KEYS];
    let mut key_coll = [0u32; SIFT_AGG_MAX_KEYS];
    let mut nvalid = 0usize;
    for k in 0..spec.nkeys {
        // SAFETY: `spec.key` covers `spec.nkeys`.
        let ok = unsafe { &*spec.key.add(k as usize) };
        if ((common_mask >> k) & 1) == 0 || c_int::from(ok.attno) < 1 || c_int::from(ok.attno) > nin
        {
            continue;
        }
        let ke =
            unsafe { pg_strip_relabel(pg_list_nth(t.inputs, c_int::from(ok.attno) - 1, eb)?, eb) }?;
        let mut vio = CTgvIo::default();
        vio.i[0] = 6; // Var check + info
        vio.p[0] = ke.cast_mut();
        unsafe { two_call(TWO_OP_NODE, &mut vio, eb) }?;
        if !vio.b[0] {
            continue;
        }
        let v_lvl = vio.i[1];
        let v_att = vio.i[2] as i16;
        let v_no = vio.u[0] as u32;
        let v_nulling = vio.p[1];
        if v_lvl != 0
            || v_no != t.srti
            || v_att < 1
            || c_int::from(v_att) > t.ncols
            || unsafe { pg_bms_num_members(v_nulling) } > c_int::from(has_spine_left)
        {
            continue;
        }
        key_att[nvalid] = v_att;
        key_coll[nvalid] = ok.collid;
        nvalid += 1;
    }
    let mut disjoint: *mut c_void = ptr::null_mut();
    if nvalid > 0 {
        let total = (t.narms as usize) * nvalid;
        let mut cells = vec![
            CTwoDisjointCell {
                int_val: 0,
                text_ptr: ptr::null(),
                text_len: 0,
                typid: 0,
                kind: 0,
                bool_val: false,
                _pad: [0; 6],
            };
            total
        ];
        let mut detoast: Vec<*mut c_void> = vec![ptr::null_mut(); total];
        let mut tbe = [false; SIFT_AGG_MAX_KEYS];
        for i in 0..nvalid {
            tbe[i] = unsafe { pg_cat_op(5, u64::from(key_coll[i]), 0, eb) }?.b[0];
        }
        for a in 0..t.narms {
            // SAFETY: `t.arm` covers `t.narms`.
            let arm = unsafe { &*t.arm.add(a as usize) };
            for i in 0..nvalid {
                let e = unsafe { pg_list_nth(arm.cols, c_int::from(key_att[i]) - 1, eb) }?;
                let mut fio = CTgvIo::default();
                fio.i[0] = 16; // fill_disjoint_cell(arm.sub, e, &cell, &detoast)
                fio.p[0] = arm.sub;
                fio.p[1] = e;
                fio.p[2] = (&raw mut cells[(a as usize) * nvalid + i]).cast();
                let st = unsafe { two_call(TWO_OP_PLAN, &mut fio, eb) };
                if let Err(s) = st {
                    for p in detoast {
                        unsafe { mcxt_pfree(p) };
                    }
                    return Err(s);
                }
                detoast[(a as usize) * nvalid + i] = fio.p[3];
            }
        }
        let mut out_disj = vec![false; t.narms as usize];
        // SAFETY: invokes Rust solver directly.
        unsafe {
            sift_rs_two_solve_disjoint_arms(
                t.narms,
                nvalid as c_int,
                allow_null_disjoint,
                cells.as_ptr(),
                tbe.as_ptr(),
                out_disj.as_mut_ptr(),
            );
        }
        for p in detoast {
            unsafe { mcxt_pfree(p) };
        }
        for (a, &is_d) in out_disj.iter().enumerate() {
            if is_d {
                disjoint = unsafe { pg_bms_add_member(disjoint, a as c_int, eb) }?;
            }
        }
    }
    Ok(disjoint)
}

unsafe fn exec_spine_keys_in_common(
    spec: &CSiftAggSpec,
    inputs: *mut c_void,
    dims: *mut c_void,
    ndims: c_int,
    dim_kind: *const c_int,
    common_mask: u32,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if ndims == 0 {
        return Ok(true);
    }
    if ndims != 1 || unsafe { *dim_kind } == TWO_DIM_LEFT || dims.is_null() {
        return Ok(false);
    }
    if unsafe { *dim_kind } == TWO_DIM_INNER {
        return Ok(true);
    }
    let dm = unsafe { pg_list_nth(dims, 0, eb) }?;
    let spine_keys = unsafe { pg_list_nth(dm, 2, eb) }?;
    let ops_list = unsafe { pg_list_nth(dm, 3, eb) }?;
    let null_safe = unsafe { pg_list_nth(ops_list, 2, eb) }?;
    if spine_keys.is_null() {
        return Ok(false);
    }
    let ns = unsafe { pg_list_len(spine_keys, eb) }?;
    let nin = unsafe { pg_list_len(inputs, eb) }?;
    for s in 0..ns {
        if unsafe { pg_list_nth_int(null_safe, s, eb) }? != 0 {
            return Ok(false);
        }
        let sk = unsafe { pg_list_nth(spine_keys, s, eb) }?;
        let (_, sk_type, _, _) = unsafe { pg_expr_type_info(sk, eb) }?;
        let sk_norm = unsafe { pg_strip_nulling(sk, eb) }?;
        if !unsafe {
            spine_key_in_common_inputs(spec, inputs, nin, common_mask, sk_type, None, sk_norm, eb)
        }? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_find_per_gran_pair(
    spec: *const CSiftAggSpec,
    inputs: *mut c_void,
    dims: *mut c_void,
    ndims: c_int,
    dim_kind: *const c_int,
    non_disjoint: *const c_void,
    eligible: *const c_void,
    plans: *const c_void,
    a0_out: &mut c_int,
    a1_out: &mut c_int,
    sub_ecol_out: &mut c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if unsafe { pg_bms_num_members(non_disjoint) } != 2
        || !unsafe { pg_bms_is_subset(non_disjoint, eligible) }
        || sp.nkeys == 0
    {
        return Ok(false);
    }
    let x0 = unsafe { pg_bms_next_member(non_disjoint, -1) };
    let x1 = unsafe { pg_bms_next_member(non_disjoint, x0) };
    let common_mask = unsafe { sift_rs_two_common_key_mask(spec) };
    if common_mask == 0
        || !unsafe {
            exec_spine_keys_in_common(sp, inputs, dims, ndims, dim_kind, common_mask, eb)
        }?
    {
        return Ok(false);
    }
    let nk = (sp.nkeys.max(0) as usize).min(SIFT_AGG_MAX_KEYS);
    let mut k0_kinds = [0u8; SIFT_AGG_MAX_KEYS];
    let mut k1_kinds = [0u8; SIFT_AGG_MAX_KEYS];
    let mut k0_idx = [0; SIFT_AGG_MAX_KEYS];
    let mut k1_idx = [0; SIFT_AGG_MAX_KEYS];
    let mut k0_null = [false; SIFT_AGG_MAX_KEYS];
    let mut k1_null = [false; SIFT_AGG_MAX_KEYS];
    for k in 0..nk {
        let mut io = CTgvIo::default();
        io.i[0] = 0; // read plans[x0].keys[k] & plans[x1].keys[k] + constisnull
        io.p[0] = plans.cast_mut();
        io.i[1] = i64::from(x0);
        io.i[2] = i64::from(x1);
        io.i[3] = k as i64;
        unsafe { two_call(TWO_OP_EXTPLAN, &mut io, eb) }?;
        k0_kinds[k] = io.u[0] as u8;
        k0_idx[k] = io.i[4] as c_int;
        k0_null[k] = k0_kinds[k] == STWO_KEY_CONST && io.b[0];
        k1_kinds[k] = io.u[1] as u8;
        k1_idx[k] = io.i[5] as c_int;
        k1_null[k] = k1_kinds[k] == STWO_KEY_CONST && io.b[1];
    }
    Ok(unsafe {
        sift_rs_two_find_per_gran_pair(
            x0,
            x1,
            common_mask,
            sp.nkeys,
            k0_kinds.as_ptr(),
            k0_idx.as_ptr(),
            k0_null.as_ptr(),
            k1_kinds.as_ptr(),
            k1_idx.as_ptr(),
            k1_null.as_ptr(),
            a0_out,
            a1_out,
            sub_ecol_out,
        )
    })
}

pub(crate) unsafe fn two_arm_read_inner(
    arm_path: *const c_void,
    has_row_id: bool,
    group_out: *mut *const c_void,
    ispec_out: *mut *mut CSiftAggSpec,
    eb: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 0; // unwrap arm_path + check CustomPath + unpack ispec + check store ops
    io.p[0] = arm_path.cast_mut();
    io.b[0] = has_row_id;
    unsafe { two_call(TWO_OP_STORE, &mut io, eb) }?;
    // SAFETY: output pointers are writable.
    unsafe {
        *group_out = io.p[1].cast_const();
        *ispec_out = io.p[2].cast::<CSiftAggSpec>();
    }
    Ok(io.u[0] as u32)
}

/// Direct C-ABI export of `sift_two_arm_read` (`src/agg/two/plan_int.h`).
///
/// # Safety
/// `group` and `ispec` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_arm_read(
    arm_path: *const c_void,
    has_row_id: bool,
    group: *mut *const c_void,
    ispec: *mut *mut CSiftAggSpec,
) -> u32 {
    let mut ret = TWO_ARM_PG;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            match two_arm_read_inner(arm_path, has_row_id, group, ispec, eb) {
                Ok(v) => {
                    ret = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    ret
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_arm_cost(
    arm_path: *const c_void,
    read: u32,
    cp: *const c_void,
    ispec: *const CSiftAggSpec,
    fold_cells: &mut f64,
    memo: *mut CTwoSummaryMemo,
    summary_oid_out: Option<&mut u32>,
    summary_read_out: Option<&mut f64>,
    eb: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    let mut pio = CTgvIo::default();
    pio.i[0] = 17; // arm_path->rows, arm_path->total_cost, cp->path.total_cost, cp->path.rows
    pio.p[0] = arm_path.cast_mut();
    pio.p[1] = cp.cast_mut();
    unsafe { two_call(TWO_OP_PLAN, &mut pio, eb) }?;
    let arm_rows = pio.f[0];
    let arm_total = pio.f[1];
    let cp_total = f64::from_bits(pio.u[0]);
    let cp_rows = f64::from_bits(pio.u[1]);
    let base_stored_read =
        (SIFT_OPEN_F2_PART_OPS + 2.0 * SIFT_SCOPE_PAGE_OPS) * unsafe { cpu_operator_cost };
    *fold_cells = arm_rows;
    let mut sum_oid_val = 0u32;
    let mut sum_read_val = 0.0f64;
    let cost = if read == TWO_ARM_PG {
        arm_total
    } else if read == TWO_ARM_SCOPE {
        let sum_oid = unsafe { sift_rs_two_arm_summary_oid(ispec) };
        let stored;
        let mut read_cost = base_stored_read;
        let found = unsafe { sift_rs_two_memo_find(memo, sum_oid) };
        if found >= 0 {
            // SAFETY: `memo` is non-null when `found >= 0`.
            let mr = unsafe { &*memo };
            stored = mr.share[found as usize];
            if stored > 0.0 && mr.read_cost[found as usize] > 0.0 {
                read_cost = mr.read_cost[found as usize] / stored;
                sum_oid_val = sum_oid;
                sum_read_val = mr.read_cost[found as usize];
            }
        } else {
            let mut sio = CTgvIo::default();
            sio.i[0] = 1; // scope stored_share + stored_read_cost(ispec, arm_rows)
            sio.p[0] = ispec.cast_mut().cast();
            sio.f[0] = arm_rows;
            unsafe { two_call(TWO_OP_STORE, &mut sio, eb) }?;
            stored = sio.f[0];
            let c = sio.f[1];
            let out_oid = sio.u[0] as u32;
            if stored > 0.0 && out_oid != 0 {
                read_cost = c / stored;
                sum_oid_val = out_oid;
                sum_read_val = c;
            }
            unsafe { sift_rs_two_memo_put(memo, sum_oid, stored, c) };
        }
        unsafe { sift_rs_two_arm_scope_cost(arm_rows, stored, read_cost, cp_total, fold_cells) }
    } else if read == TWO_ARM_STORED {
        let mut sio = CTgvIo::default();
        sio.i[0] = 2; // stored_share + sift_f2_granule_rows
        sio.p[0] = ispec.cast_mut().cast();
        unsafe { two_call(TWO_OP_STORE, &mut sio, eb) }?;
        let stored = sio.f[0];
        let gran_rows = sio.f[1];
        if stored > 0.0 {
            let mut stored_cells = 0.0f64;
            unsafe {
                sift_rs_two_arm_stored_cells(
                    arm_rows,
                    stored,
                    gran_rows,
                    &mut stored_cells,
                    fold_cells,
                );
            }
            let mut rio = CTgvIo::default();
            rio.i[0] = 3; // stored_read_cost(ispec, stored_cells, stored)
            rio.p[0] = ispec.cast_mut().cast();
            rio.f[0] = stored_cells;
            rio.f[1] = stored;
            unsafe { two_call(TWO_OP_STORE, &mut rio, eb) }?;
            let out_oid = rio.u[0] as u32;
            if out_oid != 0 {
                sum_oid_val = out_oid;
                sum_read_val = rio.f[0];
                if let Some(o) = summary_oid_out {
                    *o = sum_oid_val;
                }
                if let Some(r) = summary_read_out {
                    *r = sum_read_val;
                }
                return Ok(sift_rs_two_arm_stored_blend(
                    stored,
                    rio.f[0] / stored,
                    cp_total,
                    0.0,
                ));
            }
        }
        sift_rs_two_arm_stored_fallback_cost(cp_total, cp_rows, unsafe { cpu_tuple_cost }, stored)
    } else {
        sift_rs_two_arm_raw_cost(cp_total, cp_rows, unsafe { cpu_tuple_cost })
    };
    if let Some(o) = summary_oid_out {
        *o = sum_oid_val;
    }
    if let Some(r) = summary_read_out {
        *r = sum_read_val;
    }
    Ok(cost)
}

pub(crate) unsafe fn two_arms_stream(
    specs: &[*const CSiftAggSpec],
    narms: c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if specs.len() as c_int != narms || specs.is_empty() {
        return Ok(false);
    }
    let mut io = CTgvIo::default();
    io.i[0] = 4; // ops->jsonb->two_stream_specs(specs, nspecs)
    io.p[0] = specs.as_ptr().cast_mut().cast();
    io.i[1] = specs.len() as i64;
    unsafe { two_call(TWO_OP_STORE, &mut io, eb) }?;
    Ok(io.b[0])
}
