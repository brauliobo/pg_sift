//! Pure-Rust logic for `src/agg/join/raise_order.c`:
//! verifying raise-ordering safety for join keys, ON clauses, residual quals,
//! fact quals, lateral drops, derived expressions, and piped plans.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::EMPTY_ALL;
use crate::agg_join::host::EMPTY_FIRST;
use crate::agg_join::host::EMPTY_NONE;
use crate::agg_join::host::EMPTY_UNKNOWN;
use crate::agg_join::host::JM_INNER_EQUI;
use crate::agg_join::host::JM_LEFT_EQUI;
use crate::agg_join::host::JM_RANGE_LEFT;
use crate::agg_join::host::JM_RANGE_SMALL;
use crate::agg_join::host::JM_SEMI_EQUI;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_ALT_SUBPLAN;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::RelSet;
use crate::agg_join::host::star_emptied_by_dim;
use crate::agg_join::host::star_filters;
use crate::agg_join::host::star_keeps_fact;
use crate::agg_join::host::star_preserves_dim;
use crate::agg_join::host::star_preserves_only_dim;
use crate::agg_join::raise_order_cut::RO_EXT_DIM_GUARD_META;
use crate::agg_join::raise_order_cut::RO_EXT_ELEM_FN_RAISES;
use crate::agg_join::raise_order_cut::RO_EXT_FACT_PROBED_COMMIT;
use crate::agg_join::raise_order_cut::RO_EXT_FACT_PROBED_META;
use crate::agg_join::raise_order_cut::RO_EXT_FINAL_META;
use crate::agg_join::raise_order_cut::RO_EXT_PIPED_META;
use crate::agg_join::raise_order_cut::RO_EXT_POST_DERIVE_META;
use crate::agg_join::raise_order_cut::RO_EXT_PROBE_META;
use crate::agg_join::raise_order_cut::RO_EXT_UNORDERED_EQ_OK;
use crate::agg_join::raise_order_cut::cut_param_rels_match;
use crate::agg_join::raise_order_cut::index_comparison;
use crate::agg_join::raise_order_cut::out_param_rels;
use crate::agg_join::raise_order_cut::star_filter_covers_cut;
use crate::agg_join::raise_order_cut::unparam_cut_safe;

fn join_key_equality<H: JoinHost>(h: &H, ri: u64) -> Result<bool, H::Error> {
    let fl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[1];
    Ok((fl & 1) != 0 && ((fl >> 1) & 1) != 0)
}

fn unordered_join_eq_safe<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    cut: &RelSet,
    dim_idx: i32,
    ri: u64,
) -> Result<bool, H::Error> {
    if !join_key_equality(h, ri)? {
        return Ok(false);
    }
    let clause = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    if h.node_tag(clause)? != NTAG_OPEXPR {
        return Ok(false);
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
    if (oi[1] & 0xffff_ffff) != 2 {
        return Ok(false);
    }
    let hdr = h.shape_hdr(sh)?;
    if hdr.nd != 1
        || hdr.elem_ptr != 0
        || hdr.splits_list != 0
        || hdr.test_dims_list != 0
        || cut.contains(hdr.fact_relid)
    {
        return Ok(false);
    }
    let jd = h.shape_dim(sh, 0)?;
    let fact_bri = h.pg(AggJoinOp::RelInfo as u32, hdr.fact_ptr, 0, 0)?[2];
    let cond_ok = if dim_idx < 0 {
        jd.on_list == 0 && h.list_len(hdr.resid_list)? == 1 && jd.mode == JM_INNER_EQUI
    } else {
        hdr.resid_list == 0 && h.list_len(jd.on_list)? == 1
    };
    if jd.nkeys != 0
        || star_filters(jd.mode)
        || !cond_ok
        || h.ext(RO_EXT_UNORDERED_EQ_OK, root, ri, 0, &[clause], &[], &mut [])?[0] == 0
        || h.pg(AggJoinOp::RinfosRaise as u32, root, fact_bri, 0)?[0] != 0
        || post_join_may_raise(h, plan, root)?
        || h.pg(
            AggJoinOp::EmptyReads as u32,
            root,
            out,
            hdr.fact_relid as i32,
        )?[0] as u32
            == EMPTY_UNKNOWN
        || h.pg(AggJoinOp::DimQualsRaise as u32, root, jd.rels_bms, 0)?[0] != 0
        || h.pg(AggJoinOp::DimNonEmpty as u32, root, jd.rels_bms, 0)?[0] == 0
    {
        return Ok(false);
    }
    let a = oi[2];
    let b = oi[3];
    let av = h.pull_varnos(root, a)?;
    let bv = h.pull_varnos(root, b)?;
    let fact_rels = RelSet::singleton(hdr.fact_relid);
    let jd_rels = h.bms_read(jd.rels_bms)?;
    let dim_arg = if av.is_subset(&fact_rels) && bv.is_subset(&jd_rels) {
        b
    } else if bv.is_subset(&fact_rels) && av.is_subset(&jd_rels) {
        a
    } else {
        return Ok(false);
    };
    Ok(
        h.pg(AggJoinOp::ExprRaises as u32, root, dim_arg, 0)?[0] == 0
            && h.ext(
                RO_EXT_UNORDERED_EQ_OK,
                root,
                dim_arg,
                1,
                &[jd.rels_bms],
                &[],
                &mut [],
            )?[0]
                != 0,
    )
}

#[allow(clippy::too_many_arguments)]
fn raising_unordered<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    cut: &RelSet,
    param_rels: &RelSet,
    dim_idx: i32,
    conds_list: u64,
) -> Result<bool, H::Error> {
    let mut raises = false;
    for ri in h.list_ptrs(conds_list)? {
        let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        if h.pg(AggJoinOp::QualRaises as u32, root, cl, 0)?[0] != 0
            && (index_comparison(h, root, param_rels, cl)?
                || (join_key_equality(h, ri)?
                    && !unordered_join_eq_safe(h, plan, root, out, sh, cut, dim_idx, ri)?))
        {
            raises = true;
        }
    }
    Ok(raises)
}

