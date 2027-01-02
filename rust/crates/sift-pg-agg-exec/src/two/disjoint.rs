use crate::abi::pg_leaves::{list_len, list_nth_ptr};
use crate::abi::pg_sys::{cpu_operator_cost, cpu_tuple_cost};
use crate::abi::spec::CSiftAggSpec;
use crate::host::mcxt_pfree;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoDim, CTwoPlan, SIFT_AGG_MAX_KEYS, STWO_KEY_CONST, TWO_ARM_PG, TWO_ARM_SCOPE, TWO_ARM_STORED, TWO_DIM_INNER,
    TWO_DIM_LEFT, TWO_DIM_SPINE_LEFT, pg_bms_add_member, pg_bms_is_subset, pg_bms_next_member, pg_bms_num_members,
    pg_equal, pg_expr_type_info, pg_lappend_int, pg_strip_nulling, pg_strip_relabel,
};
use crate::two::plan_bridges::{
    CTwoSummaryMemo, sift_rs_two_arm_summary_oid, sift_rs_two_common_key_mask, sift_rs_two_memo_find,
    sift_rs_two_memo_put,
};
use crate::two::plan_exports::{
    CTwoDisjointCell, sift_rs_two_arm_stored_cells, sift_rs_two_find_per_gran_pair, sift_rs_two_solve_disjoint_arms,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgBitmapset, PgList};
