//! Pure-Rust logic for `src/agg/join/cut_param.c`:
//! verifies that a parameterized fact scan and its enclosing NestPaths enforce
//! all star-filter dimensions before running fact base quals.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::PG_JOIN_ANTI;
use crate::agg_join::host::PG_JOIN_INNER;
use crate::agg_join::host::PG_JOIN_LEFT;
use crate::agg_join::host::PG_JOIN_RIGHT;
use crate::agg_join::host::PG_JOIN_RIGHT_ANTI;
use crate::agg_join::host::PG_JOIN_SEMI;
use crate::agg_join::host::PTAG_APPEND;
use crate::agg_join::host::PTAG_BITMAP_AND;
use crate::agg_join::host::PTAG_BITMAP_HEAP;
use crate::agg_join::host::PTAG_BITMAP_OR;
use crate::agg_join::host::PTAG_HASH;
use crate::agg_join::host::PTAG_INDEX;
use crate::agg_join::host::PTAG_MERGE;
use crate::agg_join::host::PTAG_MERGE_APPEND;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::RelSet;

// Module-local ext ops for cut_param.c
pub(crate) const CP_EXT_ACT_IN_OPFAMILY: u32 = 140;
pub(crate) const CP_EXT_INDEX_CLAUSES: u32 = 141;
pub(crate) const CP_EXT_ADJUST_PROBE: u32 = 142;
pub(crate) const CP_EXT_RINFO_EQ_META: u32 = 143;

