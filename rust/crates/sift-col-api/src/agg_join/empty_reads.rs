//! Pure-Rust logic for `src/agg/join/empty_reads.c`:
//! retained own-paths, spine extraction, empty-dimension fact-read evaluation,
//! probe-key-first proof, and lateral-arm post-join coverage.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::EMPTY_FIRST;
use crate::agg_join::host::EMPTY_NONE;
use crate::agg_join::host::EMPTY_UNKNOWN;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_AND;
use crate::agg_join::host::NTAG_CASE;
use crate::agg_join::host::NTAG_COERCE_IO;
use crate::agg_join::host::NTAG_DISTINCT;
use crate::agg_join::host::NTAG_FUNCEXPR;
use crate::agg_join::host::NTAG_NOT;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::NTAG_OR;
use crate::agg_join::host::NTAG_RELABEL;
use crate::agg_join::host::PTAG_APPEND;
use crate::agg_join::host::PTAG_GATHER;
use crate::agg_join::host::PTAG_GATHER_MERGE;
use crate::agg_join::host::PTAG_HASH;
use crate::agg_join::host::PTAG_INDEX;
use crate::agg_join::host::PTAG_MEMOIZE;
use crate::agg_join::host::PTAG_MERGE;
use crate::agg_join::host::PTAG_MERGE_APPEND;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::RelSet;
use crate::agg_join::host::join_keeps_side;

// Module-local ext ops for empty_reads.c
pub(crate) const ER_EXT_OWN_PATHS_META: u32 = 300;
pub(crate) const ER_EXT_SUBPLAN_META: u32 = 301;
pub(crate) const ER_EXT_OUTER_KEY_NN: u32 = 302;
pub(crate) const ER_EXT_SPINE_JOIN_META: u32 = 303;
pub(crate) const ER_EXT_RS_EMPTY_EVAL: u32 = 304;
pub(crate) const ER_EXT_RS_PROBE_KEY_FIRST: u32 = 306;
pub(crate) const ER_EXT_ARM_META: u32 = 307;

pub(crate) fn own_paths<H: JoinHost>(h: &H, root: u64, out: u64) -> Result<u64, H::Error> {
    let om = h.ext(ER_EXT_OWN_PATHS_META, root, out, 0, &[], &[], &mut [])?;
    let pathlist = om[0];
    let has_limit = om[1] != 0;
    let frac = f64::from_bits(om[2]);

    let (total, startup, sorted) =
        crate::agg_join::host::scan_best_paths(h, pathlist, true, |host, a, b| {
            Ok(host.ext(ER_EXT_OWN_PATHS_META, a, b, 1, &[], &[], &mut [])?[0] as i64)
        })?;
    if total == 0 {
        return Ok(0);
    }
    if !has_limit && frac <= 0.0 {
        let mut res = Vec::with_capacity(1 + sorted.len());
        res.push(total);
        res.extend(sorted);
        return h.list_make_ptrs(&res);
    }
    let total_rows =
        f64::from_bits(h.ext(ER_EXT_OWN_PATHS_META, total, 0, 2, &[], &[], &mut [])?[0]);
    let eff_frac = if frac >= 1.0 && total_rows > 0.0 {
        (frac / total_rows).min(1.0)
    } else {
        frac
    };
    crate::agg_join::host::finish_fractional_paths(
        h,
        pathlist,
        true,
        total,
        startup,
        sorted,
        |host, a, b| {
            Ok(host.ext(
                ER_EXT_OWN_PATHS_META,
                a,
                b,
                3,
                &[eff_frac.to_bits()],
                &[],
                &mut [],
            )?[0] as i64)
        },
    )
}

