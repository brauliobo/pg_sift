//! Live Rust implementation of join shape analysis (`agg_plan_join_shape.c`),
//! backed directly by `#![forbid(unsafe_code)]` `sift_planner::{join_shape_plan, join_shape_cost}`.

use crate::plan::host::join as join_host;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::join::shape_cost::chain_pair_eligible_packed;
use sift_planner::join::shape_cost::dim_load_cost;
use sift_planner::join::shape_cost::dim_lookup_cost;
use sift_planner::join::shape_cost::elem_keys_late_demote_mask;
use sift_planner::join::shape_cost::outer_covered_ok;
use sift_planner::join::shape_cost::pick_cheaper_join_path;
use sift_planner::join::shape_cost::resolve_fact_probe_atts_flat;
use sift_planner::join::shape_cost::rows_shape_ok;
use sift_planner::join::shape_plan::BaseRelDesc;
use sift_planner::join::shape_plan::MakeDimsInput;
use sift_planner::join::shape_plan::RelSet;
use sift_planner::join::shape_plan::SHAPE_MAX_DIMS;
use sift_planner::join::shape_plan::SpecialJoinDesc;
use sift_planner::join::shape_plan::make_dims_plan;

use crate::hooks::{join_dim_rel_ok, join_dim_rel_readable};
use crate::plan::abi::join::{
    CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS,
};
use crate::plan::consts::OID_BOOL;
use crate::plan::join::pg::bms_copy;
use crate::plan::join::pg::bms_del;
use crate::plan::join::pg::bms_from_u32s;
use crate::plan::join::pg::bms_is_member;
use crate::plan::join::pg::bms_is_subset;
use crate::plan::join::pg::bms_members;
use crate::plan::join::pg::bms_num_members;
use crate::plan::join::pg::bms_overlap;
use crate::plan::join::pg::bms_singleton;
use crate::plan::join::pg::bms_union;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_concat_copy;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_member_ptr;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_call_ret;
use crate::plan::join::pg::pg_copy_object;
use crate::plan::join::pg::pg_cost_gucs;
use crate::plan::join::pg::pg_equal;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_plain_var;
use crate::plan::join::pg::pg_pull_varnos;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;

const ROLE_NONE: i32 = -3;
use crate::plan::consts::{
    SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI,
};
use crate::plan::consts::{SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_J_SEMI_EQUI};

#[inline]
fn star_only_marks(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}

#[inline]
fn shape_nmain(sh: &CSiftAggJoinShape) -> usize {
    (if sh.semi || !sh.test_dims.is_null() {
        sh.nmain
    } else {
        sh.nd
    })
    .max(0) as usize
}

fn relset_from_bms(bms: u64) -> Result<RelSet, SiftError> {
    Ok(RelSet::from_slice(&bms_members(bms)?))
}

fn bms_from_relset(set: &RelSet) -> Result<u64, SiftError> {
    bms_from_u32s(set.as_slice())
}

pub fn join_add_dim(sh: &mut CSiftAggJoinShape, rels: u64, mode: u32) -> Result<bool, SiftError> {
    if (sh.nd as usize) >= SIFT_STAR_MAX_DIMS {
        return Ok(false);
    }
    for i in 0..sh.nd.max(0) as usize {
        if bms_overlap(u64_pm(sh.dim[i].rels), rels)? {
            return Ok(false);
        }
    }
    let idx = sh.nd as usize;
    // SAFETY: zero-initialized `CSiftAggJoinDim` is valid.
    let mut dim: CSiftAggJoinDim = unsafe { core::mem::zeroed() };
    dim.rels = p_u64(rels);
    dim.mode = mode;
    sh.dim[idx] = dim;
    sh.nd += 1;
    Ok(true)
}