fn join_eq_rinfo<H: JoinHost>(h: &H, ri: u64) -> Result<bool, H::Error> {
    let r = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?;
    let clause = r[0];
    let fl = r[1];
    let can_join = (fl & 1) != 0;
    let has_hash_or_merge = ((fl >> 1) & 1) != 0;
    if !can_join || !has_hash_or_merge || h.node_tag(clause)? != NTAG_OPEXPR {
        return Ok(false);
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
    Ok((oi[1] & 0xffff_ffff) == 2)
}

fn opno_matches_ri<H: JoinHost>(h: &H, opno: u32, ri: u64) -> Result<bool, H::Error> {
    let clause = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    let ri_opno = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?[0] as u32;
    if ri_opno == opno {
        return Ok(true);
    }
    let mlist = h.ext(CP_EXT_RINFO_EQ_META, ri, 0, 0, &[], &[], &mut [])?[1];
    for opf in h.list_oids(mlist)? {
        if h.ext(
            CP_EXT_ACT_IN_OPFAMILY,
            opno as u64,
            opf as u64,
            0,
            &[],
            &[],
            &mut [],
        )?[0]
            != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn eq_ops_compatible<H: JoinHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    let ca = h.pg(AggJoinOp::RinfoInfo as u32, a, 0, 0)?[0];
    let cb = h.pg(AggJoinOp::RinfoInfo as u32, b, 0, 0)?[0];
    let oa = h.pg(AggJoinOp::OpexprInfo as u32, ca, 0, 0)?;
    let ob = h.pg(AggJoinOp::OpexprInfo as u32, cb, 0, 0)?;
    let coll_a = (oa[1] >> 32) as u32;
    let coll_b = (ob[1] >> 32) as u32;
    if coll_a != coll_b {
        return Ok(false);
    }
    let ma = h.ext(CP_EXT_RINFO_EQ_META, a, 0, 0, &[], &[], &mut [])?;
    let mb = h.ext(CP_EXT_RINFO_EQ_META, b, 0, 0, &[], &[], &mut [])?;
    if (ma[0] != 0 && ma[0] == mb[0]) || (oa[0] as u32) == (ob[0] as u32) {
        return Ok(true);
    }
    let a_opfs = h.list_oids(ma[1])?;
    let b_opfs = h.list_oids(mb[1])?;
    Ok(a_opfs.iter().any(|opf| b_opfs.contains(opf)))
}

fn param_scan_enforced_rinfos<H: JoinHost>(h: &H, p: u64) -> Result<Vec<u64>, H::Error> {
    let pi = h.path_info(p)?;
    match pi.tag {
        PTAG_INDEX => {
            let ic_list = h.ext(CP_EXT_INDEX_CLAUSES, p, 0, 0, &[], &[], &mut [])?[0];
            h.list_ptrs(ic_list)
        }
        PTAG_BITMAP_HEAP => param_scan_enforced_rinfos(h, pi.subpath_or_list),
        PTAG_BITMAP_AND => {
            let mut out = Vec::new();
            for sub in h.list_ptrs(pi.subpath_or_list)? {
                out.extend(param_scan_enforced_rinfos(h, sub)?);
            }
            Ok(out)
        }
        PTAG_BITMAP_OR => {
            let subs = h.list_ptrs(pi.subpath_or_list)?;
            let Some((&first, rest)) = subs.split_first() else {
                return Ok(Vec::new());
            };
            let mut common = param_scan_enforced_rinfos(h, first)?;
            for &sub in rest {
                let arm = param_scan_enforced_rinfos(h, sub)?;
                common.retain(|ri| arm.contains(ri));
            }
            Ok(common)
        }
        _ => Ok(Vec::new()),
    }
}

fn outer_join_info<H: JoinHost>(
    h: &H,
    p: u64,
    nonnull: &mut RelSet,
    eq_rinfos: &mut Vec<u64>,
) -> Result<(), H::Error> {
    let inp = h.path_whole_input(p)?;
    if inp != 0 {
        return outer_join_info(h, inp, nonnull, eq_rinfos);
    }
    let pi = h.path_info(p)?;
    if pi.is_scan || ((pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND) && pi.parent_baserel) {
        nonnull.union_with(&h.path_rels(p)?);
        return Ok(());
    }
    if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ji = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?;
        let jt = (ji[0] & 0xffff_ffff) as i32;
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let outer = ch[0];
        let inner = ch[1];
        match jt {
            PG_JOIN_INNER | PG_JOIN_SEMI => {
                outer_join_info(h, outer, nonnull, eq_rinfos)?;
                outer_join_info(h, inner, nonnull, eq_rinfos)?;
                eq_rinfos.extend(h.list_ptrs(ji[1])?);
            }
            PG_JOIN_LEFT | PG_JOIN_ANTI => {
                outer_join_info(h, outer, nonnull, eq_rinfos)?;
            }
            PG_JOIN_RIGHT | PG_JOIN_RIGHT_ANTI => {
                outer_join_info(h, inner, nonnull, eq_rinfos)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn dim_key_enforced<H: JoinHost>(
    h: &H,
    root: u64,
    scan: u64,
    sh: u64,
    d: usize,
    k: usize,
    jd_rels: &RelSet,
    enforced: &[u64],
    frame_req: &RelSet,
    join_rinfos: &[u64],
) -> Result<bool, H::Error> {
    let dk = h.shape_dim_key(sh, d, k)?;
    if dk.null_safe || dk.kexpr != 0 {
        return Ok(false);
    }
    let pi = h.path_info(scan)?;
    let raw_probe = if pi.parent_other_member {
        h.ext(
            CP_EXT_ADJUST_PROBE,
            root,
            scan,
            0,
            &[dk.probe],
            &[],
            &mut [],
        )?[0]
    } else {
        dk.probe
    };
    let fact_probe = h.pg(AggJoinOp::StripRelabel as u32, raw_probe, 0, 0)?[0];
    let target = h.pg(AggJoinOp::StripRelabel as u32, dk.key_var, 0, 0)?[0];
    let mut eqs: Vec<(u64, u64)> = Vec::new();

    for &ri in enforced {
        if !join_eq_rinfo(h, ri)? {
            continue;
        }
        let clause = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
        let opno = oi[0] as u32;
        let coll = (oi[1] >> 32) as u32;
        if (dk.kcoll != 0 && coll != dk.kcoll) || !opno_matches_ri(h, dk.kopno, ri)? {
            continue;
        }
        let l = h.pg(AggJoinOp::StripRelabel as u32, oi[2], 0, 0)?[0];
        let r = h.pg(AggJoinOp::StripRelabel as u32, oi[3], 0, 0)?[0];
        let other = if h.pg_equal(l, fact_probe)? {
            r
        } else if h.pg_equal(r, fact_probe)? {
            l
        } else {
            continue;
        };
        if !h.pull_varnos(root, other)?.is_subset(frame_req) {
            continue;
        }
        let parent_ec = h.ext(CP_EXT_RINFO_EQ_META, ri, 0, 0, &[], &[], &mut [])?[0];
        if h.pg_equal(other, target)?
            && (opno == dk.kopno || (parent_ec != 0 && jd_rels.is_subset(frame_req)))
        {
            return Ok(true);
        }
        eqs.push((other, ri));
    }

    let mut changed = true;
    while changed && !eqs.is_empty() {
        let mut added: Vec<(u64, u64)> = Vec::new();
        changed = false;
        for &jri in join_rinfos {
            if !join_eq_rinfo(h, jri)? {
                continue;
            }
            let jclause = h.pg(AggJoinOp::RinfoInfo as u32, jri, 0, 0)?[0];
            let joi = h.pg(AggJoinOp::OpexprInfo as u32, jclause, 0, 0)?;
            let jl = h.pg(AggJoinOp::StripRelabel as u32, joi[2], 0, 0)?[0];
            let jr = h.pg(AggJoinOp::StripRelabel as u32, joi[3], 0, 0)?[0];
            for &(en_node, en_seed) in &eqs {
                let next = if h.pg_equal(jl, en_node)? {
                    jr
                } else if h.pg_equal(jr, en_node)? {
                    jl
                } else {
                    continue;
                };
                if !eq_ops_compatible(h, en_seed, jri)? {
                    continue;
                }
                if h.pg_equal(next, target)? {
                    return Ok(true);
                }
                let mut seen = false;
                for &(pn, _) in eqs.iter().chain(added.iter()) {
                    if h.pg_equal(pn, next)? {
                        seen = true;
                        break;
                    }
                }
                if !seen {
                    added.push((next, en_seed));
                    changed = true;
                }
            }
        }
        eqs.extend(added);
    }
    Ok(false)
}

pub(crate) fn param_scan_covers_sf_rels<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    sh: u64,
    sf_rels: &RelSet,
    outer_paths: &[u64],
) -> Result<bool, H::Error> {
    let pi = h.path_info(p)?;
    let req = h.bms_read(h.pg(PARAM_INFO_REQ, pi.param_info, 0, 0)?[0])?;
    let hdr = h.shape_hdr(sh)?;
    let nmain = hdr.eff_nmain();

    let mut frame_rels_list: Vec<(u64, RelSet)> = Vec::with_capacity(outer_paths.len());
    let mut active_rels = RelSet::empty();
    for &fp in outer_paths {
        let f_rels = h.path_rels(fp)?;
        if f_rels.overlaps(&req) {
            active_rels.union_with(&f_rels);
        }
        frame_rels_list.push((fp, f_rels));
    }
    if !req.is_subset(&active_rels) || !sf_rels.is_subset(&active_rels) {
        return Ok(false);
    }
    let enforced = param_scan_enforced_rinfos(h, p)?;
    if enforced.is_empty() {
        return Ok(false);
    }
    for d in 0..nmain {
        let jd = h.shape_dim(sh, d)?;
        let jd_rels = h.bms_read(jd.rels_bms)?;
        if !jd_rels.overlaps(sf_rels) {
            continue;
        }
        let Some((frame_path, frame_rels)) = frame_rels_list
            .iter()
            .find(|(_, fr)| fr.overlaps(&req) && jd_rels.is_subset(fr))
        else {
            return Ok(false);
        };
        let mut nonnull = RelSet::empty();
        let mut join_rinfos = Vec::new();
        outer_join_info(h, *frame_path, &mut nonnull, &mut join_rinfos)?;
        if !jd_rels.is_subset(&nonnull) {
            return Ok(false);
        }
        let frame_req = frame_rels.intersect(&req);
        for k in 0..jd.nkeys {
            if !dim_key_enforced(
                h,
                root,
                p,
                sh,
                d,
                k,
                &jd_rels,
                &enforced,
                &frame_req,
                &join_rinfos,
            )? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Opcode reading `ParamPathInfo->ppi_req_outer` and `ppi_clauses`.
pub(crate) const PARAM_INFO_REQ: u32 = 58;