fn drops_beside(dim_modes: &[u32], dim_rels: &[RelSet], reads: &RelSet) -> bool {
    for (mode, dr) in dim_modes.iter().zip(dim_rels.iter()) {
        if !star_keeps_fact(*mode) && !star_preserves_dim(*mode) && !dr.overlaps(reads) {
            return true;
        }
    }
    false
}

fn post_lateral_rels<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    dim_rels: &[RelSet],
) -> Result<RelSet, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let nest_bms = h.ext(RO_EXT_FINAL_META, sh, 0, 0, &[], &[], &mut [])?[0];
    let mut after = h.bms_read(nest_bms)?;
    after.insert(hdr.elem_relid);
    if hdr.semi {
        for dr in &dim_rels[hdr.nmain..hdr.nd] {
            after.union_with(dr);
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (d, dr) in dim_rels.iter().enumerate().take(hdr.nd) {
            let jd = h.shape_dim(sh, d)?;
            let mut dep = dr.overlaps(&after)
                || (star_preserves_dim(jd.mode)
                    && h.bms_read(jd.under_bms)?.contains(hdr.elem_relid));
            if !dep && (jd.lateral || (jd.mode != JM_INNER_EQUI && jd.mode != JM_RANGE_SMALL)) {
                for k in 0..jd.nkeys {
                    if dep {
                        break;
                    }
                    let probe = h.shape_dim_key(sh, d, k)?.probe;
                    dep = h.pull_varnos(root, probe)?.overlaps(&after);
                }
                for ri in h.list_ptrs(jd.on_list)? {
                    let cl = h.bms_read(h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2])?;
                    dep |= cl.overlaps(&after);
                }
            }
            if dep && !dr.is_subset(&after) {
                after.union_with(dr);
                if jd.ojrelid != 0 {
                    after.insert(jd.ojrelid);
                }
                changed = true;
            }
        }
    }
    Ok(after)
}