/// Adds a dimension `rels` with `mode` to `sh` (`sift_agg_join_add_dim`).
///
/// # Safety
/// `sh` must be a valid writable `SiftAggJoinShape*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_add_dim(
    sh: *mut CSiftAggJoinShape,
    rels: *mut c_void,
    mode: u32,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: caller guarantees `sh` is valid and writable.
        join_add_dim(unsafe { &mut *sh }, u64_pm(rels), mode)
    })
}

pub fn join_make_dims(root: u64, base: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let r1 = join_host::structs::planner_relids(root)?;
    let sj_list = r1[2];
    let nsj = list_len(sj_list)?;
    let mut sjs = Vec::with_capacity(nsj);
    for i in 0..nsj {
        let sj = list_nth(sj_list, i)?;
        let s0 = join_host::structs::tail::special_join(sj)?;
        let s1 = join_host::structs::tail::join_sides(sj, 0)?;
        let cb_r = join_host::structs::tail::join_sides(sj, 1)?[3];
        sjs.push(SpecialJoinDesc {
            jointype: s0[0] as i32,
            ojrelid: s0[1] as u32,
            min_lefthand: relset_from_bms(s0[2])?,
            min_righthand: relset_from_bms(s0[3])?,
            syn_lefthand: relset_from_bms(s1[0])?,
            syn_righthand: relset_from_bms(s1[1])?,
            commute_above_l: relset_from_bms(s1[2])?,
            commute_above_r: relset_from_bms(s1[3])?,
            commute_below_r: relset_from_bms(cb_r)?,
        });
    }
    let base_ids = bms_members(base)?;
    let mut rels = Vec::with_capacity(base_ids.len());
    for &r in &base_ids {
        let rel = join_host::structs::planner_relation(root, u64::from(r))?[0];
        let is_func = rel != 0 && ((join_host::structs::relation(rel)?[0] >> 8) & 0xff) == 3;
        let lat_bms = if rel != 0 {
            join_host::structs::relation_subquery(rel)?[1]
        } else {
            0
        };
        let mut jt = Vec::new();
        if rel != 0 {
            for &m in &base_ids {
                if m != r {
                    let other = join_host::structs::planner_relation(root, u64::from(m))?[0];
                    if other != 0 && join_host::base_relation(root, rel, 2, &[other])?[0] != 0 {
                        jt.push(m);
                    }
                }
            }
        }
        rels.push(BaseRelDesc {
            relid: r,
            is_func,
            lateral_relids: relset_from_bms(lat_bms)?,
            joined_to: RelSet::from_slice(&jt),
        });
    }
    let fact_relid = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    let elem_relid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32
    };
    let inp = MakeDimsInput {
        fact_relid,
        elem_relid,
        split_semi: sh.split_semi,
        base: RelSet::from_slice(&base_ids),
        outer_join_rels: relset_from_bms(r1[1])?,
        sjs,
        rels,
    };
    let Some(res) = make_dims_plan(&inp) else {
        return Ok(false);
    };
    if res.dims.len() > SHAPE_MAX_DIMS {
        return Ok(false);
    }
    for st in &res.left_func_steps {
        let dim_ids = st.pre_rels.as_slice();
        let dim = bms_from_u32s(dim_ids)?;
        let sj = list_nth(sj_list, st.sj_idx as usize)?;
        let s0 = join_host::structs::tail::special_join(sj)?;
        let outer = if dim_ids.len() == 1 {
            join_host::structs::planner_relation(root, u64::from(dim_ids[0]))?[0]
        } else {
            join_host::base_relation(root, dim, 1, &[])?[0]
        };
        if outer == 0 {
            return Ok(false);
        }
        let mr = bms_members(s0[3])?;
        let inner = join_host::structs::planner_relation(root, u64::from(mr[0]))?[0];
        let inner_relids = join_host::structs::relation(inner)?[1];
        let jids = join_host::change_bitmap(bms_union(dim, inner_relids)?, s0[1], 0)?[0];
        if join_host::base_relation(root, jids, 1, &[])?[0] != 0 {
            continue;
        }
        join_host::complex::tail::cost(root, outer, 4, &[inner, sj, jids])?[0];
    }
    sh.nd = res.dims.len() as c_int;
    sh.elem_left = res.elem_left;
    sh.elem_nest = p_u64(bms_from_relset(&res.elem_nest)?);
    for (i, d) in res.dims.iter().enumerate() {
        // SAFETY: zero-initialized `CSiftAggJoinDim` is valid.
        let mut jd: CSiftAggJoinDim = unsafe { core::mem::zeroed() };
        jd.rels = p_u64(bms_from_relset(&d.rels)?);
        jd.mode = d.mode;
        jd.closing = d.closing;
        jd.ojrelid = d.ojrelid;
        jd.under = p_u64(bms_from_relset(&d.under)?);
        sh.dim[i] = jd;
    }
    Ok(true)
}