use sift_host::SiftError;
const SIFT_OPEN_F2_PART_OPS: f64 = 1000.0;
const SIFT_SCOPE_PAGE_OPS: f64 = 200.0;
pub fn two_row_id(sub: &sift_abi::HostPlannerInfo) -> Result<*mut c_void, SiftError> {
    let mut row_id = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| pg::sift_two_pg_groups(ptr::from_ref(sub).cast_mut().cast(), &mut row_id, eb))
    }?;
    Ok(row_id.cast())
}
fn spine_key_in_common_inputs(
    spec: &CSiftAggSpec,
    inputs: Option<&PgList>,
    nin: c_int,
    common_mask: u32,
    sk_type: u32,
    sk_coll: Option<u32>,
    sk_norm: Option<&sift_abi::PgNode>,
) -> Result<bool, SiftError> {
    let sk_norm = sk_norm.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        for k in 0..spec.keys.count() {
            if ((common_mask >> k) & 1) == 0 {
                continue;
            }
            let ck = &spec.keys[k as usize];
            if c_int::from(ck.attno) < 1 || c_int::from(ck.attno) > nin {
                continue;
            }
            let ke = list_nth_ptr(inputs, c_int::from(ck.attno) - 1);
            let (_, ke_type, _, _) = pg_expr_type_info(ke.cast::<sift_abi::PgNode>().as_ref())?;
            if ke_type != sk_type {
                continue;
            }
            if let Some(sc) = sk_coll {
                if (ck.collid != 0) != (sc != 0) || (ck.collid != 0 && ck.collid != sc) {
                    continue;
                }
                if ck.collid != 0
                    && !{ crate::abi::pg_leaves::c_try(|| sift_pg_sys::pg::get_collation_isdeterministic(ck.collid)) }?
                {
                    continue;
                }
            }
            let ke_norm = pg_strip_nulling(ke.cast::<sift_abi::PgNode>().as_ref())?;
            if pg_equal(ke_norm.cast::<sift_abi::PgNode>().as_ref(), sk_norm.cast::<sift_abi::PgNode>().as_ref())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn spine_join_keys_in_common(t: &CTwoPlan, d: &CTwoDim, common_mask: u32) -> Result<bool, SiftError> {
    unsafe {
        if !d.match_quals.is_null() || !t.post_quals.is_null() || d.spine_keys.is_null() {
            return Ok(false);
        }
        let ns = list_len(d.spine_keys.cast::<PgList>().as_ref());
        let nin = list_len(t.inputs.cast::<PgList>().as_ref());
        let spec = &*t.spec;
        for (((ns_flag, sk), sk_coll), op) in crate::abi::pg_leaves::list_iter_int(d.null_safe.cast())
            .zip(crate::abi::pg_leaves::list_iter_ptr::<u8>(d.spine_keys.cast()))
            .zip(crate::abi::pg_leaves::list_iter_oid(d.colls.cast()))
            .zip(crate::abi::pg_leaves::list_iter_oid(d.ops.cast()))
            .take(ns as usize)
        {
            if ns_flag != 0 {
                return Ok(false);
            }
            let (_, sk_type, _, _) = pg_expr_type_info(sk.cast::<sift_abi::PgNode>().as_ref())?;
            let mut compatible = false;

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_hashable(&mut compatible, u64::from(op), u64::from(sk_type), eb)
            })?;
            if !compatible {
                return Ok(false);
            }
            if sk_coll != 0
                && !{ crate::abi::pg_leaves::c_try(|| sift_pg_sys::pg::get_collation_isdeterministic(sk_coll)) }?
            {
                return Ok(false);
            }
            let sk_norm = pg_strip_nulling(sk.cast::<sift_abi::PgNode>().as_ref())?;
            if !spine_key_in_common_inputs(
                spec,
                t.inputs.as_ref(),
                nin,
                common_mask,
                sk_type,
                Some(sk_coll),
                sk_norm.cast::<sift_abi::PgNode>().as_ref(),
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn arm_id_attno(t: &CTwoPlan, arm_idx: c_int) -> Result<c_int, SiftError> {
    unsafe {
        if arm_idx < 0 || arm_idx >= t.narms {
            return Ok(0);
        }
        let a = &*t.arm.add(arm_idx as usize);
        if a.id.is_null() {
            return Ok(-1);
        }
        if list_len(a.id.cast::<PgList>().as_ref()) != 1 {
            return Ok(0);
        }
        let id_expr = list_nth_ptr(a.id.cast::<PgList>().as_ref(), 0);
        let mut non_nullable = false;

        crate::guard::call_host(|eb| pg::sift_two_pg_notnull(&mut non_nullable, a.sub.cast(), id_expr.cast(), eb))?;
        if !non_nullable {
            return Ok(0);
        }
        for (c, col) in crate::abi::pg_leaves::list_iter_ptr::<u8>(a.cols.cast()).enumerate() {
            if pg_equal(col.cast::<sift_abi::PgNode>().as_ref(), id_expr.cast::<sift_abi::PgNode>().as_ref())? {
                return Ok((c + 1) as i32);
            }
        }
        Ok(0)
    }
}
pub fn two_disjoint_arms(t: &CTwoPlan, arm_id_attnos: &mut *mut PgList) -> Result<*mut PgBitmapset, SiftError> {
    unsafe {
        *arm_id_attnos = ptr::null_mut();
        for a in 0..t.narms {
            let id = arm_id_attno(t, a)?;
            *arm_id_attnos = pg_lappend_int((*arm_id_attnos).as_mut(), id)?;
        }
        let spec = &*t.spec;
        if t.narms <= 1 || spec.keys.count() == 0 {
            return Ok(ptr::null_mut());
        }
        let common_mask = sift_rs_two_common_key_mask(spec);
        if common_mask == 0 {
            return Ok(ptr::null_mut());
        }
        let mut has_spine_left = false;
        let mut allow_null_disjoint = true;
        for dm in sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) {
            if dm.kind == TWO_DIM_SPINE_LEFT {
                has_spine_left = true;
                allow_null_disjoint &= spine_join_keys_in_common(t, dm, common_mask)?;
            }
        }
        let nin = list_len(t.inputs.cast::<PgList>().as_ref());
        let mut key_att = [0i16; SIFT_AGG_MAX_KEYS];
        let mut key_coll = [0u32; SIFT_AGG_MAX_KEYS];
        let mut nvalid = 0usize;
        for k in 0..spec.keys.count() {
            let ok = &spec.keys[k as usize];
            if ((common_mask >> k) & 1) == 0 || c_int::from(ok.attno) < 1 || c_int::from(ok.attno) > nin {
                continue;
            }
            let ke = pg_strip_relabel(
                list_nth_ptr(t.inputs.cast::<PgList>().as_ref(), c_int::from(ok.attno) - 1)
                    .cast::<sift_abi::PgNode>()
                    .as_ref(),
            )?;
            let super::abi::Variable { is_variable, level: v_lvl, attribute, nulling_relations: v_nulling, relation } =
                super::abi::variable(ke.cast::<sift_abi::PgNode>().as_ref());
            if !is_variable {
                continue;
            }
            let v_att = attribute as i16;
            let v_no = relation as u32;
            if v_lvl != 0
                || v_no != t.srti
                || v_att < 1
                || c_int::from(v_att) > t.ncols
                || pg_bms_num_members(v_nulling.cast::<PgBitmapset>().as_ref()) > c_int::from(has_spine_left)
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
                let arm = &*t.arm.add(a as usize);
                for i in 0..nvalid {
                    let e = list_nth_ptr(arm.cols.cast::<PgList>().as_ref(), c_int::from(key_att[i]) - 1);
                    let mut detoasted = core::ptr::null_mut();
                    let st = crate::guard::call_host(|eb| {
                        pg::sift_two_pg_literal(
                            arm.sub.cast(),
                            e.cast(),
                            (&raw mut cells[(a as usize) * nvalid + i]).cast(),
                            &mut detoasted,
                            eb,
                        )
                    });
                    if let Err(s) = st {
                        for p in detoast {
                            mcxt_pfree(p.cast());
                        }
                        return Err(s);
                    }
                    detoast[(a as usize) * nvalid + i] = detoasted;
                }
            }
            let mut out_disj = vec![false; t.narms as usize];

            sift_rs_two_solve_disjoint_arms(
                t.narms as usize,
                nvalid,
                allow_null_disjoint,
                &cells,
                &tbe[..nvalid],
                &mut out_disj,
            );

            for p in detoast {
                mcxt_pfree(p.cast());
            }
            for (a, &is_d) in out_disj.iter().enumerate() {
                if is_d {
                    disjoint = pg_bms_add_member(disjoint.as_mut(), a as c_int)?;
                }
            }
        }
        Ok(disjoint)
    }
}
fn exec_spine_keys_in_common(
    spec: &CSiftAggSpec,
    inputs: Option<&PgList>,
    dims: Option<&PgList>,
    dim_kind: &[c_int],
    common_mask: u32,
) -> Result<bool, SiftError> {
    if dim_kind.is_empty() {
        return Ok(true);
    }
    let Some(dims) = dims.filter(|_| dim_kind.len() == 1 && dim_kind[0] != TWO_DIM_LEFT) else {
        return Ok(false);
    };
    if dim_kind[0] == TWO_DIM_INNER {
        return Ok(true);
    }
    unsafe {
        let dm = list_nth_ptr(Some(dims), 0);
        let spine_keys = list_nth_ptr(dm.cast::<PgList>().as_ref(), 2);
        let ops_list = list_nth_ptr(dm.cast::<PgList>().as_ref(), 3);
        let null_safe = list_nth_ptr(ops_list.cast::<PgList>().as_ref(), 2);
        if spine_keys.is_null() {
            return Ok(false);
        }
        let nin = list_len(inputs);
        for (ns_flag, sk) in crate::abi::pg_leaves::list_iter_int(null_safe.cast())
            .zip(crate::abi::pg_leaves::list_iter_ptr::<u8>(spine_keys.cast()))
        {
            if ns_flag != 0 {
                return Ok(false);
            }
            let (_, sk_type, _, _) = pg_expr_type_info(sk.cast::<sift_abi::PgNode>().as_ref())?;
            let sk_norm = pg_strip_nulling(sk.cast::<sift_abi::PgNode>().as_ref())?;
            if !spine_key_in_common_inputs(
                spec,
                inputs,
                nin,
                common_mask,
                sk_type,
                None,
                sk_norm.cast::<sift_abi::PgNode>().as_ref(),
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn two_find_per_gran_pair(
    spec: &CSiftAggSpec,
    inputs: Option<&PgList>,
    dims: Option<&PgList>,
    dim_kind: &[c_int],
    non_disjoint: Option<&PgBitmapset>,
    eligible: Option<&PgBitmapset>,
    plans: &sift_abi::handles::SiftTwoExtPlan,
    a0_out: &mut c_int,
    a1_out: &mut c_int,
    sub_ecol_out: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = spec;
        if pg_bms_num_members(non_disjoint) != 2 || !pg_bms_is_subset(non_disjoint, eligible) || sp.keys.count() == 0 {
            return Ok(false);
        }
        let x0 = pg_bms_next_member(non_disjoint, -1);
        let x1 = pg_bms_next_member(non_disjoint, x0);
        let common_mask = sift_rs_two_common_key_mask(sp);
        if common_mask == 0 || !exec_spine_keys_in_common(sp, inputs, dims, dim_kind, common_mask)? {
            return Ok(false);
        }
        let nk = sp.keys.len().min(SIFT_AGG_MAX_KEYS);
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

            crate::guard::call_host(|_| {
                pg::sift_two_pg_key(
                    &mut left_null,
                    &mut right_null,
                    i64::from(x0),
                    i64::from(x1),
                    k as i64,
                    &mut left_index,
                    &mut right_index,
                    ptr::from_ref(plans).cast_mut(),
                    &mut left_kind,
                    &mut right_kind,
                )
            })?;
            k0_kinds[k] = left_kind as u8;
            k0_idx[k] = left_index as c_int;
            k0_null[k] = k0_kinds[k] == STWO_KEY_CONST && left_null;
            k1_kinds[k] = right_kind as u8;
            k1_idx[k] = right_index as c_int;
            k1_null[k] = k1_kinds[k] == STWO_KEY_CONST && right_null;
        }
        Ok(sift_rs_two_find_per_gran_pair(
            x0,
            x1,
            common_mask,
            &k0_kinds[..sp.keys.len()],
            &k0_idx[..sp.keys.len()],
            &k0_null[..sp.keys.len()],
            &k1_kinds[..sp.keys.len()],
            &k1_idx[..sp.keys.len()],
            &k1_null[..sp.keys.len()],
            a0_out,
            a1_out,
            sub_ecol_out,
        ))
    }
}
pub fn two_arm_cost(
    arm_path: &sift_abi::PgNode,
    read: u32,
    cp: Option<&sift_abi::PgNode>,
    ispec: Option<&CSiftAggSpec>,
    fold_cells: &mut f64,
    mut memo: Option<&mut CTwoSummaryMemo>,
    summary_oid_out: Option<&mut u32>,
    summary_read_out: Option<&mut f64>,
) -> Result<f64, SiftError> {
    unsafe {
        let (arm_rows, arm_total) = super::ops::path_costs(arm_path);
        let (cp_rows, cp_total) = cp.map_or((0.0, 0.0), super::ops::path_costs);
        let base_stored_read = (SIFT_OPEN_F2_PART_OPS + 2.0 * SIFT_SCOPE_PAGE_OPS) * cpu_operator_cost;
        *fold_cells = arm_rows;
        let mut sum_oid_val = 0u32;
        let mut sum_read_val = 0.0f64;
        let children_cost = if matches!(read, TWO_ARM_SCOPE | TWO_ARM_STORED) {
            match (cp.and_then(|p| ptr::NonNull::new(ptr::from_ref(p).cast_mut().cast())), ispec) {
                (Some(cp_nn), Some(sp)) => super::ops::arm_children_cost(cp_nn, sp)?,
                _ => 0.0,
            }
        } else {
            0.0
        };
        let cost = if read == TWO_ARM_PG {
            arm_total
        } else if read == TWO_ARM_SCOPE {
            let ispec = ispec.ok_or_else(|| sift_host::SiftError::invariant("missing scope arm spec"))?;
            let sum_oid = sift_rs_two_arm_summary_oid(ispec);
            let stored;
            let mut read_cost = base_stored_read;
            let found = sift_rs_two_memo_find(memo.as_deref(), sum_oid);
            if found >= 0
                && let Some(mr) = memo.as_deref()
            {
                stored = mr.share[found as usize];
                if stored > 0.0 && mr.read_cost[found as usize] > 0.0 {
                    read_cost = mr.read_cost[found as usize] / stored;
                    sum_oid_val = sum_oid;
                    sum_read_val = mr.read_cost[found as usize];
                }
            } else {
                let (scope_share, scope_read_cost, summary_oid) = super::ops::scope_cost(ispec, arm_rows)?;
                stored = scope_share;
                let c = scope_read_cost;
                let out_oid = summary_oid;
                if stored > 0.0 && out_oid != 0 {
                    read_cost = c / stored;
                    sum_oid_val = out_oid;
                    sum_read_val = c;
                }

                sift_rs_two_memo_put(memo.as_deref_mut(), sum_oid, stored, c);
            }
            let (fc, cost) =
                sift_agg_two::plan::two_arm_scope_cost(arm_rows, stored, read_cost, cp_total, children_cost);
            *fold_cells = fc;
            cost
        } else if read == TWO_ARM_STORED {
            let ispec = ispec.ok_or_else(|| sift_host::SiftError::invariant("missing stored arm spec"))?;
            let (stored_fraction, granule_rows) = super::ops::stored_share(ispec)?;
            let stored = stored_fraction;
            let gran_rows = granule_rows;
            if stored > 0.0 {
                let mut stored_cells = 0.0f64;

                sift_rs_two_arm_stored_cells(arm_rows, stored, gran_rows, &mut stored_cells, fold_cells);

                let (read_cost, summary_oid) = super::ops::stored_cost(ispec, stored_cells, stored)?;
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
                        children_cost,
                    ));
                }
            }
            sift_agg_two::plan::two_arm_stored_fallback_cost(cp_total, cp_rows, cpu_tuple_cost, stored)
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
pub fn two_arms_stream(specs: &[&CSiftAggSpec], narms: c_int) -> Result<bool, SiftError> {
    if specs.len() as c_int != narms || specs.is_empty() {
        return Ok(false);
    }
    let can_stream = super::ops::stream_specs(specs)?;
    Ok(can_stream)
}
