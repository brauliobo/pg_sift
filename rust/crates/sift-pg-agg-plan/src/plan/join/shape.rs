use crate::hooks::{join_dim_rel_ok, join_dim_rel_readable};
use crate::plan::abi::join::{
    CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS,
};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    bms_copy, bms_del, bms_from_u32s, bms_is_member, bms_is_subset, bms_members, bms_num_members,
    bms_overlap, bms_singleton, bms_union, list_append, list_concat_copy, list_len,
    list_member_ptr, list_nth, p_u64, pg_call_ret, pg_copy_object, pg_cost_gucs, pg_equal,
    pg_node_tag, pg_plain_var, pg_pull_varnos, pg_var_info,
};
use crate::plan::join::push;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_planner::join::shape_cost::{
    chain_pair_eligible_packed, dim_load_cost, dim_lookup_cost, elem_keys_late_demote_mask,
    outer_covered_ok, pick_cheaper_join_path, resolve_fact_probe_atts_flat, rows_shape_ok,
};
use sift_planner::join::shape_plan::{
    BaseRelDesc, MakeDimsInput, RelSet, SHAPE_MAX_DIMS, SpecialJoinDesc, make_dims_plan,
};
const ROLE_NONE: i32 = -3;
use crate::plan::consts::{
    SAGG_J_FULL_EQUI, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI,
    SAGG_J_RIGHT_EQUI, SAGG_J_SEMI_EQUI,
};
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
    Ok(RelSet::from_slice(&bms_members(
        bms as usize as *mut PgNode,
    )?))
}
fn bms_from_relset(set: &RelSet) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    bms_from_u32s(set.as_slice())
}
pub fn join_add_dim(
    sh: &mut CSiftAggJoinShape,
    rels: *mut sift_abi::PgBitmapset,
    mode: u32,
) -> Result<bool, SiftError> {
    if (sh.nd as usize) >= SIFT_STAR_MAX_DIMS {
        return Ok(false);
    }
    for i in 0..sh.nd.max(0) as usize {
        if bms_overlap(u64_p(sh.dim[i].rels), u64_p(rels))? {
            return Ok(false);
        }
    }
    let idx = sh.nd as usize;
    let mut dim: CSiftAggJoinDim = FromZeros::new_zeroed();
    dim.rels = rels;
    dim.mode = mode;
    sh.dim[idx] = dim;
    sh.nd += 1;
    Ok(true)
}
pub unsafe extern "C" fn sift_agg_join_add_dim(
    sh: *mut CSiftAggJoinShape,
    rels: *mut sift_abi::PgBitmapset,
    mode: u32,
) -> bool {
    pg_call_ret(false, || {
        join_add_dim(unsafe { &mut *sh }, rels.cast(), mode)
    })
}
pub fn join_make_dims(
    root: *mut PgNode,
    base: *mut PgNode,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let r1 = join_host::structs::planner_relids(root)?;
    let sj_list = r1[2] as usize as *mut PgNode;
    let nsj = list_len(sj_list.cast())?;
    let mut sjs = Vec::with_capacity(nsj);
    for i in 0..nsj {
        let sj = list_nth(sj_list.cast(), i)?.cast::<c_void>();
        let s0 = join_host::structs::tail::special_join(sj.cast())?;
        let s1 = join_host::structs::tail::join_sides(sj.cast(), 0)?;
        let cb_r = join_host::structs::tail::join_sides(sj.cast(), 1)?[3];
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
        let is_func = !rel.is_null() && ((join_host::structs::relation(rel)?[0] >> 8) & 0xff) == 3;
        let lat_bms = if !rel.is_null() {
            join_host::structs::relation_subquery(rel)?[1]
        } else {
            0
        };
        let mut jt = Vec::new();
        if !rel.is_null() {
            for &m in &base_ids {
                if m != r {
                    let other = join_host::structs::planner_relation(root, u64::from(m))?[0];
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
    let fact_relid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
    let elem_relid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32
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
        let dim = bms_from_u32s(dim_ids)?.cast::<c_void>();
        let sj = list_nth(sj_list.cast(), st.sj_idx as usize)?.cast::<c_void>();
        let s0 = join_host::structs::tail::special_join(sj.cast())?;
        let outer = if dim_ids.len() == 1 {
            join_host::structs::planner_relation(root, u64::from(dim_ids[0]))?[0]
        } else {
            join_host::join_rel(root, dim.cast())?
        };
        if outer.is_null() {
            return Ok(false);
        }
        let mr = bms_members(s0[3] as usize as *mut PgNode)?;
        let inner = join_host::structs::planner_relation(root, u64::from(mr[0]))?[0];
        let inner_relids = join_host::structs::relation(inner)?[1];
        let jids =
            crate::plan::join::pg::bms_add(bms_union(u64_p(dim), inner_relids)?, s0[1] as i32)?
                as usize as *mut PgNode;
        if !join_host::join_rel(root, jids)?.is_null() {
            continue;
        }
        join_host::complex::tail::left_join_paths(root, outer, inner, sj.cast(), jids)?;
    }
    sh.nd = res.dims.len() as i32;
    sh.elem_left = res.elem_left;
    sh.elem_nest = bms_from_relset(&res.elem_nest)?.cast();
    for (i, d) in res.dims.iter().enumerate() {
        let mut jd: CSiftAggJoinDim = FromZeros::new_zeroed();
        jd.rels = bms_from_relset(&d.rels)?;
        jd.mode = d.mode;
        jd.closing = d.closing;
        jd.ojrelid = d.ojrelid;
        jd.under = bms_from_relset(&d.under)?.cast();
        sh.dim[i] = jd;
    }
    Ok(true)
}
pub fn join_one_dim(
    root: *mut PgNode,
    rels: u64,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let sj_list = join_host::structs::planner_relids(root)?[2] as usize as *mut PgNode;
    if !sh.elem.is_null() || sj_list.is_null() {
        return Ok(false);
    }
    let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
    let nsj = list_len(sj_list.cast())?;
    for i in 0..nsj {
        let s0 = join_host::structs::tail::special_join(list_nth(sj_list.cast(), i)?.cast())?;
        if bms_is_member(s0[2] as usize as *mut sift_abi::PgBitmapset, frelid)?
            || bms_is_member(s0[3] as usize as *mut sift_abi::PgBitmapset, frelid)?
        {
            return Ok(false);
        }
    }
    let dim_rels = bms_del(bms_copy(rels)?, frelid as i32)? as usize as *mut PgNode;
    join_add_dim(sh, dim_rels.cast(), SAGG_J_INNER_EQUI)
}
fn fill_probe_atts(
    sh: &CSiftAggJoinShape,
    allow_range: bool,
    atts: &mut [i16; SIFT_STAR_MAX_DIMS],
    rels: Option<&mut [*mut PgNode; SIFT_STAR_MAX_DIMS]>,
) -> Result<(), SiftError> {
    let nd = sh.nd.max(0) as usize;
    let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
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
            pg_plain_var(jd.probe[0].cast_mut().cast())?
        } else {
            ptr::null_mut::<PgNode>().cast()
        };
        modes[d] = jd.mode;
        nkeys[d] = jd.nkeys;
        fl[d] = u8::from(!jd.kexpr[0].is_null()) | (u8::from(!jd.rel.is_null()) << 1);
        if jd.nkeys == 1 && !jd.key[0].is_null() {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(jd.key[0].cast_mut().cast())?;
            kv[d] = vno;
            ka[d] = vatt;
        }
        if !p.is_null() {
            let (vno, vatt, _, _, _, _, _) = pg_var_info(p)?;
            pv[d] = vno;
            pa[d] = vatt;
            pr[d] = crate::plan::join::plan::join_role(ptr::from_ref(sh).cast_mut().cast(), p)?;
        }
        if let Some(ref mut r_out) = rels_opt {
            r_out[d] = jd.rel.cast();
        }
    }
    resolve_fact_probe_atts_flat(
        sift_planner::join::shape_cost::ResolveFactProbeAttsFlatArgs {
            fact_relid: frelid,
            modes: &modes[..nd],
            nkeys: &nkeys[..nd],
            flags: &fl[..nd],
            key0_varno: &kv[..nd],
            key0_attno: &ka[..nd],
            probe0_varno: &pv[..nd],
            probe0_attno: &pa[..nd],
            probe0_role: &pr[..nd],
            allow_range,
            atts_out: &mut atts[..nd],
        },
    );
    Ok(())
}
pub fn join_guessed_keys(
    root: *mut PgNode,
    sh: &CSiftAggJoinShape,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    let mut rels = [ptr::null_mut(); SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, true, &mut atts, Some(&mut rels))?;
    let bits = join_host::ext::lookups_guess(
        root,
        sh.fact.cast(),
        atts.as_ptr().cast_mut().cast(),
        rels.as_ptr().cast_mut().cast(),
        sh.nd as u64,
        input_rows.to_bits(),
    )?;
    Ok(f64::from_bits(bits))
}
pub fn join_skew_keys(
    root: *mut PgNode,
    sh: &CSiftAggJoinShape,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    fill_probe_atts(sh, false, &mut atts, None)?;
    let mut most = 1.0f64;
    for d in 0..sh.nd.max(0) as usize {
        if atts[d] > 0 {
            let sc = push::skew_charge(
                root,
                sh.fact.cast(),
                atts[d],
                sh.dim[d].rel.cast(),
                input_rows,
            )?;
            most = most.max(sc);
        }
    }
    Ok(most)
}
pub fn join_elem_nest_ok(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let en = u64_p(sh.elem_nest);
    let erelid = if sh.elem.is_null() {
        0
    } else {
        (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32
    };
    for d in 0..sh.nd.max(0) as usize {
        let jd = &sh.dim[d];
        if !bms_is_subset(u64_p(jd.rels), en)? {
            continue;
        }
        let mut keyed = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let mut pr = jd.probe[k].cast_mut();
            if pg_node_tag(pr.cast())? == 16 {
                let cx = join_host::structs::case_expr(pr.cast())?;
                if list_len(cx[0] as usize as *mut sift_abi::PgList)? == 1
                    && cx[1] == 0
                    && pg_node_tag(cx[2] as usize as *mut PgNode)? == 2
                    && (join_host::structs::constant(cx[2] as usize as *mut PgNode)?[0] >> 32) != 0
                {
                    pr = (join_host::structs::case_when(
                        list_nth(cx[0] as usize as *mut sift_abi::PgList, 0)?.cast(),
                        ptr::null_mut(),
                    )?[1] as usize as *mut PgNode)
                        .cast();
                }
            }
            keyed |= !jd.null_safe[k]
                && join_host::ext::node_nonstrict(pr.cast())? == 0
                && bms_is_member(
                    pg_pull_varnos(ptr::null_mut(), pr.cast())? as usize
                        as *mut sift_abi::PgBitmapset,
                    erelid,
                )?;
        }
        if !keyed || !jd.on.is_null() {
            return Ok(false);
        }
    }
    let nr = list_len(sh.resid)?;
    for i in 0..nr {
        let ri = list_nth(sh.resid, i)?.cast::<c_void>();
        let cr = join_host::structs::restriction(ri.cast(), 0)?[2];
        if bms_overlap(cr, en)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn join_dim_lookup_cost(
    root: *mut PgNode,
    sh: &CSiftAggJoinShape,
    input_rel: *mut PgNode,
    d: usize,
) -> Result<(f64, f64), SiftError> {
    let jd = &sh.dim[d];
    let gucs = pg_cost_gucs()?;
    let startup = f64::from_bits(join_host::ext::dim_cost(
        root,
        jd.path.cast(),
        sh.fact.cast(),
    )?);
    let fact_rows = f64::from_bits(join_host::structs::relation_size(sh.fact.cast())?[0]);
    let in_rows = f64::from_bits(join_host::structs::relation_size(input_rel)?[0]);
    let path_rows = f64::from_bits(join_host::structs::tail::path_costs(jd.path.cast())?[0]);
    let elem_tuples = if !sh.elem.is_null() {
        f64::from_bits(join_host::structs::relation_size(sh.elem.cast())?[1])
    } else {
        1.0
    };
    let (mut most, mut sel) = (fact_rows, 1.0f64);
    if jd.nkeys > 0 {
        let (mut conds, mut inner) = (0u64, true);
        for i in 0..shape_nmain(sh) {
            let di = &sh.dim[i];
            let is_in = di.mode == SAGG_J_INNER_EQUI && !di.lateral;
            let pr = f64::from_bits(join_host::structs::tail::path_costs(di.path.cast())?[0]);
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
        sel = f64::from_bits(join_host::clauselist_selectivity(
            root,
            conds as usize as *mut PgNode,
        )?);
    }
    let (mut on_pt, mut resid_pt) = (0.0f64, 0.0f64);
    if !jd.on.is_null() || !sh.resid.is_null() || !sh.splits.is_null() {
        on_pt = f64::from_bits(join_host::complex::tail::qual_cost(root, jd.on.cast(), 0)?.1);
        resid_pt = f64::from_bits(join_host::complex::tail::qual_cost(root, sh.resid.cast(), 0)?.1);
    }
    let total = dim_lookup_cost(sift_planner::join::shape_cost::DimLookupCostArgs {
        mode: jd.mode,
        nkeys: jd.nkeys,
        has_on: !jd.on.is_null(),
        has_resid_or_splits: !sh.resid.is_null() || !sh.splits.is_null(),
        only_marks: star_only_marks(jd.mode),
        has_elem: !sh.elem.is_null(),
        semi: sh.semi,
        elem_tuples,
        input_rows: in_rows,
        fact_rows,
        path_rows,
        most_pairs: most,
        cond_selectivity: sel,
        dim_read_cost: startup,
        on_per_tuple: on_pt,
        resid_per_tuple: resid_pt,
        cpu_tuple_cost: gucs.cpu_tuple_cost,
        cpu_operator_cost: gucs.cpu_operator_cost,
    });
    Ok((total, startup))
}
pub fn join_lookup_cost(
    root: *mut PgNode,
    sh: &CSiftAggJoinShape,
    input_rel: *mut PgNode,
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
    root: *mut PgNode,
    sh: &CSiftAggJoinShape,
    d: &CSiftAggJoinDim,
    path: *mut PgNode,
    rows: bool,
    cpu_op: f64,
) -> Result<f64, SiftError> {
    let fact_rows = f64::from_bits(join_host::structs::relation_size(sh.fact.cast())?[0]);
    let p1 = join_host::structs::tail::path_costs(path)?;
    let read_cost = if rows {
        f64::from_bits(p1[2])
    } else {
        f64::from_bits(join_host::ext::read_cost(root, path, sh.fact.cast())?)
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
pub fn join_chain_dims(
    root: *mut PgNode,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<(), SiftError> {
    let nd = sh.nd.max(0) as usize;
    let cpu_op = pg_cost_gucs()?.cpu_operator_cost;
    let mut joined = [false; SIFT_STAR_MAX_DIMS];
    let mut has_raising = false;
    for r in 0..nd {
        if has_raising {
            break;
        }
        has_raising = join_host::ext::tail::join_dim_quals_raise(root, sh.dim[r].rels.cast())? != 0;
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
            if d.nkeys == 0 && bms_num_members(d.rels)? == 1 {
                let id = bms_members((d.rels).cast())?[0];
                let r = join_host::structs::planner_relation(root, u64::from(id))?[0];
                unp = join_host::join_clause(root, r, sh.fact.cast())? != 0
                    || (!sh.elem.is_null()
                        && join_host::join_clause(root, r, sh.elem.cast())? != 0);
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
                    sift_planner::join::shape_cost::ChainPairEligiblePackedArgs {
                        e_mode: de.mode,
                        e_nkeys: de.nkeys,
                        e_flags: fl[e],
                        d_mode: dd.mode,
                        d_nkeys: dd.nkeys,
                        d_flags: fl[d],
                        has_raising,
                        split_semi: sh.split_semi,
                    },
                ) {
                    continue;
                }
                let (mut reached, mut ok) = (true, true);
                for i in 0..de.nkeys.max(0) as usize {
                    if !ok {
                        break;
                    }
                    let v = pg_plain_var(de.probe[i].cast_mut().cast())?;
                    let in_d = !v.is_null() && bms_is_member(dd.rels, pg_var_info(v)?.0)?;
                    reached &= in_d;
                    let mut found = in_d;
                    for k in 0..dd.nkeys.max(0) as usize {
                        if found {
                            break;
                        }
                        found =
                            pg_equal(de.probe[i].cast_mut().cast(), dd.probe[k].cast_mut().cast())?;
                    }
                    ok &= found;
                }
                if !ok {
                    continue;
                }
                let rel = join_host::join_rel(
                    root,
                    bms_union(u64_p(de.rels), u64_p(dd.rels))? as usize as *mut PgNode,
                )?;
                if rel.is_null()
                    || join_host::structs::relation_subquery(rel)?[1] != 0
                    || !join_dim_rel_readable(u64_p(root), u64_p(rel))?
                {
                    continue;
                }
                let pe = if !de.path.is_null() {
                    de.path
                } else {
                    (join_host::structs::relation_paths(de.rel.cast())?[2] as usize as *mut PgNode)
                        .cast()
                };
                let pd = if !dd.path.is_null() {
                    dd.path
                } else {
                    (join_host::structs::relation_paths(dd.rel.cast())?[2] as usize as *mut PgNode)
                        .cast()
                };
                let rel_pl = join_host::structs::relation_paths(rel)?[0] as usize as *mut PgNode;
                let npl = list_len(rel_pl.cast())?;
                let mut pgp = Vec::with_capacity(npl);
                for i in 0..npl {
                    let p = list_nth(rel_pl.cast(), i)?.cast::<c_void>();
                    if join_host::complex::tail::path_info(p.cast())?[3] == 0 {
                        pgp.push(dim_load_at(root, sh, dd, p.cast(), rows, cpu_op)?);
                    }
                }
                let is_semi_pure = de.mode == SAGG_J_SEMI_EQUI && (fl[e] & 3) == 0 && de.nkeys > 0;
                let cands = join_host::ext::dim_join_paths(
                    root,
                    rel,
                    pe.cast(),
                    pd.cast(),
                    u64::from(!is_semi_pure),
                )?;
                let nc = list_len(cands.cast())?;
                let mut cp = Vec::with_capacity(nc);
                let mut cn = Vec::with_capacity(nc);
                for i in 0..nc {
                    let p = list_nth(cands.cast(), i)?.cast::<c_void>();
                    cp.push(dim_load_at(root, sh, dd, p.cast(), rows, cpu_op)?);
                    let is_nest = (join_host::complex::tail::path_info(p.cast())?[0] & 0xff) == 2;
                    cn.push(is_nest && !list_member_ptr(rel_pl.cast(), p.cast())?);
                }
                let base_cost = dim_load_at(root, sh, de, pe.cast(), rows, cpu_op)?
                    + dim_load_at(root, sh, dd, pd.cast(), rows, cpu_op)?;
                let fit = !reached
                    || (join_dim_rel_ok(u64_p(root), u64_p(de.rel), sh.nd)?
                        && join_dim_rel_ok(u64_p(root), u64_p(dd.rel), sh.nd)?);
                let pick = pick_cheaper_join_path(&pgp, &cp, &cn, base_cost, fit);
                if pick < 0 {
                    continue;
                }
                if !is_semi_pure {
                    sh.dim[d].key_relid = 0;
                }
                let chosen = list_nth(cands.cast(), pick as usize)?.cast::<c_void>();
                let parent =
                    join_host::complex::tail::path_info(chosen.cast())?[2] as usize as *mut PgNode;
                sh.dim[d].path = chosen.cast();
                sh.dim[d].rel = parent.cast();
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
    sh.nd = n as i32;
    Ok(())
}
pub fn join_elem_keys_late(root: *mut PgNode, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    if sh.elem.is_null() || sh.semi {
        return Ok(());
    }
    let erelid = (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32;
    let elem = bms_singleton(erelid)?;
    let elem_raises = join_host::ext::tail::join_rel_raises(root, sh.elem.cast(), elem)? != 0;
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let mut non_elem = false;
        let lists = [sh.dim[i].on.cast::<c_void>(), sh.resid.cast::<c_void>()];
        let drels = sh.dim[i].rels.cast::<c_void>();
        for &lst in &lists {
            if non_elem {
                break;
            }
            let nl = list_len((lst).cast())?;
            for j in 0..nl {
                let ri = list_nth((lst).cast(), j)?.cast::<c_void>();
                let cl = join_host::structs::restriction(ri.cast(), 0)?[0] as usize as *mut PgNode;
                let vn = pg_pull_varnos(root, cl)?;
                non_elem |= bms_overlap(vn, u64_p(drels))? && !bms_overlap(vn, elem)?;
            }
        }
        let nkeys = sh.dim[i].nkeys.max(0) as usize;
        let mut ek = 0u32;
        for k in 0..nkeys {
            if bms_is_member(
                pg_pull_varnos(root, sh.dim[i].probe[k].cast_mut().cast())? as usize
                    as *mut sift_abi::PgBitmapset,
                erelid,
            )? {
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
                let pr =
                    pg_copy_object(sh.dim[i].probe[k].cast_mut().cast())? as usize as *mut PgNode;
                let rhs_src = if !sh.dim[i].kexpr[k].is_null() {
                    sh.dim[i].kexpr[k].cast_mut()
                } else {
                    sh.dim[i].key[k].cast_mut()
                };
                let rhs = pg_copy_object(rhs_src.cast())? as usize as *mut PgNode;
                let tag_mode = if sh.dim[i].null_safe[k] { 2u64 } else { 0u64 };
                let mut e = join_host::complex::make_op(
                    u64::from(sh.dim[i].kopno[k]),
                    pr,
                    rhs,
                    u64::from(sh.dim[i].kcoll[k]),
                    tag_mode,
                )?;
                join_host::fix_ops(e)?;
                if sh.dim[i].null_safe[k] {
                    e = join_host::make_not(e)?;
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
    root: *mut PgNode,
    base: *mut PgNode,
    fact: *mut PgNode,
) -> Result<bool, SiftError> {
    if (join_host::structs::planner(root)?[3] & 1) == 0 {
        return Ok(false);
    }
    let fact_tuples = f64::from_bits(join_host::structs::relation_size(fact)?[1]);
    let ids = bms_members(base)?;
    for &o in &ids {
        let other = join_host::structs::planner_relation(root, u64::from(o))?[0];
        if other.is_null() || other == fact {
            continue;
        }
        let otup = f64::from_bits(join_host::structs::relation_size(other)?[1]);
        if otup <= fact_tuples * 4.0 {
            continue;
        }
        let orelid = join_host::structs::relation(other)?[0] >> 32;
        let rte0 = join_host::complex::tail::planner_rte_info(root, orelid)?;
        if (rte0.0 & 0xff) != 0 || join_host::ext::rel_scannable(rte0.1)? == 0 {
            continue;
        }
        for &r in &ids {
            let elem = join_host::structs::planner_relation(root, u64::from(r))?[0];
            if elem.is_null() || elem == other {
                continue;
            }
            let mut dummy = CSiftAggElemRte::default();
            let mut fn_ptr = 0u64;
            if join_host::ext::unnest_rte_joined(root, other, elem, (&raw mut dummy).cast())? != 0
                || join_host::ext::series_rte(root, other, elem, (&raw mut fn_ptr).cast())? != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn join_rows_shape_ok(root: *mut PgNode, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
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
            && crate::plan::join::plan::unique_on_keys(root, ptr::from_ref(d).cast_mut().cast())?;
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
    let ntd = list_len(sh.test_dims)?;
    for i in 0..ntd {
        let td = list_nth(sh.test_dims, i)?.cast::<c_void>();
        any_td |= unsafe { (&*td.cast::<CSiftAggExistsTestDim>()).outer_covered };
    }
    Ok(outer_covered_ok(
        sh.outer_covered,
        !sh.splits.is_null(),
        !sh.test_dims.is_null(),
        any_td,
    ))
}