pub fn join_one_dim(root: u64, rels: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let sj_list = join_host::structs::planner_relids(root)?[2];
    if !sh.elem.is_null() || sj_list == 0 {
        return Ok(false);
    }
    let frelid = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    let nsj = list_len(sj_list)?;
    for i in 0..nsj {
        let s0 = join_host::structs::tail::special_join(list_nth(sj_list, i)?)?;
        if bms_is_member(s0[2], frelid)? || bms_is_member(s0[3], frelid)? {
            return Ok(false);
        }
    }
    let dim_rels = bms_del(bms_copy(rels)?, frelid as i32)?;
    join_add_dim(sh, dim_rels, SAGG_J_INNER_EQUI)
}

fn fill_probe_atts(
    sh: &CSiftAggJoinShape,
    allow_range: bool,
    atts: &mut [i16; SIFT_STAR_MAX_DIMS],
    rels: Option<&mut [*mut c_void; SIFT_STAR_MAX_DIMS]>,
) -> Result<(), SiftError> {
    let nd = sh.nd.max(0) as usize;
    let frelid = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    let mut modes = [0u32; SIFT_STAR_MAX_DIMS];
    let mut nkeys = [0i32; SIFT_STAR_MAX_DIMS];
    let mut fl = [0u8; SIFT_STAR_MAX_DIMS];
    let mut kv = [0u32; SIFT_STAR_MAX_DIMS];
    let mut ka = [0i16; SIFT_STAR_MAX_DIMS];
    let mut pv = [0u32; SIFT_STAR_MAX_DIMS];
    let mut pa = [0i16; SIFT_STAR_MAX_DIMS];
    let mut pr = [ROLE_NONE; SIFT_STAR_MAX_DIMS];
    let mut rels_opt = rels;
    for d in 0..nd {
        let jd = &sh.dim[d];
        let p = if jd.nkeys == 1 && jd.kexpr[0].is_null() {
            pg_plain_var(u64_p(jd.probe[0]))?
        } else {
            0
        };
        modes[d] = jd.mode;
        nkeys[d] = jd.nkeys;
        fl[d] = u8::from(!jd.kexpr[0].is_null()) | (u8::from(!jd.rel.is_null()) << 1);
        if jd.nkeys == 1 && !jd.key[0].is_null() {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(u64_p(jd.key[0]))?;
            kv[d] = vno;
            ka[d] = vatt;
        }
        if p != 0 {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(p)?;
            pv[d] = vno;
            pa[d] = vatt;
            pr[d] = crate::plan::join::plan::join_role(u64_p(sh), p)?;
        }
        if let Some(ref mut r_out) = rels_opt {
            r_out[d] = jd.rel;
        }
    }
    resolve_fact_probe_atts_flat(
        frelid,
        &modes[..nd],
        &nkeys[..nd],
        &fl[..nd],
        &kv[..nd],
        &ka[..nd],
        &pv[..nd],
        &pa[..nd],
        &pr[..nd],
        allow_range,
        &mut atts[..nd],
    );
    Ok(())
}