fn lateral_drops_raising<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    pquals: u64,
    dim_rels: &[RelSet],
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    if hdr.elem_ptr == 0 || (hdr.semi && hdr.sub_qual != 0) || hdr.elem_left {
        return Ok(false);
    }
    let after = post_lateral_rels(h, root, sh, dim_rels)?;
    let mut raises = false;
    for ri in h.list_ptrs(hdr.resid_list)? {
        let r = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?;
        if !h.bms_read(r[2])?.overlaps(&after)
            && h.pg(AggJoinOp::QualRaises as u32, root, r[0], 0)?[0] != 0
        {
            raises = true;
        }
    }
    for (d, dr) in dim_rels.iter().enumerate().take(hdr.nd) {
        if raises {
            break;
        }
        if dr.overlaps(&after) {
            continue;
        }
        let jd = h.shape_dim(sh, d)?;
        for ri in h.list_ptrs(jd.on_list)? {
            let r = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?;
            if !h.bms_read(r[2])?.overlaps(&after)
                && h.pg(AggJoinOp::QualRaises as u32, root, r[0], 0)?[0] != 0
            {
                raises = true;
            }
        }
        for k in 0..jd.nkeys {
            if raises {
                break;
            }
            let probe = h.shape_dim_key(sh, d, k)?.probe;
            if h.ext(RO_EXT_FINAL_META, root, probe, 1, &[pquals], &[], &mut [])?[0] != 0
                && !h.pull_varnos(root, probe)?.overlaps(&after)
            {
                raises = true;
            }
        }
    }
    Ok(raises)
}

fn raising_reordered<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    pquals: u64,
    dim_modes: &[u32],
    dim_rels: &[RelSet],
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let mut raises = lateral_drops_raising(h, root, sh, pquals, dim_rels)?;
    let mut raising_cnt = 0;
    for ri in h.list_ptrs(hdr.resid_list)? {
        let r = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?;
        if h.pg(AggJoinOp::QualRaises as u32, root, r[0], 0)?[0] != 0
            && drops_beside(dim_modes, dim_rels, &h.bms_read(r[2])?)
        {
            raises = true;
        }
    }
    for (d, dr) in dim_rels.iter().enumerate().take(hdr.nd) {
        if h.pg(AggJoinOp::DimRaises as u32, root, sh, d as i32)?[0] != 0 {
            raising_cnt += 1;
            if raising_cnt > 1 || drops_beside(dim_modes, dim_rels, dr) {
                raises = true;
            }
        }
    }
    Ok(raises)
}

