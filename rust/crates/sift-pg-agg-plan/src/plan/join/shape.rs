use crate::pg::planner_node;
use crate::plan::abi::join::{
    CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS,
};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    bms_copy, bms_del, bms_from_u32s, bms_is_subset, bms_members, bms_overlap, bms_singleton, bms_union, list_append,
    list_concat_copy, p_u64, pg_cost_gucs, pg_var_info, u64_p,
};
use crate::plan::join::push;
use crate::plan::join::search::exports::{Dimension, join_dim_rel_ok};
use core::ptr;
use sift_abi::PgNode;
use sift_cost::join_plan::ROLE_FACT;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
use sift_planner::join::shape_cost::{
    chain_pair_eligible_packed, dim_load_cost, dim_lookup_cost, elem_keys_late_demote_mask, outer_covered_ok,
    pick_cheaper_join_path, resolve_fact_probe_atts_flat, rows_shape_ok,
};
use sift_planner::join::shape_plan::{
    BaseRelDesc, MakeDimsInput, RelSet, SHAPE_MAX_DIMS, SpecialJoinDesc, make_dims_plan,
};
const ROLE_NONE: i32 = -3;
use crate::plan::consts::{
    SAGG_J_FULL_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI, SAGG_J_SEMI_EQUI,
};
#[inline]
fn shape_nmain(sh: &CSiftAggJoinShape) -> usize {
    (if sh.semi || !sh.test_dims.is_null() { sh.nmain } else { sh.nd }).max(0) as usize
}
pub fn join_add_dim(sh: &mut CSiftAggJoinShape, rels: PgSet<'_>, mode: u32) -> Result<bool, SiftError> {
    if (sh.nd as usize) >= SIFT_STAR_MAX_DIMS {
        return Ok(false);
    }
    let rels_ptr: *mut sift_abi::PgBitmapset = rels.as_ptr().cast();
    for i in 0..sh.nd.max(0) as usize {
        if bms_overlap(u64_p(sh.dim[i].rels), u64_p(rels_ptr))? {
            return Ok(false);
        }
    }
    let idx = sh.nd as usize;
    let mut dim: CSiftAggJoinDim = FromZeros::new_zeroed();
    dim.rels = rels_ptr;
    dim.mode = mode;
    sh.dim[idx] = dim;
    sh.nd += 1;
    Ok(true)
}
pub fn join_make_dims(
    root_r: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let r1 = join_host::structs::planner_relids_ptrs(planner_node(&root));
    let sj_list = r1[2].as_ptr();
    let sj_iter = client::list_ptrs(sj_list.cast());
    let mut sjs = Vec::with_capacity(sj_iter.len());
    for sj in sj_iter {
        let s0 = join_host::structs::tail::special_join(planner_node(&sj))?;
        let s1 = join_host::structs::tail::join_sides(planner_node(&sj), 0)?;
        let cb_r = join_host::structs::tail::join_sides(planner_node(&sj), 1)?[3];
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
    let base_ids: Vec<u32> = base.iter().collect();
    let mut rels = Vec::with_capacity(base_ids.len());
    for &r in &base_ids {
        let rel = root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(r)).as_ptr().cast::<PgNode>();
        let is_func = !rel.is_null() && ((join_host::structs::relation(planner_node(&rel))?[0] >> 8) & 0xff) == 3;
        let lat_bms = if !rel.is_null() {
            u64_p(join_host::structs::relation_subquery_ptrs(planner_node(&rel))[1].as_ptr())
        } else {
            0
        };
        let mut jt = Vec::new();
        if !rel.is_null() {
            for &m in &base_ids {
                if m != r {
                    let other =
                        root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(m)).as_ptr().cast::<PgNode>();
                    if !other.is_null() && join_host::join_clause(root, rel, other)? != 0 {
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
    let fact_relid = (join_host::structs::relation(planner_node(&sh.fact.cast()))?[0] >> 32) as u32;
    let elem_relid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(planner_node(&sh.elem.cast()))?[0] >> 32) as u32
    };
    let inp = MakeDimsInput {
        fact_relid,
        elem_relid,
        split_semi: sh.split_semi,
        base: RelSet::from_slice(&base_ids),
        outer_join_rels: relset_from_bms(u64_p(r1[1].as_ptr()))?,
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
        let dim = bms_from_u32s(dim_ids)?.as_ptr().cast::<PgNode>();
        let sj = client::list_node(sj_list.cast(), st.sj_idx as usize as i64).cast::<PgNode>();
        let s0 = join_host::structs::tail::special_join(planner_node(&sj))?;
        let outer = if dim_ids.len() == 1 {
            root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(dim_ids[0])).as_ptr().cast::<PgNode>()
        } else {
            join_host::join_rel(root, dim.cast())?
        };
        if outer.is_null() {
            return Ok(false);
        }
        let mr = bms_members(client::bitmap(crate::pg::node_ptr(s0[3]).cast()));
        let inner = root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(mr[0])).as_ptr().cast::<PgNode>();
        let inner_relids = join_host::structs::relation(planner_node(&inner))?[1];
        let jids =
            crate::pg::node_ptr(crate::plan::join::pg::bms_add(bms_union(u64_p(dim), inner_relids)?, s0[1] as i32)?);
        if !join_host::join_rel(root, jids)?.is_null() {
            continue;
        }
        crate::plan::host::pg::left_join_paths(root, outer, inner, sj.cast(), jids)?;
    }
    sh.nd = res.dims.len() as i32;
    sh.elem_left = res.elem_left;
    sh.elem_nest = bms_from_relset(&res.elem_nest)?.as_ptr().cast();
    for (i, d) in res.dims.iter().enumerate() {
        let mut jd: CSiftAggJoinDim = FromZeros::new_zeroed();
        jd.rels = bms_from_relset(&d.rels)?.as_ptr();
        jd.mode = d.mode;
        jd.closing = d.closing;
        jd.ojrelid = d.ojrelid;
        jd.under = bms_from_relset(&d.under)?.as_ptr().cast();
        sh.dim[i] = jd;
    }
    Ok(true)
}
pub fn join_one_dim(root: PgRef<'_, sys::Node>, rels: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let sj_list = join_host::structs::planner_relids_ptrs(planner_node(&root.as_ptr().cast()))[2].as_ptr();
    if !sh.elem.is_null() || sj_list.is_null() {
        return Ok(false);
    }
    let frelid = (join_host::structs::relation(planner_node(&sh.fact.cast()))?[0] >> 32) as u32;
    for sj in client::list_ptrs(sj_list.cast()) {
        let s0 = join_host::structs::tail::special_join(planner_node(&sj))?;
        if client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(s0[2])).member(frelid as i32)
            || client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(s0[3])).member(frelid as i32)
        {
            return Ok(false);
        }
    }
    let dim_rels = crate::pg::node_ptr(bms_del(bms_copy(rels)?, frelid as i32)?);
    join_add_dim(sh, unsafe { PgSet::from_raw(dim_rels.cast()) }, SAGG_J_INNER_EQUI)
}
fn fill_probe_atts(
    sh: &CSiftAggJoinShape,
    allow_range: bool,
    atts: &mut [i16; SIFT_STAR_MAX_DIMS],
    rels: Option<&mut [usize; SIFT_STAR_MAX_DIMS]>,
) -> Result<(), SiftError> {
    let nd = sh.nd.max(0) as usize;
    let frelid = (join_host::structs::relation(planner_node(&sh.fact.cast()))?[0] >> 32) as u32;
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
            crate::plan::bridge::ast_helpers::plain_var_impl(unsafe {
                sift_pg_base::pg::borrow::PgRef::from_raw(jd.probe[0].cast_mut().cast())
            })
        } else {
            None
        };
        modes[d] = jd.mode;
        nkeys[d] = jd.nkeys;
        fl[d] = u8::from(!jd.kexpr[0].is_null()) | (u8::from(!jd.rel.is_null()) << 1);
        if jd.nkeys == 1 && !jd.key[0].is_null() {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(crate::pg::planner_node(&jd.key[0].cast_mut().cast()))?;
            kv[d] = vno;
            ka[d] = vatt;
        }
        if p.is_some() {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(crate::pg::tagged(p).and_then(PgRef::cast))?;
            pv[d] = vno;
            pa[d] = vatt;
            pr[d] = crate::plan::join::plan::join_role(sh, vno)?;
        }
        if let Some(ref mut r_out) = rels_opt {
            r_out[d] = jd.rel as usize;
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
    root: PgRef<'_, sys::Node>,
    sh: &CSiftAggJoinShape,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    let mut rels = [0usize; SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, true, &mut atts, Some(&mut rels))?;
    let n = usize::try_from(sh.nd).unwrap_or(0).min(atts.len());
    // SAFETY: the probe attributes name the live lookup relations, and the shape holds the fact relation.
    let (planner_root, fact, lookups) = unsafe {
        let lookups: Vec<_> = rels[..n].iter().map(|&rel| PgRef::from_raw(crate::pg::u64_const(rel as u64))).collect();
        (PgRef::from_raw(root.as_ptr().cast()), PgRef::from_raw(sh.fact.cast()), lookups)
    };
    crate::plan::pb::cost::lookups_guess_rs(planner_root, fact, &atts[..n], &lookups, input_rows)
}
pub fn join_skew_keys(root: PgRef<'_, sys::Node>, sh: &CSiftAggJoinShape, input_rows: f64) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, false, &mut atts, None)?;
    let mut most = 1.0f64;
    unsafe {
        let Some(fact_r) = PgRef::from_raw(sh.fact.cast()) else {
            return Ok(most);
        };
        for d in 0..sh.nd.max(0) as usize {
            if atts[d] > 0 {
                if let Some(dim_r) = PgRef::from_raw(sh.dim[d].rel.cast()) {
                    let sc = push::skew_charge(root, fact_r, atts[d], dim_r, input_rows)?;
                    most = most.max(sc);
                }
            }
        }
    }
    Ok(most)
}
pub fn join_elem_nest_ok(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let en = u64_p(sh.elem_nest);
    let erelid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(planner_node(&sh.elem.cast()))?[0] >> 32) as u32
    };
    for d in 0..sh.nd.max(0) as usize {
        let jd = &sh.dim[d];
        if !bms_is_subset(u64_p(jd.rels), en)? {
            continue;
        }
        let mut keyed = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let mut pr = jd.probe[k].cast_mut();
            if (join_host::jpg_node_tag(pr.cast())? as u32) == 16 {
                let cx = join_host::structs::case_expr(planner_node(&pr.cast()))?;
                if (client::list_length(crate::pg::u64_ptr::<sift_abi::PgList>(cx[0])) as usize) == 1
                    && cx[1] == 0
                    && (join_host::jpg_node_tag(crate::pg::node_ptr(cx[2]))? as u32) == 2
                    && (join_host::structs::constant(planner_node(&crate::pg::node_ptr(cx[2])))?[0] >> 32) != 0
                {
                    pr = crate::pg::node_ptr(
                        join_host::structs::case_when(
                            unsafe {
                                sift_pg_base::pg::borrow::PgRef::from_raw(
                                    client::list_node(crate::pg::u64_ptr::<sift_abi::PgList>(cx[0]), 0).cast(),
                                )
                            },
                            None,
                        )?[1],
                    )
                    .cast();
                }
            }
            keyed |= !jd.null_safe[k]
                && !crate::ile::safety::node_nonstrict_impl(crate::pg::planner_node(&pr.cast()))?
                && client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                    join_host::variables(ptr::null_mut(), pr.cast(), 0)?[0],
                ))
                .member(erelid as i32);
        }
        if !keyed || !jd.on.is_null() {
            return Ok(false);
        }
    }
    for ri in client::list_ptrs(sh.resid.cast()) {
        let cr = join_host::structs::restriction(planner_node(&ri), 0)?[2];
        if bms_overlap(cr, en)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn join_dim_lookup_cost(
    root_r: PgRef<'_, sys::Node>,
    sh: &CSiftAggJoinShape,
    input_rel: PgRef<'_, sys::Node>,
    d: usize,
    found: bool,
    dense: bool,
) -> Result<(f64, f64), SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let jd = &sh.dim[d];
    let gucs = pg_cost_gucs()?;
    let read = if found {
        0.0
    } else {
        // SAFETY: the shape holds the path of the dimension and the fact relation.
        let (path, fact) = unsafe { (PgRef::from_raw(jd.path.cast()), PgRef::from_raw(sh.fact.cast())) };
        crate::plan::pb::read_plan::enabled_dim_price(root_r.cast(), path, false, 0, fact)?
    };
    let fact_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&sh.fact.cast()))?[0]);
    let in_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&input_rel.as_ptr().cast()))?[0]);
    let path_rows = f64::from_bits(join_host::structs::tail::path_costs(planner_node(&jd.path.cast()))?[0]);
    let elem_tuples = if !sh.elem.is_null() {
        f64::from_bits(join_host::structs::relation_size(planner_node(&sh.elem.cast()))?[1])
    } else {
        1.0
    };
    let has_on = !jd.on.is_null();
    let checks_pairs = has_on || !sh.resid.is_null() || !sh.splits.is_null();
    let (mut most, mut sel) = (fact_rows, 1.0f64);
    if checks_pairs && jd.nkeys > 0 {
        let (mut conds, mut inner) = (0u64, true);
        for i in 0..shape_nmain(sh) {
            let di = &sh.dim[i];
            let is_in = di.mode == SAGG_J_INNER_EQUI && !di.lateral;
            let pr = f64::from_bits(join_host::structs::tail::path_costs(planner_node(&di.path.cast()))?[0]);
            most *= pr.max(1.0);
            if is_in {
                conds = list_concat_copy(conds, u64_p(di.on))?;
            }
            inner &= is_in || di.mode == SAGG_J_SEMI_EQUI;
        }
        if inner && sh.elem.is_null() {
            conds = list_concat_copy(conds, u64_p(sh.resid))?;
        } else if !sh.elem_resid.is_null() {
            conds = list_concat_copy(conds, u64_p(sh.elem_resid))?;
        }
        sel = crate::plan::host::pg::clauselist_selectivity(
            root,
            crate::pg::node_ptr(conds),
            0,
            0,
            core::ptr::null_mut(),
        )?;
    }
    let (mut on_pt, mut resid_pt) = (0.0f64, 0.0f64);
    if checks_pairs {
        on_pt = crate::plan::host::pg::qual_cost(jd.on.cast(), root, i64::from(0 == 0))?.per_tuple;
        resid_pt = crate::plan::host::pg::qual_cost(sh.resid.cast(), root, i64::from(0 == 0))?.per_tuple;
    }
    let row_load_cost = gucs.cpu_operator_cost * if dense { 1.0 } else { 2.0 };
    let load =
        if found { 0.0 } else { dim_load_cost(jd.mode, jd.nkeys, has_on, fact_rows, path_rows, read, row_load_cost) };
    let total = dim_lookup_cost(
        jd.mode,
        jd.nkeys,
        has_on,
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
        load,
        dense,
        on_pt,
        resid_pt,
        gucs.cpu_tuple_cost,
        gucs.cpu_operator_cost,
    );
    Ok((total, read))
}
fn dim_load_at(
    root: PgRef<'_, sys::PlannerInfo>,
    sh: &CSiftAggJoinShape,
    d: &CSiftAggJoinDim,
    path: PgRef<'_, sys::Path>,
    cpu_op: f64,
) -> Result<f64, SiftError> {
    let fact_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&sh.fact.cast()))?[0]);
    // SAFETY: the shape holds the fact relation.
    let fact = unsafe { PgRef::from_raw(sh.fact.cast()) };
    let read_cost = crate::plan::pb::read_plan::enabled_dim_price(Some(root), Some(path), true, 0, fact)?;
    Ok(dim_load_cost(d.mode, d.nkeys, !d.on.is_null(), fact_rows, path.rows(), read_cost, 2.0 * cpu_op))
}
/// Joins lookup tables with each other where that is cheaper, and returns those that went into another one.
pub fn join_chain_dims(
    root_r: PgRef<'_, sys::PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<Vec<CSiftAggJoinDim>, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let nd = sh.nd.max(0) as usize;
    let cpu_op = pg_cost_gucs()?.cpu_operator_cost;
    let mut joined = [false; SIFT_STAR_MAX_DIMS];
    let mut has_raising = false;
    for r in 0..nd {
        if has_raising {
            break;
        }
        has_raising = crate::plan::pb::join_star::join_dim_quals_raise_rs(root_r, unsafe {
            PgSet::from_raw(sh.dim[r].rels.cast())
        })?;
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
            if d.nkeys == 0 && (client::bitmap(d.rels).count() as usize) == 1 {
                let id = bms_members(client::bitmap((d.rels).cast()))[0];
                let r = root_r.rel(id).as_ptr().cast::<PgNode>();
                unp = join_host::join_clause(root, r, sh.fact.cast())? != 0
                    || (!sh.elem.is_null() && join_host::join_clause(root, r, sh.elem.cast())? != 0);
            }
            fl[i] = u8::from(d.lateral) | (u8::from(!d.on.is_null()) << 1) | (u8::from(kx) << 2) | (u8::from(unp) << 3);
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
                let (mut reached, mut ok) = (true, true);
                for i in 0..de.nkeys.max(0) as usize {
                    if !ok {
                        break;
                    }
                    let v = crate::plan::bridge::ast_helpers::plain_var_impl(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(de.probe[i].cast_mut().cast())
                    });
                    let in_d = !v.is_none()
                        && client::bitmap(dd.rels)
                            .member(pg_var_info(crate::pg::tagged(v).and_then(PgRef::cast))?.0 as i32);
                    reached &= in_d;
                    let mut found = in_d;
                    for k in 0..dd.nkeys.max(0) as usize {
                        if found {
                            break;
                        }
                        found = join_host::equal(de.probe[i].cast_mut().cast(), dd.probe[k].cast_mut().cast())? != 0;
                    }
                    ok &= found;
                }
                if !ok || (!reached && (has_raising || rows)) {
                    continue;
                }
                let rel = join_host::join_rel(root, crate::pg::node_ptr(bms_union(u64_p(de.rels), u64_p(dd.rels))?))?;
                // SAFETY: join_rel returns a relation owned by this root.
                let Some(joinrel) = (unsafe { PgRef::from_raw(rel.cast::<sys::RelOptInfo>()) }) else { continue };
                if !Dimension::inspect(root_r, joinrel)?.readable {
                    continue;
                }
                // SAFETY: the dimensions and their chosen paths belong to this join search.
                let (left, right, pe, pd) = unsafe {
                    (
                        sift_pg_base::pg::planner::live::<sys::RelOptInfo, _>(de.rel)?,
                        sift_pg_base::pg::planner::live::<sys::RelOptInfo, _>(dd.rel)?,
                        PgRef::from_raw(de.path),
                        PgRef::from_raw(dd.path),
                    )
                };
                let (Some(pe), Some(pd)) =
                    (pe.or_else(|| left.cheapest_total_path()), pd.or_else(|| right.cheapest_total_path()))
                else {
                    continue;
                };
                let is_semi_pure = de.mode == SAGG_J_SEMI_EQUI && (fl[e] & 3) == 0 && de.nkeys > 0;
                use crate::plan::host::pg::RelationPaths;
                let lists = RelationPaths::new(joinrel);
                let sources = [pd, pe].map(|path| path.parent().map(RelationPaths::new));
                let (paths, native) =
                    crate::ile::dim_keys::dimension_paths(root_r, &lists, &sources, pe, pd, !is_semi_pure)?;
                let cp = paths
                    .iter()
                    .map(|&path| dim_load_at(root_r, sh, dd, path, cpu_op))
                    .collect::<Result<Vec<_>, _>>()?;
                let cn: Vec<_> = (0..paths.len()).map(|pos| pos >= native).collect();
                let pgp = &cp[..native];
                let base_cost = dim_load_at(root_r, sh, de, pe, cpu_op)? + dim_load_at(root_r, sh, dd, pd, cpu_op)?;
                let fit = !reached || (join_dim_rel_ok(root_r, left, sh.nd)? && join_dim_rel_ok(root_r, right, sh.nd)?);
                let pick = pick_cheaper_join_path(pgp, &cp, &cn, base_cost, fit);
                if pick < 0 {
                    continue;
                }
                if !is_semi_pure {
                    sh.dim[d].key_relid = 0;
                }
                let chosen = paths[pick as usize];
                sh.dim[d].path = chosen.as_ptr();
                sh.dim[d].rel = joinrel.as_ptr().cast();
                sh.dim[d].rels = joinrel.relids().as_ptr().cast();
                joined[e] = true;
                progress = true;
                break 'outer;
            }
        }
    }
    let mut merged = Vec::new();
    let mut n = 0usize;
    for i in 0..nd {
        if joined[i] {
            merged.push(sh.dim[i]);
        } else {
            sh.dim[n] = sh.dim[i];
            n += 1;
        }
    }
    sh.nd = n as i32;
    Ok(merged)
}
pub fn join_elem_keys_late(root_r: PgRef<'_, sys::Node>, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    if sh.elem.is_null() || sh.semi {
        return Ok(());
    }
    let erelid = (join_host::structs::relation(planner_node(&sh.elem.cast()))?[0] >> 32) as u32;
    let elem = bms_singleton(erelid)?;
    let (relation, ids) =
        unsafe { (sift_pg_base::pg::planner::live(sh.elem)?, PgSet::from_raw(crate::pg::u64_ptr(elem))) };
    let elem_raises = crate::plan::pb::join_safety::join_rel_raises_impl(
        root_r.cast().ok_or_else(|| SiftError::invariant("missing planner root"))?,
        relation,
        ids,
    )?;
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let mut non_elem = false;
        let lists = [sh.dim[i].on.cast::<PgNode>(), sh.resid.cast::<PgNode>()];
        let drels = sh.dim[i].rels.cast::<PgNode>();
        for &lst in &lists {
            if non_elem {
                break;
            }
            for ri in client::list_ptrs(lst.cast()) {
                let cl = crate::pg::node_ptr(join_host::structs::restriction(planner_node(&ri), 0)?[0]);
                let vn = join_host::variables(root, cl, 0)?[0];
                non_elem |= bms_overlap(vn, u64_p(drels))? && !bms_overlap(vn, elem)?;
            }
        }
        let nkeys = sh.dim[i].nkeys.max(0) as usize;
        let mut ek = 0u32;
        for k in 0..nkeys {
            if client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                join_host::variables(root, sh.dim[i].probe[k] as *mut PgNode, 0)?[0],
            ))
            .member(erelid as i32)
            {
                ek |= 1u32 << k;
            }
        }
        let demote =
            elem_keys_late_demote_mask(sh.dim[i].mode, sh.dim[i].lateral, elem_raises, non_elem, sh.dim[i].nkeys, ek);
        if demote == 0 {
            continue;
        }
        let mut n = 0usize;
        for k in 0..nkeys {
            if (demote & (1u32 << k)) != 0 {
                let pr = crate::plan::host::pg::ast_copy(sh.dim[i].probe[k] as *mut PgNode)?;
                let rhs_src = if !sh.dim[i].kexpr[k].is_null() {
                    sh.dim[i].kexpr[k].cast_mut()
                } else {
                    sh.dim[i].key[k].cast_mut()
                };
                let rhs = crate::plan::host::pg::ast_copy(rhs_src.cast())?;
                let tag_mode = if sh.dim[i].null_safe[k] { 2u64 } else { 0u64 };
                let mut e = join_host::complex::make_op(
                    u64::from(sh.dim[i].kopno[k]),
                    pr,
                    rhs,
                    u64::from(sh.dim[i].kcoll[k]),
                    tag_mode,
                )?;
                crate::plan::host::pg::ast_fix_ops(e)?;
                if sh.dim[i].null_safe[k] {
                    e = crate::plan::host::pg::bool_expr(2, crate::plan::host::pg::list1(e)?, -1)?;
                }
                let ri = u64_p(join_host::restrict_info(root, e)?);
                sh.resid = p_u64(list_append(u64_p(sh.resid), ri)?);
                sh.elem_resid = p_u64(list_append(u64_p(sh.elem_resid), ri)?);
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
        sh.dim[i].nkeys = n as i32;
    }
    Ok(())
}
pub fn join_demotes_lateral_fact(
    root_r: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    fact_r: PgRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    let (root, fact): (*mut PgNode, *mut PgNode) = (root_r.as_ptr().cast(), fact_r.as_ptr().cast());
    if (join_host::structs::planner(planner_node(&root))?[3] & 1) == 0 {
        return Ok(false);
    }
    let fact_tuples = f64::from_bits(join_host::structs::relation_size(planner_node(&fact))?[1]);
    let ids: Vec<u32> = base.iter().collect();
    for &o in &ids {
        let other = root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(o)).as_ptr().cast::<PgNode>();
        if other.is_null() || other == fact {
            continue;
        }
        let otup = f64::from_bits(join_host::structs::relation_size(planner_node(&other))?[1]);
        if otup <= fact_tuples * 4.0 {
            continue;
        }
        let orelid = join_host::structs::relation(planner_node(&other))?[0] >> 32;
        let entry = join_host::complex::tail::planner_entry(root_r.cast(), orelid);
        if entry.map_or(0, |r| r.rtekind().0) != 0
            || join_host::ext::rel_scannable(entry.map_or(0, |r| u64::from(r.relid())))? == 0
        {
            continue;
        }
        for &r in &ids {
            let elem = root_r.cast::<sys::PlannerInfo>().and_then(|planner| planner.rel(r)).as_ptr().cast::<PgNode>();
            if elem.is_null() || elem == other {
                continue;
            }
            let mut dummy = CSiftAggElemRte::default();
            let (Some(other_r), Some(elem_r)) =
                (unsafe { PgRef::from_raw(other.cast()) }, unsafe { PgRef::from_raw(elem.cast()) })
            else {
                continue;
            };
            if crate::plan::unnest::jsonb::unnest_rte_joined_inner(root_r, other_r, elem_r, &mut dummy)?
                || join_host::ext::series_rte(root_r, other_r, elem_r)?.is_some()
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
/// Whether a row scan can look up `d` for its rows: one table keyed by columns of the fact table may repeat them, any other one must not.
fn rows_dim_ok(root: PgRef<'_, sys::Node>, sh: &CSiftAggJoinShape, d: &CSiftAggJoinDim) -> Result<bool, SiftError> {
    if !d.on.is_null() || d.lateral {
        return Ok(false);
    }
    let mut of_fact = d.nkeys > 0 && (client::bitmap(d.rels).count() as usize) == 1;
    for k in 0..d.nkeys.max(0) as usize {
        let probe = crate::plan::bridge::ast_helpers::plain_var_impl(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(d.probe[k].cast_mut().cast())
        });
        of_fact &= d.kexpr[k].is_null()
            && !probe.is_none()
            && crate::plan::join::plan::join_role(sh, pg_var_info(crate::pg::tagged(probe).and_then(PgRef::cast))?.0)?
                == ROLE_FACT;
    }
    let unique = || crate::plan::join::plan::unique_on_keys(root, d);
    Ok(of_fact || (d.key_relid != 0 && unique()?))
}
pub fn join_rows_shape_ok(root: PgRef<'_, sys::Node>, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let dims = &sh.dim[..sh.nd.max(0) as usize];
    let modes: Vec<u32> = dims.iter().map(|d| d.mode).collect();
    let keyed: Vec<bool> = dims.iter().map(|d| rows_dim_ok(root, sh, d)).collect::<Result<_, _>>()?;
    Ok(rows_shape_ok(!sh.resid.is_null(), &modes, &keyed))
}
pub fn join_outer_covered_ok(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let mut any_td = false;
    unsafe {
        for td in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>(sh.test_dims.cast()) {
            any_td |= (*td).outer_covered;
        }
    }
    Ok(outer_covered_ok(sh.outer_covered, !sh.splits.is_null(), !sh.test_dims.is_null(), any_td))
}
fn star_only_marks(mode: u32) -> bool {
    matches!(mode, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}
fn relset_from_bms(bms: u64) -> Result<RelSet, SiftError> {
    Ok(RelSet::from_slice(&bms_members(client::bitmap(crate::pg::node_ptr(bms).cast()))))
}
fn bms_from_relset(set: &RelSet) -> Result<Option<PgRef<'_, sift_abi::PgBitmapset>>, SiftError> {
    bms_from_u32s(set.as_slice())
}