pub fn join_guessed_keys(
    root: u64,
    sh: &CSiftAggJoinShape,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    let mut rels = [ptr::null_mut(); SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, true, &mut atts, Some(&mut rels))?;
    let bits = join_host::ext::join_rules(
        root,
        u64_pm(sh.fact),
        0,
        &[
            u64_p(atts.as_ptr()),
            u64_p(rels.as_ptr()),
            sh.nd as u64,
            input_rows.to_bits(),
        ],
    )?[0];
    Ok(f64::from_bits(bits))
}

pub fn join_skew_keys(
    root: u64,
    sh: &CSiftAggJoinShape,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, false, &mut atts, None)?;
    let mut most = 1.0f64;
    for d in 0..sh.nd.max(0) as usize {
        if atts[d] > 0 {
            let sc = crate::plan::join::push::skew_charge(
                root,
                u64_pm(sh.fact),
                atts[d],
                u64_pm(sh.dim[d].rel),
                input_rows,
            )?;
            most = most.max(sc);
        }
    }
    Ok(most)
}

pub fn join_elem_nest_ok(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let en = u64_pm(sh.elem_nest);
    let erelid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32
    };
    for d in 0..sh.nd.max(0) as usize {
        let jd = &sh.dim[d];
        if !bms_is_subset(u64_pm(jd.rels), en)? {
            continue;
        }
        let mut keyed = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let mut pr = u64_p(jd.probe[k]);
            if pg_node_tag(pr)? == 16 {
                let cx = join_host::structs::case_expr(pr)?;
                if list_len(cx[0])? == 1
                    && cx[1] == 0
                    && pg_node_tag(cx[2])? == 2
                    && (join_host::structs::constant(cx[2])?[0] >> 32) != 0
                {
                    pr = join_host::structs::case_when(list_nth(cx[0], 0)?, 0)?[1];
                }
            }
            keyed |= !jd.null_safe[k]
                && join_host::ext::node_errors(pr, 0, 1)?[0] == 0
                && bms_is_member(pg_pull_varnos(0, pr)?, erelid)?;
        }
        if !keyed || !jd.on.is_null() {
            return Ok(false);
        }
    }
    let nr = list_len(u64_pm(sh.resid))?;
    for i in 0..nr {
        let ri = list_nth(u64_pm(sh.resid), i)?;
        let cr = join_host::structs::restriction(ri, 0)?[2];
        if bms_overlap(cr, en)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn join_dim_lookup_cost(
    root: u64,
    sh: &CSiftAggJoinShape,
    input_rel: u64,
    d: usize,
) -> Result<(f64, f64), SiftError> {
    let jd = &sh.dim[d];
    let gucs = pg_cost_gucs()?;
    let startup = f64::from_bits(
        join_host::ext::join_rules(root, u64_pm(jd.path), 3, &[u64_pm(sh.fact)])?[0],
    );
    let fact_rows = f64::from_bits(join_host::structs::relation_size(u64_pm(sh.fact))?[0]);
    let in_rows = f64::from_bits(join_host::structs::relation_size(input_rel)?[0]);
    let path_rows = f64::from_bits(join_host::structs::tail::path_costs(u64_pm(jd.path))?[0]);
    let elem_tuples = if !sh.elem.is_null() {
        f64::from_bits(join_host::structs::relation_size(u64_pm(sh.elem))?[1])
    } else {
        1.0
    };
    let mut most = fact_rows;
    let mut sel = 1.0f64;
    if jd.nkeys > 0 {
        let mut conds = 0u64;
        let mut inner = true;
        for i in 0..shape_nmain(sh) {
            let di = &sh.dim[i];
            let is_in = di.mode == SAGG_J_INNER_EQUI && !di.lateral;
            let pr = f64::from_bits(join_host::structs::tail::path_costs(u64_pm(di.path))?[0]);
            most *= pr.max(1.0);
            if is_in {
                conds = list_concat_copy(conds, u64_pm(di.on))?;
            }
            inner &= is_in || di.mode == SAGG_J_SEMI_EQUI;
        }
        if inner && sh.elem.is_null() {
            conds = list_concat_copy(conds, u64_pm(sh.resid))?;
        } else if !sh.elem_resid.is_null() {
            conds = list_concat_copy(conds, u64_pm(sh.elem_resid))?;
        }
        sel = f64::from_bits(join_host::estimate(root, conds, 0, &[])?[0]);
    }
    let (mut on_pt, mut resid_pt) = (0.0f64, 0.0f64);
    if !jd.on.is_null() || !sh.resid.is_null() || !sh.splits.is_null() {
        on_pt = f64::from_bits(join_host::complex::tail::cost(root, u64_pm(jd.on), 0, &[0])?[1]);
        resid_pt =
            f64::from_bits(join_host::complex::tail::cost(root, u64_pm(sh.resid), 0, &[0])?[1]);
    }
    let total = dim_lookup_cost(
        jd.mode,
        jd.nkeys,
        !jd.on.is_null(),
        !sh.resid.is_null() || !sh.splits.is_null(),
        star_only_marks(jd.mode),
        !sh.elem.is_null(),
        sh.semi,
        elem_tuples,
        in_rows,
        fact_rows,
        path_rows,
        most,
        sel,
        startup,
        on_pt,
        resid_pt,
        gucs.cpu_tuple_cost,
        gucs.cpu_operator_cost,
    );
    Ok((total, startup))
}

pub fn join_lookup_cost(
    root: u64,
    sh: &CSiftAggJoinShape,
    input_rel: u64,
) -> Result<(f64, f64), SiftError> {
    let (mut total, mut startup) = (0.0f64, 0.0f64);
    for d in 0..sh.nd.max(0) as usize {
        let (dt, ds) = join_dim_lookup_cost(root, sh, input_rel, d)?;
        total += dt;
        startup += ds;
    }
    Ok((total, startup))
}

fn dim_load_at(
    root: u64,
    sh: &CSiftAggJoinShape,
    d: &CSiftAggJoinDim,
    path: u64,
    rows: bool,
    cpu_op: f64,
) -> Result<f64, SiftError> {
    let fact_rows = f64::from_bits(join_host::structs::relation_size(u64_pm(sh.fact))?[0]);
    let p1 = join_host::structs::tail::path_costs(path)?;
    let read_cost = if rows {
        f64::from_bits(p1[2])
    } else {
        f64::from_bits(join_host::ext::join_rules(root, path, 4, &[u64_pm(sh.fact)])?[0])
    };
    Ok(dim_load_cost(
        d.mode,
        d.nkeys,
        !d.on.is_null(),
        fact_rows,
        f64::from_bits(p1[0]),
        read_cost,
        cpu_op,
    ))
}

pub fn join_chain_dims(root: u64, sh: &mut CSiftAggJoinShape, rows: bool) -> Result<(), SiftError> {
    let nd = sh.nd.max(0) as usize;
    let cpu_op = pg_cost_gucs()?.cpu_operator_cost;
    let mut joined = [false; SIFT_STAR_MAX_DIMS];
    let mut has_raising = false;
    for r in 0..nd {
        if has_raising {
            break;
        }
        has_raising =
            join_host::ext::tail::dimension_quals(root, u64_pm(sh.dim[r].rels), 0, &[])?[0] != 0;
    }
    let mut progress = true;
    while progress {
        let mut fl = [0u8; SIFT_STAR_MAX_DIMS];
        progress = false;
        for i in 0..nd {
            let d = &sh.dim[i];
            let mut kx = false;
            for k in 0..d.nkeys.max(0) as usize {
                kx |= !d.kexpr[k].is_null();
            }
            let mut unp = false;
            if d.nkeys == 0 && bms_num_members(u64_pm(d.rels))? == 1 {
                let id = bms_members(u64_pm(d.rels))?[0];
                let r = join_host::structs::planner_relation(root, u64::from(id))?[0];
                unp = join_host::base_relation(root, r, 2, &[u64_pm(sh.fact)])?[0] != 0
                    || (!sh.elem.is_null()
                        && join_host::base_relation(root, r, 2, &[u64_pm(sh.elem)])?[0] != 0);
            }
            fl[i] = u8::from(d.lateral)
                | (u8::from(!d.on.is_null()) << 1)
                | (u8::from(kx) << 2)
                | (u8::from(unp) << 3);
        }
        'outer: for e in 0..nd {
            if joined[e] {
                continue;
            }
            for d in 0..nd {
                if d == e || joined[d] {
                    continue;
                }
                let (de, dd) = (&sh.dim[e], &sh.dim[d]);
                if !chain_pair_eligible_packed(
                    de.mode,
                    de.nkeys,
                    fl[e],
                    dd.mode,
                    dd.nkeys,
                    fl[d],
                    has_raising,
                    sh.split_semi,
                ) {
                    continue;
                }
                let mut reached = true;
                let mut ok = true;
                for i in 0..de.nkeys.max(0) as usize {
                    if !ok {
                        break;
                    }
                    let v = pg_plain_var(u64_p(de.probe[i]))?;
                    let in_d = v != 0 && bms_is_member(u64_pm(dd.rels), pg_var_info(v)?.0)?;
                    reached &= in_d;
                    let mut found = in_d;
                    for k in 0..dd.nkeys.max(0) as usize {
                        if found {
                            break;
                        }
                        found = pg_equal(u64_p(de.probe[i]), u64_p(dd.probe[k]))?;
                    }
                    ok &= found;
                }
                if !ok {
                    continue;
                }
                let rel = join_host::base_relation(
                    root,
                    bms_union(u64_pm(de.rels), u64_pm(dd.rels))?,
                    1,
                    &[],
                )?[0];
                if rel == 0
                    || join_host::structs::relation_subquery(rel)?[1] != 0
                    || !join_dim_rel_readable(root, rel)?
                {
                    continue;
                }
                let pe = if !de.path.is_null() {
                    u64_pm(de.path)
                } else {
                    join_host::structs::relation_paths(u64_pm(de.rel))?[2]
                };
                let pd = if !dd.path.is_null() {
                    u64_pm(dd.path)
                } else {
                    join_host::structs::relation_paths(u64_pm(dd.rel))?[2]
                };
                let rel_pl = join_host::structs::relation_paths(rel)?[0];
                let npl = list_len(rel_pl)?;
                let mut pgp = Vec::with_capacity(npl);
                for i in 0..npl {
                    let p = list_nth(rel_pl, i)?;
                    if join_host::complex::tail::range_table(p, 0, 3, &[])?[3] == 0 {
                        pgp.push(dim_load_at(root, sh, dd, p, rows, cpu_op)?);
                    }
                }
                let is_semi_pure = de.mode == SAGG_J_SEMI_EQUI && (fl[e] & 3) == 0 && de.nkeys > 0;
                let cands = join_host::ext::dimension_paths(
                    root,
                    rel,
                    0,
                    &[pe, pd, u64::from(!is_semi_pure)],
                )?[0];
                let nc = list_len(cands)?;
                let mut cp = Vec::with_capacity(nc);
                let mut cn = Vec::with_capacity(nc);
                for i in 0..nc {
                    let p = list_nth(cands, i)?;
                    cp.push(dim_load_at(root, sh, dd, p, rows, cpu_op)?);
                    let is_nest =
                        (join_host::complex::tail::range_table(p, 0, 3, &[])?[0] & 0xff) == 2;
                    cn.push(is_nest && !list_member_ptr(rel_pl, p)?);
                }
                let base_cost = dim_load_at(root, sh, de, pe, rows, cpu_op)?
                    + dim_load_at(root, sh, dd, pd, rows, cpu_op)?;
                let fit = !reached
                    || (join_dim_rel_ok(root, u64_pm(de.rel), sh.nd)?
                        && join_dim_rel_ok(root, u64_pm(dd.rel), sh.nd)?);
                let pick = pick_cheaper_join_path(&pgp, &cp, &cn, base_cost, fit);
                if pick < 0 {
                    continue;
                }
                if !is_semi_pure {
                    sh.dim[d].key_relid = 0;
                }
                let chosen = list_nth(cands, pick as usize)?;
                let parent = join_host::complex::tail::range_table(chosen, 0, 3, &[])?[2];
                sh.dim[d].path = p_u64(chosen);
                sh.dim[d].rel = p_u64(parent);
                sh.dim[d].rels = p_u64(join_host::structs::relation(parent)?[1]);
                joined[e] = true;
                progress = true;
                break 'outer;
            }
        }
    }
    let mut n = 0usize;
    for i in 0..nd {
        if !joined[i] {
            sh.dim[n] = sh.dim[i];
            n += 1;
        }
    }
    sh.nd = n as c_int;
    Ok(())
}