fn alternative_subplan<H: JoinHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.node_tag(n)? == NTAG_ALT_SUBPLAN {
        return Ok(true);
    }
    let ch = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
    for c in h.list_ptrs(ch)? {
        if alternative_subplan(h, c)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_uncovered_emptying_dim<H: JoinHost>(
    h: &H,
    root: u64,
    plan: u64,
    sh: u64,
    sf_rels: &RelSet,
) -> Result<bool, H::Error> {
    let nmain = h.ext(RO_EXT_FACT_PROBED_META, plan, sh, 2, &[], &[], &mut [])?[0] as usize;
    for d in 0..nmain {
        let mode = h.ext(
            RO_EXT_FACT_PROBED_META,
            plan,
            sh,
            3 + d as i32,
            &[],
            &[],
            &mut [],
        )?[0] as u32;
        if star_emptied_by_dim(mode)
            && !h.bms_read(h.shape_dim(sh, d)?.rels_bms)?.overlaps(sf_rels)
            && h.ext(
                RO_EXT_FACT_PROBED_META,
                root,
                sh,
                -(d as i32) - 1,
                &[],
                &[],
                &mut [],
            )?[0]
                == 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn element_function_may_raise<H: JoinHost>(h: &H, root: u64, sh: u64) -> Result<bool, H::Error> {
    Ok(h.ext(RO_EXT_ELEM_FN_RAISES, root, sh, 0, &[], &[], &mut [])?[0] != 0)
}

fn fact_probed_raises<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    cut: &RelSet,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let d_last = (hdr.eff_nmain() as i32) - 1;
    let fm = h.ext(RO_EXT_FACT_PROBED_META, plan, sh, 0, &[], &[], &mut [])?;
    let flags = fm[0];
    let nontest = (flags & 1) != 0;
    let tests = ((flags >> 1) & 1) != 0;
    let guarded = ((flags >> 2) & 1) != 0;
    let early_fail = ((flags >> 3) & 1) != 0;
    let ops_raise_rows = ((flags >> 4) & 1) != 0;
    let indexqual_ok = ((flags >> 5) & 1) != 0;
    let dim_null_skip_ok = ((flags >> 6) & 1) != 0;
    let elem_rels_bms = fm[1];

    if early_fail {
        return Ok(true);
    }
    let _ = h.ext(RO_EXT_FACT_PROBED_COMMIT, plan, 0, 0, &[], &[], &mut [])?;
    if hdr.preserved_exists {
        let r = h.ext(
            RO_EXT_FACT_PROBED_META,
            plan,
            sh,
            1,
            &[if nontest || tests { 1 } else { 0 }],
            &[],
            &mut [],
        )?;
        return Ok(r[0] != 0);
    }
    let elem_pres_raises = if hdr.elem_ptr != 0 && d_last >= 0 {
        let mode = h.shape_dim(sh, d_last as usize)?.mode;
        if star_preserves_only_dim(mode) {
            let elem_bri = h.pg(AggJoinOp::RelInfo as u32, hdr.elem_ptr, 0, 0)?[2];
            h.pg(AggJoinOp::RinfosRaise as u32, root, elem_bri, 0)?[0] != 0
                || (d_last == 0 && element_function_may_raise(h, root, sh)?)
        } else {
            false
        }
    } else {
        false
    };
    if !nontest && !tests && !elem_pres_raises {
        let _ = h.ext(
            RO_EXT_FACT_PROBED_COMMIT,
            plan,
            0,
            1,
            &[0, EMPTY_NONE as u64, 0, 0],
            &[],
            &mut [],
        )?;
        return Ok(false);
    }
    if !dim_null_skip_ok {
        return Ok(true);
    }
    let er = h.ext(
        RO_EXT_FACT_PROBED_META,
        root,
        out,
        100,
        &[hdr.fact_relid as u64, elem_rels_bms],
        &[],
        &mut [],
    )?;
    let mut reads = er[0] as u32;
    let mut none_rels_bms = er[1];
    let mut quals_first = false;

    if cut.contains(hdr.fact_relid) {
        if !guarded
            && ops_raise_rows
            && (!nontest || indexqual_ok)
            && let Some(sf_rels) = star_filter_covers_cut(h, plan, sh)?
            && cut_param_rels_match(h, root, out, sh, &sf_rels)?
            && (reads == EMPTY_NONE
                || reads == EMPTY_ALL
                || !has_uncovered_emptying_dim(h, root, plan, sh, &sf_rels)?)
        {
            let eff_reads = if reads == EMPTY_NONE
                || !has_uncovered_emptying_dim(h, root, plan, sh, &sf_rels)?
            {
                EMPTY_NONE
            } else {
                EMPTY_ALL
            };
            let _ = h.ext(
                RO_EXT_FACT_PROBED_COMMIT,
                plan,
                0,
                2,
                &[eff_reads as u64],
                &[],
                &mut [],
            )?;
            return Ok(false);
        }
        let Some((r2, nr2)) = unparam_cut_safe(h, root, out, hdr.fact_relid, elem_rels_bms)? else {
            return Ok(true);
        };
        reads = r2;
        none_rels_bms = nr2;
        quals_first = true;
    }

    let dm = h.ext(
        RO_EXT_FACT_PROBED_META,
        root,
        sh,
        101,
        &[none_rels_bms, hdr.fact_ptr, reads as u64],
        &[],
        &mut [],
    )?;
    let dim_none_ok = dm[0] != 0;
    let dim_none = dm[1];
    let first_quals = dm[2];
    if reads == EMPTY_UNKNOWN
        || !dim_none_ok
        || (reads == EMPTY_FIRST && alternative_subplan(h, first_quals)?)
    {
        return Ok(true);
    }
    let _ = h.ext(
        RO_EXT_FACT_PROBED_COMMIT,
        plan,
        first_quals,
        3,
        &[
            if quals_first { 1 } else { 0 },
            reads as u64,
            dim_none,
            hdr.fact_ptr,
        ],
        &[],
        &mut [],
    )?;
    Ok(false)
}

pub(crate) fn fact_empty_reads<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    cut_bms: u64,
    fact_ptr: u64,
    sh: u64,
) -> Result<(u32, u64, bool), H::Error> {
    let fact_info = h.pg(AggJoinOp::RelInfo as u32, fact_ptr, 0, 0)?;
    let fact_bri = fact_info[2];
    let fact_relid = h.bms_read(fact_info[1])?.first_member().unwrap_or(0);
    if h.pg(AggJoinOp::RinfosRaise as u32, root, fact_bri, 0)?[0] == 0 {
        return Ok((EMPTY_NONE, 0, false));
    }
    let cut = h.bms_read(cut_bms)?;
    if cut.contains(fact_relid) {
        let guarded = h.ext(
            RO_EXT_FACT_PROBED_META,
            root,
            fact_ptr,
            102,
            &[],
            &[],
            &mut [],
        )?[0]
            != 0;
        if !guarded && sh != 0 {
            let nd = h.shape_hdr(sh)?.nd;
            let mut sf_rels = RelSet::empty();
            for d in 0..nd {
                let jd = h.shape_dim(sh, d)?;
                if jd.mode == JM_INNER_EQUI || jd.mode == JM_SEMI_EQUI {
                    sf_rels.union_with(&h.bms_read(jd.rels_bms)?);
                }
            }
            if !sf_rels.is_empty() && cut_param_rels_match(h, root, out, sh, &sf_rels)? {
                return Ok((EMPTY_NONE, 0, true));
            }
        }
        let Some((reads, nr_bms)) = unparam_cut_safe(h, root, out, fact_relid, 0)? else {
            return Ok((EMPTY_UNKNOWN, 0, false));
        };
        let eff = first_reads_or_unknown(h, root, fact_ptr, reads)?;
        return Ok((eff, nr_bms, false));
    }
    let er = h.ext(
        RO_EXT_FACT_PROBED_META,
        root,
        out,
        100,
        &[fact_relid as u64, 0],
        &[],
        &mut [],
    )?;
    let eff = first_reads_or_unknown(h, root, fact_ptr, er[0] as u32)?;
    Ok((eff, er[1], false))
}

fn first_reads_or_unknown<H: JoinHost>(
    h: &H,
    root: u64,
    fact_ptr: u64,
    reads: u32,
) -> Result<u32, H::Error> {
    if reads == EMPTY_FIRST {
        let fq = h.ext(
            RO_EXT_FACT_PROBED_META,
            root,
            fact_ptr,
            103,
            &[],
            &[],
            &mut [],
        )?[0];
        if alternative_subplan(h, fq)? {
            return Ok(EMPTY_UNKNOWN);
        }
    }
    Ok(reads)
}

fn dim_quals_raise_unsafe<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    d: usize,
) -> Result<bool, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    if h.pg(AggJoinOp::DimQualsRaise as u32, root, jd.rels_bms, 0)?[0] == 0 {
        return Ok(false);
    }
    let rels = h.bms_read(jd.rels_bms)?;
    if rels.is_singleton() {
        return Ok(h.ext(RO_EXT_DIM_GUARD_META, plan, sh, d as i32, &[], &[], &mut [])?[0] == 0);
    }
    if h.ext(
        RO_EXT_DIM_GUARD_META,
        root,
        jd.rels_bms,
        -1,
        &[],
        &[],
        &mut [],
    )?[0]
        != 0
    {
        return Ok(true);
    }
    for r in rels.members() {
        let rel = h.pg(AggJoinOp::RootRel as u32, root, 0, r as i32)?[0];
        if rel == 0 {
            continue;
        }
        let check = h.ext(
            RO_EXT_DIM_GUARD_META,
            root,
            out,
            -2,
            &[rel, jd.rels_bms, jd.path_ptr, r as u64],
            &[],
            &mut [],
        )?;
        if check[0] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn dim_key_raises<H: JoinHost>(h: &H, root: u64, sh: u64) -> Result<bool, H::Error> {
    let nd = h.shape_hdr(sh)?.nd;
    for d in 0..nd {
        let jd = h.shape_dim(sh, d)?;
        if crate::agg_join::host::star_period(jd.mode) {
            continue;
        }
        for k in 0..jd.nkeys {
            let kx = h.shape_dim_key(sh, d, k)?.kexpr;
            if kx != 0 && h.ext(RO_EXT_FINAL_META, root, kx, 2, &[], &[], &mut [])?[0] != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn probe_raises_unsafe<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    cut: &RelSet,
    pquals: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let mut key_raises = 0;
    let mut raise_dim: i32 = -1;
    let mut has_other = false;
    let mut filter_raises = h.pg(AggJoinOp::RinfosRaise as u32, root, hdr.resid_list, 0)?[0] != 0;

    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        filter_raises |= h.pg(AggJoinOp::RinfosRaise as u32, root, jd.on_list, 0)?[0] != 0;
        for k in 0..jd.nkeys {
            let dk = h.shape_dim_key(sh, d, k)?;
            if h.ext(
                RO_EXT_FINAL_META,
                root,
                dk.probe,
                1,
                &[pquals],
                &[],
                &mut [],
            )?[0]
                != 0
            {
                key_raises += 1;
                raise_dim = d as i32;
                has_other = hdr.nd > 1
                    || jd.nkeys > 1
                    || jd.on_list != 0
                    || hdr.resid_list != 0
                    || dk.null_safe;
            }
        }
    }
    let pm = h.ext(RO_EXT_PROBE_META, plan, sh, 0, &[], &[], &mut [])?;
    let has_pseudo = (pm[0] & 1) != 0;
    let fact_bri_raises = ((pm[0] >> 1) & 1) != 0;
    let lat_arm_safe = ((pm[0] >> 2) & 1) != 0;
    let elem_rels_bms = pm[1];

    if has_pseudo
        && (key_raises > 0
            || filter_raises
            || post_join_may_raise(h, plan, root)?
            || fact_bri_raises)
    {
        return Ok(true);
    }
    if key_raises == 0 && !filter_raises {
        return Ok(false);
    }
    if key_raises == 0 {
        let pe = h.ext(
            RO_EXT_PROBE_META,
            root,
            out,
            1,
            &[hdr.fact_relid as u64, elem_rels_bms, 0],
            &[],
            &mut [],
        )?[0] as u32;
        return Ok(fact_bri_raises
            || (post_join_may_raise(h, plan, root)? && !lat_arm_safe)
            || cut.contains(hdr.fact_relid)
            || pe == EMPTY_UNKNOWN);
    }
    let key_first_ok = if has_other {
        let dr = h.shape_dim(sh, raise_dim as usize)?.rels_bms;
        h.ext(
            RO_EXT_PROBE_META,
            root,
            out,
            2,
            &[hdr.fact_relid as u64, dr],
            &[],
            &mut [],
        )?[0]
            != 0
    } else {
        true
    };
    let pe = h.ext(
        RO_EXT_PROBE_META,
        root,
        out,
        1,
        &[hdr.fact_relid as u64, elem_rels_bms, 1],
        &[],
        &mut [],
    )?[0] as u32;
    Ok(key_raises > 1
        || (has_other && !key_first_ok)
        || filter_raises
        || fact_bri_raises
        || post_join_may_raise(h, plan, root)?
        || cut.contains(hdr.fact_relid)
        || pe == EMPTY_UNKNOWN)
}

fn post_join_may_raise<H: JoinHost>(h: &H, plan: u64, root: u64) -> Result<bool, H::Error> {
    Ok(h.ext(RO_EXT_POST_DERIVE_META, plan, root, 0, &[], &[], &mut [])?[0] != 0)
}

fn piped_derive_order_unsafe<H: JoinHost>(
    h: &H,
    plan: u64,
    sh: u64,
    pquals: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let pm = h.ext(RO_EXT_PIPED_META, plan, sh, 0, &[pquals], &[], &mut [])?;
    let piped = (pm[0] & 1) != 0;
    let gen_raises = ((pm[0] >> 1) & 1) != 0;
    let jexpr_raises = ((pm[0] >> 2) & 1) != 0;
    let resid_raises = ((pm[0] >> 3) & 1) != 0;
    let pre_derive_raises = ((pm[0] >> 4) & 1) != 0;
    let piped_keeps_fact = ((pm[0] >> 5) & 1) != 0;
    if !piped {
        return Ok(false);
    }
    if gen_raises && jexpr_raises {
        return Ok(true);
    }
    for d in 0..hdr.nd {
        let dm = h.ext(RO_EXT_PIPED_META, plan, sh, 1 + d as i32, &[], &[], &mut [])?;
        let xmode = dm[0] as u32;
        let has_xon = dm[1] != 0;
        if star_keeps_fact(xmode) && has_xon {
            if gen_raises || jexpr_raises || resid_raises {
                return Ok(true);
            }
            for j in (d + 1)..hdr.nd {
                if h.ext(
                    RO_EXT_PIPED_META,
                    plan,
                    sh,
                    100 + j as i32,
                    &[pquals],
                    &[],
                    &mut [],
                )?[0]
                    != 0
                {
                    return Ok(true);
                }
            }
        }
    }
    if !pre_derive_raises {
        return Ok(false);
    }
    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        if (jd.mode != JM_LEFT_EQUI && jd.mode != JM_RANGE_LEFT) || jd.on_list != 0 {
            return Ok(true);
        }
    }
    Ok(!piped_keeps_fact || hdr.has_series || hdr.resid_list != 0 || hdr.splits_list != 0)
}

pub(crate) fn raise_order_ok<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    out: u64,
    sh: u64,
    cut_bms: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let cut = h.bms_read(cut_bms)?;
    let (param_rels, memoize_raises, paths_unknown) = out_param_rels(h, root, out, sh, &cut)?;
    let pquals = h.pg(AggJoinOp::FactProbeQuals as u32, root, sh, 0)?[0];

    let mut dim_modes = Vec::with_capacity(hdr.nd);
    let mut dim_rels = Vec::with_capacity(hdr.nd);
    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        dim_modes.push(jd.mode);
        dim_rels.push(h.bms_read(jd.rels_bms)?);
    }

    let fm = h.ext(RO_EXT_FINAL_META, plan, sh, 3, &[], &[], &mut [])?;
    let probe_empty_unk = (fm[0] & 1) != 0;
    let mem_params_raise = ((fm[0] >> 1) & 1) != 0;
    let td_reordered = ((fm[0] >> 2) & 1) != 0;

    let mut raises = probe_empty_unk
        || memoize_raises
        || (paths_unknown && mem_params_raise)
        || raising_unordered(
            h,
            plan,
            root,
            out,
            sh,
            &cut,
            &param_rels,
            -1,
            hdr.resid_list,
        )?
        || raising_reordered(h, root, sh, pquals, &dim_modes, &dim_rels)?
        || fact_probed_raises(h, plan, root, out, sh, &cut)?
        || td_reordered
        || probe_raises_unsafe(h, plan, root, out, sh, &cut, pquals)?
        || dim_key_raises(h, root, sh)?
        || piped_derive_order_unsafe(h, plan, sh, pquals)?;

    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        raises |= raising_unordered(
            h,
            plan,
            root,
            out,
            sh,
            &cut,
            &param_rels,
            d as i32,
            jd.on_list,
        )? || (!star_preserves_dim(jd.mode)
            && dim_quals_raise_unsafe(h, plan, root, out, sh, d)?)
            || (star_filters(jd.mode)
                && h.pg(AggJoinOp::RinfosRaise as u32, root, jd.on_list, 0)?[0] != 0);
        if !star_preserves_dim(jd.mode)
            && h.pg(AggJoinOp::DimRaises as u32, root, sh, d as i32)?[0] != 0
        {
            for (j, &jm) in dim_modes.iter().enumerate() {
                if j != d && star_preserves_dim(jm) {
                    raises = true;
                }
            }
        }
        if hdr.elem_ptr != 0
            && !hdr.semi
            && hdr.nd > 1
            && star_preserves_dim(jd.mode)
            && element_function_may_raise(h, root, sh)?
        {
            raises |= hdr.resid_list != 0 || jd.on_list != 0;
            for j in 0..d {
                if raises {
                    break;
                }
                let jdj = h.shape_dim(sh, j)?;
                raises |= jdj.lateral && star_emptied_by_dim(jdj.mode);
            }
        }
    }
    if !raises {
        return Ok(true);
    }
    Ok(h.ext(RO_EXT_FINAL_META, plan, 0, 4, &[], &[], &mut [])?[0] != 0)
}

pub(crate) fn rows_quiet<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    sh: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let _pquals = h.pg(AggJoinOp::FactProbeQuals as u32, root, sh, 0)?[0];
    let mut raises = h.pg(AggJoinOp::RinfosRaise as u32, root, hdr.resid_list, 0)?[0] != 0;
    for d in 0..hdr.nd {
        raises |= h.pg(AggJoinOp::DimRaises as u32, root, sh, d as i32)?[0] != 0;
    }
    if !raises {
        return Ok(true);
    }
    Ok(h.ext(RO_EXT_FINAL_META, plan, 0, 5, &[], &[], &mut [])?[0] != 0)
}