fn join_outer_keys_non_null<H: JoinHost>(
    h: &H,
    root: u64,
    clauses_list: u64,
    o_rels: &RelSet,
    o_rels_bms: u64,
) -> Result<bool, H::Error> {
    let clauses = h.list_ptrs(clauses_list)?;
    if clauses.is_empty() {
        return Ok(false);
    }
    let vnn = h.pg(AggJoinOp::DimNonEmpty as u32, root, o_rels_bms, 0)?[0] != 0;
    for ri in clauses {
        let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        if h.node_tag(cl)? != NTAG_OPEXPR {
            return Ok(false);
        }
        let oi = h.pg(AggJoinOp::OpexprInfo as u32, cl, 0, 0)?;
        if (oi[1] & 0xffff_ffff) != 2 {
            return Ok(false);
        }
        let lv = h.pull_varnos(root, oi[2])?;
        let rv = h.pull_varnos(root, oi[3])?;
        let da = if lv.is_subset(o_rels)
            && !rv.overlaps(o_rels)
            && (!lv.is_empty() || !rv.is_empty())
        {
            oi[2]
        } else if rv.is_subset(o_rels) && !lv.overlaps(o_rels) && (!lv.is_empty() || !rv.is_empty())
        {
            oi[3]
        } else {
            return Ok(false);
        };
        if h.pg(AggJoinOp::ExprRaises as u32, root, da, 0)?[0] != 0 {
            return Ok(false);
        }
        let stripped = h.pg(AggJoinOp::StripRelabel as u32, da, 0, 0)?[0];
        let att_nn = if stripped != 0 && h.node_tag(stripped)? == crate::agg_join::host::NTAG_VAR {
            h.ext(ER_EXT_OUTER_KEY_NN, root, stripped, 0, &[], &[], &mut [])?[0] != 0
        } else {
            false
        };
        if !att_nn
            && !(vnn
                && h.ext(
                    ER_EXT_OUTER_KEY_NN,
                    root,
                    da,
                    1,
                    &[o_rels_bms],
                    &[],
                    &mut [],
                )?[0]
                    != 0)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn extract_spine<H: JoinHost>(
    h: &H,
    root: u64,
    mut p: u64,
    fact: u32,
    elem_rels: &RelSet,
    for_probe: bool,
    key_raises: bool,
    sw: &mut Vec<i32>,
    rp: &mut Vec<i32>,
) -> Result<(u32, u32), H::Error> {
    let off = (sw.len() / 3) as u32;
    while p != 0 {
        let pi = h.path_info(p)?;
        let inp = h.path_whole_input(p)?;
        if inp != 0 {
            if pi.tag == PTAG_GATHER || pi.tag == PTAG_GATHER_MERGE {
                sw.extend_from_slice(&[2, 0, 0]);
            }
            p = inp;
            continue;
        }
        if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
            let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
            let or = h.path_rels(ch[0])?;
            let outer = or.contains(fact);
            let s = if outer { ch[0] } else { ch[1] };
            let o = if outer { ch[1] } else { ch[0] };
            if !outer && !h.path_rels(s)?.contains(fact) {
                sw.extend_from_slice(&[1, 0, 0]);
                break;
            }
            let jk = match pi.tag {
                PTAG_NEST => 0u32,
                PTAG_HASH => 1,
                _ => 2,
            };
            let ji = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?;
            let jt = (ji[0] & 0xffff_ffff) as i32;
            let ko = join_keeps_side(jt, !outer);
            let ks = join_keeps_side(jt, outer);
            let hko = join_keeps_side(jt, true);
            let sm = h.ext(
                ER_EXT_SPINE_JOIN_META,
                p,
                s,
                (jk as i32) | ((fact as i32) << 8),
                &[o],
                &[],
                &mut [],
            )?;
            let sfl = sm[0];
            let of = jk != 1 || (sfl & 1) != 0;
            let m_so = ((sfl >> 1) & 1) != 0;
            let m_is = ((sfl >> 2) & 1) != 0;
            let m_cl = ((sfl >> 3) & 1) != 0;
            let m_only = ((sfl >> 4) & 1) != 0;
            let o_ppi_raises = ((sfl >> 5) & 1) != 0;
            let s_plain_seq = ((sfl >> 6) & 1) != 0;
            let clauses = sm[1];

            let spi = h.path_info(s)?;
            let opi = h.path_info(o)?;
            let o_rels = h.path_rels(o)?;
            let o_rels_bms = h.pg(crate::agg_join::host::AggJoinOp::PathRelids as u32, o, 0, 0)?[0];

            let (ne, ar) = if !for_probe && !opi.has_param_info {
                let ne_v =
                    h.ext(ER_EXT_OUTER_KEY_NN, root, p, 2, &[o_rels_bms], &[], &mut [])?[0] != 0;
                let ar_v = !ne_v
                    && !outer
                    && of
                    && h.pg(AggJoinOp::DimNonEmpty as u32, root, o_rels_bms, 1)?[0] != 0;
                (ne_v, ar_v)
            } else {
                (false, false)
            };
            let need_knn = if for_probe {
                key_raises && ko && (jk == 1 || !spi.has_param_info)
            } else if ks {
                false
            } else if jk == 1 {
                !hko && ar
            } else if jk == 2 {
                (ar && m_is)
                    || (ko && !ne && !opi.has_param_info && m_cl && m_only && o_rels.len() == 1)
            } else {
                false
            };
            let knn = if need_knn {
                let cl = if for_probe && jk != 1 { ji[1] } else { clauses };
                join_outer_keys_non_null(h, root, cl, &o_rels, o_rels_bms)?
            } else {
                false
            };
            let fl = 3u32
                | (jk << 2)
                | (u32::from(outer) << 4)
                | (u32::from(of) << 5)
                | (u32::from(ko) << 6)
                | (u32::from(ks) << 7)
                | (u32::from(hko) << 8)
                | (u32::from(!elem_rels.is_empty() && &o_rels == elem_rels) << 9)
                | (u32::from(!elem_rels.is_empty() && o_rels.overlaps(elem_rels)) << 10)
                | (u32::from(!opi.has_param_info) << 11)
                | (u32::from(!spi.has_param_info) << 12)
                | (u32::from(
                    for_probe
                        && key_raises
                        && jk == 0
                        && outer
                        && opi.has_param_info
                        && o_ppi_raises,
                ) << 13)
                | (u32::from(m_so) << 14)
                | (u32::from(m_is) << 15)
                | (u32::from(m_cl) << 16)
                | (u32::from(m_only) << 17)
                | (u32::from(knn) << 18)
                | (u32::from(s_plain_seq) << 19)
                | (u32::from(ne) << 20)
                | (u32::from(ar) << 21);
            let oo = rp.len() as i32;
            for r in o_rels.members() {
                rp.push(r as i32);
            }
            let ol = (rp.len() as i32) - oo;
            sw.extend_from_slice(&[fl as i32, oo, ol]);
            p = s;
            continue;
        }
        sw.extend_from_slice(&[if pi.is_scan { 0 } else { 1 }, 0, 0]);
        break;
    }
    Ok((off, (sw.len() / 3) as u32 - off))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn empty_reads_of<H: JoinHost>(
    h: &H,
    root: u64,
    paths_list: u64,
    partial_list: u64,
    fact: u32,
    elem_rels_bms: u64,
    for_probe: bool,
    key_raises: bool,
    want_none: bool,
    want_pres: bool,
) -> Result<(u32, u64, u64), H::Error> {
    let elem_rels = h.bms_read(elem_rels_bms)?;
    let reg = h.list_ptrs(paths_list)?;
    let mut par = Vec::new();
    for p in h.list_ptrs(partial_list)? {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, 1, 0)?[0] == 0 {
            par.push(p);
        }
    }
    let mut sw: Vec<i32> = Vec::new();
    let mut rp: Vec<i32> = Vec::new();
    let mut ps: Vec<i32> = Vec::with_capacity((reg.len() + par.len()) * 2);
    for &p in reg.iter().chain(par.iter()) {
        let (off, len) = extract_spine(
            h, root, p, fact, &elem_rels, for_probe, key_raises, &mut sw, &mut rp,
        )?;
        ps.push(off as i32);
        ps.push(len as i32);
    }
    let mut packed_i32 = Vec::with_capacity(4 + sw.len() + ps.len() + rp.len());
    packed_i32.push((sw.len() / 3) as i32);
    packed_i32.push(reg.len() as i32);
    packed_i32.push(par.len() as i32);
    packed_i32.push(rp.len() as i32);
    packed_i32.extend_from_slice(&sw);
    packed_i32.extend_from_slice(&ps);
    packed_i32.extend_from_slice(&rp);

    let flags = i32::from(for_probe) | (i32::from(key_raises) << 1) | (i32::from(want_none) << 2);
    let r = h.ext(
        ER_EXT_RS_EMPTY_EVAL,
        root,
        0,
        flags,
        &[],
        &packed_i32,
        &mut [],
    )?;
    let reads = r[0] as u32;
    let none_bms = if want_none && reads != EMPTY_UNKNOWN {
        r[1]
    } else {
        0
    };
    let pres_bms = if want_pres && reads == EMPTY_NONE {
        r[2]
    } else {
        0
    };
    if reads == EMPTY_FIRST && h.ext(ER_EXT_SUBPLAN_META, root, 0, 0, &[], &[], &mut [])?[0] != 0 {
        return Ok((EMPTY_UNKNOWN, 0, 0));
    }
    Ok((reads, none_bms, pres_bms))
}

fn path_probe_key_first<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    fact: u32,
    dim_rels: &RelSet,
) -> Result<bool, H::Error> {
    if p == 0 {
        return Ok(false);
    }
    let pi = h.path_info(p)?;
    if pi.has_param_info {
        return Ok(false);
    }
    let inp = h.path_whole_input(p)?;
    if inp != 0 {
        return path_probe_key_first(h, root, inp, fact, dim_rels);
    }
    if pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND {
        let subs = h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])?;
        if subs.is_empty() {
            return Ok(false);
        }
        for sub in subs {
            if !path_probe_key_first(h, root, sub, fact, dim_rels)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let outer = ch[0];
        let inner = ch[1];
        let or = h.path_rels(outer)?;
        let ir = h.path_rels(inner)?;
        let jk = match pi.tag {
            PTAG_NEST => 0u32,
            PTAG_HASH => 1,
            _ => 2,
        };
        let fo = or.contains(fact) && &ir == dim_rels;
        let fi = ir.contains(fact) && &or == dim_rels;
        let opi = h.path_info(outer)?;
        let ipi = h.path_info(inner)?;
        let single_fact_side = if fo {
            or.is_singleton()
        } else {
            ir.is_singleton()
        };

        let mut nest_ok = false;
        if jk == 0 && fo && !opi.has_param_info {
            let mut in_p = inner;
            let in_pi = h.path_info(in_p)?;
            if in_pi.tag == PTAG_MEMOIZE
                && h.ext(ER_EXT_RS_PROBE_KEY_FIRST, root, in_p, 1, &[], &[], &mut [])?[0] != 0
            {
                in_p = in_pi.subpath_or_list;
            }
            let in_pi2 = h.path_info(in_p)?;
            if in_pi2.tag == PTAG_INDEX && in_pi2.has_param_info {
                nest_ok = h.ext(
                    ER_EXT_RS_PROBE_KEY_FIRST,
                    root,
                    in_p,
                    2,
                    &[fact as u64],
                    &[],
                    &mut [],
                )?[0]
                    != 0;
            } else if !in_pi2.has_param_info {
                nest_ok =
                    h.ext(ER_EXT_RS_PROBE_KEY_FIRST, root, p, 3, &[in_p], &[], &mut [])?[0] != 0;
            }
        }
        let base_flags = u32::from(fo)
            | (u32::from(fi) << 1)
            | (u32::from(single_fact_side) << 2)
            | (u32::from(!opi.has_param_info) << 3)
            | (u32::from(!ipi.has_param_info) << 4)
            | (u32::from(nest_ok) << 9)
            | (u32::from(or.contains(fact) && dim_rels.is_subset(&or)) << 10)
            | (u32::from(ir.overlaps(dim_rels)) << 11)
            | (u32::from(ir.contains(fact) && dim_rels.is_subset(&ir)) << 12)
            | (u32::from(or.overlaps(dim_rels)) << 13);
        let act = h.ext(
            ER_EXT_RS_PROBE_KEY_FIRST,
            root,
            p,
            0,
            &[jk as u64, base_flags as u64],
            &[],
            &mut [],
        )?[0] as i32;
        return match act {
            1 => Ok(true),
            2 => path_probe_key_first(h, root, outer, fact, dim_rels),
            3 => path_probe_key_first(h, root, inner, fact, dim_rels),
            _ => Ok(false),
        };
    }
    Ok(false)
}