pub fn join_elem_keys_late(root: u64, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    if sh.elem.is_null() || sh.semi {
        return Ok(());
    }
    let erelid = (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32;
    let elem = bms_singleton(erelid)?;
    let elem_raises =
        join_host::ext::tail::dimension_quals(root, u64_pm(sh.elem), 5, &[elem])?[0] != 0;
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let mut non_elem = false;
        let lists = [u64_pm(sh.dim[i].on), u64_pm(sh.resid)];
        let drels = u64_pm(sh.dim[i].rels);
        for &lst in &lists {
            if non_elem {
                break;
            }
            let nl = list_len(lst)?;
            for j in 0..nl {
                let ri = list_nth(lst, j)?;
                let cl = join_host::structs::restriction(ri, 0)?[0];
                let vn = pg_pull_varnos(root, cl)?;
                non_elem |= bms_overlap(vn, drels)? && !bms_overlap(vn, elem)?;
            }
        }
        let nkeys = sh.dim[i].nkeys.max(0) as usize;
        let mut ek = 0u32;
        for k in 0..nkeys {
            if bms_is_member(pg_pull_varnos(root, u64_p(sh.dim[i].probe[k]))?, erelid)? {
                ek |= 1u32 << k;
            }
        }
        let demote = elem_keys_late_demote_mask(
            sh.dim[i].mode,
            sh.dim[i].lateral,
            elem_raises,
            non_elem,
            sh.dim[i].nkeys,
            ek,
        );
        if demote == 0 {
            continue;
        }
        let mut n = 0usize;
        for k in 0..nkeys {
            if (demote & (1u32 << k)) != 0 {
                let pr = pg_copy_object(u64_p(sh.dim[i].probe[k]))?;
                let rhs_src = if !sh.dim[i].kexpr[k].is_null() {
                    u64_p(sh.dim[i].kexpr[k])
                } else {
                    u64_p(sh.dim[i].key[k])
                };
                let rhs = pg_copy_object(rhs_src)?;
                let tag_mode = if sh.dim[i].null_safe[k] { 2u64 } else { 0u64 };
                let mut e = join_host::complex::build_expr(
                    u64::from(sh.dim[i].kopno[k]),
                    pr,
                    0,
                    &[
                        u64::from(OID_BOOL),
                        rhs,
                        u64::from(sh.dim[i].kcoll[k]),
                        tag_mode,
                        0,
                    ],
                )?[0];
                join_host::prepare_expression(e, 0, 0)?[0];
                if sh.dim[i].null_safe[k] {
                    e = join_host::make_boolean(e, 0, 1, &[])?[0];
                }
                let ri = join_host::make_boolean(root, e, 3, &[])?[0];
                sh.resid = p_u64(list_append(u64_pm(sh.resid), ri)?);
                sh.elem_resid = p_u64(list_append(u64_pm(sh.elem_resid), ri)?);
                continue;
            }
            let d = &mut sh.dim[i];
            d.probe[n] = d.probe[k];
            d.kexpr[n] = d.kexpr[k];
            d.kcoll[n] = d.kcoll[k];
            d.kopno[n] = d.kopno[k];
            d.null_safe[n] = d.null_safe[k];
            d.key[n] = d.key[k];
            n += 1;
        }
        sh.dim[i].nkeys = n as c_int;
    }
    Ok(())
}

