use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_oid, list_nth_ptr};
use crate::abi::pg_sys::{cpu_operator_cost, cpu_tuple_cost};
use crate::abi::spec::CSiftAggSpec;
use crate::host::mcxt_pfree;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoDim, CTwoPlan, SIFT_AGG_MAX_KEYS, STWO_KEY_CONST, TWO_ARM_PG, TWO_ARM_SCOPE,
    TWO_ARM_STORED, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SPINE_LEFT, pg_bms_add_member,
    pg_bms_is_subset, pg_bms_next_member, pg_bms_num_members, pg_equal, pg_expr_type_info,
    pg_lappend_int, pg_strip_nulling, pg_strip_relabel,
};
use crate::two::plan_bridges::{
    CTwoSummaryMemo, sift_rs_two_arm_scope_cost, sift_rs_two_arm_summary_oid,
    sift_rs_two_common_key_mask, sift_rs_two_memo_find, sift_rs_two_memo_put,
};
use crate::two::plan_exports::{
    CTwoDisjointCell, SiftRsTwoFindPerGranPairArgs, sift_rs_two_arm_stored_cells,
    sift_rs_two_find_per_gran_pair, sift_rs_two_solve_disjoint_arms,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::pg_rs_call;
const SIFT_OPEN_F2_PART_OPS: f64 = 1000.0;
const SIFT_SCOPE_PAGE_OPS: f64 = 200.0;
pub unsafe fn two_row_id(sub: *mut c_void, eb: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    let mut row_id = core::ptr::null_mut();
    unsafe { super::abi::check(pg::sift_two_pg_groups(sub.cast(), &mut row_id, eb)) }?;
    Ok(row_id.cast())
}
struct SpineKeyInCommonInputsArgs<'a0> {
    spec: &'a0 CSiftAggSpec,
    inputs: *mut PgList,
    nin: c_int,
    common_mask: u32,
    sk_type: u32,
    sk_coll: Option<u32>,
    sk_norm: *const c_void,
    eb: *mut SiftErrBuf,
}
unsafe fn spine_key_in_common_inputs(
    SpineKeyInCommonInputsArgs {
        spec,
        inputs,
        nin,
        common_mask,
        sk_type,
        sk_coll,
        sk_norm,
        eb,
    }: SpineKeyInCommonInputsArgs<'_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        for k in 0..spec.nkeys {
            if ((common_mask >> k) & 1) == 0 {
                continue;
            }
            let ck = { &*spec.key.add(k as usize) };
            if c_int::from(ck.attno) < 1 || c_int::from(ck.attno) > nin {
                continue;
            }
            let ke = list_nth_ptr(inputs, c_int::from(ck.attno) - 1);
            let (_, ke_type, _, _) = { pg_expr_type_info(ke, eb) }?;
            if ke_type != sk_type {
                continue;
            }
            if let Some(sc) = sk_coll {
                if (ck.collid != 0) != (sc != 0) || (ck.collid != 0 && ck.collid != sc) {
                    continue;
                }
                if ck.collid != 0
                    && !{
                        crate::abi::pg_leaves::c_try(|| {
                            super::ops::get_collation_isdeterministic(ck.collid)
                        })
                        .map_err(|e| crate::guard::write_error(eb, &e))
                    }?
                {
                    continue;
                }
            }
            let ke_norm = { pg_strip_nulling(ke, eb) }?;
            if { pg_equal(ke_norm, sk_norm.cast(), eb) }? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn spine_join_keys_in_common(
    t: &CTwoPlan,
    d: &CTwoDim,
    common_mask: u32,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !d.match_quals.is_null() || !t.post_quals.is_null() || d.spine_keys.is_null() {
            return Ok(false);
        }
        let ns = list_len(d.spine_keys);
        let nin = list_len(t.inputs);
        let spec = { &*t.spec };
        for s in 0..ns {
            if list_nth_i32(d.null_safe, s) != 0 {
                return Ok(false);
            }
            let sk = list_nth_ptr(d.spine_keys, s);
            let (_, sk_type, _, _) = { pg_expr_type_info(sk, eb) }?;
            let sk_coll = list_nth_oid(d.colls, s);
            let op = list_nth_oid(d.ops, s);
            let mut compatible = false;
            {
                super::abi::check(pg::sift_two_pg_hashable(
                    &mut compatible,
                    u64::from(op),
                    u64::from(sk_type),
                    eb,
                ))
            }?;
            if !compatible {
                return Ok(false);
            }
            if sk_coll != 0
                && !{
                    crate::abi::pg_leaves::c_try(|| {
                        super::ops::get_collation_isdeterministic(sk_coll)
                    })
                    .map_err(|e| crate::guard::write_error(eb, &e))
                }?
            {
                return Ok(false);
            }
            let sk_norm = { pg_strip_nulling(sk, eb) }?;
            if !{
                spine_key_in_common_inputs(SpineKeyInCommonInputsArgs {
                    spec,
                    inputs: t.inputs,
                    nin,
                    common_mask,
                    sk_type,
                    sk_coll: Some(sk_coll),
                    sk_norm: sk_norm.cast_const().cast(),
                    eb,
                })
            }? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn arm_id_attno(
    t: &CTwoPlan,
    arm_idx: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe {
        if arm_idx < 0 || arm_idx >= t.narms {
            return Ok(0);
        }
        let a = { &*t.arm.add(arm_idx as usize) };
        if a.id.is_null() {
            return Ok(-1);
        }
        if list_len(a.id.cast()) != 1 {
            return Ok(0);
        }
        let id_expr = list_nth_ptr(a.id.cast(), 0);
        let mut non_nullable = false;
        {
            super::abi::check(pg::sift_two_pg_notnull(
                &mut non_nullable,
                a.sub.cast(),
                id_expr.cast(),
                eb,
            ))
        }?;
        if !non_nullable {
            return Ok(0);
        }
        let nc = list_len(a.cols);
        for c in 0..nc {
            let col = list_nth_ptr(a.cols, c);
            if { pg_equal(col, id_expr, eb) }? {
                return Ok(c + 1);
            }
        }
        Ok(0)
    }
}
pub unsafe fn two_disjoint_arms(
    t: &CTwoPlan,
    arm_id_attnos: &mut *mut PgList,
    eb: *mut SiftErrBuf,
) -> Result<*mut PgBitmapset, SiftStatus> {
    unsafe {
        *arm_id_attnos = ptr::null_mut();
        for a in 0..t.narms {
            let id = { arm_id_attno(t, a, eb) }?;
            *arm_id_attnos = { pg_lappend_int(*arm_id_attnos, id, eb) }?;
        }
        let spec = { &*t.spec };
        if t.narms <= 1 || spec.nkeys == 0 {
            return Ok(ptr::null_mut());
        }
        let common_mask = { sift_rs_two_common_key_mask(t.spec) };
        if common_mask == 0 {
            return Ok(ptr::null_mut());
        }
        let mut has_spine_left = false;
        let mut allow_null_disjoint = true;
        for dm in { sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) } {
            if dm.kind == TWO_DIM_SPINE_LEFT {
                has_spine_left = true;
                allow_null_disjoint &= { spine_join_keys_in_common(t, dm, common_mask, eb) }?;
            }
        }
        let nin = list_len(t.inputs);
        let mut key_att = [0i16; SIFT_AGG_MAX_KEYS];
        let mut key_coll = [0u32; SIFT_AGG_MAX_KEYS];
        let mut nvalid = 0usize;
        for k in 0..spec.nkeys {
            let ok = { &*spec.key.add(k as usize) };
            if ((common_mask >> k) & 1) == 0
                || c_int::from(ok.attno) < 1
                || c_int::from(ok.attno) > nin
            {
                continue;
            }
            let ke = { pg_strip_relabel(list_nth_ptr(t.inputs, c_int::from(ok.attno) - 1), eb) }?;
            let super::abi::Variable {
                is_variable,
                level: v_lvl,
                attribute,
                nulling_relations: v_nulling,
                relation,
            } = { super::abi::variable(ke.cast()) }?;
            if !is_variable {
                continue;
            }
            let v_att = attribute as i16;
            let v_no = relation as u32;
            if v_lvl != 0 || v_no != t.srti || v_att < 1 || c_int::from(v_att) > t.ncols || {
                pg_bms_num_members(v_nulling.cast())
            }
                > c_int::from(has_spine_left)
            {
                continue;
            }
            key_att[nvalid] = v_att;
            key_coll[nvalid] = ok.collid;
            nvalid += 1;
        }
        let mut disjoint: *mut PgBitmapset = ptr::null_mut();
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
                tbe[i] = crate::vexpr::host::sift_text_bytes_equal(key_coll[i]);
            }
            for a in 0..t.narms {
                let arm = { &*t.arm.add(a as usize) };
                for i in 0..nvalid {
                    let e = list_nth_ptr(arm.cols, c_int::from(key_att[i]) - 1);
                    let mut detoasted = core::ptr::null_mut();
                    let st = {
                        super::abi::check(pg::sift_two_pg_literal(
                            arm.sub.cast(),
                            e.cast(),
                            (&raw mut cells[(a as usize) * nvalid + i]).cast(),
                            &mut detoasted,
                            eb,
                        ))
                    };
                    if let Err(s) = st {
                        for p in detoast {
                            {
                                mcxt_pfree(p.cast())
                            };
                        }
                        return Err(s);
                    }
                    detoast[(a as usize) * nvalid + i] = detoasted;
                }
            }
            let mut out_disj = vec![false; t.narms as usize];
            {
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
                {
                    mcxt_pfree(p.cast())
                };
            }
            for (a, &is_d) in out_disj.iter().enumerate() {
                if is_d {
                    disjoint = { pg_bms_add_member(disjoint, a as c_int, eb) }?;
                }
            }
        }
        Ok(disjoint)
    }
}
unsafe fn exec_spine_keys_in_common(
    spec: &CSiftAggSpec,
    inputs: *mut PgList,
    dims: *mut PgList,
    ndims: c_int,
    dim_kind: *const c_int,
    common_mask: u32,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if ndims == 0 {
            return Ok(true);
        }
        if ndims != 1 || { *dim_kind } == TWO_DIM_LEFT || dims.is_null() {
            return Ok(false);
        }
        if { *dim_kind } == TWO_DIM_INNER {
            return Ok(true);
        }
        let dm = list_nth_ptr(dims, 0);
        let spine_keys = list_nth_ptr(dm.cast(), 2);
        let ops_list = list_nth_ptr(dm.cast(), 3);
        let null_safe = list_nth_ptr(ops_list.cast(), 2);
        if spine_keys.is_null() {
            return Ok(false);
        }
        let ns = list_len(spine_keys.cast());
        let nin = list_len(inputs);
        for s in 0..ns {
            if list_nth_i32(null_safe.cast(), s) != 0 {
                return Ok(false);
            }
            let sk = list_nth_ptr(spine_keys.cast(), s);
            let (_, sk_type, _, _) = { pg_expr_type_info(sk, eb) }?;
            let sk_norm = { pg_strip_nulling(sk, eb) }?;
            if !{
                spine_key_in_common_inputs(SpineKeyInCommonInputsArgs {
                    spec,
                    inputs,
                    nin,
                    common_mask,
                    sk_type,
                    sk_coll: None,
                    sk_norm: sk_norm.cast_const().cast(),
                    eb,
                })
            }? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
#[derive(Debug)]
pub struct TwoFindPerGranPairArgs<'a0, 'a1, 'a2> {
    pub spec: *const CSiftAggSpec,
    pub inputs: *mut PgList,
    pub dims: *mut PgList,
    pub ndims: c_int,
    pub dim_kind: *const c_int,
    pub non_disjoint: *const PgBitmapset,
    pub eligible: *const PgBitmapset,
    pub plans: *const c_void,
    pub a0_out: &'a0 mut c_int,
    pub a1_out: &'a1 mut c_int,
    pub sub_ecol_out: &'a2 mut c_int,
    pub eb: *mut SiftErrBuf,
}
pub unsafe fn two_find_per_gran_pair(
    TwoFindPerGranPairArgs {
        spec,
        inputs,
        dims,
        ndims,
        dim_kind,
        non_disjoint,
        eligible,
        plans,
        a0_out,
        a1_out,
        sub_ecol_out,
        eb,
    }: TwoFindPerGranPairArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sp = { &*spec };
        if { pg_bms_num_members(non_disjoint) } != 2
            || !{ pg_bms_is_subset(non_disjoint, eligible) }
            || sp.nkeys == 0
        {
            return Ok(false);
        }
        let x0 = { pg_bms_next_member(non_disjoint, -1) };
        let x1 = { pg_bms_next_member(non_disjoint, x0) };
        let common_mask = { sift_rs_two_common_key_mask(spec) };
        if common_mask == 0
            || !{ exec_spine_keys_in_common(sp, inputs, dims, ndims, dim_kind, common_mask, eb) }?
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
            let mut left_null = false;
            let mut right_null = false;
            let mut left_index = 0;
            let mut right_index = 0;
            let mut left_kind = 0;
            let mut right_kind = 0;
            {
                super::abi::check(pg::sift_two_pg_key(
                    &mut left_null,
                    &mut right_null,
                    i64::from(x0),
                    i64::from(x1),
                    k as i64,
                    &mut left_index,
                    &mut right_index,
                    (plans.cast_mut()).cast(),
                    &mut left_kind,
                    &mut right_kind,
                ))
            }?;
            k0_kinds[k] = left_kind as u8;
            k0_idx[k] = left_index as c_int;
            k0_null[k] = k0_kinds[k] == STWO_KEY_CONST && left_null;
            k1_kinds[k] = right_kind as u8;
            k1_idx[k] = right_index as c_int;
            k1_null[k] = k1_kinds[k] == STWO_KEY_CONST && right_null;
        }
        Ok({
            sift_rs_two_find_per_gran_pair(SiftRsTwoFindPerGranPairArgs {
                x0,
                x1,
                common_mask,
                k0_kinds: &k0_kinds[..sp.nkeys as usize],
                k0_idx: &k0_idx[..sp.nkeys as usize],
                k0_null: &k0_null[..sp.nkeys as usize],
                k1_kinds: &k1_kinds[..sp.nkeys as usize],
                k1_idx: &k1_idx[..sp.nkeys as usize],
                k1_null: &k1_null[..sp.nkeys as usize],
                a0_out,
                a1_out,
                sub_ecol_out,
            })
        })
    }
}
pub unsafe fn two_arm_read_inner(
    arm_path: *const c_void,
    has_row_id: bool,
    group_out: *mut *const c_void,
    ispec_out: *mut *mut CSiftAggSpec,
    eb: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let (group_path, inner_spec, arm_kind) =
            (super::ops::inspect_path(arm_path.cast_mut(), has_row_id)
                .map_err(|e| crate::guard::write_error(eb, &e)))?;
        *group_out = group_path.cast_const();
        *ispec_out = inner_spec.cast::<CSiftAggSpec>();
        Ok(arm_kind as u32)
    }
}
pub unsafe fn sift_two_arm_read(
    arm_path: *const sift_abi::handles::Path,
    has_row_id: bool,
    group: *mut *const sift_abi::handles::CustomPath,
    ispec: *mut *mut CSiftAggSpec,
) -> u32 {
    let mut ret = TWO_ARM_PG;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match two_arm_read_inner(arm_path.cast(), has_row_id, group.cast(), ispec, eb) {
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
#[derive(Debug)]
pub struct TwoArmCostArgs<'a0, 'a1, 'a2> {
    pub arm_path: *const c_void,
    pub read: u32,
    pub cp: *const c_void,
    pub ispec: *const CSiftAggSpec,
    pub fold_cells: &'a0 mut f64,
    pub memo: *mut CTwoSummaryMemo,
    pub summary_oid_out: Option<&'a1 mut u32>,
    pub summary_read_out: Option<&'a2 mut f64>,
    pub eb: *mut SiftErrBuf,
}
pub unsafe fn two_arm_cost(
    TwoArmCostArgs {
        arm_path,
        read,
        cp,
        ispec,
        fold_cells,
        memo,
        summary_oid_out,
        summary_read_out,
        eb,
    }: TwoArmCostArgs<'_, '_, '_>,
) -> Result<f64, SiftStatus> {
    unsafe {
        let (arm_rows, arm_total) = { super::ops::path_costs(arm_path.cast()) };
        let (cp_rows, cp_total) = if cp.is_null() {
            (0.0, 0.0)
        } else {
            super::ops::path_costs(cp.cast())
        };
        let base_stored_read =
            (SIFT_OPEN_F2_PART_OPS + 2.0 * SIFT_SCOPE_PAGE_OPS) * { cpu_operator_cost };
        *fold_cells = arm_rows;
        let mut sum_oid_val = 0u32;
        let mut sum_read_val = 0.0f64;
        let cost = if read == TWO_ARM_PG {
            arm_total
        } else if read == TWO_ARM_SCOPE {
            let sum_oid = { sift_rs_two_arm_summary_oid(ispec) };
            let stored;
            let mut read_cost = base_stored_read;
            let found = { sift_rs_two_memo_find(memo, sum_oid) };
            if found >= 0 {
                let mr = { &*memo };
                stored = mr.share[found as usize];
                if stored > 0.0 && mr.read_cost[found as usize] > 0.0 {
                    read_cost = mr.read_cost[found as usize] / stored;
                    sum_oid_val = sum_oid;
                    sum_read_val = mr.read_cost[found as usize];
                }
            } else {
                let (scope_share, scope_read_cost, summary_oid) = {
                    super::ops::scope_cost(&*ispec, arm_rows)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                stored = scope_share;
                let c = scope_read_cost;
                let out_oid = summary_oid;
                if stored > 0.0 && out_oid != 0 {
                    read_cost = c / stored;
                    sum_oid_val = out_oid;
                    sum_read_val = c;
                }
                {
                    sift_rs_two_memo_put(memo, sum_oid, stored, c)
                };
            }
            sift_rs_two_arm_scope_cost(arm_rows, stored, read_cost, cp_total, fold_cells)
        } else if read == TWO_ARM_STORED {
            let (stored_fraction, granule_rows) = {
                super::ops::stored_share(&*ispec).map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            let stored = stored_fraction;
            let gran_rows = granule_rows;
            if stored > 0.0 {
                let mut stored_cells = 0.0f64;
                {
                    sift_rs_two_arm_stored_cells(
                        arm_rows,
                        stored,
                        gran_rows,
                        &mut stored_cells,
                        fold_cells,
                    );
                }
                let (read_cost, summary_oid) = {
                    super::ops::stored_cost(&*ispec, stored_cells, stored)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                let out_oid = summary_oid;
                if out_oid != 0 {
                    sum_oid_val = out_oid;
                    sum_read_val = read_cost;
                    if let Some(o) = summary_oid_out {
                        *o = sum_oid_val;
                    }
                    if let Some(r) = summary_read_out {
                        *r = sum_read_val;
                    }
                    return Ok(sift_agg_two::plan::two_arm_stored_blend(
                        stored,
                        read_cost / stored,
                        cp_total,
                        0.0,
                    ));
                }
            }
            sift_agg_two::plan::two_arm_stored_fallback_cost(
                cp_total,
                cp_rows,
                cpu_tuple_cost,
                stored,
            )
        } else {
            sift_agg_two::plan::two_arm_raw_cost(cp_total, cp_rows, cpu_tuple_cost)
        };
        if let Some(o) = summary_oid_out {
            *o = sum_oid_val;
        }
        if let Some(r) = summary_read_out {
            *r = sum_read_val;
        }
        Ok(cost)
    }
}
pub unsafe fn two_arms_stream(
    specs: &[*const CSiftAggSpec],
    narms: c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if specs.len() as c_int != narms || specs.is_empty() {
        return Ok(false);
    }
    let can_stream =
        unsafe { super::ops::stream_specs(specs).map_err(|e| crate::guard::write_error(eb, &e)) }?;
    Ok(can_stream)
}