pub(crate) fn probe_key_first<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    fact: u32,
    dim_rels_bms: u64,
) -> Result<bool, H::Error> {
    let dim_rels = h.bms_read(dim_rels_bms)?;
    let paths = h.list_ptrs(h.pg(AggJoinOp::OwnPaths as u32, root, out, 0)?[0])?;
    if paths.is_empty() {
        return Ok(false);
    }
    for p in paths {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, 0, 0)?[0] != 0
            || !path_probe_key_first(h, root, p, fact, &dim_rels)?
        {
            return Ok(false);
        }
    }
    let par_list = h.ext(ER_EXT_OWN_PATHS_META, out, 0, 4, &[], &[], &mut [])?[0];
    for p in h.list_ptrs(par_list)? {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, 1, 0)?[0] == 0
            && (h.pg(AggJoinOp::PathHasCustom as u32, p, 0, 0)?[0] != 0
                || !path_probe_key_first(h, root, p, fact, &dim_rels)?)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn uncond_contains_equal<H: JoinHost>(
    h: &H,
    node: u64,
    needle: u64,
) -> Result<bool, H::Error> {
    if node == 0 {
        return Ok(false);
    }
    if h.pg_equal(node, needle)? {
        return Ok(true);
    }
    match h.node_tag(node)? {
        NTAG_DISTINCT | NTAG_OPEXPR | NTAG_FUNCEXPR => {
            let args = h.ext(ER_EXT_ARM_META, node, 0, 0, &[], &[], &mut [])?[0];
            for a in h.list_ptrs(args)? {
                if uncond_contains_equal(h, a, needle)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        NTAG_NOT => {
            let arg = h.pg(AggJoinOp::BoolArgs as u32, node, 0, 0)?[0];
            uncond_contains_equal(h, arg, needle)
        }
        NTAG_RELABEL | NTAG_COERCE_IO => {
            let arg = h.ext(ER_EXT_ARM_META, node, 0, 1, &[], &[], &mut [])?[0];
            uncond_contains_equal(h, arg, needle)
        }
        NTAG_AND | NTAG_OR => {
            let args = h.pg(AggJoinOp::BoolArgs as u32, node, 1, 0)?[0];
            let list = h.list_ptrs(args)?;
            if let Some(&first) = list.first() {
                uncond_contains_equal(h, first, needle)
            } else {
                Ok(false)
            }
        }
        _ => {
            // Handle BooleanTest
            let bt_arg = h.ext(ER_EXT_ARM_META, node, 0, 2, &[], &[], &mut [])?[0];
            if bt_arg != 0 {
                uncond_contains_equal(h, bt_arg, needle)
            } else {
                Ok(false)
            }
        }
    }
}

pub(crate) fn arm_case_covered<H: JoinHost>(
    h: &H,
    root: u64,
    cx: u64,
    rcx: u64,
) -> Result<bool, H::Error> {
    let cm = h.ext(ER_EXT_ARM_META, root, cx, 3, &[rcx], &[], &mut [])?;
    if cm[0] == 0 {
        return Ok(false);
    }
    let c_args = h.list_ptrs(cm[1])?;
    let r_args = h.list_ptrs(cm[2])?;
    if c_args.len() != r_args.len() || c_args.is_empty() {
        return Ok(false);
    }
    let w0 = h.ext(ER_EXT_ARM_META, c_args[0], r_args[0], 4, &[], &[], &mut [])?;
    if !h.pg_equal(w0[0], w0[1])? || h.pg(AggJoinOp::ExprRaises as u32, root, w0[2], 0)?[0] != 0 {
        return Ok(false);
    }
    for (&ca, &ra) in c_args.iter().zip(r_args.iter()).skip(1) {
        let wi = h.ext(ER_EXT_ARM_META, ca, ra, 4, &[], &[], &mut [])?;
        if h.pg(AggJoinOp::ExprRaises as u32, root, wi[2], 0)?[0] != 0
            && !uncond_contains_equal(h, wi[3], wi[2])?
        {
            return Ok(false);
        }
    }
    let def_c = cm[3];
    let def_r = h.ext(ER_EXT_ARM_META, rcx, 0, 5, &[], &[], &mut [])?[0];
    Ok(h.pg(AggJoinOp::ExprRaises as u32, root, def_c, 0)?[0] == 0
        || uncond_contains_equal(h, def_r, def_c)?)
}

pub(crate) fn dim_mask_eval<H: JoinHost>(
    h: &H,
    sh: u64,
    target_bms: u64,
    want_none: bool,
) -> Result<(bool, u32), H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let nmain = hdr.eff_nmain();
    let target = h.bms_read(target_bms)?;
    if target.is_empty() {
        return Ok((true, 0));
    }
    let mut mask = 0u32;
    let mut covered = RelSet::empty();
    for d in 0..nmain {
        let jd = h.shape_dim(sh, d)?;
        let dr = h.bms_read(jd.rels_bms)?;
        let mode_ok = if want_none {
            crate::agg_join::host::star_emptied_by_dim(jd.mode)
                || crate::agg_join::host::star_preserves_only_dim(jd.mode)
        } else {
            crate::agg_join::host::star_preserves_only_dim(jd.mode)
        };
        if mode_ok && dr.is_subset(&target) {
            mask |= 1u32 << d;
            covered.union_with(&dr);
        }
    }
    if want_none && covered != target {
        return Ok((false, 0));
    }
    Ok((true, mask))
}

pub(crate) fn dim_null_skip_mask<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    sh: u64,
) -> Result<u32, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let paths = own_paths(h, root, out)?;
    let par = h.ext(ER_EXT_OWN_PATHS_META, out, 0, 5, &[], &[], &mut [])?[0];
    let elem_rels = if hdr.elem_ptr != 0 {
        h.pg(
            crate::agg_join::host::AggJoinOp::RelInfo as u32,
            hdr.elem_ptr,
            0,
            0,
        )?[1]
    } else {
        0
    };
    let (_, _, pres) = empty_reads_of(
        h,
        root,
        paths,
        par,
        hdr.fact_relid,
        elem_rels,
        false,
        false,
        false,
        true,
    )?;
    if pres == 0 {
        return Ok(0);
    }
    let (_, mask) = dim_mask_eval(h, sh, pres, false)?;
    Ok(mask)
}