pub fn join_demotes_lateral_fact(root: u64, base: u64, fact: u64) -> Result<bool, SiftError> {
    if (join_host::structs::planner(root)?[3] & 1) == 0 {
        return Ok(false);
    }
    let fact_tuples = f64::from_bits(join_host::structs::relation_size(fact)?[1]);
    let ids = bms_members(base)?;
    for &o in &ids {
        let other = join_host::structs::planner_relation(root, u64::from(o))?[0];
        if other == 0 || other == fact {
            continue;
        }
        let otup = f64::from_bits(join_host::structs::relation_size(other)?[1]);
        if otup <= fact_tuples * 4.0 {
            continue;
        }
        let orelid = join_host::structs::relation(other)?[0] >> 32;
        let rte0 = join_host::complex::tail::range_table(root, orelid, 0, &[0])?;
        if (rte0[0] & 0xff) != 0 || join_host::ext::relation_checks(rte0[1], 0, 3, &[])?[0] == 0 {
            continue;
        }
        for &r in &ids {
            let elem = join_host::structs::planner_relation(root, u64::from(r))?[0];
            if elem == 0 || elem == other {
                continue;
            }
            // SAFETY: zero-initialized `CSiftAggElemRte` is valid.
            let mut dummy: CSiftAggElemRte = unsafe { core::mem::zeroed() };
            let mut fn_ptr: u64 = 0;
            if join_host::ext::unnest(root, other, 0, &[elem, u64_pm(&mut dummy)])?[0] != 0
                || join_host::ext::unnest(root, other, 1, &[elem, u64_pm(&mut fn_ptr)])?[0] != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn join_rows_shape_ok(root: u64, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let nd = sh.nd.max(0) as usize;
    let mut modes = [0u32; SIFT_STAR_MAX_DIMS];
    let mut kr = [false; SIFT_STAR_MAX_DIMS];
    let mut on = [false; SIFT_STAR_MAX_DIMS];
    let mut uq = [false; SIFT_STAR_MAX_DIMS];
    for i in 0..nd {
        let d = &sh.dim[i];
        modes[i] = d.mode;
        kr[i] = d.key_relid != 0;
        on[i] = !d.on.is_null();
        uq[i] = kr[i]
            && !on[i]
            && (d.mode == SAGG_J_INNER_EQUI || d.mode == SAGG_J_LEFT_EQUI)
            && crate::plan::join::plan::unique_on_keys(root, u64_p(d))?;
    }
    Ok(rows_shape_ok(
        !sh.resid.is_null(),
        &modes[..nd],
        &kr[..nd],
        &on[..nd],
        &uq[..nd],
    ))
}

pub fn join_outer_covered_ok(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let mut any_td = false;
    let ntd = list_len(u64_pm(sh.test_dims))?;
    for i in 0..ntd {
        let td = list_nth(u64_pm(sh.test_dims), i)?;
        // SAFETY: `td` is a valid `CSiftAggExistsTestDim*`.
        any_td |= unsafe { (&*pc_u64::<CSiftAggExistsTestDim>(td)).outer_covered };
    }
    Ok(outer_covered_ok(
        sh.outer_covered,
        !sh.splits.is_null(),
        !sh.test_dims.is_null(),
        any_td,
    ))
}