pub(crate) fn dim_null_skip_supported<H: JoinHost>(
    h: &H,
    sh: u64,
    mask: u32,
) -> Result<bool, H::Error> {
    let nd = h.shape_hdr(sh)?.nd;
    for d in 0..nd {
        if ((mask >> d) & 1) == 0 {
            continue;
        }
        let jd = h.shape_dim(sh, d)?;
        if jd.nkeys == 0 || jd.on_list != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn lateral_arm_post_join_safe<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    sh: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    if hdr.nd != 1 {
        return Ok(false);
    }
    let jd = h.shape_dim(sh, 0)?;
    if jd.nkeys != 0 || jd.on_list != 0 || h.list_len(hdr.resid_list)? != 1 {
        return Ok(false);
    }
    let ri0 = h.list_ptrs(hdr.resid_list)?[0];
    let rc = h.pg(AggJoinOp::RinfoInfo as u32, ri0, 0, 0)?[0];
    if h.node_tag(rc)? != NTAG_CASE {
        return Ok(false);
    }
    if h.ext(ER_EXT_ARM_META, plan, rc, 6, &[], &[], &mut [])?[0] == 0 {
        return Ok(false);
    }
    Ok(h.ext(ER_EXT_ARM_META, root, rc, 7, &[], &[], &mut [])?[0] == 0)
}
